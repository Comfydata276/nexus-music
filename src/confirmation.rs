//! The wording and decisions used by the desktop's destructive questions.

use crate::controller::{count, storage_size};

pub(crate) enum Message<'a> {
    ClearCache { art: &'a str, songs: &'a str },
    CacheLimit { kept: u64, limit: u64 },
    /// `jam`: a Jam is on, hosted here.
    SignOut { pending: usize, jam: bool },
    ForceOut,
    /// `jams`: the server offers Jams, and keeps what was hosted.
    DeleteHistory { jams: bool },
    DeletePlaylist(&'a str),
    DeleteMix(&'a str),
    DeletePreset(&'a str),
    ReplacePreset(&'a str),
    ReplaceCsv(&'a str),
    ClearLinkedQueue { queued: bool, songs: usize },
    StopDownloads { pending: usize, keep_playlist: bool },
}

impl Message<'_> {
    pub(crate) fn text(self) -> String {
        match self {
            Self::ClearCache { art, songs } => {
                let art = if art.is_empty() { String::new() } else { format!(" ({})", art.replacen("Under ", "under ", 1)) };
                let songs = if songs.is_empty() { String::new() } else { format!(" ({songs})") };
                format!("This clears cached cover art and pages{art} and kept songs{songs}. Downloaded songs stay on this PC and the cache fills again as you use the app.")
            }
            Self::CacheLimit { kept, limit: 0 } => format!(
                "This turns off keeping songs and removes {} of streaming copies. Downloaded songs stay on this PC.",
                storage_size(kept),
            ),
            Self::CacheLimit { kept, limit } => format!(
                "This reduces the kept songs cache from {} to {}, removing streaming copies. Downloaded songs stay on this PC.",
                storage_size(kept), storage_size(limit),
            ),
            Self::SignOut { pending, jam } => {
                let stopped = match pending {
                    0 => ", and playback stops".into(),
                    1 => ", playback stops, and 1 pending download is cancelled".into(),
                    n => format!(", playback stops, and {n} pending downloads are cancelled"),
                };
                let jam = if jam { " The Jam you’re hosting ends too." } else { "" };
                format!("Your saved queue and local recent history are cleared{stopped}. Completed downloads stay on this PC, and pending play uploads can resume when you sign back in.{jam}")
            }
            Self::ForceOut => "This ends that device’s session immediately. This PC stays signed in, and the other device can sign in again.".into(),
            Self::DeleteHistory { jams } => format!(
                "This deletes listening history and app activity, including search words{}, for your account across all your devices.{} This can't be undone. Your library and downloads stay, and backups can retain this history for seven nights.",
                if jams { " and the history of the Jams you hosted" } else { "" },
                if jams { " A Jam that is on ends, if a history of it is being kept." } else { "" },
            ),
            Self::DeletePlaylist(name) => format!("This deletes “{name}” and its song list from your music server. This can't be undone. The songs stay in your library."),
            Self::DeleteMix(name) => format!("This deletes “{name}” and its saved rules. This can't be undone. Your library and playlists stay."),
            Self::DeletePreset(name) => format!("This deletes the saved preset “{name}”. This can't be undone. Your current equaliser settings stay."),
            Self::ReplacePreset(name) => format!("This replaces “{name}” with your current equaliser settings. The previous curve will be lost."),
            Self::ReplaceCsv(file) => format!("This replaces “{file}” with the playlist export. The playlist on your server stays."),
            Self::ClearLinkedQueue { queued, songs } => {
                let part = if queued { "the queue" } else { "what’s next" };
                format!("This removes {} from {part}. The song playing now stays.", count(songs as u32, "song"))
            }
            Self::StopDownloads { pending, keep_playlist } => {
                let keep = if keep_playlist { ", discards their progress and stops keeping this playlist downloaded" }
                    else { " and discards their progress" };
                format!("This stops {pending} pending downloads{keep}. Completed downloads stay on this PC and you can start the downloads again.")
            }
        }
    }
}

/// The positive-cap scan counts completed copies. The Off scan includes pending files too.
pub(crate) fn cache_limit_needs_question(previous_mb: u32, desired_mb: u32, kept: u64) -> bool {
    desired_mb < previous_mb && kept > u64::from(desired_mb) * 1024 * 1024
}

pub(crate) fn download_removal_text(all: bool, copies: usize, bytes: u64, pending: usize, keeps: bool) -> Option<String> {
    let mut acts = Vec::new();
    if copies != 0 {
        acts.push(format!("removes {} ({}) from this PC", count(copies as u32, "song"), storage_size(bytes)));
    }
    if pending != 0 {
        acts.push(format!("cancels {}", count(pending as u32, "download")));
    }
    if keeps {
        acts.push(if all { "stops keeping playlists downloaded" } else { "stops keeping this playlist downloaded" }.into());
    }
    let work = match acts.as_slice() {
        [] => return None,
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, two, three] => format!("{one}, {two} and {three}"),
        _ => unreachable!(),
    };
    let library = if all { "Your library stays on the server and you can download the songs again." }
        else { "The songs stay in your library and you can download them again." };
    Some(format!("This {work}. {library}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    #[test]
    fn removal_names_exactly_the_copies_transfers_and_collections_affected() {
        for all in [false, true] {
            let library = if all { "Your library stays on the server and you can download the songs again." }
                else { "The songs stay in your library and you can download them again." };
            let stop = if all { "stops keeping playlists downloaded" } else { "stops keeping this playlist downloaded" };
            for (copies, bytes, pending, keeps, expected) in [
                (0, 0, 0, false, None),
                (2, 4 * MB, 0, false, Some("removes 2 songs (4 MB) from this PC".into())),
                (0, 0, 3, false, Some("cancels 3 downloads".into())),
                (0, 0, 0, true, Some(stop.into())),
                (1, 4 * MB, 2, false, Some("removes 1 song (4 MB) from this PC and cancels 2 downloads".into())),
                (2, 4 * MB, 0, true, Some(format!("removes 2 songs (4 MB) from this PC and {stop}"))),
                (0, 0, 1, true, Some(format!("cancels 1 download and {stop}"))),
                (2, 4 * MB, 3, true, Some(format!("removes 2 songs (4 MB) from this PC, cancels 3 downloads and {stop}"))),
            ] {
                assert_eq!(download_removal_text(all, copies, bytes, pending, keeps),
                           expected.map(|work: String| format!("This {work}. {library}")));
            }
        }
    }

    #[test]
    fn cache_questions_describe_sizes_and_only_ask_before_eviction() {
        for (art, songs, expected) in [
            ("", "", "This clears cached cover art and pages and kept songs."),
            ("Under 1 MB", "", "This clears cached cover art and pages (under 1 MB) and kept songs."),
            ("", "2 MB", "This clears cached cover art and pages and kept songs (2 MB)."),
            ("Under 1 MB", "2 MB", "This clears cached cover art and pages (under 1 MB) and kept songs (2 MB)."),
        ] {
            assert_eq!(Message::ClearCache { art, songs }.text(),
                       format!("{expected} Downloaded songs stay on this PC and the cache fills again as you use the app."));
        }
        assert_eq!(Message::CacheLimit { kept: 1280 * MB, limit: 0 }.text(),
                   format!("This turns off keeping songs and removes {} of streaming copies. Downloaded songs stay on this PC.", storage_size(1280 * MB)));
        assert_eq!(Message::CacheLimit { kept: 800 * MB, limit: 500 * MB }.text(),
                   "This reduces the kept songs cache from 800 MB to 500 MB, removing streaming copies. Downloaded songs stay on this PC.");
        for (previous, desired, kept, ask) in [
            (2048, 1024, 1024 * MB + 1, true), (2048, 1024, 1024 * MB, false),
            (2048, 1024, 2 * MB, false), (1024, 2048, 3000 * MB, false),
            (1024, 1024, 2000 * MB, false), (1024, 0, 0, false), (1024, 0, 1, true),
        ] {
            assert_eq!(cache_limit_needs_question(previous, desired, kept), ask);
        }
    }

    #[test]
    fn sign_out_names_pending_work_only_when_there_is_some() {
        for (pending, outcome) in [
            (0, ", and playback stops"),
            (1, ", playback stops, and 1 pending download is cancelled"),
            (3, ", playback stops, and 3 pending downloads are cancelled"),
        ] {
            assert_eq!(Message::SignOut { pending, jam: false }.text(), format!(
                "Your saved queue and local recent history are cleared{outcome}. Completed downloads stay on this PC, and pending play uploads can resume when you sign back in."
            ));
        }
        // While a Jam is on, and only then, it is said that it ends too (J5b).
        assert_eq!(Message::SignOut { pending: 0, jam: true }.text(),
            "Your saved queue and local recent history are cleared, and playback stops. Completed downloads stay on this PC, and pending play uploads can resume when you sign back in. The Jam you’re hosting ends too.");
    }

    #[test]
    fn destructive_questions_explain_what_is_lost_and_what_stays() {
        for (message, expected) in [
            (Message::ForceOut, "This ends that device’s session immediately. This PC stays signed in, and the other device can sign in again."),
            (Message::DeleteHistory { jams: true }, "This deletes listening history and app activity, including search words and the history of the Jams you hosted, for your account across all your devices. A Jam that is on ends, if a history of it is being kept. This can't be undone. Your library and downloads stay, and backups can retain this history for seven nights."),
            (Message::DeleteHistory { jams: false }, "This deletes listening history and app activity, including search words, for your account across all your devices. This can't be undone. Your library and downloads stay, and backups can retain this history for seven nights."),
            (Message::DeletePlaylist("Paper"), "This deletes “Paper” and its song list from your music server. This can't be undone. The songs stay in your library."),
            (Message::DeleteMix("Paper"), "This deletes “Paper” and its saved rules. This can't be undone. Your library and playlists stay."),
            (Message::DeletePreset("Paper"), "This deletes the saved preset “Paper”. This can't be undone. Your current equaliser settings stay."),
            (Message::ReplacePreset("Paper"), "This replaces “Paper” with your current equaliser settings. The previous curve will be lost."),
            (Message::ReplaceCsv("Paper.csv"), "This replaces “Paper.csv” with the playlist export. The playlist on your server stays."),
            (Message::ClearLinkedQueue { queued: true, songs: 1 }, "This removes 1 song from the queue. The song playing now stays."),
            (Message::ClearLinkedQueue { queued: false, songs: 3 }, "This removes 3 songs from what’s next. The song playing now stays."),
            (Message::StopDownloads { pending: 2, keep_playlist: false }, "This stops 2 pending downloads and discards their progress. Completed downloads stay on this PC and you can start the downloads again."),
            (Message::StopDownloads { pending: 3, keep_playlist: true }, "This stops 3 pending downloads, discards their progress and stops keeping this playlist downloaded. Completed downloads stay on this PC and you can start the downloads again."),
        ] {
            assert_eq!(message.text(), expected);
        }
    }
}

#[cfg(test)]
mod guard_callers {
    use std::{collections::BTreeMap, fs, path::Path};

    fn read_sources(root: &Path, dir: &Path, sources: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(root.join(dir)).unwrap() {
            let entry = entry.unwrap();
            let path = dir.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                read_sources(root, &path, sources);
            } else if path != Path::new("src/confirmation.rs")
                && path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| matches!(extension, "rs" | "slint"))
            {
                let text = fs::read_to_string(entry.path()).unwrap();
                let normalized = text.chars().filter(|character| !character.is_whitespace()).collect();
                sources.insert(path.to_string_lossy().replace('\\', "/"), normalized);
            }
        }
    }

    #[test]
    fn destructive_deeds_have_only_the_audited_direct_callers() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut sources = BTreeMap::new();
        read_sources(root, Path::new("src"), &mut sources);
        read_sources(root, Path::new("ui"), &mut sources);

        // This is a source tripwire, not a control-flow proof. Counts include the known
        // direct exceptions (single downloads, native picker, incoming clear and tests).
        let audited: &[(&str, &[(&str, usize)])] = &[
            (".clear_cache(", &[("src/controller.rs", 1)]),
            (".apply_cache_limit(", &[("src/controller.rs", 2)]),
            (".remove_all_downloads(", &[("src/downloads.rs", 1)]),
            // Of downloads.rs's three of each, one is a test (C87: not fetched at the next start).
            // (playback.rs's are tests: with no server, a song is dim once its download has gone, or that of
            // another album, unless it has a kept copy.)
            (".remove_downloads(", &[("src/actions.rs", 1), ("src/downloads.rs", 3), ("src/downloads/new_ids_tests.rs", 11), ("src/playback.rs", 2)]),
            (".cancel_downloads(", &[("src/actions.rs", 1), ("src/downloads.rs", 3), ("src/downloads/new_ids_tests.rs", 1)]),
            // The part of a cancel that asks nobody: after a cancel, and where songs that have left a
            // downloaded flow are taken off this PC (`Controller::let_go`, the only removal of
            // downloads without a press); and where a download that is here gets the id of one
            // still to come (`Controller::carry_out`), or a song taken out does (`follow_taken_out`).
            (".stop_downloads(", &[("src/downloads.rs", 1), ("src/downloads/flows.rs", 1), ("src/downloads/new_ids.rs", 1), ("src/downloads/taken_out.rs", 1)]),
            // One download's file itself: `let_go`, and a test (two).
            ("downloads.remove(", &[("src/downloads.rs", 2), ("src/downloads/flows.rs", 1)]),
            (".forget_collections(", &[("src/downloads.rs", 1)]),
            (".delete_playlist(", &[("src/actions.rs", 2)]),
            (".delete_mix(", &[("src/actions.rs", 1)]),
            (".delete_saved_preset(", &[("src/controller.rs", 1)]),
            (".keep_preset(", &[("src/controller.rs", 2)]),
            (".export_playlist_to(", &[("src/actions.rs", 3)]),
            // The press itself, where its check is let go of (C89, no way in), and tests (C61, C89).
            // The stats-reads test signs out while a read is outstanding.
            ("Press::SignOut", &[("src/nexus/signin.rs", 6), ("src/nexus/signin/tests/stats_reads.rs", 1)]),
            ("Press::ForceOut", &[("src/nexus/signin.rs", 1)]),
            ("App.sign-out(", &[("ui/pages.slint", 1)]),
            ("Settings.force-out(", &[("ui/pages.slint", 1)]),
            ("Listening.delete(", &[("ui/listening.slint", 1)]),
            // C61 (K7, L2): the delete's result clears the history of the account it was made
            // for, through `clear_listening_history_of` (the whole clear of what is in hand when
            // it is that account's, or that account's files alone once it is not): done, or done
            // and signed out since. The controller's two are its test (F1: the account in hand,
            // and another account's), and the Jams' one is its test.
            (".clear_history_in_hand(", &[("src/controller.rs", 1)]),
            (".clear_listening_history_of(", &[("src/controller.rs", 2), ("src/controller/jam/past.rs", 1), ("src/listening.rs", 2)]),
            (".clear_upcoming_here(", &[("src/link.rs", 1), ("src/playback.rs", 1)]),
            ("LinkPress::Clear(", &[("src/playback.rs", 2)]),
        ];
        for &(deed, allowed) in audited {
            let found: Vec<_> = sources.iter().filter_map(|(file, source)| {
                let count = source.matches(deed).count();
                (count > 0).then_some((file.as_str(), count))
            }).collect();
            assert_eq!(found.as_slice(), allowed, "Re-audit the way in to {deed}");
        }
    }
}
