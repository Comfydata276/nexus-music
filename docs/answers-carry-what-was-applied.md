# Answers carry what was applied

Extend steer with an `applied_v1` capability bitmask on the selected peer's existing Full look, one bit per part below. The target confirms the supported intersection in its reply. Renew on routine Fulls and expire after ten seconds or loss of line authority. The released readers ignore this member within the 64-byte look limit. Add an optional `applied` object inside each state, including the nested state of a command answer. Preserve steer `speaks:2`, the answer result, the legacy `playing` bit and C38 send authorization. Fit the existing caps. Core orders samples by authorized line, peer, generation and queue, with a sender-local serial to break ties.

**Mixed versions.** New Windows steering phone 0.9.2 and new Android steering Windows 0.41.16 get no confirmation. Both use today's Full scheduling, volume reconciliation, cover fallback and playback presentation. Released Windows steering new Android and released Android steering new Windows send no opt-in. The new target sends the original replies and notices, including Android's legacy playing projection. The same rules apply to mixed PC pairs and mixed phone pairs. One-host stays on its existing path.

## (i) Volume applied

Keep absolute `volume {to}`. On Changed or AlreadySo, Windows reads back the effective player level and Android reads the actual media stream level after clamping and quantization. Core ties that value to the staged request number and nonce. Both controllers update their sliders from the receipt unless newer volume evidence exists. Android bases its next hardware key step on the applied value, rebasing any unsent steps. Refusals and unknowns use C42 outcomes without promoting a guess. A released target still uses Full-based reconciliation.

A relative `volume_step {by}` would need separate negotiation, a bounded count and an advertised target step scale. Each app would apply and clamp against its live level on the player turn. Core would keep step order and deduplicate receipts and execution. Absolute slider requests can supersede one another, while relative steps at a limit cannot safely be combined in general. Mixed pairs would still need absolute requests. Build the receipt and defer relative commands.

## (ii) Song identity for the cover

Both targets put the bounded library song ID from the current entry in Changed state and Brief notices. Core carries it with the C41 summary. Each app looks up the cover in the current account's library or cache, fences late art to the entry and uses the placeholder on a miss. A released sender's Brief still waits for the Full's ID. Title and artist are insufficient to identify art.

## (iii) Details without another request

Use a marked, unnumbered State notice containing a fitted Full. Leave the command receipt immediate. Released receipt readers cap at `MOST_BRIEF` (4,096 bytes), reject nested Full or queue and reject extra top-level fields. A normal Full reply needs a numbered request. Released readers may invalidate details on a State notice, so full pushes require opt-in.

Both targets sample entry, position and remaining queue together when the push is due, including after local changes. Core replaces pending work with the latest change per peer, coalesces for 150 ms and allows one push per sender line per 500 ms. At the 70,000-byte cap that is up to 140 kB/s plus framing. Give receipts priority and keep one discardable writer slot for details. A matching push satisfies the owed display refresh. Preserve routine looks and the correlated Full needed for a waiting press. Missing or unusable pushes fall back to the ordinary owed Full after a proposed one-second wait, with one owed read. This saves the round trip when the push arrives in time.

## (iv) Play accepted, audio pending

Targets report `paused`, `waiting_for_audio`, `playing` or `stalled` in Play answers, Brief and Full samples and paced transition notices. Waiting follows accepted Play before current-entry audio advances. Stalled means the wait timed out or the stream failed. Android supplies intent, Media3 buffering, suppression and errors, and actual audio-advance evidence tied to the current entry. Windows uses its player and audio evidence when serving. Include sampled position on transitions when known. Core accepts a newer status even when the legacy playing bit is unchanged. The Windows bar and row say “Waiting for audio…” or “Playback stalled”. The clock freezes for the same entry and stays blank for pending new details. Pause remains available while Play is pending. Actual audio restores Playing and a fresh position reanchors the clock. Absent or unrecognized status gives today's presentation exactly.

Build **(i), (ii), (iv), then (iii)**. Android exposes and consumes measured volume first, then supplies song identity and resolves art, then exports Media3 and audio transitions, then samples and reads paced details. Enable each bit after its readers and senders are ready. Verify all mixed-version directions, reordered replies and the held-Full pair and triple walks.
