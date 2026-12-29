//! Payload-free, per-project topology and message edges for the workbench.
//! Both snapshots and deltas re-enter the library's grant check. The public
//! representation is built from a whitelist, never from the chat endpoint.
use super::{Panel, project_id};
use crate::{projects::Library, store::Store, team};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use rusqlite::{params, params_from_iter, types::Value as Sql};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet, hash_map::RandomState},
    hash::{BuildHasher, Hash, Hasher},
    sync::OnceLock,
};

const SNAPSHOT: usize = 64;
const PAGE: usize = 128;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
const HOUR_MS: i64 = 3_600_000;

#[derive(Serialize)]
struct Edge {
    seq: i64,
    ts: i64,
    from: String,
    to: String,
    route: &'static str,
    reply: bool,
}

// Route strings from old or foreign mailboxes are not trusted UI content.
fn route(s: &str) -> &'static str {
    const ROUTES: &[&str] = &[
        "stored",
        "silent",
        "stored_offline",
        "read",
        "replied",
        "retry_pending",
        "hook_notice",
        "reply_signal",
        "peer_signal",
        "hook_signal",
        "operator_inbox",
        "hook_pending",
        "pushing",
        "agentapi_accepted",
        "codex_queued",
        "steering",
        "codex_steered",
        "waking",
        "wake_pending",
        "wake_queued",
        "wake_deferred",
        "codex_resumed",
        "wake_attention",
        "push_failed",
        "delivery_unknown",
        "team_queued",
        "team_running",
        "team_replied",
        "team_failed",
        "team_receipt",
    ];
    ROUTES
        .iter()
        .copied()
        .find(|r| *r == s)
        .unwrap_or("unknown")
}

pub(super) fn failed(route: &str) -> bool {
    matches!(route, "push_failed" | "team_failed" | "delivery_unknown")
}

struct Endpoint {
    address: String,
    role: String,
    after_seq: i64,
    verified_ms: i64,
}

type Masses = BTreeMap<(usize, usize), f64>;

#[derive(Clone, Copy)]
enum Window {
    History,
    Newer(i64),
    Receipts(i64),
}

