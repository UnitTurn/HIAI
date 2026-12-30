//! Native project hooks. No transcript or prompt retention. A generated
//! queue marker is matched only at its corresponding synchronous boundary.
use crate::{
    events,
    identity::{Host, Peer},
    store::Store,
    transport,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Hook {
    #[serde(alias = "hookEventName")]
    hook_event_name: String,
    #[serde(alias = "conversationId")]
    session_id: String,
    #[serde(default, alias = "turnId")]
    turn_id: Option<String>,
    #[serde(default)]
    source: Option<Value>,
    #[serde(default, alias = "transcriptPath")]
    transcript_path: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default, rename = "rootConversationId")]
    root: Option<String>,
}

fn empty() -> Value {
    json!({})
}

fn managed(db: &Store, peer: Peer) -> Result<bool> {
    // A legacy team peer may only have its source marker. Do not let a host
    // hook overwrite that evidence if its wrapper environment is absent.
    if crate::team::managed(db, peer)? {
        return Ok(true);
    }
    Ok(db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM peers WHERE address=? AND source='team')",
        [peer.to_string()],
        |r| r.get(0),
    )?)
}

fn context(p: Peer, event: &str, body: String) -> Value {
    if body.is_empty() {
        return empty();
    }
    match p.host {
        Host::Codex if event == "Stop" => json!({"decision":"block","reason":body}),
        Host::Codex => {
            json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":body}})
        }
        _ => json!({"injectSteps":[{"systemMessage":{"systemMessage":body}}]}),
    }
}

