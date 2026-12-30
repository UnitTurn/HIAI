//! Use only the disposable synthetic profile owned by the task test child.
use super::*;

fn lab(name: &str, case: fn(Lab) -> Result<()>) -> Result<()> {
    if env::var_os("HIAI_TASK_FIXTURE").is_none() {
        let dir = env::temp_dir();
        ensure!(dir.is_absolute(), "temporary directory must be absolute");
        for p in dir.ancestors() {
            let meta = p.symlink_metadata()?;
            ensure!(
                meta.is_dir() && !meta.is_symlink(),
                "unsafe temporary directory"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    meta.file_attributes() & 0x400 == 0,
                    "temporary ancestor is a reparse point"
                );
            }
            for marker in [".git", ".hiai", "team.toml"] {
                ensure!(
                    matches!(p.join(marker).symlink_metadata(), Err(e) if e.kind()==std::io::ErrorKind::NotFound),
                    "use an external temporary directory without project ancestors"
                );
            }
        }
    }
    isolated(&format!("coord_cases::{name}"), case)
}

impl Lab {
    fn coord(&self, who: Option<Peer>, v: Value) -> Result<Value> {
        coord::run(&self.db.root, who, v)
    }
    fn work(&self, from: Option<Peer>, to: &str, owner: Peer) -> Result<Value> {
        let created = task(&self.call(from, new(to))?);
        Ok(task(
            &self.call(Some(owner), change(&created, "start", json!({})))?,
        ))
    }
    fn branch(&self, from: Peer, parent: &Value, to: &str, owner: Peer) -> Result<(Value, Value)> {
        let delegated = self.call(
            Some(from),
            change(
                parent,
                "delegate",
                json!({"to":to,"title":to,"criteria":"check"}),
            ),
        )?;
        let child = task(&delegated);
        let view = self.call(Some(owner), change(&child, "start", json!({})))?;
        let updated = view["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == parent["id"])
            .unwrap();
        Ok((updated.clone(), task(&view)))
    }
}

#[test]
fn project_evidence_survives_only_an_unchanged_trusted_ended_author() -> Result<()> {
    lab(
        "project_evidence_survives_only_an_unchanged_trusted_ended_author",
        |mut lab| {
            let author = Some(lab.c);
            let reader = Some(lab.a);
            let list = json!({"op":"memories"});
            let record = lab.coord(author, note("project", "shared-fact"))?;
            let id = &record["memory"]["id"];
            let mut private = note("role", "private-fact");
            private["role"] = json!("@review");
            lab.coord(author, private)?;
            lab.db.register(lab.c, "ended", "hook")?;
            let page = lab.coord(reader, list.clone())?;
            assert_eq!(page["memories"][0]["text"], "shared-fact");
            assert!(!page.to_string().contains("private-fact"));
            assert!(lab.coord(author, note("project", "additional")).is_err());
            assert!(lab.call(reader, new("@review")).is_err());
            let hidden = |lab: &Lab| -> Result<()> {
                let out = lab.coord(reader, json!({"op":"history","id":id}))?;
                assert_eq!(out["memories"][0]["state"], "stale");
                assert!(!out.to_string().contains("shared-fact"));
                Ok(())
            };
            lab.db.conn.execute(
                "UPDATE peers SET source='cli' WHERE address=?",
                [lab.c.to_string()],
            )?;
            hidden(&lab)?;
            lab.db.register(lab.c, "ended", "hook")?;
            // No installed hooks. An isolated marker enables the normal
            // read-only presence check against a synthetic archived index.
            let index = std::path::PathBuf::from(env::var_os("CODEX_HOME").unwrap());
            fs::create_dir_all(&index)?;
            let state = Connection::open(index.join("state_5.sqlite"))?;
            state.execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY,cwd TEXT,archived INTEGER,
            archived_at INTEGER,attached_thread_parent_id TEXT,agent_path TEXT,thread_source TEXT,
            source TEXT,history_mode TEXT,rollout_path TEXT);
            CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY);",
            )?;
            state.execute(
                "INSERT INTO threads(id,cwd,archived,source,thread_source,history_mode)
            VALUES(?,?,1,'vscode','user','paginated')",
                params![lab.c.id.to_string(), lab.db.root.to_str()],
            )?;
            let hooks = lab.db.root.join(".codex");
            fs::create_dir_all(&hooks)?;
            let path = crate::desktop_project::display(&lab.db.root)?;
            let example = format!("hiai --project \"{path}\" hook codex");
            fs::write(hooks.join("hooks.json"),json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":example}]}]}}).to_string())?;
            assert_eq!(
                crate::codex_status::observe(&lab.db.root, &lab.db.conn, lab.c)?,
                crate::codex_status::Observation::Invalid
            );
            hidden(&lab)?;
            let next = peer(Host::Codex);
            lab.db.register(next, "active", "hook")?;
            crate::native_roles::change(&mut lab.db, "review", Some(next), None)?;
            hidden(&lab)?;
            assert!(
                lab.coord(
                    Some(next),
                    change(&record["memory"], "revoke", json!({"reason":"not mine"}))
                )
                .is_err()
            );
            assert_eq!(lab.count("messages")?, 0);
            Ok(())
        },
    )
}

