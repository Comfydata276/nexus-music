//! One worker per core-issued opening. It owns the only WebSocket and has no retry loop.
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_core::nexus::account::{self, NexusOrigin};
use nexus_core::nexus::client::{
    AnswerBody, AppScope, Client, Given, HostLineEffect, HostLineEvent, LineCursors, LineEffect, LineEvent, LineId, LinePermit, LineReport,
    LineSend, LineStatus, LineUpdate,
};
use nexus_core::nexus::line;
use socket2::{Domain, Socket, Type};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::{Response, header};
use tungstenite::protocol::{Message, WebSocketConfig};
use tungstenite::{Error, HandshakeError};
use zeroize::Zeroizing;

use super::helpers::{self, Helpers, StartError};
use super::{call, clock, own_program, signin, test_var};

mod wait;
use wait::{Interest, Wait};

pub(crate) mod guest;

pub(super) const RESOLVE_ARG: &str = "--nexus-live-resolve";
const POLL: Duration = Duration::from_millis(20);
const WRITE_WAIT_MS: u64 = 2_000;
const MAX_ADDRESSES: usize = 16;
const REFUSAL_BYTES: usize = 4096;

#[cfg(test)]
#[test]
fn the_line_keeps_steering_during_scoped_sharing_changes() {
    let scope = AppScope {
        generation: 1, backend: nexus_core::nexus::proto::BackendId::from_bytes([1; 16]),
        account: account::AccountId::new(1).unwrap(), session: account::SessionId::new(1).unwrap(), restore: 1, life: 1,
    };
    let mut driver = Driver::new(true, false);
    driver.set_scope(Some(scope));
    assert!(matches!(driver.policy(scope), LineEvent::Configure { steering: true, sharing: false, .. }));
    assert!(matches!(driver.sharing(scope, true), Some(LineEvent::Configure { steering: true, sharing: true, .. })));
    let old = AppScope { generation: 0, ..scope };
    assert!(driver.sharing(old, false).is_none());
    assert!(matches!(driver.sharing(scope, false), Some(LineEvent::Configure { steering: true, sharing: false, .. })));
}

#[cfg(test)]
#[test]
fn one_host_asks_for_words_and_carries_the_latest_report() {
    let scope = AppScope {
        generation: 1, backend: nexus_core::nexus::proto::BackendId::from_bytes([1; 16]),
        account: account::AccountId::new(1).unwrap(), session: account::SessionId::new(1).unwrap(), restore: 1, life: 1,
    };
    let playing = LineReport { act: line::Act::new(9), sounding: true, started_at_ms: Some(5), ..LineReport::default() };
    let mut driver = Driver::new(true, true);
    // Before any session, the state is kept for the configuration.
    assert!(driver.report(playing).is_none());
    driver.set_scope(Some(scope));
    assert!(matches!(driver.policy(scope),
        LineEvent::Host(HostLineEvent::Configure { report, sharing: false, .. }) if report == playing));
    let quiet = LineReport::default();
    assert!(matches!(driver.report(quiet), Some(LineEvent::Host(HostLineEvent::Report { report, .. })) if report == quiet));
    // Steer mode never configures a host line or reports.
    let mut steer = Driver::new(true, false);
    steer.set_scope(Some(scope));
    assert!(steer.report(playing).is_none());
    assert!(matches!(steer.policy(scope), LineEvent::Configure { .. }));
}

#[cfg(test)]
#[test]
fn a_sign_out_report_stays_with_its_session() {
    let scope = AppScope {
        generation: 1, backend: nexus_core::nexus::proto::BackendId::from_bytes([1; 16]),
        account: account::AccountId::new(1).unwrap(), session: account::SessionId::new(1).unwrap(), restore: 1, life: 1,
    };
    let leaving = LineReport {
        act: line::Act::new(9), sounding: true, leaving: true, started_at_ms: Some(5), ..LineReport::default()
    };
    let mut driver = Driver::new(true, true);
    assert!(driver.set_scope(Some(scope)));
    assert!(matches!(driver.report(leaving), Some(LineEvent::Host(HostLineEvent::Report { scope: current, report }))
        if current == scope && report == leaving), "the old line must still get its leave");

    let same_session = AppScope { life: 2, ..scope };
    assert!(!driver.set_scope(Some(same_session)));
    assert!(matches!(driver.policy(same_session), LineEvent::Host(HostLineEvent::Configure { report, .. })
        if report == leaving));

    assert!(!driver.set_scope(None));
    assert!(driver.report(leaving).is_none(), "there is no line to leave during sign-out");
    let signed_back_in = AppScope { generation: 2, session: account::SessionId::new(2).unwrap(), ..scope };
    assert!(driver.set_scope(Some(signed_back_in)));
    assert!(matches!(driver.policy(signed_back_in), LineEvent::Host(HostLineEvent::Configure { report, .. })
        if report == LineReport::default()), "re-sign-in must start with a quiet, nonterminal report");

    let playing = LineReport { leaving: false, ..leaving };
    assert!(driver.report(playing).is_some());
    let another_account = AppScope {
        generation: 3, account: account::AccountId::new(2).unwrap(), session: account::SessionId::new(3).unwrap(), ..scope
    };
    assert!(driver.set_scope(Some(another_account)));
    assert!(matches!(driver.policy(another_account), LineEvent::Host(HostLineEvent::Configure { report, .. })
        if report == LineReport::default()), "a replacement account must not inherit a claim");
}

