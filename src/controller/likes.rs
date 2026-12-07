//! Likes and unlikes of songs made here, on their way to the music server (C59 closing round,
//! A1).
//!
//! What to send, when, and what a result means are decided in `nexus_core::likes`; here the
//! writes and checks are made, and the hearts and lists drawn:
//!
//! * a press shows at once (the heart, and Liked songs as kept and on screen), and a quiet sign
//!   beside the heart says it has not reached the server yet;
//! * the presses for one song reach the server one at a time and in order, so the last press is
//!   what the server ends with;
//! * a refusal of an older press never undoes a newer one; a refusal of the newest press puts
//!   every heart and list back, and the person is told once;
//! * a write whose result is not known is checked against the server before anything more is
//!   sent; meanwhile, and while offline, the newest press is written down (the file of what
//!   waits) so a restart keeps it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nexus_core::likes::{Act, Likes, Outcome};

use super::Controller;
use super::own_lists::LIKED;
use crate::config::Durable;
use crate::offline::Pending;
use crate::subsonic::{ApiError, Song};

#[derive(Default)]
pub struct LikeLedger {
    likes: RefCell<Likes>,
    /// Each pending song's newest press.
    presses: RefCell<HashMap<String, Press>>,
    /// The words of the last refusal, to tell the person.
    refusal: RefCell<Option<String>>,
}

#[derive(Clone)]
pub(crate) struct Press {
    /// As written down: for the recap, and the file of what waits.
    pub(crate) change: Pending,
    /// The song, to draw it in Liked songs (None for a press read back at start-up).
    pub(crate) song: Option<Song>,
    /// Written down in the file of what waits (offline, or its result was not known).
    pub(crate) held: bool,
}

impl Controller {
    /// The person pressed the hearts of `songs`, asking for `liked`.
    pub(crate) fn press_likes(self: &Rc<Self>, songs: &[Song], liked: bool) {
        let offline = self.is_offline();
        let mut acts = Vec::new();
        for song in songs {
            let id = song.id.clone();
            self.likes.presses.borrow_mut().insert(id.clone(), Press {
                change: Pending::star("id", id.clone(), liked),
                song: Some(song.clone()),
                held: false,
            });
            acts.extend(self.likes.likes.borrow_mut().press(&id, liked, offline));
            self.apply_star("id", &id, liked);
            self.liked_here(&id, liked, Some(song));
        }
        // Lists of liked albums are out of date (Liked songs holds songs only).
        self.invalidate("albums:");
        self.like_acts(acts);
    }

    /// Whether the server is not yet known to have the newest press for the song `id`.
    pub(crate) fn like_pending(&self, id: &str) -> bool {
        self.likes.likes.borrow().pending(id)
    }

    /// The pending presses, newest per song, with the song where known: what Liked songs shows
    /// over any reading of it.
    pub(crate) fn pending_likes(&self) -> Vec<(String, bool, Option<Song>)> {
        let presses = self.likes.presses.borrow();
        self.likes.likes.borrow().owed().into_iter()
            .map(|(id, liked)| {
                let song = presses.get(&id).and_then(|press| press.song.clone());
                (id, liked, song)
            })
            .collect()
    }

    /// The presses written down, to keep in the file of what waits.
    pub(crate) fn held_likes(&self) -> Vec<Pending> {
        let mut held: Vec<(String, Pending)> = self.likes.presses.borrow().iter()
            .filter(|(_, press)| press.held)
            .map(|(id, press)| (id.clone(), press.change.clone()))
            .collect();
        held.sort_by(|a, b| a.0.cmp(&b.0));
        held.into_iter().map(|(_, change)| change).collect()
    }

    /// A press written down before (read back with the account): held until the server is
    /// there, and checked against it then. Its heart shows it meanwhile.
    pub(crate) fn restore_like(&self, change: Pending) {
        let Pending::Star { id, starred, .. } = &change else { return };
        self.likes.likes.borrow_mut().restore(id, *starred);
        self.stars.borrow_mut().insert(id.clone(), *starred);
        self.likes.presses.borrow_mut().insert(id.clone(), Press { change: change.clone(), song: None, held: true });
    }

    /// The account is being left: every press not yet known to be on the server is written
    /// down under it (checked against the server at its next sign-in), and none is kept.
    pub(crate) fn leave_likes(&self) {
        for press in self.likes.presses.borrow_mut().values_mut() {
            press.held = true;
        }
        self.save_pending(Durable::Flushed);
        self.likes.likes.borrow_mut().forget();
        self.likes.presses.borrow_mut().clear();
    }

