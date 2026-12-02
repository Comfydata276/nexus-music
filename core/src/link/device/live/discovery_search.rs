use super::*;

// Responsive traffic is sampled at most every TICK_MS, with replies delivered within
// REPLY_MS. The unreliable steer schedule runs alongside this one.
const TICK_MS: u64 = 25;
const REPLY_MS: u64 = 5;
const SOON_MS: u64 = LOOK_SOON_MS + REPLY_MS + TICK_MS;
const FOLLOW_MS: u64 = LOOK_EVERY_MS + REPLY_MS + TICK_MS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Row,
    Busy,
    Burst,
}

#[derive(Default)]
pub(super) struct Findings {
    liveness: Option<String>,
    pacing: Option<String>,
}

impl Findings {
    pub(super) fn check(self, search: &str) {
        assert!(self.liveness.is_none() && self.pacing.is_none(),
            "{search}: B1={:?}; B2={:?}", self.liveness, self.pacing);
    }
}

pub(super) struct DiscoverySearch {
    seed: u64,
    case: Case,
    now: u64,
    controller: Node,
    player: Node,
    replies: VecDeque<(u64, LiveEffect)>,
    nonce_number: u64,
    reply_ms: u64,
    last_look: Option<u64>,
    row_needs_brief: Option<u64>,
    first_full: Option<u64>,
    pause_waits: Option<u64>,
    press_needs_full: Option<u64>,
    urgent_at: Option<u64>,
    urgent_used: bool,
    last_notice: Option<u64>,
    press_step: usize,
    burst_steps: usize,
}

impl DiscoverySearch {
    pub(super) fn new(seed: u64) -> Self {
        let (mut controller, mut player) = pair();
        let case = [Case::Row, Case::Busy, Case::Burst][seed as usize % 3];
        let target = peer(controller.line, &player.own);
        let first_full = if case == Case::Row {
            controller.hear(&mut player, Want::Brief);
            None
        } else {
            player.device.rule.wait(NOW, 700 + seed % 400);
            assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
            Some(NOW)
        };
        Self {
            seed, case, now: NOW, controller, player, replies: VecDeque::new(),
            nonce_number: 0, reply_ms: 1 + seed % REPLY_MS,
            last_look: (case == Case::Row).then_some(NOW),
            row_needs_brief: None, first_full, pause_waits: None, press_needs_full: None,
            urgent_at: None, urgent_used: false, last_notice: None,
            press_step: 2 + seed as usize % 4, burst_steps: 11 + seed as usize % 8,
        }
    }

    fn nonce(&mut self) -> Nonce {
        self.nonce_number += 1;
        let mut bytes = [0x17; 16];
        bytes[..8].copy_from_slice(&self.nonce_number.to_le_bytes());
        Nonce::from_bytes(bytes)
    }

    fn send(&mut self, effect: LiveEffect, findings: &mut Findings, step: usize) {
        let LiveEffect::Send { peer: message, .. } = &effect else { return };
        let Some((ask, _)) = LiveAsk::read(&message.payload) else { return };
        if let LiveAsk::Look(want @ (Want::Brief | Want::Full)) = ask {
            let urgent = self.case == Case::Burst && self.urgent_at == Some(self.now) && !self.urgent_used;
            if urgent {
                self.urgent_used = true;
            }
            if self.case == Case::Burst
                && !urgent
                && self.last_notice.is_some()
                && let Some(last) = self.last_look
                && self.now < last + LOOK_SOON_MS
            {
                findings.pacing.get_or_insert_with(||
                    format!("seed {}, step {step}: Burst sent a non-urgent {want:?} {} ms after the last look", self.seed, self.now - last));
            }
            self.last_look = Some(self.now);
            if want == Want::Brief {
                self.row_needs_brief = None;
            } else {
                self.first_full = None;
                self.press_needs_full = None;
            }
        }
        if matches!(ask, LiveAsk::Do { command: Command::Pause, .. }) {
            self.pause_waits = None;
            self.press_needs_full = None;
        }
        for result in self.player.receive(&self.controller.own, effect, self.now) {
            match result {
                LiveEffect::Work { id, .. } => {
                    for answer in self.player.finish(id, self.now) {
                        if matches!(answer, LiveEffect::Send { .. }) {
                            self.replies.push_back((self.now + self.reply_ms, answer));
                        }
                    }
                }
                LiveEffect::Send { .. } => self.replies.push_back((self.now + self.reply_ms, result)),
                _ => {}
            }
        }
    }