/// One clock for core's permits, callbacks and wakeups. It includes suspended time.
pub(super) fn now_ms() -> u64 {
    #[cfg(windows)]
    return unsafe {
        // No arguments or pointers. The result is elapsed milliseconds since boot.
        windows::Win32::System::SystemInformation::GetTickCount64()
    };
    #[cfg(target_os = "linux")]
    {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // CLOCK_BOOTTIME is monotonic and includes sleep; time is a valid output buffer.
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) } == 0 {
            return time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000;
        }
    }
    #[cfg(not(windows))]
    {
        static START: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);
        START.elapsed().as_millis() as u64
    }
}

/// Transport state held under the account machine's lock. Only the worker owns I/O.
pub(super) struct Driver {
    steering: bool,
    /// One-host mode (design D2, 5.6): the line asks for words and carries reports.
    one_host: bool,
    /// The latest state the link handed over, for a fresh configuration.
    report: LineReport,
    sharing: bool,
    scope: Option<AppScope>,
    next_ms: Option<u64>,
    opening: Option<LineId>,
    pub(super) connecting: bool,
    worker: Option<(LineId, Worker)>,
    clock: Option<(LineId, clock::Observation)>,
}

impl Driver {
    pub(super) fn new(steering: bool, one_host: bool) -> Self {
        Self {
            steering, one_host, report: LineReport::default(), sharing: false, scope: None, next_ms: None, opening: None,
            worker: None, clock: None, connecting: false,
        }
    }

    /// A socket is open, or opening.
    pub(super) fn has_line(&self) -> bool {
        self.worker.is_some() || self.opening.is_some()
    }

    /// The line a worker holds (upgraded or not).
    pub(super) fn worker_line(&self) -> Option<LineId> {
        self.worker.as_ref().map(|(line, _)| *line)
    }

    pub(super) fn wake(&self) -> Option<(AppScope, u64)> {
        Some((self.scope?, self.next_ms?))
    }

    fn set_scope(&mut self, scope: Option<AppScope>) -> bool {
        let same_session = self.scope.zip(scope).is_some_and(|(before, after)| before.same_session(after));
        let fresh = scope.is_some() && !same_session;
        if self.scope != scope {
            self.clock = None;
        }
        // A report from a departing session, including its leave, belongs to that session.
        if self.scope.is_some() && !same_session {
            self.report = LineReport::default();
        }
        self.scope = scope;
        if fresh {
            self.sharing = false;
        }
        fresh
    }

    fn policy(&self, scope: AppScope) -> LineEvent {
        if self.one_host {
            return LineEvent::Host(HostLineEvent::Configure {
                scope, sharing: self.sharing, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
                report: self.report,
            });
        }
        LineEvent::Configure {
            scope, steering: self.steering, sharing: self.sharing,
            eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
        }
    }

    pub(super) fn sharing(&mut self, scope: AppScope, sharing: bool) -> Option<LineEvent> {
        if self.scope != Some(scope) {
            return None;
        }
        self.sharing = sharing;
        Some(self.policy(scope))
    }

    /// The link's state now (one-host mode only), kept for configuration within this session.
    /// On startup the player's state can arrive before the first session does.
    pub(super) fn report(&mut self, report: LineReport) -> Option<LineEvent> {
        if !self.one_host || (report.leaving && self.scope.is_none()) {
            return None;
        }
        self.report = report;
        Some(LineEvent::Host(HostLineEvent::Report { scope: self.scope?, report }))
    }

    pub(super) fn reduce(&mut self, client: &mut Client, mut update: LineUpdate, at_ms: u64, given: &Given) -> LineUpdate {
        let scope = client.app_session().map(|session| session.scope);
        let fresh = self.set_scope(scope);
        if let Some(scope) = scope.filter(|_| fresh) {
            merge(&mut update, client.line_happened(self.policy(scope), at_ms, given));
        }
        if let Some(line) = self.effects(&mut update) {
            let mut closed = client.line_happened(LineEvent::Closed { line }, at_ms, given);
            self.effects(&mut closed);
            merge(&mut update, closed);
        }
        update
    }

    /// Cancellation takes effect in the same core turn, including for an Open waiting
    /// behind a durable keep. Send routes only permits and never waits for the writer.
    fn effects(&mut self, update: &mut LineUpdate) -> Option<LineId> {
        let mut failed = None;
        for effect in std::mem::take(&mut update.effects) {
            match effect {
                LineEffect::Cancel { line } => {
                    crate::jam::closed(line);
                    if self.opening == Some(line) {
                        self.opening = None;
                    }
                    if self.worker.as_ref().is_some_and(|(id, _)| *id == line) {
                        self.worker = None;
                        self.clock = None;
                    }
                    if crate::link::enabled() {
                        crate::link::ingress(effect);
                    }
                }
                LineEffect::Open { permit, .. } => {
                    self.opening = Some(permit.line);
                    update.effects.push(effect);
                }
                LineEffect::Send { permit } => {
                    if !self.worker.as_ref().is_some_and(|(id, worker)| *id == permit.line && worker.send(permit)) {
                        failed = Some(permit.line);
                    }
                }
                LineEffect::Ready { .. } | LineEffect::Places { .. }
                    | LineEffect::Dispatch { .. } | LineEffect::Delivery { .. } => {
                    if crate::link::enabled() {
                        crate::link::ingress(effect);
                    }
                }
                // Cancel can repaint Connect before the window gets Show. Record the line's
                // status here while both still belong to the same account machine turn.
                LineEffect::Show { status, .. } => {
                    self.connecting = matches!(status, LineStatus::Opening | LineStatus::Reopening);
                    update.effects.push(effect);
                }
                LineEffect::Fetch { .. } => update.effects.push(effect),
                LineEffect::Host(HostLineEffect::Jams { line }) => crate::jam::opened(line),
                LineEffect::Host(HostLineEffect::Jam { line, said }) => crate::jam::heard(line, *said),
                // Words and "judging" exist only on a line configured for one host.
                LineEffect::Host(_) => {
                    if self.one_host && crate::link::enabled() {
                        crate::link::ingress(effect);
                    }
                }
            }
        }
        self.next_ms = update.next_ms;
        failed
    }

