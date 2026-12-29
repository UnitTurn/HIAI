use super::*;

impl Entry {
    fn used(&self) -> usize {
        self.load + self.reserved
    }
    pub(super) fn supported(&self) -> bool {
        !self.pin.managed && matches!(self.host, "codex" | "agy")
    }
    pub(super) fn editable(&self, me: &Pin) -> bool {
        self.supported() && self.eligible && (me.operator() || me == &self.pin)
    }
    fn remaining(&self) -> usize {
        self.card
            .capacity
            .map_or(usize::MAX, |n| usize::from(n).saturating_sub(self.used()))
    }
    fn status(&self) -> &'static str {
        if !self.supported() {
            "unsupported"
        } else if !self.eligible {
            "offline"
        } else if !self.card.available {
            "paused"
        } else if self.remaining() == 0 {
            "full"
        } else {
            "available"
        }
    }
    pub(super) fn admit(&self, replacing: bool) -> Result<()> {
        ensure!(self.eligible, "目标角色未就绪或绑定已失效");
        ensure!(self.card.available, "目标角色已暂停接收新工作");
        let used = self.used().saturating_sub(usize::from(replacing));
        ensure!(
            self.card.capacity.is_none_or(|n| used < usize::from(n)),
            "目标角色已达容量上限"
        );
        Ok(())
    }
    fn matches(&self, skills: &[String]) -> bool {
        skills.iter().all(|s| self.card.skills.contains(s))
    }
    fn explain(&self, me: &Pin, skills: &[String], excluded: bool) -> String {
        if &self.pin == me {
            return "排除本人".into();
        }
        if excluded {
            return "已排除或已选中".into();
        }
        match self.status() {
            "unsupported" => "仅支持明确选择的现有任务模式，不参与自动匹配".into(),
            "offline" => "角色离线或绑定不可用".into(),
            "paused" => "已暂停接收新工作".into(),
            "full" => "当前负载和预留已达容量".into(),
            _ if !self.matches(skills) => {
                let missing = skills
                    .iter()
                    .filter(|s| !self.card.skills.contains(*s))
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                format!("缺少技能 {}", missing.join("、"))
            }
            _ if skills.is_empty() => "可按已声明技能匹配".into(),
            _ => format!("符合全部技能，当前占用 {} 项", self.used()),
        }
    }
}

impl Pool {
    pub(super) fn index(&self, role: &str) -> Result<usize> {
        let role = role.strip_prefix('@').context("请指定准确的 @角色代号")?;
        self.entries
            .iter()
            .position(|e| e.pin.role == role)
            .context("目标角色不在当前团队")
    }

    pub(crate) fn transfer(&self, target: &Pin, replacing: bool) -> Result<()> {
        self.entries
            .iter()
            .find(|e| &e.pin == target)
            .context("移交目标已变化")?
            .admit(replacing)
    }

    fn eligible(&self, index: usize, skills: &[String], exclude: &HashSet<usize>) -> bool {
        let e = &self.entries[index];
        e.pin != self.actor
            && !exclude.contains(&index)
            && e.status() == "available"
            && e.matches(skills)
    }

    pub(super) fn ranked(&self, skills: &[String], exclude: &HashSet<usize>) -> Vec<usize> {
        let mut picks = (0..self.entries.len())
            .filter(|&i| self.eligible(i, skills, exclude))
            .collect::<Vec<_>>();
        picks.sort_by_key(|&i| (self.entries[i].used(), self.entries[i].pin.role.as_str()));
        picks
    }

