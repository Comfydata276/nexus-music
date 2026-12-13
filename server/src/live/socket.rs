use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{Request, Response, StatusCode};
use hyper::body::Incoming;
use nexus_core::nexus::account::{NotSignedIn, Refusal, RequestHead};
use nexus_core::nexus::kept::Fingerprint;
use nexus_core::nexus::line::{
    ClientFrame, End, Envelope, HEARTBEAT_MS, MAX_TEXT_BYTES, REVALIDATE_MS,
    SILENCE_MS, ServerFrame,
};
use nexus_core::nexus::jam::limits::TO_HOST_MAX;
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout, timeout_at};

use super::{Asks, Config, Registration, encode, mailbox::{Mailbox, Stop}};
use crate::accounts::admit::{Caller, Shown};
use crate::accounts::session::{Accounts, refused};
use crate::jam::Jams;
use crate::bounds::{ANSWER_DEADLINE, LIVE_WRITE_DEADLINE};
use crate::serve::GivenUp;

const HEARTBEAT: Duration = Duration::from_millis(HEARTBEAT_MS);
const SILENCE: Duration = Duration::from_millis(SILENCE_MS);
const REVALIDATE: Duration = Duration::from_millis(REVALIDATE_MS);
const TOUCH: Duration = Duration::from_secs(60 * 60);

pub(crate) struct Live {
    pub accounts: Arc<Accounts>,
    pub config: Config,
}

impl Live {
    pub(crate) async fn upgrade(
        self: Arc<Self>,
        request: Request<Incoming>,
        head: RequestHead,
        hash: Fingerprint,
        shown: Shown,
        (released, given_up): (Arc<Notify>, GivenUp),
        asks: Asks,
    ) -> Response<Body> {
        let (mut parts, _) = request.into_parts();
        let Ok(upgrade) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else {
            return crate::serve::refusal(StatusCode::BAD_REQUEST);
        };
        if asks.host {
            self.config.registry.keep_time();
        }
        let jams = self.config.jams.clone().filter(|_| asks.jams);
        if let Some(jams) = &jams {
            jams.keep_time();
        }
        let opening = self.accounts.open_line(head, &hash, shown, &self.config, asks.host);
        let (line, caller) = match timeout(ANSWER_DEADLINE, opening).await {
            Ok(Ok(line)) => line,
            Ok(Err(answer)) => return crate::serve::session_response(answer),
            Err(_) => return crate::serve::session_response(refused(Refusal::Busy { retry_after_seconds: None })),
        };
        upgrade
            .read_buffer_size(4 * 1024)
            .write_buffer_size(0)
            // And one Jam message, part of which may still be waiting when another is written.
            .max_write_buffer_size(MAX_TEXT_BYTES + 32 + jams.as_ref().map_or(0, |_| TO_HOST_MAX + 64))
            .max_frame_size(MAX_TEXT_BYTES)
            .max_message_size(MAX_TEXT_BYTES)
            .on_upgrade(move |socket| async move {
                // Hyper must send the 101 before the socket becomes a line. The listener
                // gives back both HTTP permits before waking us to send Ready.
                released.notified().await;
                serve_line(socket, line, &self.accounts, caller, hash, (jams.as_deref(), given_up)).await;
            })
    }
}

async fn serve_line(
    mut socket: WebSocket,
    line: Registration,
    accounts: &Accounts,
    caller: Caller,
    hash: Fingerprint,
    jams: (Option<&Jams>, GivenUp),
) {
    let mut stopped = line.output.subscribe();
    let stop = run(&mut socket, &line, accounts, caller, hash, jams, &mut stopped).await;
    line.registry.close(line.key, stop);
    match stop {
        Stop::Ended(reason) => {
            let Some(end) = encode(ServerFrame::End(reason)).and_then(|bytes| bytes.try_into().ok()) else { return };
            let _ = timeout(LIVE_WRITE_DEADLINE, async {
                socket.send(Message::Text(end)).await?;
                socket.send(Message::Close(None)).await
            }).await;
        }
        Stop::PeerClosed => {
            // The WebSocket library queued its close response while reading.
            let _ = timeout(LIVE_WRITE_DEADLINE, socket.recv()).await;
        }
        // Every other cause closes the socket without a word, as before they were told apart.
        _ => {}
    }
}

