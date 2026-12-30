use super::*;
mod action;

impl<'a> Flow<'a> {
    pub(super) fn new(team: &'a Roster, me: Pin, at: i64, items: Vec<Task>) -> Self {
        Self {
            team,
            me,
            at,
            items,
            dirty: BTreeSet::new(),
            changes: Vec::new(),
        }
    }

    pub(super) fn find(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|t| t.id == id)
    }
    fn children(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let id = &self.items[i].id;
        self.items
            .iter()
            .enumerate()
            .filter(move |(_, t)| t.parent.as_ref() == Some(id))
            .map(|(n, _)| n)
    }
    fn open_children(&self, i: usize) -> bool {
        self.children(i).any(|j| !self.items[j].state.closed())
    }
    fn dependent(&self, i: usize) -> bool {
        self.items
            .iter()
            .any(|t| !t.state.closed() && t.deps.contains(&self.items[i].id))
    }
    pub(super) fn pending(&self, i: usize) -> Option<&Offer> {
        self.items[i]
            .offer
            .as_ref()
            .filter(|v| v.expires_ms > self.at && self.team.valid(&v.to))
    }
    fn parent(&self, i: usize) -> Option<usize> {
        self.items[i].parent.as_deref().and_then(|id| self.find(id))
    }
    pub(super) fn reviewer(&self, i: usize) -> &Pin {
        let t = &self.items[i];
        if let Some(p) = self.parent(i) {
            &self.items[p].owner
        } else if t.sponsor == t.owner {
            &self.team.operator
        } else {
            &t.sponsor
        }
    }
    pub(super) fn stale(&self, i: usize) -> bool {
        let t = &self.items[i];
        let reviewer = self.reviewer(i);
        let submitted = t.state == State::Done || (t.state == State::Review && !reviewer.managed);
        let owner_valid =
            self.team.valid(&t.owner) || (submitted && self.team.ended_evidence(&t.owner));
        let reviewer_valid = self.team.valid(reviewer)
            || (t.state == State::Done && self.team.ended_evidence(reviewer));
        !owner_valid || !reviewer_valid || (t.parent.is_some() && self.parent(i).is_none())
    }
    pub(super) fn involved(&self, i: usize) -> bool {
        let t = &self.items[i];
        self.me.operator()
            || self.me == t.owner
            || self.me == t.creator
            || t.former.contains(&self.me)
            || self.pending(i).is_some_and(|v| v.to == self.me)
            || self.reviewer(i) == &self.me
    }
    pub(super) fn mine(&self, i: usize) -> bool {
        let t = &self.items[i];
        self.me == t.owner
            || self.me == t.creator
            || self.pending(i).is_some_and(|v| v.to == self.me)
            || (t.state == State::Review
                && (self.reviewer(i) == &self.me || (self.me.operator() && t.parent.is_none())))
    }
    fn can_take(&self, i: usize, target: &Pin) -> bool {
        self.team.valid(target)
            && !target.operator()
            && self.parent(i).is_none_or(|p| {
                self.items[p].owner != *target && self.pending(p).is_none_or(|o| o.to != *target)
            })
            && !self.children(i).any(|j| {
                !self.items[j].state.closed()
                    && (self.items[j].owner == *target
                        || self.pending(j).is_some_and(|o| o.to == *target))
            })
    }

    // This is both the display policy and the mandatory precondition for a
    // mutation. Target- and payload-specific guards run again on the input.
    pub(super) fn allowed(&self, i: usize) -> Vec<&'static str> {
        let t = &self.items[i];
        let mut ops = Vec::new();
        if t.state.closed() {
            return ops;
        }
        let operator = self.me.operator();
        let owner = t.owner == self.me;
        let parent_free = self.parent(i).is_none_or(|p| self.pending(p).is_none());
        let reviewer = self.reviewer(i) == &self.me || (operator && t.parent.is_none());
        if operator {
            if self.team.eligible().any(|p| self.can_take(i, p)) {
                ops.push("takeover");
            }
            if !self.dependent(i) {
                ops.push("cancel");
            }
        }
        if self.stale(i) {
            return ops;
        }
        if t.state == State::Review && !self.team.valid(&t.owner) {
            // A current human reviewer can accept the saved result. Never
            // issue new work or a notification to the ended author.
            if reviewer && parent_free && !owner && !self.me.managed {
                ops.push("approve");
            }
            return ops;
        }
        if let Some(offer) = self.pending(i) {
            if offer.to == self.me {
                if self.can_take(i, &self.me) {
                    ops.push("accept");
                }
                ops.push("decline");
            }
            if owner && !self.me.managed {
                ops.push("withdraw");
            }
            return ops;
        }
        if !operator && !self.me.managed && (owner || reviewer && parent_free) && !self.dependent(i)
        {
            ops.push("cancel");
        }
        if owner {
            if t.state == State::Ready {
                ops.push("start");
            }
            if t.state == State::Working {
                if !self.open_children(i) {
                    ops.push("submit");
                }
                if t.depth < 8
                    && self.children(i).count() < 32
                    && self.items.iter().filter(|x| x.root == t.root).count() < MAX_TREE
                    && self.team.eligible().any(|p| p != &self.me)
                {
                    ops.extend(["delegate", "plan"]);
                }
            }
            if matches!(t.state, State::Ready | State::Working)
                && !self
                    .children(i)
                    .any(|j| self.items[j].state == State::Review)
                && self
                    .team
                    .eligible()
                    .any(|p| p != &self.me && self.can_take(i, p))
            {
                ops.push("handoff");
            }
        }
        if t.state == State::Review && reviewer && !owner && parent_free {
            ops.extend(["approve", "rework"]);
        }
        ops
    }

    pub(super) fn view(&self, i: usize, approved_by: Option<&str>) -> Value {
        let t = &self.items[i];
        // Historical attribution is presentation only. Access, outstanding
        // work, and managed permits must keep using the live assignment.
        let reviewer = if t.state == State::Done {
            approved_by
        } else {
            Some(self.reviewer(i).role.as_str())
        };
        let handoff = self.pending(i).map(|o| {
            json!({
                "to":o.to.role,"reason":o.reason,"context":o.context,"expires_ms":o.expires_ms
            })
        });
        json!({
            "id":t.id,"parent_id":t.parent,"root_id":t.root,"title":t.title,"context":t.context,
            "criteria":t.criteria,"owner":t.owner.role,"creator":t.creator.role,"selection":t.selection,
            "reviewer":reviewer,"state":t.state,"version":t.version,
            "created_ms":t.created,"updated_ms":t.updated,"depends_on":t.deps,
            "result":t.result,"evidence":t.evidence,"feedback":t.feedback,"feedback_kind":t.feedback_kind,
            "handoff":handoff,"stale":self.stale(i),"allowed":self.allowed(i)
        })
    }

    fn event(&mut self, i: usize, kind: &str, detail: String) -> Result<()> {
        let t = &mut self.items[i];
        ensure!(t.version < MAX_VERSION, "任务版本已达上限");
        t.version += 1;
        t.updated = self.at;
        t.attention.clear();
        self.dirty.insert(i);
        self.changes.push(Event {
            id: t.id.clone(),
            actor: self.me.role.clone(),
            kind: kind.to_owned(),
            detail,
        });
        Ok(())
    }

    // Informational outcomes may notify native owners. Only a real action
    // creates a managed permit, never a passive observer or a read request.
    fn notify(&mut self, i: usize, who: Pin, action: bool) {
        if who.operator()
            || !self.team.valid(&who)
            || self.stale(i)
            || who.managed && !action
            || who == self.me && !(action && who.managed)
        {
            return;
        }
        let hints = &mut self.items[i].attention;
        if !hints.contains(&who) {
            hints.push(who);
        }
    }

    fn ready(&self, i: usize) -> bool {
        self.items[i].deps.iter().all(|id| {
            self.find(id)
                .is_some_and(|j| self.items[j].state == State::Done)
        })
    }

    fn split(
        &mut self,
        parent: Option<usize>,
        req: &Request<'_>,
        db: &Connection,
        grant: &str,
    ) -> Result<usize> {
        let mut pool = Pool::load(db, grant, self.team, &self.me, self.at)?;
        let steps = Step::parse(&mut pool, req)?;
        if let Some(i) = parent {
            let count = self.children(i).count();
            ensure!(
                self.items[i].depth < 8
                    && count + steps.len() <= 32
                    && self.items.len() + steps.len() <= MAX_TREE,
                "任务树超过 8 层、单父 32 项或整树 128 项限制"
            );
            for step in &steps {
                ensure!(step.owner != self.me, "不能把子任务委派给自己");
                if req.op == "delegate" {
                    for dep in &step.deps {
                        ensure!(
                            self.children(i).any(|j| self.items[j].id == *dep
                                && self.items[j].state != State::Cancelled),
                            "依赖必须是同一父任务下未取消的子项"
                        );
                    }
                }
            }
            self.event(i, req.op, format!("新增 {} 项子任务", steps.len()))?;
        }
        let first = self.items.len();
        for step in steps {
            let id = step.id;
            let root = parent
                .map(|i| self.items[i].root.clone())
                .unwrap_or_else(|| id.clone());
            self.items.push(Task {
                id,
                root,
                parent: parent.map(|i| self.items[i].id.clone()),
                depth: parent.map_or(1, |i| self.items[i].depth + 1),
                owner: step.owner,
                creator: self.me.clone(),
                sponsor: self.me.clone(),
                former: vec![],
                title: step.title,
                context: step.context,
                criteria: step.criteria,
                selection: step.selection,
                state: State::Blocked,
                version: 0,
                created: self.at,
                updated: self.at,
                deps: step.deps,
                result: None,
                evidence: None,
                feedback: None,
                feedback_kind: None,
                offer: None,
                attention: vec![],
            });
        }
        for i in first..self.items.len() {
            let ready = self.ready(i);
            if ready {
                self.items[i].state = State::Ready;
            }
            let who = self.items[i].owner.clone();
            self.event(
                i,
                if parent.is_some() {
                    "delegate"
                } else {
                    "create"
                },
                self.items[i].selection.as_ref().map_or_else(
                    || format!("交由 @{} 持有", who.role),
                    |s| format!("{}；所需技能 {}", s.reason, s.skills.join("、")),
                ),
            )?;
            if ready {
                self.notify(i, who, true);
            }
        }
        Ok(if req.op == "plan" {
            parent.context("缺少父任务")?
        } else {
            first
        })
    }
}
