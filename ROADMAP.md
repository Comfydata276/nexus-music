# Roadmap

## 1.x

1.x plays from [Aurral](https://github.com/lklynet/aurral), through the Nexus server in
`server/`. It isn't released, and has no date. What it needs, and what of 0.x it no longer does,
is in the [README](README.md).

These are written. A ticked one has been tried in the whole app, on a test machine that runs
Windows apps under Wine, against a real Aurral with made-up music. The others are still to be
tried so before 1.0: until one is ticked, don't count on it. The ticks are from the builds of 24
and 25 December 2026; what has changed since is not tried again by itself.

- [x] Signing in, the library and its covers, playing a song as it is and converted, search with a
      typing mistake, likes, making a playlist, adding to it and taking out of it, the queue. What
      0.x keeps on the PC stays as it was.
- [x] Asking for music that isn't in the library: finding it, asking for a song, an album or all of
      an artist's, the Requests page, taking a request back or trying again, and links pasted into
      the search box. Also when the server or Aurral is away for a while, when an answer is lost,
      and when the app is ended right after a press. What arrives disturbs neither the song that
      plays nor a download that is running.
- [ ] The rest of asking: two people asking for the same music, an album that is only partly here,
      and Offline mode, which takes the Requests page away, so that nothing can be asked for or
      taken back until it is off.
- [ ] Beside it: artists you might like, similar artists and an artist's popular songs and story,
      30 seconds of a song that isn't here, and deciding on a file that needs a check.
- [x] The installer, and 0.x updating itself to 1.x: what 0.x has stays, 1.x says that it starts
      fresh, going back to 0.x and to 1.x again works, and uninstalling leaves the songs, settings
      and sign-ins. Installing by hand while the app plays; an installer stopped half-way, a folder
      it may not write to, a full disk; a download that is cut off, damaged, stalls, or is no
      program though its checksum is right. An update offered and installed on the sign-in screen,
      and looked for again by itself.
- [ ] The rest of updates: that no update is looked for in ten minutes of failed sign-ins,
      choosing between Stable and Beta, and the keyboard in the window that the installer has just
      opened again: under Wine no key arrives there, and only real Windows can show whether that is
      Wine's doing. (Elsewhere Shift+Tab and Enter press the sign-in screen's Update button: 10 of
      12 tries did, and the two that didn't were in that window.)
- [x] A newer build of 1.x over one that has been used: pins, theme, sorting, the queue and its
      place, Recently played, a download and settings are as they were.
- [x] Playlists: moving a song, renaming, deleting; an open page follows what another device
      changes. Songs that the library no longer has, where Aurral still lists them, stay in the
      list, dimmed, and pressing one starts nothing. Of several rows only the library's songs are
      liked, added, dragged in or saved from the queue, and adding or saving says that the others
      are left out. In Offline mode adding, moving, renaming, deleting and making a playlist each
      say why they can't be done.
- [x] A playlist's picture made from its songs' covers: it follows a change made here, on another
      device or while the app was closed, stays when Aurral is away, and gives way to a picture
      given in Aurral. (As a rule a playlist shows the picture that Aurral draws itself, and that
      stays as first drawn; the covers were tried on playlists whose picture had been taken off in
      Aurral. After a start without the server the side bar has no playlists until the server is
      back.)
- [x] Bringing playlists over from Spotify: a name spelled a little differently is found, what isn't
      in the library is listed and written to a file, what wasn't found can be asked for and goes
      into the playlist when it comes, a list that Aurral refuses doesn't stop the others, a list
      brought over again gets only what is new, and a second press makes nothing twice.
- [ ] The rest of playlists: pinning.
- [x] A playlist that Aurral makes itself: playing it and Next, playing on from the PC when Aurral
      has filled it anew, and Play after the app was closed meanwhile. The menu of its songs offers
      neither liking them nor adding them to a playlist, and it can't be renamed, deleted or
      changed. Kept downloaded, it plays on from the PC when it has been filled anew; its old songs
      go when it is opened after something else has played, but not one that a downloaded album has
      too; and nothing goes while Aurral is away. Next just while Aurral has emptied it plays the
      last old song on, and the new songs follow by themselves (tried in a Jam).
- [ ] The rest of such a playlist. What is fetched when it is kept downloaded and filled anew: in
      the one try the right songs were there in the end, but three of the last filling were asked
      for again.
- [x] Songs that are gone from the server when their turn comes: several in a row are said in one
      sentence, and until then each of the next three is asked for once in five minutes. With
      Autoplay off, one pressed by itself in the search gives way to its radio, and a gone one that
      is the last of a playlist stops the music.
- [x] The rest of an album arriving while its page is open: the songs come onto the page by
      themselves, and into the queue if the album plays from it.
- [x] A song that Aurral has recognised, and so given another ID: once this PC has read the library
      anew, its download goes along, with its lyrics, and it isn't fetched again, neither when its
      playlist is opened nor ahead of its turn; and a downloaded one that waits in the queue still
      plays. On a search page that is still open the first press passes it over and has the library
      read anew; after that the same row plays it. (One that isn't downloaded is passed over when
      its turn in the queue comes; seen in a Jam.)
- [x] Home's "It's been a while": an album played goes from it and stays gone after a new start,
      also when another PC played it while this one was closed; with three albums left it isn't
      shown; and it fits a small window.
- [x] Home after a start in Offline mode: it is there, whole, and an album played offline goes from
      "It's been a while". (One that another device played today still stands there until the server
      is back.)
- [x] Of downloads: a song of a low sample rate at a chosen quality, playing one with no server, and
      a downloads folder of your own, in which your own files stay as they are. A downloaded song's
      lyrics stay when the server no longer has them; a song added to a downloaded playlist while
      the app was closed is fetched at the next start; and a song that is on two albums plays from
      the one download on both, also when Aurral goes away in the middle of it. With its download
      removed, such a song is dimmed on both in Offline mode, and pressing it says why it can't
      play.
- [x] Songs kept as they play: they play in Offline mode, also one whose download was removed there.
      In a folder of your own they have a folder to themselves: past the limit the song played first
      goes, clearing leaves only the one playing, and your own files stay as they are.
- [ ] The rest without the server: downloads and their quality, Offline mode, and songs fetched
      ahead.
- [ ] Sound: gapless, crossfade, evening out volume, the equaliser, mono, exclusive mode and the
      choice of output device.
- [ ] What plays next: autoplay, "Start radio from this song", mixes and their rules, ratings.
- [x] Of lyrics and searching in them: a song found by its words plays when pressed, All shows four
      of them, one word alone finds none that way, and a song that has just come is found within
      minutes. With the Nexus server away there are the ordinary results and no error; one that has
      no lyric reader isn't asked, and nothing is said of it. For a downloaded song whose lyrics
      were never opened, in Offline mode the page says that none are kept on this PC and that the
      server can't be asked, and opened again once it is off it has them.
- [x] More of lyrics: all the songs that a line is in are found, also with one typing mistake in it,
      by words that Aurral has from the internet, and while music comes in, when the open results
      stay as they are. In Offline mode nothing is found that way and the server isn't asked. The
      lyrics page says when it couldn't ask, and has the words by itself once the server is back.
      (Not if the lyrics were all that failed and the music is paused: then the page has to be
      opened again.)
- [ ] The rest of lyrics: words that are slow to come, and in Offline mode a song that has none.
- [x] What a song's file holds: "Song details" says the kind, kHz, kbps and, where it has them, the
      bits of FLAC, MP3 and M4A, Apple Lossless too, some minutes after the server has read the
      library. The line under the song that plays says what arrives: with a limit of 192 kbps an MP3
      of 192, one of 160 for a song of a low sample rate, and the file as it is where it is within
      the limit. A song downloaded at 192 says so in Offline mode. (Tried in the Windows app. The
      phone app has it too, and there it is still to be tried.)
- [ ] The rest of what a file holds: a song whose file is replaced by a better one.
- [x] One song on repeat on the phone, followed on the PC: it is shown as playing in every round.
      (After repeat was switched off, the PC showed the next song some 8 seconds late. The phone's
      half of that is changed since, and still to be tried.)
- [ ] The rest of more than one device: playing on another and steering it, "Continue here", and the
      choices that follow an account.
- [x] Jams: hosting one, and guests in their browser: they see each song's cover, also one that is
      only on the web, find songs and add them, and the host's PC plays them; a song already waiting
      is said to be, results that are too old are looked for again, music that only waits as a
      request isn't offered, and an album that has just come is found. A song that has gone is
      passed over. A playlist that Aurral makes itself can be the music. The host's new music
      password doesn't disturb it. While a Jam is on there is no listening to files that need a
      check, and with an empty library none can be started. Past Jams names the songs. A Jam ends
      after 15 minutes without music: the host is told once, and the guests' pages say so. (When the
      host's account gets another music user meanwhile, the Jam goes on over an empty queue until
      the first one is back.)
