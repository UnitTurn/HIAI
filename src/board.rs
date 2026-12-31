//! A board response must not contain a name, native ID, prompt, patch or local path.
use crate::store::Store;
use anyhow::{Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashMap;

pub fn list(db: &Store) -> Result<Value> {
    let mut st = db.conn.prepare("SELECT id FROM projects ORDER BY id")?;
    let teams = st
        .query_map([], |r| Ok(json!({"id":r.get::<_,i64>(0)?.to_string()})))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"teams":teams}))
}

pub fn traffic(db: &Store, id: &str, after: i64, prior: &str) -> Result<Value> {
    let project = id.parse::<i64>()?;
    let name: String =
        db.conn
            .query_row("SELECT name FROM projects WHERE id=?", [project], |r| {
                r.get(0)
            })?;
    let mut members = vec![];
    let mut known = HashMap::new();
    let mut generation = format!("p{project}");
    let mut stmt = db
        .conn
        .prepare("SELECT name,bound,thread FROM contacts WHERE project=? ORDER BY bound,name")?;
    let entries = stmt.query_map([project], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for (i, row) in entries.enumerate() {
        let (alias, bound, thread) = row?;
        let tag = format!("r{i}");
        known.insert(thread, tag.clone());
        known.insert(format!("{name}/@{alias}"), tag.clone());
        members.push(json!({"role":tag,"lead":alias.eq_ignore_ascii_case("lead"),"phase":"ready"}));
        generation.push_str(&format!("-{bound}"));
    }
    // Slots depict activity by engine, never persistent workers.
    for host in ["codex", "agy"] {
        let recent:bool=db.conn.query_row("SELECT EXISTS(SELECT 1 FROM journal WHERE project=? AND kind!='send' AND host=? AND created>?)",
          params![project,host,crate::store::now()-24*3600_000],|r|r.get(0))?;
        if recent {
            let tag = if host == "codex" { "w0" } else { "w1" };
            known.insert(host.into(), tag.into());
            members.push(json!({"role":tag,"phase":"ready"}));
            generation.push_str(tag);
        }
    }
    let cursor: i64 = db.conn.query_row(
        "SELECT coalesce(max(seq),0) FROM journal WHERE project=?",
        [project],
        |r| r.get(0),
    )?;
    ensure!(after >= 0, "无效游标");
    let reset = generation != prior || after > cursor;
    let mut messages = vec![];
    let mut updates = vec![];
    let mut st = db.conn.prepare(
        "SELECT seq,created,origin,CASE WHEN kind='send' THEN target ELSE host END,state FROM
        (SELECT seq,created,origin,kind,target,host,state FROM journal
         WHERE project=? AND seq<=? ORDER BY seq DESC LIMIT 512) ORDER BY seq",
    )?;
    let mut rows = st.query(params![project, cursor])?;
    while let Some(r) = rows.next()? {
        let seq = r.get::<_, i64>(0)?;
        let from = r.get::<_, String>(2)?;
        let Some(to) = known.get(&r.get::<_, String>(3)?) else {
            continue;
        };
        let fail = matches!(r.get::<_, String>(4)?.as_str(), "failed" | "uncertain");
        if !reset && seq <= after {
            if fail {
                updates.push(json!({"seq":seq,"fail":true}));
            }
            continue;
        }
        let from = known.get(&from).map(String::as_str).unwrap_or("operator");
        messages.push(json!({"seq":seq,"ts":r.get::<_,i64>(1)?,"from":from,"to":to,"fail":fail}));
    }
    Ok(
        json!({"project_id":id,"members":members,"cursor":cursor,"generation":generation,"reset":reset,"messages":messages,"updates":updates,"more":false}),
    )
}
