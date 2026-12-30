use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct Memory {
    pub scope: String,
    pub author: Pin,
    role: Option<Pin>,
    participants: Vec<Pin>,
    created: i64,
    pub title: String,
    pub text: String,
    pub source: String,
    reason: Option<String>,
}

impl Memory {
    pub(super) fn for_role(&self, me: &Pin) -> bool {
        self.role.as_ref() == Some(me)
    }
}

impl Session<'_> {
    fn destination(&self, role: &str) -> Result<Pin> {
        let target = self.flow.team.target(&json!({"to":role}))?;
        ensure!(
            !target.managed && (target == self.flow.me || self.flow.me.operator()),
            "只能为本人或操作员获准的原会话写入角色记忆"
        );
        Ok(target)
    }

    pub(super) fn visible_memory(&self, r: &Row, m: &Memory) -> bool {
        let me = &self.flow.me;
        match m.scope.as_str() {
            "project" => r.task.is_none() && m.role.is_none(),
            "role" => r.task.is_none() && (m.role.as_ref() == Some(me) || &m.author == me),
            "task" => r
                .task
                .as_ref()
                .and_then(|id| self.flow.find(id))
                .is_some_and(|i| self.direct(i)),
            _ => false,
        }
    }

    pub(super) fn memory_state(&self, r: &Row, m: &Memory) -> &'static str {
        if m.reason.is_some() {
            return "revoked";
        }
        // A submitted project conclusion survives a normal desktop unload.
        // This proof is never accepted for a writer, private role or notice.
        let trusted = self.flow.team.valid(&m.author)
            || (m.scope == "project" && self.flow.team.ended_evidence(&m.author));
        if !trusted
            || m.role.as_ref().is_some_and(|p| !self.flow.team.valid(p))
            || m.participants.iter().any(|p| !self.flow.team.valid(p))
            || r.task
                .as_ref()
                .is_some_and(|id| self.flow.find(id).is_none_or(|i| self.flow.stale(i)))
        {
            return "stale";
        }
        "active"
    }

    fn memory_ops(&self, r: &Row, m: &Memory) -> Vec<&'static str> {
        let mut allowed = vec!["history"];
        let me = &self.flow.me;
        if self.memory_state(r, m) == "active"
            && m.author == *me
            && r.task
                .as_ref()
                .is_none_or(|id| self.flow.find(id).is_some_and(|i| self.can_save(i)))
        {
            allowed.push("revise");
        }
        if m.reason.is_none() && (m.author == *me || me.operator()) {
            allowed.push("revoke");
        }
        allowed
    }

    pub(super) fn memory_view(
        &self,
        r: &Row,
        m: &Memory,
        head: &Row,
        current: &Memory,
    ) -> Result<Value> {
        ensure!(
            self.visible_memory(head, current) && self.visible_memory(r, m),
            "记录不存在或当前绑定无权访问"
        );
        let state = self.memory_state(head, current);
        let show = state == "active";
        let latest = head.seq == r.seq;
        let allowed = if latest {
            self.memory_ops(head, current)
        } else {
            vec![]
        };
        Ok(json!({
            "id":r.id,"version":r.version,"seq":r.seq,"author":m.author.role,"editor":r.actor,
            "scope":m.scope,"role":m.role.as_ref().map(|p|&p.role),"task_id":r.task,
            "created_ms":m.created,"updated_ms":r.at,"allowed":allowed,
            "state":if show && !latest {"superseded"} else {state},
            "title":show.then_some(&m.title),"text":show.then_some(&m.text),
            "source":show.then_some(&m.source),"reason":if latest {m.reason.as_deref()}else{None}
        }))
    }

    pub(super) fn memories(&self, req: &Query<'_>, out: &mut Value) -> Result<()> {
        let v = req.value;
        let scope = text(v, "scope", 12, false)?;
        let query = text(v, "query", 120, false)?.trim().to_lowercase();
        let role = if v.get("role").is_some() {
            Some(self.destination(text(v, "role", 65, true)?)?)
        } else {
            None
        };
        if let Some(id) = &req.task {
            self.direct_task(id)?;
        }
        let history = if req.op == "history" {
            let head = self.head("memory", req.object_id()?)?;
            let current: Memory = head.decode()?;
            ensure!(
                self.visible_memory(&head, &current),
                "记录不存在或当前绑定无权访问"
            );
            Some((head, current))
        } else {
            None
        };
        let mut page = Page::new(req);
        self.walk(
            Some("memory"),
            req.id.as_deref(),
            req.after,
            history.is_none(),
            |r| {
                let m: Memory = r.decode()?;
                if !self.visible_memory(&r, &m)
                    || (!scope.is_empty() && scope != m.scope)
                    || (role.is_some() && role != m.role)
                    || (req.task.is_some() && req.task != r.task)
                {
                    return Ok(true);
                }
                if !query.is_empty()
                    && (self.memory_state(&r, &m) != "active"
                        || ![&m.title, &m.text, &m.source]
                            .iter()
                            .any(|s| s.to_lowercase().contains(&query)))
                {
                    return Ok(true);
                }
                let item = match &history {
                    Some((head, current)) => self.memory_view(&r, &m, head, current)?,
                    None => self.memory_view(&r, &m, &r, &m)?,
                };
                Ok(page.add(r.seq, item))
            },
        )?;
        page.finish(out, "memories");
        Ok(())
    }

    pub(super) fn write_memory(&self, req: &Query<'_>) -> Result<Row> {
        let v = req.value;
        let (id, task, mut m) = if req.op == "remember" {
            let scope = text(v, "scope", 12, true)?.to_owned();
            let role = if scope == "role" {
                Some(self.destination(text(v, "role", 65, true)?)?)
            } else {
                None
            };
            let mut participants = vec![];
            if scope == "task" {
                let i = self.direct_task(req.task_id()?)?;
                ensure!(self.can_save(i), "当前不能写入此任务的记忆");
                participants.extend([
                    self.flow.items[i].owner.clone(),
                    self.flow.reviewer(i).clone(),
                ]);
            }
            (
                Uuid::new_v4().to_string(),
                req.task.clone(),
                Memory {
                    scope,
                    author: self.flow.me.clone(),
                    role,
                    participants,
                    created: self.flow.at,
                    title: String::new(),
                    text: String::new(),
                    source: String::new(),
                    reason: None,
                },
            )
        } else {
            let head = self.head("memory", req.object_id()?)?;
            let prior: Memory = head.decode()?;
            ensure!(
                self.visible_memory(&head, &prior),
                "记录不存在或当前绑定无权访问"
            );
            ensure!(head.version == req.version, "记忆版本已变化，请重新查看");
            ensure!(
                self.memory_ops(&head, &prior).contains(&req.op),
                "当前角色或记忆状态不支持该操作"
            );
            (head.id, head.task, prior)
        };
        if req.op == "revoke" {
            m.reason = Some(text(v, "reason", 1000, true)?.to_owned());
            m.title.clear();
            m.text.clear();
            m.source.clear();
        } else {
            m.title = text(v, "title", 120, true)?.to_owned();
            m.text = text(v, "text", 4000, true)?.to_owned();
            m.source = text(v, "source", 320, true)?.to_owned();
        }
        self.append("memory", &id, task.as_deref(), req.version + 1, req.op, &m)
    }
}
