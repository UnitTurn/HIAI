//! Only counters and stable issue codes cross project boundaries. No prompt,
//! message body, reply text, command output, session ID or error text is read
//! from the message and job tables for health checks.
use super::{
    HOUR, Ports,
    live::{self, Live},
};
use crate::{
    delivery::status::route_list as health_list, global::Profile, identity::Host,
    projects::Library, store::Store, team,
};
use anyhow::{Result, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub(super) enum Code {
    Registry,
    Project,
    Team,
    CodexHooks,
    AgyHooks,
    Offline,
    Delivery,
    Backlog,
    Blocker,
    Stuck,
    Duplicate,
    Workbench,
    Board,
    Wallpaper,
}

impl Code {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Registry => "项目登记不可用",
            Self::Project => "项目收件箱或授权异常",
            Self::Team => "团队配置或握手异常",
            Self::CodexHooks => "Codex 钩子异常",
            Self::AgyHooks => "AGY 钩子异常",
            Self::Offline => "原会话离线",
            Self::Delivery => "未解决的投递异常",
            Self::Backlog => "普通消息积压超过一小时",
            Self::Blocker => "当前任务存在未答复的正式阻塞",
            Self::Stuck => "投递任务长时间未结束",
            Self::Duplicate => "幂等键或回复关系重复",
            Self::Workbench => "工作台无响应",
            Self::Board => "配套看板无响应",
            Self::Wallpaper => "独立看板无响应",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub(super) struct Issue {
    pub project: Option<String>,
    pub code: Code,
    pub count: u64,
    /// Detect a new failed item even when another one cleared in the same hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_seq: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub checked_ms: i64,
    pub projects: usize,
    pub teams: usize,
    pub ready: usize,
    pub sleeping: usize,
    pub offline: usize,
    pub unread: u64,
    pub silent_unread: u64,
    pub services: BTreeMap<String, bool>,
    pub issues: Vec<Issue>,
    // The v1 state envelope denies extra keys, but its snapshot is extensible.
    // Keep the actual hourly findings and checked_ms intact between runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<Live>,
    // The v1 snapshot is extensible. The ledger is never serialized into
    // the public status: callers only get the separate safe projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) escalation: Option<super::escalation::Book>,
    #[serde(skip)]
    pub(super) evidence: BTreeMap<(String, Code), Vec<(i64, u8)>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) diagnostics: Vec<serde_json::Value>,
    #[serde(default)]
    pub(super) completed_task_notices: usize,
    #[serde(skip)]
    pub(super) unobserved: Vec<String>,
    #[serde(skip)]
    pub(super) registered: Option<BTreeSet<String>>,
    #[serde(skip)]
    pub(super) revoked: BTreeSet<String>,
    #[serde(skip)]
    pub(super) unverified_blockers: Vec<String>,
    #[serde(skip)]
    pub(super) verified_sources: std::collections::BTreeSet<String>,
    #[serde(skip)]
    pub(super) registry_failed: bool,
}

impl Snapshot {
    // An omitted project has no negative observations. Distinguish an
    // absent grant from an unreadable one before advancing the ledger or
    // replacing the ops baseline. A manual check has no prior state.
    pub(super) fn retain_unobserved(
        &mut self,
        profile: &Profile,
        previous: &[Issue],
        book: Option<&super::escalation::Book>,
    ) {
        if let Some(registered) = &self.registered {
            let ids = book
                .into_iter()
                .flat_map(|b| b.projects())
                .chain(previous.iter().filter_map(|i| i.project.as_deref()))
                .filter(|id| !registered.contains(*id))
                .collect::<BTreeSet<_>>();
            for id in ids {
                if uuid::Uuid::parse_str(id).is_ok_and(|u| !u.is_nil() && u.to_string() == id)
                    && profile
                        .grants()
                        .join(format!("{id}.json"))
                        .try_exists()
                        .ok()
                        == Some(false)
                {
                    self.revoked.insert(id.to_owned());
                } else {
                    self.unobserved.push(id.to_owned());
                }
            }
        }
        for issue in previous {
            let Some(id) = &issue.project else { continue };
            if !self.registry_failed && !self.unobserved.contains(id) {
                continue;
            }
            let same = |i: &Issue| i.project == issue.project && i.code == issue.code;
            if matches!(issue.code, Code::Delivery | Code::Blocker)
                && let Some(live) = &mut self.live
                && !live.issues.iter().any(same)
            {
                live.issues.push(issue.clone());
            }
            if !self.issues.iter().any(same) {
                self.issues.push(issue.clone());
            }
        }
        if let Some(live) = &mut self.live {
            live.issues
                .sort_by(|a, b| (&a.project, a.code).cmp(&(&b.project, b.code)));
        }
    }

    pub(super) fn deliveries(&self) -> &[Issue] {
        self.live
            .as_ref()
            .map_or(self.issues.as_slice(), |v| v.issues.as_slice())
    }

    pub(super) fn issue(&mut self, project: Option<&str>, code: Code, count: u64) {
        if count > 0 {
            self.issues.push(Issue {
                project: project.map(str::to_owned),
                code,
                count,
                latest_seq: None,
            });
        }
    }

    pub(super) fn baseline(&self) -> Vec<Issue> {
        let mut issues = self.issues.clone();
        if let Some(live) = &self.live {
            issues.retain(|i| !matches!(i.code, Code::Delivery | Code::Blocker));
            issues.extend(live.issues.iter().cloned());
        }
        issues
    }

    pub(super) fn new_issues(current: &[Issue], previous: &[Issue]) -> Vec<Issue> {
        current
            .iter()
            .filter(|i| {
                !previous.iter().any(|p| {
                    i.project == p.project
                        && i.code == p.code
                        && i.count <= p.count
                        && (p.latest_seq.is_none() || i.latest_seq <= p.latest_seq)
                })
            })
            .cloned()
            .collect()
    }

    fn service(&mut self, name: &str, port: u16, code: Code, marker: &str) {
        let ok = http(port, marker);
        self.services.insert(name.to_owned(), ok);
        if !ok {
            self.issue(None, code, 1)
        }
    }
}

// Probe only HIAI's own loopback document. No credentials, redirects, DNS,
// proxy, cross-host discovery or browser actions.
pub(super) fn http(port: u16, marker: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let Ok(mut s) = TcpStream::connect_timeout(&addr.into(), Duration::from_secs(1)) else {
        return false;
    };
    let timeout = Some(Duration::from_secs(1));
    if s.set_write_timeout(timeout).is_err()
        || s.set_read_timeout(timeout).is_err()
        || write!(
            s,
            "GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        )
        .is_err()
    {
        return false;
    }
    let mut bytes = Vec::new();
    let mut buf = [0u8; 8192];
    while bytes.len() < 128 * 1024 && Instant::now() < deadline {
        let Ok(n) = s.read(&mut buf) else {
            return false;
        };
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        if !bytes.starts_with(b"HTTP/1.1 200 ") && bytes.len() >= 13 {
            return false;
        }
        if let Some(body) = bytes.windows(4).position(|x| x == b"\r\n\r\n")
            && bytes[body + 4..]
                .windows(marker.len())
                .any(|x| x == marker.as_bytes())
        {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct Project {
    ready: usize,
    sleeping: usize,
    offline: usize,
    unread: u64,
    quiet: u64,
    issues: Vec<(Code, u64, Option<i64>)>,
    team: bool,
    diagnostic: Option<serde_json::Value>,
    completed_task_notices: usize,
    evidence: BTreeMap<Code, Vec<(i64, u8)>>,
}

// A transport receipt is not a read. Suppress only the actionable-backlog
// component, never the unread counters or an uncertain/failed delivery.
// A local hook signal is not proof of host delivery. Establish the original
// seat at the notice revision AND a later terminal
// business event. Missing legacy evidence falls back to ordinary monitoring.
fn completed_notices(db: &Store, profile: &Profile, from: i64, until: i64) -> Result<String> {
    let empty = || "[]".to_owned();
    if from > until
        || !db.conn.query_row(
            "SELECT count(*)=7 FROM sqlite_schema WHERE type='table' AND name IN
        ('hiai_task_notices','hiai_tasks','hiai_task_events','hiai_coord_log',
         'hiai_native_roles','hiai_message_kinds','hiai_team_runtime')",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(empty());
    }
    let Some(grant) = profile.registered_id(&db.root) else {
        return Ok(empty());
    };
    Ok(db.conn.query_row(
        "SELECT json_group_array(m.seq)
         FROM messages m
         JOIN hiai_task_notices n ON n.message_id=m.id AND n.dest=m.dest
         JOIN hiai_tasks t ON t.grant_id=n.grant_id AND t.id=n.task_id
         JOIN hiai_message_kinds k ON k.message_id=m.id AND k.recipient_role=n.role
         JOIN hiai_native_roles p ON p.role=n.role AND p.address=m.dest AND p.token=n.binding
         JOIN hiai_team_runtime r ON r.singleton=1 AND r.operator=m.sender
         WHERE m.read_at IS NULL AND m.notice_at>0 AND m.parent IS NULL
           AND m.created BETWEEN ?1 AND ?2
           AND (m.route IN (SELECT value FROM json_each(?3)) OR m.route='hook_signal')
           AND n.grant_id=?4 AND n.phase='done' AND n.version>0
           AND m.request_key='hiai-task-'||m.id AND k.kind='task' AND k.silent=0 AND m.seq>p.after_seq
           AND json_extract(t.data,'$.id')=t.id AND json_extract(t.data,'$.root')=t.root_id
           AND json_extract(t.data,'$.version')>=n.version
           AND json_extract(t.data,'$.state') IN ('done','cancelled')
           AND EXISTS (
             SELECT 1 FROM hiai_coord_log l JOIN json_each(l.doc) a
             WHERE l.grant_id=n.grant_id AND l.family='task' AND l.item=t.id
               AND l.task_id=t.id AND l.revision=n.version
               AND json_extract(a.value,'$.role')=n.role
               AND json_extract(a.value,'$.address')=n.dest
               AND json_extract(a.value,'$.binding')=n.binding
           ) AND EXISTS (
             SELECT 1 FROM hiai_task_events e JOIN hiai_coord_log end_event
               ON end_event.grant_id=e.grant_id AND end_event.family='task' AND end_event.item=e.task_id
              AND end_event.task_id=e.task_id AND end_event.revision=json_extract(t.data,'$.version')
              AND end_event.actor=e.actor AND end_event.kind='task.'||e.kind AND end_event.at_ms=e.at_ms
             WHERE e.grant_id=t.grant_id AND e.root_id=t.root_id AND e.task_id=t.id
               AND e.kind=CASE json_extract(t.data,'$.state') WHEN 'done' THEN 'approve' ELSE 'cancel' END
           )",
        params![from,until,health_list("host"),grant],|r|r.get(0)
    )?)
}

fn project(
    db: &Store,
    profile: &Profile,
    from: i64,
    at: i64,
    live: bool,
    verifying: bool,
) -> Result<Project> {
    let mut issues = Vec::new();
    let info = team::status(db);
    let (mut ready, mut sleeping, mut offline, mut is_team) = (0, 0, 0, false);
    match info {
        Ok(data) if data["state"] == "ready" => {
            is_team = true;
            let mut codex = false;
            let mut agy = false;
            for member in data["members"].as_array().into_iter().flatten() {
                match member["phase"].as_str() {
                    Some("ready") => ready += 1,
                    Some("sleeping") => sleeping += 1,
                    Some("offline") => offline += 1,
                    _ => {}
                }
                if member["mode"] == "native" {
                    codex |= member["native_host"] == "codex";
                    agy |= member["native_host"] == "agy" || member["native_host"] == "agy-cli";
                }
            }
            if codex && !profile.hooks_ok(&db.root, Host::Codex) {
                issues.push((Code::CodexHooks, 1, None));
            }
            if agy && !profile.hooks_ok(&db.root, Host::Agy) {
                issues.push((Code::AgyHooks, 1, None));
            }
            if offline > 0 {
                issues.push((Code::Offline, offline as u64, None));
            }
        }
        Ok(d)
            if matches!(
                d["state"].as_str(),
                Some("draft" | "stopped" | "empty" | "starting")
            ) => {}
        _ => issues.push((Code::Team, 1, None)),
    }
    // Existing unread history is counted for the local status display.
    // Alert only for new, unresolved actionable mail. Never feed back a
    // monitor delivery failure into a second alert to the same recipient.
    let (unread, quiet): (i64, i64) = db.conn.query_row(
        "SELECT count(*) FILTER(WHERE route<>'silent'),count(*) FILTER(WHERE route='silent')
         FROM messages WHERE read_at IS NULL",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let closed = match completed_notices(db, profile, from, at - HOUR) {
        Ok(ids) => ids,
        Err(e) if verifying => return Err(e),
        Err(_) => "[]".into(),
    };
    let mut incidents = db.conn.prepare(
        "WITH open AS (
           SELECT seq,route,created,CASE
             WHEN NOT ?6 AND (route IN (SELECT value FROM json_each(?8))
               OR (route IN (SELECT value FROM json_each(?9)) AND created<=?7)) THEN 1
             WHEN created<=?2 AND route IN (SELECT value FROM json_each(?10))
               AND seq NOT IN (SELECT value FROM json_each(?13)) THEN 2
             WHEN (route IN (SELECT value FROM json_each(?11)) AND created<=?3)
               OR (route IN (SELECT value FROM json_each(?12)) AND created<=?4) THEN 3
             END incident
           FROM messages WHERE read_at IS NULL AND created BETWEEN ?1 AND ?5
             AND NOT (sender GLOB 'operator:*' AND coalesce(request_key,'') GLOB 'hiai-health-*')
         ) SELECT incident,count(*),max(seq),
            json_group_array(json_array(seq,CASE
               WHEN route IN ('push_failed','team_failed') AND ?5-created>=?14 THEN 1
               WHEN route='delivery_unknown' AND ?5-created>=?14 THEN 2 ELSE 0 END) ORDER BY seq)
            FROM open WHERE incident IS NOT NULL GROUP BY incident",
    )?;
    let rows = incidents.query_map(
        params![
            from,
            at - HOUR,
            at - 2 * HOUR,
            at - 600_000,
            at,
            live,
            at - live::RETRY_MS,
            health_list("incident"),
            health_list("retry"),
            health_list("backlog"),
            health_list("managed"),
            health_list("inflight"),
            closed,
            live::FAILURE_MS
        ],
        |r| {
            let code = match r.get::<_, i64>(0)? {
                1 => Code::Delivery,
                2 => Code::Backlog,
                _ => Code::Stuck,
            };
            Ok((
                (
                    code,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, Option<i64>>(2)?,
                ),
                r.get::<_, String>(3)?,
            ))
        },
    )?;
    let mut evidence = BTreeMap::new();
    for row in rows {
        let (issue, raw) = row?;
        evidence.insert(issue.0, serde_json::from_str::<Vec<(i64, u8)>>(&raw)?);
        issues.push(issue);
    }
    let duplicate:i64=db.conn.query_row(
        "SELECT (SELECT COUNT(*) FROM (SELECT 1 FROM messages WHERE created>=?1 AND request_key IS NOT NULL
           GROUP BY sender,request_key HAVING COUNT(*)>1)) +
         (SELECT COUNT(*) FROM (SELECT 1 FROM messages WHERE created>=?1 AND parent IS NOT NULL
           GROUP BY parent HAVING COUNT(*)>1))",[from],|r|r.get(0))?;
    if duplicate > 0 {
        issues.push((Code::Duplicate, duplicate as u64, None));
    }
    Ok(Project {
        ready,
        sleeping,
        offline,
        unread: unread as u64,
        quiet: quiet as u64,
        issues,
        team: is_team,
        diagnostic: None,
        completed_task_notices: serde_json::from_str::<Vec<i64>>(&closed)?.len(),
        evidence,
    })
}

#[derive(Clone, Copy)]
pub(super) enum Mode<'a> {
    Standard,
    Hourly(Option<&'a Snapshot>),
    Activity(Option<&'a Snapshot>),
    // Re-evaluate only the source projects in a saved ticket. This report
    // must never replace the last hourly sample or produce ordinary alerts.
    Verify(&'a Snapshot, &'a std::collections::BTreeSet<String>),
}

pub(super) fn collect(
    profile: &Profile,
    from: i64,
    at: i64,
    services: Option<Ports>,
    wallpaper: Option<u16>,
    mode: Mode<'_>,
) -> Result<Snapshot> {
    let library = Library::new(None)?;
    let previous = match mode {
        Mode::Standard => None,
        Mode::Verify(old, _) => Some(old.deliveries()),
        Mode::Hourly(old) | Mode::Activity(old) => {
            Some(old.map(Snapshot::deliveries).unwrap_or_default())
        }
    };
    let book = match mode {
        Mode::Standard => None,
        Mode::Verify(old, _) => old.escalation.as_ref(),
        Mode::Hourly(old) | Mode::Activity(old) => old.and_then(|s| s.escalation.as_ref()),
    };
    let mut summary = Snapshot {
        checked_ms: at,
        live: previous.map(|_| Live {
            changed_ms: at,
            ..Live::default()
        }),
        ..Default::default()
    };
    if let Some(ports) = services {
        summary.service("workbench", ports.ui, Code::Workbench, "id=\"version\"");
        summary.service("board", ports.board, Code::Board, "id=\"boardCanvas\"");
    }
    if let Some(port) = wallpaper {
        if profile.has_board(port) {
            summary.service("wallpaper", port, Code::Wallpaper, "id=\"boardCanvas\"");
        } else {
            summary.services.insert("wallpaper".into(), false);
            summary.issue(None, Code::Wallpaper, 1)
        }
    }
    let Ok((entries, bad)) = profile.registrations() else {
        summary.registry_failed = true;
        summary.issue(None, Code::Registry, 1);
        if let (Some(live), Some(old)) = (&mut summary.live, previous) {
            live.issues.extend(
                old.iter()
                    .filter(|i| matches!(i.code, Code::Delivery | Code::Blocker))
                    .cloned(),
            );
        }
        return Ok(summary);
    };
    summary.issue(None, Code::Registry, bad as u64);
    summary.projects = entries.len();
    summary.registered = Some(entries.iter().map(|g| g.id.clone()).collect());
    for entry in entries {
        let id = &entry.id;
        if let Mode::Verify(_, selected) = mode
            && !selected.contains(id)
        {
            continue;
        }
        let prior_blocker = previous.and_then(|old| {
            old.iter()
                .find(|i| i.code == Code::Blocker && i.project.as_ref() == Some(id))
        });
        let prior = previous.and_then(|old| {
            old.iter()
                .find(|i| i.code == Code::Delivery && i.project.as_ref() == Some(id))
        });
        let read = || -> Result<_> {
            let root = library.resolve(id)?;
            let db = Store::inspect(&root)?;
            db.conn.busy_timeout(Duration::from_millis(800))?;
            let tx = db.conn.unchecked_transaction()?;
            let mut view = if matches!(mode, Mode::Activity(_)) {
                Project::default()
            } else {
                project(
                    &db,
                    profile,
                    from,
                    at,
                    previous.is_some(),
                    matches!(mode, Mode::Verify(..)),
                )?
            };
            let mut counts = previous
                .map(|_| {
                    let confirmed = book.map(|b| b.deliveries(id));
                    let legacy = prior.filter(|_| book.is_none()).and_then(|i| i.latest_seq);
                    live::counts(
                        &tx,
                        from,
                        at,
                        legacy,
                        confirmed.as_deref().unwrap_or_default(),
                    )
                })
                .transpose()?;
            if let Some(c) = &mut counts
                && !c.rows.is_empty()
            {
                view.evidence
                    .insert(Code::Delivery, std::mem::take(&mut c.rows));
            }
            if !matches!(mode, Mode::Activity(_) | Mode::Verify(..))
                && (view.evidence.contains_key(&Code::Backlog)
                    || view.evidence.contains_key(&Code::Delivery))
            {
                let seqs = |code| {
                    view.evidence
                        .get(&code)
                        .into_iter()
                        .flatten()
                        .map(|(seq, _)| *seq)
                        .collect::<Vec<_>>()
                };
                view.diagnostic =
                    super::diagnostics::breakdown(&db, &seqs(Code::Backlog), &seqs(Code::Delivery))
                        .ok();
            }
            let blocked = crate::tasks::coord::open_blockers(&db, id, at);
            if let Ok(blocked) = &blocked
                && !blocked.is_empty()
            {
                view.issues
                    .push((Code::Blocker, blocked.len() as u64, blocked.last().copied()));
                view.evidence
                    .insert(Code::Blocker, blocked.iter().map(|v| (*v, 0)).collect());
            }
            tx.commit()?;
            ensure!(library.resolve(id)? == root, "项目已撤销");
            Ok((view, counts, blocked.is_ok()))
        };
        match read() {
            Ok((p, counts, verified)) => {
                if matches!(mode, Mode::Verify(..)) {
                    summary.verified_sources.insert(id.clone());
                }
                // A stale task roster cannot hide delivery failures, nor
                // can it prove that an earlier blocker was resolved.
                if !verified {
                    summary.unverified_blockers.push(id.clone());
                    summary.issue(Some(id), Code::Project, 1);
                    if let (Some(live), Some(old)) = (&mut summary.live, prior_blocker) {
                        live.issues.push(old.clone());
                    }
                }
                if let (Some(live), Some(counts)) = (&mut summary.live, counts) {
                    live.add(id, counts);
                }
                summary.completed_task_notices += p.completed_task_notices;
                if let Some(d) = p.diagnostic {
                    summary.diagnostics.push(d)
                }
                for (code, seqs) in p.evidence {
                    summary.evidence.insert((id.clone(), code), seqs);
                }
                summary.teams += usize::from(p.team);
                summary.ready += p.ready;
                summary.sleeping += p.sleeping;
                summary.offline += p.offline;
                summary.unread += p.unread;
                summary.silent_unread += p.quiet;
                for (code, count, latest_seq) in p.issues {
                    let issue = Issue {
                        project: Some(id.clone()),
                        code,
                        count,
                        latest_seq,
                    };
                    if code == Code::Blocker
                        && let Some(live) = &mut summary.live
                    {
                        live.issues.push(issue);
                    } else {
                        summary.issues.push(issue);
                    }
                }
            }
            Err(_) => {
                summary.unobserved.push(id.clone());
                summary.issue(Some(id), Code::Project, 1);
                // An unreadable mailbox is not evidence of recovery.
                if let Some(live) = &mut summary.live {
                    live.issues
                        .extend(prior.into_iter().chain(prior_blocker).cloned());
                }
            }
        }
    }
    if let Some(live) = &mut summary.live {
        live.issues.sort_by(|a, b| a.project.cmp(&b.project));
        summary.issues.extend(live.issues.iter().cloned());
    }
    summary
        .issues
        .sort_by(|a, b| (&a.project, a.code).cmp(&(&b.project, b.code)));
    Ok(summary)
}