#[test]
fn pending_invitations_and_previous_owners_never_inherit_a_decision() -> Result<()> {
    lab(
        "pending_invitations_and_previous_owners_never_inherit_a_decision",
        |lab| {
            let (a, b, c, d) = (Some(lab.a), Some(lab.b), Some(lab.c), Some(lab.d));
            let root = lab.work(a, "@dev", lab.b)?;
            let (parent, child) = lab.branch(lab.b, &root, "@review", lab.c)?;
            let req = report(&child, "blocker", "hidden-during-handoff");
            let asked = lab.coord(c, req.clone())?;
            let answer = change(&asked["report"], "answer", json!({"answer":"reply"}));
            let id = asked["report"]["id"].as_str().unwrap();
            assert!(coord::notice_current(&lab.db, id, 1, "dev", lab.b)?.is_some());
            let offered = task(&lab.call(
                b,
                change(
                    &parent,
                    "handoff",
                    json!({"to":"@ops","reason":"transfer","context":"carry-over"}),
                ),
            )?);
            let context = json!({"op":"context","task_id":parent["id"]});
            let peek = lab.coord(d, context.clone())?;
            assert!(peek.to_string().contains("carry-over"));
            assert!(!peek.to_string().contains("hidden-during-handoff"));
            assert!(lab.coord(b, answer.clone()).is_err());
            assert!(coord::notice_current(&lab.db, id, 1, "dev", lab.b)?.is_none());
            lab.call(d, change(&offered, "accept", json!({})))?;
            assert!(lab.coord(d, answer.clone()).is_err());
            assert!(lab.coord(b, answer).is_err());
            assert!(lab.coord(b, context.clone()).is_err());
            assert!(
                !lab.coord(d, context)?
                    .to_string()
                    .contains("hidden-during-handoff")
            );
            let pending = json!({"op":"reports","pending":true});
            assert_eq!(lab.coord(d, pending.clone())?["reports"], json!([]));
            assert_eq!(lab.coord(c, req)?["report"]["state"], "stale");
            let again = lab.coord(c, report(&child, "decision", "new-owner"))?;
            assert_eq!(again["report"]["to"], "ops");
            assert_eq!(lab.coord(d, pending)?["reports"][0]["summary"], "new-owner");
            Ok(())
        },
    )
}

#[test]
fn cursors_page_visible_events_and_do_not_resurrect_overwritten_memory() -> Result<()> {
    lab(
        "cursors_page_visible_events_and_do_not_resurrect_overwritten_memory",
        |lab| {
            let (a, b) = (Some(lab.a), Some(lab.b));
            for body in ["alpha", "beta", "gamma"] {
                lab.coord(a, note("project", body))?;
                let mut hidden = note("role", "private");
                hidden["role"] = json!("@lead");
                lab.coord(a, hidden)?;
            }
            lab.db
                .conn
                .execute("UPDATE hiai_coord_log SET at_ms=100", [])?;
            for op in ["events", "memories"] {
                let first = lab.coord(b, json!({"op":op,"limit":2}))?;
                assert_eq!(first[op].as_array().unwrap().len(), 2);
                assert_eq!(first["has_more"], true);
                let read = json!({"op":op,"after":first["next_after"],"limit":2});
                let second = lab.coord(b, read.clone())?;
                assert_eq!(second, lab.coord(b, read)?);
                assert_eq!(second[op].as_array().unwrap().len(), 1);
                assert_eq!(second["has_more"], false);
                assert!(second[op][0]["seq"].as_i64() > first["next_after"].as_i64());
                assert!(!first.to_string().contains("private"));
            }
            assert!(lab.coord(b, json!({"op":"events","limit":101})).is_err());
            Ok(())
        },
    )
}

