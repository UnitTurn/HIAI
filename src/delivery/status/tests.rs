use super::*;
use std::collections::HashSet;

#[test]
fn notification_contract_is_total_and_unknown_is_never_success() {
    let required = [
        "pending",
        "stale",
        "read",
        "delivery_unknown",
        "retry_pending",
        "push_failed",
        "stored_offline",
        "hook_pending",
        "hook_signal",
        "hook_notice",
        "peer_signal",
        "codex_queued",
        "codex_steered",
        "agentapi_accepted",
        "wake_pending",
        "wake_queued",
        "wake_deferred",
        "wake_attention",
        "codex_resumed",
    ];
    let mut labels = HashSet::new();
    assert_eq!(
        CATALOGUE.states.values().filter(|s| s.notification).count(),
        required.len()
    );
    for name in required {
        assert_eq!(notification(false, Some(name)), name);
        let s = get(name);
        assert!(s.notification && labels.insert(&s.label));
        assert!(matches!(
            s.phase.as_str(),
            "stored" | "pending" | "read" | "host" | "failed" | "unknown" | "stale"
        ));
    }
    assert_eq!(notification(true, Some("codex_queued")), "stale");
    assert_eq!(notification(false, None), "pending");
    assert_eq!(notification(false, Some("pushing")), "pending");
    for raw in [
        "",
        "toString",
        "constructor",
        "deceptive success",
        "READ",
        "untrusted",
        "__proto__",
    ] {
        assert_eq!(notification(false, Some(raw)), "unknown");
        assert_eq!(code(raw), "unknown");
        assert!(unsuccessful(raw));
        assert!(!get(raw).native_final && !is_failure(raw));
    }
}

#[test]
fn monitoring_and_execution_do_not_confuse_delivery_and_receipt() {
    for s in CATALOGUE.states.values() {
        let name = s.code.as_str();
        assert_eq!(
            is_failure(name),
            matches!(name, "push_failed" | "team_failed" | "delivery_unknown")
        );
        assert_eq!(
            fail_fast(name),
            matches!(
                name,
                "push_failed" | "team_failed" | "stored_offline" | "wake_deferred"
            )
        );
        assert_eq!(
            s.native_final,
            matches!(
                name,
                "codex_queued" | "agentapi_accepted" | "delivery_unknown"
            )
        );
        if s.phase == "host" {
            assert!(!s.label.contains("已签收"));
        }
    }
    assert_eq!(get("delivery_unknown").phase, "unknown");
    assert_eq!(get("read").phase, "read");
    assert_eq!(get("replied").phase, "replied");
    assert_eq!(get("silent").phase, "silent");
    assert_eq!(get("stale").phase, "stale");
    assert_eq!(claimed("codex_queued", true), "read");
    assert_eq!(claimed("hook_pending", false), "hook_notice");
    assert_eq!(claimed("unverified", false), "unknown");
}