pub fn run(
    db: &mut Store,
    host: Host,
    bytes: &[u8],
    watch: bool,
    seconds: u64,
    global: Option<&crate::global::Profile>,
) -> Result<Value> {
    let h: Hook = serde_json::from_slice(bytes).context("宿主钩子未提供合法会话标识")?;
    let event = h.hook_event_name.as_str();
    let peer = match host {
        Host::Operator => return Ok(empty()),
        Host::Codex => {
            if h.agent_id.as_ref().is_some_and(|a| !a.is_empty()) {
                return Ok(empty());
            }
            Peer::new(host, &h.session_id)?
        }
        _ => {
            if h.root
                .as_deref()
                .is_some_and(|s| !s.is_empty() && s != h.session_id)
            {
                return Ok(empty());
            }
            Peer::antigravity(&h.session_id, h.transcript_path.as_deref())?
        }
    };
    if managed(db, peer)? {
        return Ok(empty());
    }
    if host == Host::Codex
        && let Ok(native) = std::env::var("HIAI_CODEX_WAKE_ID")
        && !crate::wake::current_worker(db, peer, &native)?
    {
        return Ok(empty());
    }
    // Closing a temporary app-server is not the end of the handed-off
    // conversation. Leave unrelated sessions and real desktop exits alone.
    if event == "SessionEnd"
        && std::env::var_os("HIAI_DESKTOP_CREATOR").is_some_and(|v| v == "1")
        && crate::desktop::creator_session(db, peer)?
    {
        return Ok(empty());
    }
    if watch {
        ensure!(
            host == Host::Codex && matches!(event, "UserPromptSubmit" | "PostToolUse"),
            "不支持此后台钩子"
        );
        // Only one long wait per thread, independent of the number of tool calls.
        let events = events::Events::subscribe(&db.root, peer)?;
        let lease = events::Lease::acquire(&db.root, peer)?;
        if !db.arm_hook(
            peer,
            h.turn_id.as_deref(),
            &lease,
            seconds,
            global.is_some(),
        )? {
            return Ok(empty());
        }
        let mut ids = events
            .wait(Instant::now() + Duration::from_secs(seconds), |last| {
                // A native hook can be armed before the harness reports its
                // managed session ID. Re-check ownership when the event arrives.
                if global.is_some_and(|p| !p.still_enabled(&db.root, host)) || managed(db, peer)? {
                    db.release(&lease)?;
                    return Ok(Some(vec![]));
                }
                db.claim(peer, Some(&lease), last)
            })?
            .unwrap_or_default();
        ids.retain(|id| crate::task_io::current_message(db, id, peer).unwrap_or(false));
        if ids.is_empty() {
            return Ok(empty());
        }
        let body = crate::direct::hook_packet(db, peer, &ids)?;
        ensure!(
            body.len() <= crate::direct::hook_limit(peer),
            "收件包超过钩子预算"
        );
        return Ok(context(peer, event, body));
    }
    let lifecycle = match event {
        "SessionStart" => "present",
        "PostToolUse" | "UserPromptSubmit" | "PreInvocation" => "active",
        "Stop" | "Interrupt" => "idle",
        "SessionEnd" => "ended",
        _ => return Ok(empty()),
    };
    let before = db.state(peer)?;
    let first = before.is_none();
    let mut ids = if host == Host::Codex {
        let Some(ids) = crate::codex_turn::boundary(
            db,
            peer,
            event,
            h.turn_id.as_deref(),
            global.is_some(),
            h.source.as_ref().and_then(Value::as_str),
        )?
        else {
            return Ok(empty());
        };
        if before != db.state(peer)? && crate::native_roles::installed(&db.conn)? {
            crate::team::pulse(db);
        }
        if matches!(
            event,
            "Stop" | "SessionEnd" | "Interrupt" | "UserPromptSubmit" | "SessionStart"
        ) {
            events::wake(&db.root, peer)?;
        }
        if matches!(event, "SessionEnd" | "Interrupt") {
            return Ok(empty());
        }
        ids
    } else {
        db.register(peer, lifecycle, "hook")?;
        if lifecycle == "idle" || lifecycle == "ended" {
            db.close_turn(peer, h.turn_id.as_deref())?;
            events::wake(&db.root, peer)?;
            return Ok(empty());
        }
        if managed(db, peer)? {
            return Ok(empty());
        }
        db.claim(peer, None, true)?.unwrap_or_default()
    };
    ids.retain(|id| crate::task_io::current_message(db, id, peer).unwrap_or(false));
    // The CLI cue already includes a per-ID fallback. Never discard a
    // newly claimed hook item in order to expand a reference. Keep one
    // bounded, mailbox-ordered envelope, even when both routes coincide.
    let capacity = crate::direct::MAX_ITEMS.saturating_sub(ids.len());
    if let Ok(expanded) = transport::marker::take(db, peer, event, bytes, capacity)
        && !expanded.is_empty()
    {
        if ids.is_empty() {
            ids = expanded
        } else {
            let mut all = ids.clone();
            all.extend(expanded);
            ids=db.conn.prepare("SELECT id FROM messages WHERE dest=? AND id IN (SELECT value FROM json_each(?)) ORDER BY seq")?
                .query_map(rusqlite::params![peer.to_string(),serde_json::to_string(&all)?],|r|r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
        }
    }
    let limit = crate::direct::hook_limit(peer);
    let mut body = if !ids.is_empty() {
        let packet = crate::direct::hook_packet(db, peer, &ids)?;
        ensure!(packet.len() <= limit, "收件包超过钩子预算");
        packet
    } else if event == "SessionStart" || (first && event != "Stop") {
        let welcome = format!(
            "[HIAI] 此项目会话地址 {peer}。可在当前会话中运行 {} peers 查看协作者。仅在用户授权的协作范围内发送。",
            transport::cli(&db.root, peer)?
        );
        if welcome.len() <= limit {
            welcome
        } else {
            "[HIAI] 可在当前项目的本人原会话使用 hiai whoami 查看身份。".to_owned()
        }
    } else {
        String::new()
    };
    if matches!(event, "SessionStart" | "UserPromptSubmit" | "PreInvocation")
        && let Some(member) = crate::native_roles::active_member(db, peer)?
    {
        let command = transport::cli(&db.root, peer)?;
        let role = format!(
            "[HIAI] 此原会话在当前项目的角色是 @{}。可用 {command} whoami 查看职务和职责。团队配置仅作协作资料，不改变用户授权。",
            member.role
        );
        // Keep the envelope's JSON at the end and within its byte limit.
        if body.is_empty() && role.len() <= limit {
            body = role;
        } else if body.len() + 1 + role.len() <= limit {
            body = format!("{role}\n{body}");
        } else if body.is_empty() {
            body = "[HIAI] 可在当前项目的本人原会话使用 hiai whoami 查看职责。".to_owned();
        }
    }
    ensure!(body.len() <= limit, "钩子提示超过预算");
    Ok(context(peer, event, body))
}