fn note(scope: &str, content: &str) -> Value {
    json!({"op":"remember","scope":scope,"title":"decision","source":"synthetic-review","text":content,"key":Uuid::new_v4()})
}

fn report(t: &Value, kind: &str, summary: &str) -> Value {
    json!({"op":"report","kind":kind,"summary":summary,"evidence":"test","task_id":t["id"],
        "version":t["version"],"key":Uuid::new_v4()})
}

#[test]
fn revisions_tombstones_and_grant_isolation() -> Result<()> {
    lab("revisions_tombstones_and_grant_isolation", |lab| {
        let (a, b) = (Some(lab.a), Some(lab.b));
        let list = json!({"op":"memories"});
        assert_eq!(lab.coord(a, list.clone())?["memories"], json!([]));
        assert!(!lab.db.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='hiai_coord_log')",
            [],
            |r| r.get::<_, bool>(0)
        )?);
        let input = note("project", "initial-value");
        let first = lab.coord(a, input.clone())?;
        let original = &first["memory"];
        assert_eq!(lab.coord(a, input.clone())?["duplicate"], true);
        assert_eq!(lab.count("hiai_coord_log")?, 1);
        let mut conflict = input;
        conflict["text"] = json!("different");
        assert!(lab.coord(a, conflict).is_err());
        let revision = change(
            original,
            "revise",
            json!({"title":"updated","text":"changed-value","source":"test-2"}),
        );
        assert!(lab.coord(b, revision.clone()).is_err());
        let updated = lab.coord(a, revision)?;
        assert_eq!(updated["memory"]["version"], 2);
        assert_eq!(
            lab.coord(b, json!({"op":"memories","query":"initial-value"}))?["memories"],
            json!([])
        );
        let history = json!({"op":"history","id":original["id"]});
        let old = lab.coord(b, history.clone())?;
        assert_eq!(old["memories"][0]["state"], "superseded");
        assert_eq!(old["memories"][1]["text"], "changed-value");
        let revoke = change(&updated["memory"], "revoke", json!({"reason":"obsolete"}));
        let gone = lab.coord(None, revoke.clone())?;
        assert_eq!(gone["memory"]["state"], "revoked");
        assert!(gone["memory"]["text"].is_null());
        assert_eq!(lab.coord(None, revoke)?["duplicate"], true);
        let audit = lab.coord(b, history.clone())?;
        assert_eq!(audit["memories"].as_array().unwrap().len(), 3);
        assert!(!audit.to_string().contains("-value"));
        let delta = lab.coord(b, json!({"op":"memories","after":updated["next_after"]}))?;
        assert_eq!(delta["memories"][0]["state"], "revoked");
        let mut forged = note("project", "x");
        forged["role"] = json!("@lead");
        assert!(lab.coord(a, forged).is_err());
        assert!(
            lab.coord(a, json!({"op":"events","actor":"operator"}))
                .is_err()
        );
        assert!(lab.coord(Some(lab.bot), list.clone()).is_err());
        assert_eq!(lab.count("messages")?, 0);
        let profile = Profile::discover()?;
        profile.detach(&lab.db.root)?;
        assert!(lab.coord(a, list.clone()).is_err());
        profile.enroll_project(&lab.db.root)?;
        assert_eq!(lab.coord(b, list)?["memories"], json!([]));
        assert!(lab.coord(b, history).is_err());
        Ok(())
    })
}

