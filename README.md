<img src="assets/app-icon.png" width="64" height="64" alt="">

# Nexus Music

A native Windows music player for your own music, laid out the way Spotify is: library on the
left, what you're browsing in the middle, the player along the bottom.

It is written in Rust with the [Slint](https://slint.dev) UI toolkit. There is no browser
engine inside it: the interface is drawn directly on the GPU, and audio is decoded and played
by the app itself.

**This is the 1.x app. It plays from [Aurral](https://github.com/lklynet/aurral), through a Nexus
server.** Its first release is 1.1.0. It doesn't work with Navidrome: that was 0.x, whose last
Stable version is [0.40.14](https://github.com/Comfydata276/nexus-music/tree/v0.40.14), with its
own README. **If you use 0.x with Navidrome and have no Nexus server, don't update:** you couldn't
sign in. What of 1.x has been tried in the whole app, and what is still to be, is at the top of
the [roadmap](ROADMAP.md); the rest of that page is the history of 0.x.

## What it needs

- **The Nexus server**, from `server/` here. It signs people in, gives each device its music
  login, and keeps what a person's devices share and what they have listened to. How to set it
  up is in [server/README.md](server/README.md).
- **[Aurral](https://github.com/lklynet/aurral) 3.5.2 behind it.** It holds the music. The Nexus
  server reaches it from inside, and the app plays from it directly, so its `/rest/` and
  `/api/image-proxy/` must also be reachable where the app is used, over HTTPS and with no other
  sign-in in front of them.
- **An account on the Nexus server.** Its admin makes one for each person and gives them a
  one-time code.

To sign in, type the Nexus server's address (`https://nexus.example.org`, say), your email and
your password. The first time, type the code instead and choose a password of at least 8
characters. Plain `http://` is refused. You never type a sign-in for Aurral: the app gets its
music login from the Nexus server. What it keeps to stay signed in is in Windows Credential
Manager, not in a file.

## Coming from 0.x

**1.x starts fresh.** It reads nothing 0.x kept: not the settings, the sign-in, the queue, the
downloads, nor the plays. It doesn't convert, change or delete any of it either. You sign in
again, choose your settings again and download again, and play counts start from nothing. The
first screen says that it starts fresh.

**Going back** is installing the last 0.x version again. Its files are where it left them, so it
opens as you left it, if its own servers are still running. Only one of the two is installed at a
time: each installer replaces the program.

**What 1.x no longer does, on purpose:**

- star ratings, and "Play next" in the menus ("Add to queue" is there);
- pass plays on to Last.fm or ListenBrainz;
- internet radio stations;
- talk to Lidarr, or sign in through Authentik. You ask for songs and albums through the Nexus
  server instead. What went with them is adding an artist, so that what they release later comes by
  itself, and the setting for singles and EPs;
- hold the same song twice in one playlist;
- share between devices through a playlist on the music server. The Nexus server does it;
- show lyrics from `.txt` files beside the music.

Another person's playlist is shown only if Aurral gives it to you: one shared with you there, or, if
your music login is an Aurral admin's, everybody's.

## What it does

**Your library**

- Home, search, albums, artists, songs, genres, playlists and Liked songs. Lists can be sorted,
  and songs filtered.
- Search that forgives typing mistakes, with a preview of the best matches as you type. It runs
  on a copy of the library kept on your PC. If the server's lyric search is switched on, songs
  are found by their words too.
- "Made for you" on Home, built from your listening: On repeat, Your top songs, Rediscover and
  mixes of the genres you play most. You can add mixes made to rules of your own.
- Likes, and ten recommended songs under each playlist. The Nexus server picks them and keeps them
  for about a week, or until the playlist has changed a good deal.
- "Your stats": what you've listened to today, this week, this month and all time, from the
  listening history the Nexus server keeps. The app shows you what is recorded, and Settings has
  the notice to read again.

**Playing**

- Gapless playback or crossfade (an album's tracks still run into each other as recorded),
  seeking, shuffle, repeat, and a queue you can edit, beside the page.
- "Add to queue" puts songs ahead of the rest of the album or playlist you were playing, which
  carries on afterwards.
- Autoplay goes on with similar songs from your library when the queue ends. "Start radio from
  this song" does it at once.
- A six-band equaliser with presets and a preamp, mono audio, and volume levelling from
  ReplayGain tags.
- Streaming quality from 96 kbps to lossless. A choice of output device, and exclusive mode,
  which plays each song at its own sample rate.
- MP3, FLAC, AAC/M4A, ALAC, Ogg Vorbis, WAV and AIFF are decoded by the app itself.
- Synced lyrics, from the server: the ones embedded in a song or in a `.lrc` file beside it.
  Where there are none, Aurral asks LRCLIB, a public lyrics site, with the song's artist, title,
  album and length.
- A Now Playing screen, a mini player that stays on top, a sleep timer, media keys, the Windows
  now-playing overlay and buttons on the taskbar thumbnail.

**Playlists**

- Create, rename, pin and delete them, and drag their songs into another order. A change is made to the playlist as the server
  has it at that moment, so one made elsewhere in the meantime is kept. Ctrl+Z takes back the
  last removal or move.
- Bring them over from Spotify, from the files you exported: a CSV from a tool such as
  Exportify, or Spotify's own data download. What isn't in your library is listed. Export any
  playlist as CSV.

**Without the server**

- Download songs, albums and playlists, at a quality and in a folder you choose. With thousands of
  songs to come, downloads rest now and then so that playing has room on your music server. The
  app says so, and they go on by themselves.
- Songs are kept as they play and the next few are fetched ahead, in as much space as you allow
  (2 GB unless changed), so a short break in the connection isn't heard.
- Offline mode, and the same by itself when the server can't be reached. Likes and plays wait on
  the PC until the server has accepted them.

**More than one device**

- The queue and your place in it, pinned playlists, each list's shuffle and sort, Recently played
  and the theme follow your account to your other devices.
- Play on another of your devices and steer it from this one.
- Jams: friends add to your queue from a page in their browser, with no sign-in. They have to be
  switched on at the server (`NEXUS_JAMS`; [docs/JAMS.md](docs/JAMS.md)); until then the app shows
  nothing of them.
- Every release has both. A build of your own has them with `scripts/package-windows --one-host`.
  What is known not to be perfect is in [docs/known-limits.md](docs/known-limits.md).

**Asking for music that isn't in your library**

- This is there once the server's admin has switched it on, as the last point here says.
- Search also looks beyond the library. Ask there for a song or a whole album, or on an artist's
  page for all of their albums at once. A link to a song or an album can be pasted into the search
  box.
- Your request goes to the Nexus server, and Aurral looks for the music. **Requests** shows how
  each one stands. There you can take one back or have it tried again. The app tells you when the
  music is in your library.
- The server's admin [sets this up](server/README.md#requests), and decides for each person whether
  they can ask.

### Keyboard

| Keys | What they do |
|---|---|
| Space | Play or pause |
| Left, Right | Back or forward five seconds |
| Ctrl+Left, Ctrl+Right | Previous or next track |
| Ctrl+Up, Ctrl+Down | Volume |
| M | Mute |
| Up, Down, Page Up, Page Down, Home, End | Move through the songs on the page |
| Down, in the search box | Leave the box for the songs found |
| Shift with any of those | Select from where you started to where you've moved |
| Ctrl+A | Select every song on the page |
| Ctrl+Z | Undo the last removal from, or move within, a playlist |
| Enter | Play the song you're on |
| Delete | Take the selected songs out of the playlist |
| Menu key, or Shift+F10 | Open the menu for the selected songs; the arrows and Enter work in it |
| Tab, or F6 | Move the arrow keys to the queue panel and back. They also go where you click: to a song in the queue, or back to the page, as does opening another page |
| In the queue: Enter, Delete, Alt+Up, Alt+Down | Play that song, remove it, move it up or down |
| Ctrl+K | Search |
| Ctrl+, | Settings |
| Alt+Left, Alt+Right | Back and forward |
| F5 | Reload the page |
| Esc | Close a menu, clear the selection |

## Installing

Download `NexusMusic-Setup-<version>.exe` from the
[releases page](https://github.com/Comfydata276/nexus-music/releases). Versions from 1.1.0 on are
this app; lower ones are 0.x, for Navidrome. It installs for the current user without an
administrator prompt. The build isn't code-signed, so Windows SmartScreen asks before running it
the first time: choose **More info**, then **Run anyway**.

The app needs the Microsoft Visual C++ runtime, which most PCs already have. If Windows
reports that `VCRUNTIME140.dll` or `MSVCP140.dll` is missing, install it from
<https://aka.ms/vs/17/release/vc_redist.x64.exe>.

Uninstalling removes the program and leaves everything under "Where it keeps things".

## Updates

The app looks on GitHub for a new version shortly after it starts and every six hours, and tells
you when there is one. **Nothing is installed until you press the button**, in Settings, About.
It is on the sign-in screen as well, so a version that can't sign in can still be replaced. The
download must match the checksum GitHub publishes for it, or it isn't run.

Settings, About has the channel:

- **Stable** gets full releases only.
- **Beta** gets pre-releases as well, when they are newer. A copy first installed as a beta
  starts on Beta and stays there until you choose Stable.

Going back to Stable never goes down a version: you stay on the beta you have until a newer full
release is out. The portable `.exe` needs no installation; it tells you about a new version and
opens the download page.

## Where it keeps things

| What | Where |
| --- | --- |
| Settings, the queue, plays | `%APPDATA%\Nexus Music\config\v1` |
| Covers, pages, songs kept as they play | `%LOCALAPPDATA%\Nexus Music\cache\v1` |
| Downloads, exports, diagnostics | `%LOCALAPPDATA%\Nexus Music\data\v1` |
| Downloads or kept songs, in a folder you chose | `Nexus Music 1` inside that folder |
| The sign-in | Windows Credential Manager |

What lies beside a `v1` folder is 0.x's. [docs/FILES.md](docs/FILES.md) has every file: what it
holds, and what a power cut can cost it. Listening history, and what your devices share, are on
the Nexus server.

"Save diagnostics" under Settings, About writes a text file about the app and its set-up, with no
server address or account in it, to help work out what went wrong.

## Building

Everything builds inside one Docker image, including the Windows cross-compile, so the host
needs only Docker, and Node 18 or newer for `scripts/check` (and so for a release): it runs the
tests of the Jam page's one script, and installs nothing.

```sh
docker build -f docker/dev.Dockerfile -t nexus-music-dev docker   # once
scripts/package-windows     # Windows .exe and installer, into dist/ (--version 1.2.3: built as that version;
                            # --one-host: with playing on another device and Jams, as every release has)
scripts/check               # compile for Linux and print diagnostics
scripts/dx cargo test --workspace    # unit tests: the app's and the library's (core/)
scripts/release notes.md    # build a release as a draft on GitHub, which no app sees (bump Cargo.toml
                            # and push first; above every version published, betas too)
scripts/release --publish-draft=<version> --walked=<12 digits>  # publish that draft, once its files have been
                            # walked (the run that made it ends with this command, whole)
scripts/release --dry-run notes.md  # every check, the notes file's too; nothing built or published
scripts/release-beta 1.2.3 notes.md    # a pushed, gated branch as a pre-release for the Beta channel,
                                       # built as that version (no version commit; without the
                                       # number, Cargo.toml's, bumped and pushed first, as before)
                                       # (Both refuse 1.x without the owner's yes to that very version:
                                       # see the top of each.)
python3 -I scripts/test_release.py       # scripts/release run whole against stand-ins, never GitHub
python3 -I scripts/test_release_beta.py  # release-beta's checks against a stand-in for GitHub
                                         # (both run in the full gate's release step; the stand-in
                                         # is NEXUS_GITHUB_STANDIN's, else the phone line tree's)
python3 -I scripts/test_release_installer.py  # the installer read as text: the new program goes in whole
                                              # (in the gate's release step too)
scripts/dx cargo test --manifest-path relay/Cargo.toml    # the jam relay's tests
```

Every push to GitHub is compiled and tested there as well (`.github/workflows/check.yml`).
The Rust version is fixed in `docker/dev.Dockerfile` and in that workflow, so a release is
built with the same compiler as the one before unless it's raised on purpose.

`scripts/dx <command>` runs any command inside the image as your user.

The repository is a Cargo workspace of two packages: the app, at the top, and the library
it is built on, in `core/` (see "How the code is organised"). The library is compiled into
the app's one `.exe`; it isn't a separate file. `cargo build` and `cargo test` at the top
cover both, and `scripts/dx cargo test -p nexus-core` runs the library's tests alone. The
jam relay in `relay/` is not part of the workspace: it has its own lock file and is built
into its own image.

### Reading the gate verdict

Only `verdict=` decides the gate, and `step.*` describes the ordinary tests alone.
Admission retires the earlier PASS for that commit and mode, so avoid starting another gate on the release tip just before `release-beta`.

The first line of `scripts/gate` or `scripts/gate --wait` is the final verdict.
A positive `uncaught.count` fails the gate even if the test runner reports success.
Missing or incomplete observations also block a pass. The ordinary result stays
private until the supervisor has checked the evidence. A full receipt with
`verdict=FAIL` blocks release, including paths that otherwise run their own checks.

For emergency warning-only operation, commit `warn_uncaught=1` in `scripts/gate`
and gate that commit. Restore `0` and gate again to resume enforcement. A queued
gate retains the script copied at request time. With a matching digest, a PASS
with a positive count and `uncaught.policy=warn` identifies the exception on
these gates. Older advisory gates also recorded `warn`. Check the receipt's
`gate` script hash for provenance. The normal policy is `fail`.

See `uncaught.txt` for the first 64 groups and `uncaught.tsv` for every event.
Libtest normally hides captured output of passing tests,
including a dropped worker's panic. A visible panic can also have been caught.
The logs cannot establish whether a worker was joined.

The counts are in `<receipt>.uncaught` beside the Windows receipt. Use that
sibling only if `uncaught.receipt_sha256` equals the SHA-256 of the exact receipt
bytes (`sha256sum < "$receipt"`). A repeat run can replace the receipt.
**Missing evidence means unknown, never clean.** Treat a stale digest the same
way. If `uncaught.incomplete` is present, the counts may be partial, for example
after an overlong line or interleaved panic banners. If observation failed,
`uncaught.observer_exit` gives its numeric status when available. A zero exit
can still mean the supervisor rejected the output.

### Running it on Linux for development

The Linux build is for development and testing only. Slint's embedded
[MCP server](https://docs.slint.dev/latest/docs/slint/guide/tooling/ai-coding-assistants/)
lets a script or coding agent inspect the window, click and take screenshots, with no display:

```sh
scripts/dx bash -c 'SLINT_EMIT_DEBUG_INFO=1 cargo build --features slint/mcp'
DX_DOCKER_ARGS="-e SLINT_MCP_PORT=9315 -e SLINT_BACKEND=headless-skia -e NEXUS_MUSIC_HOME=/work/target/test-home" \
  scripts/dx target/debug/nexus-music
```

- `NEXUS_MUSIC_HOME` puts settings and caches in a folder of your choosing.
- `NEXUS_TRACE=1` prints how long each track took to open and to produce its first audio.
- `NEXUS_AUDIO_DUMP=<file>` (only when no sound card is present) records what would have
  been played as raw 32-bit float stereo at 48 kHz, so output can be checked numerically.

## What keeps it quick

Most waiting in a streaming client is connection setup and round trips, so the app is built
to avoid both:

- One HTTP agent serves API calls, artwork and audio, with connections kept open for minutes
  and warmed up at sign-in. Name lookups are cached, and when a name resolves to several
  addresses the one that answers first is used.
- A page is drawn from a single request; extras such as an artist's biography follow.
  Independent requests run in parallel.
- Clicking something draws its header at once from what the clicked item already shows.
- Every page is cached in memory and on disk. A cached page appears immediately and is
  checked against the server in the background. Resting the pointer on an album, artist or
  playlist fetches its page before the click.
- Each cover is requested from the server at one size; thumbnails are cut from it locally.
- FLAC and MP3 tracks start from a single request.

And the thread that draws the window is kept free of anything slow:

- Files are written by a thread of their own. The queue (which can be thousands of songs) is
  written only when it changes; where playback has got to is a few numbers kept beside it.
- Each play adds one line to the play log; the log is never rewritten.
- Searching the library as you type has its own thread and skips any search that more typing
  has already replaced.
- A long playlist's stored copy is read back away from the window's thread.
- One song's rows are found by a lookup, not by going through the list on screen.

Settings shows how long connecting to your server takes compared with a request on an open
connection.

## How the code is organised

| Path | What's there |
| --- | --- |
| `core/` | The library (`nexus-core`): what every app on an account has to do identically, shared with the Android app and the Nexus server. No window, files, threads or connections of its own. See below. |
| `server/` | The Nexus server, with its own `Cargo.toml`, image and [README](server/README.md). |
| `ui/` | The interface, in Slint. `types.slint` is the contract with the Rust side. |
| `src/nexus/` | This app's side of the Nexus server: signing in, its calls, its live line, and the secrets in Credential Manager. |
| `src/subsonic.rs` | Client for the Subsonic API that Aurral serves at `/rest`. |
| `src/audio/` | Playback engine: download buffer, decoding, resampling, output device. `exclusive.rs` is exclusive mode (WASAPI). |
| `src/controller.rs`, `src/controller/` | Navigation and the page on screen. |
| `src/pages.rs` | Turns server responses into page content (runs on worker threads). |
| `src/playback.rs` | Queue, transport, play reporting. |
| `src/actions.rs`, `src/playlists.rs` | Context menus, likes and playlist edits; a change described so it can be applied to the server's copy; CSV export. |
| `src/mixes.rs`, `src/import.rs` | "Made for you"; bringing playlists over from Spotify. |
| `src/asks.rs` | Requests, asked of the Nexus server: the calls, this PC's copy of the library, and the file an account's requests are kept in. The rules are `core/src/nexus/asks.rs`. |
| `src/requests.rs` | Who may ask for music, and whether it can be asked for now. |
| `src/link.rs`, `src/jam.rs` | Playing on another device; hosting a Jam. |
| `src/sync/` | What a person's devices share, through the Nexus server. |
| `src/journal.rs`, `src/listening.rs` | Listening as it happens, on its way to the server; "Your stats". |
| `src/config.rs` | Settings, where every file goes, and how one is written whole (`write_whole`). |
| `src/covers.rs`, `src/lyrics.rs`, `src/songcache.rs` | Covers, lyrics and played songs, kept on this PC. |
| `src/downloads.rs`, `src/offline.rs` | Songs saved for offline listening; offline mode, and changes held until the server is reachable. |
| `src/saver.rs` | Writes files in the background, newest version only. |
| `src/update.rs` | Finds, downloads and verifies new releases. What it may ask and offer is `core/src/update.rs`. |
| `src/instance.rs`, `src/frame.rs`, `src/taskbar.rs`, `src/media.rs` | One running copy at a time; the app's own title bar; taskbar buttons; media keys. |
| `installer/` | NSIS script for the Windows installer. |
| `walks/` | The walk kit: the real program driven against test servers. |
| `relay/` | The jam relay of 0.x. 1.x doesn't use it. |

### The library, `core/`

A rule that lives in `core/` is written once and gives every app the same answer. The modules in
`src/` keep what is the Windows app's own: the window, the files, the connections.

| Path | What's there |
| --- | --- |
| `core/src/nexus/` | What the apps and the Nexus server say to each other, and the rules each side applies: accounts, the queue, shared settings, listening events, music requests, the live line, Jams. |
| `core/src/nexus/asks.rs` | Asking for music that isn't in the library: what an app asks of the Nexus server and what it answers, what a request's state is, whether it may be taken back or tried again, and what has arrived. The server asks Aurral; an app never does. |
| `core/src/holdings.rs` | What the library holds, as an app's own copy of it is asked: albums, songs and artists by their names. |
| `core/src/link/` | One person's devices finding and steering each other. |
| `core/src/step.rs`, `sync.rs`, `notes.rs` | A choice changed on a device, kept until it is sent and shown meanwhile; a list's shuffle and sort as devices share it; when a song's place in a playlist gets a date. |
| `core/src/handover.rs`, `time.rs` | How much of the queue is saved, how long one is offered, and the mark of one handed on; the times a server sends, and how far a device's clock may be from the server's. |
| `core/src/model.rs`, `ids.rs`, `library.rs` | What the music server's answers are read into; what its ids look like; whether the library has changed. |
| `core/src/text.rs`, `search.rs` | Comparing names, and how well what was typed matches one. |
| `core/src/playlists.rs`, `own_lists.rs`, `likes.rs` | Changes to playlists and likes, described so they still mean the same if the server's copy has changed. |
| `core/src/queue.rs`, `ways.rs`, `levelling.rs` | The queue when its list changes; every way into the player; evening out volume. |
| `core/src/crossfade.rs` | Whether two songs blend, for how long, and how they are joined. For the phone; Windows has its own rule in `src/audio/engine.rs`. |
| `core/src/origin.rs`, `redirect.rs` | Which addresses a signed request may go to. |
| `core/src/update.rs` | Which release to offer, which file to install, and when to look again. |

Something moves into `core/` when it is free of the window, files and threads, and is moved
as it is written, tests with it.

## Licences of bundled work

- Slint is used under its royalty-free desktop licence, which asks for the attribution shown
  in Settings.
- Fonts: Bricolage Grotesque and Hanken Grotesk, SIL Open Font License (`ui/fonts/`).
- Icons: Lucide, ISC License (`ui/icons/`).
