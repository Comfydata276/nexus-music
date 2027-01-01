# Jams, release 1: the module map and the wire

One signed-in device plays (the **host**). Friends nearby open a link in a phone browser (the
**guests**), see what is playing, search, add songs and take their own back. The link carries no
sound. The server routes and checks; it keeps a Jam in memory only. What it stores of one, if the
host has not switched that off, is its history, for the host alone ("The history", below).

Off unless the server's `NEXUS_JAMS` is `on` (it also needs `NEXUS_LINKING` on and
`NEXUS_PUBLIC_ORIGIN`). Off, nothing below exists: no word in `hello`, the envelope is a frame
the server cannot read, `/jam/…` is a path there is not.

On, `hello` has the word **`jams3`** in `has`, and an app offers Jams only beside that very word
(`HAS_JAMS` in `core/src/nexus/jam.rs`). It is another word whenever what the two say to each other
changes: an app or a server of another level then shows nothing of Jams, in place of a Start that is
never answered. The words before it: `jams`, of builds that were never released, and `jams2`, of
release 1 (to 0.41.31). `jams3` (J6) is guests steering the host's player; it stores nothing new.

## Who decides what

| Decision | Decided by |
|---|---|
| Which device has the seat | the account's existing judge (`nexus/host.rs`), unchanged |
| Who is in the Jam, what may be asked, the limits | the server's registry (`nexus/jam`, in memory) |
| What entered the queue, what sounds | the host app's own player |
| Whether a history is kept | the host's setting, as it stands at Start, for as long as that Jam lasts |
| What a history says, and when there is too much of it | the server's registry (`nexus/jam/history`); it is written with the server's own clock |

Nothing in a Jam (its end, its expiry, a refusal) touches playback.

## Module map: `core/src/nexus/jam`

No sockets, clock, disk or randomness: time is handed in as milliseconds that only go forward,
and random bytes by the caller.

| File | Holds |
|---|---|
| `limits.rs` | every cap, rate and time below, and the two counters (`Window`, `Bucket`) |
| `ids.rs` | invitation, link, run, proof, handles: parsing, one spelling, digests, redaction |
| `text.rs` | nicknames, titles and typed searches: cleaning and bounds |
| `form.rs` | the strict forms every message is made of: each member once, none extra, lists bounded |
| `app.rs` | the app-line envelope: what the host says and is told |
| `guest.rs` | the guest wire: what a guest says and is told, in a browser or in an app |
| `life.rs` | run lifetime: quiet, twelve hours, freeze, expiry, the wait for a lost line |
| `seat.rs` | what the server sees of the host's line and seat, and what it does to a run |
| `ops.rs` | a member's numbers, the outcomes kept, the one change in flight |
| `search.rs` | searches out at the host, and the result sets a member may pick from |
| `room.rs` | one Jam: members, link generations, views |
| `hall.rs` | all the Jams: admission, server-wide counters, one entry for each thing that happens |
| `host.rs` | the hosting app's rules, for one run from Start to its end: what each thing that happens makes the app do |
| `host/requests.rs` | the guests' requests: which queue entry is which, the waiting list, who asked, the carry across a replaced queue |
| `host/finds.rs` | a search answered: what may be found, and the handles a guest may add by |
| `host/shown.rs` | the state as it is published, from what the player says |
| `host/pace.rs` | when a Jam frame may be sent, counting everything the device sends on its line |
| `host/ends.rs` | what ends a Jam from the app's side, and the reason it gives |
| `host/notes.rs` | what only this device knows of a Jam that keeps a history: found by comparing how things stand with how they stood |
| `history.rs` | what a history keeps, and when nothing more is kept |
| `history/past.rs` | the host's own three calls: the list, one of them, and that one deleted |
| `joined.rs` | a guest in one of our own apps: the page's rules, for one Jam after another. What each thing that happens makes the app do, and when it next has something to do |
| `joined/shown.rs` | what such a guest is shown and may press: all that either app draws from |
| `joined/words.rs` | every sentence it is told, the page's own wherever the page has one |
| `joined/line.rs` | joining, the line and its way back, being out of sight, and every way out |
| `joined/change.rs` | the changes asked for, one at a time; Play now |
| `joined/find.rs` | searches, and a song of one's own library looked for in the host's |
| `joined/paint.rs` | what is shown, from all of it |

The server (`server/src/jam`) keeps locks, queues and wiring:

| File | Holds |
|---|---|
| `mod.rs` | the Jams' one lock and clock: each thing that happens is one turn, and what it says is queued before the next |
| `feed.rs` | what the account lines tell the Jams. The lines' lock never waits for the Jams' |
| `outbox.rs` | what waits for one guest, bounded; the newest view takes the place of an unsent one, and the picture goes before the guest does |
| `history.rs` | what waits to be written, the one task that has it written, and the host's three calls |
| `door.rs` | the guests' page and socket: their lane at the request gate, their headers, the socket's own limits |
| `open.html` | "Open in Nexus Music", put into the page only where that is switched on |
| `page.html` | the page, whole: its one script and one style are named by their digests in its policy. The script's rules are tested in `server/tests/page.test.mjs` |

A line's Jam slot is in `server/src/live/mailbox.rs`; the opening's `X-Nexus-Jam`, and which targets
are a guest's, in `server/src/head.rs`.

## Common forms

