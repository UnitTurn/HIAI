mod discuss_support;
use discuss_support::Lab;
use serde_json::{Value, json};

#[test]
fn discuss_scoped_incremental_receipts_and_single_target_notice() {
    let lab = Lab::new();
    let create = lab.call(
        Some(0),
        &[
            "discuss", "create", "fixture", "--member", "@beta", "-k", "open",
        ],
    );
    let id = create["group"]["id"].as_str().unwrap();
    assert_eq!(create["group"]["members"], json!(["alpha", "beta"]));
    assert_eq!(create["notifications"], json!([]));
    assert_eq!(lab.call(None, &["discuss", "list"])["groups"], json!([]));
    assert!(
        !lab.command(Some(2))
            .args(["discuss", "show", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !lab.command(None)
            .args([
                "--as",
                &format!("codex:{}", lab.ids[1]),
                "discuss",
                "read",
                id
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    let db = lab.db();
    let count = || {
        db.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let post = lab.call(
        Some(0),
        &[
            "discuss",
            "post",
            id,
            "fixture one",
            "-v",
            "1",
            "-k",
            "message",
        ],
    );
    assert_eq!(post["group"]["last_seq"], 1);
    assert_eq!(count(), 0);
    let request = json!({"op":"request","id":id,"text":"private-ask","targets":["@beta"],"version":2,"key":"ask"});
    let apply = |who, req: &Value| lab.pipe(Some(who), &["discuss", "apply", "-"], req);
    let asked = Lab::decode(apply(0, &request));
    assert_eq!(
        asked["notifications"],
        json!([{"role":"beta","status":"hook_pending"}])
    );
    assert_eq!(asked["group"]["asked"], json!(["beta"]));
    assert_eq!(Lab::decode(apply(0, &request))["duplicate"], true);
    assert_eq!(count(), 1);
    let (msg, body): (String, String) = db
        .query_row("SELECT id,body FROM messages", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert!(!body.contains("private-ask") && body.contains("discuss read"));
    let read = lab.call(Some(1), &["read", &msg]);
    assert_eq!(read["discussion_notice"]["id"], id);
    assert!(read.get("reply_command").is_none());
    let first = lab.call(Some(1), &["discuss", "read", id, "--limit", "1"]);
    assert_eq!(first["group"]["unread"], 2);
    assert_eq!(first["next_after"], 1);
    assert_eq!(first["has_more"], true);
    let ack = lab.call(
        Some(1),
        &[
            "discuss",
            "ack",
            id,
            "--through",
            "1",
            "-v",
            "3",
            "-k",
            "cursor",
        ],
    );
    assert_eq!(ack["group"]["version"], 3);
    assert_eq!(ack["group"]["unread"], 1);
    let next = lab.call(Some(1), &["discuss", "read", id]);
    assert_eq!(next["messages"][0]["text"], "private-ask");
    assert_eq!(next["next_after"], 2);
    assert!(!apply(1,&json!({"op":"request","id":id,"text":"loop","targets":["@alpha"],"version":3,"key":"loop"})).status.success());
    assert!(!apply(0,&json!({"version":3,"key":"ask2","op":"request","id":id,"targets":["@beta"],"text":"again"})).status.success());
    let archived = lab.call(
        Some(0),
        &[
            "discuss",
            "archive",
            id,
            "--conclusion",
            "done",
            "--disagreements",
            "none",
            "--next-steps",
            "review",
            "-v",
            "3",
            "-k",
            "finish",
        ],
    );
    assert_eq!(archived["group"]["state"], "archived");
    assert_eq!(archived["group"]["next_steps"], "review");
    assert_eq!(
        lab.call(Some(1), &["read", &msg])["discussion_notice"]["status"],
        "stale"
    );
    assert_eq!(count(), 1);
    assert!(
        !lab.call(Some(1), &["discuss", "list"])
            .to_string()
            .contains("private-ask")
    );
    for private in &lab.ids {
        assert!(!archived.to_string().contains(private));
    }
}