fn ending_if_known(stopped: &watch::Receiver<Option<Stop>>) -> Stop {
    stopped.borrow().unwrap_or(Stop::Silence)
}

async fn ending(stopped: &mut watch::Receiver<Option<Stop>>) -> Stop {
    loop {
        if let Some(stop) = *stopped.borrow_and_update() {
            return stop;
        }
        if stopped.changed().await.is_err() {
            return Stop::Transport;
        }
    }
}

async fn discarded_ending(output: &Mailbox, stopped: &mut watch::Receiver<Option<Stop>>) -> Option<Stop> {
    if !output.is_discarded() {
        return None;
    }
    // The keeper has retired the place. Its durable fence may still be writing.
    Some(timeout(LIVE_WRITE_DEADLINE, ending(stopped)).await.unwrap_or(Stop::Refused))
}

fn stop_for(refusal: Refusal) -> Stop {
    match refusal {
        Refusal::NotSignedIn(NotSignedIn::SessionEnded) => Stop::Ended(End::SessionEnded),
        Refusal::NotSignedIn(NotSignedIn::DataPutBack) => Stop::Ended(End::DataPutBack),
        _ => Stop::Refused,
    }
}

async fn run(
    socket: &mut WebSocket,
    line: &Registration,
    accounts: &Accounts,
    caller: Caller,
    hash: Fingerprint,
    (jams, given_up): (Option<&Jams>, GivenUp),
    stopped: &mut watch::Receiver<Option<Stop>>,
) -> Stop {
    let opened = Instant::now();
    let mut heard = opened;
    let mut touch_at = opened + TOUCH;
    let mut said_ready = false;
    let mut heartbeat = interval_at(opened + HEARTBEAT, HEARTBEAT);
    let mut check_by = opened + REVALIDATE;
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);

    let check = || accounts.admission.check_line(line.key.restore, caller).map_err(stop_for);
    if let Err(stop) = check() {
        return stop;
    }
    loop {
        if let Some(stop) = *stopped.borrow() {
            return stop;
        }
        let now = Instant::now();
        let silent_at = heard + SILENCE;
        if now >= silent_at {
            return Stop::Silence;
        }
        if now >= check_by {
            if let Err(stop) = check() {
                return stop;
            }
            check_by = now + REVALIDATE;
        }
        tokio::select! {
            stop = ending(stopped) => return stop,
            _ = sleep_until(silent_at) => return ending_if_known(stopped),
            _ = sleep_until(check_by) => {}
            _ = heartbeat.tick() => {
                if !line.registry.heartbeat(line.key) {
                    return discarded_ending(&line.output, stopped).await.unwrap_or(Stop::Stalled);
                }
            }
            text = line.output.next() => {
                if let Some(stop) = discarded_ending(&line.output, stopped).await {
                    return stop;
                }
                let now = Instant::now();
                let write_by = (now + LIVE_WRITE_DEADLINE).min(silent_at);
                if now >= write_by {
                    return Stop::Silence;
                }
                // A write under backpressure must not postpone the next session check.
                if write_by >= check_by {
                    if let Err(stop) = check() {
                        return stop;
                    }
                    check_by = now + REVALIDATE;
                }
                let Ok(text) = text.try_into() else { return Stop::Transport };
                let mut started = false;
                tokio::select! {
                    biased;
                    stop = ending(stopped) => {
                        // A write already on the wire must not be flushed with End. Whoever
                        // ended the line has already told the judge why.
                        return if started { Stop::Transport } else { stop };
                    }
                    written = timeout_at(write_by, async {
                        started = true;
                        socket.send(Message::Text(text)).await
                    }) => match written {
                        Ok(Ok(())) => {}
                        // The socket holds what is left of a Jam message and goes on with it
                        // before whatever is next: the line's own next write says whether the
                        // line is lost, as it would with no Jam, and in the same time.
                        Err(_) if line.output.jam_is_stuck() => given_up.say(),
                        _ => return Stop::Transport,
                    }
                }
                line.output.sent();
                said_ready = true;
            }
            // A judged line is not read until its first word has been written (4.2).
            message = socket.recv(), if said_ready && (!line.host || line.output.word_written()) => {
                let now = Instant::now();
                if now >= silent_at {
                    return ending_if_known(stopped);
                }
                if let Err(stop) = check() {
                    return stop;
                }
                check_by = now + REVALIDATE;
                if !line.registry.count_input(line.key, now) {
                    return discarded_ending(&line.output, stopped).await.unwrap_or(Stop::TooMany);
                }
                let frame = match message {
                    Some(Ok(Message::Text(text))) => match ClientFrame::read(text.as_bytes()) {
                        // To a line that did not ask for Jams, a word there is not.
                        Ok(ClientFrame::Jam(_)) if jams.is_none() => return Stop::Unreadable,
                        Ok(frame) => Some(frame),
                        // One badly made is the Jam's to answer, and costs the line nothing.
                        Err(_) if jams.is_some() && Envelope::meant(text.as_bytes()) => None,
                        Err(_) => return Stop::Unreadable,
                    },
                    // Tungstenite handles the protocol pong as the next read/write is polled.
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_))) => return Stop::PeerClosed,
                    // A frame the server will not take clears the seat at once; only real
                    // transport trouble gets the ten seconds (4.3).
                    Some(Ok(Message::Binary(_))) => return Stop::Unreadable,
                    Some(Err(error)) => return read_failure(&error),
                    None => return Stop::Transport,
                };
                heard = now;
                line.output.heard(now);
                if now >= touch_at {
                    tokio::select! {
                        biased;
                        stop = ending(stopped) => return stop,
                        touched = timeout(LIVE_WRITE_DEADLINE, accounts.touch_line(caller, line.key.restore, hash.clone())) => {
                            match touched {
                                Ok(Ok(())) => touch_at = now + TOUCH,
                                Ok(Err(refusal)) => return stop_for(refusal),
                                Err(_) => return Stop::Transport,
                            }
                        }
                    }
                }
                match frame {
                    Some(ClientFrame::Peer(peer)) => line.registry.deliver(line, peer),
                    // A line that did not ask for words may not report: as a frame the server
                    // cannot read, the way it was before reports existed.
                    Some(ClientFrame::Sound(sound)) => {
                        if !line.registry.report(line.key, sound) {
                            return Stop::Unreadable;
                        }
                    }
                    Some(ClientFrame::Jam(message)) => {
                        if let Some(jams) = jams {
                            jams.host(line.key, Some(&message));
                        }
                    }
                    Some(ClientFrame::Heartbeat {}) => {}
                    None => {
                        if let Some(jams) = jams {
                            jams.host(line.key, None);
                        }
                    }
                }
            }
        }
    }
}


