//! The Nexus server's program. `nexus-music-server` serves; `nexus-music-server health` is
//! the container's own check, and exits 0 if the backend answers as it should. The owner's
//! two commands (design 11.2, 13.2), each refused while the backend serves:
//! `nexus-music-server put-back [<copy>]` puts a copy of the data back (with no copy named,
//! it lists the nightly copies); `nexus-music-server take-as-is` takes the data as it is when
//! the store kept apart is lost. And S8's two (design 8.4): `nexus-music-server set-up <email>
//! [<name>]` sets the backend up without printing anything to its log, and `nexus-music-server
//! recover <email>` makes a one-time code for any account, with no sign-in.

use std::process::ExitCode;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use std::sync::Arc;

use nexus_music_server::accounts::check::PasswordWorkers;
use nexus_music_server::accounts::desk::Desk;
use nexus_music_server::accounts::music::MusicSide;
use nexus_music_server::accounts::admit::Admission;
use nexus_music_server::accounts::session::Accounts;
use nexus_music_server::music::MusicClient;
use nexus_music_server::accounts::{rows, setup};
use nexus_music_server::store::keeper::{self, Keeper};
use nexus_music_server::store::copies;
use nexus_core::nexus::{jam::HAS_JAMS, line::HAS_LIVE, proto::Hello};
use nexus_music_server::{health, live, record, serve, settings::Settings};

/// Milliseconds on this machine's clock. (Before 1970 is 0: every decision is made at the later
/// of this and the latest time the backend has acted at.)
fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

fn main() -> ExitCode {
    // A fault's own words are not written out, since they may hold what a request held;
    // where it happened is (design 13.5). A fault in what answers a request is that request's
    // 500 and nothing else's (see `serve`).
    std::panic::set_hook(Box::new(|fault| match fault.location() {
        Some(at) => eprintln!("A fault at {}:{}.", at.file(), at.line()),
        None => eprintln!("A fault."),
    }));
    let settings = match Settings::read(|name| match std::env::var(name) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotUnicode(_)) if matches!(name, "NEXUS_LINKING" | "NEXUS_JAMS" | "NEXUS_JAMS_APP") => Some(String::new()),
        Err(_) => None,
    }) {
        Ok(settings) => settings,
        Err(why) => {
            eprintln!("{why}");
            return ExitCode::from(2);
        }
    };
    match std::env::args().nth(1).as_deref() {
        None => run(settings),
        Some("health") => match health::check(&settings) {
            Ok(()) => ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("{why}");
                ExitCode::FAILURE
            }
        },
        Some("put-back") => command(&settings, |state, data| match std::env::args().nth(2) {
            None => Ok(list(data)),
            Some(copy) => keeper::put_back(state, data, Path::new(&copy), now()),
        }),
        Some("take-as-is") => command(&settings, |state, data| keeper::take_as_is(state, data, now())),
        Some("set-up") => match std::env::args().nth(2) {
            None => usage(),
            Some(email) => with_keeper(&settings, |keeper| setup::set_up_command(keeper, &email, std::env::args().nth(3).as_deref(), now())),
        },
        Some("recover") => match std::env::args().nth(2) {
            None => usage(),
            Some(email) => with_keeper(&settings, |keeper| setup::recover(keeper, &email, now())),
        },
        Some(_) => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "Run it with nothing after it to serve; with `health` to check that it is serving; with `put-back <copy>` to put a copy of the data back (`put-back` alone lists the copies); with `take-as-is` to take the data as it is when the store kept apart is lost; with `set-up <email> [<name>]` to set the backend up and make its first admin, without the set-up code; or with `recover <email>` to get a one-time code for an account. Each of these is refused while the backend serves."
    );
    ExitCode::from(2)
}

