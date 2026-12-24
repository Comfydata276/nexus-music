# Walk kit

A kept rig for walking the Windows app and the phone app against stand-in servers on this
machine, and one command that runs a set of checks unattended and writes one page of results.
It replaces the per-experiment copies (X13 to X16) that each walk used to make afresh.

```
walks/run --windows <exe> [--apk <apk>] [--set m1|fresh|local|linking|presses|all|recap|car|deeds|backend] [--break <fault>]...
walks/run --down          # tear down anything a --keep run left behind
walks/run --sweep [--dry-run]   # delete the homes whose time is over (or only list them)
walks/homes make|delete|list    # the same for the homes of a script of your own
walks/line [--windows <commit>] [--phone <commit>] [--set everything|...]   # build both heads, run every set
walks/faults --windows <exe> --apk <apk>             # every fault case; a table of what each did
```

Nothing here talks to a real server: the music server, the Nexus backend, the live line and
GitHub's API are all stand-ins or refusals on 127.0.0.1, under made-up names
(`nexus.example.org`, `music.example.org`, account `wren@example.org`).

## What it does

1. **Bring-up** (about 10 s for the servers): a self-signed front certificate; a library of
   twelve made-up songs (three albums, each song a steady tone that names it, each album a cover
   of one colour; Glasswork is FLAC with made-up MusicBrainz IDs); Aurral 3.5.2 (`kit/aurral.py`:
   the container and internal network `aurral-<slice>`, nothing published) scanning it; the Nexus
   backend from an existing 1.x image (form 100, `NEXUS_LINKING=on`), with Aurral's admin sign-in, set up with an admin and the walk account; the gate, the pacer and the
   live-line tap as user units; the nginx front.
2. **Windows**: a copy of a template Wine home, the exe started under Xvfb in a container with
   no way out but the stand-ins; signed in; ready only when its saved copy of the library holds
   all twelve songs (`profile/cache/v1/pages/*/library.json`), within 90 s.
3. **The phone** (unless `--no-phone` or a Windows-only set): the phone repository's
   `walks/emulator up` (Google APIs image, walk certificate, every address but the stand-ins
   refused), the APK installed, signed in; ready only when its library copy (`copy.bin`, CRC
   checked, no `fetching/`) is whole, within 90 s.
4. **Linked** (sets with linking): the phone's `ready` frame on the live line names the PC and
   its line stays open; the phone's mini player says "Playing on Porch".
5. **Checks**, then **one page**: `<walks dir>/runs/<time>/report.md`, one row per check
   (PASS, FAIL or NOT RUN, one line of what was seen, its evidence folder), a summary line, the
   times of bring-up, checks and tear-down, and which readiness gates were reached.
6. **Tear-down**, also after a failure, Ctrl+C, SIGTERM or SIGHUP: the Windows container, the
   emulator, the units, the containers, the volumes, the controls, and the walk's own homes
   (the Wine copy and the phone; see "Homes"). The last line says `homes deleted: ...` or
   `homes LEFT: ...` with the reason: copy it into the hand-in.

Exit status: 0 every check passed (a RECORD row, which only writes down what happened, is no
failure); 1 any failed or could not run; 2 wrong command; 3 could not start (two emulators
already up on the machine, or inputs missing: every missing one is named at once, before anything
starts); 5 the emulator image it would use is held (by another walk, `walks/line`, or any running
container using that image folder), or its slice's Windows home is (another live run of the same
`NEXUS_SLICE`, or that slice's Windows copy still running, kept or from an older kit): one line
names it and the holder, and nothing starts.

Run from a folder that is not a git checkout (an archive of `walks/`, as the nightly's launcher
is), the backend image cannot be named from a commit: give `--server-image`, and the phone
repository with `--phone-repo` or `NEXUS_PHONE_REPO`. Without them the run names both, together,
and starts nothing.

## Options

