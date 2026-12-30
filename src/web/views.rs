//! Read-only management views. Stats and usage require an explicit project.
//! Only the local team snapshot accepts the launcher's default project.
use super::{
    Panel,
    operator::{in_project, keep, response},
};
use crate::{store::Store, team, team_registry as roster};
use anyhow::{Context, Result};
use axum::{extract::State, http::HeaderMap, response::Response};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;

// Preserve only the file's declarative fields for visual editor round trips.
// The runtime capability overlay must never be serialized into team.toml.
pub(super) fn editor_declarations(spec: &mut Value, source: &toml::Value) {
    let Some(entries) = source.get("members").and_then(toml::Value::as_array) else {
        return;
    };
    let Some(members) = spec.get_mut("members").and_then(Value::as_array_mut) else {
        return;
    };
    for member in members {
        let Some(entry) = entries
            .iter()
            .find(|e| e.get("role").and_then(toml::Value::as_str) == member["role"].as_str())
        else {
            continue;
        };
        for key in ["skills", "capacity"] {
            if let Some(value) = entry.get(key) {
                member["declaration"][key] = json!(value);
            }
        }
    }
}

pub(super) fn state(db: &Store) -> Result<Value> {
    let file = team::config(&db.root)?;
    let mut info = match team::status(db) {
        Ok(s) if s["state"] == "empty" => {
            let sample = roster::parse(team::SAMPLE)?;
            json!({"state":"empty","name":sample.name,"members":sample.members})
        }
        Ok(v) => v,
        Err(e) => json!({"state":"invalid","name":"配置待修正","members":[],"error":e.to_string()}),
    };
    if info["state"] != "invalid"
        && let Some(text) = file.as_deref()
    {
        let source: toml::Value = toml::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|_| anyhow::anyhow!("团队配置已变化，请刷新后再编辑"))?;
        editor_declarations(&mut info, &source);
    }
    let mut logs = vec![];
    let mut messages = vec![];
    if let Some(operator) = team::operator_id(db)? {
        let mut events = db.conn.prepare(
            "SELECT ts,kind,role,detail FROM hiai_team_events ORDER BY id DESC LIMIT 80",
        )?;
        logs=events.query_map([],|r|Ok(json!({"time":r.get::<_,i64>(0)?,"kind":r.get::<_,String>(1)?,"role":r.get::<_,Option<String>>(2)?,"text":r.get::<_,String>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        // Only operator conversations and relay legs explicitly requested by that
        // operator are visible. Never expose unrelated native chat bodies.
        // A pre-existing native conversation can have unrelated history.
        // Only workbench mail sent since this binding (including its parent)
        // may be attributed to the new role.
        let native = if crate::native_roles::installed(&db.conn)? {
            "UNION ALL SELECT address,role,after_seq FROM hiai_native_roles"
        } else {
            ""
        };
        let (intent_fields, intent_join) = if crate::intent::installed(&db.conn)? {
            (
                "i.kind,coalesce(i.silent,0)",
                "LEFT JOIN hiai_message_kinds i ON i.message_id=m.id",
            )
        } else {
            ("NULL,0", "")
        };
        let sql=format!(
           "WITH participants AS (SELECT address,role,0 AS after_seq FROM hiai_team_bindings WHERE active=1 {native})
            SELECT m.id,m.created,coalesce(a.role,'operator'),coalesce(b.role,'operator'),m.body,m.route,m.parent,j.error,m.read_at,{intent_fields}
              FROM messages m
              {intent_join}
              LEFT JOIN messages parent ON parent.id=m.parent
              LEFT JOIN participants a ON a.address=m.sender AND coalesce(parent.seq,m.seq)>a.after_seq
              LEFT JOIN participants b ON b.address=m.dest AND coalesce(parent.seq,m.seq)>b.after_seq
              LEFT JOIN hiai_team_jobs j ON j.message_id=m.id
              WHERE (m.sender=?1 AND b.address IS NOT NULL)
                 OR (m.dest=?1 AND a.address IS NOT NULL)
                 OR (a.address IS NOT NULL AND b.address IS NOT NULL AND EXISTS
                     (SELECT 1 FROM hiai_team_relays r WHERE r.initiator=?1 AND r.message_id IN (m.id,m.parent)))
              ORDER BY m.seq DESC LIMIT 100");
        let mut statement = db.conn.prepare(&sql)?;
        messages=statement.query_map(params![operator.to_string()], |r|Ok(json!({
           "id":r.get::<_,String>(0)?,"time":r.get::<_,i64>(1)?,"from":r.get::<_,String>(2)?,
           "to":r.get::<_,String>(3)?,"body":r.get::<_,String>(4)?,"route":crate::delivery::status::code(&r.get::<_,String>(5)?),
           "parent":r.get::<_,Option<String>>(6)?,"error":r.get::<_,Option<String>>(7)?,
           "read_at":r.get::<_,Option<i64>>(8)?,"kind":r.get::<_,Option<crate::intent::Kind>>(9)?,
           "silent":r.get::<_,bool>(10)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        messages.reverse();
        // A changed manifest must not relabel a former member's conversation.
        if info["state"] != "ready" {
            messages.clear();
        } else {
            // Only enrich rows already authorized for this operator. Never
            // traverse a batch to discover other conversations.
            crate::direct::annotate(db, &mut messages).context("无法读取本项目投递状态")?;
        }
    }
    Ok(
        json!({"team":info,"config":file,"template":team::SAMPLE,"writing_template":crate::projects::WRITING,"events":logs,"messages":messages,
        "project":db.root.file_name().and_then(|s|s.to_str()).unwrap_or("HIAI"),"version":env!("CARGO_PKG_VERSION")}),
    )
}

async fn read(
    panel: Panel,
    headers: HeaderMap,
    query: impl FnOnce(&Path) -> Result<Value> + Send + 'static,
) -> Response {
    in_project(panel, headers, false, move |root, id| {
        response(query(root).map(|mut data| {
            data["project_id"] = json!(id);
            data
        }))
    })
    .await
}

pub(super) async fn snapshot(State(p): State<Panel>, mut headers: HeaderMap) -> Response {
    if !headers.contains_key("x-hiai-project")
        && let Some(id) = p.library.default_id().and_then(|id| id.parse().ok())
    {
        headers.insert("x-hiai-project", id);
    }
    let library = p.library.clone();
    read(p, headers, move |root| {
        let db = Store::inspect(root)?;
        // Read bindings, individual receipts and delivery shape in the same snapshot.
        let _snapshot = db.conn.unchecked_transaction()?;
        let mut data = state(&db)?;
        data["busy"] = json!(library.is_busy(root));
        Ok(data)
    })
    .await
}

pub(super) async fn stats(State(p): State<Panel>, headers: HeaderMap) -> Response {
    read(p, headers, |root| {
        crate::stats::report(&Store::inspect(root)?, None)
    })
    .await
}

/// Only the pinned operations project can see the core's reduced view. Never
/// fall back to the global status or include enrollment / filesystem errors.
pub(super) async fn escalation(State(p): State<Panel>, headers: HeaderMap) -> Response {
    read(p, headers, |root| {
        let value = crate::health::escalation_view(root)
            .ok()
            .flatten()
            .map(project_escalation);
        Ok(json!({"escalation":value}))
    })
    .await
}

fn project_escalation(mut data: Value) -> Value {
    keep(
        &mut data,
        &[
            "active",
            "closed",
            "escalated",
            "blocked",
            "max_rounds",
            "last_hour_ms",
            "omitted",
            "incidents",
        ],
    );
    let Some(rows) = data.get_mut("incidents").and_then(Value::as_array_mut) else {
        return Value::Null;
    };
    rows.retain_mut(|row| {
        if !row.is_object() {
            return false;
        }
        keep(
            row,
            &[
                "id",
                "code",
                "count",
                "rounds",
                "state",
                "reason",
                "route",
                "delivery_state",
                "receipt_state",
                "target_pinned",
                "blocked_reason",
                "retry_at_ms",
                "retry_count",
                "first_ms",
                "last_ms",
                "closed_ms",
            ],
        );
        // Only the health projection can attest a receipt. Never derive it
        // from the transport phase or expose the evidence behind it.
        if !matches!(
            row["receipt_state"].as_str(),
            Some("read" | "replied" | "unread" | "unknown")
        ) {
            row["receipt_state"] = json!("unknown");
        }
        // A diagnostic is a public category, never the stored exception or
        // its context. Treat unrecognized values like a pre.2 snapshot.
        if !matches!(
            row["blocked_reason"].as_str(),
            Some(
                "local_busy"
                    | "local_unavailable"
                    | "target_invalid"
                    | "ticket_conflict"
                    | "outcome_unknown"
                    | "missing_target"
                    | "evidence_unavailable"
            )
        ) {
            row["blocked_reason"] = Value::Null;
        }
        if !matches!(row["retry_at_ms"].as_i64(), Some(1..=8_640_000_000_000_000)) {
            row["retry_at_ms"] = Value::Null;
        }
        if !matches!(row["retry_count"].as_u64(), Some(0..=9_007_199_254_740_991)) {
            row["retry_count"] = Value::Null;
        }
        true
    });
    data
}

pub(super) async fn usage(State(p): State<Panel>, headers: HeaderMap) -> Response {
    let hours = headers.get("x-hiai-hours").cloned();
    read(p, headers, move |root| {
        let report = || -> Result<Value> {
            let hours = hours
                .as_ref()
                .map(|h| h.to_str()?.parse::<u64>().map_err(anyhow::Error::from))
                .transpose()?;
            crate::meter::report(root, hours)
        };
        report().map_err(|_| {
            anyhow::anyhow!("无法读取桌面用量，请检查项目登记、团队状态与本机费率文件。")
        })
    })
    .await
}