    pub(super) fn upgraded(&mut self, line: LineId, clock: Option<clock::Observation>) -> bool {
        if !self.worker.as_ref().is_some_and(|(id, _)| *id == line) {
            return false;
        }
        self.clock = clock.map(|sample| (line, sample));
        true
    }

    pub(super) fn clock_sample(&self, scope: AppScope) -> Option<(LineId, clock::Observation)> {
        if self.scope != Some(scope) {
            return None;
        }
        self.clock
    }

    pub(super) fn take_opening(&mut self, line: LineId) -> bool {
        if self.opening != Some(line) {
            return false;
        }
        self.opening = None;
        true
    }

    /// Apply the Open only after the ordinary effects, using the origin of the now-kept
    /// session. The grant at the wire independently confirms it is the verified origin.
    pub(super) fn open(&mut self, permit: LinePermit, deadline_ms: u64, nexus: Option<&str>) -> bool {
        if !self.take_opening(permit.line) {
            return true;
        }
        let worker = nexus.filter(|_| now_ms() < deadline_ms)
            .and_then(|nexus| Worker::start(permit, deadline_ms, nexus));
        if let Some(worker) = worker {
            self.worker = Some((permit.line, worker));
            return true;
        }
        false
    }
}

fn merge(update: &mut LineUpdate, next: LineUpdate) {
    update.things.extend(next.things);
    update.effects.extend(next.effects);
    update.next_ms = next.next_ms;
}

struct Cancel {
    stopped: AtomicBool,
    socket: Mutex<Option<TcpStream>>,
    wake: Mutex<Option<TcpStream>>,
    network_allowed: fn() -> bool,
}

impl Cancel {
    fn new(network_allowed: fn() -> bool) -> Self {
        Self { stopped: AtomicBool::new(false), socket: Mutex::new(None), wake: Mutex::new(None), network_allowed }
    }

    fn check(&self) -> io::Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }

    fn attach(&self, socket: &TcpStream) -> io::Result<()> {
        let mut slot = self.socket.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.check()?;
        *slot = Some(socket.try_clone()?);
        Ok(())
    }

    fn wake_pair(&self) -> io::Result<TcpStream> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let sender = TcpStream::connect(listener.local_addr()?)?;
        let (receiver, peer) = listener.accept()?;
        if peer != sender.local_addr()? {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        sender.set_nonblocking(true)?;
        sender.set_nodelay(true)?;
        receiver.set_nonblocking(true)?;
        let mut wake = self.wake.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.check()?;
        *wake = Some(sender);
        Ok(receiver)
    }

    fn notify(&self) {
        let wake = self.wake.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(mut sender) = wake.as_ref() {
            // A full socket is already readable. No window turn waits for it.
            let _ = sender.write(&[0]);
        }
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(socket) = self.socket.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        self.notify();
    }
}

struct Worker {
    cancel: Arc<Cancel>,
    inbox: SyncSender<LinePermit>,
}

impl Worker {
    fn start(permit: LinePermit, deadline_ms: u64, nexus: &str) -> Option<Self> {
        let address = NexusOrigin::typed(nexus).ok()?.call(line::LIVE).ok()?;
        let origin = address.origin();
        let https = address.wire();
        let url = format!("wss://{}", https.strip_prefix("https://")?);
        let host = origin.host().trim_matches(['[', ']']).to_owned();
        let port = origin.port();
        let cancel = Arc::new(Cancel::new(signin::line_io_allowed));
        let stopping = cancel.clone();
        let (inbox, incoming) = mpsc::sync_channel(line::MAX_WAITING_MESSAGES);
        std::thread::Builder::new().name("nexus-live".into()).spawn(move || {
            let result = if let Ok(wake) = stopping.wake_pair() {
                let wait = Wait { cancel: &stopping, wake };
                open(&host, port, &url, permit, deadline_ms, &wait, &incoming)
            } else {
                LineEvent::Closed { line: permit.line }
            };
            if stopping.check().is_ok() {
                signin::line_event(result);
            }
            stopping.stop();
        }).ok()?;
        Some(Self { cancel, inbox })
    }

    fn send(&self, permit: LinePermit) -> bool {
        if self.inbox.try_send(permit).is_err() {
            return false;
        }
        self.cancel.notify();
        true
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Interrupt TLS/WS I/O through the underlying socket. Never join on the window.
        self.cancel.stop();
    }
}

/// Name lookup can block within the OS. Keep it in a killable child, with no bearer or
/// account data. Small enough to fit in the pipe before waiting for the child to exit.
pub(super) fn resolve_in_process(mut args: impl Iterator<Item = std::ffi::OsString>) -> i32 {
    let Some(host) = args.next().and_then(|host| host.into_string().ok()) else { return 2 };
    let Some(port) = args.next().and_then(|port| port.to_str()?.parse::<u16>().ok()) else { return 2 };
    if args.next().is_some() {
        return 2;
    }
    let Ok(addresses) = (host.as_str(), port).to_socket_addrs() else { return 2 };
    let mut stdout = io::stdout().lock();
    for address in addresses.take(MAX_ADDRESSES) {
        if writeln!(stdout, "{address}").is_err() {
            return 2;
        }
    }
    0
}

