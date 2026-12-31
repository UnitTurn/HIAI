//! Explicit, incremental usage accounting. The journal never stores transcripts or tool output.
mod agy;
mod codex;
mod prices;
use crate::{
    identity::{Host, Peer},
    routing,
    store::{Project, Store},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
const MAX_SAFE: u64 = 9_007_199_254_740_991;
const UNKNOWN_CODEX: &str = "codex-unrecognized";
pub fn profile() -> Result<PathBuf> {
    Ok(
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .context("用户目录不可用")?
            .into(),
    )
}
pub(crate) fn model_ok(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
fn utc_ms(s: &str) -> Option<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(s)
        .ok()?
        .timestamp_millis();
    (at > 0).then_some(at)
}
#[derive(Debug, Eq, PartialEq)]
struct Sample {
    key: String,
    at_ms: i64,
    model: String,
    input: u64,
    cached: Option<u64>,
    output: u64,
    reasoning: Option<u64>,
    turn: Option<String>,
}
#[derive(Debug, Eq, PartialEq)]
enum Reading {
    Skip,
    Invalid,
    Sample(Sample),
}

pub struct Tokens {
    pub model: String,
    pub calls: Option<u64>,
    pub input: u64,
    pub cached: Option<u64>,
    pub output: u64,
    pub reasoning: Option<u64>,
}
impl Tokens {
    pub fn from_cli(host: Host, model: Option<&str>, v: &Value) -> Option<Self> {
        let count = |k: &str| v[k].as_u64().filter(|n| *n <= MAX_SAFE);
        let input = count("input_tokens")?;
        let output = count("output_tokens")?;
        let cached = match host {
            Host::Codex => count("cached_input_tokens").filter(|c| *c <= input),
            Host::Agy => count("cache_read_tokens"),
        };
        let reasoning = count("reasoning_output_tokens")
            .or_else(|| count("thinking_tokens"))
            .filter(|r| *r <= output);
        // A terminal turn can contain many model calls. A turn count is not a call count.
        Some(Self {
            model: model.filter(|s| model_ok(s)).unwrap_or("unknown").into(),
            calls: count("model_calls"),
            input,
            cached,
            output,
            reasoning,
        })
    }
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &self,
        db: &Connection,
        project: i64,
        host: Host,
        kind: &str,
        actor: &str,
        source: &str,
        key: &str,
        at: i64,
    ) -> Result<usize> {
        Ok(db.execute("INSERT INTO samples(project,host,kind,actor,source,sample,at,model,calls,input,cached,output,reasoning)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(kind,host,source,sample) DO NOTHING",
        params![project,host.as_str(),kind,actor,source,key,at,self.model,self.calls.map(|v|v as i64),self.input as i64,self.cached.map(|v|v as i64),self.output as i64,self.reasoning.map(|v|v as i64)])?)
    }
}
pub fn path(p: &Project, peer: Peer) -> Result<PathBuf> {
    match peer.host {
        Host::Codex => codex::path(peer),
        Host::Agy => agy::path(Path::new(&p.root), peer),
    }
}
struct Contact {
    p: Project,
    name: String,
    host: String,
    id: String,
    bound: i64,
    position: u64,
    source: String,
}

