# The Nexus server

The Nexus server runs alongside your music server. It signs people into the Nexus Music
apps, gives each device a music login, and keeps listening history and Diagnostics.
It can also send music requests to Lidarr.

On Unraid, give the Nexus container a network it shares with Nginx Proxy Manager. In
Nginx Proxy Manager, give it its own HTTPS name and use the proxy configuration below to
forward to port 8080. Leave that port unpublished on Unraid. Set these values on the
Nexus container:

- `NEXUS_PROXY` is Nginx Proxy Manager's container name or fixed IP on the shared network.
- `NEXUS_PUBLIC_ORIGIN` is the HTTPS address people use, such as `https://nexus.example.org`.
- `NEXUS_MUSIC_SERVER` is the music server's address from the Nexus container, such as
  `http://navidrome:4533`.
- `NEXUS_LIDARR` is Lidarr's address from the Nexus container, such as `http://lidarr:8686`,
  if you want music requests.
- Mount two separate persistent folders on Unraid at `/data` (`NEXUS_DATA`) and `/state`
  (`NEXUS_STATE`). The data folder holds the database and its copies. The state folder
  holds the server's identity and keys and stays separate when you restore the database.

On the first start, find the one-time setup code in the Nexus server's container log. Open
`https://nexus.example.org/nexus/admin/` using your own HTTPS name and use the code under
**Set up this server for the first time** to create the first admin. The code lasts 15 minutes.

The design is `docs/backend-design.md` on its own branch.

## Building and testing

Built apart from the app, as the relay is:

    cargo test --manifest-path server/Cargo.toml
    docker build -f server/Dockerfile -t nexus-music-server .

`tests/e6.rs` is the design's experiment E6, over real sockets on loopback. Every bound it
holds the backend to is a number in `src/bounds.rs`. `tests/x2.rs` is X2 (the data and the
store kept apart, cut, put back and lost); `tests/signin.rs` signs a person in end to end
against the program itself; `tests/program.rs` is the program's settings, log and health.

## Settings