fn within(cancel: &Cancel, deadline: u64) -> io::Result<()> {
    check_network(cancel, (cancel.network_allowed)())?;
    if now_ms() >= deadline {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

fn check_network(cancel: &Cancel, allowed: bool) -> io::Result<()> {
    cancel.check()?;
    if !allowed {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn resolve(host: &str, port: u16, cancel: &Cancel, deadline: u64) -> io::Result<Vec<SocketAddr>> {
    resolve_with(&helpers::HELPERS, host, port, cancel, deadline)
}

fn resolve_with(helpers: &Helpers, host: &str, port: u16, cancel: &Cancel, deadline: u64) -> io::Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let program = own_program().ok_or(io::ErrorKind::NotFound)?;
    let mut command = Command::new(program);
    command.args([RESOLVE_ARG, host, &port.to_string()]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW, as with ordinary asks.
    }
    within(cancel, deadline)?;
    let (number, _pid, stdout) = match helpers.start(
        || within(cancel, deadline).is_ok(),
        || command.spawn(),
        |child| child.stdout.take(),
    ) {
        Ok(started) => started,
        Err(StartError::Stopped) => {
            within(cancel, deadline)?;
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Err(StartError::Spawn(error)) => return Err(error),
    };
    let status = finish_lookup(helpers, number, cancel, deadline)?;
    if !status.success() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut text = String::new();
    stdout.take(1024).read_to_string(&mut text)?;
    Ok(text.lines().take(MAX_ADDRESSES).filter_map(|line| line.parse().ok()).collect())
}

fn finish_lookup(helpers: &Helpers, number: u64, cancel: &Cancel, deadline: u64) -> io::Result<ExitStatus> {
    loop {
        if let Err(error) = within(cancel, deadline) {
            helpers.kill(number);
            return Err(error);
        }
        match helpers.try_wait(number) {
            None => return Err(io::ErrorKind::ConnectionAborted.into()),
            Some(Ok(Some(status))) => return Ok(status),
            Some(Ok(None)) => std::thread::sleep(POLL),
            Some(Err(error)) => {
                helpers.kill(number);
                return Err(error);
            }
        }
    }
}

fn connect(address: SocketAddr, wait: &Wait<'_>, deadline: u64) -> io::Result<TcpStream> {
    let socket = Socket::new(Domain::for_address(address), Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    within(wait.cancel, deadline)?;
    let pending = match socket.connect(&address.into()) {
        Ok(()) => false,
        Err(error) if connecting(&error) => true,
        Err(error) => return Err(error),
    };
    let socket: TcpStream = socket.into();
    if pending {
        wait.socket(&socket, Interest::Write, deadline)?;
        if let Some(error) = socket.take_error()? {
            return Err(error);
        }
        // Readiness on an error or hang-up also wakes the wait. Require a connected peer.
        socket.peer_addr()?;
    }
    socket.set_nodelay(true)?;
    wait.cancel.attach(&socket)?;
    Ok(socket)
}

fn connect_any(addresses: impl IntoIterator<Item = SocketAddr>, wait: &Wait<'_>, deadline: u64) -> io::Result<TcpStream> {
    for address in addresses {
        within(wait.cancel, deadline)?;
        let attempt = deadline.min(now_ms().saturating_add(4_000));
        if let Ok(tcp) = connect(address, wait, attempt) {
            return Ok(tcp);
        }
    }
    Err(io::ErrorKind::NotConnected.into())
}

fn connecting(error: &io::Error) -> bool {
    #[cfg(target_os = "linux")]
    if error.raw_os_error() == Some(libc::EINPROGRESS) {
        return true;
    }
    error.kind() == io::ErrorKind::WouldBlock
}

fn open(
    host: &str, port: u16, url: &str, permit: LinePermit, deadline: u64, wait: &Wait<'_>, inbox: &Receiver<LinePermit>,
) -> LineEvent {
    let closed = LineEvent::Closed { line: permit.line };
    let Ok(stream) = transport(host, port, wait, deadline) else { return closed };
    let mut stream = Wire { stream, cancel: wait.cancel, opening: Some((permit, url)), deadline: Some(deadline), frame: false };
    drive(&mut stream, url, permit.line, inbox)
}

fn transport<'a>(host: &str, port: u16, wait: &'a Wait<'a>, deadline: u64) -> io::Result<Transport<'a>> {
    let cancel = wait.cancel;
    within(cancel, deadline)?;
    let mut addresses = resolve(host, port, cancel, deadline)?;
    // Test override stays loopback-only even when the verified HTTPS origin is a name.
    let plain = loopback_port(
        &mut addresses,
        test_var("NEXUS_TEST_LIVE_LOOPBACK_PORT").and_then(|port| port.parse::<u16>().ok()),
    );
    let tcp = connect_any(addresses, wait, deadline)?;
    let tcp = SocketIo { tcp, wait, deadline: Some(deadline), interest: Interest::Read, sent: 0 };
    if plain {
        return Ok(Transport::Plain(tcp));
    }
    let tls = native_tls::TlsConnector::new().map_err(|_| io::ErrorKind::ConnectionAborted)?;
    within(cancel, deadline)?;
    tls.connect(host, tcp).map(Transport::Tls).map_err(|_| io::ErrorKind::ConnectionAborted.into())
}

fn loopback_port(addresses: &mut [SocketAddr], port: Option<u16>) -> bool {
    let Some(port) = port else { return false };
    if addresses.is_empty() || addresses.iter().any(|address| !address.ip().is_loopback()) {
        return false;
    }
    for address in addresses {
        address.set_port(port);
    }
    true
}

/// A TLS handshake or an in-progress write may wait for the exact I/O it needs.
/// In steady state reads return WouldBlock so that the driver can also drain its inbox.
struct SocketIo<'a> {
    tcp: TcpStream,
    wait: &'a Wait<'a>,
    deadline: Option<u64>,
    interest: Interest,
    /// Bytes the socket took, for telling a report never attempted from one partly sent.
    sent: u64,
}

impl SocketIo<'_> {
    fn io(&mut self, interest: Interest, mut operation: impl FnMut(&TcpStream) -> io::Result<usize>) -> io::Result<usize> {
        self.interest = interest;
        loop {
            if let Some(deadline) = self.deadline {
                within(self.wait.cancel, deadline)?;
            } else {
                check_network(self.wait.cancel, (self.wait.cancel.network_allowed)())?;
            }
            match operation(&self.tcp) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && self.deadline.is_some() => {
                    self.wait.socket(&self.tcp, interest, self.deadline.unwrap())?;
                }
                other => return other,
            }
        }
    }
}

impl Read for SocketIo<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.io(Interest::Read, |mut tcp| tcp.read(bytes))
    }
}

