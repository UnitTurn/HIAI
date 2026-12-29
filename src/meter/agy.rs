//! AGY Desktop reports completed model steps at the top level. Never
//! combine it with a second transcript or a nested tool/usage record.
use super::{Reading, Sample, utc_ms};
use crate::{
    identity::{Host, Peer},
    routing,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

const MAX_SAFE: u64 = 9_007_199_254_740_991;

fn desktop(peer: Peer) -> bool {
    peer.host == Host::Agy && !peer.id.is_nil()
}

pub(super) fn path(root: &Path, peer: Peer) -> Result<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .context("缺少 AGY 桌面用户目录")?;
    locate(root, Path::new(&home), peer)
}

fn locate(root: &Path, home: &Path, peer: Peer) -> Result<PathBuf> {
    ensure!(desktop(peer), "仅支持 AGY 桌面原会话");
    ensure!(
        routing::local_root(root).is_some(),
        "项目目录必须为普通本地目录"
    );
    // Inspect each original parent before canonicalization, including any
    // junction above the profile. The caller owns project/role authorization.
    let home = routing::local_root(home).context("AGY 用户目录必须为普通本地目录")?;
    let dir = home
        .join(".gemini")
        .join("antigravity")
        .join("brain")
        .join(peer.id.to_string())
        .join(".system_generated")
        .join("logs");
    let file = routing::local_root(&dir)
        .context("缺少可信的 AGY 会话计量目录")?
        .join("transcript.jsonl");
    check_file(&file)?;
    Ok(file)
}

#[cfg(windows)]
fn check_file(path: &Path) -> Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, GetFileInformationByHandle,
    };
    // Metadata access only, without following a final reparse point. The
    // streaming owner must check its own handle in case of a later replacement.
    let file = std::fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed handle and writable output live through this call.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    ensure!(
        ok != 0
            && info.nNumberOfLinks == 1
            && info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                == 0,
        "AGY 计量文件必须是无链接的普通文件"
    );
    Ok(())
}

#[cfg(not(windows))]
fn check_file(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file(), "AGY 计量文件必须为普通文件");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "AGY 计量文件不能为硬链接");
    }
    Ok(())
}

// Serde's derived struct visitor consumes all unlisted fields as IgnoredAny.
// Only borrow the discriminators, timestamp and model for this call.
#[derive(Deserialize)]
struct Step<'a> {
    #[serde(borrow, rename = "type")]
    kind: Option<&'a str>,
    #[serde(borrow)]
    source: Option<&'a str>,
    #[serde(borrow)]
    status: Option<&'a str>,
    step_index: Option<u64>,
    #[serde(borrow)]
    created_at: Option<&'a str>,
    #[serde(borrow)]
    model: Option<&'a str>,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

fn valid_model(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn parse(peer: Peer, line: &[u8]) -> Reading {
    if !desktop(peer) {
        return Reading::Invalid;
    }
    // A derived struct can also deserialize from a positional array. Only a
    // named, top-level object is evidence of an independent planner step.
    match line.trim_ascii_start().first().copied() {
        None => return Reading::Skip,
        Some(b'{') => {}
        _ => return Reading::Invalid,
    }
    let Ok(step) = serde_json::from_slice::<Step<'_>>(line) else {
        return Reading::Invalid;
    };
    if step.kind != Some("PLANNER_RESPONSE")
        || step.source != Some("MODEL")
        || step.status != Some("DONE")
    {
        return Reading::Skip;
    }
    let (Some(index), Some(at_ms), Some(model), Some(input), Some(output)) = (
        step.step_index,
        step.created_at.and_then(utc_ms),
        step.model,
        step.input_tokens,
        step.output_tokens,
    ) else {
        return Reading::Invalid;
    };
    if !valid_model(model)
        || index > MAX_SAFE
        || input > MAX_SAFE
        || output > MAX_SAFE
        || step.cache_read_tokens.is_some_and(|n| n > MAX_SAFE)
    {
        return Reading::Invalid;
    }
    Reading::Sample(Sample {
        key: index.to_string(),
        at_ms,
        model: model.to_owned(),
        input,
        // AGY reports cache reads separately. They can exceed raw input.
        cached: step.cache_read_tokens,
        output,
        reasoning: None,
        turn: None,
    })
}
