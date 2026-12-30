//! Team editor and operator actions. The mailbox workflow and policy are shared with the CLI.
use super::{
    Panel, invalidate,
    operator::{in_project, response},
    views::editor_declarations,
};
use crate::{delivery, mailbox, store::Store, team, team_registry as roster};
use anyhow::{Context, Result, ensure};
use axum::{Json, extract::State, http::HeaderMap, response::Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Bind {
        role: String,
        address: String,
        revision: Option<String>,
        token: Option<String>,
        config: String,
    },
    Unbind {
        role: String,
        revision: Option<String>,
        token: String,
        config: String,
    },
    Save {
        before: Option<String>,
        text: String,
        #[serde(default)]
        selections: Vec<crate::native_roles::Selection>,
        revision: Option<String>,
    },
    ConfirmDesktop {
        role: String,
        token: String,
    },
    ResetDesktop {
        role: String,
        token: String,
    },
    OpenDesktop {
        role: String,
        address: String,
    },
    CheckDesktopProject {
        role: String,
        address: String,
        #[serde(default)]
        sync_sidebar: bool,
    },
    Validate {
        text: String,
    },
    Up {
        config: String,
        revision: Option<String>,
        #[serde(default)]
        verify: bool,
        #[serde(default)]
        fresh: bool,
        #[serde(default)]
        replace: Option<String>,
    },
    Down {
        revision: String,
    },
    Send {
        role: String,
        body: String,
        revision: String,
        key: String,
        #[serde(default)]
        kind: Option<crate::intent::Kind>,
        #[serde(default)]
        silent: bool,
        #[serde(default)]
        notify: bool,
    },
    Relay {
        role: String,
        to: String,
        body: String,
        revision: String,
        key: String,
    },
}

fn check_send(db: &Store, role: &str, revision: &str, body: &str) -> Result<crate::identity::Peer> {
    ensure!(
        !body.trim().is_empty() && body.len() <= 12000 && !body.contains('\0'),
        "消息为空、含非法字符或过长"
    );
    let (_, rev) = team::require_active(db)?;
    ensure!(rev == revision, "团队已切换，请刷新后重新发送");
    team::lookup(db, role)
}

fn execute(root: &Path, action: Action) -> Result<Value> {
    let mut db = Store::open_registered(root)?;
    let timeout = Duration::from_secs(180);
    match action {
        Action::Bind {
            role,
            address,
            revision,
            token,
            config,
        } => {
            let expected = crate::native_roles::Expected {
                config: &config,
                revision: revision.as_deref(),
                token: token.as_deref(),
            };
            crate::native_roles::change(&mut db, &role, Some(address.parse()?), Some(expected))
        }
        Action::Unbind {
            role,
            revision,
            token,
            config,
        } => {
            let expected = crate::native_roles::Expected {
                config: &config,
                revision: revision.as_deref(),
                token: Some(&token),
            };
            crate::native_roles::change(&mut db, &role, None, Some(expected))
        }
        Action::Validate { text } => {
            let spec = roster::parse(&text)?;
            let mut value = serde_json::to_value(&spec)?;
            // The serialized team signature deliberately omits the managed
            // default. An explicit source-editor choice must still round-trip.
            let source: toml::Value = toml::from_str(text.trim_start_matches('\u{feff}'))?;
            editor_declarations(&mut value, &source);
            if let Some(entries) = source.get("members").and_then(toml::Value::as_array) {
                for (i, entry) in entries.iter().enumerate() {
                    if entry.get("mode").is_some() {
                        value["members"][i]["provision"] = json!(spec.members[i].provision)
                    }
                }
            }
            Ok(json!({"spec":value}))
        }
        Action::ConfirmDesktop { role, token } => crate::desktop::confirm(&db, &role, &token),
        Action::ResetDesktop { role, token } => crate::desktop::reset(&db, &role, &token),
        Action::OpenDesktop { role, address } => crate::desktop::reopen(&db, &role, &address),
        Action::CheckDesktopProject {
            role,
            address,
            sync_sidebar,
        } => crate::desktop::check_project(&db, &role, &address, sync_sidebar),
        Action::Save {
            before,
            text,
            selections,
            revision,
        } => {
            let _guard = team::gate(root, true)?;
            let spec = crate::native_roles::save_plan(
                &mut db,
                before.as_deref(),
                &text,
                revision.as_deref(),
                &selections,
            )?;
            Ok(json!({"spec":spec}))
        }
        Action::Up {
            config,
            revision,
            verify,
            fresh,
            replace,
        } => team::start_impl(
            &db,
            Some(team::Expected::Panel {
                config: &config,
                revision: revision.as_deref(),
            }),
            timeout,
            verify,
            fresh,
            replace.as_deref(),
            None,
        ),
        Action::Down { revision } => team::stop_at(&db, Some(&revision)),
        Action::Send {
            role,
            body,
            revision,
            key,
            kind,
            silent,
            notify,
        } => {
            let _guard = team::gate(root, false)?;
            let dest = check_send(&db, &role, &revision, &body)?;
            let who = team::operator_id(&db)?.context("没有当前团队")?;
            let key = format!("ui-{}", Uuid::parse_str(&key)?);
            // Web bodies are already literal data, including a single dash.
            let msg = mailbox::Text {
                text: body,
                key: Some(key),
                no_push: false,
                kind,
                silent,
                notify,
            };
            let native = !team::managed(&db, dest)?;
            let (_, quiet) = msg.policy(false)?;
            let wait = if native || quiet {
                0
            } else {
                timeout.as_secs()
            };
            let value = mailbox::send(&mut db, who, dest, msg, None, wait, None)?;
            ensure!(
                native || quiet || value["state"] == "replied",
                "{}",
                value["warning"].as_str().unwrap_or("未收到回复")
            );
            Ok(
                json!({"id":value["id"],"native":native,"duplicate":value["duplicate"],
                "route":delivery::status::code(value["route"].as_str().unwrap_or_default()),"warning":value["warning"],
                "kind":value["kind"],"silent":value["silent"]}),
            )
        }
        Action::Relay {
            role,
            to,
            body,
            revision,
            key,
        } => {
            let _guard = team::gate(root, false)?;
            check_send(&db, &role, &revision, &body)?;
            let op = team::operator_id(&db)?.context("没有当前团队")?;
            let key = format!("ui-relay-{}", Uuid::parse_str(&key)?);
            delivery::relay(&mut db, op, &role, &to, &body, timeout, Some(&key))
        }
    }
}

pub(super) async fn perform(
    State(p): State<Panel>,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> Response {
    let events = p.events.clone();
    in_project(p, headers, true, move |root, _| {
        // Mark the project busy before a possibly long managed operation.
        invalidate(&events);
        response(execute(root, action))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::super::views::state;
    use super::*;

    #[test]
    fn editor_conflicts_and_invalid_configs_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let db = Store::open(dir.path()).unwrap();
        team::bootstrap(&db).unwrap();
        let preview = state(&db).unwrap();
        assert_eq!(preview["team"]["state"], "empty");
        assert!(!dir.path().join("team.toml").exists());
        let save = |before: Option<&str>, text: &str| {
            execute(
                &db.root,
                Action::Save {
                    before: before.map(str::to_owned),
                    text: text.to_owned(),
                    revision: None,
                    selections: vec![],
                },
            )
        };
        save(None, team::SAMPLE).unwrap();
        assert!(save(None, team::SAMPLE).is_err());
        assert!(save(Some(team::SAMPLE), "version=999").is_err());
        assert_eq!(
            team::config(&db.root).unwrap().as_deref(),
            Some(team::SAMPLE)
        );
    }
}
