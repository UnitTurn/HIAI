//! Process and installation commands bypass interactive sender selection.
use super::{explicit_or_here, project, stdin};
use crate::{global::Profile, hook, identity::Host, setup, store::Store};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use uuid::Uuid;

pub(super) fn board(port: u16, no_open: bool, fps: Option<u8>) -> Result<Value> {
    let key = if port == 0 {
        None
    } else {
        Some(Profile::discover()?.board_key(port)?)
    };
    crate::web::serve_board(port, !no_open, key, fps)
}

pub(super) fn ui(dir: Option<&Path>, port: u16, no_open: bool, all: bool) -> Result<Value> {
    let root = if all {
        None
    } else {
        let path = project(dir)?;
        (dir.is_some() || path.join(".hiai").exists() || path.join("team.toml").exists())
            .then_some(path)
    };
    crate::web::serve(root.as_deref(), port, !no_open)
}

pub(super) fn configure(
    dir: Option<&Path>,
    global: bool,
    remove: bool,
    dry_run: bool,
) -> Result<Value> {
    if global {
        return Profile::discover()?.install(remove, dry_run);
    }
    let root = explicit_or_here(dir)?;
    if !dry_run && !remove {
        Store::open(&root)?;
    }
    setup::apply(&root.canonicalize()?, remove, dry_run)
}

pub(super) fn callback(
    dir: Option<&Path>,
    global: bool,
    host: Host,
    watch: bool,
    seconds: u64,
) -> Result<Value> {
    let payload = stdin(16 * 1024 * 1024)?;
    let profile = global.then(Profile::discover).transpose()?;
    let mut db = if let Some(p) = profile.as_ref() {
        let Some(db) = p.mailbox(host, &payload)? else {
            return Ok(json!({}));
        };
        db
    } else {
        Store::open(&project(dir)?)?
    };
    hook::run(&mut db, host, &payload, watch, seconds, profile.as_ref())
}

pub(super) fn wake(root: &Path, id: Uuid) -> Result<Value> {
    let root = crate::routing::local_root(root).context("原会话目录无效")?;
    ensure!(
        crate::routing::from_dir(&root).as_deref() == Some(root.as_path()),
        "原项目登记已变更"
    );
    crate::wake::run(&mut Store::open_registered(&root)?, &id.to_string())?;
    Ok(json!({"state":"done"}))
}
pub(super) fn deliver(root: &Path, id: Uuid) -> Result<Value> {
    crate::delivery::run(
        &mut Store::open(root)?,
        &id.to_string(),
        Duration::from_secs(180),
    )?;
    Ok(json!({"state":"done"}))
}