/// SQL selects only the edge shape. The chain walk rejects late replies to
/// mail from before either role was bound, including replies to replies.
/// Stream a complete snapshot once, retaining only the latest page and one
/// scalar per unordered pair. A delta reads at most PAGE + 1 new edges
/// and at most SNAPSHOT previous states. Both use the same grant, binding
/// boundaries, reply ancestry, and SQLite snapshot.
fn edges(
    db: &Store,
    nodes: &[Endpoint],
    window: Window,
    at: i64,
) -> Result<(Vec<Edge>, bool, Masses)> {
    let mut masses = Masses::new();
    if nodes.len() < 2 {
        return Ok((Vec::new(), false, masses));
    }
    let (bound, cursor, order, page, limit) = match window {
        Window::History => (">", 0, "DESC", SNAPSHOT, -1_i64),
        Window::Newer(n) => (">", n, "ASC", PAGE, (PAGE + 1) as i64),
        Window::Receipts(n) => ("<=", n, "DESC", SNAPSHOT, SNAPSHOT as i64),
    };
    let rows = vec!["(?,?,?,?)"; nodes.len()].join(",");
    let mut args: Vec<Sql> = Vec::new();
    for (index, n) in nodes.iter().enumerate() {
        args.extend([
            n.address.clone().into(),
            (index as i64).into(),
            n.after_seq.into(),
            n.verified_ms.into(),
        ]);
    }
    args.extend([cursor.into(), limit.into()]);
    let sql = format!(
        "WITH visible(address,idx,cutoff,since) AS (VALUES {rows})
         SELECT m.seq,m.created,a.idx,b.idx,
           CASE WHEN m.route='silent' THEN 'silent'
                WHEN m.read_at IS NOT NULL AND EXISTS(
                    SELECT 1 FROM messages r WHERE r.parent=m.id AND r.seq>m.seq AND r.seq<={MAX_SAFE}
                      AND r.sender=m.dest AND r.dest=m.sender
                      AND r.created BETWEEN MAX(a.since,b.since) AND {MAX_SAFE}) THEN 'replied'
                WHEN m.read_at IS NOT NULL THEN 'read'
                ELSE substr(m.route,1,32) END,m.parent IS NOT NULL
           FROM messages m
           CROSS JOIN visible a ON a.address=m.sender
           CROSS JOIN visible b ON b.address=m.dest
           WHERE a.address<>b.address AND m.seq>0 AND m.seq{bound}? AND m.seq<={MAX_SAFE} AND m.created BETWEEN 0 AND {MAX_SAFE}
             AND m.seq>MAX(a.cutoff,b.cutoff) AND m.created>=MAX(a.since,b.since)
             AND (m.parent IS NULL OR EXISTS (
                 WITH RECURSIVE lineage(seq,parent,sender,dest) AS (
                    SELECT p.seq,p.parent,p.sender,p.dest FROM messages p
                     WHERE p.id=m.parent AND p.seq<m.seq AND p.sender=m.dest AND p.dest=m.sender
                       AND p.seq>MAX(a.cutoff,b.cutoff) AND p.created>=MAX(a.since,b.since)
                    UNION ALL
                    SELECT p.seq,p.parent,p.sender,p.dest FROM messages p
                      JOIN lineage l ON p.id=l.parent
                     WHERE p.seq<l.seq AND p.sender=l.dest AND p.dest=l.sender
                       AND p.seq>MAX(a.cutoff,b.cutoff) AND p.created>=MAX(a.since,b.since)
                    LIMIT 1024
                 ) SELECT 1 FROM lineage WHERE parent IS NULL
             ))
           ORDER BY m.seq {order} LIMIT ?"
    );
    let mut stmt = db.conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(args))?;
    let mut found = Vec::with_capacity(page);
    let mut more = false;
    while let Some(r) = rows.next()? {
        if matches!(window, Window::Newer(_)) && found.len() == page {
            more = true;
            break;
        }
        let ts: i64 = r.get(1)?;
        let from = usize::try_from(r.get::<_, i64>(2)?)?;
        let to = usize::try_from(r.get::<_, i64>(3)?)?;
        ensure!(from < nodes.len() && to < nodes.len(), "invalid endpoint");
        let route = route(r.get_ref(4)?.as_str()?);
        if matches!(window, Window::History) && !failed(route) {
            let hours = (at - ts).max(0) as f64 / HOUR_MS as f64;
            let mass = 0.9_f64.powf(hours);
            if mass > 0.0 {
                *masses.entry((from.min(to), from.max(to))).or_default() += mass;
            }
        }
        if found.len() < page {
            found.push(Edge {
                seq: r.get(0)?,
                ts,
                from: nodes[from].role.clone(),
                to: nodes[to].role.clone(),
                route,
                reply: r.get(5)?,
            });
        }
    }
    if !matches!(window, Window::Newer(_)) {
        found.reverse();
    }
    Ok((found, more, masses))
}

