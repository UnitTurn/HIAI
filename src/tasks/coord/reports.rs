use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct Report {
    pub author: Pin,
    pub to: Pin,
    pub kind: String,
    pub summary: String,
    pub evidence: String,
    pub answer: Option<String>,
    created: i64,
    epoch: i64,
    #[serde(default)]
    submitted: i64,
    items: Vec<String>,
}

impl Session<'_> {
    // Track changes of responsibility separately from submission. A return
    // for rework keeps past answers readable but cannot revive old actions.
    fn epochs(&self, i: usize) -> Result<(i64, i64)> {
        let t = &self.flow.items[i];
        Ok(self.db.query_row(
            "SELECT COALESCE(MAX(id) FILTER(WHERE kind IN ('accept','takeover')),0),
                    COALESCE(MAX(id) FILTER(WHERE task_id=?3 AND kind='submit'),0)
             FROM hiai_task_events WHERE grant_id=?1 AND root_id=?2 AND (task_id=?3 OR task_id=?4)",
            params![self.grant, t.root, t.id, t.parent],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    fn open_for_work(&self, i: usize) -> bool {
        let t = &self.flow.items[i];
        t.state == State::Working
            && !self.flow.stale(i)
            && self.flow.pending(i).is_none()
            && t.parent
                .as_ref()
                .and_then(|p| self.flow.find(p))
                .is_none_or(|p| self.flow.pending(p).is_none())
    }

    pub(super) fn can_report(&self, i: usize) -> bool {
        let to = self.flow.reviewer(i);
        self.flow.me == self.flow.items[i].owner
            && !to.managed
            && *to != self.flow.me
            && self.open_for_work(i)
    }

    pub(super) fn sees_report(&self, i: usize, r: &Report) -> bool {
        self.direct(i) && (self.flow.me == r.author || self.flow.me == r.to)
    }

    pub(super) fn report_state(&self, i: usize, r: &Report) -> Result<&'static str> {
        Ok(self.status(i, r)?.0)
    }

    fn status<'a>(&self, i: usize, r: &'a Report) -> Result<(&'static str, Option<&'a Pin>)> {
        let t = &self.flow.items[i];
        let (epoch, submitted) = self.epochs(i)?;
        if self.flow.stale(i)
            || r.author != t.owner
            || &r.to != self.flow.reviewer(i)
            || r.epoch != epoch
        {
            return Ok(("stale", None));
        }
        if r.answer.is_some() {
            return Ok(("answered", (r.submitted == submitted).then_some(&r.author)));
        }
        if matches!(r.kind.as_str(), "blocker" | "decision") {
            if t.state != State::Working || r.submitted != submitted {
                return Ok(("stale", None));
            }
            return Ok(("open", Some(&r.to)));
        }
        Ok(("posted", None))
    }

    pub(super) fn recipient<'a>(&self, i: usize, r: &'a Report) -> Result<Option<&'a Pin>> {
        if !self.open_for_work(i) {
            return Ok(None);
        }
        Ok(self
            .status(i, r)?
            .1
            .filter(|who| !who.managed && self.flow.team.valid(who)))
    }

    pub(super) fn report_view(&self, row: &Row, r: &Report) -> Result<Value> {
        let i = self.direct_task(row.task.as_deref().context("无关联任务")?)?;
        ensure!(self.sees_report(i, r), "汇报不存在或当前绑定无权访问");
        let state = self.report_state(i, r)?;
        let visible = state != "stale";
        let allowed = if state == "open" && self.open_for_work(i) && r.to == self.flow.me {
            vec!["answer"]
        } else {
            vec![]
        };
        Ok(json!({
            "id":row.id,"task_id":row.task,"task_title":self.flow.items[i].title,
            "author":r.author.role,"to":r.to.role,"kind":r.kind,"state":state,"allowed":allowed,
            "summary":visible.then_some(&r.summary),
            "evidence":(visible && !r.evidence.is_empty()).then_some(&r.evidence),
            "answer":r.answer.as_ref().filter(|_|visible),"item_count":r.items.len(),
            "version":row.version,"seq":row.seq,"created_ms":r.created,"updated_ms":row.at
        }))
    }

    pub(super) fn reports(&self, req: &Query<'_>, out: &mut Value) -> Result<()> {
        let pending = req.value["pending"] == true;
        let mut children = Vec::new();
        if let Some(id) = &req.task {
            let i = self.direct_task(id)?;
            out["task"] = self.task_view(i)?;
            if self.flow.me == self.flow.items[i].owner {
                for t in &self.flow.items {
                    if t.parent.as_ref() == Some(id) {
                        children.push(json!({"id":t.id,"title":t.title,"state":t.state,"owner":t.owner.role,"latest":null}));
                    }
                }
            }
        }
        let mut page = Page::new(req);
        self.walk(
            Some("report"),
            None,
            if children.is_empty() { req.after } else { 0 },
            true,
            |row| {
                let Some(id) = row.task.as_ref() else {
                    return Ok(true);
                };
                let child = children.iter_mut().find(|v| v["id"] == *id);
                if req.task.is_some() && req.task.as_ref() != Some(id) && child.is_none() {
                    return Ok(true);
                }
                let Some(i) = self.flow.find(id) else {
                    return Ok(true);
                };
                let r: Report = row.decode()?;
                if !self.sees_report(i, &r) {
                    return Ok(true);
                }
                let v = self.report_view(&row, &r)?;
                if let Some(child) = child {
                    child["latest"] = v.clone();
                }
                if row.seq > req.after && (!pending || v["allowed"] == json!(["answer"])) {
                    page.add(row.seq, v);
                }
                Ok(!page.more || !children.is_empty())
            },
        )?;
        page.finish(out, "reports");
        out["children"] = json!(children);
        Ok(())
    }

    fn selected_items(&self, i: usize, v: &Value) -> Result<Vec<String>> {
        let items = v["items"]
            .as_array()
            .context("汇总需要选择直接子项的报告")?;
        ensure!((1..=16).contains(&items.len()), "每次汇总 1 至 16 条报告");
        let mut ids = Vec::new();
        for item in items {
            let id = super::super::input::id(item.as_str().context("报告编号无效")?)?;
            ensure!(!ids.contains(&id), "汇总报告不能重复");
            let row = self.head("report", &id)?;
            let r: Report = row.decode()?;
            let j = self.direct_task(row.task.as_deref().context("无关联任务")?)?;
            ensure!(
                self.flow.items[j].parent.as_ref() == Some(&self.flow.items[i].id)
                    && r.to == self.flow.me
                    && self.report_state(j, &r)? != "stale",
                "只能汇总本人负责的有效直接子项报告"
            );
            ids.push(id);
        }
        Ok(ids)
    }

    pub(super) fn write_report(&self, req: &Query<'_>) -> Result<Row> {
        let v = req.value;
        if req.op == "answer" {
            let head = self.head("report", req.object_id()?)?;
            let mut prior: Report = head.decode()?;
            let i = self.direct_task(head.task.as_deref().context("无关联任务")?)?;
            ensure!(
                prior.to == self.flow.me
                    && self.open_for_work(i)
                    && self.report_state(i, &prior)? == "open",
                "仅当前直接验收人可答复未解决的事项"
            );
            ensure!(head.version == req.version, "汇报版本已变化，请重新查看");
            prior.answer = Some(text(v, "answer", 1600, true)?.to_owned());
            return self.append(
                "report",
                &head.id,
                head.task.as_deref(),
                req.version + 1,
                "answer",
                &prior,
            );
        }
        let task = req.task_id()?;
        let i = self.direct_task(task)?;
        ensure!(
            self.can_report(i),
            "仅工作中且未移交的当前负责人可向直接验收人报告"
        );
        ensure!(
            req.version == self.flow.items[i].version,
            "任务版本已变化，请重新查看"
        );
        let (kind, items) = if req.op == "rollup" {
            ("rollup", self.selected_items(i, v)?)
        } else {
            let kind = text(v, "kind", 12, true)?;
            ensure!(
                matches!(kind, "progress" | "blocker" | "decision"),
                "汇报须为 progress、blocker 或 decision"
            );
            (kind, vec![])
        };
        if matches!(kind, "blocker" | "decision") {
            self.walk(Some("report"), None, 0, true, |row| {
                if row.task.as_deref() == Some(task) {
                    ensure!(
                        self.report_state(i, &row.decode()?)? != "open",
                        "该任务已有未答复事项，请先完成处理"
                    );
                }
                Ok(true)
            })?;
        }
        let (epoch, submitted) = self.epochs(i)?;
        let r = Report {
            author: self.flow.me.clone(),
            to: self.flow.reviewer(i).clone(),
            kind: kind.into(),
            summary: text(v, "summary", 1600, true)?.to_owned(),
            evidence: text(v, "evidence", 2400, false)?.to_owned(),
            answer: None,
            created: self.flow.at,
            epoch,
            submitted,
            items,
        };
        self.append(
            "report",
            &Uuid::new_v4().to_string(),
            Some(task),
            1,
            kind,
            &r,
        )
    }
}
