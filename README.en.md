# HIAI

[中文文档](README.md) · [Architecture](docs/architecture.md) · [Verification](docs/verification.md)

HIAI is a local Rust tool for Codex and Antigravity. Keep your interactive desktop threads. Start a fresh CLI process in a detached Git worktree for each implementation or review. HIAI records structured reports, patches and reported usage.

This is the `0.10.0-alpha.2` release of the `v2-slim` redesign. Legacy projects, bindings and data are never imported automatically. Source is available under [MITNC-1.0](LICENSE).

## Start

Install Git and sign in to the desired CLIs. The desktop integration targets Windows. Build with `cargo build --release --locked`. Run `hiai ui` for the workbench, or use PowerShell in a Git repository with an initial commit.

```powershell
hiai init example
$job = hiai run codex 'Fix the parser and run its unit tests.' | ConvertFrom-Json
hiai show $job.id
```

When the run has an eligible patch, review it in another worktree.

```powershell
hiai run agy 'Check for regressions.' --review --of $job.id
```

Read the result before applying it with `hiai apply $job.id`. HIAI leaves the changes uncommitted. Each job starts at the committed revision and never imports your uncommitted work. Reviews reproduce the original revision and patch. Small text diffs are supplied directly. Codex uses `exec --ephemeral`. AGY runs once with `--no-server` and may retain its own local history. No session is resumed by HIAI.

## Revisions and recovery

Use `hiai run codex 'Revise the patch' --of $job.id` to re-create the original base and recorded patch in a fresh worktree. Apply only the final revision. Failed runs with diffs remain available for review, revision and byte-preserving export via `hiai export $job.id work.patch`. Use `hiai recover $job.id` to preserve the Git-visible changes from a specific interrupted job and remove its temporary worktree. Running jobs are protected.

Use `--model` to select a model. Requested names are labeled separately if the provider omits the actual name. The project-scoped `--cargo-cache` option adds the Cargo target directory to the execution workspace. Opt in only for trusted code. Other simultaneous jobs use separate directories when the project cache is busy.

## Desktop addresses

From the original session, use `hiai --project example bind lead codex` or `hiai --project example bind lead agy`. You can also specify an existing thread UUID. Run `hiai projects` to see local addresses. Send a short message to any local project with `hiai send 'example/@lead' 'Please check the result.'`

Codex uses its native queue. AGY uses the Windows Desktop send-message interface. Acceptance does not prove a recipient has read a message. HIAI never retries, steers an active turn or operates a background delivery service. Supply a UUID with `--key` for idempotent requests. Inspect `hiai log` and `hiai show` before sending a new request after an uncertain receipt.

## Usage and board

`hiai usage` reads incremental desktop counters starting at binding time, plus reported CLI totals. Unknown model calls and prices remain unknown. Codex includes cache reads in input. AGY records cache reads separately. Estimates may differ from actual charges.

`hiai board --port 17472 --fps 60 --no-open` serves an anonymous read-only view. The workbench and board bind only to loopback and have separate credentials. All local projects trust each other. Data lives under `%USERPROFILE%\.hiai-user` or an absolute `HIAI_HOME`. Protect this directory and the login URLs. See [security](SECURITY.md) and [development](CONTRIBUTING.md).
