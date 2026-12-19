//! Test harness for the existing worker-per-chip dispatch. Instead of posting
//! into Slint, return the period, figure count and first-song presence.
use super::*;
use std::sync::{Arc, mpsc};

type Paint = (usize, usize, bool);

pub(crate) struct Probe {
    next: Arc<AtomicU64>,
    send: mpsc::Sender<Paint>,
    pub paints: mpsc::Receiver<Paint>,
    pub displayed: bool,
    pub day: u32,
}

impl Probe {
    pub fn new() -> Self {
        let (send, paints) = mpsc::channel();
        Self { next: Arc::default(), send, paints, displayed: false, day: 9 }
    }

    pub fn open(&mut self, who: Context, period: usize, post: fn(Context, &str, &[u8]) -> Result<TransportReply, TransportError>) {
        let generation = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let active = self.next.clone();
        let send = self.send.clone();
        let now = chrono::DateTime::parse_from_rfc3339(&format!("2026-12-{:02}T09:00:00+10:00", self.day)).unwrap();
        let key = ReadKey {
            context: who, period, span: stats::span(period, &now),
            lookback_query: lookback_supported().then(|| lookback::query_for_period(period, &now, lookback::CountRule::AllStarts)),
        };
        std::thread::spawn(move || {
            let current = || active.load(Ordering::SeqCst) == generation;
            let paint = |data: lookback::StatsData| {
                let page = crate::pages::stats_page(period, data.first_ms(), "", Some(&data), &[]);
                if current() {
                    let _ = send.send((period, page.stats.len(), !page.stats_note.is_empty()));
                }
            };
            let result = fetch_with(key, &mut Default::default(), current, post, paint,
                |ms| { std::thread::sleep(Duration::from_millis(ms)); current() }, |_, _| {});
            if let Ok(Some((data, _))) = result { paint(data); }
        });
    }

    pub fn hide(&mut self) {} // Hidden ticks skip. The previous model survives.
    pub fn restore(&mut self) {} // show_window exposes it before the next tick.
    pub fn leave(&mut self) { self.next.fetch_add(1, Ordering::SeqCst); }
}
