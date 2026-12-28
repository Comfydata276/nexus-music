//! Cover art: fetched once, kept on disk, decoded off the UI thread and held in a bounded
//! in-memory cache.
//!
//! The interface asks for art from inside property bindings, so `get` must answer at once.
//! A miss lends whatever copy is ready and starts a load. When the new picture arrives it bumps `Covers.rev`,
//! which makes every binding that reads it ask again. One that isn't on screen any more doesn't:
//! by that a picture scrolled past is told from one that is wanted (`Asked`).
//!
//! A playlist that the server has no picture of gets one drawn from its songs' covers
//! (`playlist_art`): held in memory like any other, and not kept on disk.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use image::GenericImageView;
use nexus_core::cover::{CoverSize, FALLBACK_BUCKETS, MEDIUM};
use slint::{Color, ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::controller::{Controller, post};
use crate::playlist_art::{self, Playlists};
use crate::subsonic::{ApiError, Client};
use crate::ui;

/// Retention uses the old resolution mix so shrinking art doesn't change how much is ready.
const PREVIOUS_CACHE_LIMIT: usize = 64 * 1024 * 1024;

type Key = (String, u32);

struct Entry {
    image: Image,
    edge: u32,
    footprint: Footprint,
    used: u64,
    /// Drawn from a playlist's covers as they stood at this turn (`playlist_art`), not the
    /// server's own.
    made: Option<u64>,
}

pub struct Covers {
    dir: PathBuf,
    cache: RefCell<HashMap<Key, Entry>>,
    usage: Cell<Footprint>,
    trace_usage: bool,
    clock: Cell<u64>,
    pending: Arc<Mutex<Asked>>,
    /// Pictures that couldn't be fetched, when, and why not: each is left alone for a while
    /// (`Miss::rest`), a playlist's no longer than until its covers change.
    failed: RefCell<HashMap<Key, (Instant, Miss, Option<u64>)>>,
    /// What a playlist's picture is drawn from where the server has none.
    playlists: Playlists,
    tints: RefCell<HashMap<String, Color>>,
    bump: slint::Timer,
    bump_queued: Cell<bool>,
}

/// The pictures that are asked for and not here yet, each with the round it was last asked for in. A
/// round ends when everything on screen is told to ask again (`redraw`).
#[derive(Default)]
struct Asked {
    round: u64,
    of: HashMap<Key, u64>,
}

impl Asked {
    /// True: nothing is under way for it yet.
    fn ask(&mut self, key: &Key) -> bool {
        self.of.insert(key.clone(), self.round).is_none()
    }

    /// Its turn has come. One that wasn't asked for again for two rounds was scrolled past, and is let
    /// go of. If it is on screen all the same (the window was slow to draw, or hidden), nothing is
    /// lost: whatever shows it was told to ask again and hasn't yet, and then it is asked for anew.
    fn still_wanted(&mut self, key: &Key) -> bool {
        let wanted = self.of.get(key).is_some_and(|asked| self.round - asked < 2);
        if !wanted { self.of.remove(key); }
        wanted
    }
}

/// How long a picture that couldn't be fetched is left before it's asked for again. The
/// reason is usually the connection, and that comes back.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// How long the usual stand-in is shown for what the music server has no picture of. (It may
/// find one later. Every question counts towards what one person may ask in a quarter of an
/// hour, songs included.)
const NONE_FOR: Duration = Duration::from_secs(60 * 60);

/// Why there is no picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Miss {
    /// The server has none for this.
    NoPicture,
    /// It couldn't be had now.
    Later,
}

impl Miss {
    fn rest(self) -> Duration {
        match self {
            Miss::NoPicture => NONE_FOR,
            Miss::Later => RETRY_AFTER,
        }
    }
}

fn held(pending: &Mutex<Asked>) -> MutexGuard<'_, Asked> {
    pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Files being downloaded right now, so two requests for one picture share a single fetch.
static IN_FLIGHT: (Mutex<Option<HashSet<PathBuf>>>, Condvar) = (Mutex::new(None), Condvar::new());

