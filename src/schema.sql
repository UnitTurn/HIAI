-- Local routing, a flat journal and measured usage. No dispatch loop consumes this database.
CREATE TABLE IF NOT EXISTS projects (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE,
    root TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS contacts (
    project INTEGER NOT NULL REFERENCES projects,
    name TEXT NOT NULL COLLATE NOCASE,
    host TEXT NOT NULL,
    thread TEXT NOT NULL,
    bound INTEGER NOT NULL,
    position INTEGER NOT NULL DEFAULT 0,
    source TEXT,
    PRIMARY KEY(project,name),
    UNIQUE(host,thread)
);
CREATE TABLE IF NOT EXISTS journal (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    project INTEGER NOT NULL REFERENCES projects,
    kind TEXT NOT NULL CHECK(kind IN ('send','run','review')),
    host TEXT NOT NULL,
    peer TEXT NOT NULL,
    origin TEXT NOT NULL,
    target TEXT NOT NULL,
    requested_model TEXT,
    cargo_cache TEXT,
    workdir TEXT,
    body TEXT NOT NULL,
    created INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('running','ok','failed','uncertain')),
    finished INTEGER,
    result TEXT,
    error TEXT,
    base TEXT,
    patch BLOB,
    applied INTEGER
);
CREATE INDEX IF NOT EXISTS by_project ON journal(project,seq);
CREATE TABLE IF NOT EXISTS samples (
    project INTEGER NOT NULL REFERENCES projects,
    host TEXT NOT NULL,
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    source TEXT NOT NULL,
    sample TEXT NOT NULL,
    at INTEGER NOT NULL,
    model TEXT NOT NULL,
    calls INTEGER,
    input INTEGER NOT NULL,
    cached INTEGER,
    output INTEGER NOT NULL,
    reasoning INTEGER,
    PRIMARY KEY(kind,host,source,sample)
);