- [x] The notices of what is recorded: before OK nothing is, before the recap's own notice is
      answered its details aren't, and that notice comes again at the next start. "Delete history":
      what was recorded is gone, the next play is recorded again, and the answer stands.
- [x] Of your stats: a song among the top songs plays when pressed; one that isn't in the library is
      dimmed, and pressing it says so, as it does for an artist who isn't; and an artist with songs
      in the library and outside it stands there once.
- [ ] The rest of your stats.
- [ ] Media keys, the mini player and diagnostics.
- [x] The server, all of it tried without the app: folders that Docker made itself (it says what
      to do, and starts once that is done), a wrong address in its settings, a mistake in the file
      with the reader's sign-in, that name typed with other capitals, Aurral with password sign-in
      switched off, a full disk, its own damaged data put back from a night's copy, Aurral put back
      from an older copy (who can't play then is put right on the admin page), and that no name,
      email address or password is in its log.
- [x] With a library of 10,000 made-up songs: typing in the search while the library is read again,
      and turning the wheel on the page of an artist with over 100 songs on offer, both
      quick. The server, tried by itself, reads such a library, its lyrics and what its files hold.
- [ ] The rest of it with a library of many thousands of songs, among it: the first sign-in, pages
      and covers, playing while the library is read again and the memory that takes, long playlists,
      thousands of downloads, and starting with all of it in the queue.

Open from 0.x:

- [ ] Updates are signed with the project's own key, so they don't depend on GitHub alone.
      This one needs a decision: where the key is kept, and what happens if it is lost.
- [ ] The controller is split up area by area as each is worked on. `src/controller/` has the
      areas that have a module of their own.

### Suggested, not yet decided

- A licence for this repository.
- Discord presence, share links for playlists, browsing by folder, and playlist folders.

### Not planned

- A browser engine inside the app.
- Fetching lyrics from the internet in the app: they come from the server.
- Downloading music from its sources in the app: it asks the Nexus server, and Aurral fetches it.
- Internet radio, and passing plays on to Last.fm or ListenBrainz.
- This app on systems other than Windows.

# The history of 0.x

0.x was the app for Navidrome, with Lidarr for asking for music. What follows is its plan as it
was carried out, and says nothing of 1.x. It comes from a review of version 0.23.1 by four
independent reviewers in November 2026. Each release below takes one theme from that review. A
ticked item has shipped; the version it shipped in is beside the heading.

## Where 0.23.1 stood

Average of the four reviewers' scores, out of 10. The yardstick was "an app you'd happily use
every day in place of Spotify's desktop client".

| Category | Score |
|---|---|
| Features and completeness | 7.9 |
| UI and UX design | 7.5 |
| Audio playback | 7.3 |
| Performance and resource use | 7.0 |
| Code quality and maintainability | 6.5 |
| Security and privacy | 6.4 |
| Correctness and reliability | 6.0 |
| Testing and release process | 5.4 |
| **Overall** | **6.8** |

The feature set scored highest. What held it back was how the app behaves when something
goes wrong, and how little is checked automatically before a release. The order below
follows from that.

## 1. Reliability (0.24.0)

Things that lose data or interrupt the music.

- [x] A server that answers with an error no longer signs you out and stops the music; only
      a refused sign-in does. Signing in again keeps the queue.
- [x] Likes, ratings and plays made offline are kept until the server has accepted them. A
      proxy's error page counts as "try again", not as sent.
- [x] Changing Lidarr's address to a different host forgets the saved key, so it is never
      sent somewhere it wasn't meant for.
- [x] An update is installed only if it matches the checksum GitHub publishes; with no
      checksum it isn't installed.
- [x] MP3 and Ogg Vorbis songs are no longer trimmed twice where one song joins the next.
- [x] Seeking in a song that is being converted no longer counts the play twice.
- [x] Artwork that failed to load is tried again once the connection is back.
- [x] `scripts/check` fails when the build fails, and `scripts/release` runs the tests
      before it publishes.

## 2. Streaming that survives a bad connection (0.25.0)

- [x] A stalled stream doesn't freeze the player: Next, Stop and seeking act at once.
- [x] A stream that has gone quiet is reconnected and carries on from the same place, instead
      of skipping to the next song.
- [x] A lost connection is noticed while music plays, not only when a page is opened, and
      the player says it is buffering or reconnecting.
- [x] The audio buffer is shared without a lock, and running dry fades out instead of
      clicking.
- [x] If there is no sound device the player pauses and says why, instead of moving through
      the queue in silence and counting plays. One plugged in later is used when play is
      pressed.
- [x] Internet radio rejoins a station that dropped.
- [x] A converted song that was cut short isn't kept in the cache.
- [x] Fetching songs ahead of time gives up on a transfer that has gone quiet, instead of
      waiting on it for the rest of the session.

## 3. Smooth with a big queue and a big library (0.26.0)

- [x] The queue is written to disk only when it changes, by a thread of its own, and where
      playback has got to is saved by itself.
- [x] The play log is added to, not rewritten, on each play.
- [x] The window opens with the saved theme at once; a newer synced theme is applied when it
      arrives.
- [x] Download progress updates only the rows that changed, and the list of downloads is
      written every couple of seconds during a batch, not once per song.
- [x] Search while typing has a thread of its own and skips searches that are out of date.
      Lidarr requests have their own threads too.
- [x] "Up next" on Now Playing builds only the rows it shows. (The queue panel already did.)
- [x] Offline, the app knows which songs it has without asking the disk for every row.
- [x] Large stored pages are read away from the UI thread.

## 4. Keyboard (0.27.0)

- [x] Arrow keys, Page Up and Down, Home and End move through the songs on a page, Enter
      plays, Delete removes from a playlist, and Shift with the arrows selects.
- [x] The same in the queue panel, reached with Tab or F6: Enter plays, Delete removes,
      Alt with the arrows moves a song up or down.
- [x] Left and Right to seek, M to mute.
- [x] The menu key opens the menu for what's selected; menus work with the arrows and Enter,
      and a long "Add to playlist" menu scrolls.
- [x] Links and the "Up next" rows can be named and used by a screen reader.

## 5. Playlists you can trust (0.28.0)

- [x] Removing or moving a song is carried out on the playlist as the server has it at that
      moment, so a change made on another device isn't undone and the wrong song is never
      removed. Changes to playlists are sent one at a time, in the order they were made.
- [x] Undo for the last removal or move, on the toast or with Ctrl+Z.
- [x] Songs from a requested album reach the imported playlist that was waiting for them even
      if the first attempt fails, or the album turns up before all its songs do.
- [x] Save the queue, or a "Made for you" mix, as a playlist.
- [x] Export a playlist as CSV.

## 6. Downloads (0.29.0)

- [x] Cancelling a download and starting it again works.
- [x] Downloads that failed are listed with the reason and a "Retry failed" button.
- [x] The format shown for a downloaded song is the format of the downloaded copy.
- [x] A playback error doesn't delete the downloaded copy.
- [x] A choice of folder for downloads, which moves them, with a check for free space before
      moving and before downloading.
- [x] Downloads and held changes are kept per account.

## 7. Audio (0.30.0)

- [x] Songs that have no ReplayGain tags are turned down by a typical amount while levelling
      is on, so they don't jump out. How much is a setting.
- [x] No crossfade between consecutive tracks of the same album.
- [x] Exclusive mode reopens the output when a song has more bits than the output is
      carrying, not only when the sample rate changes.
- [x] An equaliser preamp, with an automatic setting, and presets you can save.
- [x] No extra silence when a resampled song ends.
- [x] Lyrics honour the offset a `.lrc` file can carry, and lyrics that aren't timed say so.

## 8. Finding music (0.31.0, 0.32.0)

- [x] A Songs page: every song, newest first, sortable and filterable. (0.31.0)
- [x] Every artist credited on a song has a "Go to" entry in the song's menu. (0.31.0)
- [x] A details view for a song: format, bit depth, sample rate, levelling, play count. (0.31.0)
- [x] Search that is less forgiving on short words. (0.31.0)
- [x] Mixes from your own rules, such as "rated four or more, not played this year". (0.32.0)
- [x] "Continue here": pick up on this PC what another one was playing. (0.32.0)
- [x] Stats for the last four weeks and six months that cover every PC. (0.32.0)

## Alongside every release

- [x] Every push is compiled and tested automatically (GitHub Actions). (0.33.0)
- [x] Tests for the offline queue and for the streaming source, against a test server that
      stalls, cuts and refuses connections. (0.24.0, 0.25.0)
- [x] Tests for the audio engine using its recorded output: two tracks played through the
      whole engine come out gapless to the frame, a crossfade overlaps them (and leaves an
      album alone), and a seek plays on from the right place.
- [x] A crash log, and "Save diagnostics" in Settings. (0.33.0)
- [x] A damaged settings file is recovered from a backup, never reset without saying. (0.33.0)
- [x] Releases are tagged at the commit that was built, with a pinned Rust version. (0.33.0)
- [x] A server address typed without `https://` tries HTTPS first and warns when plain HTTP
      is used outside the home network. (0.33.0)

## Left over from the numbered steps

- [x] Search results and artist pages scroll to follow the keyboard, and Down in the search
      box moves to the songs found. (0.34.0)
- [x] A choice of folder for the songs kept as they play. (0.34.0)

## Since the roadmap

- [x] Asking for everything an import didn't find works at any size. It used to skip
      singles, EPs and any album whose name carried an extra such as "(Remastered)", wait
      for Lidarr after each one, and keep no record until the end. (0.35.0)
- [x] Soundtracks can be asked for, including a film's soundtrack album credited to
      various artists; and an album is still found when Lidarr's own search fails on its
      name. (0.36.0)
