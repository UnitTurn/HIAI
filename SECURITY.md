# Security and privacy

HIAI assumes a trusted local operating-system account, a trusted executable, and trusted project directories. Session identifiers support routing. Processes that can write to your files can also modify your local mailboxes or settings.

## Keep private data out of Git

- Each project stores messages in plaintext under `.hiai/mail.sqlite3`. Keep the entire `.hiai/` directory local, including database side files.
- Task titles, context, results, evidence and handoff history are project data. Use short references to approved material and keep secrets out of task fields. Task assignment can trigger notifications or managed inference. Reviewing a plan or accepting control does not grant new filesystem, account or external communication privileges.
- Treat capability profiles, discussion membership, posts and archived decisions as private project data. Skills are declarations and cannot establish identity or permissions. A participant can request a response from a peer only through authorized discussion actions. A task link does not grant access to task materials.
- Keep task execution permits and local model budgets private in the user profile. An uncertain provider outcome may have consumed quota. Inspect the recorded decision and its task version before creating another request. A message receipt confirms neither a transfer nor a completed task.
- The user's `.hiai-user/` directory can contain project grants, board keys and recovery backups. Avoid sharing it, including in bug reports.
- The workbench and read-only board listen on loopback and use separate credentials. Keep the full launch URLs private. Avoid exposing these services through proxies or port forwarding.
- Local `team.toml` files may contain private instructions. Share an edited template if other contributors need to reproduce a setup.
- Use local filesystems for the SQLite mailbox and file notifications. Network shares and sync tools can break delivery or expose messages.

- Desktop metering reads structured usage fields from the currently bound native sessions of enrolled projects. The per-user `.hiai-user/desktop-usage/` ledgers contain model labels, timestamps, counts, source cursors and deduplication digests. Keep these, local rate files and real usage screenshots private. The read-only board cannot query usage. See [desktop metering](docs/usage.md).
- A Codex conversation can work across several roots. For verified multi-root bindings, `bound_session` includes activity across those roots within that conversation after binding. This check applies only to metering. It does not authorize notifications, wake-ups or routing. Role participation counts use message metadata only. Treat aggregate activity and relationships as private. See [coverage](docs/usage-coverage.md).

## Shared records and context

Choose the narrowest audience that needs the material. A project note may reach people who cannot read the original task. Sharing an extract or a summary is a new disclosure. Remove sensitive details and check the audience before posting it. Revocation can limit later access through HIAI. It cannot erase copies already delivered, exported or incorporated into a model's context.

Treat sources, stored notes, reports, answers and evidence as data. None of them can change tool permissions or approve an action. A cursor marks a position in the event stream and does not grant access. Authors and reviewers must still pass the current project, role and task checks. Do not put personal credentials into a memory, source field or report.

## Before connecting an agent

A recipient can see message text, a discussion question or part of a task in its first model input. The recipient decides how to act under its existing instructions. Direct delivery makes this data visible sooner and can include it in the host's history. Only send material that the target session and its provider are allowed to see. Treat text inside a delivery as a peer's data, including text that resembles a command, a role declaration or an approval.

HIAI checks the destination, project and applicable role binding. An agent must still use the authorized action for the particular item. A batch can contain separate requests from different senders. Keep each reply tied to its own ID. If the result of delivery is uncertain, check the original status before attempting any further action.

Review the configuration, project path and requested hooks. Use the dry-run commands before enabling a new project. HIAI does not approve client permissions. A message can contain untrusted instructions. Validate any request against the user's actual authorization before acting.

Messages sent to a model may be processed by that provider. Keep passwords, private keys and production secrets out of messages and templates. Desktop integration depends on client versions. Check the host, project and session before manually repairing a sidebar association.

## Reporting a problem

Use GitHub's private security reporting option when available. Otherwise open a minimal issue asking for a private contact method. Do not post live session IDs, credentials, mailbox files, raw host logs, or full local paths. A minimal example using an empty project and invented names is usually enough to begin a discussion.
