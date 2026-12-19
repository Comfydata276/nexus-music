//! Same Window, ordered worker, timer jobs, driver and projection as Slint.
// Only the local clock and destination of the projected page are supplied.
use super::*;
use chrono::TimeZone;
use std::sync::{Mutex, mpsc};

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
}

impl Probe {
    pub fn new() -> Self {
        let (send, paints) = mpsc::channel();
        let (loading, blanks) = mpsc::channel();
        Self { initial_first: None, loading, blanks, window: reads::Window::default(), send, paints, displayed: false, day: 9, period: 0, previous: Arc::default() }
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
        self.initial_first = self.window.open(period, access, Vec::new(), Arc::new(move || now), move |paint| {
            if !paint.current() { return; }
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
