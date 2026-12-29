mod discuss_support;
use discuss_support::Lab;
use serde_json::json;

#[test]
fn capability_cli_uses_live_card_for_discussion_and_real_assignment() {
    let lab = Lab::new();
    let initial = lab.call(None, &["capability", "list"]);
    let card = initial["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["role"] == "beta")
        .unwrap();
    let v = card["version"].as_u64().unwrap();
    let request = json!({"op":"set","to":"@beta","key":"skills","version":v,"skills":["Rust","SQL"],"capacity":1,"available":true});
    assert!(
        !lab.pipe(Some(0), &["capability", "apply", "-"], &request)
            .status
            .success()
    );
    let set = Lab::decode(lab.pipe(Some(1), &["capability", "apply", "-"], &request));
    assert_eq!(set["actor"], "beta");
    let pick = || lab.call(Some(0), &["capability", "pick", "--skill", "rust,sql"]);
    assert_eq!(pick()["selected"], json!(["beta"]));
    let topic = lab.call(
        Some(0),
        &[
            "discuss", "create", "fixture", "--skill", "Rust,sql", "-k", "topic",
        ],
    );
    assert_eq!(topic["group"]["members"], json!(["alpha", "beta"]));
    assert_eq!(topic["notifications"], json!([]));
    assert_eq!(pick()["selected"], json!(["beta"]));
    let assigned = lab.call(
        Some(0),
        &[
            "task",
            "create",
            "auto",
            "issue",
            "--skill",
            "rust,sql",
            "--criteria",
            "ok",
            "-k",
            "issue",
        ],
    );
    assert_eq!(assigned["task"]["owner"], "beta");
    assert_eq!(
        assigned["task"]["selection"]["skills"],
        json!(["rust", "sql"])
    );
    assert_eq!(pick()["selected"], json!([]));
    assert_eq!(
        lab.db()
            .query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}
