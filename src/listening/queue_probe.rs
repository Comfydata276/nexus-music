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
    pub displayed: bool,
    pub day: u32,
    period: usize,
    previous: Arc<Mutex<Option<reads::Paint>>>,
}

impl Probe {
    pub fn new() -> Self {
        let (send, paints) = mpsc::channel();
        Self { window: reads::Window::default(), send, paints, displayed: false, day: 9, period: 0, previous: Arc::default() }
    }

    pub fn open(&mut self, period: usize) {
        self.period = period;
        let now = crate::local_time::Here.with_ymd_and_hms(2026, 12, self.day, 9, 0, 0).earliest().unwrap();
        let send = self.send.clone();
        let previous = Arc::downgrade(&self.previous);
        let access = crate::nexus::with_stats_access(|access| access.unwrap());
        self.window.open(period, access, Vec::new(), Arc::new(move || now), move |paint| {
            if paint.current() && !paint.page.stats.is_empty() {
                let shown = (paint.period, paint.page.stats.len(), !paint.page.stats_note.is_empty());
                let Some(previous) = previous.upgrade() else { return };
                *previous.lock().unwrap() = Some(paint);
                let _ = send.send(shown);
            }
        });
    }

    pub fn hide(&mut self) {
        self.window.close(true);
        self.displayed = self.previous.lock().unwrap().as_ref().unwrap().current();
    }

    pub fn restore(&mut self) { self.open(self.period); }
    pub fn leave(&mut self) { self.window.close(false); }
}
