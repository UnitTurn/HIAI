use super::*;

impl Flow<'_> {
    pub(in crate::tasks) fn apply(
        &mut self,
        req: &Request<'_>,
        db: &Connection,
        grant: &str,
    ) -> Result<usize> {
        if req.op == "create" {
            return self.split(None, req, db, grant);
        }
        let i = req
            .id
            .as_deref()
            .and_then(|id| self.find(id))
            .context("没有可访问的任务")?;
        ensure!(
            self.items[i].version == req.version,
            "任务版本已变化，请刷新后重新确认"
        );
        ensure!(
            self.allowed(i).contains(&req.op),
            "当前身份、绑定或任务状态不允许此操作，请刷新并检查 allowed"
        );
        if self.items[i].offer.is_some() && self.pending(i).is_none() {
            let offer = self.items[i].offer.take().unwrap();
            self.changes.push(Event {
                id: self.items[i].id.clone(),
                actor: "system".into(),
                kind: "expired".into(),
                detail: format!(
                    "给 @{} 的移交邀请已过期或绑定失效，持有人不变",
                    offer.to.role
                ),
            });
        }
        let v = req.value;
        let reason = || text(v, "reason", 2000, true).map(str::to_owned);
        let owner = self.items[i].owner.clone();
        match req.op {
            "start" => {
                self.items[i].state = State::Working;
                self.event(i, "start", "开始处理".into())?;
            }
            "plan" | "delegate" => return self.split(Some(i), req, db, grant),
            "submit" => {
                let result = text(v, "result", 16000, true)?;
                let evidence = text(v, "evidence", 8000, false)?;
                let t = &mut self.items[i];
                t.state = State::Review;
                t.result = Some(result.into());
                t.evidence = (!evidence.trim().is_empty()).then(|| evidence.to_owned());
                let detail = if evidence.is_empty() {
                    result.to_owned()
                } else {
                    format!("{result}\n\n依据\n{evidence}")
                };
                self.event(i, "submit", detail)?;
                if self.parent(i).is_none_or(|p| self.pending(p).is_none()) {
                    self.notify(i, self.reviewer(i).clone(), true);
                }
            }
            "rework" | "decline" => {
                let why = reason()?;
                let t = &mut self.items[i];
                if req.op == "rework" {
                    t.state = State::Working;
                } else {
                    t.offer = None;
                }
                t.feedback = Some(why.clone());
                t.feedback_kind = Some(req.op.into());
                self.event(i, req.op, why)?;
                self.notify(i, owner, !self.open_children(i));
                if req.op == "decline" {
                    self.resume_reviews(i)?;
                }
            }
            "approve" => {
                self.items[i].state = State::Done;
                self.event(i, "approve", "验收通过".into())?;
                self.notify(i, owner, false);
                let id = self.items[i].id.clone();
                for j in 0..self.items.len() {
                    if self.items[j].state == State::Blocked
                        && self.items[j].deps.contains(&id)
                        && self.ready(j)
                    {
                        self.items[j].state = State::Ready;
                        self.event(j, "ready", "前置任务全部验收通过".into())?;
                        self.notify(j, self.items[j].owner.clone(), true);
                    }
                }
                self.join(i)?;
            }
            "handoff" => {
                let to = self.team.target(v)?;
                Pool::load(db, grant, self.team, &self.me, self.at)?.transfer(&to, false)?;
                ensure!(
                    to != owner && self.can_take(i, &to),
                    "不能移交给自己或造成子任务自验"
                );
                let ttl = v
                    .get("ttl_seconds")
                    .map_or(Some(86400), Value::as_i64)
                    .filter(|n| (1..=604800).contains(n))
                    .context("移交有效期须为 1 到 604800 秒")?;
                let why = reason()?;
                let context = text(v, "context", 8000, false)?.to_owned();
                let detail = format!("@{} 邀请 @{} 接手\n{why}\n{context}", owner.role, to.role);
                self.items[i].offer = Some(Offer {
                    to: to.clone(),
                    reason: why,
                    context,
                    expires_ms: self.at + ttl * 1000,
                });
                self.event(i, "handoff", detail)?;
                self.notify(i, to, true);
            }
            "withdraw" => {
                let offer = self.items[i].offer.take().context("没有有效的移交邀请")?;
                self.event(
                    i,
                    "withdraw",
                    format!("撤回给 @{} 的移交邀请", offer.to.role),
                )?;
                self.resume_reviews(i)?;
            }
            "accept" | "takeover" => {
                let (next, why) = if req.op == "accept" {
                    let offer = self.items[i].offer.as_ref().context("移交邀请已失效")?;
                    ensure!(offer.to == self.me, "仅受邀绑定可以接手");
                    (self.me.clone(), offer.reason.clone())
                } else {
                    (self.team.target(v)?, reason()?)
                };
                ensure!(
                    self.can_take(i, &next),
                    "不能把执行和子任务验收交给同一角色"
                );
                let already_reserved = self.pending(i).is_some_and(|offer| offer.to == next);
                if owner != next {
                    Pool::load(db, grant, self.team, &self.me, self.at)?
                        .transfer(&next, already_reserved)?;
                }
                if req.op == "takeover"
                    && self.items[i].parent.is_none()
                    && !self.team.valid(&self.items[i].sponsor)
                {
                    self.items[i].sponsor = self.team.operator.clone();
                }
                let t = &mut self.items[i];
                if !t.former.contains(&owner) {
                    t.former.push(owner.clone());
                }
                t.owner = next.clone();
                t.offer = None;
                if t.state == State::Review {
                    t.state = State::Working;
                }
                self.event(
                    i,
                    req.op,
                    format!("@{} → @{}\n{why}", owner.role, next.role),
                )?;
                self.notify(i, owner, false);
                if req.op == "takeover" && self.items[i].state != State::Blocked {
                    let work = !self.open_children(i);
                    self.notify(i, next.clone(), work);
                }
                self.resume_reviews(i)?;
            }
            "cancel" => {
                let why = reason()?;
                self.cancel(i, &why)?;
                self.join(i)?;
            }
            _ => anyhow::bail!("未知任务变更"),
        }
        Ok(i)
    }

    // A child can submit while the parent is in transit. Only when there
    // is a definite reviewer do we issue its action, on a fresh version.
    fn resume_reviews(&mut self, parent: usize) -> Result<()> {
        let reviewer = self.items[parent].owner.clone();
        for child in self.children(parent).collect::<Vec<_>>() {
            if self.items[child].state == State::Review {
                self.event(
                    child,
                    "reviewer_changed",
                    format!("由 @{} 验收", reviewer.role),
                )?;
                self.notify(child, reviewer.clone(), true);
            }
        }
        Ok(())
    }

    fn join(&mut self, i: usize) -> Result<()> {
        let Some(parent) = self.parent(i) else {
            return Ok(());
        };
        if self.items[parent].state == State::Working
            && !self.open_children(parent)
            && self.pending(parent).is_none()
        {
            self.event(
                parent,
                "children_ready",
                "所有子项已结束，可以汇总结果".into(),
            )?;
            self.notify(parent, self.items[parent].owner.clone(), true);
        }
        Ok(())
    }

    fn cancel(&mut self, i: usize, why: &str) -> Result<()> {
        for child in self.children(i).collect::<Vec<_>>() {
            if !self.items[child].state.closed() {
                self.cancel(child, why)?;
            }
        }
        self.items[i].offer = None;
        self.items[i].state = State::Cancelled;
        self.event(i, "cancel", why.to_owned())?;
        self.notify(i, self.items[i].owner.clone(), false);
        self.notify(i, self.reviewer(i).clone(), false);
        Ok(())
    }
}
