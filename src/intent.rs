//! Intent describes the message, independently of whether it requests a notice.
use clap::ValueEnum;
use rusqlite::{
    Connection,
    types::{FromSql, FromSqlError, FromSqlResult, ValueRef},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Task,
    Question,
    Result,
    Info,
    Ack,
    Progress,
    Alert,
}

impl Kind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Question => "question",
            Self::Result => "result",
            Self::Info => "info",
            Self::Ack => "ack",
            Self::Progress => "progress",
            Self::Alert => "alert",
        }
    }

    pub(crate) fn legacy(parent: Option<&str>) -> Self {
        if parent.is_some() {
            Self::Result
        } else {
            Self::Task
        }
    }
}

impl FromSql for Kind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Self::from_str(value.as_str()?, false).map_err(|_| FromSqlError::InvalidType)
    }
}

pub(crate) fn installed(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_message_kinds')",
        [],
        |r| r.get(0),
    )
}

/// Called in the same write transaction as the first classified message.
/// No v2 mailbox migration or backfill is needed by an inspecting client.
pub(crate) fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS hiai_message_kinds(
            message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            kind TEXT NOT NULL CHECK(kind IN ('task','question','result','info','ack','progress','alert')),
            silent INTEGER NOT NULL CHECK(silent IN (0,1)),
            recipient_role TEXT
         ) WITHOUT ROWID;"
    )
}
