# Released peer frames from 5680c59

The TSV records the exact serialized `ClientFrame::Peer` bytes from the Windows
0.41.18 core at `5680c5921daed6451005799827e2805c499f977f`. Each row names a
scenario and contains one complete frame. The comparison exercises both roles
with no confirmed bits in both modes, and steer with the released volume and
step mask (17). The first outgoing Full probe has its own compatibility tests
because its offer is the one allowed byte difference. The fixture does compare
the first Full reply.

One-host mode has gained two numbers since: `clock` in every state and `until` in
every press (`press_age.rs`). The comparison takes exactly those two out of the
one-host rows before it compares, and out of no steering row.

To regenerate, archive `5680c59` in a scratch directory. Add
`legacy_wire_cases.rs` as a test module under the archived
`core/src/link/device/live/host_tests.rs` and copy the empty fixture file beside
it. Remove the blocks marked `BEGIN C48 ADAPTER` through `END C48 ADAPTER`
in the test driver and set `CAPTURE` to true. The archived test player needs
the same `volume` field, initialization, Full volume and implementations of
`applied_volume`, `apply_volume_step` and the two `Command::Volume`
arms in its `carry_out` as the current test player. These are test inputs.
Leave the archived production source untouched. With a shared Cargo target,
give the archived `nexus-core` package distinct build metadata in its manifest
and lockfile so Cargo cannot reuse another checkout's executable.

Run `cargo test --locked -p nexus-core --lib
c48_compares_every_legacy_peer_frame_with_5680c59 -- --nocapture` in the
archive, with the project's usual build wrapper. Take the lines beginning
with `WIRE` and a tab, remove that prefix, and save them verbatim as
`legacy_wire_5680c59.tsv`. The live comparison never regenerates expected
bytes from the branch under test.
