CREATE TABLE IF NOT EXISTS peers(
  address TEXT PRIMARY KEY,
  host TEXT NOT NULL,
  lifecycle TEXT NOT NULL,
  touched INTEGER NOT NULL,
  source TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS messages(
  seq INTEGER PRIMARY KEY,
  id TEXT NOT NULL UNIQUE,
  sender TEXT NOT NULL REFERENCES peers(address),
  dest TEXT NOT NULL REFERENCES peers(address),
  body TEXT NOT NULL,
  parent TEXT UNIQUE REFERENCES messages(id),
  request_key TEXT,
  created INTEGER NOT NULL,
  route TEXT NOT NULL DEFAULT 'stored',
  notice_at INTEGER,
  read_at INTEGER,
  UNIQUE(sender,request_key),
  CHECK(sender <> dest)
);
CREATE INDEX IF NOT EXISTS pending ON messages(dest,read_at,notice_at,seq);
CREATE INDEX IF NOT EXISTS sent ON messages(sender,seq);
CREATE TABLE IF NOT EXISTS receivers(
  address TEXT NOT NULL REFERENCES peers(address),
  role TEXT NOT NULL,
  nonce TEXT NOT NULL UNIQUE,
  expires INTEGER NOT NULL,
  PRIMARY KEY(address,role)
);
CREATE TABLE IF NOT EXISTS closed_turn(
  address TEXT PRIMARY KEY REFERENCES peers(address),
  turn TEXT NOT NULL
);
PRAGMA user_version=2;
