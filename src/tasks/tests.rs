//! In-process policy checks and a completely disposable task project.
use super::*;
mod coord_cases;
mod direct_cases;

#[test]
fn reject_identity_and_unversioned_mutations() {
    for input in [
        json!({"op":"list","actor":"operator"}),
        json!({"op":"create","key":"k","version":1}),
        json!({"op":"submit","id":Uuid::new_v4(),"key":"k","result":"done"}),
        json!({"op":"accept","id":Uuid::new_v4(),"version":1,"key":"k","to":"@other"}),
        json!({"op":"plan","id":Uuid::new_v4(),"version":0,"key":"k","steps":[]}),
        json!({"op":"create","key":"invalid key"}),
    ] {
        assert!(Request::parse(&input).is_err());
    }
}

#[test]
fn approved_by_is_historical_but_pending_review_follows_the_parent() -> Result<()> {
    isolated(
        "approved_by_is_historical_but_pending_review_follows_the_parent",
        |lab| {
            let (lead, dev, review, ops) = (Some(lab.a), Some(lab.b), Some(lab.c), Some(lab.d));
            let root = task(&lab.call(lead, new("@dev"))?);
            let started = task(&lab.call(dev, change(&root, "start", json!({})))?);
            let plan = lab.call(
                dev,
                change(
                    &started,
                    "plan",
                    json!({"steps":[
                        {"ref":"first","title":"approved","criteria":"one","to":"@review"},
                        {"ref":"second","title":"pending","criteria":"two","to":"@review"}
                    ]}),
                ),
            )?;
            let deliver = |title: &str| -> Result<Value> {
                let child = named(&plan, title);
                let active = task(&lab.call(review, change(&child, "start", json!({})))?);
                Ok(task(&lab.call(
                    review,
                    change(&active, "submit", json!({"result":title})),
                )?))
            };
            let first = deliver("approved")?;
            let approved = lab.call(dev, change(&first, "approve", json!({})))?;
            assert_eq!(approved["task"]["reviewer"], "dev");
            let signed = lab.input(&first)?;
            let parent = named(&approved, "fixture");
            let pending = task(&lab.call(
                dev,
                change(&parent, "handoff", json!({"to":"@ops","reason":"transfer"})),
            )?);
            let second = deliver("pending")?;
            assert_eq!(second["reviewer"], "dev");
            let accepted = lab.call(ops, change(&pending, "accept", json!({})))?;
            assert_eq!(named(&accepted, "approved")["reviewer"], "dev");
            assert_eq!(lab.input(&first)?, signed);
            let open = named(&accepted, "pending");
            assert_eq!(open["reviewer"], "ops");
            assert!(lab.call(dev, change(&open, "approve", json!({}))).is_err());
            let list = lab.call(review, json!({"op":"mine"}))?;
            assert!(list["events"].as_array().unwrap().is_empty());
            assert_eq!(named(&list, "approved")["reviewer"], "dev");
            assert_eq!(named(&list, "pending")["reviewer"], "ops");

            let complete = lab.call(ops, change(&open, "approve", json!({})))?;
            let joined = named(&complete, "fixture");
            let submitted =
                task(&lab.call(ops, change(&joined, "submit", json!({"result":"merged"})))?);
            assert_eq!(submitted["reviewer"], "lead");
            let request = change(&submitted, "approve", json!({}));
            let finished = lab.call(None, request.clone())?;
            assert_eq!(finished["task"]["reviewer"], "operator");
            assert_eq!(lab.call(None, request)?["task"]["reviewer"], "operator");
            let before = (
                lab.count("hiai_task_events")?,
                lab.count("hiai_task_notices")?,
            );
            let detail = lab.call(lead, show(&first))?;
            assert_eq!(detail["task"]["reviewer"], "dev");
            let list = lab.call(None, json!({"op":"list"}))?;
            assert_eq!(list["events"], json!([]));
            for view in [&detail, &list] {
                assert_eq!(named(view, "approved")["reviewer"], "dev");
                assert_eq!(named(view, "pending")["reviewer"], "ops");
                assert_eq!(named(view, "fixture")["reviewer"], "operator");
            }
            assert_eq!(
                before,
                (
                    lab.count("hiai_task_events")?,
                    lab.count("hiai_task_notices")?
                )
            );
            // Simulate incomplete history only inside this disposable mailbox.
            lab.db.conn.execute(
                "UPDATE hiai_task_events SET kind='unclassified'
            WHERE grant_id=? AND task_id=? AND kind='approve'",
                params![lab.grant, first["id"].as_str()],
            )?;
            assert!(lab.call(None, show(&first))?["task"]["reviewer"].is_null());
            assert!(
                named(&lab.call(None, json!({"op":"list"}))?, "approved")["reviewer"].is_null()
            );
            Ok(())
        },
    )
}

use crate::identity::Host;
use std::{env, fs, process::Command, time::Duration};

