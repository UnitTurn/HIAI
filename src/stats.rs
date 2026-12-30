//! Local usage counters. Meter host submissions separately from notifications
//! and provider-reported model usage. Never persist inputs, outputs or errors.
use crate::{
    identity::Host,
    intent,
    providers::{self, Usage},
    store::{Store, now},
    team, team_registry,
};
use anyhow::{Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS hiai_provider_runs(
 id TEXT PRIMARY KEY,
 started INTEGER NOT NULL, finished INTEGER,
 role TEXT NOT NULL, host TEXT NOT NULL,
 purpose TEXT NOT NULL CHECK(purpose IN ('message','handshake','desktop')),
 phase TEXT NOT NULL CHECK(phase IN ('pending','completed','failed','unconfirmed')),
 model_calls INTEGER,input_tokens INTEGER,output_tokens INTEGER,cached_tokens INTEGER,reasoning_tokens INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS hiai_runs_time ON hiai_provider_runs(started,role);";

pub(crate) enum Purpose<'a> {
    Message(&'a str),
    Handshake,
    Desktop,
}
const MAX_SAFE: u64 = 9_007_199_254_740_991;
pub(crate) fn recorded(conn: &Connection, id: &str) -> Result<bool> {
    let available:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_provider_runs')",[],|r|r.get(0))?;
    Ok(available
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM hiai_provider_runs WHERE id=?)",
            [id],
            |r| r.get(0),
        )?)
}
fn valid(n: Option<u64>) -> Option<u64> {
    n.filter(|v| *v <= MAX_SAFE)
}
fn sql_count(n: Option<u64>) -> Option<i64> {
    valid(n).map(|v| v as i64)
}
fn count(row: &rusqlite::Row<'_>, n: usize) -> Result<u64> {
    Ok(row.get::<_, i64>(n)?.try_into()?)
}

struct Run<'a> {
    id: String,
    started: i64,
    role: &'a str,
    host: Host,
    purpose: &'static str,
}

impl<'a> Run<'a> {
    fn new(role: &'a str, host: Host, purpose: Purpose<'_>) -> Self {
        let (label, id) = match purpose {
            Purpose::Message(id) => ("message", id.to_owned()),
            Purpose::Handshake => ("handshake", Uuid::new_v4().to_string()),
            Purpose::Desktop => ("desktop", Uuid::new_v4().to_string()),
        };
        Self {
            id,
            started: now(),
            role,
            host,
            purpose: label,
        }
    }
    fn start(&self, conn: &Connection) -> Result<()> {
        conn.execute_batch(SCHEMA)?;
        let n = conn.execute(
            "INSERT OR IGNORE INTO hiai_provider_runs(id,started,role,host,purpose,phase)
            VALUES(?,?,?,?,?,'pending')",
            params![
                self.id,
                self.started,
                self.role,
                self.host.as_str(),
                self.purpose
            ],
        )?;
        ensure!(n == 1, "已有同一调用的用量记录");
        Ok(())
    }
    fn finish(&self, conn: &Connection, success: bool, u: Usage) -> Result<()> {
        // A verified host result proves a submission, including the desktop
        // registration path, for which stream counters may be unavailable.
        let phase = if success {
            "completed"
        } else if u.submitted {
            "failed"
        } else {
            "unconfirmed"
        };
        let input = valid(u.input_tokens);
        let output = valid(u.output_tokens);
        // AGY may report newly processed input separately from cache reads.
        // Only Codex documents cachedInputTokens as a subset of inputTokens.
        let cache = valid(u.cached_tokens)
            .filter(|c| self.host != Host::Codex || input.is_some_and(|i| *c <= i));
        let reasoning = valid(u.reasoning_tokens).filter(|r| output.is_some_and(|o| *r <= o));
        let n=conn.execute("UPDATE hiai_provider_runs SET finished=?,phase=?,model_calls=?,input_tokens=?,
            output_tokens=?,cached_tokens=?,reasoning_tokens=? WHERE id=? AND phase='pending' AND started=?",
            params![now(),phase,sql_count(u.model_calls),sql_count(input),sql_count(output),sql_count(cache),sql_count(reasoning),self.id,self.started])?;
        ensure!(n == 1, "原始调用已结算或不可用");
        Ok(())
    }
}

