//! Typed sharing calls on an app-session worker. The account machine owns the
//! transport and its receipt processing. This checks the exact scope again
//! before a record or player projection can use a result.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use nexus_core::nexus::{
    account,
    client::AppScope,
    line::{Kind, SharingPost},
    queue,
    record,
    requests::TransportError,
    wire,
    write::Numbered,
};
use serde_json::value::RawValue;

use crate::app_nexus_calls::{self, Context, TimedReply};
use crate::nexus::clock::Observation;

#[derive(Clone)]
pub(super) struct Session {
    context: Context,
    enabled: Arc<AtomicBool>,
}

impl Session {
    pub(super) fn new(scope: AppScope) -> Option<Self> {
        let context = app_nexus_calls::current()?;
        if context.scope() != scope || context.offline || !context.verified
            || !crate::nexus::shared_state_test() || !crate::nexus::sharing_supported(scope)
        {
            return None;
        }
        Some(Self { context, enabled: Arc::new(AtomicBool::new(true)) })
    }

    pub(super) fn scope(&self) -> AppScope {
        self.context.scope()
    }

    pub(super) fn stop(&self) {
        self.enabled.store(false, Ordering::Release);
    }

    fn post(&self, path: SharingPost, bytes: &wire::WireBody) -> Result<TimedReply, TransportError> {
        self.post_guarded(path, bytes, self.enabled.clone())
    }

    fn post_guarded(&self, path: SharingPost, bytes: &wire::WireBody, permit: Arc<AtomicBool>) -> Result<TimedReply, TransportError> {
        if !self.active() || !permit.load(Ordering::Acquire) {
            return Err(TransportError::Stopped);
        }
        let reply = app_nexus_calls::post_timed(self.context, path.path(), bytes.bytes(), Some(permit.clone()))?;
        if !self.active() || !permit.load(Ordering::Acquire) {
            return Err(TransportError::Stopped);
        }
        Ok(reply)
    }

    pub(super) fn active(&self) -> bool {
        self.enabled.load(Ordering::Acquire) && app_nexus_calls::current().is_some_and(|now| {
            !now.offline && now.verified && now.scope() == self.context.scope() && crate::nexus::sharing_supported(now.scope())
        })
    }

    pub(super) fn record_page(&self, cursor: record::Cursor) -> Option<record::Page> {
        let body = account::encode(&record::ReadRequest { head: self.context.head(), cursor }).ok()?;
        let TimedReply { reply, .. } = self.post(SharingPost::Read(Kind::Record), &body).ok()?;
        checked(self.context.scope(), account::read_reply(reply.status, &reply.body).ok()?)
    }

    pub(super) fn write_record(&self, write: Numbered<record::Edit>) -> Option<(record::WriteAnswer, Box<RawValue>)> {
        let body = account::encode(&record::WriteRequest { head: self.context.head(), write, sent_at: now() }).ok()?;
        let TimedReply { reply, .. } = self.post(SharingPost::RecordWrite, &body).ok()?;
        let answer = checked(self.context.scope(), account::read_reply(reply.status, &reply.body).ok()?)?;
        let receipt = serde_json::from_slice(&reply.body).ok()?;
        Some((answer, receipt))
    }

    pub(super) fn queue_page(&self, clock: Option<queue::ClockReport>) -> Option<(queue::View, Option<Observation>)> {
        let body = account::encode(&queue::ReadRequest { head: self.context.head(), clock }).ok()?;
        let TimedReply { reply, clock } = self.post(SharingPost::Read(Kind::Queue), &body).ok()?;
        let page = checked(self.context.scope(), account::read_reply::<queue::ReadAnswer>(reply.status, &reply.body).ok()?)?;
        Some((page.current, clock))
    }

    pub(super) fn save_queue(
        &self, write: Numbered<queue::Capture>, clock: Option<queue::ClockReport>, permit: Arc<AtomicBool>,
    ) -> Option<(queue::SaveAnswer, Option<Observation>)> {
        let body = account::encode(&queue::SaveRequest { head: self.context.head(), write, sent_at: now(), clock }).ok()?;
        let TimedReply { reply, clock } = self.post_guarded(SharingPost::QueueSave, &body, permit).ok()?;
        let answer = checked(self.context.scope(), account::read_reply(reply.status, &reply.body).ok()?)?;
        Some((answer, clock))
    }

    pub(super) fn recent(&self, cursor: Option<u64>) -> Option<record::RecentPage> {
        let body = account::encode(&record::RecentRequest { head: self.context.head(), cursor }).ok()?;
        let TimedReply { reply, .. } = self.post(SharingPost::Read(Kind::Recent), &body).ok()?;
        checked(self.context.scope(), account::read_reply(reply.status, &reply.body).ok()?)
    }
}

fn checked<T>(scope: AppScope, answer: account::Reply<T>) -> Option<T> {
    match answer {
        account::Reply::Done { result, receipt } if scope.accepts_receipt(&receipt) => Some(result),
        _ => None,
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::account::SessionId;

    #[test]
    fn a_recent_projection_cannot_cross_a_listening_deletion_or_restore() {
        let wire = include_bytes!("../../core/tests/fixtures/record/recent-starts.reply.json");
        let decode = || account::read_reply::<record::RecentPage>(200, wire).unwrap();
        let account::Reply::Done { receipt, .. } = decode() else { panic!("the fixture must be a success"); };
        let scope = AppScope {
            generation: 5, backend: receipt.stamp.backend, account: receipt.stamp.account,
            life: receipt.stamp.life, restore: receipt.stamp.restore, session: SessionId::new(1).unwrap(),
        };
        assert!(checked(scope, decode()).is_some());
        assert!(checked(AppScope { life: scope.life + 1, ..scope }, decode()).is_none());
        assert!(checked(AppScope { restore: scope.restore + 1, ..scope }, decode()).is_none());
    }
}
