//! A2-OFFHOLD: the owner's consent rule on the device. Once core decides Off for an account and
//! life (the person's Switch off, or a read that answers off or not told), nothing more goes
//! into the recap form on this device: not one play, not one action, also across quit.
//!
//! Core's decision reaches the journal by a worker that can be busy with an earlier list; the
//! hold is published where core decides (each switch numbered in the order core made them) and
//! consulted by what captures and by what writes. The app keeps the threads, the lock and the
//! files; this is the rule.

/// What the window captures, as the hold sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// A play's event (a start, a stop, a seek, a pause, a search...).
    Play,
    /// A recap action (a like, a download, a playlist change, offline switched).
    Action,
    /// A play's place kept for the recap form.
    Checkpoint,
}

/// What a capture becomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Becomes {
    /// No off is held: as the journal's own switch says.
    AsBefore,
    /// In the ordinary form, and it stays so whatever is decided after.
    Ordinary,
    /// Not recorded.
    Dropped,
}

/// The offs held, by account and life (`K`).
#[derive(Clone, Debug)]
pub struct OffHold<K> {
    decided: u64,
    keys: Vec<Entry<K>>,
}

#[derive(Clone, Copy, Debug)]
struct Entry<K> {
    key: K,
    /// The last switch decided for the key, and whether it was on.
    latest: (u64, bool),
    /// The off held: the decision that made it.
    off: Option<u64>,
    /// Whether that off (or a later one) is kept on disk.
    kept: bool,
}

impl<K: Copy + Eq> Default for OffHold<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy + Eq> OffHold<K> {
    pub const fn new() -> Self {
        Self { decided: 0, keys: Vec::new() }
    }

    fn entry(&mut self, key: K) -> &mut Entry<K> {
        if let Some(at) = self.keys.iter().position(|entry| entry.key == key) {
            return &mut self.keys[at];
        }
        self.keys.push(Entry { key, latest: (0, false), off: None, kept: false });
        self.keys.last_mut().expect("just pushed")
    }

    /// Core decided `on` or off for `key`: its number, in the order core decided. An off holds
    /// from here.
    pub fn decided(&mut self, key: K, on: bool) -> u64 {
        self.decided += 1;
        let decision = self.decided;
        let entry = self.entry(key);
        entry.latest = (decision, on);
        if !on {
            entry.off = Some(decision);
            entry.kept = false;
        }
        decision
    }

    /// The switch decided as `decision` is kept (on disk). An on lifts the hold only if it was
    /// decided after the off held: an older on, handed on late, never undoes a newer off. An
    /// off is marked kept only if it is the one held or a later one.
    pub fn applied(&mut self, key: K, decision: u64, on: bool) {
        let Some(entry) = self.keys.iter_mut().find(|entry| entry.key == key) else { return };
        let Some(off) = entry.off else { return };
        if on && decision > off {
            entry.off = None;
            entry.kept = false;
        } else if !on && decision >= off {
            entry.kept = true;
        }
    }

    /// Whether an off is held for `key`.
    pub fn held(&self, key: K) -> bool {
        self.keys.iter().any(|entry| entry.key == key && entry.off.is_some())
    }

    /// What a capture for `key` becomes: under an off, a play in the ordinary form and an
    /// action or checkpoint not at all.
    pub fn capture(&self, key: K, what: Capture) -> Becomes {
        match (self.held(key), what) {
            (false, _) => Becomes::AsBefore,
            (true, Capture::Play) => Becomes::Ordinary,
            (true, Capture::Action | Capture::Checkpoint) => Becomes::Dropped,
        }
    }

    /// The offs held and not yet kept on disk, where an off is still core's last word for its
    /// key (for quit: kept before the journal closes). An on decided after it and not yet kept
    /// leaves the disk as it is.
    pub fn not_kept(&self) -> Vec<(K, u64)> {
        self.keys.iter()
            .filter_map(|entry| entry.off.filter(|_| !entry.kept && !entry.latest.1).map(|off| (entry.key, off)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: u8 = 1;
    const TWO: u8 = 2;

    #[test]
    fn nothing_is_held_until_an_off_is_decided() {
        let mut hold = OffHold::new();
        assert!(!hold.held(ONE));
        for what in [Capture::Play, Capture::Action, Capture::Checkpoint] {
            assert_eq!(hold.capture(ONE, what), Becomes::AsBefore);
        }
        let on = hold.decided(ONE, true);
        assert!(!hold.held(ONE), "an on decided holds nothing");
        hold.applied(ONE, on, true);
        assert!(!hold.held(ONE) && hold.not_kept().is_empty());
    }

    #[test]
    fn an_off_holds_from_its_decision_plays_ordinary_and_actions_and_checkpoints_dropped() {
        let mut hold = OffHold::new();
        hold.decided(ONE, false);
        assert!(hold.held(ONE));
        assert_eq!(hold.capture(ONE, Capture::Play), Becomes::Ordinary);
        assert_eq!(hold.capture(ONE, Capture::Action), Becomes::Dropped);
        assert_eq!(hold.capture(ONE, Capture::Checkpoint), Becomes::Dropped);
        assert_eq!(hold.capture(TWO, Capture::Play), Becomes::AsBefore, "another account or life");
    }

    #[test]
    fn an_older_on_kept_after_a_newer_off_does_not_lift_it() {
        let mut hold = OffHold::new();
        let on = hold.decided(ONE, true);
        let off = hold.decided(ONE, false);
        hold.applied(ONE, on, true);
        assert!(hold.held(ONE), "the older on handed on late");
        hold.applied(ONE, off, false);
        assert!(hold.held(ONE), "an off kept still holds");
    }

    #[test]
    fn a_newer_on_lifts_the_off_only_once_kept() {
        let mut hold = OffHold::new();
        let off = hold.decided(ONE, false);
        let on = hold.decided(ONE, true);
        assert!(hold.held(ONE), "decided, not yet kept");
        hold.applied(ONE, off, false);
        assert!(hold.held(ONE));
        hold.applied(ONE, on, true);
        assert!(!hold.held(ONE), "kept: lifted");
        assert_eq!(hold.capture(ONE, Capture::Play), Becomes::AsBefore);
        let again = hold.decided(ONE, false);
        assert!(hold.held(ONE), "a later off holds again");
        hold.applied(ONE, on, true);
        assert!(hold.held(ONE), "the on before it, handed on again, does not lift it");
        assert_eq!(hold.not_kept(), [(ONE, again)]);
    }

    #[test]
    fn an_on_for_another_key_lifts_nothing() {
        let mut hold = OffHold::new();
        hold.decided(ONE, false);
        let on = hold.decided(TWO, true);
        hold.applied(TWO, on, true);
        assert!(hold.held(ONE) && !hold.held(TWO));
    }

    #[test]
    fn an_off_not_kept_is_kept_at_quit_unless_an_on_was_decided_after_it() {
        let mut hold = OffHold::new();
        let off = hold.decided(ONE, false);
        assert_eq!(hold.not_kept(), [(ONE, off)]);
        hold.applied(ONE, off, false);
        assert!(hold.not_kept().is_empty(), "kept");
        let off = hold.decided(TWO, false);
        let _on = hold.decided(TWO, true);
        assert!(hold.not_kept().is_empty(), "the last word is on: the disk is left as it is");
        assert!(hold.held(TWO), "still held until that on is kept");
        let newer = hold.decided(TWO, false);
        hold.applied(TWO, off, false);
        assert_eq!(hold.not_kept(), [(TWO, newer)], "an older off kept does not stand for a newer one");
    }
}