    fn drive(&mut self, step: usize, findings: &mut Findings) {
        while self.replies.front().is_some_and(|(at, _)| *at <= self.now) {
            let (_, reply) = self.replies.pop_front().unwrap();
            for effect in self.controller.receive(&self.player.own, reply, self.now) {
                self.send(effect, findings, step);
            }
        }
        self.controller.poll(self.now);
        for (target, want) in self.controller.device.looks_due(self.now) {
            let nonce = self.nonce();
            if let Some(effect) = self.controller.turn(self.now, |device, turn|
                device.ask(target, LiveAsk::Look(want), nonce, turn))
            {
                self.send(effect, findings, step);
            }
        }
        let stalled = [
            ("unselected row Brief", self.row_needs_brief, SOON_MS),
            ("chosen device first Full", self.first_full, FOLLOW_MS),
            ("queued Pause after Busy clears", self.pause_waits, FOLLOW_MS),
            ("queued press Full after invalidation", self.press_needs_full, FOLLOW_MS),
        ];
        for (label, since, limit) in stalled {
            if let Some(since) = since && self.now >= since + limit {
                findings.liveness.get_or_insert_with(||
                    format!("seed {}, step {step}: {label} still waiting after {limit} ms", self.seed));
            }
        }
    }

    pub(super) fn step(&mut self, step: usize, entropy: u64, findings: &mut Findings) {
        // The seed moves the press, burst length, playback changes and reply latency.
        // After input stops, keep servicing the same line across generated clock steps.
        let elapsed = if step <= self.press_step + self.burst_steps {
            REPLY_MS + 1 + entropy % 13
        } else {
            90 + entropy % 660
        };
        let next = self.now + elapsed;
        while self.now < next {
            let reply_at = self.replies.front().map_or(next, |(at, _)| *at);
            self.now = next.min(self.now + TICK_MS).min(reply_at);
            self.drive(step, findings);
        }
        let target = peer(self.controller.line, &self.player.own);
        let notice_target = peer(self.player.line, &self.controller.own);
        if self.case != Case::Row && step == self.press_step {
            let nonce = self.nonce();
            let shown = self.controller.view(self.now);
            if self.case == Case::Busy {
                self.pause_waits = Some(self.now);
            }
            for effect in self.controller.turn(self.now, |device, turn|
                device.press(shown.as_ref(), Press::Play(false), nonce, turn))
            {
                self.send(effect, findings, step);
            }
        }
        let first_notice = self.press_step + 1;
        let notice_due = match self.case {
            Case::Busy => step == first_notice,
            Case::Row | Case::Burst => step == first_notice
                || (first_notice..first_notice + self.burst_steps).contains(&step) && entropy % 5 != 0,
        };
        if notice_due {
            if self.case != Case::Busy {
                self.player.device.rule.moved();
            }
            if self.player.player.facts.sounding_queue.is_none() {
                self.player.player.sound();
            } else {
                self.player.player.facts.playing = false;
                self.player.player.facts.sounding_queue = None;
            }
            let nonce = self.nonce();
            let notice = self.player.turn(self.now, |device, turn|
                device.publish(notice_target, nonce, Want::Brief, turn)).unwrap();
            self.controller.receive(&self.player.own, notice, self.now);
            self.last_notice = Some(self.now);
            if self.case == Case::Row && self.controller.rows(self.now)[0].about == words::LOOKING_FOR_IT {
                self.row_needs_brief.get_or_insert(self.now);
            }
            if self.case == Case::Burst && !self.controller.device.peer(target).unwrap().pressed.is_empty() {
                self.press_needs_full.get_or_insert(self.now);
                if step == first_notice {
                    self.urgent_at = Some(self.now);
                }
            }
        }
        self.drive(step, findings);
        if self.urgent_at == Some(self.now) && !self.urgent_used {
            findings.pacing.get_or_insert_with(||
                format!("seed {}, step {step}: Burst did not send the press's first Full immediately", self.seed));
        }
        debug_assert_eq!(self.controller.device.selected_peer(), (self.case != Case::Row).then_some(target));
    }
}