/// One of S8's commands, on the two stores opened and compared as a start does, while the
/// backend does not serve (the stores' lock).
fn with_keeper(settings: &Settings, run: impl FnOnce(&mut Keeper) -> Result<Vec<String>, String>) -> ExitCode {
    if let Err(why) = settings.check_folders() {
        eprintln!("{why}");
        return ExitCode::from(2);
    }
    let (mut keeper, started) = match Keeper::open(&settings.state, &settings.data, now()) {
        Ok(opened) => opened,
        Err(why) => {
            eprintln!("{why}");
            return ExitCode::FAILURE;
        }
    };
    println!("{}", started.said());
    let done = run(&mut keeper);
    keeper.close();
    match done {
        Ok(said) => {
            for line in said {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// One of the owner's commands: what it did, or why it did nothing, in plain words.
fn command(settings: &Settings, run: impl FnOnce(&Path, &Path) -> Result<Vec<String>, keeper::Refused>) -> ExitCode {
    if let Err(why) = settings.check_folders() {
        eprintln!("{why}");
        return ExitCode::from(2);
    }
    match run(&settings.state, &settings.data) {
        Ok(said) => {
            for line in said {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// Formats milliseconds since 1970-01-01 00:00:00 UTC as `YYYY-MM-DD HH:MM:SS UTC`.
fn utc_date(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, min, sec) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Howard Hinnant's civil_from_days: exact for all non-negative Unix timestamps.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02}:{sec:02} UTC")
}

fn list(data: &Path) -> Vec<String> {
    let found = copies::list(data);
    if found.is_empty() {
        return vec![format!("There are no nightly copies in {} yet. Name a copy to put back: put-back <copy>.", copies::folder(data).display())];
    }
    let mut said = vec!["The nightly copies, newest last. To put one back: put-back <copy>.".to_string()];
    said.extend(found.iter().map(|copy| format!("  {} (made {})", copy.path.display(), utc_date(copy.made_at))));
    said
}

fn run(settings: Settings) -> ExitCode {
    if let Err(why) = settings.check_folders() {
        eprintln!("{why}");
        return ExitCode::from(2);
    }
    // The data and the store kept apart, compared before anything is served (design 9.2, 11.2).
    // Opening migrates the data to the current form even when linking is off.
    let (mut keeper, started) = match Keeper::open(&settings.state, &settings.data, now()) {
        Ok(opened) => opened,
        Err(why) => {
            eprintln!("{why}");
            return ExitCode::FAILURE;
        }
    };
    println!("{}", started.said());
    let id = keeper.backend();
    // 8.4: while the backend is not set up, its set-up code for this start, printed once.
    let (set_up_code, code) = setup::SetUpCode::at_start(keeper.set_up(), now());
    if let Some(code) = code {
        println!("{}", setup::said_at_start(&code).as_str());
    } else if rows::admins(keeper.data().connection()).unwrap_or(0) == 0 {
        println!("This backend is set up, and no account that is an admin's and switched on is left: run `nexus-music-server recover <email>` while it is stopped to get a one-time code for one.");
    }
    if settings.public_origin.is_none() {
        println!("NEXUS_PUBLIC_ORIGIN is not given: the admin's page can neither sign in nor set up until it is.");
    }
    if let (Some(_), Some(apps)) = (&settings.admin_origin, &settings.public_origin) {
        println!("NEXUS_ADMIN_ORIGIN is given: the admin's page works at that address and no longer at {apps}, which stays the apps' address and the one a new server is set up at.");
    }
    let workers = match PasswordWorkers::new(setup::dummy_salt_key(&keeper)) {
        Ok(workers) => workers,
        Err(_) => {
            eprintln!("The two workers that check passwords couldn't be started.");
            return ExitCode::FAILURE;
        }
    };
    // The cheap read path and the devices each account knows (the review of S8, C1).
    let admission = match Admission::open(&mut keeper, Arc::new(now)) {
        Ok(admission) => Arc::new(admission),
        Err(why) => {
            eprintln!("{why}");
            return ExitCode::FAILURE;
        }
    };
    let desk = match Desk::open(keeper, Arc::new(now)) {
        Ok(desk) => desk,
        Err(why) => {
            eprintln!("The thread that writes couldn't be started ({}).", why.kind());
            return ExitCode::FAILURE;
        }
    };
    // 9.3: the music server's client, for the container's own address alone (the setting); it
    // trusts this machine's certificates if that address is HTTPS. The address people use is
    // only asked whether a music server answers there.
    let (client, roots) = MusicClient::from_this_machine();
    if roots == 0 && settings.music_server.starts_with("https:") {
        println!("No trusted certificates were found on this machine: NEXUS_MUSIC_SERVER is HTTPS, so the music server cannot be asked and no music login can be set.");
    }
    let music = MusicSide::new(client, settings.music_server.clone());
    let accounts = Arc::new(Accounts { desk, workers, set_up_code, clock: Arc::new(now), backend: id, admission, music });
    nightly(settings.data.clone());
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(runtime) => runtime,
        Err(why) => {
            eprintln!("The runtime couldn't be started ({}).", why.kind());
            return ExitCode::FAILURE;
        }
    };
    let served = runtime.block_on(async {
        let listener = match serve::listen(settings.listen) {
            Ok(listener) => listener,
            Err(why) => {
                eprintln!("NEXUS_LISTEN is wrong: nothing can listen there ({}).", why.kind());
                return ExitCode::from(2);
            }
        };
        accounts.start_aurral_retries();
        // The settings, none of them secret, and the id, which is not. What the owner typed is
        // written quoted and escaped, so that nothing in it can pass for another line.
        println!(
            "Nexus server {} started, with id {} ({}). Listening on {}; answering the proxy at {}; the admin's page only at {}; music server {:?}; data {:?}; store kept apart {:?}; linking {} ({} live lines).",
            nexus_music_server::version(),
            id.to_hex(),
            if started == keeper::Started::Made { "made now" } else { "kept" },
            settings.listen,
            settings.proxy,
            settings.page().origin.unwrap_or("no address, as NEXUS_PUBLIC_ORIGIN is not given"),
            settings.music_server,
            settings.data,
            settings.state,
            if settings.linking { "on" } else { "off" },
            if settings.linking { settings.live_lines } else { 0 },
        );
        if std::env::var_os("NEXUS_LIDARR").is_some() {
            println!("NEXUS_LIDARR is no longer used: Aurral looks for the music people ask for. The setting can be taken out.");
        }
        let hello = nexus_music_server::hello(id);
        let lyrics = nexus_music_server::lyrics::Lyrics::start(&accounts, settings.data.clone());
        let quality = nexus_music_server::quality::Quality::start(&accounts, settings.data.clone());
        let recommended = nexus_music_server::recommended::Recommended::start(&accounts, settings.data.clone());
        let mut capabilities: Vec<_> = hello.has().iter().map(String::as_str).collect();
        if lyrics.configured() { capabilities.push(nexus_core::nexus::lyrics::CAPABILITY); }
        if quality.configured() { capabilities.push(nexus_core::nexus::quality::CAPABILITY); }
        if recommended.configured() { capabilities.extend([nexus_core::nexus::recommended::CAPABILITY, nexus_core::nexus::playlist_owners::CAPABILITY]); }
        let live = settings.linking.then(|| {
            capabilities.push(HAS_LIVE);
            match settings.public_origin.as_deref().filter(|_| settings.jams) {
                Some(origin) => {
                    capabilities.push(HAS_JAMS);
                    live::Config::with_jams_and_app(settings.live_lines, record::revisions, origin, settings.jams_app).expect("a public origin makes a link")
                }
                None => live::Config::new(settings.live_lines, record::revisions),
            }
        });
        let hello = Hello::new(hello.nexus, hello.id, hello.speaks, &capabilities).expect("valid backend capabilities");
        let shell = serve::Shell::with_reader(settings.proxy.clone(), &hello, accounts.clone(), settings.page(),
            settings.data_budget, settings.recap_allowance, live, (lyrics, quality, recommended));
        serve::serve(listener, shell, true).await;
        ExitCode::SUCCESS
    });
    // The stores are held, and no other program may use them, for as long as it serves; the
    // thread that writes closes them when the last request lets go.
    drop(accounts);
    served
}

/// The nightly copy (design 13.4): looked for at the start and every ten minutes, made when
/// a night has passed since the last, on a thread of its own and from a read of its own.
fn nightly(data: std::path::PathBuf) {
    let spawned = std::thread::Builder::new().name("nightly copy".into()).spawn(move || {
        loop {
            if copies::due(&data, now()) {
                match copies::nightly(&data, now()) {
                    Ok(copy) => println!("The night's copy of the data was made: {}.", copy.path.display()),
                    Err(why) => eprintln!("{why}"),
                }
            }
            std::thread::sleep(copies::LOOK_EVERY);
        }
    });
    if let Err(why) = spawned {
        eprintln!("The nightly copy couldn't be started ({}); there will be no copies until the backend is started again.", why.kind());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_back_list_shows_a_date_instead_of_raw_milliseconds() {
        let dir = std::env::temp_dir().join(format!("nexus-put-back-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let copies_dir = copies::folder(&dir);
        std::fs::create_dir_all(&copies_dir).unwrap();
        std::fs::write(copies_dir.join("nightly-1-1766914200000.db"), b"").unwrap();
        let lines = list(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains("2025-12-28 09:30:00 UTC"), "{}", lines[1]);
        assert!(!lines[1].contains("1766914200000 ms"), "{}", lines[1]);
    }

    #[test]
    fn utc_date_formats_epoch_leap_days_and_ordinary_dates() {
        assert_eq!(utc_date(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc_date(951_782_400_000), "2000-02-29 00:00:00 UTC");
        assert_eq!(utc_date(1_709_164_800_000), "2024-02-29 00:00:00 UTC");
        assert_eq!(utc_date(1_798_450_200_000), "2026-12-28 09:30:00 UTC");
        assert_eq!(utc_date(4_107_542_400_000), "2100-03-01 00:00:00 UTC");
    }
}
