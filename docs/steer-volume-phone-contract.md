# Steer volume contract for the phone

## Enable and choose a route

Implement `LivePlayer::applied_volume()` for measured volume and call `LiveDevice::enable_applied_volume()`. It returns `Some(level)` for a readable, finite effective output level in [0, 1] after native clamping and quantization, including zero while muted. Use the same scale in `Full.volume`. Return `None` if there is no usable reading. Implement the native step hook below before calling `LiveDevice::enable_volume_steps()`, which also enables the measured-volume offer. All of this is for steer mode.

The first numbered Full look for an unclassified selected place offers the readable bits. With both capabilities enabled, its body is exactly the following 53 bytes, compared with 37 bytes without the offer. The look cap is 64 bytes.

```json
{"applied_v1":17,"speaks":2,"t":"look","want":"full"}
```

A valid Full with the offer's line, place, device, request number and nonce classifies the place, even if the look slot expired or was discarded. Intersect the confirmation mask with the offered bits. Ignore unknown and unoffered bits individually. A Full with no usable confirmation classifies the place with no bits and still supplies ordinary state when its read slot accepts it. Send no second probe to that place. The target confirms bit 0 only when its readback is usable at confirmation and bit 4 when its step hook is enabled. A later change in readback availability doesn't add a bit to that place's confirmed mask. Capability, the sample floor and cached reply bytes live with the place. Authority is checked separately on each use. A cache replay at the same place repeats the original bytes and serial.

| Confirmed bits | What the phone does |
| --- | --- |
| Bit 0 (1) and bit 4 (16) | Use target-native keys and update from eligible measured receipts, Fulls and notices. |
| Bit 4 only | Use target-native keys. The answer still settles the key. Reconcile the slider from the ordinary Full's volume. This pair has no negotiated readings in receipts or notices, even if the target can read back later. |
| Bit 0 only | Keep the existing absolute hardware-key route and use the negotiated readings, including a valid absolute Volume receipt. |
| Neither | Keep the existing absolute hardware-key route and ordinary Full reconciliation. Windows 0.41.16 and phone 0.9.2 ignore the probe. A released controller sends no offer and gets ordinary replies. |

While steering, call `volume_steps_ready(now_ms, authorized)` on the current player turn. If true, call `step_volume(count, nonce, turn)` with a fresh nonce for that key. It takes `-1` for Down or `1` for Up. Readiness checks the selected peer, authority and bit 4. The target still decides permission on its player turn. When readiness is false, the phone uses its existing absolute key calculation and sends `Press::Volume(level)` through the normal press path. The slider remains an absolute Volume on every route.

For the C46 pin, keep one call and nonce per hardware event. Core batches adjacent waiting keys of the same direction up to 16 total notches. Opposite directions and intervening commands keep their order. The signed count on the existing wire is the total for the batch. The target's existing hook applies that count as native notches. P53's hook already repeats the platform step `abs(count)` times.

## Step on the wire and at the player

Example outbound peer frame, with illustrative place, nonce and version values.

```json
{"peer":{"to":"02020202020202020202020202020202","nonce":"03030303030303030303030303030303","kind":"ask","number":1,"payload":{"t":"do","do":"volume_step","speaks":2,"at":[42,123],"queue_number":7,"with":{"count":-1}}}}
```

`to` is the recipient place and `nonce` a fresh 16-byte value, each encoded as 32 lowercase hex digits. `number` is the increasing, nonzero unsigned 64-bit command request number for this peer. The relay replaces `to` with the authenticated sender's `from` place and `device` and preserves `kind`, `number`, `nonce` and `payload`. The recipient associates the frame with its own line generation. The answer is a numbered `kind:"answer"` using the same request number and nonce. The payload requires `t:"do"`, `do:"volume_step"`, steer `speaks:2`, `at:[generation,minute]` (two unsigned 64-bit values), unsigned 64-bit `queue_number`, and `with.count` (a nonzero integer from −16 through 16). The step body cap is 320 bytes. The sender supplies the ordinary current correlated version and minute. There is no edit token, absolute level, or sender step size.