    /// The server is there again: what was held is sent, what was not known is checked.
    pub(crate) fn likes_reconnected(self: &Rc<Self>) {
        let acts = self.likes.likes.borrow_mut().reconnected();
        self.like_acts(acts);
    }

    fn like_acts(self: &Rc<Self>, acts: Vec<Act>) {
        let mut save = false;
        let mut backs: Vec<(String, bool, Option<Song>)> = Vec::new();
        let mut signs: Vec<String> = Vec::new();
        for act in acts {
            match act {
                Act::Send { id, write, liked } => {
                    signs.push(id.clone());
                    self.send_like(id, write, liked);
                }
                Act::Check { id } => {
                    signs.push(id.clone());
                    self.check_like(id);
                }
                Act::Hold { id, .. } => {
                    if let Some(press) = self.likes.presses.borrow_mut().get_mut(&id) {
                        press.held = true;
                    }
                    signs.push(id);
                    save = true;
                }
                Act::Settled { id, liked } => {
                    if let Some(press) = self.likes.presses.borrow_mut().remove(&id) {
                        save |= press.held;
                        if matches!(press.change, Pending::Star { starred, .. } if starred == liked) {
                            press.change.record(press.held);
                        }
                    }
                    signs.push(id);
                }
                Act::Back { id, liked } => {
                    let press = self.likes.presses.borrow_mut().remove(&id);
                    if let Some(press) = &press {
                        save |= press.held;
                        press.change.refused();
                    }
                    backs.push((id, liked, press.and_then(|press| press.song)));
                }
            }
        }
        if save {
            self.save_pending(Durable::Flushed);
        }
        for (id, liked, song) in &backs {
            self.apply_star("id", id, *liked);
            self.liked_here(id, *liked, song.as_ref());
        }
        for id in signs.iter().chain(backs.iter().map(|(id, ..)| id)) {
            self.song_like_sign(id);
        }
        if !backs.is_empty() {
            let reason = self.likes.refusal.borrow_mut().take().unwrap_or_default();
            let what = match backs.as_slice() {
                [(_, _, Some(song))] => format!("“{}” couldn't be changed in Liked songs.", song.title),
                [_] => "A song couldn't be changed in Liked songs.".to_string(),
                more => format!("{} songs couldn't be changed in Liked songs.", more.len()),
            };
            self.toast(if reason.is_empty() { what } else { format!("{what} {reason}") });
        }
    }

    fn send_like(self: &Rc<Self>, id: String, write: u64, liked: bool) {
        // A reading of Liked songs asked meanwhile may not have it, and is not taken.
        self.list_changing(LIKED);
        let sent = id.clone();
        self.request(
            move |client| client.set_starred("id", &sent, liked),
            move |ctl, result| {
                ctl.list_changed(LIKED);
                let outcome = match result {
                    Ok(()) => Outcome::Done,
                    Err(error @ ApiError::Server { .. }) if !error.sign_in_refused() => {
                        *ctl.likes.refusal.borrow_mut() = Some(error.to_string());
                        Outcome::Refused
                    }
                    Err(error) => {
                        // Not known whether it was done: written down until it is checked.
                        if let Some(press) = ctl.likes.presses.borrow_mut().get_mut(&id) {
                            press.held = true;
                        }
                        ctl.save_pending(Durable::Flushed);
                        if matches!(error, ApiError::Network(_)) && !ctl.settings.borrow().offline {
                            ctl.set_unreachable(true);
                        }
                        Outcome::Unknown
                    }
                };
                let acts = ctl.likes.likes.borrow_mut().result(&id, write, outcome);
                ctl.like_acts(acts);
            },
        );
    }

    fn check_like(self: &Rc<Self>, id: String) {
        let asked = id.clone();
        self.request(
            move |client| client.song(&asked),
            move |ctl, result| {
                let server = match result {
                    Ok(song) => Some(song.starred.is_some()),
                    // Not on the server: not liked there.
                    Err(ApiError::Server { code: 70, .. }) => Some(false),
                    Err(_) => None,
                };
                let acts = ctl.likes.likes.borrow_mut().checked(&id, server);
                ctl.like_acts(acts);
            },
        );
    }
}