// The request, not the observer, owns delivery. Do not let a telemetry error
// cause a model to run again or hide a real answer from the recipient.
pub(crate) fn track<T>(
    db: &Store,
    role: &str,
    host: Host,
    purpose: Purpose<'_>,
    op: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let run = Run::new(role, host, purpose);
    let recorded = run.start(&db.conn).is_ok();
    if recorded {
        team::pulse(db);
    }
    let (result, usage) = providers::measure(op);
    if recorded && run.finish(&db.conn, result.is_ok(), usage).is_ok() {
        team::pulse(db);
    } else {
        eprintln!("HIAI: 本次用量记录不完整，请勿因此重复发送");
    }
    result
}

#[derive(Default, Clone, Copy)]
struct Summary {
    messages: u64,
    silent: u64,
    native_notifications: u64,
    wakes: u64,
    completed: u64,
    failed: u64,
    pending: u64,
    unconfirmed: u64,
    reported_calls: u64,
    reported_tokens: u64,
    calls: u64,
    input: u64,
    output: u64,
    cache: u64,
    reasoning: u64,
    reported_cache: u64,
    reported_reasoning: u64,
    managed: u64,
    handshakes: u64,
    desktop: u64,
}
impl Summary {
    fn json(self) -> Value {
        let requests = self.completed + self.failed;
        let measured = |n, coverage| {
            if (requests == 0
                && self.pending == 0
                && self.unconfirmed == 0
                && self.native_notifications == 0)
                || coverage > 0
            {
                valid(Some(n))
            } else {
                None
            }
        };
        json!({
            "messages":self.messages,"silent":self.silent,
            "native_notifications":self.native_notifications,"wakes":self.wakes,
            "requests":requests,"completed":self.completed,"failed":self.failed,
            "pending":self.pending,"preflight_failed":self.unconfirmed,
            "unknown":requests.saturating_sub(self.reported_calls),
            "reported_calls":self.reported_calls,"reported_tokens":self.reported_tokens,
            "model_calls":measured(self.calls,self.reported_calls),
            "input_tokens":measured(self.input,self.reported_tokens),"output_tokens":measured(self.output,self.reported_tokens),
            "cached_tokens":measured(self.cache,self.reported_cache),"reasoning_tokens":measured(self.reasoning,self.reported_reasoning),
            "reported_cached":self.reported_cache,"reported_reasoning":self.reported_reasoning,
            "by_purpose":{"message":self.managed,"handshake":self.handshakes,"desktop":self.desktop}
        })
    }
    fn add(&mut self, d: Self) {
        macro_rules! add {($($f:ident),*)=>{$(self.$f=self.$f.saturating_add(d.$f);)*};}
        add!(
            messages,
            silent,
            native_notifications,
            wakes,
            completed,
            failed,
            pending,
            unconfirmed,
            reported_calls,
            reported_tokens,
            calls,
            input,
            output,
            cache,
            reasoning,
            reported_cache,
            reported_reasoning,
            managed,
            handshakes,
            desktop
        );
    }
}

