# Applied player state contract for the phone

C48 adds song identity, sound status, list identity and mute to the existing peer Full negotiation. These are player facts for the controller. The relay's host report, claim, watchdog and judge keep their current formats and rules.

## Negotiation and released peers

The first numbered Full look to the selected, unclassified place offers all enabled bits for that mode. Both ends use the existing peer envelope. The offer is scoped to the reader, the target's live place and this line. Each direction learns its own confirmation when it first follows or steers the other.

| Bit | Value | Meaning |
| ---: | ---: | --- |
| 0 | 1 | Measured volume, as in the [Steer volume contract](steer-volume-phone-contract.md) |
| 1 | 2 | Current library song ID |
| 2 | 4 | Current sound status and optional sampled position |
| 3 | 8 | Reserved for pushed Full details |
| 4 | 16 | Target-native volume steps, as in the Steer volume contract |
| 5 | 32 | Current source list ID |
| 6 | 64 | Measured mute flag |

The full steer offer is 54 UTF-8 bytes. A one-host follower with the four new bits offers 102, also 54 bytes. Steer keeps `speaks:2`. One-host peer player frames keep `speaks:3`. The existing measured-volume and step routes remain steer-only. The first implementation with only bits 1 and 2 added offers 23 in steer (53 bytes) or 6 in one-host (52 bytes). The released probe after all four bits are implemented uses the masks below.

```json
{"applied_v1":119,"speaks":2,"t":"look","want":"full"}
{"applied_v1":102,"speaks":3,"t":"look","want":"full"}
```

**First Full compatibility exception.** The unclassified steer probe grows from 53 to 54 bytes when the mask grows from 17 to 119. The first one-host Full used to be 37 bytes and gains the 17-byte `,"applied_v1":102` member because followed peer state uses this negotiation for the first time. Both probes are 54 bytes, below the 64-byte cap. The current roster and its line protocol range do not identify C48 peers before this look. A released steer target can still confirm its existing subset of bits 0 and 4. A released one-host target returns its ordinary Full with no confirmation. This first probe is the only byte difference allowed with released peers. A released controller sends no new bits and gets the original reply or notice bytes, including the original volume extension when negotiated. All later looks to a released target are byte-for-byte ordinary looks.

A target checks the current line, place, device, authority and matching peer player dialect. It intersects the offer with the bits it can serve. A numbered Full response to the offer carries the result in `state.applied.mask` (the Full response body is itself the state). An otherwise valid, exactly correlated Full classifies the place even if its state is too late to use. An absent or malformed mask confirms zero. A valid legacy `sample` is required to confirm the legacy bits and a valid `state_sample` to confirm the new bits. Each serial is validated independently. Ignore each unoffered or unknown bit independently. A missing track, source or ready stream is a sample condition and does not change support for the new bits. Bit 0 retains its current readback check at confirmation. There is one offer per live place per reader. Until that offer gets a valid Full, use the ordinary route for unconfirmed bits without probing again. Classification and sample floors are discarded with that place or line, and survive a temporary loss of authority. Recheck authority when preparing a message, at the existing final write check and when accepting its facts.

## State members

The new members are inside the existing `applied` object with their own positive, increasing unsigned 64-bit `state_sample`. A confirmation has `mask` and can include current facts for the bits it confirms. Subsequent samples omit `mask`. Keep the legacy volume `sample` counter and field exactly as before, even with both counters in one message. Sending new facts to one peer must not consume a legacy serial that another peer would have received.

```json
{"mask":119,"sample":41,"state_sample":19,"song":"song-184","sound":"starting","list":{"kind":"album","id":"album-23"},"muted":false}
{"state_sample":20,"song":"song-184","sound":"playing","position_ms":1140,"list":{"kind":"album","id":"album-23"},"muted":false}
```

