//! Same Window, ordered worker, timer jobs, driver and projection as Slint.
// Only the local clock and destination of the projected page are supplied.
use super::*;
use chrono::TimeZone;
use std::sync::{Mutex, mpsc, atomic::{AtomicBool, Ordering::SeqCst}};

// Change only the window's clock sample. The worker always gets the original
// offset, including when its check follows the blank immediately.
thread_local! { static OTHER_OFFSET: Cell<bool> = const { Cell::new(false) }; }

fn with_other_offset<T>(sample: impl FnOnce() -> T) -> T {
    OTHER_OFFSET.set(true);
    let result = sample();
    OTHER_OFFSET.set(false);
    result
}

type Paint = (usize, usize, bool);

pub(crate) struct Probe {
    window: reads::Window,
    send: mpsc::Sender<Paint>,
    pub paints: mpsc::Receiver<Paint>,
    loading: mpsc::Sender<(usize, Vec<(String, usize)>)>,
    pub blanks: mpsc::Receiver<(usize, Vec<(String, usize)>)>,
    pub displayed: bool,
    pub initial_first: Option<u64>,
    pub day: u32,
    period: usize,
    previous: Arc<Mutex<Option<reads::Paint>>>,
    reject: Arc<AtomicBool>,
}

impl Probe {
    pub fn new() -> Self {
        let (send, paints) = mpsc::channel();
        let (loading, blanks) = mpsc::channel();
        Self { initial_first: None, loading, blanks, window: reads::Window::default(), send, paints, displayed: false, day: 9, period: 0, previous: Arc::default(), reject: Arc::default() }
    }

    pub fn open(&mut self, period: usize) {
        self.period = period;
        let now = crate::local_time::Here.with_ymd_and_hms(2026, 12, self.day, 9, 0, 0).earliest().unwrap();
        let send = self.send.clone();
        let loading = self.loading.clone();
        let previous = Arc::downgrade(&self.previous);
        let access = crate::nexus::with_stats_access(|access| access.unwrap());
        if let Some(paint) = self.previous.lock().unwrap().as_ref().filter(|paint| paint.current()) {
            self.window.remember(paint);
        }
        let clock = Arc::new(move || {
            if !OTHER_OFFSET.get() { return now; }
            let seconds = if now.offset().local_minus_utc() == 0 { 3600 } else { 0 };
            chrono::DateTime::from_naive_utc_and_offset(now.naive_utc(), chrono::FixedOffset::east_opt(seconds).unwrap())
        });
        let reject = self.reject.clone();
        self.initial_first = self.window.open(period, access, Vec::new(), clock, move |paint| {
            let accepted = if reject.swap(false, SeqCst) {
                with_other_offset(|| paint.accept())
            } else { paint.accept() };
            if !accepted { return; }
            if paint.page.stats.is_empty() {
                let _ = loading.send((paint.period, paint.page.filters));
            } else {
                let shown = (paint.period, paint.page.stats.len(), !paint.page.stats_note.is_empty());
                let Some(previous) = previous.upgrade() else { return };
                *previous.lock().unwrap() = Some(paint);
                let _ = send.send(shown);
            }
        });
    }

    pub fn temporary_offset(&mut self) {
        let paint = self.previous.lock().unwrap().take().unwrap();
        assert!(paint.current());
        assert!(!with_other_offset(|| paint.current()));
        self.window.blanked();
        self.displayed = false;
        self.window.check(None);
    }

    pub fn reject_next(&self) { self.reject.store(true, SeqCst); }

    pub fn notice(&self) -> String {
        self.previous.lock().unwrap().as_ref().unwrap().page.notice.clone()
    }

    pub fn counts(&self) -> (usize, u64) { self.window.counts() }
    pub fn tick(&self) { self.window.check(Some(false)); }
    pub fn candidates_changed(&self) { self.window.candidates(Vec::new()); }

    pub fn hide(&mut self) {
        self.window.close(true);
        self.displayed = self.previous.lock().unwrap().as_ref().unwrap().current();
    }

    pub fn restore(&mut self) { self.open(self.period); }
    pub fn leave(&mut self) { self.window.close(false); }
}

// Hold delivery until the test plays the event loop, including the final
// freshness check. The request, worker and projection are unchanged.
pub(crate) struct Delivery(reads::Paint);
impl Delivery {
    pub fn accept(&self) -> bool { self.0.accept() }
    pub fn view(&self) -> Option<&events::december::DecemberView> {
        self.0.page.december.as_ref().map(|content| &content.view)
    }
}

impl Probe {
    pub fn december(&mut self, when: &str) -> mpsc::Receiver<Delivery> {
        let (send, received) = mpsc::channel();
        let time = chrono::DateTime::parse_from_rfc3339(when).unwrap();
        let now = chrono::DateTime::from_naive_utc_and_offset(time.naive_utc(), *time.offset());
        let access = crate::nexus::with_stats_access(|access| access.unwrap());
        self.window.open_december(access, Vec::new(), Arc::new(move || now), move |paint| {
            let _ = send.send(Delivery(paint));
        });
        received
    }

    pub fn refresh(&self) { self.window.check(Some(true)); }
}
