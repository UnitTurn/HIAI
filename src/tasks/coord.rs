//! Explicit collaboration data. No provider, transcript or mailbox body is
//! consulted here. Notification delivery belongs to task_io after commit.
use super::*;
mod context;
mod input;
mod log;
mod memory;
mod reports;
use input::Query;
use log::Row;
pub(super) use log::task_changes;
use memory::Memory;
use reports::Report;

struct Session<'a> {
    db: &'a Connection,
    grant: &'a str,
    flow: Flow<'a>,
    installed: bool,
}

struct Page {
    after: i64,
    limit: usize,
    rows: Vec<Value>,
    more: bool,
}
impl Page {
    fn new(req: &Query<'_>) -> Self {
        Self {
            after: req.after,
            limit: req.limit,
            rows: Vec::new(),
            more: false,
        }
    }
    fn add(&mut self, seq: i64, value: Value) -> bool {
        if self.rows.len() >= self.limit {
            self.more = true;
            return false;
        }
        self.rows.push(value);
        self.after = seq;
        true
    }
    fn finish(self, out: &mut Value, key: &str) {
        out[key] = Value::Array(self.rows);
        out["next_after"] = json!(self.after);
        out["has_more"] = json!(self.more);
    }
}

impl Session<'_> {
    fn direct(&self, i: usize) -> bool {
        let task = &self.flow.items[i];
        let me = &self.flow.me;
        &task.owner == me || self.flow.reviewer(i) == me || (me.operator() && task.parent.is_none())
    }
    fn direct_task(&self, id: &str) -> Result<usize> {
        self.flow
            .find(id)
            .filter(|&i| self.direct(i))
            .context("任务不存在或不是本人的直属事项")
    }
    fn can_save(&self, i: usize) -> bool {
        self.direct(i)
            && !self.flow.stale(i)
            && !self.flow.items[i].state.closed()
            && self.flow.pending(i).is_none()
    }
    fn task_view(&self, i: usize) -> Result<Value> {
        let t = &self.flow.items[i];
        let mut allowed = vec!["reports"];
        if !self.flow.stale(i) {
            allowed.push("context");
        }
        if self.can_save(i) {
            allowed.push("remember");
        }
        if self.can_report(i) {
            allowed.push("report");
            if self
                .flow
                .items
                .iter()
                .any(|child| child.parent.as_ref() == Some(&t.id))
            {
                allowed.push("rollup");
            }
        }
        // Match task show, while keeping authorization tied to live seats.
        let reviewer = if t.state == State::Done {
            storage::approvals(self.db, self.grant, &[&t.id], None)?
                .remove(&t.id)
                .flatten()
        } else {
            Some(self.flow.reviewer(i).role.clone())
        };
        Ok(
            json!({"id":t.id,"title":t.title,"owner":t.owner.role,"reviewer":reviewer,
            "version":t.version,"state":t.state,"stale":self.flow.stale(i),"allowed":allowed}),
        )
    }
    fn events(&self, req: &Query<'_>, out: &mut Value) -> Result<()> {
        let mut page = Page::new(req);
        self.walk(None, None, req.after, false, |r| {
            let action = match r.family.as_str() {
                "memory" => {
                    let m: Memory = r.decode()?;
                    if !self.visible_memory(&r, &m) {
                        return Ok(true);
                    }
                    false
                }
                "report" => {
                    let Some(i) = r.task.as_deref().and_then(|id| self.flow.find(id)) else {
                        return Ok(true);
                    };
                    let report: Report = r.decode()?;
                    if !self.sees_report(i, &report) {
                        return Ok(true);
                    }
                    self.recipient(i, &report)? == Some(&self.flow.me)
                        && self.head("report", &r.id)?.seq == r.seq
                }
                "task" => {
                    let Some(i) = self.flow.find(&r.id) else {
                        return Ok(true);
                    };
                    let t = &self.flow.items[i];
                    let pinned: Vec<Pin> = r.decode()?;
                    if !(self.direct(i)
                        || self.flow.pending(i).is_some_and(|o| o.to == self.flow.me))
                        || !pinned.contains(&self.flow.me)
                    {
                        return Ok(true);
                    }
                    // Expiry and the following action can share a revision.
                    // Only the latest event can still require action, and a
                    // frozen child review must wait for the parent's decision.
                    t.version == r.version
                        && !self.flow.stale(i)
                        && !t.state.closed()
                        && (if t.state == State::Review {
                            self.flow.reviewer(i) == &self.flow.me
                                && self.flow.allowed(i).contains(&"approve")
                        } else {
                            t.attention.contains(&self.flow.me)
                                && (t.offer.is_none() || self.flow.pending(i).is_some())
                        })
                        && self.head("task", &r.id)?.seq == r.seq
                }
                _ => return Ok(true),
            };
            Ok(page.add(
                r.seq,
                json!({"seq":r.seq,"kind":r.kind,"at_ms":r.at,"actor":r.actor,
                "id":r.id,"task_id":r.task,"action":action}),
            ))
        })?;
        page.finish(out, "events");
        Ok(())
    }

    fn mutate(&self, req: &Query<'_>, key: &str, out: &mut Value) -> Result<()> {
        let prior = self.replay(req, key)?;
        let duplicate = prior.is_some();
        let memory = matches!(req.op, "remember" | "revise" | "revoke");
        let row = match prior {
            Some(id) => self.head(if memory { "memory" } else { "report" }, &id)?,
            None if memory => self.write_memory(req)?,
            None => self.write_report(req)?,
        };
        if memory {
            let m: Memory = row.decode()?;
            out["memory"] = self.memory_view(&row, &m, &row, &m)?;
        } else {
            let report: Report = row.decode()?;
            out["report"] = self.report_view(&row, &report)?;
            let i = self.direct_task(row.task.as_deref().context("无关联任务")?)?;
            if !duplicate
                && let Some(to) = self.recipient(i, &report)?
                && !to.operator()
                && *to != self.flow.me
            {
                let notice = crate::task_io::enqueue_coord(
                    self.db,
                    self.grant,
                    &row.id,
                    row.version,
                    &to.role,
                    to.address.parse()?,
                    &to.binding,
                )?;
                out["notice_ids"] = json!([notice]);
            }
        }
        if !duplicate {
            self.save_key(req, key, &row.id)?;
        }
        out["duplicate"] = json!(duplicate);
        out["next_after"] = json!(row.seq);
        Ok(())
    }

    fn handle(&self, req: &Query<'_>) -> Result<Value> {
        let mut out = json!({"actor":self.flow.me.role,"duplicate":false,
            "next_after":req.after,"has_more":false,"notice_ids":[]});
        match req.op {
            "memories" | "history" => self.memories(req, &mut out)?,
            "reports" => self.reports(req, &mut out)?,
            "events" => self.events(req, &mut out)?,
            "context" => self.context(req, &mut out)?,
            _ => self.mutate(req, req.key.context("写入必须指定 key")?, &mut out)?,
        }
        Ok(out)
    }
}

