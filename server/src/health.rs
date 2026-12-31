//! The container's own check (design 19.4): asks this backend's `hello` on this machine's own
//! loopback address, as the proxy would, and holds the answer to the shared library's rule,
//! and its id to the one kept in the store kept apart; and then opens the store kept apart and
//! the data, to read only, and finds this backend's id in each. (Lightly: the whole file's own
//! check is the start's, not every health check's.)

use std::io::{BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::Duration;

use nexus_core::nexus::proto::{self, Found};

use crate::{identity, probe, settings::Settings};

/// How long the check waits for each step.
pub const WAIT: Duration = Duration::from_secs(3);

/// Where the check connects: the port listened on, at this machine's loopback address when
/// the backend listens on every address.
pub fn address(listen: SocketAddr) -> SocketAddr {
    let ip = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

/// `Ok` if the backend answers its `hello`, with the id that is kept; otherwise what is wrong.
pub fn check(settings: &Settings) -> Result<(), String> {
    let kept = identity::read(&settings.state)?.ok_or("There is no backend id yet: the backend has not started.")?;
    let at = address(settings.listen);
    let mut stream = TcpStream::connect_timeout(&at, WAIT).map_err(|why| format!("Nothing answers on port {} ({}).", at.port(), why.kind()))?;
    stream.set_read_timeout(Some(WAIT)).and_then(|()| stream.set_write_timeout(Some(WAIT))).map_err(|why| why.to_string())?;
    let request = format!("GET {} HTTP/1.1\r\nHost: localhost\r\nX-Nexus-Scheme: https\r\nConnection: close\r\n\r\n", proto::HELLO);
    stream.write_all(request.as_bytes()).map_err(|why| format!("The question couldn't be sent ({}).", why.kind()))?;
    let mut from = BufReader::new(stream);
    let head = probe::read_head(&mut from)
        .map_err(|why| format!("The answer couldn't be read ({}).", why.kind()))?
        .ok_or("The connection was closed without an answer.")?;
    let body = probe::body(&head, from).map_err(|why| format!("The answer couldn't be read ({}).", why.kind()))?;
    if head.status == 503 {
        return Err("The backend is unavailable (HTTP 503): saving may have stopped; check the server log.".into());
    }
    match proto::classify(head.status, body) {
        Found::Backend(hello) if hello.id == kept => stores(settings, &kept),
        Found::Backend(_) => Err("The backend answered with an id other than the one kept.".into()),
        Found::NoBackend(why) => Err(format!("The answer was not the backend's hello ({why:?}).")),
    }
}

/// The store kept apart and the data, each opened to read and found to be this backend's.
fn stores(settings: &Settings, kept: &nexus_core::nexus::proto::BackendId) -> Result<(), String> {
    use crate::store::{apart, data};
    match apart::read(&settings.state) {
        apart::Reading::Found(store) if store.backend == *kept => {}
        apart::Reading::Found(_) => return Err("The store kept apart names another backend.".into()),
        apart::Reading::Missing => return Err("The store kept apart is missing.".into()),
        apart::Reading::Unreadable(why) => return Err(format!("The store kept apart can't be read: {why}.")),
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = data::connect(&data::place(&settings.data), flags).map_err(|error| format!("The data can't be opened: {}.", data::why(&error)))?;
    connection.busy_timeout(WAIT).map_err(|error| format!("The data can't be opened: {}.", data::why(&error)))?;
    let mark: i64 = connection.query_row("PRAGMA application_id", [], |row| row.get(0)).map_err(|error| format!("The data can't be read: {}.", data::why(&error)))?;
    if mark != data::APPLICATION_ID {
        return Err("The data is not the Nexus server's.".into());
    }
    match data::identify(&connection) {
        Ok((backend, _)) if backend == *kept => Ok(()),
        Ok(_) => Err("The data is another backend's.".into()),
        Err(error) => Err(format!("The data can't be read: {}.", data::why(&error))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Instant;

    use crate::accounts::admit::Admission;
    use crate::accounts::check::PasswordWorkers;
    use crate::accounts::desk::{Busy, Desk};
    use crate::accounts::music::MusicSide;
    use crate::accounts::session::Accounts;
    use crate::accounts::setup::{self, SetUpCode};
    use crate::music::MusicClient;
    use crate::serve::{self, Shell};
    use crate::store::copies;
    use crate::store::keeper::{self, Keeper};

    const START: u64 = 1_800_000_000_000;

    struct Running {
        accounts: Arc<Accounts>,
        settings: Settings,
        runtime: tokio::runtime::Runtime,
        server: tokio::task::JoinHandle<()>,
        root: PathBuf,
        cleanup: bool,
    }

    impl Running {
        fn start(root: PathBuf, proxy: IpAddr, set_up: bool, cleanup: bool) -> Running {
            let (data, state) = (root.join("data"), root.join("state"));
            std::fs::create_dir_all(&data).unwrap();
            std::fs::create_dir_all(&state).unwrap();
            let (mut keeper, _) = Keeper::open(&state, &data, START).unwrap();
            if set_up && !keeper.set_up() {
                keeper.mark_set_up(START).unwrap();
            }
            let workers = PasswordWorkers::new(setup::dummy_salt_key(&keeper)).unwrap();
            let backend = keeper.backend();
            let admission = Arc::new(Admission::open(&mut keeper, Arc::new(|| START)).unwrap());
            let desk = Desk::open(keeper, Arc::new(|| START)).unwrap();
            let client = MusicClient::trusting(tokio_rustls::rustls::RootCertStore::empty());
            let accounts = Arc::new(Accounts {
                desk,
                workers,
                set_up_code: SetUpCode::at_start(set_up, START).0,
                clock: Arc::new(|| START),
                backend,
                admission,
                music: MusicSide::new(client, "http://127.0.0.1:9".into()),
            });
            let hello = crate::hello(backend);
            let shell = Shell::backend(proxy, &hello, accounts.clone(), None, crate::settings::DATA_BUDGET_DEFAULT);
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            let (listen, server) = runtime.block_on(async move {
                let listener = serve::listen("127.0.0.1:0".parse().unwrap()).unwrap();
                let addr = listener.local_addr().unwrap();
                let handle = tokio::spawn(serve::serve(listener, shell, false));
                (addr, handle)
            });
            let settings = Settings {
                music_server: "http://127.0.0.1:9".into(),
                proxy: crate::settings::ProxySetting::Address(proxy),
                data,
                state,
                listen,
                public_origin: None,
                admin_origin: None,
                data_budget: crate::settings::DATA_BUDGET_DEFAULT,
                recap_allowance: nexus_core::nexus::events::recap::ALLOWANCE_DEFAULT,
                linking: false,
                jams: false,
                jams_app: false,
                live_lines: 0,
            };
            Running { accounts, settings, runtime, server, root, cleanup }
        }

        fn stop(self) {
            self.server.abort();
            let _ = self.runtime.block_on(self.server);
            drop(self.runtime);
            drop(self.accounts);
            if self.cleanup {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }
    }

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("nexus-health-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn proxy_hello_status(from: IpAddr, to: SocketAddr) -> u16 {
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket.bind(&SocketAddr::new(from, 0).into()).unwrap();
        socket.connect(&to.into()).unwrap();
        let mut stream: TcpStream = socket.into();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(stream, "GET {} HTTP/1.1\r\nHost: nexus.example.org\r\nX-Nexus-Scheme: https\r\nConnection: close\r\n\r\n", proto::HELLO).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let head = std::str::from_utf8(&response).unwrap();
        head.split_ascii_whitespace().nth(1).unwrap().parse().unwrap()
    }

    /// AT8: after a fault in the writing thread stops saving, the health check fails (whether the
    /// proxy is another address or loopback), while the proxy's own hello answer is unchanged.
    #[test]
    fn health_check_fails_after_a_fault_in_the_writing_thread() {
        let proxy: IpAddr = "127.0.0.2".parse().unwrap();
        let running = Running::start(temp_root("fault"), proxy, true, true);
        assert_eq!(check(&running.settings), Ok(()));
        assert_eq!(proxy_hello_status(proxy, running.settings.listen), 200);

        let panicked = running.runtime.block_on(running.accounts.desk.ask(|_| panic!("injected writer fault")));
        assert_eq!(panicked, Err(Busy));

        let after = check(&running.settings);
        assert!(after.is_err(), "health check must fail once the writing thread has stopped");
        assert_eq!(proxy_hello_status(proxy, running.settings.listen), 200, "outside callers' hello answer is unchanged");
        running.stop();

        // Even when NEXUS_PROXY is 127.0.0.1, the local health check still fails after a fault.
        let local_proxy: IpAddr = "127.0.0.1".parse().unwrap();
        let running = Running::start(temp_root("fault-local-proxy"), local_proxy, true, true);
        assert_eq!(check(&running.settings), Ok(()));
        assert_eq!(running.runtime.block_on(running.accounts.desk.ask(|_| panic!("injected writer fault"))), Err(Busy));
        assert!(check(&running.settings).is_err(), "health check must fail after writer fault even with 127.0.0.1 proxy");
        running.stop();
    }

    /// AT8 condition 2 & 3: a busy/slow writing thread is still healthy, and the health check
    /// answers quickly without waiting on the writing thread or taking its lock.
    #[test]
    fn health_check_stays_healthy_and_fast_while_writing_thread_is_busy() {
        let proxy: IpAddr = "127.0.0.2".parse().unwrap();
        let running = Running::start(temp_root("busy"), proxy, true, true);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let accounts = running.accounts.clone();
        let busy = running.runtime.spawn(async move {
            accounts.desk.ask(move |keeper| {
                keeper.write_data(START, |_| {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx.recv();
                    Ok(((), false))
                }).unwrap();
            }).await
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let began = Instant::now();
        let result = check(&running.settings);
        let elapsed = began.elapsed();

        release_tx.send(()).unwrap();
        running.runtime.block_on(busy).unwrap().unwrap();
        running.stop();

        assert_eq!(result, Ok(()), "a busy writer is healthy");
        assert!(elapsed < Duration::from_secs(1), "health check waited on the writer: {elapsed:?}");
    }

    /// AT8 condition 1: an ordinary start before any account exists (first set-up) and a start
    /// after `put-back` are healthy immediately from the first moment the server listens.
    #[test]
    fn health_check_passes_from_first_moment_on_fresh_start_and_after_put_back() {
        let proxy: IpAddr = "127.0.0.2".parse().unwrap();
        let root = temp_root("start-and-putback");

        // Fresh start, not yet set up, no accounts.
        let running = Running::start(root.clone(), proxy, false, false);
        assert_eq!(check(&running.settings), Ok(()));
        let copy = copies::nightly(&running.settings.data, START).unwrap();
        running.stop();

        // Put back the nightly copy and start again.
        keeper::put_back(&root.join("state"), &root.join("data"), &copy.path, START + 1_000).unwrap();
        let running = Running::start(root, proxy, false, true);
        assert_eq!(check(&running.settings), Ok(()));
        running.stop();
    }
}