| Option | Meaning |
|---|---|
| `--windows <exe>` | the portable exe to walk (required, but for `fresh` and `m1` of the phone alone) |
| `--apk <apk>` | the phone app; needed for `linking` and for the phone half of `local` |
| `--set m1\|fresh\|local\|linking\|presses\|all\|recap\|car\|deeds\|backend` | which checks (default `all`; `presses`, `recap`, `deeds` and `backend` (Windows only) and `car` are not in `all`; `walks/line`'s `everything` runs all but `deeds`) |
| `--no-phone` | Windows only (the `local` set's W checks) |
| `--only <ids>` | run only these checks of the set, e.g. `--only R0,R8` |
| `--break <fault>` | break the thing under test on purpose (repeatable; see below) |
| `--old-apk <apk>` or `--old-windows <exe>`, `--old-server-image <image>` | the `fresh` set: the 0.9.x app or the 0.41.x one, and its Nexus server |
| `--probe <apk>` | the car probe for the `car` and `fresh` sets (or `NEXUS_CAR_PROBE`; default the phone repository's own build, `tools/carprobe/build/outputs/apk/debug/carprobe-debug.apk`) |
| `--server-image <image>` | backend image (default `nexus-music-server:build-<commit>`; it is never built here: build through the queue, `build-turn`) |
| `--phone-repo <dir>` | the phone repository (or `NEXUS_PHONE_REPO`) |
| `--keep` | leave everything running for a look; `walks/run --down` clears it |
| `--keep-homes` | stop everything, but leave the PC's and the phone's homes for three days: to look at a failed walk, or to walk again soon. Never automatic |
| `--only <ids>` | only these checks of the set, in its order (`--only L13,L14,L15,L16`) |
| `--skip <ids>` | leave these checks of the set out (`--skip C8`) |
| `--repeat <n>` | the chosen checks n times over (rows `L16#2`, `L16#3`, ...) |
| `--seed <dir>` | start the Windows copy from a copy of a kept profile from before the backend (its `config/` and `data/`, its music server renamed as the rig's, its theme left out), e.g. `~/.cache/nexus-music-android/walk-kept/home-A` (0.40.4); signing in carries it over. Used by the deeds set's F1 |

Environment: `NEXUS_SLICE` (names: containers `nexus-<slice>-*`, units `nexus-<slice>-*`,
emulator `nexus-emu-<slice>-phone`), `NEXUS_WALKS_DIR` (scratch and runs, default
`~/.cache/nexus-walks`), `NEXUS_WALK_PORTS` (base port, default 7200), `NEXUS_ANDROID_CACHE`
(the emulator's data).

## The checks

- **local**: W1 to W8 on Windows alone (starts, signs in and holds its library, plays an
  album's song, pause, next, add to queue, search with a typo, stats page loads); P1 to P7 on
  the phone alone, after the PC is closed.
- **linking**: L1 to L10, the first ten of X14 section C: the phone follows the PC; pause, play
  and next from the phone; the PC's own pause, play and next shown on the phone; a song chosen
  on the phone; an album's Play from the phone; handing playback to the phone and back from the
  phone's Devices list; volume from the phone's keys. Then L11 to L31 (`checks/linking_more.py`,
  the rest of section C): add to queue, seek, play next and previous from the phone; Windows'
  Connect handing to the phone and taking back; the PC steering a phone host, also with its
  screen off and from an album page; moves while paused; no offer when nothing plays; the
  phone's Songs page; remove from queue; seek after next; an offline phone; a frozen PC and
  what the phone offers; the phone linking while the PC already plays ("Playing on Porch" within
  15 s, screenshot kept); sign out and in; the PC closed.
- **presses** (the phone's P70, core's C50 and its quick-press rule C52; one-host builds): R0,
  the kit's own check that a written tap lands (it opens the queue); R1 to R6, Next, Next and
  Next then Pause on the phone's Now Playing with the two fingers going down 60, 150 and 300 ms
  apart, five trials each. Every press counts at every spacing: a trial passes only if Next,
  Next skipped two songs (with the PC sounding) or Next then Pause paused on the next song, and
  the phone said nothing; a second press refused, merged or lost fails the trial (one song
  skipped, or still playing), at 60 ms as at 300 ms (shown on 7 Dec against the phone build
  24a43a94, whose core still refused a second press at 60 ms: R1 and R4 FAIL); R7, a Next held across a song change made on the PC; R8, a queue row tapped
  during a chain (the PC's answers held by `hold-pc-up`; NOT RUN if the PC's line closes while
  they are held, which happens when the row is reached past its ~9 s link timeout). The touches are written to the
  phone's main touchscreen device by the phone repo's tapper (`walks/tapper/tapper.c`, built
  with the NDK by `taps_apart` in its `walks/phone.py`), one process keeping the waits, so the
  spacing is the phone's clock (within about 1 ms), measured and written per trial. Each trial's line (spacing,
  commands on the live line, the PC's song, every notice the phone showed) is in
  `evidence/presses.log`; a check passes only if all its trials did what was meant. About a
  quarter of an hour. Not part of `all`; `--only` and `--repeat` work as for any set, and the rig
  rule (a check run while the pacer handed Wine an over-size record has no verdict) applies.
- **recap** (Windows only; A2's notice since 21 Dec, KIT-RECAP-WIN): sign-in leaves the yearly
  recap notice ("Your yearly recap": Read what is recorded, Switch off, OK) open. Verdicts come
  from the backend's own record of the account's choice (told, off) and its listening rows (a
  copy of its volume).
  - R2 runs first: OK with the backend paused (calls hang to their deadlines). The press must
    end within 75 s, with the notice saying it couldn't be saved or gone while the state is not
    known. Within 60 s of the backend's return the screen must agree with the record: told and
    the notice gone, or not told and the notice open.
  - R1: OK with the backend stopped behind the front (`docker stop`; the front answers 502, as
    the owner's proxy does when the backend is down). The notice must say it couldn't be saved
    within 75 s and stay open; pictures are kept, also at 820x560 and 1143x746. OK again while
    away says so again. With the backend back, OK every 7.5 s until the notice goes: the record
    says told, and a song played after it reaches the backend in the new (recap) form.
  - R3 comes last. The account is set back to never told in the stand-in backend's data, and
    Settings, About is opened (its row is read again every 15 s while in view) until the app
    shows the notice again. Read what is recorded opens the text and settles nothing: Done
    brings the notice back. Then Switch off: the notice goes, the record says off, and a song
    played after it reaches the backend in the old form only.
  - Straight after the backend's return the server's check is out of date: a press is not held,
    and the notice says it couldn't be saved (C32). R1 then presses OK again every 7.5 s. R3
    presses Switch off once more, 16 s later, and says so.
  - Fault: `recap-accept-lost` (the clicks on OK never arrive: R1 and R2 fail).
  - At an older server, which offers C53's Later / Accept notice instead, the three say NOT RUN
    and why. The set walked C53's notice until 21 Dec (git history).

- **m1** ("it plays", 24 Dec; Windows alone with `--no-phone`, the phone alone without `--windows`): the 1.x apps against Aurral.
  A1: a person added by the admin gets an Aurral user from the Nexus server, and a login that
  finds the whole library. For each app (W1-W8, then P1-P8 with the PC closed): sign-in and a
  whole library copy; each album's own cover on its page (by its colour, and by the gate's log);
  Hour One asked for as it is (`format=raw`) and Glass Harbour converted (`mp3`, 96 kbps: both
  apps start with that streaming quality), each of them sounding; search with a typing mistake;
  a like and its taking back; a playlist added to and taken from; the queue. Likes and playlists are
  judged by what Aurral holds for the person, streams by the gate's `evidence/music.jsonl`.
  W9: the made-up files the kit puts where 0.x keeps its own are the same bytes and times.
  W10 (right after W1): a playlist made before the sign-in is in the side bar within 20 s.
  L0-L4: the two see one another, then the linking set's first four.
  Not covered: a song moved within a playlist, how the emulator's converted sound sounds.
  `python3 kit/m1_servers.py <image>` tries the servers alone, with no app and no rig turn.

- **fresh** (one app at a time; the phone: `--apk` a 1.x, `--old-apk` a 0.9.x made with the same key, and the car probe):
  1.x installed over a 0.9.x that is signed in, with songs downloaded, a queue, a play its server
  never got and a download waiting for Wi-Fi. The 0.x servers stand beside the 1.x ones: Navidrome
  and `--old-server-image`, brought up by the kit as it was at `59c1a374` (`kit/old_servers.py`
  takes it from the history), ports 40 further on. Every file of the app is listed with size, time
  and hash before, and compared after. The rows are walked in this order, each going on from the last:
  F1 all of that made; F8 a headset's Play and Android's card right after the update start nothing;
  F2 the first start is an empty sign-in screen that says this version starts fresh; F4 a minute of
  Wi-Fi downloads nothing; F7 the old server's address: "too old", and no password sent; F12 a cover
  Aurral has no picture of comes from the web (a stand-in, `kit/standins/outside.py`) with nothing of
  the sign-in, and none is asked for in Offline mode; F9 the car's number for a 0.9.x song plays
  nothing; F3 play, download, clear the cache, sign out, start again: 0.9.x's files as they were;
  F5 back to 0.9.x (`adb install -r -d`, test builds only): signed in, its songs, its queue, its
  play sent, and the album that waited comes down on the same Wi-Fi F4 had; F6 updated with a search
  open and opened from the recent apps: none of it comes back;
  F10 0.9.x over 1.x refused (NOT RUN unless the 1.x build has the higher number); F11 uninstalled,
  no folder left. A crash of the app fails the row it happens in. About a quarter of an hour.

  On Windows (`--windows` a 1.x, `--old-windows` a 0.41.x) both have one profile and one Windows
  account, as on a PC that had 0.41.x (`checks/fresh_pc.py`). Every file (size, time, hash) and
  every credential (Wine's saved registry) is listed before, and compared after each app has ended.
  G1 0.41.x signed in, an album downloaded, a queue, a play held while no server could be reached;
  G2 1.x's first start is an empty sign-in screen; G3 the old server's address: "too old", no
  password sent; G4 play, download, clear the cache, sign out, start, sign in: 0.41.x's things as they
  were, its servers never asked; G5 0.41.x again: signed in, its queue, a downloaded song with no
  server, its play sent, 1.x's things as they were; G6 1.x again: signed in, its own queue. The rig
  writes four settings of 1.x's before its first start (no update looked for, closing ends it). Not
  covered: the installer, and a downloads folder the person chose.

- **deeds** (Windows only; C61): Delete history with the right password while the answers
  around it are spoiled, through the deeds stand-in (`kit/standins/deeds.py`, port base+25), which
  the set puts before the backend (the front's Nexus calls only) and takes out again after each
  check. D1 and D2: the backend does the delete and its answer is held 8 s; meanwhile the next
  other call (after Ctrl+Right starts a song; on the rig it was `/nexus/api/recent-starts`) is
  answered with a 404 page (D1) or a proxy's 502 page (D2), each declaring its true length; D5
  the same with a body cut short (a 200 that declares more than it sends, then closes); the app
  must say the history was deleted. D3: the delete is done and its own answer replaced by a
  502 page; the app must find out from the server and say deleted. D4: the delete is answered
  with a 502 page and never reaches the backend; the app must say "nothing deleted yet" (pictures
  also at 820x560 and 1143x746), never deleted. Verdicts: the account's life and listening rows
  in the backend's own data; the stand-in's `evidence/deeds.log` says what it did to each call.
  A check where no other call came during the hold has no verdict (NOT RUN), never a pass.
  D6: the delete is done and its answer held; meanwhile the network is cut (the pacer stopped,
  so every connection of the Wine copy closes and new ones are refused, as when the Wi-Fi
  drops); the app must say it couldn't confirm the delete (or that it was deleted, when another
  answer had already carried the new life to core), never "nothing was deleted", and never stay
  at "Deleting…". Every check after the first also needs listening rows on the
  server within 60 s of a song starting after the previous delete (NOT RUN otherwise).

- **backend** (Windows only; K2, in place of the old `tests/e13a` suite): the breaker
  (`kit/standins/breaker.py`, port base+26) sits before every Nexus call from bring-up, the
  live line and sign-in too. B1 to B6 break the backend's side one way each: the proxy's 502,
  another site's 404, a 401 for every call, a 503 after 10 s with a slow body, a body cut short,
  calls never answered (a black hole is the same to the app). In each, Next is pressed and the
  next song must sound, Settings, Account must say "Nexus server: not reachable since …", the
  PC must stay signed in, and "connected" must come back within 90 s of the backend's return.
  B7: the music login changes (on the music server and the backend) while the backend can't be
  reached: the row says the music sign-in needs renewing, still signed in; once back, the login
  is asked for exactly once and a song never played before sounds. B8 (last; it ends signed
  out): Offline mode on, another device signs this PC out: for 30 s no Nexus call and no music
  call, nothing changes; Offline off: "This PC was signed out of Nexus Music…", downloads kept.
  Verdicts: the breaker's `evidence/breaker.log` of the calls it met in each mode, the music
  log, the backend's data and the sound.

- **car** (the phone as Android Auto sees it; C1 to C8): the phone repository's car probe
  (`tools/carprobe`, driven by its `walks/car.py`), a separate app that connects to the phone
  app's media service as Android Auto does, trusted as it is, with the car-connection provider
  saying a car is plugged in. The phone's screen is off and the app not in front. The server
  holds Liked songs (3) and the playlist Night Drive for it. C1: with the app not running, the
  car's tabs, Home (Liked songs, the albums under Recently added) and Playlists within 10 s.
  C2 (P73): the music server paused as the car connects and held 45 s, Home kept open: Home
  first shows only what is on the phone, then the server's lists by themselves within 20 s of
  its return, the screen still asleep. C3: a song chosen in Night Drive plays on the phone;
  the car's Next and Pause. C4: the "Order: ..." row at the top of Night Drive and of Liked
  songs; choosing it and Title makes Play all go by title (put back afterwards). C5: Glasswork
  downloaded; the server out of reach for the whole check and the app not running as the car
  connects: Downloads lists it, Home lists it and no album with nothing to play, a downloaded
  song plays. C7: the car's search, online and (server out of reach) from the phone. C8 (P77):
  the car record on Settings, About, Diagnostics: a session in which the probe connects and
  opens Home, then one of 40 s in which it never binds, read from the page's "Car" section
  (the silent one says no car app connected or asked; a folder's line says what its slowest call
  waited on; no line holds a class name, an address or a title). C8 needs the car record build
  (`-PnexusMinifiedDebug=true`: the debug type with the release's R8 renaming, whose stand-in
  for Android Auto takes the probe's car-connection answer; a release build gives NOT RUN), so
  `walks/line` walks it alone as the set `car-record` and runs `car` with `--skip C8`. C6 is a
  **record**, not a pass or fail: the PC playing and the phone following, what the car shows
  and what its Play and Next do. Verdicts: the lists the car was given (with the phone's clock
  on every load of a folder it keeps open), the phone's media session and `dumpsys audio`, the
  music gate's `music.log`. About ten minutes.

Verdicts come from what an app cannot fake by drawing: Windows' **sound** (Wine's ALSA output
is written to a file; each walk song's tone names it, its level gives the volume), its saved
queue and library files; Android's record of whether the phone's player is started; the live
line's frames. The screen (tesseract on Windows, uiautomator on the phone) is read only to find
what to press and for pages only the screen shows. A check that cannot first reach its starting
point says NOT RUN with why, never PASS.

Windows' sound file is written through ALSA's null device, which keeps no clock of its own: a song
runs about **1.5 times as fast** as the walk's clock (a 240 s song is over in about 160 s; measured
from the app's own song positions in J5b's pictures, 16 Dec). A walk that needs a song still
waiting after so many minutes leaves room for that, and records `Sound.pace` with its result.

## Breaking things on purpose

`--break <name>` puts in one of the faults in `kit/breaks.py`; each names what it breaks, when
(from the start, from the end of readiness, or only while its own checks run) and the result
each check should give. Two kinds: the world the apps live in (a stopped live-line tap, frames
held one way, a song the music server lacks, a library fetch held, the backend paused, half an
exe) and presses that never arrive or arrive changed (the drivers' `hook`: a dropped key or
tap, garbled typing, or a press let through while the sender's frames are held). The second
kind shows a check judges what the app did, not what the kit pressed. Every fault in force is
written into the evidence of each check it touched and on the page.

The car set's faults: `car-liked-gone` (C1: the server's Liked songs emptied before sign-in),
`car-next-lost` (C3), `car-order-lost` (C4: the choice of Title never arrives),
`car-picks-undownloaded` (C5: the chosen downloaded song arrives as one not downloaded) and
`car-search-garbled` (C7). C2's own proof is a build: it fails on the phone build before P73
(33656420) and passes on bfde860b.

`walks/faults` runs every case (eight runs, faults grouped so they do not meet) and writes
`<walks dir>/faults/<time>/faults.md`: check, fault, result, expected, as expected?. Exit 0
only if every row is as expected.

## Running it on the line

`walks/line` fetches both repositories into bare mirrors under `NEXUS_LINE_DIR` (default
`~/.cache/nexus-music-android/walks`), takes the heads of `t3/nexus-step4` and `nexus-step4`
(or the commits given), builds them as a beta is built with one-host linking on (Windows
`scripts/package-windows --one-host`; the APK `assembleRelease -PnexusChannel=beta
-PnexusOneHost=true`, signed with a throwaway debug key it makes itself, never the release key),
builds the backend image from the Windows commit, and the car probe from the phone kit's
`tools/carprobe` (kept per digest of its sources), runs the sets with each commit's own kit
(`--own-kit` uses this checkout's and `NEXUS_PHONE_REPO`'s), writes `<windows8>-<phone8>.md` there
and appends one line to the build board. `--set` takes `local`, `linking`, `all`, `presses`,
`recap`, `car`, `backend` or `everything` (the default: `all`, `presses`, `car`, `car-record`,
`recap`, `backend`, one after another, the emulator kept from set to set and stopped before `recap`); the page has a table of each
set's counts and the total, each set's own page under it, and a set that could not run says why
in one line (as does the board line). `everything` takes about an hour with the builds reused. Builds go through `build-turn` (slice `walks`) and are kept per commit; a
second run on the same commits builds nothing. Safe with no one watching: one run at a time (a
lock), all waiting inside, a free emulator slot waited for up to `--slot-wait` minutes (then
"NOT RUN: no emulator slot", never a fail), less than 25 GB free refused, everything torn down
on any exit. It also holds its emulator image (`<line dir>/emulator`, the lock file
`.walks-image.lock`) for the whole run, with who holds it written in it: any other walk pointed
at that image stops at once and says so. Exit 0 all passed; 1 a check failed or did not run; 4
nothing ran.

**A second walk beside another** (the nightly, or an engineer's): give it its own image folder
(`NEXUS_ANDROID_CACHE=<a folder of yours>`; `walks/emulator up` links it to the shared SDK),
its own ports (`NEXUS_WALK_PORTS`, 100 apart from the others; `NEXUS_EMU_PORT`, an even port
5554 to 5584 not in use), its own run folder (`NEXUS_WALKS_DIR`) and its own `NEXUS_SLICE`. A
new image folder costs 1.2 GB of disk after its first boot and that first boot about 65 s
(measured 7 Dec; later boots reuse it), and the emulator holds about 2.3 GB of memory while up.
Two walks on one image folder cannot both run: the kit refuses the second (exit 5).

**Windows homes belong to the run.** Each run's Windows copy has its own Wine home and profile,
`<walks dir>/run-homes/<slice>-<run>/pc`, made when the run starts it and removed by that run's
tear-down only; `walks/run --down` removes only its own slice's. A run holds its slice's lock
(`run-homes/.<slice>.lock`, who holds it written in it) for its whole life, so a second run of the
same slice stops at once (exit 5), naming the first. Runs of different slices on one walks folder
never touch each other's homes. (Until 7 Dec every slice's home was `<walks dir>/homes/pc` and
every tear-down deleted `homes/`: two slices walking at once wiped each other's profile. Kits
older than this still do that to `homes/`, which this kit no longer uses.)

**Homes: how long they stay.** A Windows home is 0.7 GB and a phone 1.2 to 1.9, so a walk ends by
deleting its own, after the apps' records are copied into its evidence (`evidence/windows`;
`evidence/phone`: the phone's log and crashes, the app's diagnostics and car record, `/data/anr`). If those can't be copied, the homes stay and the last line says so.
- Each home has a label inside (`.nexus-home.json`): slice, run, containers, and **until when it may
  stay, three days after its last start** (or after a file in it was last written, if it was used
  without the kit). `--keep` and `--keep-homes` leave homes until then.
- `walks/run --down` deletes the slice's homes, kept ones too, but for any on the protect list.
- `walks/faults` runs a walk for each case, and each makes a new phone (about 65 s). Set
  `NEXUS_KEEP_EMULATOR=1` for it, then stop and delete the phone with `walks/run --down`.
- `NEXUS_KEEP_EMULATOR=1` leaves the phone for the next walk; it goes with the last, run without it.
- A phone that was in `NEXUS_ANDROID_CACHE` before the walk without a label (prepared by hand, or by an
  older kit), or that another slice keeps, is used but never labelled or deleted: the last line says so.
- Only `home/.android/avd/nexus-phone.avd` in that folder goes. Its `shots`, `logs` and `sdk` (a link
  to the shared SDK) stay. The nightly's own phone and the machine's shared ones are never deleted.
- While a gate runs a phone is left to the sweep: a large delete slows the gate's timed tests.
- **The sweep** runs at the end of the nightly walk, and by hand. It deletes a home only if all seven
  are true: a readable label that is this home's; its time over; a real folder in a walks folder the kit
  knows; its slice's lock free; no container, running or stopped, using it; nothing of it on the
  resource manager's protect list (a list that can't be read means nothing goes); no gate running. It
  never stops a container or a process. Homes from before 23 Dec 2026 have no label and are never swept.
- A script of your own: `NEXUS_SLICE=<slice> walks/homes make <folder>`, then `walks/homes delete
  <folder>`. The folder goes whole, the `shots` and `logs` that `scripts/emu` puts there too: copy
  them out first. The sweep never deletes such a folder, it only names it when its time is over.
- Never keep a home as evidence: copy the pictures, logs and records out.

**One starting copy for the machine.** The template Wine home is in `~/.cache/nexus-walk-shared/`
(`NEXUS_WALK_SHARED` changes it), made by one run at a time, copied by any number at once, never
started or written to. It gets its name only when Wine has ended, so a half-made one is never copied.
The two newest are kept. (Older kits have one in each `<walks dir>/cache`: not
used any more, and not removed by the kit.)

**Old cores.** At its end the nightly keeps, in its own phone build (`<line dir>/work/phone`), the two
newest folders of `nexus-core` and of `nexus-core-android` for each kind of machine, and the last built.
If the last built can't be told, all stay.

The tests of all this: `python3 -I -m unittest discover -s walks/tests` (seconds; made-up folders only).
`test_checks.py` gives the walks' own checks a pretend app (`pretend.py`) that does the wrong thing, and each must say so.
**A check that something is *not* there** is worth what its reader can see: use one that has read the thing where it was
(`Windows.seen_in`, which also stops at a window that gave no picture; `words` never sees a main button or a message), and
add it there.

Two Windows copies busy at once (another walk's, or an emulator working beside it) make Wine's
large-answer stall likelier: twice on 7 Dec, in about a dozen starts, a copy never took in the
library's answer and its `pc` gate failed. The gate then says so ("the library's answer (search3)
went out and Windows asked nothing of the library after it"); walk it again rather than read it
as the app's.

A run killed outright (SIGKILL) cannot tear down: `walks/run --down` clears what it left.

The controls are files in `<state>/controls/` that the stand-ins read: `hold-<lane>-<side>` and
`refuse-<lane>` (tap), `hold-<method>[-<lane>]`, `refuse-<id>` and `redirect-<method>` (gate). Later pieces can add
faults the same way.

## Layout

```
walks/run                  the command (wrapper for kit/run.py)
walks/windows/wine.Dockerfile   the Wine image (build image + wine64)
walks/kit/
  run.py                   options, bring-up and readiness gates, order, page, tear-down
  config.py                names, ports, accounts (fixtures only), folders
  library.py               the twelve tone songs (made with Aurral's ffmpeg)
  front.py                 front certificate and nginx config        (X15 nginx.conf)
  rig.py                   servers up and down, accounts, song ids   (X15 rig.sh, admin.py)
  windows.py               template Wine home, Windows driver, sound (X15 native_release.py, x6 DumpPcm)
  walk.py                  results, gates, evidence, the page
  aurral.py                the music server: Aurral, its admin, users, scan
  checks/m1.py             the 1.x series' first milestone: A1, W1-W10, L0-L4, P1-P8
  checks/fresh.py          1.x installed over a real 0.9.x: F1-F12
  checks/fresh_pc.py       1.x started beside a real 0.41.x, and back: G1-G6
  old_servers.py, apk.py   the 0.x servers beside the 1.x ones; who signed an APK
  m1_servers.py            the same set's servers without an app: A1-A5
  checks/local.py          W1-W8, P1-P7
  checks/linking.py        L1-L10
  checks/linking_more.py   L11-L31
  checks/recap.py          R1-R3 (the yearly recap notice: OK hanging, OK at a 502 then back; Read, Switch off)
  checks/deeds.py          D1-D6 (a delete while answers around it are spoiled; network cut)
  checks/backend.py        B1-B8 (the backend's side broken six ways; music login; Offline sign-out)
  breaks.py                the faults --break can put in
  live.py                  what the live line's frames say (positions, ready)
  line.py, faults.py       walks/line and walks/faults
  checks/presses.py        R0-R8 (presses in a row)
  checks/car.py            C1-C8 (the car, through the phone repository's car probe)
  image.py                 who holds an emulator image (the lock and the containers using it)
  home.py                  each run's own Windows home, and its slice's lock
  homes.py                 labels on homes, who may delete one, the sweep, walks/homes
  cores.py                 old copies of the shared core in the nightly's phone build
  standins/tap.py          live-line tap, holds and refusals         (X15 live-tap.py)
  standins/outside.py      the picture sites on the web (the fresh set)
  standins/gate.py         music gate, holds and 404s                (X15 hold-relay.py, hold-lookup.py)
  standins/pacer.py        TLS records one at a time to Wine         (new; X16's finding)
  standins/breaker.py      every Nexus call broken one way at a time (the backend set; e13a's modes)
```

The phone driver, the car driver (`walks/car.py`) and the emulator bring-up live in the phone
repository's `walks/`; the car probe in its `tools/carprobe`.

## Wine quirks the kit handles

- **HTTPS answers over about 1 KB held back.** Wine's Schannel keeps a large answer until the
  next one comes. Without help, Windows never gets its whole-library answer and its stats page
  says "Couldn't reach your Nexus server". The fronts send TLS records of 512 bytes
  (`ssl_buffer_size 512`) and `standins/pacer.py`, on 127.0.0.6 where the Wine copy's names
  point, passes them on one record per write, 4 ms apart. Earlier walks' "faults" of a missing
  library copy and a stats page that could not load were this.
- **The same, on the live line (F16).** nginx writes a websocket's bytes one TLS record per
  read from upstream, so `ssl_buffer_size` never applied there: a frame over about 1 KB (the
  phone's Full with five songs) reached Wine as one record and was held until the next large
  one, 12 s later. L16 failed with Hour One for that alone. The live location now reads at most
  512 bytes at a time (`proxy_buffer_size 512`). The pacer writes every application record over
  1000 bytes it hands the Wine copy to `evidence/pacer-big.log`, counted per connection only
  after its handshake (once the copy has sent its first application record; the certificate
  before that is not counted, however slow the start). A Windows or linking check that PASSes
  or FAILs while one went has no verdict: it is reported NOT RUN (rig), "rig: ...", with what
  it would have said, and counted on its own in the summary line ("N rig"), so a rig stall never
  reads as the app's fault nor quietly lowers the count of passes. The phone-alone checks are
  not judged by it. `--break wine-whole-frames` puts the whole records back, to make the stall
  on demand: L16 must then say NOT RUN (rig); `walks/faults` case 8 checks that.
- **A new Wine home saves its registry only 30 to 40 s after its first start.** The kit makes a
  template home once per Wine image (`wineboot -i`, then `wineserver -w`, then checks the
  registry is written) under `~/.cache/nexus-walk-shared/`, and copies it for every run.

- **The window now and then sits 30 px lower than where Wine put it.** Every position the kit
  clicks assumes (4,30), so the driver moves it back before each screen read (and says so).
- **The window's title is the song's while one plays** ("Hour One - Slow Signal"). The kit
  finds the window by its class (Wine names it after the exe: `app.exe`), never by its title,
  and a resize is checked afterwards (a size that did not take is said, never a picture at the
  wrong size).
- **The sign-in form's presses can miss.** Now and then the app starts without its own title bar
  and draws its content 30 px lower. The kit measures that offset only from the side bar's
  "Nexus Music", which the sign-in form lacks, so a copy reused across starts can keep an old
  offset. Its clicks then miss the form's fields, and nothing is sent. Not fixed here. A sign-in
  that stalls says which case it was (below).

- **Every quit time measured on this rig carries 2 s that real Windows does not have** (O6, 21 Dec
  2026). In one-host mode the quit hides the window (`link_host_leave_then`, inside the close
  handler), and under Wine `ui.hide()` took 2.00 s at every traced quit (33 quits, 5 traced
  around the hide). That fits Wine's X11 driver, which waits up to 2000 ms on unmap for a window
  manager to withdraw a managed window; the rig's Xvfb has none.
  - Meanwhile the window thread runs nothing, so the quit's wait for its last save starts past its
    2 s bound, and the app never sees the save's answer: `finish_quit` follows at once.
  - The save still lands if its helper sent it by about +2.05 s. Under heavy load one did not, and
    that was O2's lost "first quit" of 20 Dec.
  - The ~4.1 s from Alt+F4 to the process gone includes these 2 s.
  - Option: `Windows(..., unmanaged=True)` adds `"Managed"="N"` under `[Software\\Wine\\X11 Driver]`
    to that copy's own Wine home. **Quit-timing walks only; off by default.** Under it the window sits
    elsewhere and the kit's fixed-point presses miss: the sign-in button (press Enter in the password
    field instead) and the yearly notice's buttons.
  - Status: proven 21 Dec 01:02 (unman2). The hide took 4 and 6 ms unmanaged, against 2.00 s managed
    (`briefs/left-first-quit-walk.md`). Only hide-only quits were walked under it: no song, no last save.

After every run Windows' own logs (`wine.log`, the profile's `data/` logs) are copied into
`evidence/windows/`.

## The notices after a first sign-in (Windows)

A fresh account meets up to two notices over the library, one after the other in the same box:
first "What your Nexus server records" (OK, always pressed), then the yearly recap notice. At a
server that takes recap choices (A2, since 20 Dec) that is "Your yearly recap", with Read what is
recorded, Switch off and OK. At an older server it is C53's "What this server records", with Later
and Accept. `Windows.sign_in(recap=...)` and `accept_notice(recap)` answer the recap notice
(KIT-RECAP-WIN, O6, 21 Dec):

| `recap` | A2's notice | C53's notice |
|---|---|---|
| `accept` (the default) | OK: recording on, as the server's default | Accept |
| `off` | Switch off | put off (Escape, its Later) |
| `later` | closed with Escape: nothing sent, back at the next start | put off (Escape, its Later) |
| `leave` (the `recap` set) | left open, and taken as signed in | left open, and taken as signed in |

- **The default is OK.** It is what a person who just wants to listen presses, and it leaves the
  account as the kit's Accept did before A2: recording on, the notice never back. The checks after
  sign-in were written against that state.
- In the linking sets the PC signs in first, so the phone never meets the notice. The phone
  kit's own default (Later, or Back on A2's notice) presses nothing because its old Accept
  silently accepted for the walk. That reason does not apply to the PC, whose Accept was the
  intended default.
- With `later` or `leave` the notice is back at the next start in that home. `start(keep_home=True)`
  takes it as drawn, and the caller answers it.
- A notice still open 20 s after the kit's press is the kit's failure: "the yearly recap notice
  (A2) was still open 20 s after OK".
- Reading the A2 notice:
  - The notice is read from its own region (`ocr_notice`). In its "Saving…" state a
    whole-screen read skipped all of it, twice in R2 on 21 Dec, though the picture was plain.
  - It counts as gone only when two reads 0.7 s apart both miss it (`choice_gone`).
  - Its buttons' words are never read (their outlines come out as "ee"), so they are placed from
    the box's right edge.
- A sign-in that never reaches the library says which case it was:
  - a notice still open over the library (which one, and the kit's answer);
  - the sign-in form still on screen (the presses missed, with the offset used);
  - neither: the library was never drawn.

## Jams: `walks/jam/run`

A kit of its own, as a Jam needs no app, no music server and no Wine yet: a throwaway backend
with `NEXUS_JAMS=on` behind nginx with **the proxy block cut from `server/README.md` itself**, on
a Docker network made for it, with scripted hosts (they answer as the Windows app will) and
guests (they say what the page says, and what it never would). Standard library alone.

```
NEXUS_SLICE=<slice> walks/jam/run [--port 8313] [--image <backend image>] [--only <case>,...] [--quick] [--keep]
```

One port, on loopback. It prints PASS or FAIL a case; `~/.cache/nexus-walk-jam-<slice>/result/report.json`
holds them with the figures: how long a signed-in app's message and call took before any Jam,
with 64 guests searching at their limits, and with forty hostile callers besides; and the
server's memory (`anon` of its container) at each stage. About 35 minutes, as most counts are
kept for a minute and one Jam must end by itself after fifteen; `--quick` leaves that one out.

| File | Holds |
|---|---|
| `wire.py` | a WebSocket and an HTTP client small enough to misuse |
| `people.py` | an app's line, a host, a guest |
| `servers.py` | the containers, the accounts, the server's memory and all it has written |
| `walk.py` | the cases, the flood, the measuring lines |
| `page.py` | the guests' page in a real browser against a scripted host: every state it has, at 360x640 light and 412x915 dark (`--crossed`: the other way round), on its side and with the text at twice its size, with pictures (`--shots`). Needs Playwright for Python and `--chromium` |

The last case looks for every name, title, search, link and proof of the run in everything the
two servers wrote: their output, the data folder, the store kept apart, and the admin's
Diagnostics.

### The Windows app as the host: `walks/jam/hosting.py`

```sh
NEXUS_SLICE=<slice> walks/jam/hosting.py --windows <portable exe, built --one-host> \
    --image <backend image> --shots <folder> --chromium <binary> [--only <scene>,...] [--keep]
```

Two copies of the app under Wine on one account, the kit's own servers with Jams on behind the proxy
block `server/README.md` gives, and scripted guests; with `--chromium` the guests' page in browsers
as wide as a phone too (Playwright for Python must be importable). Fifteen scenes: begun in silence,
beside a paused queue, a change of album here and from the other PC, a song the music server
refuses, the volume keys held beside five guests, the music moved away, people and links, the line
away, the app quit, guests answered while the window asks, is dragged and is unseen, Offline mode,
two guests with the page itself through a whole Jam, five pages searching beside a held key, and the
history of one Jam: seen on both PCs, deleted, and not kept once that is switched off. Thirteen more from the
acceptance walks of release 1 (J5): the paused song after the requests, whole-library search with stale and forged
handles, "Here now" after half a minute out of sight, the PC asleep through expiry, the
offer switched off and the server restarted mid-Jam, the fifteen quiet minutes, the twelve hours (only with a
walk-built server whose twelve hours are four minutes, never committed: `LASTS_MS` set to `4 * MINUTE` in
`core/src/nexus/jam/limits.rs` and `docker build -f server/Dockerfile -t nexus-music-server:j5-lasts-4min .`;
without it the scene says NOT RUN), how long a change takes
to be seen, Clear beside requests, Sign out mid-Jam (and the question, which names the Jam only while one is on), and
the panel by keys. Two from J5b: phones in pockets (two pages locked for 3 and for 20 minutes and back as themselves,
one removed and one sent away by a new link while away and neither back by itself, a full Jam letting the one away the
longest go for a newcomer and refusing one when nobody is away, and what People and the history say), and, last, Past
Jams at both sizes saying how each Jam before it ended. It says PASS or
FAIL for each, then how long a request took to be shown and the busiest second on an app's line. The panel is read off the screen, so a word the reading misses
fails a scene that was right: its picture is in the folder. `--keep` leaves all of it up, and the
next call finds it; `--down` takes it away.

`walks/jam/without.py --windows <portable exe> --against <an older one> --image <backend image>`
runs both against a server that offers no Jams, and passes if nothing of a Jam is seen (after each letter with Ctrl too), sent or
asked for and both open the line with the same headers.

### The server's data brought to form 10: `walks/jam/form.py`

`walks/jam/form.py --old <image of a form 9 server> --new <image>` makes a data file of 1.3 GB with the
older server, and has the newer one change it: whole, cut off in the copy that is made first, cut off at
sixty moments of the change itself, with no room for the copy, with room for it and none for the change, and the older server on the new
file. It says how large an evening of a Jam is. It needs 6 GB of disk for a minute, and takes all of it away.

### Going back, and a copy put back: `walks/jam/back.py`

`walks/jam/back.py --old <image of a form 9 server> --new <image>` takes both images through what
`server/README.md` says under "Updating, and going back", with made-up people and plays: an update, going
back by hand with those very steps, what each device then sees (signed out, its plays sent again, one
whose deleted history is held), updated again; and the newer server's `put-back` from the older one's
nightly copy. It prints each step with its time and the servers' logs. Ten seconds.

## Not covered (still a walk by an agent)

Real Windows (not Wine), a real phone, a real head unit and Android Auto itself (the car set
stands in with the car probe: what the car is given and what the phone does, not how a head unit
draws it), sound quality, two PCs, downloads beyond one album, requests (Lidarr), first-run screens, small window sizes (beyond the recap pictures), and anything that needs
looking at a picture to judge.

## House rules it keeps

At most two phone emulators on the machine, counting everyone's (the command refuses with exit
3 when two are up). Every helper is a named container `nexus-<slice>-*` or a user unit
`nexus-<slice>-*`; nothing is stopped by a looked-up process id.
