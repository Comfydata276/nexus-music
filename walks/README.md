# Walk kit

A kept rig for walking the Windows app and the phone app against stand-in servers on this
machine, and one command that runs a set of checks unattended and writes one page of results.
It replaces the per-experiment copies (X13 to X16) that each walk used to make afresh.

```
walks/run --windows <exe> [--apk <apk>] [--set local|linking|presses|all] [--break <fault>]...
walks/run --down          # tear down anything a --keep run left behind
```

Nothing here talks to a real server: the music server, the Nexus backend, the live line and
GitHub's API are all stand-ins or refusals on 127.0.0.1, under made-up names
(`nexus.example.org`, `music.example.org`, account `wren@example.org`).

## What it does

1. **Bring-up** (about 10 s for the servers): a self-signed front certificate; a library of
   twelve made-up songs (three albums, each song a steady tone that names it); Navidrome
   (`deluan/navidrome:0.64.2`) scanning it; the Nexus backend from an existing image (form 9,
   `NEXUS_LINKING=on`), set up with an admin and the walk account; the gate, the pacer and the
   live-line tap as user units; the nginx front.
2. **Windows**: a copy of a template Wine home, the exe started under Xvfb in a container with
   no way out but the stand-ins; signed in; ready only when its saved copy of the library holds
   all twelve songs (`profile/cache/pages/*/library.json`), within 90 s.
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
   emulator, the units, the containers, the volumes, the Wine copy and the controls.

Exit status: 0 every check passed; 1 any failed or could not run; 2 wrong command; 3 could not
start (two emulators already up on the machine, image or file missing).

## Options

| Option | Meaning |
|---|---|
| `--windows <exe>` | the portable exe to walk (required) |
| `--apk <apk>` | the phone app; needed for `linking` and for the phone half of `local` |
| `--set local\|linking\|presses\|all` | which checks (default `all`; `presses` is not in `all`) |
| `--no-phone` | Windows only (the `local` set's W checks) |
| `--only <ids>` | run only these checks of the set, e.g. `--only R0,R8` |
| `--break <fault>` | break the thing under test on purpose (repeatable; see below) |
| `--server-image <image>` | backend image (default `nexus-music-server:build-<commit>`; it is never built here: build through the queue, `build-turn`) |
| `--phone-repo <dir>` | the phone repository (or `NEXUS_PHONE_REPO`) |
| `--keep` | leave everything running for a look; `walks/run --down` clears it |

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
  phone's Devices list; volume from the phone's keys.
- **presses** (the phone's P70, core's C50; one-host builds): R0, the kit's own check that a
  written tap lands (it opens the queue); R1 to R6, Next, Next and Next then
  Pause on the phone's Now Playing with the two fingers going down 60, 150 and 300 ms apart,
  five trials each; R7, a Next held across a song change made on the PC; R8, a queue row tapped
  during a chain (the PC's answers held by `hold-pc-up`). The touches are written to the
  phone's main touchscreen device by the phone repo's tapper (`walks/tapper/tapper.c`, built
  with the NDK by `taps_apart` in its `walks/phone.py`), one process keeping the waits, so the
  spacing is the phone's clock (within about 1 ms), measured and written per trial. Each trial's line (spacing,
  commands on the live line, the PC's song, every notice the phone showed) is in
  `evidence/presses.log`; a check passes only if all its trials did what was meant. About a
  quarter of an hour.

Verdicts come from what an app cannot fake by drawing: Windows' **sound** (Wine's ALSA output
is written to a file; each walk song's tone names it, its level gives the volume), its saved
queue and library files; Android's record of whether the phone's player is started; the live
line's frames. The screen (tesseract on Windows, uiautomator on the phone) is read only to find
what to press and for pages only the screen shows. A check that cannot first reach its starting
point says NOT RUN with why, never PASS.

## Breaking things on purpose

| `--break` | What it does | What should say so |
|---|---|---|
| `relay` | stops the live-line tap after readiness | L1, L5, L6 FAIL ("Reconnecting to Porch"); the rest NOT RUN |
| `phone-held` | holds every frame the phone sends after readiness | L2, L4 to L8, L10 FAIL; L3, L9 NOT RUN; L1 still passes (following needs only frames to the phone) |
| `missing-song` | the music server answers 404 for Hour One | W3 FAIL |
| `library-held` | holds Windows' whole-library fetch from the start | readiness `pc` NOT ready: W2 to W8 NOT RUN |
| `no-wait` | checks start without waiting for readiness | with `library-held` on the linking set: the PC cannot find the album to start, so L1 to L10 NOT RUN |

A run killed outright (SIGKILL) cannot tear down: `walks/run --down` clears what it left.

The controls are files in `<state>/controls/` that the stand-ins read: `hold-<lane>-<side>` and
`refuse-<lane>` (tap), `hold-<method>[-<lane>]` and `refuse-<id>` (gate). Later pieces can add
faults the same way.

## Layout

```
walks/run                  the command (wrapper for kit/run.py)
walks/windows/wine.Dockerfile   the Wine image (build image + wine64)
walks/kit/
  run.py                   options, bring-up and readiness gates, order, page, tear-down
  config.py                names, ports, accounts (fixtures only), folders
  library.py               the twelve tone songs (made with Navidrome's ffmpeg)
  front.py                 front certificate and nginx config        (X15 nginx.conf)
  rig.py                   servers up and down, accounts, song ids   (X15 rig.sh, admin.py)
  windows.py               template Wine home, Windows driver, sound (X15 native_release.py, x6 DumpPcm)
  walk.py                  results, gates, evidence, the page
  checks/local.py          W1-W8, P1-P7
  checks/linking.py        L1-L10
  checks/presses.py        R0-R8 (presses in a row)
  standins/tap.py          live-line tap, holds and refusals         (X15 live-tap.py)
  standins/gate.py         music gate, holds and 404s                (X15 hold-relay.py, hold-lookup.py)
  standins/pacer.py        TLS records one at a time to Wine         (new; X16's finding)
```

The phone driver and the emulator bring-up live in the phone repository's `walks/`.

## Two Wine quirks the kit handles

- **HTTPS answers over about 1 KB held back.** Wine's Schannel keeps a large answer until the
  next one comes. Without help, Windows never gets its whole-library answer and its stats page
  says "Couldn't reach your Nexus server". The fronts send TLS records of 512 bytes
  (`ssl_buffer_size 512`) and `standins/pacer.py`, on 127.0.0.6 where the Wine copy's names
  point, passes them on one record per write, 4 ms apart. Earlier walks' "faults" of a missing
  library copy and a stats page that could not load were this.
- **A new Wine home saves its registry only 30 to 40 s after its first start.** The kit makes a
  template home once per Wine image (`wineboot -i`, then `wineserver -w`, then checks the
  registry is written) under `<walks dir>/cache/`, and copies it for every run.

## Not covered (still a walk by an agent)

Real Windows (not Wine), a real phone and Android Auto, sound quality, two PCs, offline and
downloads, requests (Lidarr), jams, first-run screens, the remaining twenty linking checks,
small window sizes, and anything that needs looking at a picture to judge.

## House rules it keeps

At most two phone emulators on the machine, counting everyone's (the command refuses with exit
3 when two are up). Every helper is a named container `nexus-<slice>-*` or a user unit
`nexus-<slice>-*`; nothing is stopped by a looked-up process id.
