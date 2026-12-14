//! A held listening history (H1, design 12.5). A server put back to a copy from before a person
//! deleted their history has that history again. It shows it to nobody and adds nothing to it
//! until that person has said what becomes of it: keep it, or delete it again.
//!
//! One call, over the account's own session: what the history is now, and the answer. Every
//! other call goes on refusing a held history in the one word it always had ("denied"). Only an
//! app that saw [`CAPABILITY`] in the server's `hello` makes this one, so only such an app ever
//! hears "held".

use super::*;
use crate::nexus::account::{PASSWORD_REQUEST_MAX_BYTES, Password, RequestId};

pub const CAPABILITY: &str = "held_history_1";
pub const PATH: &str = "/nexus/api/events/held";

/// What the person says becomes of it.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// It stays, as the copy brought it back.
    Keep {},
    /// It goes, as it went before. The password is proved as it is for any deletion.
    DeleteAgain { request_id: RequestId, password: Password },
}

impl wire::Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        match Fields::read(raw)?.select(&["keep", "delete_again"])? {
            ("keep", raw) => Fields::read(raw).map(|_| Self::Keep {}),
            (_, raw) => {
                let fields = Fields::read(raw)?;
                Ok(Self::DeleteAgain { request_id: fields.get("request_id")?, password: fields.get("password")? })
            }
        }
    }
}

wire::object!(
    /// No answer: only what the history is now.
    Request { head: RequestHead, answer: Option<Answer> }
);
impl wire::Message for Request {
    const MAX_BYTES: usize = PASSWORD_REQUEST_MAX_BYTES;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum History {
    /// It waits for the person's answer.
    Held,
    /// There is nothing to answer: it is read and added to as ever.
    Open,
}

impl wire::Value for History {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, |word| match word {
            "held" => Some(Self::Held),
            "open" => Some(Self::Open),
            _ => None,
        })
    }
}

wire::object!(
    /// What the history is, the answer (if one was sent) taken. An answer to a history that is
    /// not held is refused, and changes nothing.
    #[derive(Clone, Copy)]
    Now { history: History }
);
impl ReplyResult for Now {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::proto::SPEAKS;

    fn head() -> RequestHead {
        RequestHead { speaks: SPEAKS, restore: 3 }
    }

    #[test]
    fn the_call_is_said_in_these_words() {
        let words = |answer| String::from_utf8(wire::encode(&Request { head: head(), answer }).unwrap().bytes().to_vec()).unwrap();
        let start = format!(r#"{{"head":{},"answer":"#, serde_json::to_string(&head()).unwrap());
        assert_eq!(words(None), format!("{start}null}}"));
        assert_eq!(words(Some(Answer::Keep {})), format!(r#"{start}{{"keep":{{}}}}}}"#));
        let delete = || Answer::DeleteAgain { request_id: RequestId::new(9).unwrap(), password: Password::presented("made up words").unwrap() };
        assert_eq!(words(Some(delete())), format!(r#"{start}{{"delete_again":{{"request_id":9,"password":"made up words"}}}}}}"#));
        for answer in [None, Some(Answer::Keep {}), Some(delete())] {
            let request = Request { head: head(), answer };
            assert_eq!(wire::read::<Request>(wire::encode(&request).unwrap().bytes()), Ok(request));
        }
        assert!(!format!("{:?}", delete()).contains("made up"), "a password is never in a log");
        assert_eq!(serde_json::to_string(&Now { history: History::Held }).unwrap(), r#"{"history":"held"}"#);
        assert_eq!(serde_json::to_string(&Now { history: History::Open }).unwrap(), r#"{"history":"open"}"#);
    }

    #[test]
    fn an_answer_is_one_of_the_two_or_the_call_is_malformed() {
        let start = format!(r#"{{"head":{},"answer":"#, serde_json::to_string(&head()).unwrap());
        for wrong in [
            r#""keep"}"#, "{}}", r#"{"later":{}}}"#, r#"{"keep":{},"delete_again":{"request_id":9,"password":"p"}}}"#,
            r#"{"delete_again":{}}}"#, r#"{"delete_again":{"request_id":9}}}"#, r#"{"delete_again":{"request_id":9,"password":""}}}"#,
        ] {
            assert_eq!(wire::read::<Request>(format!("{start}{wrong}").as_bytes()), Err(BadMessage::Form), "{wrong}");
        }
        assert_eq!(wire::read::<Request>(format!(r#"{{"head":{}}}"#, serde_json::to_string(&head()).unwrap()).as_bytes()), Err(BadMessage::Form),
            "a call without the field is nobody's");
        assert_eq!(wire::read_value::<Now>(br#"{"history":"denied"}"#, 100), Err(BadMessage::Form));
    }
}
