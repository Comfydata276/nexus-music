use nexus_core::nexus::{
    account::{AccountId, DeviceId, encode, read as decode},
    line::{self, PlaceId},
    queue::{self, Authority, DeviceSave, Outcome, ReadAnswer, Refused, SaveAnswer, SaveDecision, SaveRequest, SaveTurn, SoundEvidence, State, TimeRange},
    write::{Decision, Scope},
};
use rusqlite::{OptionalExtension, Result, Row, Transaction, params};
use serde::Deserialize;
use serde_json::value::RawValue;

use super::{Written, invalid, receipts, sql, unsigned};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptTimeRange {
    earliest: i64,
    latest: i64,
}

impl KeptTimeRange {
    fn claimed(self, saved_at: i64) -> Result<TimeRange> {
        if self.earliest > self.latest || self.latest > saved_at || saved_at <= 0 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(TimeRange { earliest: self.earliest, latest: self.latest })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptAuthority {
    device: u64,
    claimed_at: KeptTimeRange,
    saved_at: i64,
    queue: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum KeptOutcome {
    Mine { claimed_at: KeptTimeRange, saved_at: i64 },
    Other(KeptAuthority),
    Refused(Refused),
}

impl KeptOutcome {
    fn outcome(self) -> Result<Outcome> {
        Ok(match self {
            Self::Mine { claimed_at, saved_at } => Outcome::Mine { claimed_at: claimed_at.claimed(saved_at)?, saved_at },
            Self::Other(other) => Outcome::Other(Authority {
                device: DeviceId::new(other.device).ok_or(rusqlite::Error::InvalidQuery)?,
                claimed_at: other.claimed_at.claimed(other.saved_at)?,
                saved_at: other.saved_at,
                queue: invalid(decode(other.queue.get().as_bytes()))?,
            }),
            Self::Refused(reason) => Outcome::Refused(reason),
        })
    }
}

pub fn state(tx: &Transaction<'_>, account: AccountId) -> Result<(u64, Option<i64>)> {
    tx.query_row(
        "SELECT revision, device FROM queue_state WHERE account = ?1",
        [sql(account.get())?],
        |row| Ok((unsigned(row, 0)?, row.get(1)?)),
    ).optional().map(Option::unwrap_or_default)
}

fn device_save(row: &Row<'_>, restore: u64) -> Result<DeviceSave> {
    let device = unsigned(row, 0)?;
    let saved_restore = unsigned(row, 1)?;
    let mut save: DeviceSave = invalid(decode(row.get_ref(2)?.as_blob()?))?;
    if save.entry.device.get() != device {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if saved_restore != restore {
        // Old HTTP evidence has no place id to invalidate it after a put-back.
        // The old queue may still be offered, but no old scope has current sound.
        save.sound_evidence = SoundEvidence::Unknown;
    }
    Ok(save)
}

fn authority(tx: &Transaction<'_>, scope: Scope, device: Option<i64>) -> Result<Option<DeviceSave>> {
    device.map(|device| {
        tx.query_row(
            "SELECT device, saved_restore, saved FROM device_queues WHERE device = ?1 AND account = ?2",
            params![device, sql(scope.account.get())?],
            |row| device_save(row, scope.restore),
        )
    }).transpose()
}

fn candidates(tx: &Transaction<'_>, scope: Scope, incumbent: Option<i64>, now: i64) -> Result<Vec<DeviceSave>> {
    let mut query = tx.prepare(
        "SELECT device, saved_restore, saved FROM device_queues
         WHERE account = ?1 AND saved_restore = ?2 AND sounding_at > ?3 AND sounding_at <= ?4
           AND device != ?5 AND device != ?6",
    )?;
    query.query_map(
        params![sql(scope.account.get())?, sql(scope.restore)?, now - queue::SOUND_FOR, now, sql(scope.device.get())?, incumbent.unwrap_or(0)],
        |row| device_save(row, scope.restore),
    )?.collect()
}

pub fn save(
    tx: &Transaction<'_>, scope: Scope, request: &SaveRequest, now: i64, received_at: i64, kept_at: u64,
    current_place: &dyn Fn(DeviceId) -> Option<PlaceId>,
) -> Result<(Written<SaveAnswer>, bool)> {
    let identity = invalid(request.write.identity())?;
    let book = receipts::Book::load(tx, identity)?;
    let decision = book.decide(&identity, scope, kept_at);
    if let Decision::Previous(saved) = decision {
        let outcome = invalid(serde_json::from_slice::<KeptOutcome>(&saved.outcome))?.outcome()?;
        let answer = SaveAnswer { identity, floor: identity.number.get(), revision: saved.revision, outcome };
        return Ok((Written::new(answer, None), false));
    }

    let (revision, device) = state(tx, scope.account)?;
    let reason = match decision {
        Decision::ConflictingReuse => Some(Refused::ConflictingReuse),
        Decision::TooOld => Some(Refused::TooOld),
        Decision::New | Decision::Previous(_) => None,
    };
    if let Some(reason) = reason {
        let answer = SaveAnswer { identity, floor: book.floor, revision, outcome: Outcome::Refused(reason) };
        return Ok((Written::new(answer, None), false));
    }

    let incumbent = authority(tx, scope, device)?;
    let candidates = candidates(tx, scope, device, now)?;
    let candidates = candidates.iter().collect::<Vec<_>>();
    // The common receipt check above already established New, before any
    // queue reads or clock and place checks. Core decides the domain outcome.
    let turn = SaveTurn {
        state: State { revision, authority: incumbent.as_ref() },
        candidates: &candidates, current_place, received_at, now,
    };
    let SaveDecision::New { answer, store, authority_changed } =
        invalid(queue::save(request, scope, book.floor, None, turn))?
    else { return Err(rusqlite::Error::InvalidQuery) };

    let account = sql(scope.account.get())?;
    let mut notice = None;
    if let Some(save) = store {
        let sounding_at = (save.sound_evidence != SoundEvidence::Unknown).then_some(save.entry.saved_at);
        let stored = tx.execute(
            "INSERT INTO device_queues (device, account, saved_restore, sounding_at, saved) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (device) DO UPDATE SET saved_restore = excluded.saved_restore,
             sounding_at = excluded.sounding_at, saved = excluded.saved WHERE account = excluded.account",
            params![sql(scope.device.get())?, account, sql(scope.restore)?, sounding_at, invalid(encode(&save))?.bytes()],
        )?;
        if stored != 1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    if authority_changed {
        let device = answer.authority_device().ok_or(rusqlite::Error::InvalidQuery)?;
        tx.execute(
            "INSERT INTO queue_state (account, revision, device) VALUES (?1, ?2, ?3)
             ON CONFLICT (account) DO UPDATE SET revision = excluded.revision, device = excluded.device",
            params![account, sql(answer.revision)?, sql(device.get())?],
        )?;
        notice = Some((line::Kind::Queue, answer.revision));
    }
    receipts::remember(tx, identity, kept_at, answer.revision, &invalid(serde_json::to_vec(&answer.outcome))?)?;
    Ok((Written::new(answer, notice), true))
}

pub fn read(
    tx: &Transaction<'_>, scope: Scope, now: i64, current_place: impl FnOnce(DeviceId) -> Option<PlaceId>,
) -> Result<ReadAnswer> {
    let (revision, device) = state(tx, scope.account)?;
    let authority = authority(tx, scope, device)?;
    Ok(queue::read(State { revision, authority: authority.as_ref() }, now, current_place))
}