pub(crate) fn run(root: &Path, actor: Option<Peer>, request: Value) -> Result<Value> {
    let req = Query::parse(&request)?;
    let write = req.key.is_some();
    let profile = Profile::discover()?;
    let root = profile.checked_root(root)?;
    let grant = profile.registered_id(&root).context("协作仅限已登记项目")?;
    let library = Library::new(None)?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    let lock = write.then(|| enrollment(&root)).transpose()?;
    let gate = write.then(|| team::gate(&root, false)).transpose()?;
    let db = if write {
        Store::open_registered(&root)?
    } else {
        Store::inspect(&root)?
    };
    let mode = if write {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    };
    let tx = rusqlite::Transaction::new_unchecked(&db.conn, mode)?;
    ensure!(library.resolve(&grant)? == root, "项目登记已变化");
    let roster = Roster::load(&db)?;
    let me = roster.actor(&db, actor, None)?;
    if write {
        log::init(&tx)?;
    }
    let installed = write || log::installed(&tx)?;
    let tasks = storage::load(&tx, &grant, req.task.as_deref())?;
    let session = Session {
        db: &tx,
        grant: &grant,
        flow: Flow::new(&roster, me, now(), tasks),
        installed,
    };
    let view = session.handle(&req)?;
    let changed = write && view["duplicate"] == false;
    ensure!(
        library.resolve(&grant)? == root && roster.actor(&db, actor, None)? == session.flow.me,
        "协作授权已变化"
    );
    if changed {
        ensure!(Roster::load(&db)? == roster, "团队绑定已变化");
    }
    tx.commit()?;
    drop(gate);
    drop(lock);
    if changed {
        team::pulse(&db);
    }
    Ok(view)
}