/// Why a read failed: the connection itself, or a frame the decoder would not take (bytes
/// that are not UTF-8, a frame over the size limit, a protocol error).
fn read_failure(error: &axum::Error) -> Stop {
    if was_unreadable(error) { Stop::Unreadable } else { Stop::Transport }
}

/// Whether it was a frame that the decoder would not take.
pub(crate) fn was_unreadable(error: &axum::Error) -> bool {
    use std::error::Error;
    use tungstenite::Error as Ws;
    use tungstenite::error::ProtocolError;
    match error.source().and_then(|inner| inner.downcast_ref::<Ws>()) {
        // The connection ending without a close frame is the connection failing.
        Some(Ws::Protocol(ProtocolError::ResetWithoutClosingHandshake)) => false,
        Some(Ws::Capacity(_) | Ws::Protocol(_) | Ws::Utf8(_) | Ws::AttackAttempt) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_discarded_line_waits_for_the_confirmed_end_with_a_deadline() {
        let output = Mailbox::default();
        let mut stop = output.subscribe();
        assert!(discarded_ending(&output, &mut stop).await.is_none());
        output.discard();

        let pending = discarded_ending(&output, &mut stop);
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("discard is not a confirmed end"),
            _ = std::future::ready(()) => {}
        }
        output.ended(Stop::Ended(End::SessionEnded));
        assert!(matches!(pending.await, Some(Stop::Ended(End::SessionEnded))));

        let unconfirmed = Mailbox::default();
        let mut stop = unconfirmed.subscribe();
        unconfirmed.discard();
        assert!(matches!(discarded_ending(&unconfirmed, &mut stop).await, Some(Stop::Refused)));
    }
}