const KINDS: [&str; 7] = [
    "task", "question", "result", "info", "ack", "progress", "alert",
];
struct Report {
    since: Option<i64>,
    totals: Summary,
    roles: BTreeMap<String, (String, Summary)>,
    categories: BTreeMap<&'static str, u64>,
}
impl Report {
    fn add(&mut self, role: Option<String>, start: i64, row: Summary) {
        self.since = Some(self.since.map_or(start, |s| s.min(start)));
        self.totals.add(row);
        if let Some((_, bucket)) = role.and_then(|r| self.roles.get_mut(&r)) {
            bucket.add(row);
        }
    }
    fn messages(&mut self, db: &Connection, after: i64) -> Result<()> {
        if !intent::installed(db)? {
            return Ok(());
        }
        let mut st = db.prepare(
            "SELECT k.recipient_role,k.kind,MIN(m.created),COUNT(*),SUM(k.silent),
              SUM(CASE WHEN k.silent=0 AND m.notice_at>0 AND m.route IN
                (SELECT value FROM json_each(?2)) THEN 1 ELSE 0 END),
              SUM(CASE WHEN k.silent=0 AND m.route IN (SELECT value FROM json_each(?3))
                    THEN 1 ELSE 0 END)
             FROM hiai_message_kinds k JOIN messages m ON m.id=k.message_id
             WHERE m.created>=?1 GROUP BY k.recipient_role,k.kind",
        )?;
        let mut rows = st.query(rusqlite::params![
            after,
            crate::delivery::status::route_list("native_notification"),
            crate::delivery::status::route_list("wake")
        ])?;
        while let Some(r) = rows.next()? {
            let kind: intent::Kind = r.get(1)?;
            let part = Summary {
                messages: count(r, 3)?,
                silent: count(r, 4)?,
                native_notifications: count(r, 5)?,
                wakes: count(r, 6)?,
                ..Default::default()
            };
            *self.categories.entry(kind.as_str()).or_default() += part.messages;
            self.add(r.get(0)?, r.get(2)?, part);
        }
        Ok(())
    }
    fn runs(&mut self, db: &Connection, after: i64) -> Result<()> {
        if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='hiai_provider_runs')",[],|r|r.get::<_,bool>(0))?{
            return Ok(())
        }
        // Only reported, paired input/output samples enter the paired totals.
        // Unknown components stay unknown. No whole-thread token estimates.
        let mut st=db.prepare(
            "SELECT role,MIN(started),COUNT(*),phase,purpose,COUNT(model_calls),
             COALESCE(SUM(model_calls),0),
             COUNT(CASE WHEN input_tokens IS NOT NULL AND output_tokens IS NOT NULL THEN 1 END),
             COALESCE(SUM(input_tokens) FILTER(WHERE output_tokens IS NOT NULL),0),
             COALESCE(SUM(output_tokens) FILTER(WHERE input_tokens IS NOT NULL),0),
             COUNT(cached_tokens),COALESCE(SUM(cached_tokens),0),COUNT(reasoning_tokens),COALESCE(SUM(reasoning_tokens),0)
             FROM hiai_provider_runs WHERE started>=? GROUP BY role,phase,purpose")?;
        let mut rows = st.query([after])?;
        while let Some(r) = rows.next()? {
            let nrows = count(r, 2)?;
            let mut part = Summary::default();
            match r.get_ref(3)?.as_str()? {
                "pending" => part.pending = nrows,
                "unconfirmed" => part.unconfirmed = nrows,
                phase @ ("completed" | "failed") => {
                    if phase == "completed" {
                        part.completed = nrows
                    } else {
                        part.failed = nrows
                    }
                    match r.get_ref(4)?.as_str()? {
                        "message" => part.managed = nrows,
                        "handshake" => part.handshakes = nrows,
                        "desktop" => part.desktop = nrows,
                        _ => anyhow::bail!("未知调用来源"),
                    }
                    part.reported_calls = count(r, 5)?;
                    part.calls = count(r, 6)?;
                    part.reported_tokens = count(r, 7)?;
                    part.input = count(r, 8)?;
                    part.output = count(r, 9)?;
                    part.reported_cache = count(r, 10)?;
                    part.cache = count(r, 11)?;
                    part.reported_reasoning = count(r, 12)?;
                    part.reasoning = count(r, 13)?;
                }
                _ => anyhow::bail!("未知调用状态"),
            }
            self.add(r.get(0)?, r.get(1)?, part);
        }
        Ok(())
    }
}