impl Write for SocketIo<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.io(Interest::Write, |mut tcp| tcp.write(bytes))?;
        self.sent = self.sent.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.wait.cancel.check()
    }
}

enum Transport<'a> {
    Tls(native_tls::TlsStream<SocketIo<'a>>),
    Plain(SocketIo<'a>),
}

impl<'a> Transport<'a> {
    fn raw(&mut self) -> &mut SocketIo<'a> {
        match self {
            Self::Tls(stream) => stream.get_mut(),
            Self::Plain(stream) => stream,
        }
    }
}

impl Read for Transport<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tls(stream) => stream.read(bytes),
            Self::Plain(stream) => stream.read(bytes),
        }
    }
}

impl Write for Transport<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tls(stream) => stream.write(bytes),
            Self::Plain(stream) => stream.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tls(stream) => stream.flush(),
            Self::Plain(stream) => stream.flush(),
        }
    }
}

/// Tungstenite formats the upgrade without secrets. Inject the core's checked grant at
/// the first transport write, outside the library's HTTP request trace.
struct Wire<'a> {
    stream: Transport<'a>,
    cancel: &'a Cancel,
    opening: Option<(LinePermit, &'a str)>,
    deadline: Option<u64>,
    frame: bool,
}

impl Wire<'_> {
    fn check(&self) -> io::Result<()> {
        match self.deadline {
            Some(deadline) => within(self.cancel, deadline),
            None => self.cancel.check(),
        }
    }

    fn write_opening(&mut self, permit: LinePermit, url: &str, bytes: &[u8]) -> io::Result<usize> {
        let Some(head) = bytes.strip_suffix(b"\r\n\r\n") else { return Err(io::ErrorKind::InvalidData.into()) };
        signin::with_line_grant(permit, |grant| {
            let Some(LineSend::Upgrade(opening)) = grant else { return Err(io::ErrorKind::PermissionDenied.into()) };
            if opening.url != url || opening.method != line::METHOD || now_ms() >= opening.deadline_ms
                || account::Session::from_authorization(opening.authorization.expose()).is_none()
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let mut request = Zeroizing::new(head.to_vec());
            write!(request, "\r\n{}: {}", line::AUTHORIZATION_HEADER, opening.authorization.expose())?;
            for (name, value) in opening.headers {
                write!(request, "\r\n{name}: {value}")?;
            }
            request.extend_from_slice(b"\r\n\r\n");
            self.check()?;
            if !signin::line_io_allowed() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let old = self.stream.raw().deadline;
            self.stream.raw().deadline = Some(now_ms().saturating_add(50).min(opening.deadline_ms));
            let written = self.stream.write_all(&request);
            self.stream.raw().deadline = old;
            written.map(|()| bytes.len())
        }).unwrap_or_else(|| Err(io::ErrorKind::PermissionDenied.into()))
    }
}

impl Read for Wire<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.stream.read(bytes)
    }
}

impl Write for Wire<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.check()?;
        if !signin::line_io_allowed() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if let Some((permit, url)) = self.opening.take() {
            return self.write_opening(permit, url, bytes);
        }
        if !self.frame {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check()?;
        self.stream.flush()
    }
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(0)
        .max_write_buffer_size(line::MAX_TEXT_BYTES + 32)
        .max_frame_size(Some(line::MAX_TEXT_BYTES))
        .max_message_size(Some(line::MAX_TEXT_BYTES))
}