- **Song.** `song` is the current entry's library ID. Use the existing Entry ID rule for song and list IDs. IDs contain 1 to 64 ASCII graphic bytes excluding double quote and backslash. Send `null` if no usable ID is available, including when the ID fails that rule. The controller resolves art by ID in the current account's library or cache. Fence asynchronous cover work by account, peer and current song ID. Use the placeholder on a miss. Title and artist do not identify the cover. A song ID alone supplies neither duration nor a queue.
- **Sound.** `sound` is `paused`, `starting`, `buffering`, `playing` or `stalled`. Starting is an active intent before the current start or resume produces advancing audio for the entry. Buffering is a temporary wait for more audio after that start or resume has sounded. Playing means advancing audio from this entry. A slow first start remains Starting until the entry sounds. Stalled means a sustained loss of advance after the entry has sounded or a stream failure the player declares. A failure that clears play intent remains Stalled until a Play or Pause press, a different entry or an idle player with no entry. A resume waits past the parked position. Paused is a pause or an idle player. Send `null` if no usable status is available. A sampled `position_ms` is optional and is an unsigned 32-bit count of milliseconds for the same entry. Supply it only from that entry's actual playback position. Status and position are sampled together. The legacy `playing` projection and one-host `intends` keep their existing meanings.
- **List.** `list` is `{"kind":"album","id":"…"}`, `{"kind":"playlist","id":"…"}`, `{"kind":"downloads"}` or `{"kind":"songs"}`. Album and playlist IDs are account-library IDs. The two fixed pages have no ID. Publish the source that loaded the current list, including while paused, or `null` when there is no recognized source. Free-text context and matching song titles cannot prove a list. A receiver matches the exact source against its own page and sends Pause through its existing control path for the displayed peer and view. The source alone grants no control. A steer `adopt` issued by Play on and a one-host `play_this` carry the same tagged object in optional `with.list` only if bit 5 was confirmed for the target and the sender knows its source. An `adopt` from a give or pull, `add` and `start` never carry it. Fit the final command under `Command::most(name) + LIVE_OVERHEAD` (`MOST_MESSAGE` for `adopt` and `play_this`). Drop the member if necessary and keep the command. The target ignores an invalid or unknown `list` member and applies the ordinary command rules. The target validates the member independently of the base command, checks the list belongs to the current account, and installs the source only when that start installs the queue. Missing, invalid or unrecognized source means unknown. A released target receives the old command bytes. After moving the music, the source list is unknown until the next start. Saved queues keep their current format.
- **Mute.** `muted` is the native boolean, sampled on the same player turn as the effective level. A true flag says that zero output is muted. False with a zero level says the unmuted level is zero. This field carries no saved unmute level. When bit 6 is present without bit 0, paint the flag and keep the existing Full-based level reconciliation. With bit 0 alone the current volume contract applies. A native step uses the target's live level and its own platform mute behavior. Android uses the platform stream action. Windows keeps its existing saved-level wheel action and unmute. Refused or unknown results supply no mute measurement.

## Send and accept

Piggyback on the existing carriers below. State never carries an unoffered bit. The existing `applied.volume` and `full.volume` forms, request fences and slider eligibility remain as in the volume contract.

| Existing carrier | New facts |
| --- | --- |
| Numbered command result with nested Brief | Changed in steer, Done in one-host, AlreadySo or Added, where that command already returns state. Include the song, sound and list as of the applied result. A successful Volume or step may also carry mute. Keep the exact existing result shape. A command that returns a bare refusal stays bare. |
| Numbered Full with no command result | Current song, sound, list and mute. May be the confirming Full. |
| Unnumbered ordinary Brief State notice | Current song, sound, list and mute. Use existing notice opportunities. |
| Unnumbered sound-transition Brief State notice | A bit-2-only opportunity with `applied.sound_notice:true`, a `state_sample` and the current sound status, plus position if usable and song ID if bit 1 was also confirmed. Updates sound and, when bit 1 is confirmed, song for its version. If newer than the displayed version, use the Brief as the display. It owes no look and leaves a later ordinary notice or Full for that version eligible to do its usual work. |
| Numbered Brief, handed queue and host judge report | Existing forms. |

Core only accepts facts from a current authorized peer on the active line. Command and Full answers match their unexpired request by line, place, device, number and nonce. A command result must be a success with a valid nested Brief and match the current staged command. A notice must be unnumbered and have valid Brief state. All carriers require a matching peer dialect and confirmation for each fact. Sample the post-action result on the same player turn as the legacy state. A cached reply on the same place repeats the original bytes and any serials. Expired, duplicate and miscorrelated answers do not add display facts. The independent classification exception above does not authorize a late state sample.

Player versions order by generation and then queue number. New facts attach to the same version and peer as their enclosing state. Do not use a fact older than the displayed state. At equal version the sender's `state_sample` orders the new facts, including when a notice beats a command result. Check a strictly increasing serial per fact at that version. Ignore malformed individual facts and unknown members independently of valid members and ordinary state. A newer state without current evidence for a fact uses the ordinary fallback for that fact. An absent member at the same version supplies no new evidence. A JSON `null` means there is no usable value for that fact now. Use its ordinary fallback, such as the placeholder cover or legacy playback words. Whether anything is playing is still determined from ordinary state when there is no usable sound fact. Full details keep their existing request-time and version fences. Receiving a fact does not arm a notice, make a look owed or change command or judge decisions. A dedicated sound notice cannot become correlated state or trigger a discovery read. Drop the whole notice if bit 2 is unconfirmed on this reader, including after a reconnect, and leave the display and reads alone.

Enable song and sound independently with `enable_applied_song` and `enable_applied_sound` after implementing their respective `LivePlayer` hooks. On the local playback tick call `publish_sound` after preparing ordinary state for that turn. Pass the peers for whom an ordinary notice of that same state is queued or deferred so the ordinary notice can carry it. It takes a fresh nonce per emitted notice. A target checks sound transitions on its player turns. When the status changes, a subscribed peer can get a separate notice even if there is no ordinary notice due. The latest state replaces any waiting transition. A position change never creates an opportunity. Send at most one dedicated notice in any rolling second per peer. A command result, Full or ordinary notice already carrying the current status satisfies that opportunity. No dedicated notice goes to a peer that has not offered and been confirmed for bit 2. Use the existing writer and authority check.

