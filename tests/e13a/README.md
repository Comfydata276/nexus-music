# What is left of E13a

The backend-breakage cases of E13a (design 5.3, slices W1 and W7) are now the walk kit's
`backend` set, which the nightly walk runs: the backend's side broken six ways, a music login
renewed after the backend was away, and a sign-out by another device while in Offline mode
(`walks/README.md`, "The backend set"). The old suite, its numbers and its walks are gone.

Three files stay here, because other tests use them:

- `standin.py`: a stand-in Nexus server. `tests/diagnostics_standin.py` runs it for the gate's
  unit test `e13a_receives_the_same_bytes_as_preview_and_export` (`src/diagnostics/sending/tests.rs`).
- `drive.py` (`App`, the Slint inspection port's client) and `suite.py` (`settings_tab`): imported
  by the hand-run smoke scripts `tests/diagnostics_smoke.py` and `tests/journal_smoke.py`.