fn isolated(name: &str, run_case: fn(Lab) -> Result<()>) -> Result<()> {
    let test = format!("tasks::tests::{name}");
    if env::var("HIAI_TASK_FIXTURE").ok().as_deref() == Some(test.as_str()) {
        let root = env::current_dir()?;
        ensure!(
            root.file_name().unwrap() == "project"
                && root.parent().unwrap().canonicalize()?
                    == Path::new(&env::var_os("USERPROFILE").unwrap()).canonicalize()?,
            "unsafe test root"
        );
        return run_case(Lab::new(&root)?);
    }
    let home = tempfile::tempdir()?;
    let root = home.path().join("project");
    fs::create_dir(&root)?;
    let mut cmd = Command::new(env::current_exe()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.current_dir(root).env_clear();
    for key in ["SystemRoot", "WINDIR", "SystemDrive", "LANG"] {
        if let Some(v) = env::var_os(key) {
            cmd.env(key, v);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TMPDIR",
        "TEMP",
        "TMP",
        "PATH",
    ] {
        cmd.env(key, home.path());
    }
    let out = cmd
        .env("CODEX_HOME", home.path().join("codex"))
        .env("HIAI_TASK_FIXTURE", &test)
        .args(["--exact", &test, "--nocapture"])
        .output()?;
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

struct Lab {
    db: Store,
    grant: String,
    a: Peer,
    b: Peer,
    c: Peer,
    d: Peer,
    bot: Peer,
    rev: String,
}

fn peer(host: Host) -> Peer {
    Peer {
        host,
        id: Uuid::new_v4(),
    }
}
impl Lab {
    fn new(root: &Path) -> Result<Self> {
        let mut db = Store::open(root)?;
        let profile = Profile::discover()?;
        profile.enroll_project(&db.root)?;
        let grant = profile.registered_id(&db.root).unwrap();
        let (a, b, c, d) = (
            peer(Host::Codex),
            peer(Host::Agy),
            peer(Host::Codex),
            peer(Host::Codex),
        );
        let native = [("lead", a), ("dev", b), ("review", c), ("ops", d)];
        let mut text = String::from("version=1\n[team]\nname='fixture'\n");
        for (role, p) in native {
            text.push_str(&format!("[[members]]\nrole='{role}'\nharness='{}'\nmode='existing'\ninstructions='fixture'\n",p.host.as_str()));
        }
        text.push_str(
            "[[members]]\nrole='bot'\nharness='codex'\nmode='managed'\ninstructions='fixture'\n",
        );
        team::write_config(root, None, &text)?;
        for (role, p) in native {
            db.register(p, "active", "hook")?;
            crate::native_roles::change(&mut db, role, Some(p), None)?;
        }
        team::start_with(
            &db,
            None,
            Duration::from_secs(1),
            false,
            false,
            &|_, host, _, prompt, _| {
                let challenge = prompt
                    .lines()
                    .last()
                    .unwrap()
                    .strip_prefix("Required response: ")
                    .unwrap();
                assert!(challenge.starts_with("READY bot "));
                Ok((peer(host), challenge.to_owned()))
            },
        )?;
        let rev = team::raw_revision(&db)?.unwrap().0;
        let bot = team::lookup(&db, "bot")?;
        Ok(Self {
            db,
            grant,
            a,
            b,
            c,
            d,
            bot,
            rev,
        })
    }
    fn call(&self, who: Option<Peer>, request: Value) -> Result<Value> {
        run(&self.db.root, who, request)
    }
    fn managed(&self, request: Value) -> Result<Value> {
        run_managed(&self.db.root, self.bot, &self.grant, &self.rev, request)
    }
    fn count(&self, table: &str) -> Result<i64> {
        Ok(self
            .db
            .conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?)
    }
    fn input(&self, t: &Value) -> Result<Value> {
        Ok(managed_input(&self.db.conn, &self.grant, t["id"].as_str().unwrap())?.1)
    }
}

fn new(to: &str) -> Value {
    json!({"op":"create","key":Uuid::new_v4(),"title":"fixture","criteria":"checks","to":to})
}

#[test]
fn submitted_evidence_survives_an_ended_codex_hook_without_reauthorizing_the_owner() -> Result<()> {
    isolated(
        "submitted_evidence_survives_an_ended_codex_hook_without_reauthorizing_the_owner",
        |mut lab| {
            let lead = Some(lab.a);
            let author = Some(lab.c);
            cards(&lab, None, declare(&lab, "review", &["validation"], 1)?)?;
            let parent = task(&lab.call(lead, new("@lead"))?);
            let parent = task(&lab.call(lead, change(&parent, "start", json!({})))?);
            let plan = lab.call(
                lead,
                change(
                    &parent,
                    "plan",
                    json!({"steps":[
                        {"ref":"one","to":"@review","title":"one","criteria":"written"},
                        {"ref":"two","to":"@dev","title":"two","criteria":"checked","needs":["one"]}
                    ]}),
                ),
            )?;
            let child = task(&lab.call(author, change(&named(&plan, "one"), "start", json!({})))?);
            let submitted = task(&lab.call(
                author,
                change(
                    &child,
                    "submit",
                    json!({"result":"complete","evidence":"verified"}),
                ),
            )?);
            let id = submitted["id"].as_str().unwrap();
            let version = submitted["version"].as_i64().unwrap();
            let approve = change(&submitted, "approve", json!({}));
            lab.db.register(lab.c, "ended", "hook")?;
            let pending = task(&lab.call(lead, show(&submitted))?);
            assert_eq!(
                pending["stale"], false,
                "an ended implementation session must not discard its review"
            );
            assert!(
                pending["allowed"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("approve"))
            );
            assert!(notice_current(&lab.db, id, version, "lead", lab.a)?);
            assert!(lab.call(author, show(&submitted)).is_err());
            assert!(lab.call(lead, new("@review")).is_err());
            assert_eq!(card(&lab, "review")?["status"], "offline");
            let pick = json!({"op":"pick","skills":["validation"]});
            assert_eq!(cards(&lab, lead, pick.clone())?["selected"], json!([]));
            lab.db.conn.execute(
                "UPDATE peers SET source='cli' WHERE address=?",
                [lab.c.to_string()],
            )?;
            assert!(lab.call(lead, approve.clone()).is_err());
            assert!(!notice_current(&lab.db, id, version, "lead", lab.a)?);
            lab.db.register(lab.c, "ended", "hook")?;
            let approved = lab.call(lead, approve)?;
            assert_eq!(approved["task"]["state"], "done");
            assert_eq!(approved["task"]["stale"], false);
            assert_eq!(approved["task"]["reviewer"], "lead");
            assert_eq!(named(&approved, "two")["state"], "ready");
            assert_eq!(approved["notice_ids"].as_array().unwrap().len(), 1);
            assert_eq!(lab.db.state(lab.c)?.as_deref(), Some("ended"));
            assert_eq!(cards(&lab, lead, pick)?["selected"], json!([]));
            assert_eq!(
                named(&lab.call(lead, json!({"op":"list"}))?, "one")["stale"],
                false
            );
            let replacement = peer(Host::Codex);
            lab.db.register(replacement, "active", "hook")?;
            crate::native_roles::change(&mut lab.db, "review", Some(replacement), None)?;
            assert_eq!(lab.call(lead, show(&submitted))?["task"]["stale"], true);
            assert!(lab.call(Some(replacement), show(&submitted)).is_err());
            assert_eq!(lab.count("messages")?, 0);
            Ok(())
        },
    )
}

fn cards(lab: &Lab, actor: Option<Peer>, request: Value) -> Result<Value> {
    crate::capabilities::run(&lab.db.root, actor, request)
}

fn card(lab: &Lab, name: &str) -> Result<Value> {
    let out = cards(lab, None, json!({"op":"list"}))?;
    Ok(out["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == name)
        .unwrap()
        .clone())
}

fn declare(lab: &Lab, name: &str, skills: &[&str], capacity: u8) -> Result<Value> {
    let current = card(lab, name)?;
    Ok(
        json!({"op":"set","version":current["version"],"key":Uuid::new_v4(),"to":format!("@{name}"),
        "skills":skills,"capacity":capacity,"available":true,"summary":"fixture"}),
    )
}

#[test]
fn auto_plan_fits_crossed_skills_and_commits_all_slots_once() -> Result<()> {
    isolated(
        "auto_plan_fits_crossed_skills_and_commits_all_slots_once",
        |lab| {
            let a = Some(lab.a);
            cards(&lab, None, declare(&lab, "dev", &["rust", "sqlite"], 1)?)?;
            cards(&lab, None, declare(&lab, "review", &["Rust"], 1)?)?;
            let root = task(&lab.call(a, new("@lead"))?);
            let active = task(&lab.call(a, change(&root, "start", json!({})))?);
            let plan = change(
                &active,
                "plan",
                json!({"steps":[
                    {"ref":"easy","to":"auto","skills":["RUST"],"title":"easy","criteria":"done"},
                    {"ref":"hard","to":"auto","skills":["rust","sqlite"],"title":"hard","criteria":"done","needs":["easy"]}
                ]}),
            );
            let mut impossible = plan.clone();
            impossible["steps"][0]["skills"] = json!(["sqlite"]);
            assert!(lab.call(a, impossible).is_err());
            assert_eq!(lab.count("hiai_tasks")?, 1);
            let split = lab.call(a, plan.clone())?;
            let easy = named(&split, "easy");
            let hard = named(&split, "hard");
            assert_eq!(easy["owner"], "review");
            assert_eq!(hard["owner"], "dev");
            assert_eq!(hard["state"], "blocked");
            assert_eq!(easy["selection"]["skills"], json!(["rust"]));
            assert!(
                hard["selection"]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("@dev")
            );
            assert_eq!(split["notice_ids"].as_array().unwrap().len(), 1);
            assert_eq!(card(&lab, "dev")?["load"], 1);
            assert_eq!(card(&lab, "review")?["status"], "full");
            assert_eq!(lab.call(a, plan)?["duplicate"], true);
            assert_eq!(lab.count("hiai_task_notices")?, 1);
            let pick = json!({"op":"pick","skills":["rust"]});
            let unavailable = cards(&lab, a, pick.clone())?;
            assert_eq!(unavailable["selected"], json!([]));
            assert!(unavailable["reason"].as_str().unwrap().contains("满"));
            assert!(lab.call(a, new("@dev")).is_err());
            let started = task(&lab.call(Some(lab.c), change(&easy, "start", json!({})))?);
            let review = task(&lab.call(
                Some(lab.c),
                change(&started, "submit", json!({"result":"ok"})),
            )?);
            assert_eq!(cards(&lab, a, pick.clone())?["selected"], json!([]));
            let ok = lab.call(a, change(&review, "approve", json!({})))?;
            assert_eq!(named(&ok, "hard")["state"], "ready");
            assert_eq!(cards(&lab, a, pick)?["selected"], json!(["review"]));
            let req = change(
                &task(&split),
                "delegate",
                json!({"title":"extra","criteria":"ok","to":"auto","skills":["rust"]}),
            );
            assert_eq!(lab.call(a, req)?["task"]["owner"], "review");
            assert_eq!(lab.count("messages")?, 0);
            Ok(())
        },
    )
}

#[test]
fn cards_and_invitation_selection_follow_the_exact_scope_and_pin() -> Result<()> {
    isolated(
        "cards_and_invitation_selection_follow_the_exact_scope_and_pin",
        |mut lab| {
            let initial = card(&lab, "dev")?;
            assert_eq!(initial["skills"], json!([]));
            assert!(initial["capacity"].is_null());
            let req = declare(&lab, "dev", &["  SQL "], 1)?;
            assert!(cards(&lab, Some(lab.c), req.clone()).is_err());
            let applied = cards(&lab, Some(lab.b), req.clone())?;
            assert_eq!(applied["duplicate"], false);
            assert_eq!(card(&lab, "dev")?["skills"], json!(["sql"]));
            assert!(cards(&lab, None, req.clone()).is_err());
            assert_eq!(cards(&lab, Some(lab.b), req.clone())?["duplicate"], true);
            let pick = json!({"op":"pick","skills":["SQL"]});
            assert_eq!(
                cards(&lab, Some(lab.b), pick.clone())?["selected"],
                json!([])
            );
            assert_eq!(
                cards(&lab, Some(lab.c), pick.clone())?["selected"],
                json!(["dev"])
            );
            let unavailable = cards(&lab, None, json!({"op":"pick","skills":["sql"],"count":2}))?;
            assert_eq!(unavailable["selected"], json!([]));
            for bad in [
                json!({"op":"list","actor":"lead"}),
                json!({"op":"pick","skills":[]}),
                json!({"op":"pick","skills":["sql","SQL"]}),
                json!({"op":"pick","skills":["sql"],"exclude":["dev"]}),
            ] {
                assert!(cards(&lab, None, bad).is_err());
            }
            let r = task(&lab.call(Some(lab.a), new("@lead"))?);
            let id = r["id"].as_str().unwrap();
            {
                let tx = rusqlite::Transaction::new_unchecked(
                    &lab.db.conn,
                    TransactionBehavior::Immediate,
                )?;
                assert!(can_link(&lab.db, &lab.grant, Some(lab.a), id)?);
                assert!(!can_link(&lab.db, &lab.grant, Some(lab.c), id)?);
                let pick = |targets: &[String], exclude: &[Peer]| {
                    crate::capabilities::invitees(
                        &lab.db,
                        &lab.grant,
                        Some(lab.a),
                        targets,
                        &["sql".into()],
                        1,
                        exclude,
                    )
                };
                assert_eq!(pick(&["@review".into()], &[])?, [lab.c, lab.b]);
                assert!(pick(&["@dev".into()], &[]).is_err());
                assert!(pick(&[], &[lab.b]).is_err());
                assert!(pick(&["@bot".into()], &[]).is_err());
                assert!(pick(&["@lead".into()], &[]).is_err());
                tx.commit()?;
            }
            assert_eq!(card(&lab, "dev")?["load"], 0);
            let invitation = task(&lab.call(
                Some(lab.a),
                change(&r, "handoff", json!({"to":"@dev","reason":"test"})),
            )?);
            assert_eq!(card(&lab, "dev")?["reserved"], 1);
            assert_eq!(cards(&lab, None, pick.clone())?["selected"], json!([]));
            lab.call(Some(lab.b), change(&invitation, "accept", json!({})))?;
            assert_eq!(card(&lab, "dev")?["reserved"], 0);
            assert_eq!(card(&lab, "dev")?["load"], 1);
            let old = declare(&lab, "dev", &["sql"], 2)?;
            let new_peer = peer(Host::Agy);
            lab.db.register(new_peer, "active", "hook")?;
            crate::native_roles::change(&mut lab.db, "dev", Some(new_peer), None)?;
            let fresh = card(&lab, "dev")?;
            assert_ne!(fresh["version"], initial["version"]);
            assert_eq!(fresh["skills"], json!([]));
            assert_eq!(fresh["load"], 0);
            assert!(cards(&lab, None, old).is_err());
            assert!(cards(&lab, Some(new_peer), req).is_err());
            assert!(cards(&lab, Some(lab.b), pick).is_err());
            assert!(!applied.to_string().contains(&lab.b.id.to_string()));
            assert!(!applied.to_string().contains(&lab.grant));
            Ok(())
        },
    )
}

#[test]
fn concurrent_automatic_assignments_cannot_share_a_last_slot() -> Result<()> {
    isolated(
        "concurrent_automatic_assignments_cannot_share_a_last_slot",
        |lab| {
            cards(&lab, None, declare(&lab, "review", &["proof"], 1)?)?;
            let request = || {
                let mut r = new("auto");
                r["skills"] = json!(["proof"]);
                r
            };
            let left = request();
            let right = request();
            let root = &lab.db.root;
            let gate = std::sync::Barrier::new(2);
            let send = |v: Value| {
                gate.wait();
                run(root, Some(lab.a), v)
            };
            let (x, y) = std::thread::scope(|s| {
                let t = s.spawn(|| send(left.clone()));
                let y = send(right.clone());
                (t.join().unwrap(), y)
            });
            let (won, lost) = match (x, y) {
                (Ok(_), Err(error)) => (left, error),
                (Err(error), Ok(_)) => (right, error),
                _ => panic!("最后一个名额必须且只能由一个请求取得"),
            };
            assert!(
                lost.to_string().contains("容量") || lost.to_string().contains("满"),
                "{lost}"
            );
            assert_eq!(lab.call(Some(lab.a), won)?["duplicate"], true);
            assert_eq!(lab.count("hiai_tasks")?, 1);
            assert_eq!(lab.count("hiai_task_notices")?, 1);
            assert_eq!(lab.count("messages")?, 0);
            Ok(())
        },
    )
}
fn show(t: &Value) -> Value {
    json!({"op":"show","id":t["id"]})
}
fn change(t: &Value, op: &str, extra: Value) -> Value {
    let mut data = json!({"op":op,"key":Uuid::new_v4(),"id":t["id"],"version":t["version"]});
    data.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    data
}
fn task(v: &Value) -> Value {
    v["task"].clone()
}
fn named(v: &Value, title: &str) -> Value {
    v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["title"] == title)
        .unwrap()
        .clone()
}

#[test]
fn atomic_plan_review_and_release() -> Result<()> {
    isolated("atomic_plan_review_and_release", |lab| {
        let (a, b, c) = (Some(lab.a), Some(lab.b), Some(lab.c));
        let empty = lab.call(None, json!({"op":"list"}))?;
        assert_eq!(empty["tasks"], json!([]));
        assert!(!storage::installed(&lab.db.conn)?);
        let request = new("@dev");
        let first = lab.call(a, request.clone())?;
        let t = task(&first);
        assert_eq!(first["notice_ids"].as_array().unwrap().len(), 1);
        assert!(notice_current(
            &lab.db,
            t["id"].as_str().unwrap(),
            1,
            "dev",
            lab.b
        )?);
        assert!(lab.call(c, show(&t)).is_err());
        assert_eq!(lab.call(c, json!({"op":"list"}))?["tasks"], json!([]));
        assert!(lab.call(None, change(&t, "start", json!({}))).is_err());
        let start = change(&t, "start", json!({}));
        let w = task(&lab.call(b, start.clone())?);
        assert!(!notice_current(
            &lab.db,
            t["id"].as_str().unwrap(),
            1,
            "dev",
            lab.b
        )?);
        assert_eq!(lab.call(b, start)?["duplicate"], true);
        assert_eq!(lab.call(a, request.clone())?["duplicate"], true);
        let mut conflict = request;
        conflict["title"] = json!("different");
        assert!(lab.call(a, conflict).is_err());
        assert_eq!(lab.count("hiai_task_events")?, 2);
        assert_eq!(lab.count("hiai_task_notices")?, 1);
        let mut steps = json!([
            {"ref":"finish","title":"finish","to":"@ops","criteria":"tested","needs":["left","right"]},
            {"ref":"left","title":"left","to":"@review","criteria":"tested"},
            {"ref":"right","title":"right","to":"@lead","criteria":"tested"}
        ]);
        let plan = |s: &Value| change(&w, "plan", json!({"steps":s}));
        steps[1]["needs"] = json!(["finish"]);
        assert!(lab.call(b, plan(&steps)).is_err());
        steps[1]["needs"] = json!([]);
        steps[2]["to"] = json!("@unknown");
        assert!(lab.call(b, plan(&steps)).is_err());
        steps[2]["to"] = json!("@lead");
        assert_eq!(lab.count("hiai_tasks")?, 1);
        let p = plan(&steps);
        lab.db.conn.execute_batch(
            "CREATE TRIGGER fail_hint BEFORE INSERT ON hiai_task_notices
            BEGIN SELECT RAISE(ABORT,'fixture'); END;",
        )?;
        assert!(lab.call(b, p.clone()).is_err());
        lab.db.conn.execute_batch("DROP TRIGGER fail_hint;")?;
        assert_eq!(lab.count("hiai_tasks")?, 1);
        assert_eq!(lab.count("hiai_task_events")?, 2);
        let split = lab.call(b, p.clone())?;
        assert_eq!(split["notice_ids"].as_array().unwrap().len(), 2);
        assert_eq!(lab.call(b, p)?["duplicate"], true);
        let parent = task(&split);
        assert_eq!(named(&split, "finish")["state"], "blocked");
        assert!(
            lab.call(b, change(&parent, "submit", json!({"result":"too soon"})))
                .is_err()
        );
        let left = task(&lab.call(c, change(&named(&split, "left"), "start", json!({})))?);
        let right = task(&lab.call(a, change(&named(&split, "right"), "start", json!({})))?);
        let pending = task(&lab.call(
            c,
            change(
                &left,
                "submit",
                json!({"result":"draft","evidence":"first"}),
            ),
        )?);
        assert!(lab.call(c, change(&pending, "approve", json!({}))).is_err());
        assert!(
            lab.call(None, change(&pending, "approve", json!({})))
                .is_err()
        );
        let repair = task(&lab.call(b, change(&pending, "rework", json!({"reason":"revise"})))?);
        assert_eq!(repair["feedback"], "revise");
        assert_eq!(repair["evidence"], "first");
        assert_eq!(lab.input(&repair)?["task"]["feedback"], "revise");
        let fixed = task(&lab.call(c, change(&repair, "submit", json!({"result":"fixed"})))?);
        let one = lab.call(b, change(&fixed, "approve", json!({})))?;
        assert_eq!(named(&one, "finish")["state"], "blocked");
        let second = task(&lab.call(a, change(&right, "submit", json!({"result":"second"})))?);
        let joined = lab.call(b, change(&second, "approve", json!({})))?;
        assert_eq!(named(&joined, "finish")["state"], "ready");
        assert_eq!(joined["notice_ids"].as_array().unwrap().len(), 2);
        let last = task(&lab.call(
            Some(lab.d),
            change(&named(&joined, "finish"), "start", json!({})),
        )?);
        let last = task(&lab.call(
            Some(lab.d),
            change(&last, "submit", json!({"result":"last"})),
        )?);
        let tree = lab.call(b, change(&last, "approve", json!({})))?;
        let summary = task(&lab.call(
            b,
            change(
                &named(&tree, "fixture"),
                "submit",
                json!({"result":"joined"}),
            ),
        )?);
        let done = lab.call(a, change(&summary, "approve", json!({})))?;
        assert_eq!(done["task"]["state"], "done");
        assert!(done["events"].to_string().contains("first"));
        assert!(!done.to_string().contains(&lab.a.to_string()));
        assert!(!done.to_string().contains(&lab.grant));
        assert_eq!(lab.count("messages")?, 0);
        Ok(())
    })
}

#[test]
fn handoff_retains_the_tree_and_retargets_paused_reviews() -> Result<()> {
    isolated(
        "handoff_retains_the_tree_and_retargets_paused_reviews",
        |lab| {
            let (a, b, c, d) = (Some(lab.a), Some(lab.b), Some(lab.c), Some(lab.d));
            for op in ["accept", "decline", "withdraw"] {
                let t = task(&lab.call(a, new("@dev"))?);
                let w = task(&lab.call(b, change(&t, "start", json!({})))?);
                let split = lab.call(
                    b,
                    change(
                        &w,
                        "delegate",
                        json!({
                            "to":"@review","title":"child","criteria":"evidence"
                        }),
                    ),
                )?;
                let parent = named(&split, "fixture");
                let child = task(&split);
                let initial = lab.input(&child)?;
                assert!(
                    lab.call(
                        b,
                        change(
                            &parent,
                            "handoff",
                            json!({"to":"@review","reason":"self review"})
                        )
                    )
                    .is_err()
                );
                let pending = task(&lab.call(
                    b,
                    change(&parent, "handoff", json!({"to":"@ops","reason":"capacity"})),
                )?);
                assert_eq!(pending["owner"], "dev");
                assert!(
                    lab.call(None, change(&pending, "accept", json!({})))
                        .is_err()
                );
                assert!(lab.call(a, change(&pending, "accept", json!({}))).is_err());
                assert!(
                    lab.call(b, change(&pending, "submit", json!({"result":"early"})))
                        .is_err()
                );
                assert_eq!(initial, lab.input(&child)?);
                let start = task(&lab.call(c, change(&child, "start", json!({})))?);
                let review = lab.call(c, change(&start, "submit", json!({"result":"ok"})))?;
                assert_eq!(review["notice_ids"], json!([]));
                assert!(
                    lab.call(b, change(&task(&review), "approve", json!({})))
                        .is_err()
                );
                let target = if op == "withdraw" { b } else { d };
                let args = if op == "decline" {
                    json!({"reason":"busy"})
                } else {
                    json!({})
                };
                let resolution = change(&pending, op, args);
                let r = lab.call(target, resolution.clone())?;
                let who = if op == "accept" { d } else { b };
                let owner = if op == "accept" { "ops" } else { "dev" };
                assert_eq!(r["task"]["owner"], owner);
                assert!(r["task"]["handoff"].is_null());
                let reviewed = named(&r, "child");
                assert_eq!(reviewed["reviewer"], owner);
                assert!(reviewed["version"].as_i64() > review["task"]["version"].as_i64());
                if op == "decline" {
                    assert_eq!(lab.input(&task(&r))?["task"]["feedback"], "busy");
                    assert_eq!(lab.call(d, resolution)?["duplicate"], true);
                }
                let complete = lab.call(who, change(&reviewed, "approve", json!({})))?;
                let parent = named(&complete, "fixture");
                let submitted =
                    lab.call(who, change(&parent, "submit", json!({"result":"final"})))?;
                assert_eq!(submitted["task"]["reviewer"], "lead");
                assert_eq!(
                    lab.call(a, change(&task(&submitted), "approve", json!({})))?["task"]["state"],
                    "done"
                );
            }
            Ok(())
        },
    )
}

#[test]
fn busy_enrollment_then_parallel_submissions_and_replay() -> Result<()> {
    isolated(
        "busy_enrollment_then_parallel_submissions_and_replay",
        |lab| {
            let prepare = |who: Peer, to: &str| -> Result<Value> {
                let t = task(&lab.call(Some(lab.a), new(to))?);
                let active = task(&lab.call(Some(who), change(&t, "start", json!({})))?);
                Ok(change(&active, "submit", json!({"result":"complete"})))
            };
            let left = prepare(lab.b, "@dev")?;
            let right = prepare(lab.c, "@review")?;
            let root = &lab.db.root;
            let owner = global::enrollment_lock(root)?;
            // Confirm this platform reports this collision as the specific
            // transient error retried by task admission.
            let busy = global::enrollment_lock(root).unwrap_err();
            assert!(matches!(
                busy.downcast_ref::<std::fs::TryLockError>(),
                Some(std::fs::TryLockError::WouldBlock)
            ));
            let start = std::sync::Barrier::new(3);
            let submit = |who, req| {
                start.wait();
                run(root, Some(who), req)
            };
            let (a, b) = std::thread::scope(|s| {
                let x = s.spawn(|| submit(lab.b, left.clone()));
                let y = s.spawn(|| submit(lab.c, right.clone()));
                start.wait();
                std::thread::sleep(Duration::from_millis(180));
                assert_eq!(lab.count("hiai_task_events").unwrap(), 4);
                drop(owner);
                (x.join().unwrap(), y.join().unwrap())
            });
            assert_eq!(a?["task"]["state"], "review");
            assert_eq!(b?["task"]["state"], "review");
            for (who, req) in [(lab.b, left), (lab.c, right)] {
                let repeat = lab.call(Some(who), req)?;
                assert_eq!(repeat["duplicate"], true);
                assert_eq!(repeat["notice_ids"], json!([]));
            }
            assert_eq!(lab.count("hiai_task_events")?, 6);
            assert_eq!(lab.count("hiai_task_notices")?, 4);
            Ok(())
        },
    )
}

#[test]
fn expiry_identity_rotation_and_scope_revocation() -> Result<()> {
    isolated(
        "expiry_identity_rotation_and_scope_revocation",
        |mut lab| {
            let (a, b, c) = (Some(lab.a), Some(lab.b), Some(lab.c));
            let t = task(&lab.call(a, new("@dev"))?);
            let offer = task(&lab.call(
                b,
                change(
                    &t,
                    "handoff",
                    json!({"to":"@review","reason":"urgent","ttl_seconds":1}),
                ),
            )?);
            let id = t["id"].as_str().unwrap();
            assert!(notice_current(&lab.db, id, 2, "review", lab.c)?);
            // Move only the synthetic deadline. Reads must not manufacture an
            // event, version, delivery or a paid permit for the timeout.
            lab.db.conn.execute(
                "UPDATE hiai_tasks SET data=json_set(data,'$.offer.expires_ms',1) WHERE id=?",
                [id],
            )?;
            let before = (
                lab.count("hiai_task_events")?,
                lab.count("hiai_task_notices")?,
            );
            assert!(!notice_current(&lab.db, id, 2, "review", lab.c)?);
            let restored = task(&lab.call(b, show(&t))?);
            assert!(restored["handoff"].is_null());
            assert_eq!(restored["owner"], "dev");
            assert_eq!(restored["version"], 2);
            assert!(lab.call(c, change(&offer, "accept", json!({}))).is_err());
            assert_eq!(
                before,
                (
                    lab.count("hiai_task_events")?,
                    lab.count("hiai_task_notices")?
                )
            );
            let working = lab.call(b, change(&restored, "start", json!({})))?;
            assert_eq!(working["events"][2]["kind"], "expired");
            let w = task(&working);
            let next = peer(Host::Agy);
            lab.db.register(next, "active", "hook")?;
            crate::native_roles::change(&mut lab.db, "dev", Some(next), None)?;
            assert!(lab.call(b, show(&w)).is_err());
            assert!(lab.call(Some(next), show(&w)).is_err());
            assert_eq!(
                lab.call(Some(next), json!({"op":"mine"}))?["tasks"],
                json!([])
            );
            let stale = task(&lab.call(None, show(&w))?);
            assert_eq!(stale["stale"], true);
            let recovered = task(&lab.call(
                None,
                change(&stale, "takeover", json!({"to":"@dev","reason":"replace"})),
            )?);
            assert_eq!(recovered["stale"], false);
            assert!(lab.call(Some(next), show(&t)).is_ok());
            lab.db.register(next, "idle", "hook")?;
            assert!(lab.call(Some(next), show(&t)).is_err());
            let profile = Profile::discover()?;
            profile.detach(&lab.db.root)?;
            assert!(lab.call(None, show(&w)).is_err());
            profile.enroll_project(&lab.db.root)?;
            assert!(lab.call(None, show(&w)).is_err());
            assert_eq!(lab.call(None, json!({"op":"list"}))?["tasks"], json!([]));
            team::stop(&lab.db)?;
            assert!(lab.call(None, json!({"op":"list"})).is_err());
            Ok(())
        },
    )
}

#[test]
fn concurrent_replay_and_competing_decisions_are_serialized() -> Result<()> {
    isolated(
        "concurrent_replay_and_competing_decisions_are_serialized",
        |lab| {
            let root = &lab.db.root;
            let cmd = new("@review");
            let race = |who: Peer, left: Value, right: Value| {
                let barrier = std::sync::Barrier::new(2);
                std::thread::scope(|scope| {
                    let op = |r| {
                        barrier.wait();
                        run(root, Some(who), r)
                    };
                    let a = scope.spawn(move || op(left));
                    let b = op(right);
                    (a.join().unwrap(), b)
                })
            };
            let (left, right) = race(lab.a, cmd.clone(), cmd);
            let (left, right) = (left?, right?);
            assert_ne!(left["duplicate"], right["duplicate"]);
            assert_eq!(left["task"]["id"], right["task"]["id"]);
            assert_eq!(lab.count("hiai_task_notices")?, 1);
            let t = task(&left);
            let (start, offer) = race(
                lab.c,
                change(&t, "start", json!({})),
                change(&t, "handoff", json!({"to":"@dev","reason":"concurrent"})),
            );
            assert_ne!(start.is_ok(), offer.is_ok());
            assert_eq!(lab.count("hiai_task_events")?, 2);
            assert_eq!(lab.call(None, show(&t))?["task"]["version"], 2);
            Ok(())
        },
    )
}

#[test]
fn managed_access_requires_the_private_entry_and_exact_revision() -> Result<()> {
    isolated(
        "managed_access_requires_the_private_entry_and_exact_revision",
        |lab| {
            let req = new("@bot");
            let t = task(&lab.call(None, req.clone())?);
            assert_eq!(lab.count("hiai_managed_tasks")?, 1);
            assert!(lab.call(Some(lab.bot), show(&t)).is_err());
            assert!(run_managed(&lab.db.root, lab.bot, &lab.grant, "invalid", show(&t)).is_err());
            assert!(run_managed(&lab.db.root, lab.bot, "invalid", &lab.rev, show(&t)).is_err());
            assert!(lab.managed(new("@ops")).is_err());
            assert!(lab.managed(json!({"op":"list"})).is_err());
            lab.managed(show(&t))?;
            assert_eq!(lab.call(None, req)?["duplicate"], true);
            assert_eq!(lab.count("hiai_managed_tasks")?, 1);
            let parent = task(&lab.managed(change(&t, "start", json!({})))?);
            let child = task(&lab.managed(change(
                &parent,
                "delegate",
                json!({"to":"@review","title":"child","criteria":"done"}),
            ))?);
            let w = task(&lab.call(Some(lab.c), change(&child, "start", json!({})))?);
            let r = task(&lab.call(Some(lab.c), change(&w, "submit", json!({"result":"ok"})))?);
            assert_eq!(lab.count("hiai_managed_tasks")?, 2);
            let accepted = lab.managed(change(&r, "approve", json!({})))?;
            assert_eq!(lab.count("hiai_managed_tasks")?, 3);
            let joined = named(&accepted, "fixture");
            let done = task(&lab.managed(change(&joined, "submit", json!({"result":"merged"})))?);
            assert_eq!(
                lab.call(None, change(&done, "approve", json!({})))?["task"]["state"],
                "done"
            );
            assert_eq!(lab.count("hiai_managed_tasks")?, 3);
            Ok(())
        },
    )
}
