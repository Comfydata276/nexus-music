use super::*;
use nexus_core::nexus::events::recap::{Incoming, NoticeRequest, NoticeStatus, ResultOfUpload, ROW_CHARGE};

pub(super) async fn notice(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<NoticeRequest>(&body).map_err(|_| Refusal::Malformed)?;
        if request.version.is_some_and(|version| !(events::recap::NOTICE_VERSION..=u32::MAX.into()).contains(&version)) {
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
                }
                let (version, bytes) = account_status(tx, number)?;
                Ok((NoticeStatus { version, account_full: blocked || bytes >= allowance }, changed))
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

fn account_status(db: &Connection, account: i64) -> rusqlite::Result<(u64, u64)> {
    db.query_row("SELECT recap_notice_version, recap_bytes FROM accounts WHERE number = ?1",
        [account], |row| {
            let version = row.get::<_, u32>(0)?;
            let bytes = row.get::<_, i64>(1)?;
            Ok((version.into(), u64::try_from(bytes).map_err(|_| rusqlite::Error::InvalidQuery)?))
        })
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
    let (version, used) = account_status(tx, account)?;
    if version < batch.notice_version {
        return Ok(held(ResultOfUpload::NoticeNeeded { version: batch.notice_version }));
    }
    let mut known = tx.prepare("SELECT device, raw_event IS NOT NULL FROM listening_events WHERE account = ?1 AND event_id = ?2")?;
    let mut pending = Vec::new();
    let mut answers = Vec::new();
    let mut charge = 0;
    for (id, row) in batch.events {
        let event_id = id.to_hex();
        let prior: Option<(i64, bool)> = known.query_row(params![account, event_id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        let outcome = match (row, prior) {
            (Ok(_), Some((owner, true))) if owner == device => Outcome::Taken,
            (Ok(row), None) => {
                let line = match row.ordinary() {
                    Some(placed) => {
                        let bytes = placed.line().map_err(|_| rusqlite::Error::InvalidQuery)?;
                        String::from_utf8(bytes).map_err(|_| rusqlite::Error::InvalidQuery)?
                    }
                    None => "{}".to_owned(),
                };
                charge += row.original().len() as u64 + line.len() as u64 + ROW_CHARGE;
                pending.push((event_id, row, line));
                Outcome::Taken
            }
            _ => Outcome::Refused,
        };
        answers.push(Answered { id, outcome });
    }
    if used.saturating_add(charge) > allowance && !pending.is_empty() {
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
    for (id, row, line) in pending {
        let kind = row.ordinary().map(|placed| placed.record().kind());
        let is_start = matches!(kind, Some(events::Kind::Start { .. }));
        let streamed = matches!(kind, Some(events::Kind::Start { sound: events::Sound::Streamed, .. }));
        let at_ms = sql(row.at_ms())?;
        let revision = address.filter(|(since, _)| streamed && ((*since).max(oldest)..=latest).contains(&at_ms))
            .map(|(_, revision)| revision);
        add.execute(params![account, device, id, at_ms, is_start, line, revision.map(|_| received_ms), revision, row.original(), received_ms])?;
        started |= is_start;
    }
    tx.execute(
        "INSERT INTO listening_device_labels (account, device, name, kind)
         SELECT account,id,name,kind FROM devices WHERE account = ?1 AND id = ?2
         ON CONFLICT(account, device) DO UPDATE SET name = excluded.name, kind = excluded.kind",
        params![account, device],
    )?;
    tx.execute("UPDATE accounts SET recap_bytes = recap_bytes + ?2 WHERE number = ?1", params![account, sql(charge)?])?;
    if data_bytes(tx)? > budget {
        tx.execute_batch("ROLLBACK TO recap_batch; RELEASE recap_batch")?;
        return Ok(held(ResultOfUpload::DataFull));
    }
    tx.execute_batch("RELEASE recap_batch")?;
    Ok(((result, started, true), true))
}
