//! Event checks use only the mailbox counters. A future deadline is a
//! one-shot confirmation of an observed failure, never an idle poll.
use super::scan::{Code, Issue};
use crate::delivery::status::route_list as health_list;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

pub(super) const MERGE_MS: i64 = 2_000;
pub(super) const FAILURE_MS: i64 = 60_000;
pub(super) const BURST: i64 = 3;
pub(super) const BURST_MS: i64 = 5_000;
pub(super) const RETRY_MS: i64 = 120_000;
pub(super) const QUIET_MS: i64 = 60_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Live {
    pub changed_ms: i64,
    pub waiting: u64,
    pub due_ms: Option<i64>,
    pub issues: Vec<Issue>,
}

pub(super) struct Counts {
    pub count: u64,
    pub latest_seq: Option<i64>,
    pub rows: Vec<(i64, u8)>,
    waiting: u64,
    due_ms: Option<i64>,
}

impl Live {
    pub(super) fn add(&mut self, id: &str, counts: Counts) {
        self.waiting += counts.waiting;
        self.due_ms = self.due_ms.into_iter().chain(counts.due_ms).min();
        if counts.count > 0 {
            self.issues.push(Issue {
                project: Some(id.to_owned()),
                code: Code::Delivery,
                count: counts.count,
                latest_seq: counts.latest_seq,
            });
        }
    }
}

// The retry worker temporarily moves retry_pending to pushing. Do not
// mistake that reservation for a recovery and report its next defer twice.
// A legacy mailbox need not have the optional retry table.
pub(super) fn counts(
    conn: &Connection,
    from: i64,
    at: i64,
    legacy_high_water: Option<i64>,
    confirmed: &[i64],
) -> Result<Counts> {
    let queue: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
         WHERE type='table' AND name='hiai_push_recovery')",
        [],
        |r| r.get(0),
    )?;
    let reserved = if queue {
        "OR (m.route='pushing' AND EXISTS(SELECT 1 FROM hiai_push_recovery q
            WHERE q.message_id=m.id AND q.dest=m.dest AND q.claimed_at=m.notice_at))"
    } else {
        ""
    };
    // Only accelerate a burst after three *still unresolved* messages
    // survive the short grace period. The third oldest supplies the timer.
    // Keep already reported rows eligible if a burst partially recovers.
    let sql = format!(
        "WITH failures AS (
           SELECT m.seq,m.created,m.route IN ('retry_pending','pushing') AS retry,
             CASE WHEN m.route IN ('push_failed','team_failed') THEN 1
                  WHEN m.route='delivery_unknown' THEN 2 ELSE 0 END severity
           FROM messages m
           WHERE m.read_at IS NULL AND m.created BETWEEN ?1 AND ?2
             AND (m.route IN (SELECT value FROM json_each(?8))
                  OR m.route IN (SELECT value FROM json_each(?9)) {reserved})
             AND NOT (m.sender GLOB 'operator:*' AND coalesce(m.request_key,'') GLOB 'hiai-health-*')
             AND NOT EXISTS(SELECT 1 FROM messages r WHERE r.parent=m.id)
         ), burst AS (
           SELECT created+?5 AS ready FROM failures
           WHERE NOT retry AND created>?2-?3
           ORDER BY created LIMIT 1 OFFSET ?6
         ), timed AS (
           SELECT seq,severity,CASE
             WHEN retry THEN created+?4
             WHEN seq<=?7 OR seq IN (SELECT value FROM json_each(?10)) THEN ?2
             ELSE min(created+?3,max(created+?5,coalesce((SELECT ready FROM burst),created+?3)))
           END AS ready FROM failures
         )
         SELECT count(*) FILTER(WHERE ready<=?2),max(seq) FILTER(WHERE ready<=?2),
                count(*) FILTER(WHERE ready>?2),min(ready) FILTER(WHERE ready>?2),
                json_group_array(json_array(seq,severity) ORDER BY seq) FILTER(WHERE ready<=?2)
         FROM timed"
    );
    let (mut counts, raw) = conn.query_row(
        &sql,
        params![
            from,
            at,
            FAILURE_MS,
            RETRY_MS,
            BURST_MS,
            BURST - 1,
            legacy_high_water,
            health_list("incident"),
            health_list("retry"),
            serde_json::to_string(confirmed)?
        ],
        |r| {
            Ok((
                Counts {
                    count: r.get::<_, i64>(0)? as u64,
                    latest_seq: r.get(1)?,
                    waiting: r.get::<_, i64>(2)? as u64,
                    due_ms: r.get(3)?,
                    rows: vec![],
                },
                r.get::<_, String>(4)?,
            ))
        },
    )?;
    counts.rows = serde_json::from_str(&raw)?;
    Ok(counts)
}
