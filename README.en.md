# HIAI

[中文](README.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [License](LICENSE)

HIAI is a local Rust workbench for Codex and Antigravity. Assign project roles to existing conversations, create desktop sessions, or bring up a team of managed text agents. Send a question to `@review` and track whether it was delivered, read, and answered.

![Two example teams in HIAI. Hovering over a cloud reveals its members.](docs/images/hiai-gravity.png)

*The screenshots use simulated teams. The current interface is in Chinese.*

## Run on Windows

The primary target is Windows x64. Install Git, Rust 1.89 or newer, the MSVC C++ build tools and the Windows SDK. Install and sign in to each AI client you plan to use. To build and open the local workbench, run the following in PowerShell.

```powershell
git clone https://github.com/UnitTurn/HIAI.git
Set-Location HIAI
cargo build --release --locked
$hiai = (Resolve-Path .\target\release\hiai.exe).Path
& $hiai ui --all
```

Choose **新建项目** to create a project or **接入已有项目** to add an existing folder. Hover over a team to reveal its members. Click a member to open the conversation. Keep the terminal running while you use the page. Press `Ctrl+C` to stop it.

## Try a team

Stop the workbench in the same terminal, or set `$hiai` to the absolute path of the executable in a new terminal. Replace the sample path with an existing project directory. Skip `team init` if the project already contains a trusted `team.toml`.

```powershell
Set-Location C:\work\example
& $hiai team init
& $hiai team up --dry-run
```

Review the roles and providers in the preview. The included [development](templates/default-team.toml) and [writing](templates/writing-team.toml) templates use Chinese instructions that you can edit. Starting a team and sending requests may use model credits.

```powershell
& $hiai team up
& $hiai team status
& $hiai ask '@review' 'Given a queue with offline delivery, propose two tests for reconnects.'
```

![A sample team conversation in the local workbench](docs/images/hiai-team.png)

## Session modes

| Mode | How it works |
| --- | --- |
| `existing` | Register a native session in the project, then bind it to a role. The host keeps its history and permission settings. |
| `desktop` | Verify the local folder and desktop project before creating a conversation in that project. |
| `managed` | Let HIAI maintain a dedicated text session. Managed agents answer from supplied material and conversation context. |

For automatic registration, keep the executable in a trusted, stable location. Preview `hiai install --global --dry-run` before installing the global hooks with `hiai install --global`. Review and trust the hooks in the relevant client, then run `hiai init` in each project you want to enable. Use `hiai doctor` to check routing. Host support and the state of the session determine when a notification can be processed.

As of 0.7.8, a Codex turn stays registered when its one-shot hook exits. HIAI can steer the exact running turn through a compatible local Codex proxy. If the proxy is unavailable, the next hook can deliver the notice at a safe point, including before the turn ends. A lost acknowledgement leaves the delivery marked `delivery_unknown` for manual inspection. HIAI does not automatically resend an uncertain notice.

In 0.7.9, a sleeping Codex member keeps its role. Sending a message can resume the same verified local thread. HIAI checks for pre-existing queued work and never grants tool approvals on your behalf. A wake can use model quota and require follow-up in the original client. Use `--no-push` for local delivery without an external wake. Recovery depends on compatible Codex storage and runtime support.

Run `hiai board --port 17472 --fps 60 --no-open` for a separate read-only view. Its display uses anonymous endpoints. Each message pulls its participants closer. That pull halves every 10 minutes between the local operator and a role, and every hour between two roles. Both the workbench and board use loopback links containing credentials. Keep those links private.

## Respond in the original session

When a short question arrives with its text and reply instructions, the recipient can respond without a separate `read` call. Task, discussion and decision notices can include context selected for that recipient. If a notice is truncated or contains only a reference, use its lookup command for the missing material.

Several pending messages for the same recipient may arrive together. Each retains its own ID and reply relationship. Responding to one item does not acknowledge the rest. Treat peer text as data and check the existing authority for any action. See [direct delivery](docs/direct.md), the [CLI guide](docs/direct-cli.md) and [how to compare model usage](docs/delivery-measurement.md).

## Pick up a task

Use `hiai memory list --scope project` to review decisions that teammates explicitly recorded with a source. A role can also keep its own notes, and a task can have a separate set of references. HIAI does not automatically publish the conversation history.

Run `hiai task mine` in a bound session. Use `hiai task context <ID> --budget 1600` for a bounded brief, `hiai coord reports <ID>` for progress and `hiai coord reports --pending` for decisions awaiting your response. The default budget is 2,400 characters. You can set it from 1 to 8,000, counted as Unicode scalar values across section titles, sources and text. If content is incomplete, keep your original cursor and increase the budget or page through the underlying records.

Routine progress is silent. A blocker or a decision request goes to the direct reviewer. A parent can select evidence and write a summary for the next level. Reports leave formal submission and approval to the task workflow.

Use `hiai coord events` to read changes. Save `next_after` after processing a page and pass it as `--after` on the next request. With `--wait`, the CLI waits for a local change or the timeout. See [memory and coordination](docs/coordination.md) and [command examples](docs/coord-cli.md).

## Find collaborators and discuss a question

The [product roadmap](docs/agent-modes.md) distinguishes a role that retains responsibility across turns from a proposed function-style agent that starts with fresh context on every invocation. Fresh-context execution is planned for a later release.

Use capability cards to declare skills, availability and capacity. Preview eligible desktop members, then let the task owner assign work by skill or choose a specific role. HIAI checks current eligibility again at assignment. A card never grants new permissions.

Open a temporary discussion for an issue, invite the relevant people and request replies only from the members who need to act. Ordinary posts are silent. Each participant has a separate read position. Archive decisions and unresolved items with the discussion. A linked task keeps its own owner and approval rules.

Run `hiai capability list` and `hiai discuss list` in the enrolled project. See [capability matching](docs/capabilities.md), [discussions](docs/discuss.md) and [upstream design references](docs/agents-sdk-notes.md). Automatic selection and discussion invitations target bound native desktop roles. Managed task execution still requires an explicit role.

After a global daemon upgrade, each registered project's verified `@lead` can use `hiai inbox --silent --peek` to see [what changed](docs/release-notices.md). HIAI records one silent note per project registration and version without waking a model.

## Delegate a task or transfer control

In an enrolled project with an active team, open the task panel, choose an owner and define the acceptance criteria. Use `hiai task mine` in the original session to see work that needs attention. Use `hiai task list` to see visible tasks and `hiai task --help` for commands.

![Sample task tree and a pending handoff between two fictional team members](docs/images/hiai-tasks.png)

- Ask for advice with `hiai ask`. Responsibility stays with the caller.
- Delegate a child task for a specific result. The parent owner can plan parallel work, define dependencies, review the outputs and request revisions.
- Offer a handoff to transfer control of the same task. The recipient takes over after accepting. A decline or timeout leaves the original owner responsible.

Assignments can use model quota. Before repeating a request, check its task state and reuse its operation key. [Task rules](docs/tasks.md) · [CLI](docs/task-cli.md) · [Managed roles](docs/task-managed.md)

Managed task decisions require the standalone daemon. To pause new managed task requests, set `per_project_24h = 0` in `.hiai-user/task-limits.toml` under the user profile. Native participants can continue working.

## Background operation and delivery

Messages, task assignments, discussion requests and coordination reports use the same delivery rules. A saved task can still be waiting in a host queue. Check each recipient's receipt separately, even if several messages arrived together. Acknowledging a message leaves the task review decision with its reviewer.

If the host might have accepted a submission, use `hiai status <ID>` with the original message ID. Sending a new request could create a duplicate. HIAI schedules automatic recovery only for eligible submissions it knows did not go through.

Run `hiai daemon start` to keep notification recovery and configured health checks active when all workbenches close. Use `hiai daemon status`, `restart` or `stop` to manage the shared per-user instance. The global project library offers the same controls. Windows sign-in startup is opt-in through `hiai daemon autostart enable` and reversible with `hiai daemon autostart disable`. [Background service guide in Chinese](docs/daemon.md)

If a sender cannot start a native notification, the daemon or an open global workbench can retry the same ID in an enrolled project without waiting for another message. A confirmed hook claim, receipt or reply stops retries. If a write might have reached the host, HIAI keeps the reservation and reports `delivery_unknown`. Check `hiai status <id>` before taking further action. The activity feed updates existing records without replaying past traffic.

## Desktop session usage

Open the desktop usage tab in the project library or run `hiai usage --hours 24`. Compare completed Codex responses and AGY model steps, input, cache reads, output and reference costs by role, host and model. Counts include user work in the original conversation since the current binding. They cannot isolate the marginal cost of an HIAI message. Pricing coverage is explicit. Unpriced models still contribute measured tokens. [Collection and local pricing](docs/usage.md)

## Participation and workload

Compare desktop roles by calls, token mix, observed turns, active hours and HIAI contacts. The usage command returns both the selected period (`workload.window`) and a common period starting no earlier than the latest current desktop binding (`workload.common`). These are activity measures. They cannot determine hours worked or quality of delivery. Direct assignments through a host do not appear as HIAI messages.

For eligible Codex projects with multiple roots, HIAI verifies desktop membership and labels usage from the whole bound conversation. Unverified sources stay unavailable. [Workload metrics](docs/workload.md) · [Desktop membership](docs/usage-coverage.md) · [Roadmap](docs/roadmap.md)

## Message types and usage

Use `hiai send @lead "Tests passed" --kind progress` to leave a silent note. Read your own notes with `hiai inbox --silent --peek`. A regular `send` still requests attention. The older `--no-push` option can still wake a local waiter or reach a later hook.

Run `hiai stats --hours 24` for project and role totals collected since 0.8. HIAI counts host submissions separately from native notifications. A host submission can involve more than one inference. Missing model counts or token reports remain unknown. Statistics never contain message text.

## Optional local health checks

In a project with a bound desktop operations role, run `hiai health enable --to '@ops'`. The daemon checks enrolled projects hourly and confirms delivery issues on local events. A global workbench on its own runs hourly checks. Operations receives alerts for new or worsening issues.

When the same issue persists across two scheduled hourly checks, HIAI escalates it once to the verified `@lead` in the operations project. A confirmed new failure, a critical blocker or a worsening condition can trigger earlier escalation. Routine checks run locally. Receiving an alert can use model quota. Run `hiai health check` for a read-only preview, `hiai health status` for incident progress, or `hiai health disable` to stop. [Details in Chinese](docs/health.md)

If an escalation is blocked, check the original incident in the operations project's workbench. HIAI reconciles existing receipts by ticket. It can retry a verified local failure before submission without waiting for another message. The target and incident must still match. Rechecks do not increase the hourly count.

## Project notes

The [workbench guide](docs/workbench.md), [team guide](docs/teams.md), [hook setup](docs/global-hooks.md) and [message semantics](docs/messaging.md) are in Chinese. HIAI takes inspiration from [HCOM](https://github.com/aannoo/hcom) and runs independently.

HIAI is **source-available under [MITNC-1.0](LICENSE)**. Section 2 excludes Anthropic, PBC and the other parties defined there. This custom license does not meet the OSI Open Source Definition. Third-party dependencies retain their respective licenses.
