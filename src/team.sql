-- Additive metadata. Older HIAI hooks must keep reading the v2 mailbox.
CREATE TABLE IF NOT EXISTS hiai_team_runtime(
  singleton INTEGER PRIMARY KEY CHECK(singleton=1),
  root TEXT NOT NULL,
  operator TEXT NOT NULL,
  spec TEXT,
  revision TEXT,
  published_ms INTEGER
);
CREATE TABLE IF NOT EXISTS hiai_team_steps(
  role TEXT PRIMARY KEY,
  signature TEXT NOT NULL,
  phase TEXT NOT NULL,
  peer TEXT,
  verified_ms INTEGER,
  error TEXT,
  updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hiai_team_jobs(
  message_id TEXT PRIMARY KEY REFERENCES messages(id),
  revision TEXT NOT NULL,
  phase TEXT NOT NULL,
  error TEXT,
  updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hiai_team_events(
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  kind TEXT NOT NULL,
  role TEXT,
  detail TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS hiai_team_owned(
  address TEXT PRIMARY KEY, role TEXT NOT NULL, observed_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hiai_team_relays(
    message_id TEXT PRIMARY KEY REFERENCES messages(id),
    initiator TEXT NOT NULL
);
-- Native peers always remain owned by their original app. Keep them out of
-- managed bindings/steps so a hook cannot accidentally suppress their inbox.
CREATE TABLE IF NOT EXISTS hiai_native_roles(
    role TEXT PRIMARY KEY,
    address TEXT NOT NULL UNIQUE REFERENCES peers(address),
    bound_ms INTEGER NOT NULL,
    after_seq INTEGER NOT NULL,
    fallback TEXT REFERENCES peers(address),
    token TEXT NOT NULL UNIQUE
);
-- An intent is recorded before the host is called. An uncertain outcome
-- cannot silently trigger a second desktop conversation on a retry.
CREATE TABLE IF NOT EXISTS hiai_desktop_requests(
    role TEXT PRIMARY KEY, host TEXT NOT NULL, nonce TEXT NOT NULL UNIQUE,
    address TEXT UNIQUE, phase TEXT NOT NULL, updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hiai_desktop_created(
    address TEXT PRIMARY KEY REFERENCES peers(address), created_ms INTEGER NOT NULL
);
-- The attempt captures an immutable host project, even across interruptions.
CREATE TABLE IF NOT EXISTS hiai_desktop_destinations(
    nonce TEXT PRIMARY KEY REFERENCES hiai_desktop_requests(nonce) ON DELETE CASCADE,
    project_id TEXT NOT NULL, project_name TEXT NOT NULL, root TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS hiai_desktop_membership(
    address TEXT PRIMARY KEY REFERENCES hiai_desktop_created(address),
    project_id TEXT NOT NULL, project_name TEXT NOT NULL, root TEXT NOT NULL, verified_ms INTEGER NOT NULL
);
-- AGY project creation and Codex workspace links lack server-side replay protection.
CREATE TABLE IF NOT EXISTS hiai_desktop_project_requests(
    host TEXT PRIMARY KEY, proposed_id TEXT NOT NULL, name TEXT NOT NULL, root TEXT NOT NULL
);
