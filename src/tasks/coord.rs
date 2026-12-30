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