#[test]
fn task_layers_and_unicode_budgets_do_not_expand_scope() -> Result<()> {
    lab(
        "task_layers_and_unicode_budgets_do_not_expand_scope",
        |mut lab| {
            let (a, b, c) = (Some(lab.a), Some(lab.b), Some(lab.c));
            let t = lab.work(a, "@dev", lab.b)?;
            let mut personal = note("role", "role-private");
            personal["role"] = json!("@dev");
            assert!(lab.coord(c, personal.clone()).is_err());
            let m = lab.coord(b, personal.clone())?;
            let hist = json!({"op":"history","id":m["memory"]["id"]});
            assert!(lab.coord(None, hist.clone()).is_err());
            assert!(lab.coord(a, hist.clone()).is_err());
            let public = lab.coord(a, note("project", "public-marker"))?;
            let mut linked = note("task", "任务✈细节");
            linked["task_id"] = t["id"].clone();
            assert!(lab.coord(c, linked.clone()).is_err());
            let saved = lab.coord(b, linked)?;
            let fetch = json!({"op":"context","task_id":t["id"],"budget":8000});
            let packet = lab.coord(b, fetch.clone())?;
            assert_eq!(packet["sections"][0]["kind"], "requirements");
            for label in ["role-private", "public-marker", "任务✈细节"] {
                assert!(packet.to_string().contains(label));
            }
            assert!(
                !lab.coord(a, fetch.clone())?
                    .to_string()
                    .contains("role-private")
            );
            assert!(lab.coord(c, fetch.clone()).is_err());
            let muted = lab.coord(c, json!({"op":"memories"}))?;
            assert_eq!(muted["memories"].as_array().unwrap().len(), 1);
            assert!(
                lab.coord(c, json!({"op":"history","id":saved["memory"]["id"]}))
                    .is_err()
            );
            for limit in [1, 8, 57, 8000] {
                let v = lab.coord(b, json!({"op":"context","budget":limit,"task_id":t["id"]}))?;
                let used = v["sections"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|s| {
                        ["text", "title", "source"]
                            .map(|key| s[key].as_str().unwrap().chars().count())
                    })
                    .sum::<usize>();
                assert_eq!(v["used"], used);
                assert!(used <= limit);
                if limit == 1 {
                    assert_eq!(v["partial"], true);
                    assert!(v["omitted"].as_u64().unwrap() > 0);
                }
            }
            assert!(
                lab.coord(b, json!({"op":"context","budget":8001,"task_id":t["id"]}))
                    .is_err()
            );
            let before = packet["next_after"].clone();
            lab.coord(
                a,
                change(&public["memory"], "revoke", json!({"reason":"replaced"})),
            )?;
            let update = lab.coord(b, json!({"op":"context","task_id":t["id"],"after":before}))?;
            assert!(update.to_string().contains("revoked"));
            assert!(
                !update.to_string().contains("public-marker")
                    && !update.to_string().contains("role-private")
            );
            let successor = peer(Host::Agy);
            lab.db.register(successor, "active", "hook")?;
            crate::native_roles::change(&mut lab.db, "dev", Some(successor), None)?;
            assert!(lab.coord(Some(successor), hist).is_err());
            assert!(lab.coord(Some(successor), fetch).is_err());
            let reconnected = lab.coord(Some(successor), json!({"op":"events","after":0}))?;
            assert!(
                !reconnected
                    .to_string()
                    .contains(m["memory"]["id"].as_str().unwrap())
            );
            assert_eq!(lab.count("messages")?, 0);
            Ok(())
        },
    )
}

#[test]
fn direct_reports_and_explicit_rollup_never_forward_grandchild_text() -> Result<()> {
    lab(
        "direct_reports_and_explicit_rollup_never_forward_grandchild_text",
        |lab| {
            let (a, b, c, d) = (Some(lab.a), Some(lab.b), Some(lab.c), Some(lab.d));
            let top = lab.work(a, "@dev", lab.b)?;
            let (parent, mid) = lab.branch(lab.b, &top, "@review", lab.c)?;
            let (mid, leaf) = lab.branch(lab.c, &mid, "@ops", lab.d)?;
            let notices = lab.count("hiai_task_notices")?;
            let v = lab.coord(d, report(&leaf, "progress", "leaf-only"))?;
            assert_eq!(v["notice_ids"], json!([]));
            assert_eq!(v["report"]["to"], "review");
            let leaf_report = v["report"]["id"].clone();
            let query = |t: &Value| json!({"op":"reports","task_id":t["id"]});
            assert!(lab.coord(b, query(&leaf)).is_err());
            assert!(lab.coord(None, query(&leaf)).is_err());
            let mine = lab.coord(c, query(&mid))?;
            assert_eq!(mine["children"][0]["latest"]["id"], leaf_report);
            assert_eq!(mine["task"]["version"], mid["version"]);
            let roll = |t: &Value, id: &Value, summary: &str| {
                json!({"op":"rollup","task_id":t["id"],
            "version":t["version"],"key":Uuid::new_v4(),"items":[id],"summary":summary})
            };
            assert!(lab.coord(b, roll(&parent, &leaf_report, "skip")).is_err());
            let up = lab.coord(c, roll(&mid, &leaf_report, "manager-only"))?;
            assert_eq!(up["report"]["item_count"], 1);
            assert!(!up.to_string().contains("leaf-only"));
            for req in [
                query(&parent),
                json!({"op":"context","task_id":parent["id"]}),
                json!({"op":"events"}),
            ] {
                let out = lab.coord(b, req)?;
                assert!(
                    !out.to_string().contains("leaf-only")
                        && !out.to_string().contains(leaf_report.as_str().unwrap())
                );
            }
            assert!(
                !lab.coord(a, query(&parent))?
                    .to_string()
                    .contains("manager-only")
            );
            let final_report = lab.coord(b, roll(&parent, &up["report"]["id"], "top-only"))?;
            assert_eq!(final_report["report"]["to"], "lead");
            let visible = lab.coord(a, query(&parent))?;
            assert!(
                visible.to_string().contains("top-only")
                    && !visible.to_string().contains("manager-only")
            );
            assert_eq!(lab.count("hiai_task_notices")?, notices);
            assert_eq!(lab.call(b, show(&parent))?["task"]["state"], "working");
            assert!(
                lab.coord(None, report(&parent, "progress", "impersonation"))
                    .is_err()
            );
            assert_eq!(lab.count("messages")?, 0);
            Ok(())
        },
    )
}