fn drive(wire: &mut Wire<'_>, url: &str, line: LineId, inbox: &Receiver<LinePermit>) -> LineEvent {
    let closed = LineEvent::Closed { line };
    let malformed = LineEvent::Malformed { line };
    let Ok(request) = url.into_client_request() else { return closed };
    let sent = clock::Point::now();
    let (mut ws, answer) = match tungstenite::client::client_with_config(request, &mut *wire, Some(config())) {
        Ok(upgraded) => upgraded,
        Err(HandshakeError::Failure(Error::Http(answer))) => {
            return LineEvent::Rejected { line, status: answer.status().as_u16(), body: refusal(*answer, wire) };
        }
        Err(HandshakeError::Failure(Error::Capacity(_) | Error::Protocol(_) | Error::Utf8(_))) => return malformed,
        Err(_) => return closed,
    };
    if answer.headers().contains_key(header::SEC_WEBSOCKET_EXTENSIONS) || answer.headers().contains_key(header::SEC_WEBSOCKET_PROTOCOL) {
        return malformed;
    }
    let wire = ws.get_mut();
    wire.stream.raw().deadline = None;
    wire.deadline = None; // Core retains the opening-to-Ready deadline.
    let received = clock::Point::now();
    let sample = call::server_time(answer.headers()).and_then(|time| clock::Observation::measure(time, sent, received));
    let Ok(backend) = call::response_backend(answer.headers()) else { return malformed };
    signin::line_upgraded(line, sample, backend);
    loop {
        if ws.get_mut().cancel.check().is_err() {
            return closed;
        }
        if drain_inbox(inbox, |permit| {
            let grant = signin::line_grant(permit);
            if matches!(grant, Some(LineSend::Text(_) | LineSend::Ask { .. } | LineSend::Report { .. })) {
                crate::jam::line_sent(line);
            }
            let said;
            let (text, write_by, report) = match &grant {
                Some(LineSend::Jam) => {
                    let Some(now) = crate::jam::next(line) else { return Ok(()) };
                    said = now;
                    (said.as_str(), now_ms().saturating_add(WRITE_WAIT_MS), false)
                }
                Some(LineSend::Text(text)) => (text.expose(), now_ms().saturating_add(WRITE_WAIT_MS), false),
                Some(LineSend::Ask { body, write_by_ms }) => {
                    let now = now_ms();
                    if now >= *write_by_ms {
                        return Ok(());
                    }
                    (body.expose(), (*write_by_ms).min(now.saturating_add(WRITE_WAIT_MS)), false)
                }
                // A report is written by its own deadline (C21), or handed back unwritten.
                Some(LineSend::Report { body, write }) => {
                    if !report_may_start(now_ms(), write.write_by_ms) {
                        signin::line_event(LineEvent::Host(HostLineEvent::NotWritten { permit }));
                        return Ok(());
                    }
                    (body.expose(), write.write_by_ms, true)
                }
                _ => return Ok(()),
            };
            let wire = ws.get_mut();
            wire.frame = true;
            wire.stream.raw().deadline = Some(write_by);
            let before = wire.stream.raw().sent;
            let sent = ws.send(Message::Text(text.into()));
            let wire = ws.get_mut();
            let untouched = wire.stream.raw().sent == before;
            wire.stream.raw().deadline = None;
            wire.frame = false;
            if let Err(error) = sent {
                // Never flush or retry a failed frame: the line closes. A report the socket
                // never took a byte of is handed back first, as C21 asks of an unused grant.
                if report && untouched {
                    signin::line_event(LineEvent::Host(HostLineEvent::NotWritten { permit }));
                }
                return Err(error);
            }
            if report {
                signin::line_event(LineEvent::Host(HostLineEvent::Written { permit }));
            }
            if matches!(grant, Some(LineSend::Jam)) {
                crate::jam::written(line);
            }
            Ok(())
        }).is_err() {
            return closed;
        }
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => signin::line_event(LineEvent::Text { line, body: AnswerBody::new(text.as_str().as_bytes().to_vec()) }),
                Ok(Message::Close(_)) => return closed,
                // The Nexus heartbeat is text. Never flush an automatic Pong or Close.
                Ok(_) | Err(Error::Capacity(_) | Error::Protocol(_) | Error::Utf8(_)) => return malformed,
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return closed,
            }
        }
        let raw = ws.get_mut().stream.raw();
        if raw.wait.ready(&raw.tcp, raw.interest, signin::line_deadline()).is_err() {
            return closed;
        }
    }
}

/// Room left before a report grant's deadline to begin its write; less is handed back unused.
const REPORT_START_MS: u64 = 50;

fn report_may_start(now_ms: u64, write_by_ms: u64) -> bool {
    now_ms.saturating_add(REPORT_START_MS) < write_by_ms
}

fn drain_inbox(inbox: &Receiver<LinePermit>, mut send: impl FnMut(LinePermit) -> Result<(), Error>) -> Result<(), Error> {
    loop {
        match inbox.try_recv() {
            Ok(permit) => send(permit)?,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => return Err(Error::ConnectionClosed),
        }
    }
}

