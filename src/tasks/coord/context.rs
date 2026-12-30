use super::*;

struct Section {
    rank: u8,
    layer: &'static str,
    kind: String,
    id: String,
    seq: i64,
    title: String,
    source: String,
    text: String,
}

impl Section {
    fn render(&self, left: &mut usize) -> Value {
        // Meter every user-controlled string in the section, not UTF-8 bytes
        // or escaped JSON length. Always leave room for the actual content.
        let mut cut = false;
        let mut take = |s: &str| {
            let chars = s.chars().take(*left).collect::<String>();
            *left -= chars.chars().count();
            cut |= chars.len() < s.len();
            chars
        };
        let text = take(&self.text);
        let title = take(&self.title);
        let source = take(&self.source);
        json!({"layer":self.layer,"kind":self.kind,"id":self.id,"seq":self.seq,
            "title":title,"source":source,"text":text,"truncated":cut})
    }
}

impl Session<'_> {
    pub(super) fn context(&self, req: &Query<'_>, out: &mut Value) -> Result<()> {
        let budget = input::number(req.value, "budget", 2400, 1, 8000)? as usize;
        let id = req.task_id()?;
        let i = self.flow.find(id).context("任务不可见")?;
        let task = &self.flow.items[i];
        let owner = task.owner == self.flow.me;
        let invited = self.flow.pending(i).is_some_and(|o| o.to == self.flow.me);
        ensure!(
            !self.flow.stale(i) && (self.direct(i) || invited),
            "当前无权读取该任务上下文"
        );
        let mut parts = Vec::new();
        parts.push(Section {
            rank: 0,
            layer: "task",
            kind: "requirements".into(),
            id: id.into(),
            seq: 0,
            title: task.title.clone(),
            source: task.creator.role.clone(),
            text: format!("{}\n{}\n{}", task.title, task.criteria, task.context)
                .trim_end()
                .to_owned(),
        });
        if let Some(o) = self.flow.pending(i)
            && (owner || invited)
        {
            parts.push(Section {
                rank: 1,
                layer: "task",
                kind: "handoff".into(),
                id: id.into(),
                seq: 0,
                title: "移交邀请".into(),
                source: task.owner.role.clone(),
                text: format!("{}\n{}", o.reason, o.context),
            });
        }
        if self.direct(i) {
            if let Some(reason) = &task.feedback {
                parts.push(Section {
                    rank: 1,
                    layer: "task",
                    kind: task.feedback_kind.clone().unwrap_or_default(),
                    id: id.into(),
                    seq: 0,
                    title: "最近反馈".into(),
                    source: task.title.clone(),
                    text: reason.clone(),
                });
            }
            if let Some(result) = &task.result {
                parts.push(Section {
                    rank: 2,
                    layer: "task",
                    kind: "result".into(),
                    id: id.into(),
                    seq: 0,
                    title: "当前交付".into(),
                    source: task.owner.role.clone(),
                    text: format!("{}\n{}", result, task.evidence.as_deref().unwrap_or("")),
                });
            }
        }
        // A reviewer sees the direct report, not the team's entire subtree.
        if owner {
            for (j, t) in self.flow.items.iter().enumerate() {
                let dependency = task.deps.contains(&t.id);
                let child = t.parent.as_deref() == Some(id);
                if t.state == State::Done && !self.flow.stale(j) && (dependency || child) {
                    parts.push(Section {
                        rank: if dependency { 2 } else { 4 },
                        layer: if dependency { "dependency" } else { "child" },
                        kind: "result".into(),
                        id: t.id.clone(),
                        seq: 0,
                        title: t.title.clone(),
                        source: t.owner.role.clone(),
                        text: format!(
                            "{}\n{}",
                            t.result.as_deref().unwrap_or(""),
                            t.evidence.as_deref().unwrap_or("")
                        ),
                    });
                }
            }
        }
        let mut watermark = req.after;
        let mut count = parts.len();
        // A bounded top-N buffer keeps long-lived projects from copying a
        // whole library into the context packet. Queries only visit heads.
        self.walk(None, None, req.after, true, |row| {
            let section = match row.family.as_str() {
                "memory" => {
                    let m: Memory = row.decode()?;
                    if !self.visible_memory(&row, &m) {
                        return Ok(true);
                    }
                    let (rank, layer) = match m.scope.as_str() {
                        "project" => (7, "project"),
                        "role" if m.for_role(&self.flow.me) => (6, "role"),
                        "task" if row.task.as_deref() == Some(id) => (5, "task"),
                        _ => return Ok(true),
                    };
                    let state = self.memory_state(&row, &m);
                    let active = state == "active";
                    Section {
                        rank: if active { rank } else { 1 },
                        layer,
                        kind: if active {
                            "memory".to_owned()
                        } else {
                            state.into()
                        },
                        id: row.id,
                        seq: row.seq,
                        title: if active { m.title } else { String::new() },
                        source: if active { m.source } else { String::new() },
                        text: if active { m.text } else { String::new() },
                    }
                }
                "report" => {
                    let Some(j) = row.task.as_deref().and_then(|id| self.flow.find(id)) else {
                        return Ok(true);
                    };
                    if j != i && !(owner && self.flow.items[j].parent.as_deref() == Some(id)) {
                        return Ok(true);
                    }
                    let r: Report = row.decode()?;
                    if !self.sees_report(j, &r) {
                        return Ok(true);
                    }
                    let state = self.report_state(j, &r)?;
                    let stale = state == "stale";
                    let mut summary = String::new();
                    if !stale {
                        summary.push_str(&r.summary);
                        if !r.evidence.is_empty() {
                            summary.push_str(&format!("\n依据\n{}", r.evidence));
                        }
                        if let Some(answer) = r.answer {
                            summary.push_str(&format!("\n答复\n{answer}"));
                        }
                    }
                    Section {
                        rank: if state == "open" { 1 } else { 3 },
                        layer: "report",
                        kind: if stale { "stale".into() } else { r.kind },
                        id: row.id,
                        seq: row.seq,
                        title: self.flow.items[j].title.clone(),
                        source: r.author.role,
                        text: summary,
                    }
                }
                "task" if row.task.as_deref() == Some(id) => {
                    watermark = watermark.max(row.seq);
                    return Ok(true);
                }
                _ => return Ok(true),
            };
            watermark = watermark.max(section.seq);
            count += 1;
            parts.push(section);
            if parts.len() > 128 {
                prioritize(&mut parts);
                parts.truncate(96);
            }
            Ok(true)
        })?;
        prioritize(&mut parts);
        let mut remaining = budget;
        let mut sections = Vec::new();
        let total = count;
        let mut truncated = false;
        for section in parts.iter().take(64) {
            if remaining == 0 {
                break;
            }
            let v = section.render(&mut remaining);
            truncated |= v["truncated"] == true;
            sections.push(v);
        }
        let mut meta = self.task_view(i)?;
        if !self.direct(i) {
            meta["allowed"] = json!(["context"]);
        }
        out["task"] = meta;
        out["omitted"] = json!(total.saturating_sub(sections.len()));
        out["partial"] = json!(truncated || total > sections.len());
        out["sections"] = Value::Array(sections);
        out["budget"] = json!(budget);
        out["used"] = json!(budget - remaining);
        out["next_after"] = json!(watermark);
        Ok(())
    }
}

fn prioritize(values: &mut [Section]) {
    values.sort_by_key(|v| (v.rank, std::cmp::Reverse(v.seq)));
}
