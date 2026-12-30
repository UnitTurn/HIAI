//! Single, compile-time embedded catalogue shared by the delivery engine,
//! recovery, monitoring and the workbench. Do not echo untrusted row values.
use serde::Deserialize;
use std::{collections::BTreeMap, sync::LazyLock};
#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Status {
    #[serde(skip)]
    pub code: String,
    pub label: String,
    pub detail: String,
    pub phase: String,
    pub notification: bool,
    #[serde(default)]
    pub failure: bool,
    #[serde(default)]
    pub deferred: bool,
    #[serde(default)]
    pub native_final: bool,
    #[serde(default)]
    native_notification: bool,
    #[serde(default)]
    wake: bool,
    #[serde(default)]
    hook_claim: bool,
    #[serde(default)]
    fail_fast: bool,
    health: Option<String>,
}

struct Catalogue {
    states: BTreeMap<String, Status>,
    // Bound JSON arrays allow SQLite to filter by route without reading
    // mailbox bodies, interpolating data or duplicating category lists.
    groups: BTreeMap<String, String>,
}

static CATALOGUE: LazyLock<Catalogue> = LazyLock::new(|| {
    let mut states: BTreeMap<String, Status> =
        serde_json::from_str(include_str!("../../ui/delivery-status.json"))
            .expect("invalid embedded delivery status catalogue");
    let mut groups = BTreeMap::<String, Vec<&str>>::new();
    for (code, status) in &mut states {
        assert!(!code.is_empty() && code.bytes().all(|c| c.is_ascii_lowercase() || c == b'_'));
        assert!(!status.label.is_empty() && !status.detail.is_empty());
        status.code = code.clone();
        if let Some(group) = &status.health {
            groups.entry(group.clone()).or_default().push(code);
        }
        for (key, included) in [
            ("host", status.phase == "host"),
            ("native_notification", status.native_notification),
            ("wake", status.wake),
            ("hook_claim", status.hook_claim),
        ] {
            if included {
                groups.entry(key.to_owned()).or_default().push(code);
            }
        }
    }
    let groups = groups
        .into_iter()
        .map(|(name, list)| (name, serde_json::to_string(&list).unwrap()))
        .collect();
    Catalogue { states, groups }
});

pub(crate) fn get(code: &str) -> &'static Status {
    let all = &CATALOGUE.states;
    all.get(code).unwrap_or_else(|| &all["unknown"])
}

pub(crate) fn code(raw: &str) -> &'static str {
    get(raw).code.as_str()
}
pub(crate) fn is_failure(route: &str) -> bool {
    get(route).failure
}
pub(crate) fn unsuccessful(route: &str) -> bool {
    let s = get(route);
    s.failure || s.code == "unknown"
}
pub(crate) fn fail_fast(route: &str) -> bool {
    get(route).fail_fast
}
pub(crate) fn route_list(class: &str) -> &'static str {
    &CATALOGUE.groups[class]
}

/// The outbox can precede a mailbox row. An unrecognized value is never
/// evidence of a pending submission or a successful receipt.
pub(crate) fn notification(stale: bool, route: Option<&str>) -> &'static str {
    if stale {
        return "stale";
    }
    let Some(raw) = route else { return "pending" };
    let status = get(raw);
    if status.notification {
        return status.code.as_str();
    }
    match status.phase.as_str() {
        "pending" | "stored" => "pending",
        _ => "unknown",
    }
}

/// A late planner observing an already claimed row must retain the actual
/// receipt, including the distinction between in-flight and host accepted.
pub(crate) fn claimed(route: &str, read: bool) -> &'static str {
    if read {
        return "read";
    }
    let state = get(route);
    if state.hook_claim {
        "hook_notice"
    } else {
        &state.code
    }
}