| Setting | |
|---|---|
| `NEXUS_MUSIC_SERVER` | The music server as the container reaches it, for example `http://navidrome:4533` (plain HTTP is fine: it is inside the container's network). **Must be given, and only here**: never set from the page. **The only music-server address the backend connects to**: a login typed in is checked here and nowhere else; a login checked at another value of this is "cannot be used now" until it is typed again. |
| `NEXUS_DATA_BUDGET` | How large the data may grow before new events wait: bytes, or a whole number of MB, GB or TB (`4GB`), at least 1 MB. 4 GB unless given. |
| `NEXUS_LIDARR` | Lidarr as this container reaches it, for requests through the backend, for example `http://lidarr:8686` (plain HTTP is fine inside the container's network; no name, password, query or `#`). Not given: requests through the backend are not set up. It is set here only, never from the admin's page; the key is typed on the page and sealed to this address. |
| `SSL_CERT_FILE` | Optional, and only if `NEXUS_MUSIC_SERVER` is HTTPS: a file of the certificates the backend trusts for it, in place of the container's own. |
| `NEXUS_PROXY` | Who the proxy is: the one IP address it connects to this container from, for example `172.18.0.2`, or the name of the proxy's container on a network the two share, for example `Nginx-Proxy-Manager-Official` (see below). **Must be given.** Nothing else is answered. |
| `NEXUS_DATA` | The data folder: `nexus.db`, its nightly copies in `copies/` and the optional rebuildable lyric index. `/data` unless given. On a disk of the machine's own, not a network folder. |
| `NEXUS_STATE` | The folder of the store kept apart: the backend's id (`id`), its restore number, its keys, and what must never go backwards when the data does (`kept`). `/state` unless given. Not the data folder, inside it or around it, through a link or a mount either. **Never copied or put back with the data.** |
| `NEXUS_LISTEN` | `0.0.0.0:8080` unless given. Not port 0. The health check asks on this machine's loopback, so listen on every address or on loopback. |
| `NEXUS_JAMS` | `on` or `off`; **off unless given**. Jams (`docs/JAMS.md`): friends at home add songs from a page the backend serves at `/jam/`, with no login. On needs linking on and `NEXUS_PUBLIC_ORIGIN`, or the backend does not start. Off, the backend says and answers nothing of them. On, each Jam leaves a history in the data unless its host has switched that off (`docs/JAMS.md`, "The history"). |
| `NEXUS_JAMS_APP` | `on` or `off`; **off unless given**. On, the guests' page offers an Android phone to open the link in the Nexus Music app ("Open in Nexus Music", `docs/JAMS.md`). To be switched on only once an app is out that can join a Jam. It needs nothing else, and does nothing while Jams are off. |
| `NEXUS_PUBLIC_ORIGIN` | The backend's own HTTPS name, which nothing else shares (below), as a browser has it: `https://` and the name, and `:port` only if it is not 443, nothing after it, for example `https://nexus.example.org`. The admin's page's sign-in and set-up are taken only from it. Unset, they are refused, and the log says so once at the start. |

A setting that is wrong or missing is said by name as it starts, and it stops.

## Optional lyric search

**Enable this only when everyone who can play music has access to the same library.**
The service shares an index across listeners. It cannot enforce different Navidrome library
permissions for different people.

Use a dedicated non-admin Navidrome account limited to the shared library. Nexus only
reads its own user record, scan status, song list and lyrics. A non-admin login can still
make personal changes in Navidrome, so keep the credential private. The separate Navidrome
admin sign-in on the page has no part in indexing.

Mount one private JSON file read-only at `/run/secrets/nexus-lyrics-reader`. Give only the
container user (65532) read access, mode 0400. Use three string fields, `internal` matching
the configured `NEXUS_MUSIC_SERVER` exactly without a trailing slash, `name` for the reader's
user name and `password` for its password. Keep the file outside the data and state folders.
Restart after replacing or removing it. Without the file the worker stays off. A bad file
leaves the rest of the service running. The admin page under **Navidrome → Lyric search**
shows progress, errors and the last full library check. **Rebuild index** asks for confirmation
before scheduling another pass. Existing results stay available while each song's search
entries are replaced, even for unchanged lyrics. A change to the cache format or word
folding starts with an empty index and refills it at the usual rate.

Allow about 45 minutes for 10,000 songs. The worker starts at most four calls per second
and checks for library changes about every five minutes. It pauses from 02:00 to 04:15
Brisbane time. It checks missing lyrics after 05:15 and recent misses again after 09:15.
A newly added sidecar may first need Navidrome's normal scan. A changed file can be picked
up without a change to the song itself, so the worker revisits existing lyrics over 60 days.

Exclude `lyrics-index.db` and its SQLite companions from backups. They live beside
`nexus.db` and contain song IDs, lyric text, search postings and refresh state. The files
can be recreated. Removing the reader mount stops lookups but leaves the cache on disk.

**Recovering a damaged lyric index**

1. Stop the Nexus server. Leave Navidrome, `nexus.db`, its copies and the state folder alone.
2. Make a private folder outside the data and state folders. Move `lyrics-index.db` from
   `NEXUS_DATA` into it along with any `lyrics-index.db-wal`, `lyrics-index.db-shm` and
   `lyrics-index.db-journal` files. Keep them together. They contain library data.
3. Check free space and that the Nexus service user can write to `NEXUS_DATA`. Restart
   Nexus with the reader file mounted. Under **Navidrome → Lyric search**, refresh the
   status and check the count rises and then reaches **Up to date**. Allow for the pause
   and the usual fill time. **Rebuild index** is for a readable cache only.

The optional `lyrics_search` capability is independent of device linking and Requests.
Only a signed-in app session with a current music login can ask `POST /nexus/api/lyrics-search`.
The body carries the usual request head and search words. Fewer than two folded words or
three alphanumeric characters gives no lyric results. Longer lines use the first twelve
folded words within the 200-character request limit. The response holds up to 20 ranked
song IDs with optional matching lines. This route adds no search history or query logging.

## Requests through the backend

1. Add `NEXUS_LIDARR=http://lidarr:8686` to the Nexus container's settings. Use the address
   reachable from that container. Plain HTTP is supported on the shared container network.
2. Sign in to the admin page. Under **Set up Lidarr**, confirm the read-only address and enter
   the Lidarr API key. Confirm the change with your Nexus password. The backend seals the key
   to its configured address in the store kept apart.
3. Use the **May request** switch for each person. Access starts on. Switching it off also
   stops further writes from that person's running batch.

Apps that use the server's Requests interface use the Nexus session for searches, history
and cancellation. The key remains on the backend.

### What a music request took

Each step of a music request, and of each artist's turn in an import, is one line of the
container's log when it ends:

```
Requests: request 4, in line, 12 ms, ok
Requests: request 4, read artists, 812 ms, ok
Requests: request 4, wait, 3000 ms, ok
Requests: import 5, group 2 of 8, add artist, 2110 ms, ok
Requests: request 4, from asking to here, 9870 ms, done
```

The number counts requests since the backend started. The steps, and how each went, are
words fixed in the program (`src/requests/steps.rs`): a line never says what was asked for or
searched for, who asked, or any name, address or number from Lidarr. Searches are not in the
log.

The reads behind the Requests page are timed too, under the same rule:

```
Requests: page 12, asked for, 3 ms, ok
Requests: page 13, read missing, 2003 ms, ok
Requests: page 13, read downloads, 2004 ms, ok
Requests: page 13, still to arrive, 2011 ms, ok
Requests: page, still to arrive, 4020 ms, slowest of 2 more in that minute, 1 not ok
```

The apps read an open page again every half minute, so of each kind of read one a minute is
said as it ends. Those after it in the same minute are one line when the minute is over, and
only if any was slow (a second at Lidarr, 50 ms in the server's own records) or failed. The
parts are said for a read that was slow or failed. "In progress" and "state", which the apps
ask for all the time, are only said when slow.

One change is made at Lidarr at a time, in the order the requests and the imports at work ask
for it; an import asks again for each of its artists. Between two artists of an import, also of the
same person's, go an album of an artist Lidarr already has and releases chosen for an artist it
does not have. Such an album is marked at once, whatever Lidarr is doing for other artists. Only if
Lidarr is reading that artist in, has only just been given them and has yet to look through their
folder, or has a job that names no artist, which is "read every artist", the turn is kept until that
is done, and for a minute and a half at most: what Lidarr reads in meanwhile it can put back as it was.
Releases chosen by hand, everything from an artist Lidarr has, and an album by Various Artists wait
in the same way, and each keeps the turn meanwhile: while Lidarr reads every artist, three of them
in a row are some five minutes for whoever comes next. An import does not keep it: it leaves such an
artist's albums as "asked for" in the apps, goes on with the others, and marks them when Lidarr is
done with the artist, or after half an hour all the same. Then it looks again, and what Lidarr did
put back is marked once more or has failed. The half hour is for these marks only: what Lidarr does
not list yet of the same artist, and their "new releases" setting, wait until it has read them in.
If Lidarr does not say what it is doing (its list of jobs answers with an error) and answers all
else, the import goes back in line, as if Lidarr were away. An artist deleted from Lidarr meanwhile
fails only their own lines.

So an import that has put artists aside is at work until they are dealt with, for up to half an
hour if Lidarr is reading every artist, and longer if it also has something of such an artist to
list yet. What has to wait for an import (below) waits that long.

These wait, as "queued" in the apps and "waits for an import" in the log if they had been taken
up already; that counts as no try, and nothing has been sent by then:

- What Lidarr has to read an artist in for, while an import is asking or settling and Lidarr
  still has artists to read in: an album of, or everything from, an artist Lidarr does not have;
  a single, an EP or a soundtrack, or an artist's list of them, if the artist's metadata profile
  has to change for it; and an album of an artist an import has just added or has put aside. An
  import asks for all its artists before it looks whether Lidarr has read them in, so this is
  nearly the whole of an import. While any wait, Lidarr is looked at every 15 seconds, once for all of them. They go when
  it has nothing left to read in or search for, or no import is at work. If Lidarr does not
  answer when it is asked about a request, that one waits too, also an album of an artist Lidarr
  already has, and is asked about again after the next look Lidarr answers.
- A request for an artist the same person's import still has to deal with. For an artist that is
  new to Lidarr that too is nearly the whole import.
- "Everything from this artist": for anyone's import that is seeing Lidarr through that artist,
  and for the whole of that person's import if the artist is in it.
- A removal, and a person's next import: for that person's import to end.

**An artist's "new releases" setting in Lidarr** is turned off before Lidarr is made to list the
artist's singles for a request or an import, or Lidarr would take every one of them for a new
release. It is put back when Lidarr has read the artist in. If the server stops meanwhile, Lidarr
does not answer, or it takes longer than the request waits, the setting stays written down, and
Lidarr is looked at every 5 seconds until it has had nothing to do for the artist for 10 seconds;
then it is put back. Until then a request for a single, an EP, a soundtrack or everything from that
artist waits, as "queued" in the apps and "waits for the artist's setting" in the log. If Lidarr
refuses the setting it is tried again every 5 seconds, and after three refusals in a row such a
request fails.

Lidarr drops what it is reading when it is itself stopped. So if it has nothing to do for the artist
and a single, EP or soundtrack that was asked for isn't listed, it is asked to read the artist in
again, once, while the setting is still off; the log says so. If it doesn't say what it lists, that
is tried again every 5 seconds, and after twelve times the setting goes back without it.

If the setting isn't off any more when it is to be put back, someone has chosen another in Lidarr
since, and that one stays; the log says so. If it is still as it was before, the call that turns it
off may have had no answer and Lidarr may yet do it, so it is kept in mind for a minute more.

A request waits for that for half an hour at most, all in all and without the time that Lidarr is
away, and then fails as "busy", with nothing sent for it; the setting still waits for Lidarr,
without end. The half hour is kept in
memory, so a restart starts it again. Behind a request that waits stand the same person's next
import and their removals. Their other requests go past it, and so does everything of other people.
One that was cut short before it named its album to Lidarr is "queued" like the others, and can be
taken off the list; that sends nothing to Lidarr.

A request for an album or a single that had not been named to Lidarr yet when the server stopped,
because Lidarr was still reading the artist in, goes on when the server is there again, if the
person may still ask. Beside an import it waits in line as a new one does.

If Lidarr answers something a request or an import reads with an error of its own (a 500, say), that
is read again after one second and again after four. If it goes on like that, it counts, and until
Lidarr has answered a read again the next ones are asked once only. A change is sent once: it may
have been made all the same, so what comes of it is looked at and it is not sent again.

A request for an album, for everything from an artist or for chosen releases is done once Lidarr
has been told to search for it. If an answer was lost on the way, or the server stopped, it looks
whether the album is on Lidarr's list and then at Lidarr's own list of jobs, and starts the search
only if it isn't among them. If the jobs can't be read it sends nothing: it waits for Lidarr like
any other request, up to three times, and then says that Lidarr is not available, with the album
on the list. What has been taken off the list meanwhile is not searched for.
An import has that for each album it marks itself; with an artist it adds, Lidarr is told in the one
call to add them, mark the albums and search for them. (If the jobs can't be read, the import goes
back in line, up to 30 times without getting any further.)

An import that was cut short, by the server stopping or by Lidarr not answering once, goes on where
it was. What it had not asked for yet is asked for now. An artist it had given Lidarr is not given
again, and is waited for, after the rest has been asked for: nothing of theirs has failed while
Lidarr has a job queued or under way that names the artist or reads every artist in. An album has failed once Lidarr has had no such job for ten seconds, lists other albums of the
artist and not this one, and still has none at a last look; or if Lidarr has listed nothing at all
of theirs ten minutes after that; or if it still does not have the artist after a minute. If nothing
moves at Lidarr for half an hour, the import ends, as any other.

(Lidarr forgets a job about five minutes after it has ended. If it was away for longer just after
it took a search, it can be told to search for that album once more, which does no harm.)

Lidarr is looked at once a minute. While a request waits because Lidarr was away, it is looked
at after 5 seconds, then 10, then every 15. Another request, a device's answer to an import, or
a try that failed starts that again at 5, so while somebody goes on asking it can be looked at
about twelve times a minute, and never sooner than 5 seconds after the last look.

## The owner's commands

Each is run in the container **while the backend is stopped** (it refuses while the backend
serves: one program has the folders at a time), with the same settings, for example
`docker run --rm --env-file nexus.env -v …:/data -v …:/state nexus-music-server set-up you@example.org`.

| Command | |
|---|---|
| `nexus-music-server health` | The container's own check: `hello` answers with the id kept, and the store kept apart and the data each open and are this backend's. |
| `nexus-music-server set-up <email> [<name>]` | Sets the backend up and makes its first admin, **without printing anything to the log**: a one-time code is said on this command's own terminal, once. Sign in with it from the app, choosing a password there. Refused once set up. |
| `nexus-music-server recover <email>` | A one-time code for the account with that email, the owner's own included, with no sign-in: every session of it ends, its password stops working until the code is used, and it is an admin's and switched on. With no account by that email (the data was emptied, the last admin deleted) an admin's is made. |
| `nexus-music-server put-back [<copy>]` | Puts a copy of the data back (with nothing after it, lists the nightly copies). Every session ends; what the store says was taken away since is taken away again. A copy of an older form is brought forward to this server's. If it says that listening data is held, see "Updating, and going back". |
| `nexus-music-server take-as-is` | Takes the data as it is when the store kept apart is lost or does not belong with it. Every session ends, and every account then waits for a new one-time code (`recover`). |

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
else is served at that name: not the music server, not its web page, not any other service.
That name is what a person types into the app (design 7.1), and it is `NEXUS_PUBLIC_ORIGIN`
(`https://nexus.example.org`). **Never put the backend under the music server's name** (a
path such as `/nexus/` on the music server's host): a browser treats one name as one site, so
a page served there by anything else (the music server's own web app, say) could act in the
admin's page as the admin. The admin's page checks that a call comes from
`NEXUS_PUBLIC_ORIGIN`; that check protects nothing if another service shares it.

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
  `http://navidrome:4533` on a network it shares with the music server's container), and
  nowhere else. The address people use for the music server (its own HTTPS name on the proxy)
  is typed on the admin's page and only handed to devices: the backend needs no way out to it.
- **The rule sets `X-Nexus-Scheme` from `$scheme`, as below, and never to a fixed
  value.** The rule's line replaces whatever a caller sent under that name; without it, a
  caller's own header would reach the backend. `$scheme` is how the caller reached the
  proxy; behind a content network it is how the network reached it, which is still to be
  proven (the design's experiment E2b).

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
   apps (and no sign-in of another service in front of it, for the same reason).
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
disk. (Measured at 4 KiB on 2.17.1; to be checked again on the owner's 2.16.0 before anything
of his is changed, E2b. If it does not hold there, the calls that carry a password get a
`location` of their own at 4 KiB.) **The backend itself takes no more than 4 KiB on any call
that carries a password**, refused from its `Content-Length` before a byte of the body is
read. Where the TLS is ended (the proxy, or a content network in front of it) everything can
be read, passwords included: have that edge refuse plain HTTP outright.

**`error_log /dev/null crit;` is required.** A backend that is down, restarting or too slow
otherwise has the proxy write, for every request, a line to its error log holding the
caller's address (as the caller claims it) and the whole request line with its query
(measured). **What is given up:** that host's own errors are no longer in the proxy's log;
the backend's health check and its own log say whether it is up.

One thing the rule cannot stop: a request the proxy refuses itself before it chooses a
location (a header too large for it, say) is written to the host's own log.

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
  written to the log. (What the backend then does at Lidarr for a music request is timed
  there, without what was asked for or by whom: "What a music request took", above.)

## The music login (S9)

**Two music-server addresses, and the backend connects to one.**

- **`NEXUS_MUSIC_SERVER`**, a container setting (above): the music server as the container
  reaches it. It is the only address the backend ever connects to.
- **The address people use**, set on the admin's page (`/nexus/api/admin/set-music-server`,
  with a grant): the HTTPS address devices reach the music server at, for example
  `https://music.example.org`. Only its form is checked; **the backend never connects to it**,
  it only hands it to devices. A wrong one shows at once on a device ("the music server can't
  be reached"), and is corrected on the page.

An admin types a person's music-server name and password once (the page's
`/nexus/api/admin/set-music-login`, with a grant for that account). The backend asks the music
server `ping` then `getUser` at `NEXUS_MUSIC_SERVER`, each a POST of a form it builds, following
no redirect, within 8 s for both, at most two such checks at once, and keeps the login only if
it answers with that very name. It is sealed (XChaCha20-Poly1305, a key of its own in the store
kept apart) and bound to this backend, the account, the address it was checked at, the name and
the login's number, so a copy of the data holds nothing usable, and an older login put back does
not open. **Changing `NEXUS_MUSIC_SERVER`** makes every login "cannot be used now" until it is
typed again. (In this build the seal also names the address people use, so changing that too
asks for every login to be typed again; the shared library's next round binds it to
`NEXUS_MUSIC_SERVER` alone, and the address people use can then be corrected freely. A login
cannot be set while the address people use is unset.)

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
The id is made at random at first start and kept for as long as `NEXUS_STATE/id` is: a
device asks its person again if it ever changes. Two copies started at once on the same
store end with one id, which both serve.

## Known limits of this build

- **`put-back` is run by hand, with the backend stopped, and its result checked**: it says what
  it did; start the backend and look at the log's first line.
- **Two backends sharing one host's folders is unsupported**: each backend's `NEXUS_DATA` and
  `NEXUS_STATE` are its own.
- If the data in place cannot be read as data, `put-back` refuses (it keeps one checked copy of
  what it replaces, or replaces nothing): move the damaged file out of `NEXUS_DATA` by hand.
- A `put-back` that has completed, run again with the same copy, is a second put-back.
- **The general record of request numbers (design 12.2) is not in this build**: every call
  that changes something is safe to repeat by its own nature (above).
