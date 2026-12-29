use super::*;

pub(super) struct Group {
    id: String,
    title: String,
    state: String,
    creator: String,
    task: Option<String>,
    version: i64,
    created: i64,
    updated: i64,
    expires: i64,
    last: i64,
    cursor: i64,
    members: Vec<Pin>,
    asked: Vec<String>,
}

impl Group {
    pub fn create(s: &Scope<'_>, req: &Request<'_>) -> Result<String> {
        let title = req.text("title", 160, true)?;
        let ttl = req.number("ttl_seconds", 86400, 1, 604800)?;
        let task = if req.value.get("task_id").is_some() {
            let id = input::id(req.text("task_id", 36, true)?)?;
            ensure!(
                tasks::can_link(s.db, s.grant, s.actor, id).unwrap_or(false),
                "任务不可见或已失效"
            );
            Some(id)
        } else {
            None
        };
        let room = Uuid::new_v4().to_string();
        s.db.conn.execute(
            "INSERT INTO hiai_discussions
            (id,grant_id,title,creator,state,task_id,version,created_ms,updated_ms,expires_ms)
            VALUES(?,?,?,?,'open',?,1,?,?,?)",
            params![
                room,
                s.grant,
                title,
                s.me.role,
                task,
                s.at,
                s.at,
                s.at + ttl * 1000
            ],
        )?;
        storage::add(&s.db.conn, &room, &s.me, 0)?;
        storage::invite(s, req, &room, std::slice::from_ref(&s.me))?;
        Ok(room)
    }