/// Minimal, recipient-scoped task material. Do not serialize the tree, event
/// log, other assignments, project memory or a previous owner's role notes.
pub(crate) fn preview(
    db: &Store,
    roster: &Roster,
    who: &Pin,
    grant: &str,
    task: &str,
    version: i64,
    report: Option<&str>,
) -> Result<Value> {
    let items = storage::load(&db.conn, grant, Some(task))?;
    let session = Session {
        db: &db.conn,
        grant,
        flow: Flow::new(roster, who.clone(), now(), items),
        installed: log::installed(&db.conn)?,
    };
    let flow = &session.flow;
    let i = flow.find(task).context("任务已不存在")?;
    let t = &flow.items[i];
    ensure!(!flow.stale(i) && flow.involved(i), "已不参与该任务");
    if let Some(id) = report {
        let head = session.head("report", id)?;
        let r: Report = head.decode()?;
        ensure!(
            head.version == version
                && head.task.as_deref() == Some(task)
                && session.recipient(i, &r)? == Some(who),
            "待决事项已处理或过期"
        );
        let answered = r.answer.is_some();
        let mut v = json!({
            "type":if answered {"answer"} else {r.kind.as_str()},
            "id":id,"version":version,"task_id":task,"task_version":t.version,
            "source":if answered {&r.to.role} else {&r.author.role},
            "allowed":[], "open":format!("coord reports {task}"),
            "data":{"title":t.title,"summary":r.summary}
        });
        if answered {
            v["data"]["answer"] = json!(r.answer);
        } else {
            v["allowed"] = json!(["answer"]);
            v["apply"] = json!("coord apply -");
            if !r.evidence.is_empty() {
                v["data"]["evidence"] = json!(r.evidence)
            }
        }
        return Ok(v);
    }
    ensure!(
        t.version == version
            && t.attention.contains(who)
            && (t.offer.is_none() || flow.pending(i).is_some()),
        "任务提示已过期"
    );
    let (source,event):(String,String)=db.conn.query_row(
        "SELECT actor,kind FROM hiai_task_events WHERE grant_id=? AND root_id=? AND task_id=? ORDER BY id DESC LIMIT 1",
        params![grant,t.root,t.id],|r|Ok((r.get(0)?,r.get(1)?))
    )?;
    let allowed = flow.allowed(i);
    let mut v = json!({
        "type":"task","id":t.id,"version":t.version,"state":t.state,"source":source,"event":event,
        "owner":t.owner.role,"allowed":allowed,
        "open":format!("task show {task}"),"context":format!("task context {task}"),
        "data":{"title":t.title,"criteria":t.criteria}
    });
    if !allowed.is_empty() {
        v["apply"] = json!("task apply -");
    }
    if let Some(offer) = flow.pending(i).filter(|o| o.to == *who) {
        v["type"] = json!("handoff");
        v["source"] = json!(t.owner.role);
        v["expires_ms"] = json!(offer.expires_ms);
        v["data"]["reason"] = json!(offer.reason);
        v["data"]["handoff"] = json!(offer.context);
        return Ok(v);
    }
    if t.state == State::Review && flow.reviewer(i) == who {
        v["source"] = json!(t.owner.role);
        v["data"]["result"] = json!(t.result);
        v["data"]["evidence"] = json!(t.evidence);
    } else if t.owner == *who {
        if !t.context.is_empty() {
            v["data"]["context"] = json!(t.context);
        }
        if let Some(feedback) = &t.feedback {
            v["data"]["feedback"] = json!(feedback);
        }
    }
    if session.installed && session.direct(i) {
        // One current task note at most. A revocation or binding change
        // deliberately leaves no fallback to an older revision.
        let item:Option<String>=db.conn.query_row(
            "SELECT item FROM hiai_coord_log WHERE grant_id=? AND family='memory' AND task_id=? ORDER BY seq DESC LIMIT 1",
            params![grant,task],|r|r.get(0)).optional()?;
        if let Some(id) = item {
            let row = session.head("memory", &id)?;
            let m: Memory = row.decode()?;
            if m.scope == "task"
                && row.task.as_deref() == Some(task)
                && session.visible_memory(&row, &m)
                && session.memory_state(&row, &m) == "active"
            {
                v["data"]["note"] = json!(m.text);
                v["data"]["note_source"] = json!(m.source);
                v["memory_id"] = json!(id);
                v["memory_version"] = json!(row.version);
            }
        }
    }
    Ok(v)
}

