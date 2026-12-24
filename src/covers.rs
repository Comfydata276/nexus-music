//! Cover art: fetched once, kept on disk, decoded off the UI thread and held in a bounded
//! in-memory cache.
//!
//! The interface asks for art from inside property bindings, so `get` must answer at once.
//! A miss lends whatever copy is ready and starts a load. When the new picture arrives it bumps `Covers.rev`,
//! which makes every binding that reads it ask again.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use image::GenericImageView;
use nexus_core::cover::{CoverSize, FALLBACK_BUCKETS, MEDIUM};
use slint::{Color, ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::controller::{Controller, post};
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
}

pub struct Covers {
    dir: PathBuf,
    cache: RefCell<HashMap<Key, Entry>>,
    usage: Cell<Footprint>,
    trace_usage: bool,
    clock: Cell<u64>,
    pending: RefCell<HashSet<Key>>,
    /// Pictures that couldn't be fetched, when, and why not: each is left alone for a while
    /// (`Miss::rest`).
    failed: RefCell<HashMap<Key, (Instant, Miss)>>,
    tints: RefCell<HashMap<String, Color>>,
    bump: slint::Timer,
    bump_queued: Cell<bool>,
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
            pending: RefCell::default(),
            failed: RefCell::default(),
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
        let resting = self.failed.borrow().get(&key).is_some_and(|(at, why)| at.elapsed() < why.rest());
        if !resting && let Some(client) = ctl.client()
            && self.pending.borrow_mut().insert(key.clone())
        {
            let dir = self.dir.clone();
            ctl.art_pool.spawn(move || {
                let loaded = load(&client, &dir, &key.0, size);
                post(move |ctl| ctl.covers.finish(ctl, key, loaded));
            });
        }
        picture
    }

    fn remembered(&self, key: &Key, size: CoverSize, now: u64) -> (Image, bool) {
        let mut cache = self.cache.borrow_mut();
        if let Some(entry) = cache.get_mut(key).filter(|entry| entry.edge >= size.edge()) {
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

    fn finish(&self, ctl: &Controller, key: Key, loaded: Result<Loaded, Miss>) {
        self.pending.borrow_mut().remove(&key);
        match loaded {
            Ok(loaded) => {
                let [r, g, b] = loaded.tint;
                self.tints.borrow_mut().insert(key.0.clone(), Color::from_rgb_u8(r, g, b));
                let entry = Entry {
                    image: Image::from_rgba8_premultiplied(loaded.pixels),
                    edge: loaded.edge,
                    footprint: loaded.footprint,
                    used: self.clock.get(),
                };
                if loaded.upgrade_pending {
                    self.failed.borrow_mut().insert(key.clone(), (Instant::now(), Miss::Later));
                    slint::Timer::single_shot(RETRY_AFTER, || {
                        crate::controller::with(|ctl| ctl.covers.redraw(ctl));
                    });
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
                self.failed.borrow_mut().insert(key, (Instant::now(), why));
            }
        }
        self.redraw(ctl);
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
                crate::controller::with(|ctl| ctl.covers.bump_queued.set(false));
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

/// Reads a cover file from the disk cache, downloading it first if needed. An `id` that's a
/// web address (the cover of an album that isn't in the library) is fetched from there.
fn cover_file(client: &Client, dir: &Path, id: &str, size: u32) -> Result<(Vec<u8>, PathBuf), Miss> {
    let remote = id.starts_with("https://") || id.starts_with("http://");
    let path = dir.join(if remote { remote_file_name(id) } else { file_name(id, size) });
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

fn load(client: &Client, dir: &Path, id: &str, size: CoverSize) -> Result<Loaded, Miss> {
    let source = size.source();
    let old_source = size.old_source();
    let (decoded, fallback) = match decode(client, dir, id, source) {
        Ok(decoded) => (decoded, false),
        Err(Miss::Later) if source != old_source && !id.starts_with("https://") && !id.starts_with("http://") =>
            (decode(client, dir, id, old_source)?, true),
        Err(why) => return Err(why),
    };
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
    Ok(Loaded { pixels, tint, footprint, edge, upgrade_pending })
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
            image: Image::from_rgba8(pixels), edge: 192, footprint: Footprint::default(), used: 0,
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
                    image: image.clone(), edge, footprint, used: i,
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
        let client = Client::from_pair(&address, "someone", "salt", "token");
        let size = CoverSize::new(420, 440);
        assert_ne!(size.source(), size.old_source(), "a size with a second one to fall back on");
        assert_eq!(load(&client, &dir, "none", size).err(), Some(Miss::NoPicture));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!(load(&client, &dir, "trouble", size).err(), Some(Miss::Later));
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert!(Miss::NoPicture.rest() > Miss::Later.rest());
        let _ = fs::remove_dir_all(&dir);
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
}