impl Covers {
    pub fn new(dir: PathBuf) -> Covers {
        Covers {
            dir,
            cache: RefCell::default(),
            usage: Cell::default(),
            trace_usage: std::env::var_os("NEXUS_TRACE_COVERS").is_some(),
            clock: Cell::new(0),
            pending: Arc::default(),
            failed: RefCell::default(),
            playlists: Playlists::default(),
            tints: RefCell::default(),
            bump: slint::Timer::default(),
            bump_queued: Cell::new(false),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn get(&self, ctl: &Controller, id: &str, edge: i32, old_request: i32) -> Image {
        if id.is_empty() || edge <= 0 {
            return Image::default();
        }
        let size = CoverSize::new(edge as u32, old_request.max(0) as u32);
        let key = (id.to_string(), size.bucket());
        let now = self.clock.get() + 1;
        self.clock.set(now);
        let (picture, ready) = self.remembered(&key, size, now);
        if ready {
            return picture;
        }
        let resting = self.failed.borrow().get(&key)
            .is_some_and(|(at, why, turn)| at.elapsed() < why.rest() && *turn == self.playlists.turn(id));
        if !resting && let Some(client) = ctl.client()
            && self.pending().ask(&key)
        {
            let (dir, playlists, pending) = (self.dir.clone(), self.playlists.clone(), self.pending.clone());
            ctl.art_pool.spawn(move || {
                if !held(&pending).still_wanted(&key) { return; }
                let (turn, loaded) = load_any(&client, &dir, &key.0, size, &playlists);
                post(move |ctl| ctl.covers.finish(ctl, key, turn, loaded));
            });
        }
        picture
    }

    fn pending(&self) -> MutexGuard<'_, Asked> {
        held(&self.pending)
    }

    fn remembered(&self, key: &Key, size: CoverSize, now: u64) -> (Image, bool) {
        let mut cache = self.cache.borrow_mut();
        let still = |made: Option<u64>| made.is_none() || self.playlists.turn(&key.0).is_none_or(|now| made == Some(now));
        if let Some(entry) = cache.get_mut(key).filter(|entry| entry.edge >= size.edge() && still(entry.made)) {
            entry.used = now;
            return (entry.image.clone(), true);
        }

        // A cached cover stays visible across a resize or a move to another display.
        let best = FALLBACK_BUCKETS.into_iter()
            .map(|bucket| (key.0.clone(), bucket))
            .filter_map(|variant| {
                let extent = cache.get(&variant)?.image.size();
                Some((extent.width.min(extent.height), variant))
            })
            .max_by_key(|(edge, _)| *edge);
        if let Some((_, variant)) = best {
            let entry = cache.get_mut(&variant).unwrap();
            entry.used = now;
            return (entry.image.clone(), false);
        }
        (Image::default(), false)
    }

    /// The wash colour for a cover, or a neutral plum until it has loaded.
    pub fn tint(&self, id: &str) -> Color {
        self.tints.borrow().get(id).copied().unwrap_or(Color::from_rgb_u8(0x3a, 0x30, 0x52))
    }

    fn finish(&self, ctl: &Controller, key: Key, turn: Option<u64>, loaded: Result<Loaded, Miss>) {
        self.pending().of.remove(&key);
        match loaded {
            Ok(loaded) => {
                let [r, g, b] = loaded.tint;
                self.tints.borrow_mut().insert(key.0.clone(), Color::from_rgb_u8(r, g, b));
                let entry = Entry {
                    image: Image::from_rgba8_premultiplied(loaded.pixels),
                    edge: loaded.edge,
                    footprint: loaded.footprint,
                    used: self.clock.get(),
                    made: turn.filter(|_| loaded.made),
                };
                if loaded.upgrade_pending {
                    self.failed.borrow_mut().insert(key.clone(), (Instant::now(), Miss::Later, turn));
                    // (Away from the server a playlist's is as good as it gets: `retry_failed`.)
                    if !(loaded.made && ctl.is_offline()) {
                        slint::Timer::single_shot(RETRY_AFTER, || {
                            crate::controller::with(|ctl| ctl.covers.redraw(ctl));
                        });
                    }
                } else {
                    self.failed.borrow_mut().remove(&key);
                }
                let replaced = self.cache.borrow_mut().insert(key, entry);
                let mut usage = self.usage.get();
                if let Some(entry) = replaced {
                    usage.remove(entry.footprint);
                }
                usage.bytes += loaded.footprint.bytes;
                usage.previous_bytes += loaded.footprint.previous_bytes;
                self.usage.set(usage);
                self.evict();
                if self.trace_usage {
                    eprintln!("[covers] {} entries {} bytes", self.cache.borrow().len(), self.usage.get().bytes);
                }
            }
            Err(why) => {
                if why == Miss::NoPicture {
                    self.forget_made(&key.0);
                }
                self.failed.borrow_mut().insert(key, (Instant::now(), why, turn));
            }
        }
        self.redraw(ctl);
    }

    /// A picture that was drawn from a playlist's covers has nothing left to be drawn from.
    fn forget_made(&self, id: &str) {
        let mut usage = self.usage.get();
        self.cache.borrow_mut().retain(|(of, _), entry| {
            let gone = of == id && entry.made.is_some();
            if gone {
                usage.remove(entry.footprint);
                self.tints.borrow_mut().remove(id);
            }
            !gone
        });
        self.usage.set(usage);
    }

    /// The server's list of playlists is in. Returns those not heard of before.
    pub fn playlists_listed(&self, ctl: &Controller, playlists: &[crate::subsonic::Playlist]) -> Vec<String> {
        let (new, changed) = self.playlists.listed(playlists);
        if changed {
            self.redraw(ctl);
        }
        new
    }

    /// The `songs` of `playlist`, as the server has them now (`fresh`) or as they were kept.
    pub fn playlist_songs(&self, ctl: &Controller, playlist: &crate::subsonic::Playlist, songs: &[crate::subsonic::Song], fresh: bool) {
        if self.playlists.songs(playlist, songs, fresh) {
            self.redraw(ctl);
        }
    }

    /// The account is left.
    pub fn forget_playlists(&self) {
        self.playlists.clear();
    }

    /// The server is back: pictures that couldn't be fetched are asked for again, starting
    /// with the ones on screen.
    pub fn retry_failed(&self, ctl: &Controller) {
        if !self.failed.borrow().is_empty() {
            self.failed.borrow_mut().clear();
            self.redraw(ctl);
        }
    }

    /// Has everything showing a picture look it up again, shortly.
    fn redraw(&self, ctl: &Controller) {
        // Art tends to arrive in bursts; one refresh covers the lot.
        if !self.bump_queued.replace(true) {
            let weak = ctl.ui.as_weak();
            self.bump.start(slint::TimerMode::SingleShot, Duration::from_millis(40), move || {
                crate::controller::with(|ctl| {
                    ctl.covers.bump_queued.set(false);
                    ctl.covers.pending().round += 1;
                });
                if let Some(ui) = weak.upgrade() {
                    let covers = ui.global::<ui::Covers>();
                    covers.set_rev(covers.get_rev().wrapping_add(1));
                }
            });
        }
    }

    fn evict(&self) {
        let mut usage = self.usage.get();
        if usage.previous_bytes <= PREVIOUS_CACHE_LIMIT {
            return;
        }
        let mut cache = self.cache.borrow_mut();
        let mut by_age: Vec<(u64, Key)> = cache.iter().map(|(k, e)| (e.used, k.clone())).collect();
        by_age.sort_unstable_by_key(|(used, _)| *used);
        for (_, key) in by_age {
            if usage.previous_bytes <= PREVIOUS_CACHE_LIMIT * 3 / 4 {
                break;
            }
            if let Some(entry) = cache.remove(&key) {
                usage.remove(entry.footprint);
            }
        }
        self.usage.set(usage);
    }

    /// Forgets everything, e.g. after signing in to a different server.
    pub fn reset(&self) {
        self.cache.borrow_mut().clear();
        self.usage.set(Footprint::default());
        self.failed.borrow_mut().clear();
        self.tints.borrow_mut().clear();
    }

    pub fn clear_disk(&self) {
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
        self.failed.borrow_mut().clear();
    }
}

#[derive(Clone, Copy, Default)]
struct Footprint {
    bytes: usize,
    previous_bytes: usize,
}

impl Footprint {
    fn remove(&mut self, entry: Self) {
        self.bytes -= entry.bytes;
        self.previous_bytes -= entry.previous_bytes;
    }
}

struct Loaded {
    pixels: SharedPixelBuffer<Rgba8Pixel>,
    tint: [u8; 3],
    footprint: Footprint,
    edge: u32,
    upgrade_pending: bool,
    /// Drawn here from a playlist's covers.
    made: bool,
}

/// The most bytes a picture may have.
pub const MOST_BYTES: u64 = 16 * 1024 * 1024;

fn file_name(id: &str, bucket: u32) -> String {
    format!("{}.{bucket}", crate::ids::file_key(id))
}

/// The cache file for a picture that's named by its web address, not by the server.
fn remote_file_name(address: &str) -> String {
    format!("web-{}", crate::ids::file_key(address))
}

fn cover_path(dir: &Path, id: &str, size: u32) -> PathBuf {
    let remote = id.starts_with("https://") || id.starts_with("http://");
    dir.join(if remote { remote_file_name(id) } else { file_name(id, size) })
}

/// Reads a cover file from the disk cache, downloading it first if needed. An `id` that's a
/// web address (the cover of an album that isn't in the library) is fetched from there.
fn cover_file(client: &Client, dir: &Path, id: &str, size: u32) -> Result<(Vec<u8>, PathBuf), Miss> {
    let remote = id.starts_with("https://") || id.starts_with("http://");
    let path = cover_path(dir, id, size);
    let (lock, done) = &IN_FLIGHT;
    {
        let mut busy = lock.lock().unwrap();
        loop {
            if let Ok(bytes) = fs::read(&path) {
                return Ok((bytes, path));
            }
            let set = busy.get_or_insert_with(HashSet::new);
            if set.insert(path.clone()) {
                break;
            }
            // Someone else is already fetching this file: wait for them to finish.
            busy = done.wait(busy).unwrap();
        }
    }
    let fetched = if id.starts_with("https://") {
        client.outside_picture(id)
    } else if remote {
        client.fetch_bytes(id, MOST_BYTES)
    } else {
        client.cover(id, size)
    };
    if let Ok(bytes) = &fetched {
        let _ = crate::config::write_in_passing(&path, bytes);
    }
    if let Some(set) = lock.lock().unwrap().as_mut() {
        set.remove(&path);
    }
    done.notify_all();
    match fetched {
        Ok(bytes) => Ok((bytes, path)),
        Err(ApiError::Server { code: 70, .. }) => Err(Miss::NoPicture),
        Err(_) => Err(Miss::Later),
    }
}

fn decode(client: &Client, dir: &Path, id: &str, source: u32) -> Result<image::DynamicImage, Miss> {
    let (bytes, path) = cover_file(client, dir, id, source)?;
    image::load_from_memory(&bytes).map_err(|_| {
        let _ = fs::remove_file(&path);
        Miss::Later
    })
}

fn decode_cached(dir: &Path, id: &str, source: u32) -> Result<image::DynamicImage, Miss> {
    let path = cover_path(dir, id, source);
    let bytes = fs::read(&path).map_err(|_| Miss::Later)?;
    image::load_from_memory(&bytes).map_err(|_| {
        let _ = fs::remove_file(&path);
        Miss::Later
    })
}

/// The picture `id`. The server is asked for its own first: what somebody gave a playlist there is
/// the playlist's picture. Only where it has none is a playlist's drawn from its songs' covers,
/// and from as many as can be had while it can't be asked. The turn is that of those covers.
fn load_any(client: &Client, dir: &Path, id: &str, size: CoverSize, playlists: &Playlists) -> (Option<u64>, Result<Loaded, Miss>) {
    fn check_away(client: &Client, away: &mut bool, pinged: &mut bool) {
        if !*pinged {
            *pinged = true;
            *away = client.ping().is_err();
        }
    }
    let Some(mut own) = playlists.get(id) else { return (None, load(client, dir, id, size)) };
    let (mut later, mut away, mut pinged) = (false, false, false);
    if !own.server_has_none(NONE_FOR) {
        match load(client, dir, id, size) {
            Err(Miss::NoPicture) => playlists.none(id),
            Err(Miss::Later) => {
                later = true;
                check_away(client, &mut away, &mut pinged);
            }
            theirs => return (Some(own.turn), theirs),
        }
    }
    // (The copy of its songs kept on this PC may have been read meanwhile.)
    own = playlists.get(id).unwrap_or(own);
    // Once more if it changed, or its kept copy was read, while the server was asked.
    for _ in 0..2 {
        if later || own.sure {
            break;
        }
        match client.playlist(&own.id) {
            Ok(playlist) => own = playlists.read(id, own.turn, &playlist).unwrap_or(own),
            Err(ApiError::Server { code: 70, .. }) => return (Some(own.turn), Err(Miss::NoPicture)),
            Err(_) => {
                later = true;
                away = true;
            }
        }
    }
    later |= !own.sure;
    let (mut tiles, mut first) = (Vec::new(), "");
    for cover in &own.covers {
        let tile = if away { decode_cached(dir, cover, MEDIUM) } else { decode(client, dir, cover, MEDIUM) };
        match tile {
            Ok(tile) => {
                if tiles.is_empty() {
                    first = cover;
                }
                tiles.push(tile);
            }
            Err(Miss::NoPicture) => continue,
            Err(Miss::Later) => {
                later = true;
                check_away(client, &mut away, &mut pinged);
            }
        }
        if tiles.len() == playlist_art::PLACES {
            break;
        }
    }
    let drawn = match tiles.len() {
        0 => Err(if later { Miss::Later } else { Miss::NoPicture }),
        // (As sharp as the album's own; disk-only once the server couldn't be reached.)
        1 if away => {
            let source = size.source();
            let (decoded, fallback) = if source != MEDIUM && !first.starts_with("https://") && !first.starts_with("http://") {
                match decode_cached(dir, first, source) {
                    Ok(decoded) => (decoded, false),
                    Err(_) => (tiles.pop().unwrap(), true),
                }
            } else {
                (tiles.pop().unwrap(), false)
            };
            Ok(finished(decoded, size, fallback))
        }
        1 => load(client, dir, first, size),
        _ => Ok(finished(playlist_art::drawn(&tiles, size.edge()), size, false)),
    };
    let drawn = drawn.map(|mut loaded| {
        loaded.made = true;
        if later {
            loaded.upgrade_pending = true;
            loaded.edge = 0;
        }
        loaded
    });
    (Some(own.turn), drawn)
}

fn load(client: &Client, dir: &Path, id: &str, size: CoverSize) -> Result<Loaded, Miss> {
    let source = size.source();
    let old_source = size.old_source();
    let (decoded, fallback) = match decode(client, dir, id, source) {
        Ok(decoded) => (decoded, false),
        Err(Miss::Later) if source != old_source && !id.starts_with("https://") && !id.starts_with("http://") =>
            (decode(client, dir, id, old_source)?, true),
        Err(why) => return Err(why),
    };
    Ok(finished(decoded, size, fallback))
}

/// A picture as it is held in memory. `fallback`: from a smaller file than was wanted.
fn finished(decoded: image::DynamicImage, size: CoverSize, fallback: bool) -> Loaded {
    let tint = dominant_colour(&decoded);
    let previous_bytes = size.previous_bytes(decoded.width(), decoded.height());
    let (width, height) = size.dimensions(decoded.width(), decoded.height());
    let mut rgba = decoded.into_rgba8();
    for pixel in rgba.pixels_mut() {
        let alpha = u16::from(pixel.0[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    if (width, height) != rgba.dimensions() {
        rgba = image::imageops::resize(&rgba, width, height, image::imageops::FilterType::Lanczos3);
        for pixel in rgba.pixels_mut() {
            let alpha = pixel.0[3];
            for channel in &mut pixel.0[..3] {
                *channel = (*channel).min(alpha);
            }
        }
    }
    let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), width, height);
    let footprint = Footprint { bytes: pixels.as_bytes().len(), previous_bytes };
    let upgrade_pending = fallback && width.min(height) < size.edge();
    let edge = if upgrade_pending { width.min(height) } else { size.edge() };
    Loaded { pixels, tint, footprint, edge, upgrade_pending, made: false }
}

/// A cover as 64 by 64 plain colours, for a Jam's page: its middle, if it is not square.
pub fn small(client: &Client, dir: &Path, id: &str) -> Option<[u8; 64 * 64 * 3]> {
    let decoded = decode(client, dir, id, CoverSize::new(64, 64).source()).ok()?;
    let small = decoded.resize_to_fill(64, 64, image::imageops::FilterType::Triangle).to_rgb8();
    small.into_raw().try_into().ok()
}

/// Makes sure a cover is in the disk cache and returns where. Used for the Windows media
/// overlay, and to keep artwork for downloaded songs.
pub fn ensure_file(client: &Client, dir: &Path, id: &str) -> Option<PathBuf> {
    cover_file(client, dir, id, MEDIUM).ok().map(|(_, path)| path)
}

/// A representative colour for the artwork, weighted towards its vivid pixels and adjusted so
/// white text stays readable on top of it.
fn dominant_colour(image: &image::DynamicImage) -> [u8; 3] {
    let step = (image.width().max(image.height()) / 32).max(1) as usize;
    let (mut r, mut g, mut b, mut weight) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for y in (0..image.height()).step_by(step) {
        for x in (0..image.width()).step_by(step) {
            let p = image.get_pixel(x, y).0;
            let (pr, pg, pb) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
            let max = pr.max(pg).max(pb);
            let min = pr.min(pg).min(pb);
            let saturation = if max > 0.0 { (max - min) / max } else { 0.0 };
            let w = 0.05 + saturation * max;
            r += pr * w;
            g += pg * w;
            b += pb * w;
            weight += w;
        }
    }
    if weight <= 0.0 {
        return [0x3a, 0x30, 0x52];
    }
    let (r, g, b) = (r / weight, g / weight, b / weight);
    // Pull the brightness into a mid band: dark enough for text, bright enough to read as colour.
    let max = r.max(g).max(b).max(0.001);
    let target = max.clamp(0.42, 0.72);
    let scale = target / max;
    [(r * scale * 255.0) as u8, (g * scale * 255.0) as u8, (b * scale * 255.0) as u8]
}

/// Deletes the oldest files in a cache folder once it outgrows `budget` bytes.
pub fn trim_disk(dir: &Path, budget: u64) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            meta.is_file().then(|| (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= budget {
        return;
    }
    files.sort_unstable_by_key(|f| f.0);
    for (_, size, path) in files {
        if total <= budget * 3 / 4 {
            break;
        }
        if fs::remove_file(path).is_ok() {
            total -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cover_stays_visible_when_the_window_grows_shrinks_or_changes_scale() {
        let covers = Covers::new(PathBuf::new());
        let key = ("album".to_owned(), MEDIUM);
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::new(192, 192);
        covers.cache.borrow_mut().insert(key.clone(), Entry {
            image: Image::from_rgba8(pixels), edge: 192, footprint: Footprint::default(), used: 0, made: None,
        });
        for (edge, ready) in [(190, true), (193, false), (180, true), (240, false)] {
            let size = CoverSize::new(edge, 200);
            let (image, already_large_enough) = covers.remembered(&key, size, 1);
            assert_eq!(image.size().width, 192);
            assert_eq!(already_large_enough, ready);
        }
        let size = CoverSize::new(420, 440);
        let (image, ready) = covers.remembered(&("album".into(), size.bucket()), size, 2);
        assert_eq!(image.size().width, 192);
        assert!(!ready);
    }

    #[test]
    fn decoded_bytes_are_counted_while_the_same_number_of_covers_stays_ready() {
        let dir = std::env::temp_dir().join(format!("nexus-covers-weight-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file_name("al-1", MEDIUM));
        image::RgbImage::from_pixel(320, 320, image::Rgb([40, 90, 130]))
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        let client = Client::new("http://127.0.0.1:9", "tester", "");

        let grid = load(&client, &dir, "al-1", CoverSize::new(192, 200)).unwrap();
        let album = load(&client, &dir, "al-1", CoverSize::new(232, 232)).unwrap();
        assert_eq!(grid.pixels.width(), 192);
        assert_eq!(album.pixels.width(), 256);
        assert_eq!(grid.footprint.bytes, 192 * 192 * 4);
        assert_eq!(album.footprint.bytes, 256 * 256 * 4);
        assert_eq!(grid.footprint.previous_bytes, 320 * 320 * 4);
        assert_eq!(grid.footprint.previous_bytes, album.footprint.previous_bytes);

        image::RgbImage::from_pixel(640, 640, image::Rgb([40, 90, 130]))
            .save_with_format(dir.join(file_name("al-1", 640)), image::ImageFormat::Png)
            .unwrap();
        let hidpi = load(&client, &dir, "al-1", CoverSize::new(366, 400)).unwrap();
        assert_eq!(hidpi.footprint.bytes, 384 * 384 * 4);
        assert_eq!(hidpi.footprint.previous_bytes, grid.footprint.previous_bytes);
        assert_eq!(grid.tint, album.tint);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn eviction_keeps_the_same_count_even_when_large_images_cost_more() {
        for edge in [192, 384] {
            let covers = Covers::new(PathBuf::new());
            let mut usage = Footprint::default();
            let image = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::new(edge, edge));
            let footprint = Footprint { bytes: edge as usize * edge as usize * 4, previous_bytes: 320 * 320 * 4 };
            for i in 0..164 {
                covers.cache.borrow_mut().insert((i.to_string(), MEDIUM), Entry {
                    image: image.clone(), edge, footprint, used: i, made: None,
                });
                usage.bytes += footprint.bytes;
                usage.previous_bytes += footprint.previous_bytes;
            }
            covers.usage.set(usage);
            covers.evict();
            assert_eq!(covers.cache.borrow().len(), 122);
            assert_eq!(covers.usage.get().bytes, footprint.bytes * 122);
        }
    }

    #[test]
    fn a_larger_source_can_replace_a_disk_fallback() {
        let dir = std::env::temp_dir().join(format!("nexus-cover-upgrade-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let save = |edge| {
            image::RgbImage::from_pixel(edge, edge, image::Rgb([40, 90, 130]))
                .save_with_format(dir.join(file_name("al-1", edge)), image::ImageFormat::Png)
                .unwrap();
        };
        let client = Client::new("http://127.0.0.1:9", "tester", "");
        let size = CoverSize::new(680, 800);
        let covers = Covers::new(dir.clone());
        let key = ("al-1".to_owned(), size.bucket());

        save(640);
        let fallback = load(&client, &dir, &key.0, size).unwrap();
        assert!(fallback.upgrade_pending);
        assert_eq!(fallback.edge, 640);
        covers.cache.borrow_mut().insert(key.clone(), Entry {
            image: Image::from_rgba8_premultiplied(fallback.pixels),
            edge: fallback.edge,
            footprint: fallback.footprint,
            used: 0,
            made: None,
        });
        let (image, ready) = covers.remembered(&key, size, 1);
        assert_eq!(image.size().width, 640);
        assert!(!ready);

        save(1280);
        let larger = load(&client, &dir, &key.0, size).unwrap();
        assert!(!larger.upgrade_pending);
        assert_eq!(larger.edge, size.edge());
        assert_eq!(larger.pixels.width(), size.edge());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// What has no picture is asked about once, in one size, and rests longer than a picture that
    /// couldn't be had.
    #[test]
    fn no_picture_is_one_question() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked = Arc::new(AtomicUsize::new(0));
        let seen = asked.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            seen.fetch_add(1, Ordering::SeqCst);
            crate::subsonic::fake::failed(stream, if target.contains("id=none") { 70 } else { 0 });
        });
        let dir = std::env::temp_dir().join(format!("nexus-covers-none-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let client = Client::new(&address, "someone", "secret");
        let size = CoverSize::new(700, 700);
        assert_ne!(size.source(), size.old_source(), "a size with a second one to fall back on");
        assert_eq!(load(&client, &dir, "none", size).err(), Some(Miss::NoPicture));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(load(&client, &dir, "trouble", size).err(), Some(Miss::Later));
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert!(Miss::NoPicture.rest() > Miss::Later.rest());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A music server with a playlist `mine` of songs with these covers, each a colour, and no
    /// picture under any other name; and all it was asked.
    fn with_playlist(covers: &'static [&'static str]) -> (Client, PathBuf, std::sync::Arc<Mutex<Vec<String>>>) {
        with_playlist_while(covers, || ())
    }

    /// As `with_playlist`; `meanwhile` happens each time the server is being asked for the songs.
    fn with_playlist_while(covers: &'static [&'static str], meanwhile: impl Fn() + Send + Sync + 'static) -> (Client, PathBuf, std::sync::Arc<Mutex<Vec<String>>>) {
        use crate::subsonic::fake;
        let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let address = fake::server(move |target, _, stream| {
            let id = target.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default().to_string();
            seen.lock().unwrap().push(format!("{} {id}", target.split(['/', '?']).nth(2).unwrap_or_default()));
            if target.starts_with("/rest/getPlaylist?") {
                meanwhile();
                let songs: Vec<String> = covers.iter().enumerate().map(|(n, cover)| format!(r#"{{"id":"s{n}","title":"T","coverArt":"{cover}"}}"#)).collect();
                return fake::ok(stream, &format!(r#""playlist":{{"id":"mine","name":"Mine","songCount":{},"entry":[{}]}}"#, songs.len(), songs.join(",")));
            }
            match colour(&id) {
                Some(colour) => fake::picture(stream, colour),
                None => fake::failed(stream, 70),
            }
        });
        let dir = std::env::temp_dir().join(format!("nexus-covers-playlist-{}-{}", std::process::id(), fastrand::u64(..)));
        fs::create_dir_all(&dir).unwrap();
        (Client::new(&address, "someone", "secret"), dir, asked)
    }

    fn colour(id: &str) -> Option<[u8; 3]> {
        Some(match id {
            "red" => [200, 0, 0],
            "green" => [0, 200, 0],
            "blue" => [0, 0, 200],
            "grey" => [90, 90, 90],
            "white" => [240, 240, 240],
            _ => return None,
        })
    }

    /// The playlist `mine` as it is listed, and as it is read with the other figures.
    fn mine(cover: &str, songs: u32, changed: &str) -> crate::subsonic::Playlist {
        crate::subsonic::Playlist { id: "mine".into(), cover_art: cover.into(), song_count: songs, changed: changed.into(), ..Default::default() }
    }

    fn listed(cover: &str, songs: u32) -> Playlists {
        let playlists = Playlists::default();
        playlists.listed(&[mine(cover, songs, "first")]);
        playlists
    }

    /// The colours top left, top right, bottom left and bottom right.
    fn corners(loaded: &Loaded) -> [[u8; 3]; 4] {
        let (width, height) = (loaded.pixels.width(), loaded.pixels.height());
        let at = |x: u32, y: u32| {
            let pixel = loaded.pixels.as_slice()[(y * width + x) as usize];
            [pixel.r, pixel.g, pixel.b]
        };
        let (x, y) = (width / 4, height / 4);
        [at(x, y), at(3 * x, y), at(x, 3 * y), at(3 * x, 3 * y)]
    }

    /// Navidrome made a playlist's picture of its covers. Aurral makes none.
    #[test]
    fn a_playlist_without_a_picture_gets_one_of_its_first_covers() {
        let (client, dir, asked) = with_playlist(&["red", "red", "", "none", "green", "red", "blue", "grey", "white"]);
        let playlists = listed("mine", 9);
        let (turn, drawn) = load_any(&client, &dir, "mine", CoverSize::new(64, 48), &playlists);
        let drawn = drawn.unwrap();
        assert!(drawn.made && !drawn.upgrade_pending && drawn.edge == 64);
        assert_eq!(corners(&drawn), ["red", "green", "blue", "grey"].map(|name| colour(name).unwrap()));
        assert_eq!(turn, playlists.turn("mine"));
        assert_eq!(*asked.lock().unwrap(), [
            "getCoverArt mine", "getPlaylist mine", "getCoverArt red", "getCoverArt none", "getCoverArt green", "getCoverArt blue", "getCoverArt grey",
        ]);
        // On its page, larger: only what the server has no cover of is asked for again.
        let (_, page) = load_any(&client, &dir, "mine", CoverSize::new(232, 232), &playlists);
        assert_eq!(page.unwrap().pixels.width(), 256);
        assert_eq!(asked.lock().unwrap()[7..], ["getCoverArt none"]);
        // Nothing of it is kept on disk but the songs' covers.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        // With the server gone it is drawn from those; and asked for again once it is back.
        let gone = Client::new("http://127.0.0.1:9", "someone", "secret");
        let kept = listed("mine", 9);
        kept.songs(&mine("mine", 9, "first"), &client.playlist("mine").unwrap().songs, false);
        let (_, away) = load_any(&gone, &dir, "mine", CoverSize::new(64, 48), &kept);
        let away = away.unwrap();
        assert!(away.made && away.upgrade_pending && away.edge == 0);
        assert_eq!(corners(&away), corners(&drawn));
        let _ = fs::remove_dir_all(&dir);
    }

    /// At a start the copy of a playlist kept here is read from disk while the server is asked.
    #[test]
    fn a_kept_copy_read_while_the_server_is_asked_is_not_drawn_as_the_playlist_of_now() {
        let old: Vec<_> = ["red", "green"].map(|cover| crate::subsonic::Song { cover_art: cover.into(), ..Default::default() }).into();
        let playlists = listed("mine", 1);
        let (known, kept) = (playlists.clone(), old.clone());
        let (client, dir, asked) = with_playlist_while(&["blue"], move || { known.songs(&mine("mine", 2, "before"), &kept, false); });
        let (turn, drawn) = load_any(&client, &dir, "mine", CoverSize::new(64, 48), &playlists);
        let drawn = drawn.unwrap();
        assert_eq!(corners(&drawn), [colour("blue").unwrap(); 4]);
        assert!(!drawn.upgrade_pending && turn == playlists.turn("mine"));
        assert_eq!(asked.lock().unwrap().iter().filter(|call| *call == "getPlaylist mine").count(), 2);
        let _ = fs::remove_dir_all(&dir);

        // Another change each time it is asked: what is known is drawn, and asked for again soon.
        let playlists = listed("mine", 1);
        playlists.songs(&mine("mine", 2, "before"), &old, false);
        let (known, songs) = (playlists.clone(), Mutex::new(1));
        let (client, dir, asked) = with_playlist_while(&["blue"], move || {
            let mut songs = songs.lock().unwrap();
            *songs += 2;
            known.listed(&[mine("mine", *songs, "first")]);
        });
        let (_, drawn) = load_any(&client, &dir, "mine", CoverSize::new(64, 48), &playlists);
        let drawn = drawn.unwrap();
        assert!(drawn.made && drawn.upgrade_pending && drawn.edge == 0);
        assert_eq!(corners(&drawn), ["red", "green", "green", "red"].map(|name| colour(name).unwrap()));
        assert_eq!(asked.lock().unwrap().iter().filter(|call| *call == "getPlaylist mine").count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_playlists_own_picture_wins_and_one_of_one_album_has_its_cover() {
        // Somebody gave it one in Aurral: its songs are not even asked for.
        let (client, dir, asked) = with_playlist(&["red", "green"]);
        let (_, theirs) = load_any(&client, &dir, "white", CoverSize::new(64, 48), &listed("white", 2));
        let theirs = theirs.unwrap();
        assert!(!theirs.made);
        assert_eq!(corners(&theirs), [colour("white").unwrap(); 4]);
        assert_eq!(*asked.lock().unwrap(), ["getCoverArt white"]);
        let _ = fs::remove_dir_all(&dir);

        let (client, dir, asked) = with_playlist(&["blue", "blue", "blue"]);
        let (_, one) = load_any(&client, &dir, "mine", CoverSize::new(400, 400), &listed("mine", 3));
        assert_eq!(corners(&one.unwrap()), [colour("blue").unwrap(); 4]);
        assert_eq!(asked.lock().unwrap().len(), 4, "the cover once more, in the size of an album's page");
        let _ = fs::remove_dir_all(&dir);

        // No songs, or none with a cover: the plain sign, as before.
        for covers in [&[][..], &["", "none"][..]] {
            let (client, dir, _) = with_playlist(covers);
            let (_, nothing) = load_any(&client, &dir, "mine", CoverSize::new(64, 48), &listed("mine", covers.len() as u32));
            assert_eq!(nothing.err(), Some(Miss::NoPicture));
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_cover_cut_short_is_not_shown_and_is_fetched_again() {
        let dir = std::env::temp_dir().join(format!("nexus-covers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // (Never asked: the file is read first.)
        let client = Client::new("http://127.0.0.1:9", "tester", "a password");
        // Written beside its place and renamed, not flushed: after a power cut the name can
        // hold nothing, or part of a picture. Either is no picture: not shown, and taken
        // away, so the next look fetches it again.
        for cut in [&b""[..], &b"\xff\xd8\xff\xe0\x00\x10JFIF"[..]] {
            let path = dir.join(file_name("al-1", MEDIUM));
            fs::write(&path, cut).unwrap();
            assert_eq!(load(&client, &dir, "al-1", CoverSize::new(192, 200)).err(), Some(Miss::Later));
            assert!(!path.exists());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// AT4: when the music server is away (not Offline mode), a playlist's picture stops asking
    /// the server after the first cover that couldn't be had and draws whatever covers are on
    /// disk instead of trying up to eight covers in turn.
    #[test]
    fn a_playlist_picture_stops_asking_a_failing_server_after_the_first_miss() {
        use std::io::Write;
        let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            let endpoint = target.split(['/', '?']).nth(2).unwrap_or_default();
            let id = target.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default();
            seen.lock().unwrap().push(if id.is_empty() { endpoint.to_string() } else { format!("{endpoint} {id}") });
            let _ = write!(stream, "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        let dir = std::env::temp_dir().join(format!("nexus-covers-away-{}-{}", std::process::id(), fastrand::u64(..)));
        fs::create_dir_all(&dir).unwrap();
        let client = Client::new(&address, "someone", "secret");
        let playlists = listed("mine", 8);
        playlists.none("mine");
        let songs: Vec<_> = (0..8)
            .map(|n| crate::subsonic::Song { id: format!("s{n}"), cover_art: format!("c{n}"), ..Default::default() })
            .collect();
        playlists.songs(&mine("mine", 8, "first"), &songs, true);

        // Only the eighth cover is on disk; requested at album-page size (source != MEDIUM).
        image::RgbImage::from_pixel(64, 64, image::Rgb([0, 0, 200]))
            .save_with_format(dir.join(file_name("c7", MEDIUM)), image::ImageFormat::Png)
            .unwrap();
        let (_, drawn) = load_any(&client, &dir, "mine", CoverSize::new(400, 400), &playlists);
        let drawn = drawn.unwrap();
        assert!(drawn.made && drawn.upgrade_pending && drawn.edge == 0);
        assert_eq!(corners(&drawn), [[0, 0, 200]; 4]);
        assert_eq!(*asked.lock().unwrap(), ["getCoverArt c0", "ping"]);

        // None on disk: still one failed cover fetch and one ping, not eight tries.
        fs::remove_file(dir.join(file_name("c7", MEDIUM))).unwrap();
        asked.lock().unwrap().clear();
        let (_, missing) = load_any(&client, &dir, "mine", CoverSize::new(64, 48), &playlists);
        assert_eq!(missing.err(), Some(Miss::Later));
        assert_eq!(*asked.lock().unwrap(), ["getCoverArt c0", "ping"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// AT4 MUST 1: if the music server answers `ping`, one failing cover (e.g. an outside host
    /// or single 500) must not stop the remaining covers from being fetched, and `ping` is only
    /// sent once per playlist picture load.
    #[test]
    fn a_single_failing_cover_while_the_server_is_up_still_fetches_the_other_covers() {
        use std::io::Write;
        use crate::subsonic::fake;
        let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let address = fake::server(move |target, _, stream| {
            let endpoint = target.split(['/', '?']).nth(2).unwrap_or_default();
            let id = target.split(['?', '&']).find_map(|part| part.strip_prefix("id=")).unwrap_or_default();
            seen.lock().unwrap().push(if id.is_empty() { endpoint.to_string() } else { format!("{endpoint} {id}") });
            if endpoint == "ping" {
                return fake::ok(stream, "");
            }
            match colour(id) {
                Some(rgb) => fake::picture(stream, rgb),
                None => {
                    let _ = write!(stream, "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        });
        let dir = std::env::temp_dir().join(format!("nexus-covers-one-fail-{}-{}", std::process::id(), fastrand::u64(..)));
        fs::create_dir_all(&dir).unwrap();
        let client = Client::new(&address, "someone", "secret");
        let playlists = listed("mine", 6);
        playlists.none("mine");
        let covers = ["bad0", "bad1", "red", "green", "blue", "grey"];
        let songs: Vec<_> = covers
            .iter()
            .enumerate()
            .map(|(n, cover)| crate::subsonic::Song { id: format!("s{n}"), cover_art: (*cover).into(), ..Default::default() })
            .collect();
        playlists.songs(&mine("mine", 6, "first"), &songs, true);

        let (_, drawn) = load_any(&client, &dir, "mine", CoverSize::new(64, 48), &playlists);
        let drawn = drawn.unwrap();
        assert!(drawn.made && drawn.upgrade_pending && drawn.edge == 0);
        assert_eq!(corners(&drawn), ["red", "green", "blue", "grey"].map(|name| colour(name).unwrap()));
        let calls = asked.lock().unwrap().clone();
        assert_eq!(calls.iter().filter(|call| *call == "ping").count(), 1, "ping once per playlist load: {calls:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}