/// Health needs only the sequence of a still-actionable blocker. Use the
/// same seat, submission and transfer rules as the answer operation. Do not
/// select the report's summary, evidence or any answer.
pub(crate) fn open_blockers(db: &Store, grant: &str, at: i64) -> Result<Vec<i64>> {
    if !log::installed(&db.conn)? || !storage::installed(&db.conn)? {
        return Ok(vec![]);
    }
    let mut q=db.conn.prepare(
        "SELECT l.seq,l.task_id,json_object('kind','blocker','author',json_extract(l.doc,'$.author'),
            'to',json_extract(l.doc,'$.to'),'epoch',json_extract(l.doc,'$.epoch'),
            'submitted',coalesce(json_extract(l.doc,'$.submitted'),0),'created',l.at_ms,
            'summary','','evidence','','answer',null,'items',json_array())
         FROM hiai_coord_log l
         WHERE l.grant_id=? AND l.family='report' AND l.kind='blocker' AND l.revision=1
           AND l.at_ms<=? AND json_extract(l.doc,'$.kind')='blocker'
           AND json_extract(l.doc,'$.answer') IS NULL
           AND EXISTS(SELECT 1 FROM hiai_tasks t WHERE t.grant_id=l.grant_id
             AND t.id=l.task_id AND json_extract(t.data,'$.state')='working')
           AND NOT EXISTS(SELECT 1 FROM hiai_coord_log n WHERE n.grant_id=l.grant_id
             AND n.family=l.family AND n.item=l.item AND n.seq>l.seq)
         ORDER BY l.seq")?;
    let mut rows = q.query(params![grant, at])?;
    let mut roster = None;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(1)?;
        let report: Report = serde_json::from_str(&row.get::<_, String>(2)?)?;
        if roster.is_none() {
            roster = Some(Roster::load(db)?);
        }
        let team = roster.as_ref().context("未发布的团队")?;
        let flow = Flow::new(
            team,
            report.author.clone(),
            at,
            storage::blocker_chain(&db.conn, grant, &id)?,
        );
        let Some(i) = flow.find(&id) else { continue };
        let session = Session {
            db: &db.conn,
            grant,
            flow,
            installed: true,
        };
        if session.can_report(i) && session.report_state(i, &report)? == "open" {
            result.push(row.get(0)?);
        }
    }
    Ok(result)
}

pub(crate) fn notice_current(
    db: &Store,
    report_id: &str,
    version: i64,
    role: &str,
    to: Peer,
) -> Result<Option<String>> {
    let Some(grant) = Profile::discover()?.registered_id(&db.root) else {
        return Ok(None);
    };
    if !log::installed(&db.conn)? {
        return Ok(None);
    }
    let team = Roster::load(db)?;
    let Some(who) = team
        .eligible()
        .find(|p| !p.managed && p.role == role && p.address == to.to_string())
    else {
        return Ok(None);
    };
    let task:Option<String>=db.conn.query_row(
        "SELECT task_id FROM hiai_coord_log WHERE grant_id=? AND family='report' AND item=? ORDER BY seq DESC LIMIT 1",
        params![grant,report_id],|r|r.get(0)).optional()?;
    let Some(task) = task else { return Ok(None) };
    let items = storage::load(&db.conn, &grant, Some(&task))?;
    let session = Session {
        db: &db.conn,
        grant: &grant,
        flow: Flow::new(&team, who.clone(), now(), items),
        installed: true,
    };
    let Some(i) = session.flow.find(&task) else {
        return Ok(None);
    };
    let row = session.head("report", report_id)?;
    Ok(
        (row.version == version && session.recipient(i, &row.decode()?)? == Some(who))
            .then_some(task),
    )
}
