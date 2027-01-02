# The Nexus server

The Nexus server runs alongside Aurral, which holds the music and fetches what is asked for.
It signs people into the Nexus Music apps, gives each device a music login, keeps listening
history and Diagnostics, and sends people's music requests to Aurral.

This is the 1.x server, for Aurral 3.5.2. **It starts with new, empty folders.** The folders of a
0.x server, which was for Navidrome and Lidarr, are not read, converted or changed: started on one,
it says so and stops. Keep those folders for the 0.x server.

On Unraid, give the Nexus container a network it shares with Nginx Proxy Manager. In
Nginx Proxy Manager, give it its own HTTPS name and use the proxy configuration below to
forward to port 8080. Leave that port unpublished on Unraid. Set these values on the
Nexus container:

- `NEXUS_PROXY` is Nginx Proxy Manager's container name or fixed IP on the shared network.
- `NEXUS_PUBLIC_ORIGIN` is the HTTPS address people use, such as `https://nexus.example.org`.
- `NEXUS_MUSIC_SERVER` is the music server's address from the Nexus container, such as
  `http://aurral:3001`.
- Mount two separate persistent folders on Unraid at `/data` (`NEXUS_DATA`) and `/state`
  (`NEXUS_STATE`). The data folder holds the database and its copies. The state folder
  holds the server's identity and keys and stays separate when you restore the database.

**Before the first start, make both folders and give them to user 65532**, which the server runs as.
Docker and Unraid make folders for another user, and the server then stops and says so. Keep them on one disk or
pool (`/mnt/cache/…` or `/mnt/disk1/…`), not under `/mnt/user/…`. In Unraid's terminal, with your own
folders' names:

    mkdir -p /mnt/cache/appdata/nexus/data /mnt/cache/appdata/nexus/state
    chown -R 65532:65532 /mnt/cache/appdata/nexus/data /mnt/cache/appdata/nexus/state