pub(crate) fn report(db: &Store, hours: Option<u64>) -> Result<Value> {
    ensure!(hours.is_none_or(|n| (1..=87600).contains(&n)), "时段无效");
    let end = now();
    let after = hours.map_or(0, |h| end.saturating_sub(h as i64 * 3_600_000));
    let roles = team::config(&db.root)?
        .and_then(|raw| team_registry::parse(&raw).ok())
        .map(|spec| {
            spec.members
                .into_iter()
                .map(|m| (m.role, (m.title, Summary::default())))
                .collect()
        })
        .unwrap_or_default();
    let mut r = Report {
        since: None,
        totals: Summary::default(),
        roles,
        categories: KINDS.into_iter().map(|k| (k, 0)).collect(),
    };
    let tx = db.conn.unchecked_transaction()?;
    r.messages(&tx, after)?;
    r.runs(&tx, after)?;
    tx.commit()?;
    let roles: Vec<_> = r
        .roles
        .into_iter()
        .map(|(role, (title, counts))| {
            let mut row = counts.json();
            row["role"] = json!(role);
            row["title"] = json!(title);
            row
        })
        .collect();
    Ok(
        json!({"version":1,"since_ms":r.since,"as_of_ms":end,"hours":hours,"totals":r.totals.json(),
        "by_kind":r.categories,"roles":roles}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn roles_period_and_coverage_do_not_extrapolate_unreported_calls() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Store::open(temp.path())?;
        team::write_config(
            &db.root,
            None,
            "version=1\n[team]\nname='Local'\n[[members]]\nrole='dev'\ntitle='Developer'\nharness='codex'\ninstructions='PRIVATE-TEXT'\n",
        )?;
        let old = Run {
            started: now() - 7_200_000,
            ..Run::new("dev", Host::Codex, Purpose::Handshake)
        };
        old.start(&db.conn)?;
        old.finish(
            &db.conn,
            true,
            Usage {
                submitted: true,
                model_calls: Some(10),
                ..Usage::default()
            },
        )?;
        let confirmed = Run::new("dev", Host::Codex, Purpose::Message("not-public-id"));
        confirmed.start(&db.conn)?;
        assert!(confirmed.start(&db.conn).is_err());
        let awaiting = report(&db, Some(1))?;
        assert_eq!(awaiting["totals"]["pending"], 1);
        assert!(awaiting["totals"]["model_calls"].is_null());
        let u = Usage {
            submitted: true,
            model_calls: Some(2),
            input_tokens: Some(120),
            output_tokens: Some(35),
            cached_tokens: Some(85),
            reasoning_tokens: Some(4),
        };
        confirmed.finish(&db.conn, true, u)?;
        assert!(confirmed.finish(&db.conn, false, Usage::default()).is_err());
        let other = Run::new("former", Host::AgyCli, Purpose::Message("not-public-other"));
        other.start(&db.conn)?;
        other.finish(
            &db.conn,
            true,
            Usage {
                submitted: true,
                input_tokens: Some(278),
                output_tokens: Some(4),
                cached_tokens: Some(30214),
                ..Usage::default()
            },
        )?;
        let declined = Run::new("dev", Host::Codex, Purpose::Desktop);
        declined.start(&db.conn)?;
        declined.finish(&db.conn, false, Usage::default())?;
        let failed = Run::new("dev", Host::Codex, Purpose::Message("not-public-err"));
        failed.start(&db.conn)?;
        failed.finish(
            &db.conn,
            false,
            Usage {
                submitted: true,
                input_tokens: Some(33),
                ..Usage::default()
            },
        )?;
        let r = report(&Store::inspect(&db.root)?, Some(1))?;
        let t = &r["totals"];
        assert_eq!(t["requests"], 3);
        assert_eq!(t["completed"], 2);
        assert_eq!(t["failed"], 1);
        assert_eq!(t["preflight_failed"], 1);
        assert_eq!(t["pending"], 0);
        assert_eq!(t["unknown"], 2);
        assert_eq!(t["reported_calls"], 1);
        assert_eq!(t["model_calls"], 2);
        assert_eq!(t["reported_tokens"], 2);
        assert_eq!(t["input_tokens"], 398);
        assert_eq!(t["output_tokens"], 39);
        assert_eq!(t["cached_tokens"], 30299);
        assert_eq!(t["reasoning_tokens"], 4);
        assert_eq!(r["roles"][0]["input_tokens"], 120);
        assert_eq!(r["roles"][0]["requests"], 2);
        assert_eq!(r["roles"].as_array().unwrap().len(), 1);
        for forbidden in ["PRIVATE-TEXT", "not-public", "former"] {
            assert!(!r.to_string().contains(forbidden));
        }
        assert_eq!(report(&db, None)?["totals"]["model_calls"], 12);
        assert!(report(&db, Some(0)).is_err());
        Ok(())
    }

    #[test]
    fn a_diagnostic_failure_does_not_replay_or_hide_a_host_response() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let db = Store::open(temp.path())?;
        db.conn
            .execute_batch("CREATE TABLE hiai_provider_runs(unexpected TEXT);")?;
        let n = Cell::new(0);
        let value = track(
            &db,
            "writer",
            Host::AgyCli,
            Purpose::Message("test"),
            || {
                n.set(n.get() + 1);
                Ok("original")
            },
        )?;
        assert_eq!(value, "original");
        assert_eq!(n.get(), 1);
        Ok(())
    }

    #[test]
    fn empty_and_preclassification_mailboxes_are_read_only_and_unmetered() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Store::open(dir.path())?;
        db.conn
            .execute_batch("DROP TABLE IF EXISTS hiai_message_kinds;")?;
        let inspected = Store::inspect(&db.root)?;
        let r = report(&inspected, None)?;
        assert_eq!(r["totals"]["requests"], 0);
        assert!(r["since_ms"].is_null());
        assert!(!intent::installed(&db.conn)?);
        assert_eq!(
            db.conn.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name='hiai_provider_runs'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        Ok(())
    }
}