    pub fn find(s: &Scope<'_>, id: &str) -> Result<Option<Self>> {
        let Some(mut g) = s
            .db
            .conn
            .query_row(
                "SELECT g.title,g.state,g.creator,g.task_id,g.version,g.created_ms,g.updated_ms,
                g.expires_ms,g.last_seq,m.cursor FROM hiai_discussions g
             JOIN hiai_discuss_members m ON m.room=g.id WHERE g.grant_id=? AND g.id=?
             AND m.role=? AND m.address=? AND m.binding=?",
                params![s.grant, id, s.me.role, s.me.address, s.me.binding],
                |r| {
                    Ok(Self {
                        id: id.to_owned(),
                        title: r.get(0)?,
                        state: r.get(1)?,
                        creator: r.get(2)?,
                        task: r.get(3)?,
                        version: r.get(4)?,
                        created: r.get(5)?,
                        updated: r.get(6)?,
                        expires: r.get(7)?,
                        last: r.get(8)?,
                        cursor: r.get(9)?,
                        members: vec![],
                        asked: vec![],
                    })
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        if g.state == "open" && g.expires <= s.at {
            g.state = "expired".into();
        }
        let mut st = s.db.conn.prepare(
            "SELECT role,address,binding,asked_seq IS NOT NULL
            FROM hiai_discuss_members WHERE room=? ORDER BY slot",
        )?;
        let mut rows = st.query([id])?;
        while let Some(r) = rows.next()? {
            let role: String = r.get(0)?;
            if r.get::<_, bool>(3)? {
                g.asked.push(role.clone());
            }
            g.members.push(Pin {
                role,
                address: r.get(1)?,
                binding: r.get(2)?,
                managed: false,
            });
        }
        ensure!(
            g.members.len() <= 9 && g.members.first().is_some_and(|p| p.role == g.creator),
            "讨论成员记录无效"
        );
        Ok(Some(g))
    }

    pub fn load(s: &Scope<'_>, id: &str) -> Result<Self> {
        Self::find(s, id)?.context("讨论不存在或当前身份无权访问")
    }

    pub fn active(&self, s: &Scope<'_>) -> bool {
        self.state == "open" && self.members.first().is_some_and(|p| s.team.valid(p))
    }

    fn can_ask(&self, s: &Scope<'_>, p: &Pin) -> bool {
        !p.operator() && *p != s.me && !self.asked.contains(&p.role) && s.team.valid(p)
    }

    fn allowed(&self, s: &Scope<'_>) -> Vec<&'static str> {
        let mut ops = vec!["read", "ack"];
        if !self.active(s) {
            return ops;
        }
        ops.push("post");
        if self.creator == s.me.role {
            if self.members.iter().filter(|p| !p.operator()).count() < 8 {
                ops.push("invite")
            }
            ops.extend(["archive", "close"]);
        }
        if !self.asked.contains(&s.me.role) && self.members.iter().any(|p| self.can_ask(s, p)) {
            ops.push("request");
        }
        ops
    }

    pub fn change(&self, s: &Scope<'_>, req: &Request<'_>) -> Result<Vec<String>> {
        ensure!(
            req.value["version"].as_i64() == Some(self.version),
            "讨论版本已变化，请重新查看"
        );
        ensure!(
            self.allowed(s).contains(&req.op),
            "讨论已结束、无可询问对象或当前成员无此权限"
        );
        if req.op == "ack" {
            let through = req.value["through"]
                .as_i64()
                .filter(|n| (self.cursor..=self.last).contains(n))
                .context("签收序号必须在本人已读位置和最新发言之间")?;
            s.db.conn.execute(
                "UPDATE hiai_discuss_members SET cursor=?
                WHERE room=? AND role=? AND address=? AND binding=?",
                params![through, self.id, s.me.role, s.me.address, s.me.binding],
            )?;
            return Ok(vec![]);
        }
        let version = self.version.checked_add(1).context("讨论版本超过上限")?;
        let mut last = self.last;
        let mut state = "open";
        let mut ids = vec![];
        match req.op {
            "invite" => storage::invite(s, req, &self.id, &self.members)?,
            "post" | "request" => {
                let text = req.text("text", 4000, true)?;
                last = last.checked_add(1).context("发言序号超过上限")?;
                let mut targets = vec![];
                if req.op == "request" {
                    let names = req.names("targets", 3)?;
                    ensure!(!names.is_empty(), "请明确指定 1 至 3 位组内角色");
                    for name in names {
                        let role = name
                            .strip_prefix('@')
                            .context("征询对象须为准确的 @角色名")?;
                        let pin = self
                            .members
                            .iter()
                            .find(|p| p.role == role && self.can_ask(s, p))
                            .context("不能向自己、组外、已询问或失效的角色发起征询")?;
                        ensure!(
                            s.db.conn.execute(
                                "UPDATE hiai_discuss_members SET asked_seq=?
                            WHERE room=? AND role=? AND asked_seq IS NULL",
                                params![last, self.id, role]
                            )? == 1,
                            "同一成员在本组只可被征询一次"
                        );
                        let peer: Peer = pin.address.parse()?;
                        ids.push(task_io::enqueue_discussion(
                            &s.db.conn,
                            s.grant,
                            &self.id,
                            version,
                            role,
                            peer,
                            &pin.binding,
                        )?);
                        targets.push(role.to_owned());
                    }
                }
                s.db.conn.execute(
                    "INSERT INTO hiai_discuss_posts
                    (room,seq,version,author,text,created_ms,targets) VALUES(?,?,?,?,?,?,?)",
                    params![
                        self.id,
                        last,
                        version,
                        s.me.role,
                        text,
                        s.at,
                        serde_json::to_string(&targets)?
                    ],
                )?;
            }
            "archive" => {
                state = "archived";
                let summary = req.text("conclusion", 4000, true)?;
                let differences = req.text("disagreements", 4000, false)?;
                let next = req.text("next_steps", 4000, false)?;
                s.db.conn.execute("UPDATE hiai_discussions SET conclusion=?,disagreements=?,next_steps=? WHERE id=?",
                    params![summary,differences,next,self.id])?;
            }
            "close" => state = "closed",
            _ => anyhow::bail!("未知讨论操作"),
        }
        ensure!(
            s.db.conn.execute(
                "UPDATE hiai_discussions SET version=?,last_seq=?,state=?,updated_ms=?
            WHERE id=? AND grant_id=? AND version=? AND state='open'",
                params![version, last, state, s.at, self.id, s.grant, self.version]
            )? == 1,
            "讨论已变化"
        );
        Ok(ids)
    }

    pub fn view(&self, s: &Scope<'_>, detail: bool) -> Result<Value> {
        let unread: i64 = s.db.conn.query_row(
            "SELECT count(*) FROM hiai_discuss_posts
            WHERE room=? AND seq>? AND author<>?",
            params![self.id, self.cursor, s.me.role],
            |r| r.get(0),
        )?;
        let task = self
            .task
            .as_ref()
            .filter(|id| tasks::can_link(s.db, s.grant, s.actor, id).unwrap_or(false));
        let mut view = json!({"id":self.id,"title":self.title,"creator":self.creator,"state":self.state,
            "created_ms":self.created,"updated_ms":self.updated,"expires_ms":self.expires,"task_id":task,
            "version":self.version,"last_seq":self.last,"read_through":self.cursor,"unread":unread,
            "members":self.members.iter().map(|p|&p.role).collect::<Vec<_>>(),"asked":self.asked,
            "allowed":self.allowed(s),"conclusion":null,"disagreements":null,"next_steps":null});
        if detail && self.state == "archived" {
            let (summary, differences, next): (String, String, String) = s.db.conn.query_row(
                "SELECT conclusion,disagreements,next_steps FROM hiai_discussions WHERE id=?",
                [&self.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            view["conclusion"] = json!(summary);
            view["disagreements"] = json!(differences);
            view["next_steps"] = json!(next);
        }
        Ok(view)
    }

    pub fn page(&self, s: &Scope<'_>, req: &Request<'_>, result: &mut Value) -> Result<()> {
        let (after, limit) = if req.op == "read" {
            (
                req.number("after", self.cursor, 0, self.last)?,
                req.number("limit", 50, 1, 100)?,
            )
        } else {
            ((self.last - 50).max(0), 50)
        };
        let mut st = s.db.conn.prepare(
            "SELECT seq,author,text,targets,created_ms FROM hiai_discuss_posts
            WHERE room=? AND seq>? ORDER BY seq LIMIT ?",
        )?;
        let mut rows = st.query(params![self.id, after, limit])?;
        let mut items = Vec::new();
        let mut next = after;
        while let Some(r) = rows.next()? {
            next = r.get(0)?;
            let targets: Vec<String> = serde_json::from_str(&r.get::<_, String>(3)?)?;
            items.push(json!({"seq":next,"author":r.get::<_,String>(1)?,"text":r.get::<_,String>(2)?,
                "kind":if targets.is_empty(){"post"}else{"request"},"targets":targets,"created_ms":r.get::<_,i64>(4)?}));
        }
        result["messages"] = Value::Array(items);
        result["next_after"] = json!(next);
        result["has_more"] = json!(next < self.last);
        Ok(())
    }

    pub fn outstanding(&self, s: &Scope<'_>, version: i64) -> Result<bool> {
        let sender=s.db.conn.query_row(
            "SELECT p.author FROM hiai_discuss_posts p JOIN hiai_discuss_members m ON m.room=p.room
             WHERE p.room=? AND p.version=? AND p.seq=m.asked_seq AND m.role=? AND m.cursor<p.seq
             AND p.author<>m.role AND EXISTS(SELECT 1 FROM json_each(p.targets) WHERE value=m.role)",
            params![self.id,version,s.me.role],|r|r.get::<_,String>(0)).optional()?;
        Ok(sender.is_some_and(|role| {
            self.members
                .iter()
                .any(|p| p.role == role && s.team.valid(p))
        }))
    }
}
