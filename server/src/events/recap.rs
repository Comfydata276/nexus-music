use super::*;
use nexus_core::nexus::events::recap::{
    Choice, Incoming, NoticeRequest, NoticeStatus, RecapChoice, RecapState, Recording, ResultOfUpload, ROW_CHARGE,
};

pub(super) async fn notice(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<NoticeRequest>(&body).map_err(|_| Refusal::Malformed)?;
        if request.version.is_some_and(|version| version != events::recap::NOTICE_VERSION) {
            return Err(Refusal::Malformed);
        }
        let accounts = calls.accounts.clone();
        let clock = accounts.clock.clone();
        answer(calls.accounts.desk.ask(move |keeper| {
            let now = clock();
            let (number, _, account, kind) = authenticated(keeper, &request.head, &hash, Access::Read, now)?;
            if kind != SessionKind::App { return Err(denied()); }
            let number = sql(number).map_err(unavailable)?;
            let allowance = calls.recap_allowance;
            let blocked = accounts_blocked(&accounts, number as u64, account.state().life);
            let status = keeper.write_data(now, |tx| {
                let mut changed = false;
                if let Some(version) = request.version {
                    changed = tx.execute(
                        "UPDATE accounts SET recap_notice_version = ?2, recap_notice_accepted_ms = ?3
                         WHERE number = ?1 AND recap_notice_version < ?2",
                        params![number, sql(version)?, sql(now)?],
                    )? != 0;
                    // A real press on an account switched off switches it back on (A2).
                    changed |= switch_on(tx, number, &Recap::read(tx, number)?, now)?;
                }
                let recap = Recap::read(tx, number)?;
                Ok((NoticeStatus { version: recap.version(), account_full: blocked || recap.bytes >= allowance }, changed))
            }).map_err(unavailable)?;
            result(Reply::Done { result: status, receipt: receipt(keeper, account.state())? }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}

pub(crate) fn accounts_blocked(accounts: &Accounts, number: u64, life: u64) -> bool {
    accounts.admission.recap_blocked.lock().unwrap_or_else(|error| error.into_inner())
        .get(&number).is_some_and(|&held| held == life)
}

/// An account's recap recording as stored (A2, `briefs/a2-contract.md`).
pub(super) struct Recap {
    version: u64,
    accepted_ms: Option<i64>,
    told_ms: Option<i64>,
    off_ms: Option<i64>,
    compare_out: bool,
    bytes: u64,
}

impl Recap {
    pub(super) fn read(db: &Connection, account: i64) -> rusqlite::Result<Self> {
        db.query_row(
            "SELECT recap_notice_version, recap_notice_accepted_ms, recap_told_ms, recap_off_ms, recap_compare_out, recap_bytes
             FROM accounts WHERE number = ?1",
            [account], |row| Ok(Self {
                version: row.get::<_, u32>(0)?.into(),
                accepted_ms: row.get(1)?,
                told_ms: row.get(2)?,
                off_ms: row.get(3)?,
                compare_out: row.get::<_, i64>(4)? == 1,
                bytes: u64::try_from(row.get::<_, i64>(5)?).map_err(|_| rusqlite::Error::InvalidQuery)?,
            }),
        )
    }

    fn accepted(&self) -> Option<i64> {
        self.accepted_ms.filter(|_| self.version >= events::recap::NOTICE_VERSION)
    }

    /// Since when it has been on: the later of being told and pressing Accept.
    fn on_since(&self) -> Option<i64> {
        self.told_ms.max(self.accepted())
    }

    /// When it came on again after the latest off: the EARLIEST of being told and pressing Accept
    /// that is after it, so a later OK never moves the window's end. None: still off.
    fn back_on(&self) -> Option<i64> {
        let off = self.off_ms?;
        [self.told_ms, self.accepted()].into_iter().flatten().filter(|&on| on > off).min()
    }

    fn recording(&self) -> Recording {
        match self.off_ms {
            Some(_) if self.back_on().is_none() => Recording::Off,
            _ if self.version >= events::recap::NOTICE_VERSION => Recording::Accepted,
            _ if self.told_ms.is_some() => Recording::On,
            _ => Recording::NotTold,
        }
    }

    /// What the notice path answers, old apps' only view: accepted, or nothing yet.
    fn version(&self) -> u64 {
        if self.recording() == Recording::Accepted { self.version } else { 0 }
    }

    /// Whether an event made at `at_ms` (the device's clock) was made while it was off: in the
    /// latest off window, the only one kept. An account never on made nothing while on.
    fn off_at(&self, at_ms: i64) -> bool {
        let Some(off) = self.off_ms else { return false };
        match self.back_on() {
            Some(on) => (off..on).contains(&at_ms),
            None => at_ms >= off || self.on_since().is_none(),
        }
    }

    pub(super) fn state(&self, account_full: bool) -> RecapState {
        RecapState { version: self.version(), account_full, recording: self.recording(), in_comparisons: !self.compare_out }
    }
}

/// Switches recording on again if it is off (or was never told): told now, after the off.
fn switch_on(tx: &Connection, account: i64, recap: &Recap, now: u64) -> rusqlite::Result<bool> {
    if !matches!(recap.recording(), Recording::Off | Recording::NotTold) { return Ok(false); }
    let at = sql(now)?.max(recap.off_ms.map_or(i64::MIN, |off| off.saturating_add(1)));
    Ok(tx.execute("UPDATE accounts SET recap_told_ms = ?2 WHERE number = ?1", params![account, at])? != 0)
}

fn choose(tx: &Connection, account: i64, choice: Choice, now: u64) -> rusqlite::Result<bool> {
    let recap = Recap::read(tx, account)?;
    let set = |sql_text: &str, value: i64| tx.execute(sql_text, params![account, value]).map(|changed| changed != 0);
    match choice {
        Choice::Shown if recap.told_ms.is_none() && recap.recording() != Recording::Off =>
            set("UPDATE accounts SET recap_told_ms = ?2 WHERE number = ?1", sql(now)?),
        // Never before the time it came on: a clock gone back still switches it off.
        Choice::Off if recap.recording() != Recording::Off =>
            set("UPDATE accounts SET recap_off_ms = ?2 WHERE number = ?1", sql(now)?.max(recap.on_since().unwrap_or(i64::MIN))),
        Choice::On => switch_on(tx, account, &recap, now),
        Choice::LeaveComparisons if !recap.compare_out =>
            set("UPDATE accounts SET recap_compare_out = ?2 WHERE number = ?1", 1),
        Choice::RejoinComparisons if recap.compare_out =>
            set("UPDATE accounts SET recap_compare_out = ?2 WHERE number = ?1", 0),
        _ => Ok(false),
    }
}

/// The person's choice about recap recording (A2): OK on the one-time notice, switching it off
/// or on, leaving or rejoining comparisons; or, with none, only the state. Each is safe to repeat.
pub(super) async fn choice(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<RecapChoice>(&body).map_err(|_| Refusal::Malformed)?;
        let accounts = calls.accounts.clone();
        let clock = accounts.clock.clone();
        answer(calls.accounts.desk.ask(move |keeper| {
            let now = clock();
            let (number, _, account, kind) = authenticated(keeper, &request.head, &hash, Access::Read, now)?;
            if kind != SessionKind::App { return Err(denied()); }
            let number = sql(number).map_err(unavailable)?;
            let allowance = calls.recap_allowance;
            let blocked = accounts_blocked(&accounts, number as u64, account.state().life);
            let state = keeper.write_data(now, |tx| {
                let changed = match request.choice {
                    Some(choice) => choose(tx, number, choice, now)?,
                    None => false,
                };
                let recap = Recap::read(tx, number)?;
                Ok((recap.state(blocked || recap.bytes >= allowance), changed))
            }).map_err(unavailable)?;
            result(Reply::Done { result: state, receipt: receipt(keeper, account.state())? }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}

pub(super) async fn send(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let received = (calls.accounts.clock)();
        let hash = bearer(&calls, &headers)?;
        let permit = admit_upload(&calls, &hash, UploadLimit::Account, &body).await?;
        let (permit, batch) = tokio::task::spawn_blocking(move || {
            let batch = Incoming::read(&body).map_err(|_| Refusal::Malformed)?;
            Ok::<_, Refusal>((permit, batch))
        }).await.map_err(unavailable)??;
        let accounts = calls.accounts.clone();
        answer(calls.accounts.desk.ask(move |keeper| {
            let now = (accounts.clock)();
            let (number, device, mut account) = signed_in(keeper, &batch.head, &hash)?;
            permit.check(number, device)?;
            let life = account.state().life;
            if life != batch.life {
                if arrive(keeper, &batch.head, &hash, device, &mut account, Access::Read, now)? != SessionKind::App {
                    return Err(denied());
                }
                let context = account::RefusedWithReceipt::new(denied(), receipt(keeper, account.state())?)
                    .expect("denied can carry a receipt");
                return result(Reply::<ResultOfUpload>::RefusedWithReceipt(context), account::encode);
            }
            if arrive(keeper, &batch.head, &hash, device, &mut account, Access::WriteHistory, now)? != SessionKind::App {
                return Err(denied());
            }
            let (upload, started, inserted) = keeper.write_data(now, |tx| {
                insert(tx, sql(number)?, sql(device.get())?, batch, received, calls.budget, calls.recap_allowance)
            }).map_err(unavailable)?;
            match upload {
                ResultOfUpload::DataFull => keeper.budget_heard(false),
                ResultOfUpload::Events { .. } if inserted => keeper.budget_heard(true),
                _ => {}
            }
            {
                let mut blocked = accounts.admission.recap_blocked.lock().unwrap_or_else(|error| error.into_inner());
                match upload {
                    ResultOfUpload::AccountFull => {
                        if !blocked.contains_key(&number) && blocked.len() >= 1024 {
                            blocked.pop_first();
                        }
                        blocked.insert(number, life);
                    }
                    ResultOfUpload::Events { .. } if inserted => { blocked.remove(&number); }
                    _ => {}
                }
            }
            let receipt = receipt(keeper, account.state())?;
            if started { publish_recent(&accounts, &receipt); }
            result(Reply::Done { result: upload, receipt }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}

fn held(reason: ResultOfUpload) -> ((ResultOfUpload, bool, bool), bool) {
    ((reason, false, false), false)
}

fn insert(
    tx: &Transaction<'_>, account: i64, device: i64, batch: Incoming, received: u64,
    budget: u64, allowance: u64,
) -> rusqlite::Result<((ResultOfUpload, bool, bool), bool)> {
    let recap = Recap::read(tx, account)?;
    let used = recap.bytes;
    if recap.recording() == Recording::NotTold || (batch.notice_version > events::recap::NOTICE_VERSION && recap.version < batch.notice_version) {
        return Ok(held(ResultOfUpload::NoticeNeeded { version: batch.notice_version }));
    }
    let mut known = tx.prepare("SELECT device, raw_event IS NOT NULL FROM listening_events WHERE account = ?1 AND event_id = ?2")?;
    let mut pending = Vec::new();
    let mut answers = Vec::new();
    let mut charge = 0;
    for (id, row) in batch.events {
        let event_id = id.to_hex();
        let prior: Option<(i64, bool)> = known.query_row(params![account, event_id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        // Made while it was off (A2): a play keeps only its short form, as the old route keeps it;
        // any other row is refused.
        let off = row.as_ref().is_ok_and(|row| recap.off_at(i64::try_from(row.at_ms()).unwrap_or(i64::MAX)));
        let outcome = match (row, prior) {
            (Ok(row), Some((owner, false))) if off && owner == device && row.ordinary().is_some() => Outcome::Taken,
            (Ok(_), Some((owner, true))) if owner == device => Outcome::Taken,
            (Ok(row), None) if off => match row.ordinary() {
                Some(placed) => {
                    let bytes = placed.line().map_err(|_| rusqlite::Error::InvalidQuery)?;
                    let line = String::from_utf8(bytes).map_err(|_| rusqlite::Error::InvalidQuery)?;
                    pending.push((event_id, row, line, true));
                    Outcome::Taken
                }
                None => Outcome::Refused,
            },
            (Ok(row), None) => {
                let line = match row.ordinary() {
                    Some(placed) => {
                        let bytes = placed.line().map_err(|_| rusqlite::Error::InvalidQuery)?;
                        String::from_utf8(bytes).map_err(|_| rusqlite::Error::InvalidQuery)?
                    }
                    None => "{}".to_owned(),
                };
                charge += row.original().len() as u64 + line.len() as u64 + ROW_CHARGE;
                pending.push((event_id, row, line, false));
                Outcome::Taken
            }
            _ => Outcome::Refused,
        };
        answers.push(Answered { id, outcome });
    }
    if charge > 0 && used.saturating_add(charge) > allowance {
        return Ok(held(ResultOfUpload::AccountFull));
    }
    let result = ResultOfUpload::Events { result: BatchAnswer::new(answers).map_err(|_| rusqlite::Error::InvalidQuery)? };
    if pending.is_empty() { return Ok(held(result)); }

    tx.execute_batch("SAVEPOINT recap_batch")?;
    let mut add = tx.prepare(
        "INSERT INTO listening_events(account, device, event_id, at_ms, is_start, line,
         stream_received_ms, stream_address_revision, raw_event, received_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    let address: Option<(i64, i64)> = tx.query_row(
        "SELECT max(meta.music_apps_since, devices.music_address_given_ms), meta.music_apps_revision
         FROM devices JOIN meta ON meta.one = 1
         WHERE devices.id = ?1 AND devices.music_address_revision = meta.music_apps_revision
           AND devices.music_address_given_ms IS NOT NULL AND meta.music_public IS NOT NULL",
        [device], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let received_ms = sql(received)?;
    let oldest = sql(received.saturating_sub(STREAM_EVIDENCE_MS))?;
    let latest = sql(received.saturating_add(60_000))?;
    let mut started = false;
    let full = pending.iter().any(|(_, _, _, short)| !short);
    for (id, row, line, short) in pending {
        let kind = row.ordinary().map(|placed| placed.record().kind());
        let is_start = matches!(kind, Some(events::Kind::Start { .. }));
        let streamed = matches!(kind, Some(events::Kind::Start { sound: events::Sound::Streamed, .. }));
        let at_ms = sql(row.at_ms())?;
        let revision = address.filter(|(since, _)| streamed && ((*since).max(oldest)..=latest).contains(&at_ms))
            .map(|(_, revision)| revision);
        let (raw, received) = if short { (None, None) } else { (Some(row.original()), Some(received_ms)) };
        add.execute(params![account, device, id, at_ms, is_start, line, revision.map(|_| received_ms), revision, raw, received])?;
        started |= is_start;
    }
    // The device's label goes with recap rows; a play kept in its short form alone brings none.
    if full { tx.execute(
        "INSERT INTO listening_device_labels (account, device, name, kind)
         SELECT account,id,name,kind FROM devices WHERE account = ?1 AND id = ?2
         ON CONFLICT(account, device) DO UPDATE SET name = excluded.name, kind = excluded.kind",
        params![account, device],
    )?; }
    tx.execute("UPDATE accounts SET recap_bytes = recap_bytes + ?2 WHERE number = ?1", params![account, sql(charge)?])?;
    if data_bytes(tx)? > budget {
        tx.execute_batch("ROLLBACK TO recap_batch; RELEASE recap_batch")?;
        return Ok(held(ResultOfUpload::DataFull));
    }
    tx.execute_batch("RELEASE recap_batch")?;
    Ok(((result, started, true), true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recap(accepted: Option<i64>, told: Option<i64>, off: Option<i64>) -> Recap {
        Recap { version: if accepted.is_some() { 4 } else { 0 }, accepted_ms: accepted, told_ms: told, off_ms: off, compare_out: false, bytes: 0 }
    }

    /// An account table with only what these steps read and write.
    fn one_account(accepted: Option<i64>, told: Option<i64>, off: Option<i64>) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE accounts (number INTEGER PRIMARY KEY, recap_notice_version INTEGER NOT NULL,
            recap_notice_accepted_ms INTEGER, recap_told_ms INTEGER, recap_off_ms INTEGER,
            recap_compare_out INTEGER NOT NULL DEFAULT 0, recap_bytes INTEGER NOT NULL DEFAULT 0);").unwrap();
        db.execute("INSERT INTO accounts VALUES (1, ?1, ?2, ?3, ?4, 0, 0)",
            params![if accepted.is_some() { 4 } else { 0 }, accepted, told, off]).unwrap();
        db
    }

    #[test]
    fn the_window_starts_at_the_off_and_ends_at_the_on() {
        let back_on = recap(None, Some(200), Some(100));
        assert_eq!(back_on.recording(), Recording::On);
        assert_eq!((back_on.off_at(99), back_on.off_at(100), back_on.off_at(199), back_on.off_at(200)), (false, true, true, false));
        assert_eq!(recap(None, Some(100), Some(100)).recording(), Recording::Off, "off and told in one millisecond: off");
        assert_eq!(recap(Some(100), None, Some(100)).recording(), Recording::Off, "off and Accept in one millisecond: off");
    }

    #[test]
    fn an_account_never_on_keeps_nothing_in_the_recap_form() {
        let never = recap(None, None, Some(100));
        assert_eq!(never.recording(), Recording::Off);
        assert!(never.off_at(50) && never.off_at(150), "before or after its off, nothing was made while on");
    }

    #[test]
    fn ok_after_an_accept_does_not_widen_the_window() {
        // Switch off on the notice (never told), an old app's Accept, then a new app's OK.
        let db = one_account(None, None, Some(100));
        db.execute("UPDATE accounts SET recap_notice_version = 4, recap_notice_accepted_ms = 200 WHERE number = 1", []).unwrap();
        assert_eq!(Recap::read(&db, 1).unwrap().recording(), Recording::Accepted);
        choose(&db, 1, Choice::Shown, 300).unwrap();
        let after = Recap::read(&db, 1).unwrap();
        assert_eq!(after.recording(), Recording::Accepted);
        assert_eq!((after.off_at(150), after.off_at(200), after.off_at(250)), (true, false, false), "played while accepted: kept whole");
    }

    #[test]
    fn a_switch_off_switches_off_whatever_the_clock_says() {
        for (accepted, told, now) in [(Some(500), None, 400), (None, Some(500), 400), (None, Some(500), 500)] {
            let db = one_account(accepted, told, None);
            choose(&db, 1, Choice::Off, now).unwrap();
            assert_eq!(Recap::read(&db, 1).unwrap().recording(), Recording::Off, "{accepted:?} {told:?} at {now}");
        }
        // Off, then on in the same millisecond as the off, then off again in that millisecond.
        let db = one_account(None, Some(50), None);
        choose(&db, 1, Choice::Off, 100).unwrap();
        choose(&db, 1, Choice::On, 100).unwrap();
        assert_eq!(Recap::read(&db, 1).unwrap().recording(), Recording::On);
        choose(&db, 1, Choice::Off, 100).unwrap();
        assert_eq!(Recap::read(&db, 1).unwrap().recording(), Recording::Off);
    }
}
