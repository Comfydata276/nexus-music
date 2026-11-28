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
    ClientFrame, End, HEARTBEAT_MS, MAX_TEXT_BYTES, REVALIDATE_MS,
    SILENCE_MS, ServerFrame,
};
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout, timeout_at};

use super::{Config, Registration, encode, mailbox::Stop};
use crate::accounts::admit::{Caller, Shown};
use crate::accounts::session::{Accounts, refused};
use crate::bounds::{ANSWER_DEADLINE, LIVE_WRITE_DEADLINE};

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
        released: Arc<Notify>,
    ) -> Response<Body> {
        let (mut parts, _) = request.into_parts();
        let Ok(upgrade) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else {
            return crate::serve::refusal(StatusCode::BAD_REQUEST);
        };
        let opening = self.accounts.open_line(head, &hash, shown, &self.config);
        let (line, caller) = match timeout(ANSWER_DEADLINE, opening).await {
            Ok(Ok(line)) => line,
            Ok(Err(answer)) => return crate::serve::session_response(answer),
            Err(_) => return crate::serve::session_response(refused(Refusal::Busy { retry_after_seconds: None })),
        };
        upgrade
            .read_buffer_size(4 * 1024)
            .write_buffer_size(0)
            .max_write_buffer_size(MAX_TEXT_BYTES + 32)
            .max_frame_size(MAX_TEXT_BYTES)
            .max_message_size(MAX_TEXT_BYTES)
            .on_upgrade(move |socket| async move {
                // Hyper must send the 101 before the socket becomes a line. The listener
                // gives back both HTTP permits before waking us to send Ready.
                released.notified().await;
                serve_line(socket, line, &self.accounts, caller, hash).await;
            })
    }
}

async fn serve_line(
    mut socket: WebSocket,
    line: Registration,
    accounts: &Accounts,
    caller: Caller,
    hash: Fingerprint,
) {
    let mut stopped = line.output.subscribe();
    let stop = run(&mut socket, &line, accounts, caller, hash, &mut stopped).await;
    line.registry.close(line.key);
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
        Stop::Silent => {}
    }
}

fn ending_if_known(stopped: &watch::Receiver<Option<Stop>>) -> Stop {
    stopped.borrow().unwrap_or(Stop::Silent)
}

async fn ending(stopped: &mut watch::Receiver<Option<Stop>>) -> Stop {
    loop {
        if let Some(stop) = *stopped.borrow_and_update() {
            return stop;
        }
        if stopped.changed().await.is_err() {
            return Stop::Silent;
        }
    }
}

fn stop_for(refusal: Refusal) -> Stop {
    match refusal {
        Refusal::NotSignedIn(NotSignedIn::SessionEnded) => Stop::Ended(End::SessionEnded),
        Refusal::NotSignedIn(NotSignedIn::DataPutBack) => Stop::Ended(End::DataPutBack),
        _ => Stop::Silent,
    }
}

async fn run(
    socket: &mut WebSocket,
    line: &Registration,
    accounts: &Accounts,
    caller: Caller,
    hash: Fingerprint,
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
            return Stop::Silent;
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
                    return ending_if_known(stopped);
                }
            }
            text = line.output.next() => {
                if let Some(stop) = *stopped.borrow() {
                    return stop;
                }
                let now = Instant::now();
                let write_by = (now + LIVE_WRITE_DEADLINE).min(silent_at);
                if now >= write_by {
                    return Stop::Silent;
                }
                // A write under backpressure must not postpone the next session check.
                if write_by >= check_by {
                    if let Err(stop) = check() {
                        return stop;
                    }
                    check_by = now + REVALIDATE;
                }
                let Ok(text) = text.try_into() else { return Stop::Silent };
                tokio::select! {
                    biased;
                    _ = ending(stopped) => {
                        // If a write may be partially on the wire, do not flush it as
                        // part of an ending. Close the transport immediately.
                        return Stop::Silent;
                    }
                    written = timeout_at(write_by, socket.send(Message::Text(text))) => {
                        if !matches!(written, Ok(Ok(()))) {
                            return Stop::Silent;
                        }
                    }
                }
                line.output.sent();
                said_ready = true;
            }
            message = socket.recv(), if said_ready => {
                let now = Instant::now();
                if now >= silent_at {
                    return ending_if_known(stopped);
                }
                if let Err(stop) = check() {
                    return stop;
                }
                check_by = now + REVALIDATE;
                if !line.registry.count_input(line.key, now) {
                    return ending_if_known(stopped);
                }
                let frame = match message {
                    Some(Ok(Message::Text(text))) => match ClientFrame::read(text.as_bytes()) {
                        Ok(frame) => frame,
                        Err(_) => return Stop::Silent,
                    },
                    // Tungstenite handles the protocol pong as the next read/write is polled.
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_))) => return Stop::PeerClosed,
                    _ => return Stop::Silent,
                };
                heard = now;
                if now >= touch_at {
                    tokio::select! {
                        biased;
                        stop = ending(stopped) => return stop,
                        touched = timeout(LIVE_WRITE_DEADLINE, accounts.touch_line(caller, line.key.restore, hash.clone())) => {
                            match touched {
                                Ok(Ok(())) => touch_at = now + TOUCH,
                                Ok(Err(refusal)) => return stop_for(refusal),
                                Err(_) => return Stop::Silent,
                            }
                        }
                    }
                }
                if let ClientFrame::Peer(peer) = frame {
                    line.registry.deliver(line, peer);
                }
            }
        }
    }
}