1. **Ingress and admission.** The target requires a current authorized session, exact line and roster place/device, a numbered Ask, a decodable body and bit 4 in the serving mask for that sender. Core applies the shared 20-asks-per-second budget and the same-place command replay window. Older numbers and a same number with a different nonce or payload are invalid. An exact duplicate is ignored while the original is pending and may get the cached answer afterwards. On the new request, core catches up the player and requires no pending handoff mark, no other live remote reservation or local waiting work, no steering selection on the target, and both `LiveFacts.accepts_control` and `can_set_volume`. The request minute must be the target's current or previous minute. The request's generation and queue number are required on the wire. A step skips comparing either to the live player.
2. **Apply.** Complete the matching `LiveEffect::Work { id, command }` using `LiveDevice::finish` on the player turn. A step needs no song lookup. Core requires the exact pending ID and current authority, catches up again, checks local waiting work and rechecks the selection and both player permissions. The original reservation must still be open within 30 seconds of admission, and the request minute must still pass. Core checks authority and the exact pending request again before calling the hook. The generation and queue comparisons stay skipped. A closed recipient line or retired sender place cannot deliver an actionable step. The line writer also rechecks authority before sending a queued peer frame.

`LivePlayer::apply_volume_step(count)` performs the platform's native media-stream key action from the target's live state, including native mute behavior. Apply the requested notches with the target's own scale and limits. When an action adjusts a muted level it uses the saved level that Unmute restores. Keep the saved level intact except for that requested adjustment. For Android use the platform stream behavior for Down and Up. Windows matches its local Volume wheel, which uses the saved level, moves five percentage points per notch and unmutes in either direction. Absolute Volume still sets the level and unmutes.

| Hook return | When to return it |
| --- | --- |
| `Carried::Changed` | The native action changed level, saved level or mute. Unmuting at a clamp still counts as Changed. |
| `Carried::AlreadySo` | The native action succeeded with the requested state already in effect, such as an outward step at a clamp with no mute or saved-level change. |
| `Carried::Refused` | The native action could not run and the player is unchanged. Core answers `refused:"cannot"`. |

Core advances the ordinary player generation on Changed. The hook and any callback from that same native action must not advance it again. Expose the post-action reading to `applied_volume()` before the hook returns. Changed and AlreadySo can both carry a reading, subject to bit 0 and current authority. The wire cannot tell muted effective zero from an unmuted zero.

## Measurement formats and acceptance

The first confirming Full carries `"applied":{"mask":17,"sample":1}` in the state and its level in `full.volume`. The confirmation serial is usable as a reading only if this answer confirms bit 0. Later measured state carries `"applied":{"sample":2,"volume":0.45}`. A serial is a positive unsigned 64-bit integer issued in increasing order by the sender. The volume must be a finite JSON number in [0, 1]. Unknown extension members are ignored. A malformed extension leaves otherwise valid ordinary state readable.

The state uses `speaks:2`, unsigned `at:[generation,minute]` and `queue_number`, booleans `busy`, `playing` and `can_set_volume`, and strings `title`, `artist` and `steering`. A Full adds its ordinary `full` member. A measured Brief has neither `full` nor `queue`. The accepted carriers are these.

| Carrier | Required correlation and shape |
| --- | --- |
| Numbered Full answer (up to 70,000 body bytes) | Valid Full state without `queue` and with no command result, matching the current unexpired Full slot by line, place, device, number and nonce. A confirming sample uses `full.volume` and must be from this offer's confirmation. An ordinary measured Full uses `applied.volume`. A late confirming Full can classify capability without supplying a reading. |
| Unnumbered State notice (up to 4,096 body bytes) | Valid Brief, using the reading form of `applied`. A numbered Brief reply, unnumbered Full and queue state cannot supply a measured update. |
| Numbered absolute Volume or step answer (up to 4,096 body bytes) | Matches its unexpired staged command slot by line, place, device, number and nonce and that press has its measurement flag set. Its body has exactly one result, `"changed":true` or `"already_so":true`, plus a valid nested Brief `state` with the reading form of `applied`. For absolute Volume, the queue must match the command and the generation must advance by exactly one for Changed or stay equal for AlreadySo. A step has no command-relative queue or generation-delta requirement. Refusals carry no usable reading. |

Every reading additionally requires bit 0, the exact selected peer and current roster authority, and a state speaking version 2. Compare player versions as lexicographically ordered pairs `(generation, queue_number)`. The reading's pair must be at least the pair of both the newest ordinary correlated state or notice and the latest accepted measurement. Its serial must strictly exceed the latest accepted measurement's serial. The sender's serial orders readings at the same version independently of the ordinary details' request-time ordering. Old, repeated, miscorrelated and expired measurements cannot change the slider. A success with no usable reading completes the press and leaves the measured level alone.