**Open the admin page at exactly the address in `NEXUS_PUBLIC_ORIGIN`.** Opened under any other name,
it can't set the server up or sign anybody in, and says so. (The page can have an address of its own
instead: [The admin page at an address of its own](#the-admin-page-at-an-address-of-its-own).)

**Aurral needs its own HTTPS name too, and two of its paths open to everybody** (those two can be at the Nexus
server's name instead, [under conditions](#setting-it-up-beside-the-proxy)): `/rest/`, where the
apps play music with each person's own Aurral sign-in, and `/api/image-proxy/`, the pictures, which
Aurral gives to anybody. If a sign-in page such as Authentik stands in front of Aurral, everything else
stays behind it. The steps are under [Aurral's host in the proxy](#aurrals-host-in-the-proxy). Aurral
must also allow signing in with a password: this server signs in to it that way.

On the first start, find the one-time setup code in the Nexus server's container log. Open
`https://nexus.example.org/nexus/admin/` using your own HTTPS name and use the code under
**Set up this server for the first time** to create the first admin. The code lasts 15 minutes.

Where this file or the code says "design" and a number, it means a section of a design paper that is
not in this repository.

## Building and testing

A program of its own, outside the app's Cargo workspace:

    cargo test --manifest-path server/Cargo.toml
    docker build -f server/Dockerfile -t nexus-music-server .

`tests/e6.rs` is the design's experiment E6, over real sockets on loopback. Every bound it
holds the backend to is a number in `src/bounds.rs`. `tests/x2.rs` is X2 (the data and the
store kept apart, cut, put back and lost); `tests/signin.rs` signs a person in end to end
against the program itself; `tests/program.rs` is the program's settings, log and health.

`rehearse-fresh-start.py <0.x image> <1.x image>` is the rehearsal before a server is changed
from 0.x to 1.x. It has a real 0.x server make folders with made-up people and plays, and shows
that the 1.x server refuses them and leaves every byte as it was, that the 0.x server still has
everything afterwards, and that the 1.x server starts on two empty folders. It needs Docker, takes
about 20 seconds, and touches only what it makes itself.

## Settings

| Setting | |
|---|---|
| `NEXUS_MUSIC_SERVER` | The music server as the container reaches it, for example `http://aurral:3001` (plain HTTP is fine: it is inside the container's network). **Must be given, and only here**: never set from the page. **Every login typed in is checked here and nowhere else**; a login checked at another value of this is "cannot be used now" until it is typed again. |
| `NEXUS_DATA_BUDGET` | How large the data may grow before new events wait (the log says so when it happens): bytes, or a whole number of MB, GB or TB (`4GB`), at least 1 MB. 4 GB unless given. |
| `SSL_CERT_FILE` | Optional, and only if `NEXUS_MUSIC_SERVER` is HTTPS: a file of the certificates the backend trusts for it, in place of the container's own. |
| `NEXUS_PROXY` | Who the proxy is: the one IP address it connects to this container from, for example `172.18.0.2`, or the name of the proxy's container on a network the two share, for example `Nginx-Proxy-Manager-Official` (see below). **Must be given.** Nothing else is answered. |
| `NEXUS_DATA` | The data folder: `nexus.db`, its nightly copies in `copies/` and the optional rebuildable lyric index. `/data` unless given. On a disk of the machine's own, not a network folder. |
| `NEXUS_STATE` | The folder of the store kept apart: the backend's id (`backend-id`), its restore number, its keys, and what must never go backwards when the data does (`kept`). `/state` unless given. Not the data folder, inside it or around it, through a link or a mount either. **Never copied or put back with the data.** |
| `NEXUS_LISTEN` | `0.0.0.0:8080` unless given. Not port 0. The health check asks on this machine's loopback, so listen on every address or on loopback. |
| `NEXUS_JAMS` | `on` or `off`; **off unless given**. Jams (`docs/JAMS.md`): friends at home add songs from a page the backend serves at `/jam/`, with no login. On needs linking on and `NEXUS_PUBLIC_ORIGIN`, or the backend does not start. Off, the backend says and answers nothing of them. On, each Jam leaves a history in the data unless its host has switched that off (`docs/JAMS.md`, "The history"). |
| `NEXUS_JAMS_APP` | `on` or `off`; **off unless given**. On, the guests' page offers an Android phone to open the link in the Nexus Music app ("Open in Nexus Music", `docs/JAMS.md`). To be switched on only once an app is out that can join a Jam. It needs nothing else, and does nothing while Jams are off. |
| `NEXUS_PUBLIC_ORIGIN` | The backend's own HTTPS name, which nothing else shares but the music's two paths (below), as a browser has it: `https://` and the name, and `:port` only if it is not 443, nothing after it, for example `https://nexus.example.org`. The admin's page's sign-in and set-up are taken only from it, unless `NEXUS_ADMIN_ORIGIN` is given. Unset, they are refused, and the log says so once at the start. |
| `NEXUS_ADMIN_ORIGIN` | Optional: an address of the admin page's own, in the same form, for example `https://admin.example.org` ([below](#the-admin-page-at-an-address-of-its-own)). Given, a browser can sign in and administer there and no longer at `NEXUS_PUBLIC_ORIGIN`, which stays the apps' address, that of Jams' links, and the one a new server is set up at. Needs `NEXUS_PUBLIC_ORIGIN`, and must differ from it, or the backend does not start. Nothing is stored: taken out again, everything is as before. |

A setting that is wrong or missing is said by name as it starts, and it stops.

## Optional lyric search

**Enable this only when everyone who can play music has access to the same library.**
The service shares an index across listeners. It cannot enforce different library permissions
for different people.

Use a dedicated non-admin Aurral account limited to the shared library. Nexus only
reads its own user record, scan status, song lists, lyrics and the headers of M4A files. A non-admin login can still
make personal changes in Aurral, so keep the credential private. The separate Aurral
admin sign-in on the page has no part in indexing.

The server gets that account's name and password from one file. **[reader-step.sh](reader-step.sh)
writes it from what you type.**

1. In Aurral, make a user for this alone, who is not an admin.
2. Copy `reader-step.sh` from this folder into a share you can open from your computer, for example into
   `appdata/nexus`. In Unraid, open the terminal (the `>_` at the top right) and type:

       bash /mnt/user/appdata/nexus/reader-step.sh

3. Type its answers one at a time: Aurral's address as it is in `NEXUS_MUSIC_SERVER`; the user name; the
   password, twice, which isn't shown as you type; and the folder for the file. Take the folder that your
   data and state folders are in, for example `/mnt/cache/appdata/nexus`. It ends with **Written:** and
   the file's path.
4. In Unraid, under **Docker**, click the Nexus container and choose **Edit**. At the bottom, **Add another
   Path, Port, Variable, Label or Device**. **Config Type** is **Path**, **Container Path** is
   `/run/secrets/nexus-lyrics-reader`, **Host Path** is the file's path from step 3, and **Access Mode** is
   **Read Only**. Then **Add** and **Apply**, which starts the server again.
5. On the admin page, look at **Aurral**, **Lyric search**. **Reading lyrics…** is right, and later **Up to
   date.** Anything else says there what to look at.

Nothing private is in `reader-step.sh` itself: keep it or delete it. For a new password, do step 3 again and
restart the container.

**By hand** it is this file, with your own values, and then its owner and mode:

    {"internal":"http://aurral:3001","name":"lyric-reader","password":"the password"}

    chown 65532:65532 /mnt/cache/appdata/nexus/nexus-lyrics-reader
    chmod 0400 /mnt/cache/appdata/nexus/nexus-lyrics-reader

Mount one private JSON file read-only at `/run/secrets/nexus-lyrics-reader`. Give only the
container user (65532) read access, mode 0400. Use three string fields, `internal` matching
the configured `NEXUS_MUSIC_SERVER` exactly without a trailing slash, `name` for the reader's
user name and `password` for its password. Keep the file outside the data and state folders.
Write the file first, then add the mount: where the file is missing, Docker makes a folder of that name.
Restart after replacing or removing it. Without the file the worker stays off. A bad file
leaves the rest of the service running, and the log says at the start what is wrong with it, without
anything that is in it. The admin page under **Aurral → Lyric search**
shows progress, errors and the last full library check. **Rebuild index** asks for confirmation
before scheduling another pass. Existing results stay available while each song's search
entries are replaced, even for unchanged lyrics. A change to the cache format or word
folding starts with an empty index and refills it at the usual rate.

Allow about 45 minutes for 10,000 songs. The worker starts at most four calls per second
and checks for library changes about every five minutes. It pauses from 02:00 to 04:15
Brisbane time. It looks for missing lyrics of a song that is new after 05:15 and after 09:15 for two
days, and then once a week after 05:15. **Rebuild index** looks for all of them at once.
A newly added sidecar may first need Aurral's normal scan. A changed file can be picked
up without a change to the song itself, so the worker revisits existing lyrics over 60 days.

**Where the words come from is up to Aurral.** It looks for a `.lrc` beside the file, then inside
the file. Without either, **Aurral asks lrclib.net**, a public lyrics site, with the song's artist,
title, album and length. So filling this index makes Aurral ask that site for each such song, and
again about once a week for those that still have none. A song on several albums is asked for under
its first album, and only if that gives no words under up to four others, each a question of its
own to that site. `.txt` files are not read.

**The same login also reads what sound each file holds**, for the apps' format line and song
details: kHz, bit depth, and whether an M4A is Apple Lossless. Without it the apps show none of
those. Nexus takes them from Aurral's own list of its songs. For M4A files, where that list is
not reliable, it reads the first few kilobytes of the file through Aurral, once for each file.
It asks Aurral once a second, so that it and the lyrics together stay within what Aurral lets
one login ask. The first time, 10,000 FLAC and MP3 songs take about two minutes and 10,000 M4A
about six hours. New songs follow within about five minutes, and once a day the whole list is
read again. The facts are in
`song-quality.db` beside `nexus.db`. It can be left out of backups. A damaged one is set aside
as `song-quality.db.damaged` and made again without anybody's help. The page shows progress
under the lyric search. Apps ask with `POST /nexus/api/song-quality` where `hello` has
`song_quality`.

**Recommended songs.** Under a playlist of their own a person sees ten songs. Aurral would give
others each time it is asked, so Nexus keeps them in `recommended.db` beside `nexus.db`: for each
playlist somebody opened the ten songs, up to 30 spare ones, a number for each song the playlist had
(to tell how much of it has changed) and when that was. Nothing about what anybody played is in it.
Each person's playlists are asked about with their own Aurral login, and those of others are
refused. Leave the file out of backups. Nobody has to do anything about it:

- Missing, or damaged (it is then deleted, as it has rows of people in it): the server starts as
  ever, no playlist has a set yet, and each gets a new one when it is next opened.
- Newer than `nexus.db`, after a copy was put back: each set is held against the playlist as it is
  at the next opening. It stays if little changed, and is replaced if a third did or it is a week
  old. Rows of accounts there are not go at the start and every ten minutes, and rows of playlists
  there are not when their owner next opens one.
- With another version of Nexus: one from before this leaves it alone. One that keeps other
  things in it begins it anew.

**Whose a playlist is.** Where somebody else's playlist is shared with a person, Aurral gives the
apps the name its owner signs in to Aurral with. With `POST /nexus/api/playlist-owners`, where
`hello` has `playlist_owners`, an app gets the name that the owner's account has here instead: the
one given on the admin page, or, for an admin made by `set-up` with no name or by `recover`, the
first half of their email. Nexus asks Aurral for the list of playlists with the login of the person
who asks, and names nobody else than the owners in it. It gives no account number and no list of
everybody, keeps nothing of it and logs nothing of it. An owner has no name there if their Aurral
login is not one that is in use here, or is two people's. A proxy in front of the server that lets
only certain paths through needs this one before a server that has the word: if it refuses it, the
apps take the server to be out of reach for a while.

Exclude `lyric-search.db` and its SQLite companions from backups. They live beside
`nexus.db` and contain song IDs, lyric text, search postings and refresh state. The files
can be recreated. Removing the reader mount stops lookups but leaves the cache on disk.

**Recovering a damaged lyric index**

1. Stop the Nexus server. Leave Aurral, `nexus.db`, its copies and the state folder alone.
2. Make a private folder outside the data and state folders. Move `lyric-search.db` from
   `NEXUS_DATA` into it along with any `lyric-search.db-wal`, `lyric-search.db-shm` and
   `lyric-search.db-journal` files. Keep them together. They contain library data.
3. Check free space and that the Nexus service user can write to `NEXUS_DATA`. Restart
   Nexus with the reader file mounted. Under **Aurral → Lyric search**, refresh the
   status and check the count rises and then reaches **Up to date**. Allow for the pause
   and the usual fill time. **Rebuild index** is for a readable cache only.

The optional `lyrics_search` capability is independent of device linking and Requests.
Only a signed-in app session with a current music login can ask `POST /nexus/api/lyrics-search`.
The body carries the usual request head and search words. Fewer than two folded words or
three alphanumeric characters gives no lyric results. Longer lines use the first twelve
folded words within the 200-character request limit. The response holds up to 20 ranked
song IDs with optional matching lines. This route adds no search history or query logging.

## Requests

People ask for a song or an album in the apps, and Aurral looks for it. Requests need two things:

1. **The Aurral admin sign-in**, typed once on the admin page under **Aurral**. It is sealed in the
   store kept apart. Without it nobody can ask for music, and the page says so under **Requests**.
2. **The May request switch** of each person, under **Requests**. It starts on. Switching it off also
   stops what they asked for and hasn't been sent to Aurral yet.

A person asks with their own Aurral account: Nexus makes that login for the one call and does not
keep it. If their account in Aurral may not ask, the request says so. They cancel and retry with it
too. The admin sign-in is used only to see how the requests stand, to stop, retry or decide about a
download that Aurral has in another person's name, to fetch a file that waits for a check, to stop
Aurral looking for an album, and for what you do on the admin page. How the requests stand is one look that serves everybody: every
10 seconds while somebody has Requests open, every minute while anything is unfinished, and
otherwise not at all.

Nexus keeps its own list of what was asked for. **Something is "In the library" only when Aurral's
library has it**, not when a download has ended. An album Aurral has no details for yet is asked for
again after 1, 5 and 30 minutes, and then has failed: nobody looks for that one until somebody
tries again. A person can have 500 unfinished requests, and
everybody together 2,000. A finished one stays on the list for 30 days.

A song that could not be had, or an album that is only partly here, isn't finished: Aurral looks
again about once a day. Nexus asks about those once an hour, and they stay on the list until they
are here or taken off (the newest 500 of each person). Taking one off ends Aurral's own search too,
unless somebody else still waits for it.

The admin page's **What has been asked for** shows everybody's requests with who asked, and can
cancel one, try it again, or decide about a file that waits for a check. Aurral does one job for two people who ask for the same thing, so
cancelling one person's request leaves the job alone while somebody else still waits for it.

When Aurral finds a file and isn't sure it is the right song, the request says **Needs a check**. The
person who asked can listen to it, keep it, or have Aurral look for another; if nobody does within
three days, Aurral looks for another by itself. The file passes through Nexus and is not kept there.
It is fetched with a ticket that is good for that one file and for 15 minutes, and travels in a
header (`X-Nexus-Sound`), never in an address.
The admin page can keep such a file or have another looked for, but does not play it: hear it on
Aurral's own page.

Under **Aurral** the admin page says whether Aurral takes FLAC only or MP3 and AAC too, and whether
YouTube is on. Nexus reads only those two of Aurral's settings, when the page is opened, and changes
none.

Suggested artists, and what an artist's page has beside the albums, come from Aurral. **30 seconds
of a song** come from Apple: Nexus gives the app the address, and the app fetches it from there
itself, without any sign-in.

Aurral's own error texts are not shown or written to the log, as they can name files and addresses.

## The owner's commands

Each is run in the container **while the backend is stopped** (it refuses while the backend
serves: one program has the folders at a time), with the same settings, for example
`docker run --rm --env-file nexus.env -v …:/data -v …:/state nexus-music-server set-up you@example.org`.

| Command | |
|---|---|
| `nexus-music-server health` | The container's own check: `hello` answers with the id kept, the writing thread is still running, and the store kept apart and the data each open and are this backend's. If the container becomes unhealthy while still running, check the server log: saving may have stopped after a fault, in which case a restart is needed. |
| `nexus-music-server set-up <email> [<name>]` | Sets the backend up and makes its first admin, **without printing anything to the log**: a one-time code is said on this command's own terminal, once. Sign in with it from the app, choosing a password there. Refused once set up. |
| `nexus-music-server recover <email>` | A one-time code for the account with that email, the owner's own included, with no sign-in: every session of it ends, its password stops working until the code is used, and it is an admin's and switched on. With no account by that email (the data was emptied, the last admin deleted) an admin's is made. |
| `nexus-music-server put-back [<copy>]` | Puts a copy of the data back (with nothing after it, lists the nightly copies). Every session ends; what the store says was taken away since is taken away again. A copy of an older form is brought forward to this server's. If it says that listening data is held, see "Updating, and going back". |
| `nexus-music-server take-as-is` | Takes the data as it is when the store kept apart is lost or does not belong with it. Every session ends, and every account then waits for a new one-time code (`recover`). If the store was lost, see also steps 4 and 5 below. **Check the machine's clock first** (`date`): accounts, devices and sessions made from then on are numbered by the time, so that no number is given twice. If the clock is earlier than the data's last write, the command says so and goes on. |

**When the whole machine was put back from a backup**, data folder and state folder together, nothing
on it can show that: the two agree, and the server would serve as if nothing had happened, and give
new people the numbers of accounts made after the backup. So, before it serves:

1. Stop the backend, if it started by itself. Check the machine's clock (`date`).
2. In the state folder, move `kept` away: `mv kept ../kept-from-the-backup`. Leave `backend-id`.
3. Run `take-as-is`, then `recover <email>` for the admin, and start the backend. If `take-as-is` says
   that the data is damaged or can't be read, the backup was made while the server was writing. Then,
   in the data folder, move `nexus.db`, `nexus.db-wal` and `nexus.db-shm` away, copy the newest
   `copies/nightly-….db` to `nexus.db` (`cp -p`), and run it again. What came after that copy is lost.
4. On the admin's page, type the Aurral admin sign-in again, and your own Aurral sign-in. Every other
   person needs a one-time code from the page, and their Aurral sign-in once more. If this server made
   their Aurral account, nobody knows its password: set a new password for that user in Aurral, then
   choose "Use their Aurral account" on the page and type it. (For your own account the page says "my"
   in place of "their".)
5. **May request** is on again for everybody: switch it off where it was off. Accounts made after the
   backup are gone; make them again. Accounts deleted or switched off after it are back: delete them or
   switch them off again, and make no code for them.

Once all is well, delete `kept-from-the-backup`: it holds the server's keys.

**If the data is damaged**, the log says so at the start and the server stops. The state folder is
whole, so this is not for `take-as-is`:

1. Stop the backend.
2. In the data folder, make a folder `damaged` and move `nexus.db`, `nexus.db-wal` and `nexus.db-shm`
   into it, those that are there.
3. Run `put-back`. It lists the nightly copies, the newest last. Run `put-back <copy>` with that one.
4. Start the backend. Everybody signs in again. What came after that copy is lost here; the apps send
   again the plays they still hold.

Once all is well, delete `damaged`.

**If the state folder is said to be missing**, change nothing yet: a disk that is not there looks the
same. Check that the folder is mounted and the disk is there, then read on under `take-as-is` above.

**When Aurral was put back from a backup**, this server can't see it: people still stand as "Ready to
listen" though Aurral may no longer take their sign-in. On the admin page:

1. If **Aurral** says that the admin sign-in is refused, type it again.
2. For each person who can't play and whose Aurral account this server made, choose **Give them a new
   Aurral password**.
3. If that is refused, Aurral no longer has that user. Make one in Aurral with a password, then choose
   **Use their Aurral account** on the person's row and type it.
4. For a person with an Aurral account of their own, type its present password with **Update their
   Aurral sign-in**.

**Setting up with the log.** While the backend is not set up, each start writes a set-up code
to its log, good for fifteen minutes and once; a restart makes a new one. **Whoever can read
that log can read it while it lives.** If your logs are collected anywhere, use `set-up`
instead. Once the backend is set up, no code is written.

## Updating, and going back

**An update that changes the data's form** (its log says so) first makes a checked copy of the whole
data in `copies/`, then changes the form in one step: all of it, or nothing.

- **It needs twice the size of `nexus.db` free** on the data folder's disk. The copy made first takes
  one; the next night's copy takes the other, as it is made before anything is cleared away. With room
  for the first alone the update works, and then no nightly copy does: and since the copy made
  first is cleared away only by a nightly copy that succeeds, it stays so until there is room.
- If there is no room for the copy, or for the change after it, the start stops, says how many MB it
  needs, and nothing has changed. **Stop the container then**: one that is started again by itself
  makes another copy each time.
- The copy is `copies/before-form-<new>-<old>-<time>.db`. The first nightly copy that succeeds once it
  is seven days old removes it. To keep it longer, copy it off the server.

**Going back to the older server.** The older one does not read the newer form: started on it, it says
so and changes nothing. No command puts the old form back (`put-back` of the newer server brings a copy
forward to its own form, and that of the older one refuses the newer data), so it is done by hand. **All
that changed since the update is lost**: requests, queues and shared lists, accounts made and people
signed in, settings, Jams and their histories, and the plays, but for those that a device still has and
sends again by itself.

1. Stop the backend: `docker stop <its container>`. It prints the container's name.
2. In the data folder, `ls -l . copies`. There must be a `copies/before-form-…` file about as large as
   `nexus.db`. With more than one, the one with the highest last number is the newest. With none, stop
   here: start the newer server again.
3. `mkdir set-aside` and `mv nexus.db set-aside/`. Then the same for `nexus.db-wal` and
   `nexus.db-shm`, if they are there. **They must not stay**: beside the older file they would damage
   it. (`mv` says "No such file" of one that is not there, and that is as it should be.)
4. `cp -p copies/before-form-<…>.db nexus.db`. It prints nothing.
5. `ls -l .`: `nexus.db` is there again, with the same owner as the copy has, and neither `-wal` nor
   `-shm` beside it. Touch nothing in the state folder.
6. Start the **older** server's image on the same two folders, and read its log. It says: "The data was
   found to be older than the store kept apart (its last step was at … ms), or was put back. It now has
   restore number …; every session of every account was ended (… accounts), and what the store says
   was taken away since was taken away again; … accounts' listening data is held until each person
   answers." Then it serves.
7. Every person signs in again, in every app, with the email and password they had at the update.
   Someone whose account was made after it has no account now: make it again.
8. If the log's line says that listening data is held for anybody, see below.
9. Once all is well, delete `set-aside`. Until then it is the one place that has what came after the
   update.

**When listening data is held.** After a copy is put back, by these steps or by `put-back`, the copy may
have the listening history of a person who **deleted their listening data after it was made**. The
server does not give it back by itself, and does not delete it either: it holds it. How many accounts
that is stands in the log's line above, and in what `put-back` prints: "… accounts' listening data is
held until each person answers". (0 is the usual number, and then there is nothing to do.) For each of
those people, and nobody else, **new plays wait on their device and their history can't be read**, though
music plays as ever. **That person is the only one who can answer**: no admin can, and no command of this
server does it for them.

- **The Windows app made with this server, or a later one**, asks them once they have signed in again:
  "Your server was put back to an older copy, which has listening history you had deleted. Keep it, or
  delete it again?" With "Later" it asks again at its next start, and "Your stats" leads to the question
  meanwhile. "Delete it again" wants their Nexus password. What they played since goes into their history
  after either answer.
- **An older app has no such question, and cannot delete the history again either**: its "Delete
  history…" reads the history first, which is refused, and says that the server couldn't complete it.
  The person needs the newer Windows app once; the answer is for the account, so it then holds for
  every device they have.

## Setting it up beside the proxy

**The backend has an HTTPS name of its own**, for example `nexus.example.org`, and nothing
else is served at that name, but for the two paths of the music below: not the music server's web
page, not any other service. That name is what a person types into the app (design 7.1), and it is
`NEXUS_PUBLIC_ORIGIN` (`https://nexus.example.org`). **Never put the music server's own web app at
that name**, nor the backend at the web app's: a browser treats one name and port as one site, so a
page served there by anything else could act in the admin's page as the admin. The backend checks
that the admin page's calls come from `NEXUS_PUBLIC_ORIGIN` (or `NEXUS_ADMIN_ORIGIN`); that check
protects nothing if a page of another service shares it.

**The one exception: the music's two paths may share the name**, so that the apps need one name for
everything. All of this must then hold:

- **Only `/rest/` and `/api/image-proxy/` lead to the music server.** Anything else under `/api/` is
  refused, at home too. Aurral's own web page keeps a name of its own.
- **The address is judged as it was sent, too.** nginx chooses a `location` by the address it has tidied, but
  passes on the one that came: `/api/settings/../../rest/ping` gets in as `/rest/` and reaches Aurral as it was
  written. So the address as it came (`$request_uri`) must match one of these, and its query must have no `p`
  and no `apiKey` (our apps send neither); anything else is a 403:

      ^/rest/[A-Za-z0-9]+(\?.*)?$
      ^/api/image-proxy/[a-f0-9]{64}(\.[a-z0-9]+)?(\?.*)?$

- **Nothing they answer can run as a page.** The proxy adds
  `add_header Content-Security-Policy "sandbox; default-src 'none'" always;` in both, and repeats the
  HSTS line there. Aurral's content types and its `X-Content-Type-Options: nosniff` are passed on as
  they came.
- **The music server gets no cookie and sets none at this name:** `proxy_set_header Cookie "";` and
  `proxy_hide_header Set-Cookie;` in both.
- **Nor does it get an `Authorization`:** `proxy_set_header Authorization "";` in both. The apps send it none;
  their music login is in the address, or in the form of a `POST`.
- **These headers of its answers go back to the apps unchanged:** `Content-Type`, `Content-Length`,
  `Content-Range`, `Accept-Ranges`, `ETag`, `Last-Modified`, `Date`, `Location`, `Retry-After` and
  `Content-Encoding`. nginx passes all of them on by itself but `Date`, for which it writes its own:
  `proxy_pass_header Date;` in both keeps Aurral's. `gzip off;` there keeps it from changing the lengths.
- Otherwise the two keep the lines of [Aurral's host](#aurrals-host-in-the-proxy), not the backend's.

On the admin page the address the apps use is then this same name, with nothing after it. **With the
music at this name on another port** (`https://nexus.example.org:8443`) a browser keeps the two sites
apart by itself, but not their cookies: the line about cookies is needed there all the same.

These are what the backend relies on; none of them can it check for itself.

- **Its port is reachable from the proxy alone.** Do not publish the container's port on
  the machine; put the container on a network it shares with the proxy, and nothing else.
- **`NEXUS_PROXY` says who the proxy is, in one of two ways.** If the proxy has a fixed
  address on that network, give that address. Otherwise give the proxy container's name on
  that network (for example `Nginx-Proxy-Manager-Official`): the backend looks the name up
  when connections come (at most every few seconds) and answers only the address it gives
  now, so a proxy started again at a new address is followed; while the name gives nothing,
  no one is answered. This relies on only the proxy's container answering to that name on
  that network, so keep the network to containers you run.
- **The backend reaches the music server inside, at `NEXUS_MUSIC_SERVER`** (for example
  `http://aurral:3001` on a network it shares with the music server's container), and
  nowhere else. The address people use for the music server (its own HTTPS name on the proxy)
  is typed on the admin's page and only handed to devices: the backend needs no way out to it.
- **The rule sets `X-Nexus-Scheme` from `$scheme`, as below, and never to a fixed
  value.** The rule's line replaces whatever a caller sent under that name; without it, a
  caller's own header would reach the backend. `$scheme` is how the caller reached the
  proxy. Behind a CDN or tunnel it is only how that reached the proxy, so have the CDN or
  tunnel itself refuse plain HTTP, or send it on to HTTPS.

## The proxy's host (Nginx Proxy Manager)

A **new Proxy Host** for the backend's own name. Its whole path goes to the backend through
one `location /` written in the host's **Advanced** box; when that box has a `location /`, the
proxy leaves out the one it would make itself, so only these lines decide what reaches the
backend.

**Not as a Custom Location, and the container's name only in a variable.** Measured on Nginx
Proxy Manager 2.17.1: a custom location forwarded to a container's name is written so that
the name must be found when the proxy loads its configuration. While that container is
stopped, the proxy refuses every change to every host, and if the proxy starts then (a
reboot, say), it does not start at all, and no host it serves answers. Below, the name is in
a variable with a `resolver` line, so it is looked up for each request instead: a stopped
backend is then a 502 for this host and nothing more. **And nothing of the proxy's own
templates is named in the block** (no `$hsts_header`, no `include conf.d/include/...`): the
proxy renames them between versions, and a host naming one goes offline at its next
rewrite. The block writes its own HSTS header instead.

In Nginx Proxy Manager: **Hosts, Proxy Hosts, Add Proxy Host**.

1. On **Details**: **Domain Names** the backend's own name (`nexus.example.org`); **Scheme**
   `http`; **Forward Hostname / IP** the backend container's name (`nexus-server`) and
   **Forward Port** its port (`8080`), which the block below uses instead; **Cache Assets**
   off; **Block Common Exploits** off; **Websockets Support** off (the block passes one
   itself). **No Access List**: the backend has its own sign-in, and a list would refuse the
   apps (and no sign-in of another service in front of all of it, for the same reason;
   [below](#a-sign-in-wall-at-the-apps-own-address) is how one stands in front of the admin page alone).
2. On **SSL**: a certificate for that name; **Force SSL** on (plain HTTP is then only ever a
   redirect to HTTPS, and nothing reaches the backend by it); **HTTP/2 Support** as you like;
   **HSTS Enabled** off (the block writes its own, which a `location` with headers of its own
   needs).
3. On **Advanced**, exactly these lines, with the backend container's name in place of
   `nexus-server` and its port in place of `8080`:

       location / {
           resolver 127.0.0.11 valid=10s;
           set $nexus_up nexus-server;
           add_header Strict-Transport-Security "max-age=63072000; preload" always;
           proxy_set_header X-Nexus-Peer $realip_remote_addr;
           proxy_set_header X-Nexus-Scheme $scheme;
           proxy_set_header Cookie "";
           proxy_set_header Remote-User "";
           proxy_set_header Forwarded "";
           proxy_set_header True-Client-IP "";
           proxy_set_header CF-Connecting-IP "";
           proxy_set_header X-Real-IP "";
           proxy_set_header X-Forwarded-For "";
           proxy_set_header X-Forwarded-Proto "";
           proxy_set_header X-Forwarded-Scheme "";
           proxy_set_header X-Forwarded-Host "";
           proxy_set_header X-Forwarded-Port "";
           proxy_set_header X-Forwarded-Server "";
           proxy_set_header X-Forwarded-Ssl "";
           proxy_set_header X-Client-IP "";
           proxy_set_header X-Original-Forwarded-For "";
           proxy_set_header X-Cluster-Client-IP "";
           proxy_request_buffering on;
           proxy_intercept_errors off;
           proxy_cache off;
           proxy_no_cache 1;
           proxy_cache_bypass 1;
           access_log off;
           error_log /dev/null crit;
           client_max_body_size 1m;
           client_body_buffer_size 1m;
           client_body_in_file_only off;
           proxy_http_version 1.1;
           proxy_set_header Upgrade $http_upgrade;
           proxy_set_header Connection $http_connection;
           proxy_pass http://$nexus_up:8080;
       }

4. **Save.** Then check that `https://nexus.example.org/nexus/api/hello` answers (the
   backend's id), and that the music server's own name does not.

This proxy recipe passes the server's `x-nexus-time` response header through unchanged by default, including on the WebSocket upgrade.

What the lines do: `127.0.0.11` is Docker's own name service, so the proxy and the backend
must share a network Docker made (not the default bridge); `proxy_pass` has no path, so the
backend sees the address exactly as the caller wrote it and can refuse it (anything not
under `/nexus/` is refused by the backend, but for a Jam's two addresses under `/jam/` with
`NEXUS_JAMS` on: these same lines serve them, and nothing is added for Jams). **The only headers that say who and how are the
rule's own two**, `X-Nexus-Peer` and `X-Nexus-Scheme`, which replace whatever a caller sent
under those names; every other header by which a caller could claim an address, a scheme, a
host or a name (`X-Real-IP`, `X-Forwarded-For` and the rest above), and its cookies, are
emptied and never reach the backend (measured: without these lines the caller's own values
arrive). The three lines after them keep the proxy from caching, or from putting answers of
its own in place of the backend's. The last three before `proxy_pass` pass a WebSocket
(stage 2). The HSTS line tells browsers to come to this name by HTTPS only.

**`client_body_buffer_size 1m;` and `client_body_in_file_only off;` are required** (design 7.2):
the proxy takes a body whole before the backend sees it, and with a body allowed to be larger
than its memory for one it wrote a body carrying a password to a file of its own (measured).
With these, a body either fits in the proxy's memory or is refused; it is never put on its
disk. If you run an older Nginx Proxy Manager version, verify that request bodies within
`client_body_buffer_size` stay in memory rather than spilling to temporary files. **The
backend itself takes no more than 4 KiB on any call that carries a password**, refused from
its `Content-Length` before a byte of the body is read. Where the TLS is ended (the proxy, or
a content network in front of it) everything can be read, passwords included: have that edge
refuse plain HTTP outright.

**`error_log /dev/null crit;` is required.** A backend that is down, restarting or too slow
otherwise has the proxy write, for every request, a line to its error log holding the
caller's address (as the caller claims it) and the whole request line with its query
(measured). **What is given up:** that host's own errors are no longer in the proxy's log;
the backend's health check and its own log say whether it is up.

One thing the rule cannot stop: a request the proxy refuses itself before it chooses a
location (a header too large for it, say) is written to the host's own log.

### The admin page at an address of its own

Only if the admin page is to be reached from outside your home, behind a sign-in wall such as Authentik. The
wall can't stand in front of the whole of the apps' address: the apps could not get through it. There are two
ways. Here the page gets a second HTTPS name, for example `admin.example.org`, that leads to the same backend,
and the wall stands in front of **everything** at that name. This way forgives a slip more easily. The other
keeps one name for both ([next](#a-sign-in-wall-at-the-apps-own-address)).

**The wall is the proxy's alone.** The backend can't tell whether it is there. Its own check of the address
keeps other web pages out, not a program, which can claim any address. If the wall is missing, an admin's
email and password are all that is left.

1. **The first set-up is done at the apps' address**, at home, with or without `NEXUS_ADMIN_ORIGIN`. The backend
   refuses it at the admin page's own address.
2. Make the second Proxy Host with the lines above and the wall in front of the whole of it. Four things
   matter to the backend:
   - `proxy_set_header Cookie "";` stays, so that the wall's cookie goes to the wall and not to the backend.
   - The page sends its own session in the `Authorization` header. The backend must get it as it came. The
     wall must not be given it: it could take it for a sign-in of its own, and refuse it.
   - `proxy_intercept_errors off;` stays. Else the backend's own "your session has ended" becomes the wall's
     sign-in page.
   - `location = /nexus/api/set-up { return 403; }` keeps the first set-up shut there in the proxy too.
3. The wall's cookie must be good for this one name, not for your whole domain.
4. **Before the name can be reached from outside**, ask it without the wall's sign-in for `/`, `/nexus/admin/`,
   `/nexus/api/hello` and `/nexus/api/signin`. The wall must answer every one.
5. Give the backend `NEXUS_ADMIN_ORIGIN` and start it again. Its log then says where the page works.

At the apps' address the page still opens, for the first set-up. It takes no sign-in there, and says why.
Outside your home, leave `/`, `/nexus/admin/`, `/nexus/api/set-up` and `/nexus/api/admin/` closed there as before, and refuse a
`/nexus/api/signin` that carries `Origin` or `X-Nexus-Admin`: the apps send neither, and a program can write any
`Origin` it likes, the admin page's own too. A one-time code made on
the admin page names the apps' address, which is where that person signs in.

**To go back,** take `NEXUS_ADMIN_ORIGIN` out and start the backend again. The page works at the apps' address
as it did. Close the second name in the proxy as well.

### A sign-in wall at the apps' own address

The other way: one name for the apps and the admin page, and the wall in front of the administration's paths
alone. The backend needs no setting for it. Leave `NEXUS_ADMIN_ORIGIN` out.

**The wall is the proxy's alone here too**, and it has edges: a path forgotten is a path open, and a wall one
path too wide shuts the apps out. So the proxy refuses from outside whatever this list does not name. If it
can't tell the two kinds of `/nexus/api/signin` apart by their headers, use the first way.

| Path | From outside |
|---|---|
| `/` and `/nexus/admin/`, exactly these, and everything under `/nexus/api/admin/` | Through the wall. Somebody it does not know gets a redirect to its sign-in, never a 401: the page would take that for the end of its own session. If the wall can't be asked: an error, never let past |
| `/nexus/api/signin`, exactly | With an `Origin` or an `X-Nexus-Admin` header, through the wall: it is the page. With neither, let past: it is an app |
| `/nexus/api/signout` and the apps' own paths | Let past. The wall is never asked about them |
| `/nexus/api/set-up`, exactly | 403. The first set-up is done at home |
| The wall's own path (`/outpost.goauthentik.io` for Authentik) | To the wall's sign-in, for anybody |

Besides, in **every `location` that leads to the backend** (one that sets a header of its own loses those set
outside it). Not in the wall's own path: there the cookie must arrive, or nobody gets in.

- All the lines of the proxy's host above, `proxy_set_header Cookie "";` and `proxy_intercept_errors off;`
  among them. The live line and a Jam refuse a request that still has a cookie.
- The backend gets `Authorization` as it came. The wall must not be given it.

The wall lets in only who may administer, and its cookie is good for this one name.

**The same rules can hold at home too.** Then the proxy need not know who is at home, and there is one way in to
test. The first set-up of a new server then needs the 403 taken out at home for as long as it takes, and while
the wall is down, administration waits.

**Before it can be reached from outside**, ask without the wall's sign-in for `/`, `/nexus/admin/`,
`/nexus/api/admin/accounts`, and for `/nexus/api/signin` once with each of the two headers: the wall must answer
every one. Then sign in with an app and play something.

When the wall's own sign-in ends while the page is open, the page says that it couldn't load or confirm
something. Reload it: the wall asks, and then the page is there again.

**With Jams on**, a guest's page and the admin page share this address from outside too: see `docs/JAMS.md`.

**To go back,** close the walled paths to the outside again, and refuse a `/nexus/api/signin` with either header
there. Nothing in the backend changes.

### Aurral's host in the proxy

The same rule holds: **not as Custom Locations**, which can take every host off the air while Aurral is
stopped. These lines go in the **Advanced** box instead. In Nginx Proxy Manager: **Hosts, Proxy Hosts**, the
three dots of Aurral's host, **Edit**.

1. On **Details**, note **Forward Hostname / IP** and **Forward Port**. Change nothing there.
2. On **Custom Locations** there must be no `/rest/` and no `/api/image-proxy/`. Delete them if there are.
   A line with only `/` is often there, because Authentik's guide makes one. Leave it. Then take the
   hostname and the port for step 3 from that line, not from **Details**. **As long as that line has a
   container's name in it, the danger above is there for Aurral itself:** while Aurral is stopped, don't
   restart the proxy or the whole machine.
3. On **Advanced**, first copy what is in the box into a text file, to have a way back. If it already has a
   part that begins with `location` and `/rest/` or `/api/image-proxy/`, stop and ask. Leave everything in
   the box as it is, a sign-in's lines too, and paste these below it. In both parts, put the hostname from
   step 1 or 2 in place of `aurral` in the line that starts with `set`, and the port in place of `3001`. If
   that hostname is Authentik's, use the name of Aurral's own container and `3001`:

       location ^~ /rest/ {
           resolver 127.0.0.11 valid=10s;
           set $aurral_up aurral;
           auth_request off;
           access_log off;
           error_log /dev/null crit;
           proxy_set_header Host $host;
           proxy_set_header X-Real-IP $remote_addr;
           proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
           proxy_set_header X-Forwarded-Proto $scheme;
           proxy_http_version 1.1;
           proxy_pass http://$aurral_up:3001;
       }
       location ^~ /api/image-proxy/ {
           resolver 127.0.0.11 valid=10s;
           set $aurral_up aurral;
           auth_request off;
           proxy_set_header Host $host;
           proxy_set_header X-Real-IP $remote_addr;
           proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
           proxy_set_header X-Forwarded-Proto $scheme;
           proxy_http_version 1.1;
           proxy_pass http://$aurral_up:3001;
       }

4. **Save.** In the list, Aurral's host must say **Online**. If it says **Offline**, put the old text back
   and save again: until then nobody reaches Aurral by that name. Then open `https://music.example.org/rest/ping` in a private window, with your own address for
   Aurral in place of `music.example.org`. A short text with `subsonic-response` and an error in it is right.
   A sign-in page is not. Open the address itself too: your sign-in must still stand in front of it.

The two parts are open even where the host has an **Access List** or a sign-in: `auth_request off;` keeps
the sign-in out of them, and `^~` keeps **Cache Assets** from taking the pictures. The first writes no log,
because each address there has a music login in it. Tried on 2.17.1, with a sign-in inside and outside a
`location /`, with an Access List, and with Aurral stopped while the proxy was started again: every other
host answered, and these two paths gave a 502 until Aurral was back. With a Custom Location `/` they are open
too, but there no host answered in that last case.

## What reaches it, and what it answers

- **Only connections from `NEXUS_PROXY`.** Anyone else is closed without a byte read or
  written; except this machine's loopback, which may ask `GET /nexus/api/hello` and nothing
  else, for the container's health check (`nexus-music-server health`).
- **One request per connection.** Its head is read by the backend itself, at most 16 KiB and
  64 headers within 3 s of the connection (a sign-in's body too, which the proxy sends with
  it), before anything else looks at it and before it takes one of the 64 places it is served
  in.
- **16 of those places are kept for people already known**: a request whose session the
  backend has, a device its account knows signing in, or a live one-time code. A flood of
  strangers can take the other 48, never these, so the people signed in keep being served.
  (The owner's own way in during a flood is `recover`, which needs no HTTP.)
- **The gate:** the request must carry exactly one `X-Nexus-Scheme: https`. Whatever fails
  before or at the gate from the proxy (no mark, a head too large, too slow or not a head,
  every place taken) is answered with **one fixed bare 400**, the same bytes for every
  cause, so that the proxy hands the caller a plain answer and logs nothing.
- **Then:** the target exactly as it came, in plain form (400); the method, `GET` alone for
  `hello` (any other is 405, a path there is not is 404); a body counted by
  `Content-Length` alone, at most the call's own ceiling (1 KiB for most calls, 4 KiB for
  one that carries a password, 1 MiB at most; no chunks, no `Expect`: the proxy sends every
  body counted). Each refusal is a bare answer, and the body is not read before it.
- **Then whose session it is, before a byte of the body is read.** The admin's page has a
  session of its own kind, and an app's session can do nothing the page does, nor the
  reverse: every call under `/nexus/api/admin/` (the grant included) is the page's alone;
  every other call that needs a session is an app's alone (devices, force-out,
  change-password, the music login, events, Diagnostics, requests); signing in, setting up
  and `hello` need none; signing out is either's. A call with no session, or one of the
  other kind, is refused at once ("session ended", 401; "not allowed", 403), the same bytes
  on every call. After the data has been put back, a session the data does not have is
  judged from the body instead, so that a device from before is told "the data was put back"
  and sends its events again.
- Every answer has `Cache-Control: no-store`, sets no cookie, and nothing about a call is
  written to the log.

## The music login (S9)

**Two music-server addresses, and every login is checked at one.**

- **`NEXUS_MUSIC_SERVER`**, a container setting (above): the music server as the container
  reaches it. Every login is checked there, and only there.
- **The address people use**, set on the admin's page (`/nexus/api/admin/set-music-server`,
  with a grant): the HTTPS address devices reach the music server at, for example
  `https://music.example.org`. The backend asks it once when it is saved, and with **Check now**,
  whether a music server answers there; apart from that it only hands it to devices.

An admin types a person's music-server name and password once (the page's
`/nexus/api/admin/set-music-login`, with a grant for that account). The backend asks the music
server `ping` then `getUser` at `NEXUS_MUSIC_SERVER`, each a POST of a form it builds, following
no redirect, within 8 s for both, at most two such checks at once, and keeps the login only if
it answers with that very name. It is sealed (XChaCha20-Poly1305, a key of its own in the store
kept apart) and bound to this backend, the account, the address it was checked at, the name and
the login's number, so a copy of the data holds nothing usable, and an older login put back does
not open. **Changing `NEXUS_MUSIC_SERVER`** makes every login "cannot be used now" until it is
typed again. The address people use can be corrected freely: no login has to be typed again for
it. But an app is told the new one only when it next signs in or its music login is renewed.

A device is never handed the password: at sign-in and at `/nexus/api/music-login` it gets a
salt made then and its token, with the address people use, or "none set yet", or "cannot be
used now" (the page then asks for it to be typed again). The admin's page is never handed one.
"Wrong name or password" (403 `music_login_refused`) is told apart from "could not reach it"
(503); neither touches the login the account had. **Forcing a device out does not change this
login**: that device still holds a salt and token the music server accepts until that user's
password is changed on the music server.

`/nexus/api/hello` answers, for example,
`{"has":["accounts"],"id":"0123456789abcdef0123456789abcdef","nexus":"0.1.0","speaks":[1,1]}`.

Every other call is a `POST` under `/nexus/api/` with a JSON body of the shared library's
shapes (`nexus_core::nexus::account`): `signin`, `signout`, `devices`, `force-out`,
`change-password`, `music-login`. Each answers 200 (done), 400 (malformed), 401 (not signed in:
this session has ended, or the data was put back), 403 (not allowed: a wrong email or password
is one answer, whichever it was), 429 (busy, come back) or 503 (not dealt with).

**Asked twice (12.2), in this build:** the record of request numbers is not kept yet, so
every call that changes something is safe to repeat by its own nature: a sign-out, or a note,
for a session already ended ends nothing more; a force-out names the session it ends, so sent
again after that device has signed in afresh it ends nothing; a password change sent again is
refused, because the password it proves is no longer the present one; a sign-in is never
answered twice, and a lost answer is a new sign-in.
The id is made at random at first start and kept for as long as `NEXUS_STATE/backend-id` is: a
device asks its person again if it ever changes. Two copies started at once on the same
store end with one id, which both serve.

## Known limits of this build

- **`put-back` is run by hand, with the backend stopped, and its result checked**: it says what
  it did; start the backend and look at the log's first line.
- **Two backends sharing one host's folders is unsupported**: each backend's `NEXUS_DATA` and
  `NEXUS_STATE` are its own.
- If the data in place cannot be read as data, `put-back` refuses (it keeps one checked copy of
  what it replaces, or replaces nothing): see "If the data is damaged" above.
- A `put-back` that has completed, run again with the same copy, is a second put-back.
- **The general record of request numbers (design 12.2) is not in this build**: every call
  that changes something is safe to repeat by its own nature (above).
