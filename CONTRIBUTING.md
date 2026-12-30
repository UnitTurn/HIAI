# Contributing to HIAI

The tested development target is Windows x64. The workbench is embedded in the Rust executable. Rebuild the binary after editing `ui/` when testing the packaged application. The JavaScript-only layout tests read the source files directly.

## Local checks

For delivery changes, test what a recipient can observe across ordinary messages, tasks, discussion requests and reports. Include host acceptance without a read receipt, an uncertain submission, and a confirmed failure before submission. Keep routing and retry decisions in the shared delivery code. Keep host command construction and response parsing in the relevant adapter. Use the shared status definitions for the workbench.

When replacing a test, name the behavior that remains covered or the obsolete behavior being retired. Prefer a scenario at a stable interface over assertions about file layout or private function names.

Use a recent stable Rust toolchain with the MSVC target, the C++ build tools and a Windows SDK. Run these commands from the repository root.

Use a temporary directory **outside any project** for command-line tests. Check `TEMP`, `TMP` and `TMPDIR` before overriding them. The CLI searches parent directories for `.hiai`, `.git` and `team.toml` when a caller omits `--project`. An empty directory inside a working project can therefore resolve to the parent mailbox. Keep temporary test homes and mailboxes separate from the development team.

```powershell
cargo fmt --check
cargo test --locked
cargo build --release --locked
.\target\release\hiai.exe --version
```

For changes to interaction, layout, the board, or animation, install Node.js 22.13 or newer. The fast checks use only Node's built-in modules.

```powershell
node --test tests/relations.test.cjs tests/role-motion.test.cjs tests/board-fps.test.cjs
node --test tests/desktop-usage.test.cjs tests/workload.test.cjs
```

For integration tests, install Chrome or Edge. The following commands keep browser test dependencies out of the source tree.

```powershell
npm install --prefix .local/uiqa --no-save --package-lock=false playwright-core
$env:NODE_PATH = (Resolve-Path .local/uiqa/node_modules).Path
$env:HIAI_QA_BIN = (Resolve-Path target/release/hiai.exe).Path
node tests/ui/gravity.cjs --case=proximity
node tests/ui/gravity.cjs --case=workload
node tests/ui/gravity.cjs --case=tasks
node tests/ui/gravity.cjs --case=collab
node tests/ui/board.cjs
```

Set `HIAI_QA_CHROME` to the browser executable if it is in a nonstandard location. Run `node tests/ui/gravity.cjs` without a case selector for all workbench scenarios.

For role tasks run `cargo test --locked --bin hiai task` and `cargo test --locked --test task_core --test task_io --test task_web`. Use the isolated team fixtures for delegation, concurrency, handoff, managed request limits and authorization tests. Do not point test providers at a signed-in desktop session.

For discussions and capability matching, run `cargo test --locked --test capabilities --test capability_cli --test discuss_cli --test task_web`. Use the collaboration browser scenario above to check the matching preview, invitations, read positions and archived discussions.

For shared memory and reporting, exercise the same role before and after a binding change. Include a revoked record, a multibyte character at the context limit, a repeated write key and a disconnected event reader. With a three-level task tree, check both the direct reviewer's view and the summary the next level can read. Count notifications separately from stored progress. Use disposable mailboxes and synthetic recipients.

For direct delivery, test the entry prepared for each recipient, the host submission and the actual receipt separately. Exercise concurrent sends to the same and different destinations, replay after an uncertain acknowledgement, an outdated task and a batch that exceeds its limits. Confirm that each reply addresses only its own message. Check the workbench with `node tests/ui/gravity.cjs --case=delivery`. Keep real conversations and usage ledgers outside the repository. See the [comparison protocol](docs/delivery-measurement.md) before running a live experiment.

When bumping the package version, include the matching fixed release note in `src/daemon/release_notices.rs` and update the command examples in its tests. Run `cargo test --locked --bin hiai daemon::release_notices::tests::` and confirm that the current-version check actually ran. A missing note, a failed check or a filter matching zero tests blocks publication. See [release notes and delivery checks](docs/release-notices.md). Use a disposable installation for upgrade tests.

For desktop metering, `cargo test --locked --test usage --test usage_coverage --test workload` exercises synthetic usage records, multi-root checks and both time windows. The coverage tests create hard links inside disposable test directories. Run them on a filesystem that permits this operation. A setup permission error leaves the link checks unverified. Never use a real conversation or account directory as a fixture.

For the per-user daemon, run `cargo test --locked --test daemon` and `node --test tests/daemon-ui.test.cjs`. Use `node tests/ui/gravity.cjs --case=daemon` for the UI fixtures and `node tests/ui/daemon-live.cjs` for two real local workbench processes in an isolated test home. Both browser tests accept `--shots`. They do not register a Windows login item.

Run `cargo test --locked --test daemon real_deadlines_do_not_require_followup_mail -- --ignored --nocapture` to check the 60 and 120 second confirmation timers against a real clock. This test takes about two minutes and uses only test mailboxes.

To reproduce a prolonged lock conflict in the isolated restart test, set `$env:HIAI_QA_LONG_LOCK = '1'` in a temporary PowerShell session and run `cargo test --locked --test workbench native_failure_recovers -- --nocapture`. The fixture holds its own team lock for 70 seconds. It compiles a local test receiver with `rustc` and checks that only the original unread message triggers a notification after release. The flag has no effect on the shipped executable.

The integration fixtures use temporary projects and synthetic identities. The default test suite does not need a paid model account. Tests requiring a live desktop are explicitly opt-in. Avoid running live handshakes against someone else's sessions.

## Sending a change

- Include a minimal reproduction with invented role names and messages. Identify the affected view or host.
- Keep project boundaries, message ownership and read-only board isolation intact. Include a regression test when changing routing, persistence or permissions.
- Describe what you actually ran and what remains untested. For visual changes, use a synthetic project and crop out browser chrome, personal paths and unrelated applications.
- Check the staged diff for machine-specific configuration and private data. See [Security and privacy](SECURITY.md).
- Submit only material you have the right to contribute under the [project license](LICENSE). Preserve third-party notices.