fn sync(store: &Store, c: &Contact) -> Result<Value> {
    let host = Host::parse(&c.host)?;
    let peer = Peer::new(host, c.id.parse()?)?;
    let path = path(&c.p, peer)?;
    ensure!(
        routing::unique_file(&path)? == c.source,
        "用量文件已替换，跳过"
    );
    let mut f = File::open(&path)?;
    let end = f.metadata()?.len();
    ensure!(end >= c.position, "用量文件已被截断，跳过");
    f.seek(SeekFrom::Start(c.position))?;
    let mut reader = BufReader::new(f.take(end - c.position));
    let mut offset = c.position;
    let mut bad = 0;
    let mut line = vec![];
    let mut samples = vec![];
    loop {
        line.clear();
        let n = reader
            .by_ref()
            .take(32 * 1024 * 1024)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            ensure!(n < 32 * 1024 * 1024, "单条日志过大，已停止读取");
            break;
        }
        offset += n as u64;
        match match host {
            Host::Codex => codex::parse(peer, &line),
            Host::Agy => agy::parse(peer, &line),
        } {
            Reading::Sample(s) if s.at_ms >= c.bound => samples.push(s),
            Reading::Invalid => bad += 1,
            _ => {}
        }
    }
    let mut added = 0;
    if offset > c.position {
        let tx = store.conn.unchecked_transaction()?;
        let locked=tx.execute("UPDATE contacts SET position=? WHERE project=? AND name=? AND host=? AND thread=? AND bound=? AND position=? AND source=?",
            params![i64::try_from(offset)?,c.p.id,c.name,c.host,c.id,c.bound,i64::try_from(c.position)?,c.source])?;
        ensure!(locked == 1, "绑定或进度刚刚变更，本次不重复计入");
        for s in samples {
            let row = Tokens {
                model: s.model,
                calls: Some(1),
                input: s.input,
                cached: s.cached,
                output: s.output,
                reasoning: s.reasoning,
            };
            added += row.insert(
                &tx, c.p.id, host, "desktop", &c.name, &c.id, &s.key, s.at_ms,
            )?;
        }
        tx.commit()?;
    }
    Ok(json!({"added":added,"skipped_invalid":bad}))
}
pub fn usage(db: &Store, p: Option<&Project>) -> Result<Value> {
    let filter = p.map(|s| s.id);
    let contacts=db.conn.prepare("SELECT p.id,p.name,p.root,c.name,c.host,c.thread,c.bound,c.position,c.source FROM projects p JOIN contacts c ON c.project=p.id WHERE ?1 IS NULL OR p.id=?1")?
        .query_map([filter],|r|Ok(Contact{p:Project{id:r.get(0)?,name:r.get(1)?,root:r.get(2)?},name:r.get(3)?,host:r.get(4)?,id:r.get(5)?,bound:r.get(6)?,position:r.get::<_,i64>(7)? as u64,source:r.get(8)?}))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let coverage = contacts
        .iter()
        .map(|c| {
            let mut status = sync(db, c).unwrap_or_else(|e| json!({"error":format!("{e:#}")}));
            status["project"] = json!(c.p.name);
            status["name"] = json!(c.name);
            status
        })
        .collect::<Vec<_>>();
    let rates = prices::Rates::load(&db.home)?;
    let mut rows = vec![];
    let mut st = db.conn.prepare(
        "SELECT p.name,s.host,s.kind,s.actor,
            coalesce(nullif(s.model,'unknown'),j.requested_model,'unknown') AS effective_model,
            count(*), CASE WHEN count(s.calls)=count(*) THEN sum(s.calls) END,sum(s.input),
            CASE WHEN count(s.cached)=count(*) THEN sum(s.cached) END,sum(s.output),
            CASE WHEN count(s.reasoning)=count(*) THEN sum(s.reasoning) END,
            CASE WHEN s.model!='unknown' THEN 'reported' WHEN j.requested_model IS NOT NULL
              THEN 'requested' ELSE 'unknown' END AS model_source,
            coalesce(sum(s.cached),0), sum(CASE WHEN s.cached IS NULL THEN s.input ELSE 0 END)
         FROM samples s JOIN projects p ON p.id=s.project
         LEFT JOIN journal j ON s.source=j.id AND s.kind=j.kind AND s.project=j.project
         WHERE ?1 IS NULL OR p.id=?1
         GROUP BY p.id,s.host,s.kind,s.actor,effective_model,model_source
         ORDER BY sum(s.input)+sum(s.output) DESC",
    )?;
    let mut q = st.query([filter])?;
    while let Some(r) = q.next()? {
        let host = Host::parse(&r.get::<_, String>(1)?)?;
        let model: String = r.get(4)?;
        let input = r.get::<_, i64>(7)? as u64;
        let cached = r.get::<_, Option<i64>>(8)?.map(|c| c as u64);
        let output = r.get::<_, i64>(9)? as u64;
        let source: String = r.get(11)?;
        let known = r.get::<_, i64>(12)? as u64;
        let unreported = r.get::<_, i64>(13)? as u64;
        let cost = rates.get(host, &model).and_then(|(rate, basis)| {
            let calc = |cache| {
                rate.cost(
                    if host == Host::Codex {
                        input.saturating_sub(cache)
                    } else {
                        input
                    },
                    cache,
                    output,
                )
            };
            if let Some(cache) = cached {
                Some(json!({"value":calc(cache),"unit":rate.unit.label(),"basis":basis}))
            } else if host == Host::Codex {
                let a = calc(known);
                let b = calc(known + unreported);
                Some(json!({"min":a.min(b),"max":a.max(b),"unit":rate.unit.label(),"basis":basis}))
            } else {
                None
            }
        });
        rows.push(json!({"project":r.get::<_,String>(0)?,"host":host,"kind":r.get::<_,String>(2)?,"actor":r.get::<_,String>(3)?,"model":model,"model_source":source,"samples":r.get::<_,i64>(5)?,
        "calls":r.get::<_,Option<i64>>(6)?,"input":input,"cached":cached,"output":output,"reasoning":r.get::<_,Option<i64>>(10)?,"estimate":cost}));
    }
    let missing:i64=db.conn.query_row("SELECT count(*) FROM journal j WHERE kind IN ('run','review') AND finished IS NOT NULL AND (?1 IS NULL OR project=?1) AND NOT EXISTS(SELECT 1 FROM samples s WHERE s.source=j.id AND s.kind=j.kind)",[filter],|r|r.get(0))?;
    Ok(json!({"coverage":coverage,"rows":rows,"jobs_without_usage":missing}))
}