#[test]
fn only_current_actionable_reviews_raise_events_and_keep_actual_approval() -> Result<()> {
    lab(
        "only_current_actionable_reviews_raise_events_and_keep_actual_approval",
        |lab| {
            let (a, b, c, d) = (Some(lab.a), Some(lab.b), Some(lab.c), Some(lab.d));
            let t = lab.work(a, "@dev", lab.b)?;
            let offered = task(&lab.call(
                b,
                change(&t, "handoff", json!({"to":"@review","reason":"test"})),
            )?);
            lab.db.conn.execute(
                "UPDATE hiai_tasks SET data=json_set(data,'$.offer.expires_ms',1) WHERE id=?",
                [t["id"].as_str().unwrap()],
            )?;
            let submitted =
                task(&lab.call(b, change(&offered, "submit", json!({"result":"ready"})))?);
            let events = lab.coord(a, json!({"op":"events"}))?;
            let rows = events["events"].as_array().unwrap();
            assert!(
                rows.iter()
                    .any(|r| r["kind"] == "task.expired" && r["action"] == false)
            );
            assert_eq!(rows.iter().filter(|r| r["action"] == true).count(), 1);
            assert!(
                rows.iter()
                    .any(|r| r["kind"] == "task.submit" && r["action"] == true)
            );
            let done = task(&lab.call(None, change(&submitted, "approve", json!({})))?);
            assert_ne!(done["reviewer"], "lead");
            for op in ["context", "reports"] {
                let meta = lab.coord(b, json!({"op":op,"task_id":t["id"]}))?;
                assert_eq!(meta["task"]["reviewer"], done["reviewer"]);
            }
            let root = lab.work(a, "@dev", lab.b)?;
            let (parent, child) = lab.branch(lab.b, &root, "@review", lab.c)?;
            let pending = task(&lab.call(
                b,
                change(&parent, "handoff", json!({"to":"@ops","reason":"test"})),
            )?);
            lab.call(c, change(&child, "submit", json!({"result":"second"})))?;
            let frozen = lab.coord(b, json!({"op":"events"}))?;
            assert!(
                frozen["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["id"] == child["id"]
                        && r["kind"] == "task.submit"
                        && r["action"] == false)
            );
            lab.call(d, change(&pending, "accept", json!({})))?;
            let current = lab.coord(d, json!({"op":"events"}))?;
            assert!(
                current["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["id"] == child["id"]
                        && r["kind"] == "task.reviewer_changed"
                        && r["action"] == true)
            );
            Ok(())
        },
    )
}