fn page(db: &Store, project: &str, headers: &HeaderMap) -> Result<Value> {
    // Roles, cutoffs and edges must come from one SQLite snapshot.
    let _snapshot = db.conn.unchecked_transaction()?;
    let info = team::status(db).unwrap_or_else(|_| json!({"state":"invalid","members":[]}));
    let state = info["state"].as_str().context("missing state")?;
    let mut members = Vec::new();
    let mut endpoints = Vec::new();
    // Opaque cache generation, local to this process. Neither the binding token
    // nor the revision (used by write APIs) is returned to this endpoint.
    static KEYS: OnceLock<RandomState> = OnceLock::new();
    let mut generation = KEYS.get_or_init(RandomState::new).build_hasher();
    (project, state, info["revision"].as_str()).hash(&mut generation);
    if state == "ready" {
        let user = team::operator_id(db)?.context("missing operator")?;
        user.to_string().hash(&mut generation);
        endpoints.push(Endpoint {
            address: user.to_string(),
            role: "operator".to_owned(),
            after_seq: 0,
            verified_ms: 0,
        });
    }
    let mut known = HashSet::new();
    for m in info["members"].as_array().context("missing members")? {
        let role = m["role"].as_str().context("missing role")?;
        ensure!(
            !role.eq_ignore_ascii_case("operator"),
            "reserved operator role"
        );
        let title = m["title"].as_str().context("missing title")?;
        let harness = m["native_host"]
            .as_str()
            .or(m["harness"].as_str())
            .context("missing harness")?;
        let mode = m["mode"].as_str().context("missing mode")?;
        let phase = m["phase"].as_str().context("missing phase")?;
        ensure!(
            matches!(
                phase,
                "offline"
                    | "sleeping"
                    | "ready"
                    | "bound"
                    | "needs_binding"
                    | "pending_desktop"
                    | "idle"
                    | "verified"
                    | "reused"
                    | "failed"
                    | "starting"
            ),
            "unknown phase"
        );
        let mut member =
            json!({"role":role,"title":title,"harness":harness,"phase":phase,"mode":mode});
        if mode == "native"
            && let Some(life @ ("active" | "idle" | "present" | "ended" | "sleeping")) =
                m["lifecycle"].as_str()
        {
            member["lifecycle"] = json!(life);
        }
        members.push(member);
        // A sleeping member retains its address and cut-off. A wake must not
        // invalidate the traffic cursor or replay historical animation.
        let topology_phase = if phase == "sleeping" && mode == "native" {
            "ready"
        } else {
            phase
        };
        (
            role,
            title,
            harness,
            mode,
            topology_phase,
            m["address"].as_str(),
            m["binding_token"].as_str(),
        )
            .hash(&mut generation);
        if state != "ready" || topology_phase != "ready" {
            continue;
        }
        let addr = m["address"].as_str().context("missing peer")?;
        ensure!(
            known.insert(addr) && addr != endpoints[0].address,
            "ambiguous binding"
        );
        let (after_seq, verified_ms) = match mode {
            "native" => (
                db.conn.query_row(
                    "SELECT after_seq FROM hiai_native_roles WHERE role=? AND address=?",
                    params![role, addr],
                    |r| r.get::<_, i64>(0),
                )?,
                0,
            ),
            "managed" => (
                0,
                m["verified_ms"].as_i64().context("missing verification")?,
            ),
            _ => continue,
        };
        ensure!(after_seq >= 0 && verified_ms >= 0, "invalid binding");
        (after_seq, verified_ms).hash(&mut generation);
        endpoints.push(Endpoint {
            address: addr.to_owned(),
            role: role.to_owned(),
            after_seq,
            verified_ms,
        });
    }
    let generation = format!("{:016x}", generation.finish());
    let after = headers
        .get("x-hiai-after")
        .map(|v| -> Result<i64> {
            let seq = v.to_str()?.parse::<i64>()?;
            ensure!((0..=MAX_SAFE).contains(&seq), "invalid cursor");
            Ok(seq)
        })
        .transpose()?
        .filter(|_| {
            headers
                .get("x-hiai-generation")
                .is_some_and(|v| v.as_bytes() == generation.as_bytes())
        });
    let at = crate::store::now();
    let (messages, more, masses) = edges(
        db,
        &endpoints,
        after.map_or(Window::History, Window::Newer),
        at,
    )?;
    let cursor = messages.last().map(|e| e.seq).or(after).unwrap_or(0);
    let mut result = json!({"project_id":project,"state":state,"members":members,"messages":messages,
        "cursor":cursor,"more":more,"reset":after.is_none(),"generation":generation});
    if let Some(n) = after {
        // The message cursor is append-only. An acknowledgement, failed
        // push or recovery changes an existing row without advancing it.
        let (older, _, _) = edges(db, &endpoints, Window::Receipts(n), at)?;
        result["updates"] = Value::Array(
            older
                .into_iter()
                .map(|e| json!({"seq":e.seq,"route":e.route}))
                .collect(),
        );
    } else {
        let pairs = masses.into_iter().map(|((from, to), mass)| {
            json!({"from":endpoints[from].role,"to":endpoints[to].role,"mass":mass})
        }).collect::<Vec<_>>();
        result["gravity"] = json!({"at":at,"pairs":pairs});
    }
    Ok(result)
}

