use super::*;
use crate::nexus::account::{AccountId, NotSignedIn, Stamp, StampTag};
use crate::nexus::asks::write_reply;
use crate::nexus::proto::BackendId;

fn receipt() -> Receipt {
    let stamp = Stamp { backend: BackendId::from_bytes([3; 16]), restore: 2, account: AccountId::new(4).unwrap(), life: 3, change: 1, tag: StampTag::from_bytes([7; 32]) };
    Receipt { stamp, music_login_count: 1 }
}

fn read(status: u16, reply: Reply<Answer>, ours: bool) -> Result<Answer, Trouble> {
    outcome(status, write_reply(&reply).unwrap().bytes(), |_| ours)
}

#[test]
fn an_answer_is_one_only_from_the_account_that_was_asked() {
    let done = |result| Reply::Done { result, receipt: receipt() };
    let taken = Answer::Taken { count: 3 };
    assert_eq!(read(200, done(taken.clone()), true), Ok(taken.clone()));
    assert_eq!(read(200, done(taken), false), Err(Trouble::Stopped));
    let off = Trouble::Refused { reason: Refusal::NotSetUp };
    assert_eq!(read(200, done(Answer::Refused { reason: Refusal::NotSetUp }), true), Err(off));
    assert_eq!(outcome(200, b"<html>", |_| true), Err(Trouble::NoAnswer));
}

#[test]
fn every_refusal_is_a_trouble() {
    let of = |reason: account::Refusal| read(reason.status(), Reply::Refused(reason), true).unwrap_err();
    let refused = |reason| Trouble::Refused { reason };
    assert_eq!(of(account::Refusal::Busy { retry_after_seconds: Wait::new(7) }), Trouble::Busy { wait_ms: 7_000 });
    assert_eq!(of(account::Refusal::Busy { retry_after_seconds: None }), Trouble::Busy { wait_ms: BUSY_MS });
    assert_eq!(of(account::Refusal::TooManyTries(Wait::new(60).unwrap())), Trouble::Busy { wait_ms: 60_000 });
    assert_eq!(of(account::Refusal::NotAllowed(NotAllowed::Denied)), refused(Refusal::SwitchedOff));
    assert_eq!(of(account::Refusal::NotAllowed(NotAllowed::AccountOff)), Trouble::Stopped);
    assert_eq!(of(account::Refusal::NotSignedIn(NotSignedIn::SessionEnded)), Trouble::Stopped);
    assert_eq!(of(account::Refusal::NotDealtWith), refused(Refusal::NotDealtWith));
}

#[test]
fn only_what_was_turned_down_is_known_not_to_have_been_taken() {
    assert_eq!(Trouble::of_call(AppResult::Checked), None);
    assert_eq!(Trouble::of_call(AppResult::NotAvailable), Some(Trouble::Refused { reason: Refusal::NotSetUp }));
    assert_eq!(Trouble::of_call(AppResult::Stopped), Some(Trouble::Stopped));
    for lost in [AppResult::Unreachable, AppResult::NoRoom, AppResult::HelloPending, AppResult::Invalid, AppResult::Unsure] {
        assert_eq!(Trouble::of_call(lost), Some(Trouble::NoAnswer));
    }
    assert!(Trouble::NoAnswer.may_have_been_taken() && Trouble::Busy { wait_ms: 1 }.may_have_been_taken());
    assert!(!Trouble::Refused { reason: Refusal::Busy }.may_have_been_taken());
}