JSON, every member always written, none extra, none twice. Numbers are whole. Those the server
makes, keeps or passes on (times, revisions, clocks, `ask`) are at most 2^53 - 1, which a browser
holds exactly; the numbers it only compares with its own (`grant`, `op`, `query`, `participant`,
`generation`, `by`, a guest's `n`) may be any of 64 bits, and one it never gave is answered as that.

| Name | Form |
|---|---|
| `run`, `draft`, `song`, `pick`, `handle` | 32 lower-case hex digits (16 random bytes) |
| `proof` | 64 lower-case hex digits (32 random bytes) |
| `link` | `https://<public origin>/jam/<48 lower-case hex digits>` |
| `participant` | from 1, rising, never used again in a run |
| `name` | 24 characters and 96 bytes at most, clean. The server refuses one that reads as "Host" or as "You" when it is typed; whoever reads it in a message asks only that it is clean, as two releases may know different look-alikes. The app and the page therefore mark the host, and the page whoever is looking at it, by a style of their own, never by a name |
| `title`, `artist` | 120 characters and 240 bytes at most, no control or direction characters |
| `grant` | rises whenever the host's line, seat or activation changes |
| `generation` | the link's number, from 1; rises when the link is replaced |

`song` and `pick` are **occurrences**: one place in the queue, not a song in the library. The
host app makes them and `handle` afresh at random; a library identifier is never sent.

## The app line

On `/nexus/api/live`. The server's `hello` says `jams3`. The app adds `X-Nexus-Jam: 1` to the
opening, always with `X-Nexus-Host: 1`. Both directions then use one more frame:

```
{"jam":{"v":1,"<word>":{…}}}
```

The frame is at most 36 KiB; what the server sends is at most 8 KiB. An envelope that cannot be
read, however badly it is made (a member twice, too deep, over the 36 KiB, not an object), is
answered `no`/`unreadable` with `ask` null and costs nothing else: never the line. That is a
frame whose one member is `jam`; one that is not whole JSON, has another member beside it, or is
over the line's own 256 KiB closes the line as it always did. On a line that did not ask, the
frame is one the server cannot read, as it was before Jams.

Jam frames have the line's lowest place: in the server they are written only when no host word
and no ordinary frame waits, from a slot of their own (16 frames, 64 KiB) that takes nothing from
the ordinary mailbox. No more than 32 KiB of them is written to a line that has not been heard
from since. One that cannot be written in two seconds is left where it stands, and no other is
begun until a frame of the line's own has been written whole, and the rest of that one before it
(a heartbeat does it, within thirty seconds): a device that has stopped reading is found to have
by its own messages, in the time they would have had with no Jam.
Answers are kept to ten frames and 48 KiB of the slot, so that a change always has room; **one
that finds none is dropped without a word**, so the app gives each `ask` a time limit of its own,
and asks again with `read`.

**From the app, Jam frames and ordinary ones share one allowance: twenty a second, and the line is
closed at the twenty-first with no ten seconds to come back.** So the app sends at most two Jam
frames a second of its own, after its ordinary frames, and only its newest unsent `publish`; and
one answer to each `apply` and `search`, of which the server sends at most three in any second.
`show` is not among those three, and is answered by a `publish`, one of the app's two; `people`
is not either, and has no answer.

What the line is about to need cannot be counted: a volume key held is fifteen ordinary frames in
the next second, and a sign of life and a report of the sound may be among them. That leaves three.
So the app counts every frame it sends, ordinary ones included, and of the Jam's, whatever they
are, it sends at most **three in any second and a quarter, two of them within four tenths of a
second**, and two instead of three once eight frames of any kind have gone in that time. (The
quarter is because what is sent evenly may arrive closer together.) It also holds them back while
the last second has had sixteen frames, or the last second and a quarter twenty. An answer may
wait, as a change has five seconds and a search two; a search that nobody waits for any more is not
answered. The server cannot count this for it: answers that were late and go all at once are the
app's to space. Only `end` waits for none of the Jam's own, just for room on the line: it is the
last of them, and the line may close behind it.
Changes wait their turn for the three a second, and go before searches; a search past them is
answered `busy`.

### The host says

`ask` is a number of the app's own, echoed in the answer.

| Word | Members | Answer |
|---|---|---|
| `prepare` | `ask` | `prepared` or `no` |
| `start` | `ask`, `draft`, `view`, `record` or null | `started` or `no` |
| `read` | `ask` | `mine` |
| `attach` | `ask`, `run`, `proof`, `view` | `attached` or `no` |
| `publish` | `run`, `grant`, `view` | none |
| `pulse` | `run`, `grant`, `revision`, `clock` | none; `show` if the server lacks that revision |
| `cover` | `run`, `song`, `pixels` | none |
| `applied` | `run`, `op`, `pick` (null for what was steered), `view` | none |
| `refused` | `run`, `op`, `why`, `view` or null | none |
| `matches` | `run`, `query`, `library`, `found` or null | none |
| `remove` | `ask`, `run`, `participant` | `done` or `no` |
| `replace` | `ask`, `run`, `generation` | `replaced` or `no` |
| `record` | `run`, `n`, `notes` | none |
| `end` | `ask`, `run`, `record` or null, `last` or null | `done` or `no` |

`view` is the whole state each time, at most 32 KiB, numbered by a rising `revision`; a lower or
equal one is dropped (an equal one still says that the state holds under its `grant`):

```
{"revision":7,"clock":123456,"library":3,"search":true,"state":"playing",
 "now":{"song":"…","title":"…","artist":"…","duration_ms":201000,"position_ms":4100,
        "age_ms":12,"sounding":true,"by":2},
 "picks":[{"pick":"…","by":2,"title":"…","artist":"…"}],
 "queue":[{"entry":"…","title":"…","artist":"…","by":2},…],"more":12,
 "shuffle":false,"repeat":"off","steer":true}
```

- `state`: `waiting` (silent start: no song, and no paused title, is shared until the host has made
  a sound since Start, whatever its queue holds and whoever has the seat), `changing` (the
  music is being replaced), `playing`, `radio`. `now` is there exactly when `playing`.
- `playing` and `radio` are shown only while the server's judge has this device in the account's
  seat. Published without it they reach the guests as `changing`, with changes closed, until the
  seat comes (`show` follows) or the host publishes `waiting`; in `start` they are `no`/`no_seat`.
- `now.song` is the same as the `pick` it was, if it was one; `by` is who asked for it, or null.
- `picks`: the guests' requests that wait, wherever they are, at most 40, in play order; the server
  counts them by it.
- `queue`: the first hundred of what plays after `now`, in order, and `more` how many follow them.
  `entry` is the host's own number for that place in the queue, which moves with it; a request's is
  its `pick`. Nothing private and no station is in it.
- `repeat` is `off`, `all` or `one`. `steer`: the host lets the guests steer.
- `by`, in `now`, `picks` and `queue`, is a `participant` this run has had, here still or not. A state
  that credits any other is not shown, and is answered `no`/`no_one` with `ask` null; what else
  came with it (the answer to a change) counts. In `attach` the answer carries the `ask` and
  **nothing is attached**: the app attaches again inside the same wait, crediting only those
  the server has named to it, and after a second refusal nobody. Whoever the server names after
  that, in `people` or an `apply`, is credited again. The view in `start` credits nobody and has no
  picks, as nobody has joined: the host leaves out what a past Jam put in its queue.
- `clock`: the host's own milliseconds, counting through sleep. Only the host makes sense of it.
- `library` rises when the library's index changes; `search` is false when it cannot be searched.

`pulse` goes out every ten seconds with no other publication. `pixels` is base64 of exactly
12,288 bytes: 64 × 64, red, green, blue.

`refused.why`: `already_waiting`, `playing`, `unavailable`, `full`, `gone`, `search_again`,
`changed`, `expired`, and of a steer `not_allowed`, `already`, `radio`.

- `start.record` is the number of the words about a history that the host was shown (1 today),
  and says that one is to be kept. Null: none is, whatever `record` says later.
- `record` is sent only then, as it can be among the app's two frames a second, and never adds one:
  up to eight `notes`, as they happened, the first numbered `n`. `end` takes the last of them with
  it, and says in `last` what number the newest of all there were had (0: there were none). A number
  that is missing on the way or at the end shows, and the history then says that it is not whole.
  `last` is null where the app can't say: something happened that it never made a note of.
  `{"what","pick","song","title","artist","by","actor","before","after"}`: `what` is `number` (the
  library's number for a request, `song`), `moved` (with its places in the list, from 1),
  `host_removed`, `played` or `skipped`; `by` is who asked for it, or null. Since `jams3`, what a
  guest steered, with `actor` that guest's participant (null: the host's, or the player's own):
  `removed`, `jumped`, `went_back`, `cleared` (`before`: how many songs went), `paused`,
  `resumed`, `seeked`, `shuffle` (`after`: 1 on, 0 off) and `repeat` (`after`: 0 off, 1 all,
  2 one); and `moved` and `skipped` by a guest. None of it is sent for a Jam that is not kept, and
  nothing the host does at its own player is among it. The store keeps them in `jam_events` as
  release 1 made it: no table, column or form is new.

### The host is told

| Word | Members |
|---|---|
| `prepared` | `ask`, `draft`, `mode` (`waiting` or `playing`), `within_ms` (30 s, one use) |
| `started` | `ask`, `run`, `proof`, `grant`, `generation`, `link`, `lasts_ms`, `quiet_ms` or null |
| `mine` | `ask`, `jam` or null |
| `attached` | `ask`, `jam` |
| `show` | `run`, `grant`: publish afresh now, under this grant |
| `people` | `run`, `n`, `people` |
| `apply` | `run`, `op`, `grant`, `generation`, `participant`, `name`, `mode`, `change`, `revision`, `clock`, `since_ms`, `within_ms` |
| `search` | `run`, `query`, `generation`, `participant`, `text`, `within_ms` |
| `done` | `ask`, `run` |
| `replaced` | `ask`, `run`, `generation`, `link` |
| `no` | `ask` or null, `why` |
| `over` | `run`, `why` |
| `incomplete` | `run`: something of the history could not be written. Once on each line the host attaches by; the app shows it once |

- `jam`: `{run, grant, generation, revision, lasts_ms, quiet_ms, people}`. **Never the link**:
  the server keeps only its digest, so `started` and `replaced` are the only times it is said. The
  app therefore shows the link for as long as it holds it, and says so when it does not (the
  answer to its `replace` was lost): a lost link cannot be read again, only replaced, which sends
  everyone in the Jam away. A Jam whose `started` was lost is ended, as nobody has its link; so is
  one that a new Start finds there, as after the app was closed and came back: the `proof` it would
  attach by is nowhere but in the app's memory.
- `people`: `[{participant, name, here}]`; `here` false while the place of one away is held.
- `change`: `{"add":{"handle","query","library","next"}}`, `{"withdraw":{"pick"}}`, or one of the
  guests' acts (below, `steer`), as the guest said it. A `clear` is of everything ahead as it stood
  at the `revision` of the `apply`.
- `grant` in a `publish` or `pulse` is the newest the app was told, by `started`, `attached`,
  `mine` or `show`. Under an older one a `publish` is not shown: it may say what was so before.
- `apply` is sent once. `op` rises for the run; the host keeps its own floor and never does one
  at or below it. `clock` is the one in the last state or `pulse` the server took (not one it
  passed over: an equal or lower `revision`, an older `grant`, a `pulse` it answered with `show`)
  and `since_ms` how long ago that came: the host does nothing once its own clock is past
  `clock + since_ms + within_ms`, and refuses with `expired`.
- `search`: a newer one from the same participant replaces the older. A one-character text
  matches only a title that is exactly it.
- `no.why`: `unreadable`, `not_judged`, `no_seat`, `other_device`, `car`, `already`, `busy`,
  `draft_gone`, `no_jam`, `no_one`, `changed`.
- `over.why`: `ended`, `other_device`, `host_lost`, `signed_out`, `restored`, `left`, `car`,
  `quiet`, `twelve_hours`, `erased` (the host's listening data was deleted, and this Jam's history
  with it).

### The exchanges

1. **Start.** `prepare` → `prepared` → `start` with the first view → `started`. After an
   uncertain `start`, `read` first; the draft works once.
2. **Join.** See the guest wire. The host hears `people`.
3. **A change.** A guest's add or withdrawal → `apply` → `applied` or `refused`. One is out at a
   time in a Jam. No answer in five seconds: the guest is told it could not be confirmed, and
   nothing is sent again by anyone.
4. **The state.** `publish` → every guest's `view`.
5. **Managing.** `remove`, `replace`, `end`: never counted against a guest's limit.
6. **Search.** A guest's search → `search` → `matches` → that guest alone, after its membership,
   link and query are checked a second time.

## The guest wire

`GET /jam/<48 hex>` is the page; `GET /jam/<48 hex>/live` the WebSocket, which is bound to that
link. Both are exactly that: no query, escape, other case, slash more, other method or body, no
`Cookie`, no `Authorization`. The page says one thing of the Jam it is for: whether a history is kept.
But for that line it is the same for every link that is a Jam's, and opens the socket. Fetching it
takes no place and is told to nobody.

| Asked for | Answer |
|---|---|
| the page, of a Jam there is | 200 |
| the page, of a link unknown, ended or replaced | 404, the same to the byte |
| either, by a Jam's link, past 240 in a minute over the whole server; by a link that is nobody's, past another 240 | 429 |
| either, with the eight places at the guests' gate taken; the socket, with the 80 for guests taken | 503 |
| the socket, from a page not of `NEXUS_PUBLIC_ORIGIN` | 403 |
| another method; a body; anything else amiss | 405; 413; 400 |
| the socket, otherwise | 101, whatever the link |

Every one of them has the page's headers: its policy (nothing but its own script and style by their
digests, and that one socket), `no-store`, `no-referrer`, `nosniff`, no framing, not to be indexed,
and no camera, microphone, place, screen, payment or USB for it to ask for (`Permissions-Policy`).
A browser cannot read why a socket was refused, so one whose link is nobody's is opened, told
`no`/`unavailable`, and closed.

Text frames, `{"<word>":{…}}`, at most 2 KiB and four a second from the guest, its pings counted;
no binary, no compression. One that cannot be read, or is too many, is the last. All that a guest
sends is held to some 8 KiB a second as well (16 KiB may come at once), as a message in endless
pieces is never a whole one; past it the connection is cut, with no `over`. What is written to a
guest that does not read is held to about 128 KiB in the system besides the server's own 192.

**What is here is promised.** The page always comes from the server it talks to, and an app does not:
one that is installed meets servers older and newer than itself, and a message with one member more or
one word unknown is refused whole. So from the first release that joins a Jam in an app, a change to
any message of the guest's, either way, must be one that every released app still reads, or be made
under a new name that no app is told unless it asked. An app that is told what it cannot read leaves
that Jam to the browser (`unreadable`, "A guest in an app").

### The guest says

| Word | Members |
|---|---|
| `join` | `name`, `terms` (the version of the notice it agreed to; 1) |
| `resume` | `proof` |
| `read` | `n` or null: the state again, and what became of change `n`; once a second |
| `add` | `n`, `run`, `generation`, `handle`, and `next` (before everything ahead: only one who steers may ask). `next` alone may be left out, which is no |
| `withdraw` | `n`, `run`, `generation`, `pick` |
| `steer` | `n`, `run`, `generation`, `revision` (of the view it was pressed on), `do` (one act, below) |
| `search` | `n`, `text` (1 to 64 characters, 192 bytes) |
| `leave` | none |
| `beat` | none; at least every 25 s, and answered at once with a `beat` |

`n` in `add`, `withdraw` and `steer` is one sequence, each exactly one more than the last; `search` has a
rising sequence of its own.

`do` is one of these, each naming what it is meant for as the guest was shown it:

| Act | Members |
|---|---|
| `play`, `pause` | `song`, that of `now`; null while no song is shown (a station, or a silent start) |
| `skip`, `back` | `song` |
| `seek` | `song`, `to_ms` |
| `jump`, `remove` | `entry`, one of the queue |
| `move` | `entry`, `after` (the entry it is to follow; null: before everything ahead) |
| `clear` | none: everything ahead as it stood at `revision` |
| `shuffle` | `on` |
| `repeat` | `mode`: `off`, `all` or `one` |

### The guest is told

| Word | Members |
|---|---|
| `welcome` | `participant`, `name` (as everyone sees it), `proof`, `run`, `generation`, `next` (the next `n`), `next_search`, `picks_max`, `terms` |
| `view` | below |
| `cover` | `song`, `pixels` |
| `pending` | `n` |
| `result` | `n`, `outcome` |
| `matches` | `n`, `found` (at most ten of `{handle, title, artist}`) |
| `no` | `why`, `n` or null |
| `over` | `why`; the socket then closes |
| `beat` | none |

```
{"view":{"run":"…","generation":1,"n":41,"revision":17,"state":"playing","open":true,"search":true,
 "steer":true,"here":3,
 "people":[{"participant":2,"name":"Sam"},…],
 "now":{"song":"…","title":"…","artist":"…","duration_ms":201000,"position_ms":4100,
        "ago_ms":30,"sounding":true,"by":2,"name":"Sam"},
 "queue":[{"entry":"…","title":"…","artist":"…","by":2,"name":"Sam"},…],"more":12,
 "later":[{"entry":"…","title":"…","artist":"…","by":2,"name":"Sam"}],
 "shuffle":false,"repeat":"off"}}
```

- Always the whole state; `n` rises; a lower one is dropped. Unsent ones are replaced by the
  newest. One body serves every guest: **a request may be taken back by the guest whose
  `participant` is its `by`**, whether or not the guests steer. A copied nickname gives nothing, and the server checks again.
- `people` are the guests who are there now, `here` of them; one whose place is only held is not
  among them, and neither is the host, who has no number and no name. The page gives the host a row
  and a mark of its own that no guest's row has.
- `now` is there only while `playing`.
- `queue` is the first hundred of what plays after it, in order, the host's own songs among them, and
  `more` how many follow. `later` has the guests' requests that wait among those, so that each guest
  sees all their own. `by` and `name` are there while an entry is somebody's request, and null for the
  host's own.
- `revision` is the host's; a `steer` says it again. `steer`: the host lets the guests steer. `shuffle`
  and `repeat` are the host's player's.
- A view that would be longer than 40 KiB has its longest titles cut, all to one length.
- `name` is null where nobody asked for the song, and where the one who
  did left so long ago that the name was let go: the last 256 are kept, and those still shown.
- `state`: as the host's, and `host_away` (no fresh word from the host: changes are closed).
  `open` is whether a change can be asked for now.
- Progress may be drawn on from `position_ms + ago_ms` only while `sounding`, up to
  `duration_ms`.
- `result.outcome`: `added`, `withdrawn`, or one of `already_waiting`, `playing`, `unavailable`,
  `full`, `five_waiting`, `gone`, `not_yours`, `search_again`, `changed`, `host_away`,
  `too_fast`, `busy` (the host's `expired` too: not done in its time, since J6), `unknown`
  ("couldn't confirm: check the queue"). Of a steer also `moved`, `removed`, `cleared`, `skipped` and
  `done` (any other act), and `already` (meant for a song that is no longer the one playing: somebody
  was first), `not_allowed` (the host does not let the guests steer) and `radio` (a station has no
  queue).
- Before `welcome`, `no` with `unavailable`, `place_gone`, `full` or `busy` is the last
  word and the socket closes: there is nothing to put right on it. **`busy` to a `resume` leaves the way back as it
  was**: the guest keeps its proof and tries again, with the waits it uses after a lost
  connection, for as long as the Jam may last. After `name` or `terms` the guest may say `join`
  again, within the same five seconds. (The page does not: it closes, and joins anew when Join is
  pressed again.)
- **A place is held while the Jam lasts.** One who loses their line, locks their phone or puts it
  in a pocket keeps their place, name, picks and the right to take them back, however long they are
  away: it goes only when they leave, when the host removes them, when the link is replaced, when
  the Jam ends, or when the Jam has all its places taken (or the server all its guests) and somebody
  new comes in: then the one away the longest gives up theirs, which is written `not_back`. Nobody
  who is connected is ever let go for a newcomer, who is refused `full` (or `busy`) if nobody is
  away. The roster says who is `here`; the guests' own count is of those connected.
- A way back (`resume`) whose proof is not one held is `place_gone`: the link is good, as
  the page's own answer by it shows anybody, and joining again will do. By a link that is nobody's it
  is `unavailable`, as joining is. It counts against the whole server's attempts for Jams' links, not the Jam's joins: with the opening it came by, that is two.
- The `proof` in `welcome` takes the place of the one before it only when the guest is first heard
  from on the new connection, so it says `beat` at once. Until then either is good: a `welcome`
  lost on its way costs nobody their place.
- Eight connections may be open that have not said who they are, over all Jams. For one more the
  link that has the most of them gives up its oldest, which is told `over`/`too_slow`. The server
  cannot know a guest that is coming back before it speaks, so it is those that say nothing that
  give way. What that leaves a guest on a slow network, and what it leaves one who has a link and
  means harm:
  - **No Jam's door is closed by another's.** A link gives up one to another only if it would
    still have as many as that other then has, so a guest who is alone at its Jam's door has its
    whole five seconds to speak in.
  - Put out by a newcomer of its own Jam, an opening has been safe for a second and a half. Until
    the oldest has had that, one more by that link is told `busy`. Put out by another Jam's, as its
    link had the most, it may have had no time at all. So whoever has a link can keep newcomers and
    returning guests waiting at that Jam's door, for as long as its openings last (below), and can
    have them put out there; the page asks again.
  - An opening that is closed without having joined holds nothing from that moment: not one of the
    80 sockets, however long the other end keeps it.
  - **One link can still spend the 240 attempts a minute that are for all Jams' links together**,
    and then every page, joining and return is refused until the minute has passed. The host sees
    none of it, and can end it by replacing the link.
- `too_slow` before `welcome` means that nothing was joined: the page says `join` again by itself,
  after 2, 4 and 8 seconds, and then that too many are joining. Any other loss before `welcome` may
  have been a joining whose answer was lost, and is left to the person.
- Not every `search` is answered: one that a newer took the place of is not.
- `unknown` may be followed by what it turned out to be, once, for the same `n`.
- `no.why`: `unavailable` (an unknown link, or one that has ended or been replaced: the same
  answer), `place_gone`, `full`, `busy`, `name`, `terms`, `too_fast`, `text` (nothing in it to search for, or
  too long), `search_unavailable`, `search_slow`, `read_again`, `out_of_order`.
- `over.why`: `ended`, `removed`, `link_replaced`, `left`, `replaced` (this browser came back on
  another connection), `unreadable`, `too_many`, `too_slow`, `silent`.

### What the page does with it

- **"Open in Nexus Music"** stands under Join where the server's `NEXUS_JAMS_APP` is `on`, for a browser
  that says it is on Android, and at the door alone. It is off unless given; off, the page and its
  policy are what they are without it (`open.html`, which `door.rs`, `page`, puts in; its script and
  style have digests of their own). A press opens
  `intent://<host>/jam/<code>#Intent;scheme=nexusmusic;package=org.medianexus.music;S.browser_fallback_url=<this page>#here;end`
  (the last part escaped): our own Android app and no other, which puts the link in the box on its Join
  page and joins nothing. **The scheme and the path are promised to installed apps.** The page opens
  nothing by itself and says nothing over a line. With no app there, or one from before it could join,
  the browser stays on this page or comes back to it, and the line "If nothing opens, …" is under the button
  from the press on; `#here` shows that line and nothing else. So do `#here2` and `#here3`: a press names
  one of the three that the page is not at, since Chrome loads the page anew, and forgets the name typed,
  where it is sent to the address it is at. Not in a page shown inside another app
  (`; wv)` in what the browser says of itself), which may put an error in the page's place.
- **A song on its way is not a pause.** The host says a song is silent until its player has it. After one
  that played it counts as playing until it sounds, for 3 s at most (`LOADS`), by the app guest's rule
  (`core/src/nexus/jam/joined/line.rs`, `loads`). A Pause answered here ends that at once. At the end of the
  host's queue, where the host stands at its first song, stopped, "Paused" is so much late.
- **Nothing before Join.** Loading it opens no socket and tells nobody; the name is sent when Join
  is pressed, and a name that is too long is refused in words and never cut. There is one button and
  no box to tick. The line "Names and picks are kept in a history" stands in the
  page, hidden; `door.rs` (`page`) serves it seen for a Jam that keeps one.
- **What it keeps**: the proof, the name that was typed and when it was put there, in the browser's
  local storage under `jam <the link's path>`, so that a page the phone has thrown away and loads
  again, or the link tapped again in a message (which opens a new tab), is the same guest with
  nothing asked (J5b fix round 1). No song or search is kept. It is taken out at the press of Leave,
  when the guest is removed, when the Jam ends or its link is replaced, and on load once it is older
  than the longest Jam can be (12 hours 5 minutes), for any link.
  - **One tab is the guest.** A newer tab of the same browser takes the place: the server lets the
    older tab's line go (`over.why` `replaced`), and that tab says "This Jam is open in another tab.
    Tap to use this one." with one button, "Use this tab", and asks for nothing by itself until it is
    tapped; a tab whose line was down meanwhile sees that another has put its proof there, and stands
    aside the same way before it tries again. Two tabs never pass the place between them by
    themselves, and a tab that has stood aside changes nothing that is kept. Loading a tab that
    stood aside again, or coming back to one the browser had thrown away, is choosing that tab: it
    takes the place without the tap, as a new tab would (the lead's ruling, 16 Dec).
  - **Known limits, not cured** (ruled not ordinary use, 16 Dec; there is no lock across tabs):
    Join pressed in two tabs of one browser before either is answered makes two guests; and two
    tabs coming back at the same moment with the same proof (the link opened again while the first
    tab's way back is on its way) can, in one order of answers, leave both standing aside with a
    proof the server no longer knows, and that guest joins again as somebody new and cannot take
    back their waiting song (the host can). Nobody else is touched by either.
  - **Whoever uses the browser is that guest.** Anybody who opens the link in the same browser
    profile while the Jam lasts comes in as that guest, with no name asked: they can add songs as
    them and take back their waiting ones. A tab kept the same before; now any tab of that browser
    does, and closing the tab no longer ends it.
  - **A browser that will not keep it for all its tabs** (some private windows, storage switched
    off) keeps it for the tab, as before, or for the page alone; and says beside Join "Already
    joined? Go back to the tab you joined in to keep your name and songs."
- **Its place let go while it was away** (`place_gone`: the host removed it, or a full Jam gave its
  place to somebody new), and the Jam goes on: it says "Your place in this Jam was let go while you
  were away. Join again.", the proof is taken out, and the name stands in its field, so that coming
  back is one press of Join. It is a new guest: the songs asked for before stay in the list under
  the name they were asked for by, and only the host can take those away.
- **Is the line there?** In sight it says `beat` every 2 s. After 2 s without an answer, so some four
  seconds after the last word, it says "Reconnecting…", draws nothing on, and calls the song "Was
  playing"; after 10 s without one it opens another line.
- **Out of sight** for 30 s, once it is in, it lets go of its socket, and its place is held. In
  sight again it comes back within a second, each page at a moment of its own. The half minute is
  counted from when it was hidden, whatever the network does meanwhile (`online`, `offline`).
  Nothing is opened, and no first word (`join` or `resume`) is said, while the page is hidden: a
  way back, or a Join tried again after `too_slow`, that comes due while it is hidden waits until
  it is seen, and a line that finishes opening while it is hidden is closed with nothing said. A
  `welcome` that comes while it is hidden (its first word went out in sight) keeps its proof, and
  the line is let go at once, with no `beat` and no change said again; seen, it comes back once,
  as the same guest (J5b fix round 2).
- **Leave** is leaving at the press, whatever the line is doing: the goodbye is said if the line
  takes it, and nothing of that line is heard any more. If it did not, the server holds the place
  as for one away, and nobody comes for it.
- **Trying again.** Every wait is a quarter more or less, by chance.
  - A lost line: 1, 2, 4, 8 and then 15 s apart, for as long as a Jam may last (12 hours and five
    minutes from the loss), and only while the page is in sight. It begins
    at 1 s again only once a line has stood for 20 s, so a server that lets it in and cuts it off,
    or says `out_of_order`, is not asked any faster.
  - A search: after `busy`, `too_fast` or `search_slow`, or 5 s without an answer, 2, 4, 8, 8 and 8 s.
    Then a sentence and a button. While the line is away no try is used up.
  - A change that was `busy` or `changed`: the same waits; `too_fast`, 6 s each time. Then a
    sentence. A Clear is never made again by itself, whatever it was: only the sentence, which for
    `too_fast` says how often a queue can be cleared. One that is `unknown` is never made again by
    itself either: the list is read instead, as after `unavailable`.
  - A `read` that came too fast: the same waits.
- **A change lost with the line**: if the `next` of the new `welcome` is its number or a lower one,
  the server never had it and it is said again; if not, `read` asks what became of it.
- **Numbers.** `no` names a number and not what it was of, so the page's searches begin at
  1,000,000,000, which the rising sequence allows, and no change ever has the number of one.
- **Searches** go half a second after the last key, the newest only, and no more than twelve a minute
  are asked of the host: one refused before that (`busy`, `too_fast`) is not counted.
- **Limits are said first**: one's five songs always, and the list's forty from the thirty-fifth, what
  is on its way counted.
- **The end** is "The Jam has ended.", whatever ended it. A page that comes back by a link that is
  nobody's cannot know which it was: "The Jam has ended, or its link was replaced."
- **"Host", "You" and "Someone who left" are marks**, each an element with a look of its own, and no
  name is ever in one. For those who hear the page every other guest's name has "guest" before it,
  unseen.
- What people typed and what files say of themselves is text in an element of its own, with its own
  direction; what turns the direction of text is taken out here too. Of "Sam (2)" the number has its
  own element, which is never cut off.

### A guest in an app

`core/src/nexus/jam/joined.rs` decides, for both apps; the app has the socket, the thread, the clock
and the screen. What happens is handed in with the time, each call gives back what the app does next,
and `due` says when it is to be called again. What is drawn comes from `shown()` alone, and what is
pressed goes in as a `Press`. It is the page's rules above, held by the page's own tests ported to
`joined/tests`, and all of it holds but for what is said here.

- **The door is the page's.** The app opens `wss` at the link's origin and path with `/live` after it,
  and says that origin as its `Origin`, as the page does; no cookie, login, device or account of the
  person's goes with it, and no redirect is followed. The server needs nothing new for it, and cannot
  tell the one from the other. So a link to any server's Jam will do, and that server learns the name
  that was typed and nothing else.
- **Nothing is kept.** The proof is in memory. An app that is closed whole has left its place held, and
  joins again as somebody new.
- **Out of sight** is for the app to say (`sight`), and then holds as it does for the page: half a
  minute, and the line is let go. It is the app that is out of sight, not the Jam's screen: a guest
  who looks at another screen of the app is in sight. A phone says it as its screen goes off or
  another app comes in front; Windows, whose Jam goes on from the tray, never does.
- **One Jam at a time.** A `Join` while in one does nothing: that Jam is left first.
- **Play now** is two changes, made as one: an `add` with `next`, and then a `jump` to the entry it
  became, known by being the guest's own and new since the press. `already_waiting` jumps to the one
  that waits. It is a `jump` too while a silent host waits, and starts the music. It starts nothing
  once the moment has passed: the line lost, the app put away, `unknown` for an answer, or half a
  minute gone since the tap. A jump that was heard before that and is refused after it is not made
  again. The song is then next, and that is said. Where the host does not let the guests steer it is
  a plain `add`, and so it is in a station.
- **A song of one's own library** is looked for in the host's by title and artist, then by title alone.
  Only one that is the same in both, but for capitals, accents and marks, is played or added by itself.
  Otherwise, and whenever it cannot be looked for at once, the search is shown for the guest to choose
  from, and nothing starts by itself. Neither a library's number nor an address is ever sent.
- **What an app cannot read** ends the Jam in the app, and it offers the browser: also a refusal that no
  server of today gives.
- **A Clear against an older server.** A server built before 23 December 2026 counts a Clear among a
  guest's own changes, and refuses a quick one `too_fast` for that; the app then says how often a
  queue can be cleared, which is not the reason there. Nothing on the wire tells the two servers apart,
  and the advice does no harm.

## The hosting app's rules

`core/src/nexus/jam/host.rs` decides; the app has the threads, the player, the window and the
line. What happens is handed in with the time, and each call gives back what the app does next,
in order. An edit of the queue is asked for with `Do::Queue` or `Do::Take` and has a number. It is
made at once or not at all, after `checks` has said that this number is still to be made, and
`edited` says what came of it. The player's own news may come between: a new queue that the songs
went into by themselves settles the edit, its number is then nobody's, and the app's turn at it
makes nothing. So nothing is edited twice for one `op`, whatever the player or the line did
meanwhile.

- **Which entry is which.** An entry a guest asked for has a mark, `Song::request`: a number of
  the device's own, never saved or sent, that moves with the entry. A request waits while its
  entry is ahead of the current one and queued by hand. Moved out from among those, or cleared, it
  waits no more; undone, it waits again; if it plays it is credited all the same. Two entries with
  one mark are nobody's, and no edit touches either.
- **While nothing plays** requests are a list in memory, in no queue, and what the host has in a
  paused queue is neither shown nor hinted at. Once the device has the seat and is heard, the list
  goes behind what the host has queued by hand. A request that was begun and never heard is still
  the first of them, and can be taken back or cleared as the others can: the player then stands on
  the next, as silent as before. While it is being begun, and once it plays, it can not. One that
  cannot be played is skipped as any song is, and does not wait again.
- **"Play first request"** beside a paused queue puts that request on, the others behind it, and
  then what the host had paused: the song the queue stood on, from where it was paused (since J6;
  that entry once, by its number, not another copy of the song; not across a restart), and the rest.
  Nobody is told of any of that until it sounds. A guest's Play or Jump while nothing plays does the
  same.
- **A new queue** is asked about first (`carry`, which changes nothing) and reported once it is in
  place (`carried`): the waiting requests go straight behind its first song, in order. If that song
  is itself a waiting request it is that one, once. A state goes out after it even if it looks the
  same, as no change meant for the queue before is made to this one. A request that has been heard
  waits no more, wherever the player then has it.
- **A change** is checked at the player against all of: the run, its number, its time, the grant,
  the link, the list it was meant for, the queue not replaced since, the search and the library it
  was found in, whose it is, the song playing and those waiting, five each and forty in all.
- **What is sent** is made when it goes, so that the newest state is the only one there is. A state
  goes when the guests would be shown something else, or the song is not where they would draw it;
  its answers go first, changes before searches. A search whose two seconds are over is not
  answered.
- **Sent away at the press.** From Remove on nothing of that guest's is done, and from Replace on
  nothing of anybody's, whatever the server had sent on already: it is `changed`. If the server
  then says that the guest is there still, or that the link is the old one, they are let in again.
- **Asked once.** Start, Remove, Replace and End are never said again for want of an answer. After
  five seconds without one to Start, Remove or Replace the app reads how things stand; after none
  to `prepare` it says that nothing was started, and after none to `end` it does nothing more, as
  it has let go of the Jam already and the server ends one that says nothing. A Jam that a Start
  made and nobody was told of is ended; a link whose answer was lost is gone, and the app says that
  there is none to show. What ends a Jam while it is being started stops the Start, and is said.
- **On a new line** the state goes first, with `attach`. What became of a change that was asked for
  on the old one is in that state, and is said by itself only if it is done after that.
- **The notes** for a history are found by looking at the list and the song the queue is on each
  time anything happens, so nobody who moves or removes a song has to say so. A song left with more
  than fifteen seconds still to come was `skipped`; one of the host's own that never sounded is not
  mentioned, and a request that was taken back or cleared before it sounded is that and nothing more.
  Sixty-four are held while there is no room on the line; past that the oldest goes.
- **A guest's steer is decided twice** (J6). The line decides it on what it has, and the window
  does it later, after anything the host pressed meanwhile. The window asks the same rule again
  (`Host::checks`, one function for both): the run, the time, the switch, the seat and grant, the
  mode, the guest still there, and the song the steer names still current (or, for Remove, still
  not). If it no longer holds nothing is done, and the guest is told what the line would have said:
  `already` for a Skip or Back of a song that has gone, `changed` for the rest, `not_allowed` when
  steering was switched off meanwhile. A Play or Jump from waiting is checked the same way and also
  needs its request still waiting.
- **Begun** means the device has begun loading the chosen request, not that it was heard: a stream
  that then fails can leave a `jumped` or `resumed` with no `played` after it.
- **Seek** goes no further than one second before the end. In a song whose length is not known it
  is refused `changed`: the page offers no bar for one.
- **Stations.** A station, playing or ahead, is never shown to guests by name, address or number,
  is never anything a guest can steer, and is never in a history. A guest's Clear leaves stations
  where they are. They are 0.x's: the 1.x apps play none, so a 1.x host's `state` is never `radio`,
  and nothing is refused for it. The word is still in the wire, in core and on the guests' page.
- **A guest's Move** is kept as the entry the guest named, with its places before and after. The
  host's own moves are found by looking, as before.
- **A guest's Play of a request while the queue is stopped** puts it before the paused song, which
  keeps its place and where it was paused. A guest's Jump passes over what was before it, as the
  host's does.
- **Known limits, not cured** (J6, the lead's ruling, 16 Dec):
  - While nothing plays and the stopped queue stands on a request, a guest's "Play next", or Move
    to the top, puts their song first only among the others: the one the queue stands on stays
    first, the guest is told it was done, and Play starts that one.
  - A request a guest moves out from "Next in queue" waits no more, and its owner gets the place
    back. If another guest's "Play next" brings it back it waits again without being counted, so
    one guest can have more than five waiting; with forty waiting the newest drops out of the list,
    and its owner can no longer take it back although it is still ahead.
  - While nothing plays, a guest's Clear takes every request that guest was ever shown, also one the
    host had dragged out of the list and back before the press arrived, which the guest did not
    see when they pressed.
  - A guest's Clear of a very long queue is done one song at a time at the window: a queue of
    thousands can hold the window for a moment.
  - A guest's Clear while the host's Undo is offered takes those songs out of what Undo would put
    back too; and if the host adds a song at the same moment, the history's count of what the Clear
    took can be short by one.
  - A request heard twice has the same handle both times, so a late Skip or Seek meant for its first
    turn can act on its second.
  - A host song that an insert pushes from the hundredth place to the hundred-and-first loses its
    handle: a guest's press on it says the song is not in the queue any more, and if it comes back
    into the first hundred the page shows it under a new handle (17 Dec).
  - In the rare case the server refuses a state because it names a guest the server does not know,
    the app names only the guests the server has told it of (after a second refusal, nobody) until
    the server names them again: meanwhile their waiting songs show with no name, those past the
    first hundred are not listed, and Take back of one says it is gone (17 Dec).
  - A steer with revision 0 gets past the lower bound until the host's queue is first replaced
    (while nothing plays, a Clear too). It is let through because that bound only stops a press
    meant for a queue that was replaced since, and before any replacement there is no older queue
    to mean; at worst a guest's page that sends 0 can do what a press on the oldest state could
    (each steer is still checked against the song or the entry it names, by a handle it must have
    been sent; a Clear on 0 is `changed` while a song plays and takes nothing while none does), never
    anything a right revision could not (17 Dec).
  - While nothing plays, a guest's Move of a request that waits in no queue, to go after a request
    in the host's stopped queue, is refused `changed`, and the page asks the guest to look again
    (17 Dec).

## Limits

| Scope | Limit |
|---|---|
| Member | one connection; 5 unplayed picks; 10 changes a minute, 2 at once, for all but the player and Clear; 12 plays, pauses, skips, backs, seeks and jumps a minute, 3 at once; 1 change pending; 12 searches a minute, 1 out; 4 frames a second; 2 result sets for 60 s; 32 outcomes for 2 minutes |
| Jam | 20 places, held ones counted, the one away the longest giving way to a newcomer; 40 picks; 40 joins or returns, 60 changes and 45 searches a minute; of the changes, 20 skips, backs and jumps and 2 clears; 8 changes waiting, 1 out; 4 searches out; the host asked 3 things a second |
| Server | 8 Jams; 64 guests; 8 openings not yet joined; 240 page or socket attempts by links that are a Jam's and 240 by others, 120 joins, 240 changes and 180 searches a minute |
| Times | change 5 s; search 2 s; join 5 s after the opening, 1.5 s of them safe; guest silent 60 s; a place held while the Jam lasts; draft 30 s |
| Run | ends after 15 minutes quiet or 12 hours; frozen 20 s and ended 80 s after the host's last word (a line silent for 75 s is closed, with no wait); 70 s to come back after a lost line |

A count a minute is of any sixty seconds; a member's changes are two at once and one more as each
six seconds pass, so eleven fit in one minute and ten in the next. A Clear is outside the
member's own counts, as nothing makes it again when it is refused: only the Jam's count of clears,
and what every change is held to, bounds it. A change or a search refused
before the host hears of it (`busy`, `changed`, `too_fast`) uses up nothing of the member's own,
and a search refused leaves the one before it as it was. The host's last word is its last
`publish`, `pulse`, `applied`, `refused`, `matches` or `record`, whatever it said: no other message,
and no heartbeat of the line's, keeps a run. Quiet is time in which the account's judge has not had the
host's device sounding: a silent start, a pause. Only sound ends it, and no guest, request, new
queue or new link does. Addresses are neither counted nor kept.

## The history

A history is kept of every Jam unless the host has switched off "Keep a history of my Jams" in the
Windows app's settings. The setting is one account's on one PC, and on until that person switches it
off there. It is looked at when a Jam starts and is never sent by itself. Before Start the host reads
that a history is kept, that whoever runs the server can read it and that Settings switches it off,
or that none is; what is in one stands beside the setting. Guests are not asked: the page says in one line that a history is kept,
before they join, and that line is there only if one is.

**What is kept**, in the server's data file (form 100, `server/src/store/data.rs`), and nowhere else:

| Table | A row is | It has |
|---|---|---|
| `jams` | one Jam | when it started and ended, what ended it, whether the history is whole, the number of the words the host was shown, the life of the account's listening data at its start |
| `jam_people` | one guest who joined | their number in that Jam, the name they typed, when they joined, when and how they went |
| `jam_events` | one thing done | its number and time; added, withdrawn, moved, removed by the host, played, skipped, link replaced; who did it and whose request it was; the song's title, artist and library number; its places |

No link, proof, address, search, device or picture of a song is kept, and nothing of it is in a log.
Title and artist are what the host's app says of its song, up to 120 characters each. **Who asked for
a song is the host's app's word too**: `added` is written when a song shows in the list the app
publishes, by the guest the app names, and the server checks only that this guest has been there. What
the server knows itself is who came and went, what a guest took back, and a link replaced. It is the
host's own history, and nobody else reads it. A Jam has
a number of its own here, which leads to neither its run nor its link.

- **The times are the server's**, taken as each thing reaches it. What only the host knows (what
  sounded, what it moved) comes in `record`, some moments later.
- **Nothing waits for it.** What is to be written is put in a list in memory (1,024 over all Jams),
  and one task has it written by the thread that writes everything, in as few steps as there are
  Jams in it. What can not be written (a full disk, the limit for data, that list full) is not tried
  again: that Jam keeps no more history, the host is told once, and the Jam goes on.
- **There is an end to it**: 1,000 people, past which only those already there are followed, and
  4,000 things done, past which nothing more of that Jam is written. `NEXUS_DATA_BUDGET` counts it.
- **Whole** means that the host's app ended the Jam itself, with `end`, and that every note up to the
  `last` it named was written. The app says `end` for the host's own End, and also when it signs
  out, is closed, goes offline, moves the music to another device or to the car. Any other end leaves
  one that says it is incomplete, as the server can't know what the app had still to say: the host's
  line lost (or an `end` that never arrived), quiet, twelve hours, a server that stopped. Once one line of a Jam has been refused for want of
  room, none after it is taken.
- **A word there that a version does not know** (how somebody went, what was done) is shown as
  such, and the rest of the page with it.
- **It is the account's, as its listening history is.** "Delete my listening data" deletes all of
  it in the same step, and ends a Jam that is keeping one first; what was on its way is refused, by
  the life each Jam was started in. An account that is removed takes it along, and nothing of it
  goes to what is kept of removed accounts' plays. Data put back from a copy brings back no Jam that
  was deleted with the listening data since, as each has the life it was started in; the rest are
  there again (one deleted by itself too, as no note is kept of that). The nightly copies hold
  what was deleted for seven nights more.
- **It is not listening.** No play is counted from it, and the recap has nothing to do with it: the
  songs a Jam plays are the host's plays, recorded as any others are.

The host reads it in the Jam panel, "Past Jams", by three calls of the signed-in kind
(`POST`, with the account's own bearer). They are there only while Jams are on, only an app's
session may use them, and they know of the caller's own Jams alone. **With Jams switched off again the
histories stay** in the data, and can be neither seen nor deleted one by one; "Delete my listening
data" takes them then too.

| Path | Asked | Told |
|---|---|---|
| `/nexus/api/jams/list` | `after` or null | 20 Jams, the newest first, and the `next` to go on `after` |
| `/nexus/api/jams/one` | `jam`, `people`, `events` | that Jam, the 50 people after that number and the 50 things done after that one; `more` |
| `/nexus/api/jams/delete` | `jam` | done, whether it was there or not |

Each Jam is told as `{jam, started_ms, until_ms, on, whole, people, songs, ended}`. `ended` (J5b) is
the word of what ended it, as written, or null while it is on or if none was written (the server
stopped); a reader before J5b passes it over, and the app reads one that is missing or that it does
not know as null. The words a host reads are decided in one place, `Ending::past` in
`core/src/nexus/jam/app.rs`: a whole one says nothing but how long it lasted; `quiet`, `twelve_hours`
and `host_lost`, which the server decides and which are never whole, say "Ended after 15 minutes
with nothing playing", "Ended after 12 hours" and "Ended when the server lost contact with the
host" (the history is the account's and names no device, so it is never "this PC"); any other that
is not whole says "Incomplete", as it may truly lack its end or more.

A guest's steering is said under that guest's name: the app joins each thing done's `actor` to the
people of that Jam it has read so far (J6), and one it has not read of says "A guest". A guest's move
and skip are kept with release 1's words `moved` and `skipped`, under the guest as `actor`; the host's
own are the host's (`actor` 0) and say "You".

The app offers to delete one only once it has ended. The call itself takes one that is on as well: it
stays deleted, and nothing more of it is written.

## What ends a run

Another device taking the seat; the host's line lost for more than seventy seconds, or closed for a
reason that gets no grace; the host signed out or its account switched off; data put back; the
host leaving on purpose or going to the car; the times above; `end`; the host's listening data deleted,
if the Jam keeps a history; the server stopping. The
link, every member, every proof and every waiting change stop working in the same step, before
anyone is told.

The seventy seconds are the Jam's own. The account's judge still keeps the seat for ten, so a host
back later than that takes it again with its next report, and another device that plays meanwhile
ends the Jam. The app counts the same seventy (`GRACE_MS`), and an older one its own ten: it does not
attach after that, and its guests wait for nothing. A line opened for Jams that is refused outright is
tried again at least every eight seconds of the seventy (`REOPEN_JAM_MS`). While a Jam waits for its host, `end` is taken
from that device and session on any line, for that run only, and is written as `host_lost`. The app
says it on its next line when the host pressed End and no answer came (`Host::owed`).

Nothing that names a person, a song, a search or a link is written to a log, a count or an error:
each such value prints as its type alone.

## Who else sees a link

A link is in the address of every request a guest makes, the page and the socket alike, so each
thing between the guest and the server sees the whole of it, and whoever has it can join until the
Jam ends or the link is replaced.

- **Whatever stands in front of the server**, such as Cloudflare, sees every link, and with it
  what the guests and the server say to each other.
- **The proxy.** With the block `server/README.md` gives (`access_log off`, errors to nowhere) no
  link is in its log. Without that line its ordinary access log holds every one in full.
- A link opened as `http://` is sent on to `https://` before that block is reached, and the proxy
  may write it to the host's ordinary log. The app and the page only ever make `https://` ones.
- **The page shares its origin with the Nexus admin page** (but where `NEXUS_ADMIN_ORIGIN` gives that
  page an address of its own), so in one tab the two share their session
  storage, and in the whole browser their local storage: a fault in either script could read what
  the other keeps there, the admin's session (session storage) or a guest's way back (local
  storage, in any tab). Today neither can be made to: each names its one script by its digest, loads
  nothing else, and writes what people typed as text alone. Nothing else is ever to be served from
  the public origin, by the server or by the proxy, but the music's `/rest/` and `/api/image-proxy/`,
  and those only as `server/README.md` says ("Setting it up beside the proxy"): with the proxy's
  `Content-Security-Policy: sandbox; default-src 'none'` on every answer, so that nothing there can run
  as a page of this origin and read that storage. An admin opens a Jam's link best in another tab than
  the admin page's.

The app says so in one line before Start, and again wherever it shows the link or its code. It
cannot know what stands there, so it says "whatever".