    pub(super) fn shortage(
        &self,
        skills: &[String],
        count: usize,
        exclude: &HashSet<usize>,
    ) -> String {
        let n = self.ranked(skills, exclude).len();
        if n > 0 {
            return format!(
                "需要 {count} 位成员，当前只有 {n} 位同时满足技能与可用容量，未部分指派"
            );
        }
        let relevant = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, e)| e.pin != self.actor && !exclude.contains(i) && e.supported());
        if !relevant.clone().any(|(_, e)| e.matches(skills)) {
            return "没有其他桌面成员声明了全部所需技能，请核对能力卡或手动指定".into();
        }
        "符合技能的成员已满、暂停或绑定不可用，请查看成员原因".into()
    }

    pub(super) fn view(
        &self,
        skills: &[String],
        count: usize,
        exclude: &HashSet<usize>,
        duplicate: bool,
    ) -> Value {
        let mut selected = Vec::new();
        let reason = if count == 0 {
            String::new()
        } else {
            let ranked = self.ranked(skills, exclude);
            if ranked.len() < count {
                self.shortage(skills, count, exclude)
            } else {
                selected.extend(
                    ranked[..count]
                        .iter()
                        .map(|&i| self.entries[i].pin.role.as_str()),
                );
                "全部技能匹配，优先在办和预留总数较少者，同数按角色代号排序。写入时重新选择"
                    .to_owned()
            }
        };
        let members=self.entries.iter().enumerate().map(|(i,e)|json!({
            "role":e.pin.role,"title":e.title,"host":e.host,"mode":if e.pin.managed {"managed"} else {"native"},
            "eligible":e.eligible && e.supported(),"skills":e.card.skills,"capacity":e.card.capacity,
            "available":e.card.available,"load":e.load,"reserved":e.reserved,"summary":e.card.summary,
            "version":e.version,"editable":e.editable(&self.actor),"selectable":self.eligible(i,skills,exclude),
            "status":e.status(),"reason":e.explain(&self.actor,skills,exclude.contains(&i))
        })).collect::<Vec<_>>();
        json!({"actor":self.actor.role,"members":members,"selected":selected,"reason":reason,"duplicate":duplicate})
    }

    // First reserve explicit assignments. For each automatic step, take the
    // best-ranked candidate that leaves a complete matching for the tail.
    // This prevents a flexible early task from consuming the only specialist.
    pub(crate) fn assignments(
        &mut self,
        steps: &[&Value],
    ) -> Result<Vec<(Pin, Option<Selection>)>> {
        ensure!((1..=16).contains(&steps.len()), "每批需要 1 至 16 个步骤");
        let mut result = vec![None; steps.len()];
        let mut automatic = Vec::new();
        for (index, v) in steps.iter().enumerate() {
            let to = v["to"].as_str().context("请填写 @角色或 auto")?;
            if to == "auto" {
                ensure!(!self.actor.managed, "托管决策必须明确指定目标角色");
                let skills: Vec<String> = serde_json::from_value(v["skills"].clone())
                    .map_err(|_| anyhow::anyhow!("自动选人需要 skills 字符串数组"))?;
                ensure!(!skills.is_empty(), "自动选人需要至少一项技能");
                automatic.push((index, normalize(&skills)?));
            } else {
                ensure!(
                    v.get("skills").is_none(),
                    "手动指定和按技能选人不能同时使用"
                );
                let i = self.index(to)?;
                let e = &mut self.entries[i];
                e.admit(false)?;
                e.load += 1;
                result[index] = Some((e.pin.clone(), None));
            }
        }
        let exclude = HashSet::new();
        for (position, (index, skills)) in automatic.iter().enumerate() {
            let ranked = self.ranked(skills, &exclude);
            ensure!(!ranked.is_empty(), "{}", self.shortage(skills, 1, &exclude));
            for i in ranked {
                self.entries[i].load += 1;
                if self.feasible(&automatic[position + 1..]) {
                    let e = &self.entries[i];
                    let reason = format!(
                        "选择 @{}，满足全部技能，分配前占用 {} 项，按负载及角色代号排序并保留后续步骤所需容量",
                        e.pin.role,
                        e.used() - 1
                    );
                    result[*index] = Some((
                        e.pin.clone(),
                        Some(Selection {
                            skills: skills.clone(),
                            reason,
                        }),
                    ));
                    break;
                }
                self.entries[i].load -= 1;
            }
            ensure!(
                result[*index].is_some(),
                "计划技能组合与剩余容量无法同时满足，整批未分配"
            );
        }
        result
            .into_iter()
            .map(|v| v.context("选人结果不完整"))
            .collect()
    }

    fn feasible(&self, tail: &[(usize, Vec<String>)]) -> bool {
        if tail.is_empty() {
            return true;
        }
        // Each of at most eight seats contributes at most sixteen slots.
        // A single augmenting path per outstanding step suffices.
        let mut slots = Vec::new();
        for e in &self.entries {
            if e.pin != self.actor && e.status() == "available" {
                slots.extend(std::iter::repeat_n(e, e.remaining().min(tail.len())));
            }
        }
        if slots.len() < tail.len() {
            return false;
        }
        let mut assigned = vec![None; slots.len()];
        (0..tail.len()).all(|step| {
            augment(
                step,
                tail,
                &slots,
                &mut assigned,
                &mut vec![false; slots.len()],
            )
        })
    }
}

fn augment(
    step: usize,
    tail: &[(usize, Vec<String>)],
    slots: &[&Entry],
    assigned: &mut [Option<usize>],
    seen: &mut [bool],
) -> bool {
    for (slot, entry) in slots.iter().enumerate() {
        if seen[slot] || !entry.matches(&tail[step].1) {
            continue;
        }
        seen[slot] = true;
        if assigned[slot].is_none_or(|prev| augment(prev, tail, slots, assigned, seen)) {
            assigned[slot] = Some(step);
            return true;
        }
    }
    false
}