## Android integration and Windows parity

Have the player adapter provide current entry ID, list identity, output status and native mute on the player turn. Use Media3 intent, buffering and suppression, playback errors, and audio or position advance attributable to the current entry. A Play accepted during preparation is Starting. Render it that way and keep Pause available when the current controls allow it. A stalled entry is visibly stalled. Do not run its clock forward during Starting, Buffering or Stalled. An advancing position can reanchor the clock when the status becomes Playing. A new entry without details keeps seek unavailable and its Full-only clocks and queue blank or pending as they are today. Without a known status use the legacy presentation.

Core's `SoundTracker` classifies output from `SoundTick`. Give each loaded entry an audio token and pass the live and queued-next tokens, player intent, an output sample and whether the player is waiting for its server. The outer output option reports whether a read was available. A readable sample with no output is different from an unavailable read. Tell the tracker about Play and Pause, in-place seek, reload of the same entry and terminal player failure. On gapless output use the token that actually produced the sample before describing the entry. Core's `link::sound::position` freezes a remote clock outside Playing.

Consume the core's current facts for the selected or followed peer in the bar, mini player, Connect or Devices row and collection pages. Display a matching list as the current playback source so the page can offer Pause, using the current remote press aim. Use held reason first, then waiting for the device, then sound words. Include the followed host’s name with the sound words. Unselected and unfollowed rows keep the ordinary state words. The window and phone use the same cover fallback. Resolve a command through the same ordinary receipts and typed press outcomes, independent of whether it carries usable player facts.

## Bytes, frames and compatibility proof

Each state member adds at most the following UTF-8 bytes including its comma. IDs do not require JSON escaping. The optional sampled position costs up to 25 of bit 2's bytes. A dedicated sound notice adds 20 for its marker. Only that carrier has the marker. A remote start's optional list member costs up to 99 bytes in the existing command.

| Bit | Maximum new body bytes when present | New frames |
| ---: | ---: | ---: |
| 1 | 74 | 0 |
| 2 | 65 | Up to 1 sound notice per peer per second |
| 5 | 99 | 0 |
| 6 | 14 | 0 |

A state that did not already have `applied` can add up to 48 bytes for the wrapper and state sample, plus up to 11 for the confirmation mask. All four facts on an ordinary carrier cost at most 291 bytes including both shared costs. A dedicated notice carries only sound and, when negotiated, song identity. The existing volume value is separate. Keep the 4,096-byte Brief and command-result caps and the 70,000-byte Full cap, with the existing 60,000-byte fitted queue allowance. The line cap is 256 KiB including the envelope. Check the final encoded payload against its applicable cap. An oversized optional extension falls back to a valid ordinary message or to the existing matching volume extension when it fits. Never turn a successful command into a refusal for want of enrichment.

No bit adds a look, command answer or host report. A start whose acceptance says Starting and whose audio begins later can add one notice for Playing. A skip that answers already Playing adds none for that status. A skip that buffers after its answer behaves like a starting Play. An ordinary outgoing state with the new status satisfies the opportunity without an extra frame.

A subscriber is any peer on the line whose offer of bit 2 the target confirmed, selected or otherwise. In any rolling second, the added frame count is at most the number of bit-2 subscribers on that target. The paced held-key replay of C46 counted 9 controller and 13 target frames in a pair, or 14 target frames with an earlier admission finishing in that second. One sound notice takes that carried pair case to at most 15. With one controller and one other peer, the carried target count was 15, so the ceiling is 17 if both peers subscribed. The relay counts arrivals against 20 per line. Two active controllers with one carried Work already reached 22 at the target in C46, and two sound notices could bring that case to 24. That two-controller second remains the many-device limit. C48 adds no relay or socket pacing for that case or for transport bunching.

Before merge, run the following:

1. Feed the exact new probe bytes to the released core's own decoder at Windows `v0.41.16`, `v0.41.17` and `v0.41.18`, and the phone's `bb500dd` and `ded37d8` pins. Compare the result and the released response to the existing probe in each applicable mode. Verify that an old reader with measured volume confirms it independently of the new bits.
2. Compare the complete emitted frames in both directions against the line-head behavior for peers that offer or confirm none of the new bits. Only the first probe may differ. Include later Fulls, command replies and ordinary notices, with legacy measured volume where supported. Include a mixed roster to verify that new facts sent to one peer do not change the volume serials seen by another.
3. Walk a C48 Windows copy against the delivered 0.41.18 portable and 0.9.5 APK with one-host on, and against real 0.41.16 with linking off. In each pairing check mutual discovery and the existing Pause, Play, Next and volume-key behavior in both directions as supported by that mode.

Also exercise individual bits and mixed masks, expired and reordered samples, identical titles with different IDs, accepted Play before audio, stall and recovery, same-title different lists, and muted versus unmuted zero. Sample the Windows bar, mini player, device row and album and playlist actions at 820×560 and 1143×746. Pushed details remain reserved.