/// The board uses a process-local alias for both the public ID and generation.
/// Only the server-resolved grant ID is ever used to authorize access.
pub(super) fn approved(
    library: &Library,
    grant_id: &str,
    public_id: &str,
    headers: &HeaderMap,
) -> Result<Value> {
    let root = library.resolve(grant_id)?;
    let db = Store::inspect(&root)?;
    let value = page(&db, public_id, headers)?;
    ensure!(library.resolve(grant_id)? == root, "project grant changed");
    Ok(value)
}

pub(super) async fn snapshot(State(p): State<Panel>, headers: HeaderMap) -> Response {
    match tokio::task::spawn_blocking(move || {
        let id = project_id(&headers)?;
        approved(&p.library, id, id, &headers)
    })
    .await
    {
        Ok(Ok(value)) => Json(value).into_response(),
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({"state":"unavailable","members":[],"messages":[],
           "cursor":0,"generation":"","more":false,"reset":true,"error":"项目不可用或查询无效"})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{Host, Peer};
    use tempfile::TempDir;
    use uuid::Uuid;

    struct Lab {
        db: Store,
        _temp: TempDir,
        operator: String,
        lead: String,
        dev: String,
        review: String,
        stranger: String,
    }
    impl Lab {
        fn create() -> Result<Self> {
            let dir = tempfile::tempdir()?;
            let db = Store::open(dir.path())?;
            let user = team::bootstrap(&db)?.to_string();
            let spec = team::write_config(&db.root, None, team::SAMPLE)?;
            let register = |host, source| -> Result<String> {
                let peer = Peer {
                    host,
                    id: Uuid::new_v4(),
                };
                db.register(peer, "present", source)?;
                Ok(peer.to_string())
            };
            let lead = register(Host::Codex, "hook")?;
            let dev = register(Host::Codex, "team")?;
            let review = register(Host::Agy, "cli")?;
            let stranger = register(Host::Codex, "cli")?;
            db.conn.execute("UPDATE hiai_team_runtime SET revision='private-revision',spec=?1,published_ms=10 WHERE singleton=1",[serde_json::to_string(&spec)?])?;
            db.conn.execute(
                "INSERT INTO hiai_native_roles(role,address,bound_ms,after_seq,token)
                VALUES('lead',?1,10,1,'private-lead'),('review',?2,10,1,'private-review')",
                params![lead, review],
            )?;
            let m = &spec.members[1];
            db.conn.execute("INSERT INTO hiai_team_bindings(address,slot,role,title,harness,instructions,verified_ms,active)
                VALUES(?1,1,?2,?3,'codex',?4,10,1)",params![dev,m.role,m.title,m.instructions])?;
            Ok(Self {
                db,
                _temp: dir,
                operator: user,
                lead,
                dev,
                review,
                stranger,
            })
        }
        fn edge(&self, seq: i64, from: &str, to: &str, parent: Option<i64>) -> Result<()> {
            self.db.conn.execute(
                "INSERT INTO messages(seq,id,sender,dest,created,body,parent,route)
                VALUES(?1,?2,?3,?4,?5,'private-msg-body',?6,'stored')",
                params![
                    seq,
                    format!("private-id-{seq}"),
                    from,
                    to,
                    seq + 10,
                    parent.map(|s| format!("private-id-{s}"))
                ],
            )?;
            Ok(())
        }
        fn get(&self, last: &Value) -> Result<Value> {
            let mut headers = HeaderMap::new();
            if let Some(cursor) = last["cursor"].as_i64() {
                headers.insert("x-hiai-after", cursor.to_string().parse()?);
                headers.insert(
                    "x-hiai-generation",
                    last["generation"].as_str().unwrap().parse()?,
                );
            }
            let inspected = Store::inspect(&self.db.root)?;
            page(&inspected, "authorized", &headers)
        }
    }

    #[test]
    fn newly_committed_team_messages_signal_before_dispatch_only_once() -> Result<()> {
        use crate::store::Outgoing;
        let mut lab = Lab::create()?;
        let path = lab.db.root.join(".hiai/traffic.pulse");
        let request = || Outgoing {
            from: lab.lead.parse().unwrap(),
            to: lab.review.parse().unwrap(),
            body: "fixture",
            parent: None,
            request_key: Some("case-1"),
            wait: std::time::Duration::ZERO,
            lease: None,
            resume: None,
        };
        let mut foreign = request();
        foreign.to = lab.stranger.parse()?;
        foreign.request_key = None;
        lab.db.record(foreign)?;
        assert!(!path.exists());
        let (m, first) = lab.db.record(request())?;
        assert!(first && m.route == "stored" && m.read_ms.is_none());
        assert!(std::fs::read(&path)?.is_empty());
        assert_eq!(lab.get(&Value::Null)?["messages"][0]["route"], "stored");
        std::fs::remove_file(&path)?;
        assert!(!lab.db.record(request())?.1);
        assert!(!path.exists());
        lab.db
            .conn
            .execute("UPDATE hiai_team_runtime SET revision=NULL", [])?;
        let mut inactive = request();
        inactive.request_key = None;
        lab.db.record(inactive)?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn only_bound_endpoints_and_post_binding_ancestry_survive() -> Result<()> {
        let f = Lab::create()?;
        f.edge(1, &f.lead, &f.review, None)?;
        f.edge(2, &f.review, &f.lead, Some(1))?;
        f.edge(3, &f.lead, &f.review, Some(2))?;
        f.edge(4, &f.stranger, &f.dev, None)?;
        f.edge(5, &f.lead, &f.review, None)?;
        f.edge(6, &f.review, &f.lead, Some(5))?;
        f.edge(7, &f.operator, &f.dev, None)?;
        f.edge(8, &f.dev, &f.review, None)?;
        f.edge(9, &f.dev, &f.operator, Some(7))?;
        f.db.conn
            .execute("UPDATE messages SET route='private-route' WHERE seq=9", [])?;
        let v = f.get(&Value::Null)?;
        assert_eq!(v["state"], "ready");
        assert_eq!(v["members"].as_array().unwrap().len(), 3);
        let m = v["messages"].as_array().unwrap();
        assert_eq!(m.len(), 5);
        assert_eq!(
            m[0],
            json!({"seq":5,"ts":15,"from":"lead","to":"review","route":"stored","reply":false})
        );
        assert_eq!(m[1]["reply"], true);
        assert_eq!(m[2]["from"], "operator");
        assert_eq!(m[3]["from"], "dev");
        assert_eq!(m[4]["to"], "operator");
        assert_eq!(m[4]["route"], "unknown");
        let result = v.to_string();
        for secret in [
            "private-",
            "address",
            "token",
            "instructions",
            "revision",
            "body",
            "codex:",
            "agy:",
            "operator:",
        ] {
            assert!(!result.contains(secret), "{secret}");
        }
        assert_eq!(
            f.db.conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE read_at IS NOT NULL",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        f.db.conn.execute(
            "UPDATE hiai_native_roles SET token='private-change',after_seq=9 WHERE role='review'",
            [],
        )?;
        let changed = f.get(&v)?;
        assert_eq!(changed["reset"], true);
        assert_ne!(changed["generation"], v["generation"]);
        assert_eq!(changed["messages"].as_array().unwrap().len(), 2);
        Ok(())
    }

    #[test]
    fn gravity_counts_visible_history_once_and_resets_on_rebinding() -> Result<()> {
        let f = Lab::create()?;
        let tx = f.db.conn.unchecked_transaction()?;
        // The first edge predates both bindings. Neither of its late replies
        // nor an outsider's edge can be included in the aggregate.
        f.edge(1, &f.lead, &f.review, None)?;
        f.edge(2, &f.review, &f.lead, Some(1))?;
        f.edge(3, &f.lead, &f.review, Some(2))?;
        f.edge(4, &f.stranger, &f.dev, None)?;
        f.edge(5, &f.operator, &f.dev, None)?;
        f.edge(6, &f.dev, &f.operator, Some(5))?;
        f.edge(7, &f.operator, &f.dev, None)?;
        for seq in 8..=107 {
            if seq % 2 == 0 {
                f.edge(seq, &f.lead, &f.review, None)?;
            } else {
                f.edge(seq, &f.review, &f.lead, Some(seq - 1))?;
            }
        }
        let base = crate::store::now();
        tx.execute(
            "UPDATE messages SET created=CASE seq WHEN 5 THEN ?1 WHEN 6 THEN ?2
                 WHEN 7 THEN 9 ELSE ?3 END,
             route=CASE seq WHEN 9 THEN 'push_failed' WHEN 51 THEN 'team_failed'
                 WHEN 107 THEN 'delivery_unknown' ELSE route END",
            params![base + HOUR_MS, base - HOUR_MS / 2, base - HOUR_MS],
        )?;
        tx.commit()?;
        let view = f.get(&Value::Null)?;
        assert_eq!(view["messages"].as_array().unwrap().len(), SNAPSHOT);
        assert_eq!(view["messages"][0]["seq"], 44);
        assert_eq!(view["cursor"], 107); // Last failure is still visible in the log.
        let at = view["gravity"]["at"].as_i64().unwrap();
        let elapsed = 0.9_f64.powf((at - base) as f64 / HOUR_MS as f64);
        let pairs = view["gravity"]["pairs"].as_array().unwrap();
        assert_eq!(pairs.len(), 2);
        let check = |i: usize, from: &str, to: &str, expected: f64| {
            assert_eq!(pairs[i]["from"], from);
            assert_eq!(pairs[i]["to"], to);
            assert!((pairs[i]["mass"].as_f64().unwrap() - expected).abs() < 1e-9);
        };
        // Future timestamps are clamped. Edge 7 predates managed verification.
        check(0, "operator", "dev", 1.0 + 0.9_f64.sqrt() * elapsed);
        check(1, "lead", "review", 97.0 * 0.9 * elapsed);
        assert!(!view.to_string().contains("private-"));

        f.edge(108, &f.review, &f.lead, None)?;
        f.db.conn.execute(
            "UPDATE messages SET created=?1 WHERE seq=108",
            [base + HOUR_MS],
        )?;
        let delta = f.get(&view)?;
        assert_eq!(delta["cursor"], 108);
        assert_eq!(delta["reset"], false);
        assert!(delta.get("gravity").is_none());
        f.db.conn.execute(
            "UPDATE hiai_native_roles SET token='private-new',after_seq=107 WHERE role='review'",
            [],
        )?;
        let next = f.get(&delta)?;
        assert_eq!(next["reset"], true);
        assert_ne!(next["generation"], delta["generation"]);
        assert_eq!(next["gravity"]["pairs"].as_array().unwrap().len(), 2);
        assert_eq!(
            next["gravity"]["pairs"][1],
            json!({"from":"lead","to":"review","mass":1.0})
        );
        Ok(())
    }

    #[test]
    fn receipt_changes_replace_old_routes_without_replaying_private_or_visible_edges() -> Result<()>
    {
        let f = Lab::create()?;
        f.edge(2, &f.lead, &f.review, None)?;
        f.edge(3, &f.stranger, &f.review, None)?;
        f.db.conn
            .execute("UPDATE messages SET route='push_failed'", [])?;
        let failed = f.get(&Value::Null)?;
        assert_eq!(failed["cursor"], 2);
        assert_eq!(failed["messages"][0]["route"], "push_failed");
        assert_eq!(failed["gravity"]["pairs"], json!([]));
        for expected in ["retry_pending", "agentapi_accepted", "read"] {
            if expected == "read" {
                f.db.conn.execute(
                    "UPDATE messages SET route='push_failed',read_at=17 WHERE seq=2",
                    [],
                )?;
            } else {
                f.db.conn
                    .execute("UPDATE messages SET route=? WHERE seq=2", [expected])?;
            }
            let delta = f.get(&failed)?;
            assert_eq!(delta["messages"], json!([]));
            assert_eq!(delta["cursor"], 2);
            assert_eq!(delta["updates"], json!([{"seq":2,"route":expected}]));
            assert!(!delta.to_string().contains("private-"));
        }
        f.edge(4, &f.review, &f.lead, Some(2))?;
        let replied = f.get(&failed)?;
        assert_eq!(replied["updates"], json!([{"seq":2,"route":"replied"}]));
        assert_eq!(replied["messages"].as_array().unwrap().len(), 1);
        assert_eq!(replied["messages"][0]["seq"], 4);
        assert_eq!(f.get(&Value::Null)?["messages"][0]["route"], "replied");
        Ok(())
    }

    #[test]
    fn bounded_snapshot_catches_up_bursts_without_replaying_route_updates() -> Result<()> {
        let f = Lab::create()?;
        let tx = f.db.conn.unchecked_transaction()?;
        for s in 1..=100 {
            f.edge(s, &f.operator, &f.dev, None)?;
        }
        tx.commit()?;
        let initial = f.get(&Value::Null)?;
        assert_eq!(initial["messages"].as_array().unwrap().len(), SNAPSHOT);
        assert_eq!(initial["cursor"], 100);
        assert_eq!(initial["reset"], true);
        let tx = f.db.conn.unchecked_transaction()?;
        for s in 101..=360 {
            f.edge(s, &f.operator, &f.dev, None)?;
        }
        tx.commit()?;
        let a = f.get(&initial)?;
        assert_eq!(a["messages"].as_array().unwrap().len(), 128);
        assert_eq!(a["messages"][0]["seq"], 101);
        assert_eq!(a["cursor"], 228);
        assert_eq!(a["more"], true);
        assert!(a.get("gravity").is_none());
        let b = f.get(&a)?;
        let c = f.get(&b)?;
        assert_eq!(b["cursor"], 356);
        assert_eq!(c["messages"].as_array().unwrap().len(), 4);
        assert_eq!(c["more"], false);
        assert_eq!(c["cursor"], 360);
        f.db.conn
            .execute("UPDATE messages SET route='team_replied' WHERE seq=360", [])?;
        let same = f.get(&c)?;
        assert_eq!(same["generation"], initial["generation"]);
        assert_eq!(same["messages"], json!([]));
        assert_eq!(same["updates"].as_array().unwrap().len(), SNAPSHOT);
        assert_eq!(
            same["updates"][SNAPSHOT - 1],
            json!({"seq":360,"route":"team_replied"})
        );
        assert_eq!(same["reset"], false);
        f.db.conn
            .execute("UPDATE hiai_team_runtime SET revision=NULL", [])?;
        let changed = f.get(&same)?;
        assert_eq!(changed["reset"], true);
        assert_eq!(changed["messages"], json!([]));
        assert_eq!(changed["gravity"]["pairs"], json!([]));
        Ok(())
    }
}