fn refusal(answer: Response<Option<Vec<u8>>>, wire: &mut Wire<'_>) -> AnswerBody {
    let (head, tail) = answer.into_parts();
    let Ok(backend) = call::response_backend(&head.headers) else { return AnswerBody::new(Vec::new()) };
    let mut body = tail.unwrap_or_default();
    let mut lengths = head.headers.get_all(header::CONTENT_LENGTH).iter();
    let length = lengths.next().and_then(|value| value.to_str().ok()).and_then(|text| text.parse::<usize>().ok());
    if let Some(length) = length
        && length <= REFUSAL_BYTES && body.len() <= length
        && lengths.next().is_none() && !head.headers.contains_key(header::TRANSFER_ENCODING)
        && !head.status.is_redirection()
    {
        let buffered = body.len();
        body.resize(length, 0);
        if wire.read_exact(&mut body[buffered..]).is_ok() {
            return AnswerBody::new(body).with_backend(backend);
        }
    }
    AnswerBody::new(Vec::new()).with_backend(backend)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use wait::Ready;

    fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let first = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (second, _) = listener.accept().unwrap();
        (first, second)
    }

    #[test]
    fn a_network_phase_cannot_start_without_offline_authority() {
        let cancel = Cancel::new(|| true);
        assert_eq!(check_network(&cancel, false).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(check_network(&cancel, true).is_ok());
        cancel.stop();
        assert_eq!(check_network(&cancel, true).unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn an_abandoned_open_is_retired_only_for_its_own_line() {
        let line = LineId { account_generation: 2, line_generation: 3 };
        let old = LineId { account_generation: 2, line_generation: 2 };
        let mut driver = Driver::new(true, false);
        let mut update = LineUpdate {
            effects: vec![LineEffect::Open { permit: LinePermit { line, serial: 1 }, deadline_ms: 15_000 }],
            ..Default::default()
        };
        driver.effects(&mut update);
        assert!(!driver.take_opening(old));
        assert!(driver.take_opening(line));
        assert!(!driver.take_opening(line));
    }

    #[test]
    fn a_ready_burst_drains_in_order_before_the_socket_wait() {
        let (sender, inbox) = mpsc::sync_channel(line::MAX_WAITING_MESSAGES);
        let line = LineId { account_generation: 1, line_generation: 2 };
        for serial in 0..line::MAX_WAITING_MESSAGES as u64 {
            sender.try_send(LinePermit { line, serial }).unwrap();
        }
        let mut seen = Vec::new();
        drain_inbox(&inbox, |permit| {
            seen.push(permit.serial);
            Ok(())
        }).unwrap();
        assert_eq!(seen, (0..line::MAX_WAITING_MESSAGES as u64).collect::<Vec<_>>());
    }

    #[test]
    fn a_report_grant_too_close_to_its_deadline_is_not_begun() {
        assert!(report_may_start(1_000, 1_100));
        assert!(!report_may_start(1_000, 1_050));
        assert!(!report_may_start(1_200, 1_100));
    }

    #[test]
    fn a_write_that_reaches_its_deadline_before_any_byte_sends_nothing() {
        // The grant's own deadline already passed when the frame is written: the socket takes
        // no byte, so the report is known unused (and handed back before the line closes).
        let (client, _peer) = pair();
        client.set_nonblocking(true).unwrap();
        let cancel = Cancel::new(|| true);
        let wait = Wait { cancel: &cancel, wake: cancel.wake_pair().unwrap() };
        let mut socket = SocketIo { tcp: client, wait: &wait, deadline: Some(now_ms().saturating_sub(1)), interest: Interest::Read, sent: 0 };
        assert_eq!(socket.write(b"frame").unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(socket.sent, 0);
        socket.deadline = Some(now_ms() + 2_000);
        assert_eq!(socket.write(b"frame").unwrap(), 5);
        assert_eq!(socket.sent, 5);
    }

    #[test]
    fn the_plain_test_port_only_replaces_loopback_candidates() {
        let first = SocketAddr::from(([127, 0, 0, 1], 443));
        let remote = SocketAddr::from(([192, 0, 2, 1], 443));
        let mut mixed = [first, remote];
        assert!(!loopback_port(&mut mixed, Some(4782)));
        assert_eq!(mixed, [first, remote]);
        let mut local = [first, SocketAddr::from(([127, 0, 0, 2], 443))];
        assert!(loopback_port(&mut local, Some(4782)));
        assert!(local.iter().all(|address| address.ip().is_loopback() && address.port() == 4782));
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_kills_and_reaps_an_unfinished_lookup() {
        let helpers = Helpers::new();
        let (number, _pid, mut stdout) = helpers
            .start(
                || true,
                || Command::new("sleep").arg("30").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn(),
                |child| child.stdout.take(),
            )
            .unwrap();
        let cancel = Cancel::new(|| true);
        cancel.stop();
        let started = Instant::now();
        assert_eq!(finish_lookup(&helpers, number, &cancel, now_ms() + 5_000).unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(helpers.running_count(), 0);
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn connection_refusal_fails_over_without_waiting_for_the_attempt_deadline() {
        // Reserve the first port without listening, so it cannot acquire another test's listener.
        let refused = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        refused.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into()).unwrap();
        let refused_address = refused.local_addr().unwrap().as_socket().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let accepted_address = listener.local_addr().unwrap();
        let cancel = Cancel::new(|| true);
        let wait = Wait { cancel: &cancel, wake: cancel.wake_pair().unwrap() };
        let before = Instant::now();
        let tcp = connect_any([refused_address, accepted_address], &wait, now_ms() + 5_000).unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), accepted_address);
        // Windows tries a refused connection again before it gives up, about 2 s in all, so its
        // limit is 3 s: still under the 4 s the app allows each address.
        let limit = Duration::from_secs(if cfg!(windows) { 3 } else { 2 });
        assert!(before.elapsed() < limit, "refused address consumed an attempt deadline");
    }

    #[test]
    fn a_mailbox_wake_interrupts_the_idle_socket_wait() {
        let (client, _peer) = pair();
        let cancel = Cancel::new(|| true);
        let wait = Wait { cancel: &cancel, wake: cancel.wake_pair().unwrap() };
        std::thread::scope(|scope| {
            let (entered, waiting) = mpsc::channel();
            let waiter = scope.spawn({
                let wait = &wait;
                let client = &client;
                move || {
                entered.send(()).unwrap();
                wait.ready(client, Interest::Read, Some(now_ms() + 2_000)).unwrap()
                }
            });
            waiting.recv().unwrap();
            cancel.notify();
            assert_eq!(waiter.join().unwrap(), Ready::Wake);
        });
        assert_eq!(wait.ready(&client, Interest::Read, Some(now_ms() + 25)).unwrap(), Ready::Deadline);
    }

    /// C36 (item 6): the wake socket's other end closing ends the wait at once: a closed socket
    /// stays readable, so taking its end as a wake would turn every wait into a spin until its
    /// deadline. No sleep: the close itself makes the poll return.
    #[test]
    fn a_wake_socket_whose_other_end_closed_ends_the_wait() {
        let (client, _peer) = pair();
        let cancel = Cancel::new(|| true);
        let wait = Wait { cancel: &cancel, wake: cancel.wake_pair().unwrap() };
        drop(cancel.wake.lock().unwrap().take());
        let began = Instant::now();
        let ended = wait.ready(&client, Interest::Read, Some(now_ms() + 60_000));
        assert_eq!(ended.map_err(|error| error.kind()), Err(io::ErrorKind::BrokenPipe));
        assert_eq!(wait.socket(&client, Interest::Read, now_ms() + 60_000).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    }

    #[test]
    fn shutdown_interrupts_a_waiting_reader_and_closes_the_peer() {
        let (client, mut peer) = pair();
        client.set_nonblocking(true).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let cancel = Cancel::new(|| true);
        cancel.attach(&client).unwrap();
        let wait = Wait { cancel: &cancel, wake: cancel.wake_pair().unwrap() };
        std::thread::scope(|scope| {
            let (enter, entered) = mpsc::channel();
            let reader = scope.spawn(move || {
                enter.send(()).unwrap();
                assert_eq!(wait.ready(&client, Interest::Read, None).unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
            });
            entered.recv().unwrap();
            std::thread::sleep(POLL);
            let began = Instant::now();
            cancel.stop();
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
            reader.join().unwrap();
            eprintln!("cancel to peer EOF and reader joined: {:?}", began.elapsed());
            assert!(began.elapsed() < Duration::from_secs(1));
        });
    }

    #[test]
    fn shutdown_interrupts_a_writer_waiting_on_writability() {
        let (client, _peer) = pair();
        socket2::SockRef::from(&client).set_send_buffer_size(4096).unwrap();
        client.set_nonblocking(true).unwrap();
        let cancel = Cancel::new(|| true);
        cancel.attach(&client).unwrap();
        let wait = Wait { cancel: &cancel, wake: cancel.wake_pair().unwrap() };
        std::thread::scope(|scope| {
            let (enter, entered) = mpsc::channel();
            let writer = scope.spawn(move || {
                let bytes = vec![0; line::MAX_TEXT_BYTES];
                // Fill the OS socket buffers while the peer consumes no bytes.
                let mut writer = &client;
                while writer.write(&bytes).is_ok() {}
                enter.send(()).unwrap();
                let deadline = now_ms() + 2_000;
                loop {
                    if let Err(error) = wait.socket(&client, Interest::Write, deadline) {
                        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
                        return;
                    }
                    while writer.write(&bytes).is_ok() {}
                }
            });
            entered.recv().unwrap();
            let began = Instant::now();
            cancel.stop();
            writer.join().unwrap();
            eprintln!("cancel to waiting writer joined: {:?}", began.elapsed());
            assert!(began.elapsed() < Duration::from_secs(1));
        });
    }

    #[test]
    fn no_pong_or_close_can_be_written_by_the_reader() {
        use tungstenite::{WebSocket, protocol::Role};
        let (client, mut peer) = pair();
        let cancel = Cancel::new(|| true);
        let wait = Wait { cancel: &cancel, wake: cancel.wake_pair().unwrap() };
        let stream = Transport::Plain(SocketIo { tcp: client, wait: &wait, deadline: None, interest: Interest::Read, sent: 0 });
        let wire = Wire { stream, cancel: &cancel, opening: None, deadline: None, frame: false };
        let mut socket = WebSocket::from_raw_socket(wire, Role::Client, Some(config()));
        peer.write_all(&[0x89, 0, 0x88, 0]).unwrap();
        assert!(matches!(socket.read(), Ok(Message::Ping(_))));
        assert!(matches!(socket.flush(), Err(Error::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied));
        drop(socket);
        peer.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        assert!(!matches!(peer.read(&mut [0]), Ok(1)));
    }

    #[test]
    fn frame_and_assembled_message_limits_are_both_the_core_cap() {
        use tungstenite::{WebSocket, protocol::Role};
        use tungstenite::protocol::frame::{Frame, coding::{Data, OpCode}};
        let more = vec![b'a'; line::MAX_TEXT_BYTES];
        let frames = [
            vec![Frame::message([more.as_slice(), b"a"].concat(), OpCode::Data(Data::Text), true)],
            vec![Frame::message(more, OpCode::Data(Data::Text), false), Frame::message(vec![b'a'], OpCode::Data(Data::Continue), true)],
        ];
        for frames in frames {
            let mut bytes = Vec::new();
            for frame in frames {
                frame.format(&mut bytes).unwrap();
            }
            let mut socket = WebSocket::from_raw_socket(io::Cursor::new(bytes), Role::Client, Some(config()));
            assert!(matches!(socket.read(), Err(Error::Capacity(_))));
        }
    }

    #[test]
    fn refusal_requires_a_complete_bounded_body_and_ignores_redirect_payloads() {
        let (client, mut peer) = pair();
        let cancel = Cancel::new(|| true);
        let wait = Wait { cancel: &cancel, wake: cancel.wake_pair().unwrap() };
        let stream = Transport::Plain(SocketIo { tcp: client, wait: &wait, deadline: None, interest: Interest::Read, sent: 0 });
        let mut wire = Wire { stream, cancel: &cancel, opening: None, deadline: None, frame: false };
        peer.write_all(b"dy").unwrap();
        let reply = |status, len| Response::builder().status(status).header(header::CONTENT_LENGTH, len).body(Some(b"bo".to_vec())).unwrap();
        // AnswerBody's deliberately opaque Debug describes only the number of bytes.
        assert_eq!(format!("{:?}", refusal(reply(401, 4), &mut wire)), "AnswerBody(4 bytes)");
        assert_eq!(format!("{:?}", refusal(reply(302, 4), &mut wire)), "AnswerBody(0 bytes)");
        assert_eq!(format!("{:?}", refusal(reply(401, REFUSAL_BYTES + 1), &mut wire)), "AnswerBody(0 bytes)");
        drop(peer);
        assert_eq!(format!("{:?}", refusal(reply(401, 4), &mut wire)), "AnswerBody(0 bytes)");
    }

    #[test]
    fn resolve_refuses_without_spawning_once_helpers_are_closed() {
        super::super::OWN.get_or_init(super::super::own_file);
        let helpers = Helpers::new();
        helpers.close();
        let cancel = Cancel::new(|| true);
        let error = resolve_with(&helpers, "example.invalid", 443, &cancel, now_ms() + 5_000).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(helpers.running_count(), 0);
    }
}
