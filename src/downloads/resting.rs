//! What is said while the downloads rest, so that playing has room (`subsonic::Client::downloads_wait`).

use std::sync::atomic::Ordering;
use std::time::Duration;

use slint::ComponentHandle;

use super::Downloads;
use crate::controller::Controller;
use crate::ui;

/// In whole minutes, never too few. None for less than one: as the oldest calls pass their quarter of
/// an hour, downloads go on one by one, and a word of each wait would come and go.
fn minutes(left: Duration) -> Option<u64> {
    (left > Duration::from_secs(60)).then(|| left.as_secs().div_ceil(60))
}

/// Under the side bar's line, where there is room for some twenty letters.
fn note(minutes: u64) -> String {
    format!("Back in about {minutes} min")
}

/// "About": what plays meanwhile counts too, and can make it longer.
pub(super) fn reason(minutes: u64) -> String {
    format!("Downloads are resting, so that playing has room on your music server. They go on by themselves in about {minutes} minutes.")
}

impl Controller {
    /// In about how many minutes the downloads go on, if they rest: some are to come, and none is on
    /// its way. Not when they wait for something else: Offline mode, no connection, or a server that
    /// refuses everything for now.
    pub(super) fn downloads_rest(&self, downloads: &Downloads) -> Option<u64> {
        let none_comes = downloads.jobs.iter().all(|job| job.progress.load(Ordering::Relaxed) == 0);
        if downloads.jobs.is_empty() || !none_comes || self.is_offline() { return None; }
        minutes(self.client()?.resting()?)
    }

    /// The side bar's line, and the one under it.
    pub(super) fn downloads_line(&self, downloads: &Downloads) -> (String, String) {
        if downloads.jobs.is_empty() { return Default::default(); }
        if let Some(minutes) = self.downloads_rest(downloads) {
            return ("Downloads resting".into(), note(minutes));
        }
        let (at, of) = ((downloads.batch_done + downloads.batch_failed + 1).min(downloads.batch_total), downloads.batch_total);
        let paused = self.client().is_some_and(|client| client.busy_for().is_some() || self.is_offline() && client.resting().is_some());
        (if paused { format!("Downloads paused: {at} of {of}") } else { format!("Downloading {at} of {of}") }, String::new())
    }

    /// Whether what stands under the side bar's line is still so: it counts down.
    pub(super) fn download_note_is_old(&self) -> bool {
        self.ui.global::<ui::App>().get_download_note() != self.downloads_line(&self.downloads.borrow()).1
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use slint::ComponentHandle;

    use crate::controller::{Controller, test_loop};
    use crate::downloads::{Job, NO_ROOM};
    use crate::subsonic::{Client, Song};
    use crate::ui;

    const MINUTE: Duration = Duration::from_secs(60);

    /// The side bar's line, the one under it, and what the Downloads page says of it, and whether as
    /// something that went wrong.
    fn said(ctl: &Rc<Controller>) -> (String, String, String, bool) {
        ctl.sync_downloads();
        ctl.show_downloads(0.0);
        let (app, view) = (ctl.ui.global::<ui::App>(), ctl.ui.global::<ui::View>());
        (app.get_download_status().into(), app.get_download_note().into(), view.get_notice().into(), !view.get_notice_calm() && !view.get_notice().is_empty())
    }

    /// Three songs are to come, and none is on its way.
    fn three_to_come(name: &str) -> (test_loop::Loop, Rc<Controller>, Client, std::path::PathBuf) {
        let events = test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new(name)));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        // (Nothing is asked of it.)
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        ctl.set_test_client(client.clone());
        {
            let mut downloads = ctl.downloads.borrow_mut();
            downloads.batch_total = 3;
            for id in ["one", "two", "three"] {
                let song = Song { id: id.into(), title: id.into(), ..Default::default() };
                downloads.jobs.push(Job { song, attempt: 1, progress: Arc::default(), cancel: Arc::default(), asked_on: client.identity() });
            }
        }
        (events, ctl, client, dir)
    }

    #[test]
    fn downloads_that_rest_say_why_and_roughly_until_when() {
        let (events, ctl, client, dir) = three_to_come("downloads-rest-words");
        let going = ("Downloading 1 of 3".to_string(), String::new(), String::new(), false);
        assert_eq!(said(&ctl), going);
        // The last of 2,000 calls was nine and a half minutes ago: the next goes in five and a half.
        client.as_if_sent(2_000, 9 * MINUTE + MINUTE / 2);
        let resting = |minutes: &str| (
            "Downloads resting".to_string(), format!("Back in about {} min", minutes.split(' ').next().unwrap()),
            format!("Downloads are resting, so that playing has room on your music server. They go on by themselves in about {minutes}."), false,
        );
        assert_eq!(said(&ctl), resting("6 minutes"));
        // It counts down with nothing else happening, and is gone when they go on.
        let note = || ctl.ui.global::<ui::App>().get_download_note().to_string();
        client.as_if_sent(2_000, 13 * MINUTE + MINUTE / 2);
        ctl.tick_downloads();
        assert_eq!(note(), "Back in about 2 min");
        client.as_if_sent(2_000, 15 * MINUTE);
        ctl.tick_downloads();
        assert_eq!((note().as_str(), said(&ctl)), ("", going.clone()));
        // Seconds, as when they go on one by one: no word of it, or it would come and go.
        client.as_if_sent(2_000, 14 * MINUTE + MINUTE / 2);
        assert_eq!(said(&ctl), going);
        // One that is still coming is a download that goes on.
        client.as_if_sent(2_000, MINUTE);
        ctl.downloads.borrow().jobs[1].progress.store(400, Ordering::Relaxed);
        assert_eq!(said(&ctl), going);
        events.rest(&ctl);
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn downloads_that_wait_for_another_reason_keep_their_own_words() {
        let (events, ctl, client, dir) = three_to_come("downloads-other-words");
        client.as_if_sent(2_000, 9 * MINUTE);
        let paused = ("Downloads paused: 1 of 3".to_string(), String::new(), String::new(), false);
        // Offline mode: they don't go on by themselves.
        ctl.settings.borrow_mut().offline = true;
        assert_eq!(said(&ctl), paused);
        ctl.settings.borrow_mut().offline = false;
        // The server is gone: nor in so many minutes.
        ctl.unreachable.set(true);
        assert_eq!(said(&ctl), paused);
        ctl.unreachable.set(false);
        // The drive is full: that is what the page has to say.
        ctl.downloads.borrow_mut().no_room.insert("four".into());
        let (_, _, notice, wrong) = said(&ctl);
        assert_eq!((notice.as_str(), wrong), (NO_ROOM, true));
        ctl.downloads.borrow_mut().no_room.clear();
        assert_eq!(said(&ctl).0, "Downloads resting");
        // The server refuses everything (429): what plays has to wait too.
        client.as_if_refused(5 * MINUTE);
        assert_eq!(said(&ctl), paused);
        // Nothing is to come.
        ctl.downloads.borrow_mut().jobs.clear();
        assert_eq!(said(&ctl), Default::default());
        events.rest(&ctl);
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }
}