## Update the UI and settle presses

Process the ordinary effects and drain `take_press_outcomes()` after each call or player turn. Match the key's nonce to `Answered`, `NotDelivered`, `Unknown` or the drained `PressRefused` as its one terminal outcome. The oldest member's nonce names the wire request. Core copies its terminal result to each other member's nonce locally, with the same line, peer and request number. Settle by nonce. Complete on the receipt even when there is no measurement. A usable command reading emits one `LiveEffect::VolumeApplied { id, level }` for the wire request after its terminal effects. Treat it as observed state. For the selected slider query `steering_volume(now_ms, authorized)`. It returns the accepted `(level, can_set)` even when there is only a current track summary and Full details are owed. Refresh it after accepted Fulls and notices too. If it returns `None`, use the ordinary correlated Full volume path. On `PressOutcomesLost`, end still-held nonces issued before that drain as unknown and disregard later receipts for them when settling presses.

Wake at `next_deadline_ms()`, call `poll`, then process and drain again. On input and receive turns and after a deadline poll, enumerate `looks_due(now_ms)`. For each `(peer, want)`, issue `ask(peer, LiveAsk::Look(want), fresh_nonce, turn)` and process its effects. A bare Refused step clears command evidence. If a later step is waiting, `poll` alone cannot send it. The recovery Full appears in `looks_due`, and without that read the key can expire waiting for evidence.

The step route allows two immediate sends and replenishes one send every 180 ms, at most seven step asks in a rolling second at core emission. Its next send can be a `next_deadline_ms()` wake. A measured step receipt that proves the same queue and exact generation transition preserves track details without requiring a Full. A step that needs state uses the spaced recovery reads. Routine reads and reads required by other commands keep their own rules. Use the relay's existing transport path for every send. Do not add a separate phone-side frame pacer.

An unrelated request's timeout, refusal or failed delivery doesn't retire a queued step for a still-live selected peer. Use `delivery_on_turn` or poll on that turn after delivery handling to fill the freed slot. After `Unknown`, show the next measured level and do not repeat the key automatically. Up to 600 key presses can wait separately from the ordinary eight-press allowance. An overloaded queue gives a typed `QueueFull` outcome.

A one-direction hold groups waiting presses. Ordinary Up and Down presses keep their input order and use one outstanding command at a time. On a slow line, sustained alternating input cannot batch and can outpace replies. Each key still waiting 30 seconds after its press ends visibly with `PressRefused` and reason `Expired`.

## When a timed-out step can still apply

For one peer, a staged batch with no answer or delivery failure holds its command slot for 12 seconds until `Unknown`. A waiting key must join a batch strictly before its own 30-second deadline, even if another key began the burst.

If the first send is at 0 and the last key arrives at time `S` before the first timeout, the upper bound in requests is `ceil((S + 30)/12)` with times in seconds, limited further by the number and mix of available keys. It counts send times strictly before the last key's deadline. The 600 waiting places are enough to attain this bound. Attaining it also requires fresh command evidence and timely slot turns. Multiply by at most 16 notches per request and cap the result at the number of notches actually entered.

- Simultaneous keys can leave at most **three** timed-out requests, or **48 notches**, staged at 0, 12 and 24 seconds.
- Keys all pressed before the first timeout can leave at most **four** timed-out requests, or **64 notches**. With later keys at 7 seconds, their deadline is 37 seconds, so a fourth stages at 36. A fifth would need 48 seconds and expires unsent. If the first frame carries one physical notch, the respective maxima are 33 and 49.
- Fresh keys after the first timeout can refill the queue. These timers and slots give no cumulative count bound for a continuing stream on an open line.

A Ready line closes after 75 seconds without valid incoming text. Heartbeats run every 30 seconds. The server has a separate two-second blocked-write timeout. The line can still deliver a held step after the sender's 12-second timeout. A frame from a closed line generation cannot apply. The target's request-minute and Work checks still apply.

### Local deadline when forwarding an Ask

Forward the optional `until_ms` from the device's `send` effect to the local
line `peer` event alongside its `line` and `frame`, on the same monotonic
clock. Send the encoded relay frame unchanged. A writer grant for such an Ask
still has `text` and also has `write_by_ms` alongside it. The socket must
start and finish the write before that deadline, or retire a partially written
frame with the line. An expired Ask gets no writer grant. Replies, notices
and heartbeats keep their ordinary text grants.
