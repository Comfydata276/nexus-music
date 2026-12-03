# Answers carry what was applied

Steer offers all supported `applied_v1` bits in its first selected Full look to an unclassified live place. A valid reply classifies that place, even if the read slot is gone. Each bit is the intersection of the offer and the confirmation. The result, sample floor and cached bytes live with the place. Check current authority before sending, receiving or applying. The released readers ignore the 53-byte look's optional member within the 64-byte cap. Core keeps steer `speaks:2`, the legacy `playing` bit and C38 send authorization. At equal player versions the sender serial orders measurements independently of the ordinary details' request-time rules.

**Mixed versions.** New Windows steering phone 0.9.2 and new Android steering Windows 0.41.16 get no confirmation. Both use today's Full scheduling, volume reconciliation, cover fallback and playback presentation. Released Windows steering new Android and released Android steering new Windows send no opt-in. The new target sends the original replies and notices, including Android's legacy playing projection. The same rules apply to mixed PC pairs and mixed phone pairs. One-host stays on its existing path.

## (i) Volume applied

Keep absolute `volume {to}`. On Changed or AlreadySo, Windows reads back the effective player level and Android reads the actual media stream level after clamping and quantization. Core ties that value to the staged request number and nonce. Both controllers update their sliders from the receipt unless newer volume evidence exists. Refusals and unknowns use C42 outcomes. A released target uses ordinary Full-based reconciliation. Hardware-key steps belong to C45.

### C45 hardware steps

Bit 4 negotiates relative volume. A numbered step carries a signed notch count. The target checks authority and permission on the player turn and uses its own volume-key action at its live level. Windows uses the saved level and unmutes in either direction, like its Volume wheel. The phone uses the platform’s stream step. The cache retains the first result at the same place. An earlier refusal, lost delivery or timeout leaves independent queued keys waiting for their own turn and deadline. Keep legacy absolute volume for peers that do not confirm bit 4.

C46 batches adjacent waiting keys of the same direction and paces step asks in core. Each wire step carries up to 16 notches. There is one command slot, with a 12-second request timeout and a 30-second waiting deadline from each key. Up to three timed-out requests can apply from simultaneous keys, or four when every key is pressed before the first timeout. That is up to 48 or 64 notches, respectively. Continued fresh input can refill the queue. The phone contract gives the bounds and integration rules. [Steer volume contract for the phone](steer-volume-phone-contract.md)

## (ii) Song identity for the cover

Both targets put the bounded library song ID from the current entry in Changed state and Brief notices. Core carries it with the C41 summary. Each app looks up the cover in the current account's library or cache, fences late art to the entry and uses the placeholder on a miss. A released sender's Brief still waits for the Full's ID. Title and artist are insufficient to identify art.

## (iii) Details without another request

Use a marked, unnumbered State notice containing a fitted Full. Leave the command receipt immediate. Released receipt readers cap at `MOST_BRIEF` (4,096 bytes), reject nested Full or queue and reject extra top-level fields. A normal Full reply needs a numbered request. Released readers may invalidate details on a State notice, so full pushes require opt-in.

Both targets sample entry, position and remaining queue together when the push is due, including after local changes. Core replaces pending work with the latest change per peer, coalesces for 150 ms and allows one push per sender line per 500 ms. At the 70,000-byte cap that is up to 140 kB/s plus framing. Give receipts priority and keep one discardable writer slot for details. A matching push satisfies the owed display refresh. Preserve routine looks and the correlated Full needed for a waiting press. Missing or unusable pushes fall back to the ordinary owed Full after a proposed one-second wait, with one owed read. This saves the round trip when the push arrives in time.

## (iv) Play accepted, audio pending

Targets report `paused`, `waiting_for_audio`, `playing` or `stalled` in Play answers, Brief and Full samples and paced transition notices. Waiting follows accepted Play before current-entry audio advances. Stalled means the wait timed out or the stream failed. Android supplies intent, Media3 buffering, suppression and errors, and actual audio-advance evidence tied to the current entry. Windows uses its player and audio evidence when serving. Include sampled position on transitions when known. Core accepts a newer status even when the legacy playing bit is unchanged. The Windows bar and row say “Waiting for audio…” or “Playback stalled”. The clock freezes for the same entry and stays blank for pending new details. Pause remains available while Play is pending. Actual audio restores Playing and a fresh position reanchors the clock. Absent or unrecognized status gives today's presentation exactly.

Build **(i), (ii), (iv), then (iii)**. Android exposes and consumes measured volume first, then supplies song identity and resolves art, then exports Media3 and audio transitions, then samples and reads paced details. Enable each bit after its readers and senders are ready. Verify all mixed-version directions, reordered replies and the held-Full pair and triple walks.