#[test]
fn rework_keeps_evidence_without_reopening_prior_actions() -> Result<()> {
    lab(
        "rework_keeps_evidence_without_reopening_prior_actions",
        |lab| {
            let (a, b) = (Some(lab.a), Some(lab.b));
            let t = lab.work(a, "@dev", lab.b)?;
            let resolved = lab.coord(b, report(&t, "decision", "first"))?["report"].clone();
            lab.coord(a, change(&resolved, "answer", json!({"answer":"saved"})))?;
            let unresolved = lab.coord(b, report(&t, "blocker", "old"))?["report"].clone();
            let sent = task(&lab.call(b, change(&t, "submit", json!({"result":"first pass"})))?);
            let revised =
                task(&lab.call(a, change(&sent, "rework", json!({"reason":"follow-up"})))?);
            assert_eq!(
                lab.coord(a, json!({"op":"reports","pending":true}))?["reports"],
                json!([])
            );
            assert!(
                lab.coord(a, change(&unresolved, "answer", json!({"answer":"late"})))
                    .is_err()
            );
            let visible = lab.coord(b, json!({"op":"reports","task_id":t["id"]}))?;
            assert_eq!(visible["reports"][0]["answer"], "saved");
            assert_eq!(visible["reports"][1]["state"], "stale");
            assert!(visible["reports"][1]["summary"].is_null());
            assert!(
                coord::notice_current(&lab.db, resolved["id"].as_str().unwrap(), 2, "dev", lab.b)?
                    .is_none()
            );
            assert!(
                coord::notice_current(
                    &lab.db,
                    unresolved["id"].as_str().unwrap(),
                    1,
                    "lead",
                    lab.a
                )?
                .is_none()
            );
            let fresh = lab.coord(b, report(&revised, "decision", "new"))?;
            assert_eq!(fresh["report"]["state"], "open");
            assert_eq!(
                lab.coord(a, json!({"op":"reports","pending":true}))?["reports"][0]["id"],
                fresh["report"]["id"]
            );
            Ok(())
        },
    )
}

#[test]
fn single_question_and_concurrent_answer_commit_with_intent() -> Result<()> {
    lab(
        "single_question_and_concurrent_answer_commit_with_intent",
        |lab| {
            let (a, b) = (Some(lab.a), Some(lab.b));
            let t = lab.work(a, "@dev", lab.b)?;
            let id = t["id"].as_str().unwrap();
            let before = lab.count("hiai_coord_log")?;
            let q = report(&t, "decision", "need-input");
            lab.db.conn.execute_batch(
                "CREATE TRIGGER prevent_notice BEFORE INSERT ON hiai_task_notices
            BEGIN SELECT RAISE(ABORT,'synthetic rollback'); END;",
            )?;
            assert!(lab.coord(b, q.clone()).is_err());
            lab.db.conn.execute_batch("DROP TRIGGER prevent_notice")?;
            assert_eq!(lab.count("hiai_coord_log")?, before);
            let asked = lab.coord(b, q.clone())?;
            assert_eq!(asked["notice_ids"].as_array().unwrap().len(), 1);
            assert_eq!(lab.coord(b, q)?["duplicate"], true);
            assert!(lab.coord(b, report(&t, "blocker", "repeat")).is_err());
            let rid = asked["report"]["id"].as_str().unwrap();
            assert_eq!(
                coord::notice_current(&lab.db, rid, 1, "lead", lab.a)?.as_deref(),
                Some(id)
            );
            let pending = json!({"op":"reports","pending":true});
            assert_eq!(lab.coord(a, pending.clone())?["reports"][0]["id"], rid);
            assert_eq!(lab.coord(b, pending.clone())?["reports"], json!([]));
            let answer = || change(&asked["report"], "answer", json!({"answer":"decision"}));
            assert!(lab.coord(None, answer()).is_err());
            assert!(lab.coord(b, answer()).is_err());
            let (left, right) = (answer(), answer());
            let root = &lab.db.root;
            let gate = std::sync::Barrier::new(2);
            let race = |v| {
                gate.wait();
                coord::run(root, a, v)
            };
            let (x, y) = std::thread::scope(|s| {
                let side = s.spawn(|| race(left.clone()));
                let y = race(right.clone());
                (side.join().unwrap(), y)
            });
            let won = match (x, y) {
                (Ok(_), Err(_)) => left,
                (Err(_), Ok(_)) => right,
                _ => panic!("exactly one answer must commit"),
            };
            let repeated = lab.coord(a, won)?;
            assert_eq!(repeated["duplicate"], true);
            assert_eq!(repeated["notice_ids"], json!([]));
            assert!(coord::notice_current(&lab.db, rid, 1, "lead", lab.a)?.is_none());
            assert_eq!(
                coord::notice_current(&lab.db, rid, 2, "dev", lab.b)?.as_deref(),
                Some(id)
            );
            assert_eq!(lab.coord(a, pending)?["reports"], json!([]));
            assert_eq!(lab.count("hiai_coord_log")?, before + 2);
            let events = lab.coord(b, json!({"op":"events","after":asked["next_after"]}))?;
            assert_eq!(events["events"][0]["kind"], "answer");
            assert_eq!(events["events"][0]["action"], true);
            assert_eq!(
                lab.coord(b, json!({"op":"events","after":events["next_after"]}))?["events"],
                json!([])
            );
            assert_eq!(lab.call(a, show(&t))?["task"]["version"], t["version"]);
            Ok(())
        },
    )
}
