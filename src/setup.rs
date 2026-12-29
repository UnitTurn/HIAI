//! Project and user hook installation. Approval and trust settings belong to the host.
use crate::identity::Host;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

const BOM: &[u8] = b"\xef\xbb\xbf";
const EVENTS: [&str; 6] = [
    "SessionStart",
    "UserPromptSubmit",
    "PostToolUse",
    "Stop",
    "Interrupt",
    "SessionEnd",
];

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Project,
    Global,
}

impl Scope {
    fn suffix(self) -> &'static str {
        match self {
            Self::Project => "",
            Self::Global => " --global",
        }
    }
    fn group(self) -> &'static str {
        match self {
            Self::Project => "hiai",
            Self::Global => "hiai-global",
        }
    }
}

fn quote(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .context("请使用 Unicode 路径")?
        .trim_start_matches(r"\\?\");
    ensure!(
        path.chars()
            .all(|c| c.is_alphanumeric() || r":.-_\/ ".contains(c)),
        "当前路径含 shell 特殊字符，不能自动安装钩子"
    );
    if path
        .chars()
        .all(|c| c.is_alphanumeric() || r":.-_\/".contains(c))
    {
        return Ok(path.to_owned());
    }
    Ok(format!("\"{path}\""))
}

fn executable() -> Result<String> {
    let exe = quote(&std::env::current_exe()?)?;
    if cfg!(windows) && exe.starts_with('"') {
        Ok(format!("cmd.exe /d /c call {exe}"))
    } else {
        Ok(exe)
    }
}

fn commands(base: &str, scope: Scope, event: &str) -> Value {
    let cmd = format!("{base} hook codex{}", scope.suffix());
    let timeout = match event {
        "Interrupt" => 1,
        "SessionEnd" => 3,
        _ => 10,
    };
    let mut handlers = vec![json!({"type":"command","command":cmd,"timeout":timeout})];
    if matches!(event, "UserPromptSubmit" | "PostToolUse") {
        handlers.push(
            json!({"type":"command","async":true,"command":format!("{cmd} --watch"),"timeout":620}),
        );
    }
    json!({"hooks":handlers})
}

fn agy_spec(base: &str, scope: Scope) -> Value {
    // AGY lifecycle events use flat command handlers (tool matchers use groups).
    let handler = |name: &str| {
        json!({
            "name":format!("{}-{name}",scope.group()),"type":"command",
            "command":format!("{base} hook agy{}",scope.suffix()),"timeout":10
        })
    };
    json!({"SessionStart":[handler("start")],"PreInvocation":[handler("receive")],"Stop":[handler("stop")]})
}

fn executable_is_hiai(prefix: &str) -> bool {
    let raw = prefix.strip_prefix("cmd.exe /d /c call ").unwrap_or(prefix);
    let tool = if let Some(path) = raw.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        path
    } else if raw.contains(' ') {
        return false;
    } else {
        raw
    };
    if !tool
        .chars()
        .all(|c| c.is_alphanumeric() || r":.-_\/ ".contains(c))
    {
        return false;
    }
    let name = tool.rsplit(['/', '\\']).next().unwrap_or(tool);
    name.eq_ignore_ascii_case("hiai") || name.eq_ignore_ascii_case("hiai.exe")
}

fn codex_handlers(config: &Value) -> impl Iterator<Item = &Value> {
    config["hooks"]
        .as_object()
        .into_iter()
        .flat_map(|events| events.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter(|group| group["enabled"] != false)
        .filter_map(|group| group["hooks"].as_array())
        .flatten()
}

fn agy_handlers(group: &Value) -> impl Iterator<Item = &Value> {
    group
        .as_object()
        .into_iter()
        .flat_map(|fields| fields.values())
        .filter_map(Value::as_array)
        .flatten()
}

fn merge(mut current: Value, base: &str, scope: Scope, codex: bool, remove: bool) -> Result<Value> {
    let entries = current.as_object_mut().context("hooks.json 应为对象")?;
    if !codex {
        let spec = agy_spec(base, scope);
        if let Some(found) = entries.get(scope.group()) {
            ensure!(
                found == &spec,
                "已有 {} 组包含自定义钩子，请先处理冲突",
                scope.group()
            );
        }
        if remove {
            entries.remove(scope.group());
        } else {
            entries.insert(scope.group().into(), spec);
        }
        return Ok(current);
    }
    if remove && !entries.contains_key("hooks") {
        return Ok(current);
    }
    let hooks = entries
        .entry("hooks")
        .or_insert(json!({}))
        .as_object_mut()
        .context("Codex hooks 必须为对象")?;
    let suffix = format!(" hook codex{}", scope.suffix());
    for event in EVENTS {
        if remove && !hooks.contains_key(event) {
            continue;
        }
        let item = commands(base, scope, event);
        let groups = hooks
            .entry(event)
            .or_insert(json!([]))
            .as_array_mut()
            .context("Codex 事件配置应为数组")?;
        // Do not remove a whole group when it also contains other commands.
        for group in groups.iter().filter(|g| **g != item) {
            let Some(handlers) = group["hooks"].as_array() else {
                continue;
            };
            for handler in handlers {
                let Some(command) = handler["command"].as_str() else {
                    continue;
                };
                ensure!(
                    !command.starts_with(&format!("{base}{suffix} ")),
                    "{event} 中的 HIAI 处理器包含自定义参数，拒绝覆盖"
                );
                let raw = command.strip_suffix(" --watch").unwrap_or(command);
                let Some(prefix) = raw.strip_suffix(&suffix) else {
                    continue;
                };
                let tool = prefix.split(" --project ").next().unwrap_or(prefix);
                ensure!(
                    prefix != base && !executable_is_hiai(tool),
                    "发现修改过或来自其他安装路径的 {event} 钩子，请先处理冲突：{prefix}"
                );
            }
        }
        if remove && groups.contains(&item) {
            groups.retain(|g| g != &item);
            if groups.is_empty() {
                hooks.remove(event);
            }
        } else if !remove && !groups.contains(&item) {
            groups.push(item);
        }
    }
    Ok(current)
}

// Reject indirect paths, including NTFS junctions and broken links. Missing
// ancestors are accepted for planning only, so a preview never creates files.
fn snapshot(path: &Path) -> Result<Option<Vec<u8>>> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| matches!(c, Component::ParentDir)),
        "配置位置必须是无父级跳转的绝对路径"
    );
    #[cfg(windows)]
    ensure!(
        matches!(path.components().next(),Some(Component::Prefix(c)) if matches!(c.kind(),std::path::Prefix::Disk(_)|std::path::Prefix::VerbatimDisk(_))),
        "拒绝网络或设备配置目录"
    );
    for parent in path.ancestors() {
        let md = match fs::symlink_metadata(parent) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                md.file_attributes() & 0x400 == 0,
                "拒绝使用重解析点 {}",
                parent.display()
            );
        }
        ensure!(!md.is_symlink(), "拒绝使用链接路径 {}", parent.display());
        ensure!(
            if parent == path {
                md.is_file()
            } else {
                md.is_dir()
            },
            "配置文件或目录类型不符 {}",
            parent.display()
        );
    }
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn decode(bytes: &[u8]) -> Result<Value> {
    Ok(serde_json::from_slice(
        bytes.strip_prefix(BOM).unwrap_or(bytes),
    )?)
}

/// A surviving project handler takes precedence, even if the original marker
/// was removed or another handler's timeout changed. Never follow its command.
pub fn has_project_handlers(root: &Path, host: Host) -> bool {
    let Some(dir) = root.to_str() else {
        return false;
    };
    let dir = dir.trim_start_matches(r"\\?\");
    let marker = snapshot(&root.join(".hiai/hook-origin.txt")).ok().flatten();
    let saved = marker
        .as_ref()
        .and_then(|raw| std::str::from_utf8(raw).ok())
        .map(str::trim);
    let path = root
        .join(if host == Host::Codex {
            ".codex"
        } else {
            ".agents"
        })
        .join("hooks.json");
    let Some(data) = snapshot(&path).ok().flatten() else {
        return false;
    };
    let Ok(config) = decode(&data) else {
        return false;
    };
    let belongs = |handler: &Value| -> bool {
        if handler["enabled"] == false || handler.get("type").is_some_and(|t| t != "command") {
            return false;
        }
        let Some(cmd) = handler["command"].as_str().map(str::trim) else {
            return false;
        };
        let base = if host == Host::Codex {
            cmd.strip_suffix(" --watch")
                .unwrap_or(cmd)
                .strip_suffix(" hook codex")
        } else {
            cmd.strip_suffix(" hook agy")
        };
        let Some(base) = base else { return false };
        let Some((tool, project)) = base.rsplit_once(" --project ") else {
            return false;
        };
        let project = project
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(project);
        let same_dir = if cfg!(windows) {
            dir.replace('\\', "/")
                .eq_ignore_ascii_case(&project.replace('\\', "/"))
        } else {
            dir == project
        };
        same_dir && (executable_is_hiai(tool) || saved == Some(base))
    };
    if host == Host::Codex {
        return codex_handlers(&config).any(belongs);
    }
    config["hiai"]["enabled"] != false && agy_handlers(&config["hiai"]).any(belongs)
}

/// Compare installed handlers without executing them or inspecting trust
/// databases. The hosts retain their own independent approval decisions.
pub(crate) fn healthy(dir: &Path, host: Host, global: Option<&str>) -> bool {
    let marker;
    let (dir, base, scope) = if let Some(base) = global {
        (dir.to_owned(), base, Scope::Global)
    } else {
        let Ok(Some(bytes)) = snapshot(&dir.join(".hiai/hook-origin.txt")) else {
            return false;
        };
        marker = bytes;
        let Some(base) = std::str::from_utf8(&marker)
            .ok()
            .and_then(|s| s.lines().next())
        else {
            return false;
        };
        (
            dir.join(if host == Host::Codex {
                ".codex"
            } else {
                ".agents"
            }),
            base,
            Scope::Project,
        )
    };
    let Ok(Some(raw)) = snapshot(&dir.join("hooks.json")) else {
        return false;
    };
    if raw.len() > 4 * 1024 * 1024 {
        return false;
    }
    let Ok(config) = decode(&raw) else {
        return false;
    };
    let good = |h: &Value, expected: &Value| {
        h["enabled"] != false
            && h["type"] == "command"
            && h["command"] == expected["command"]
            && h["async"].as_bool().unwrap_or(false) == expected["async"].as_bool().unwrap_or(false)
    };
    if host == Host::Codex {
        return EVENTS.iter().all(|&event| {
            let expected = commands(base, scope, event);
            expected["hooks"].as_array().is_some_and(|handlers| {
                handlers.iter().all(|expected| {
                    config["hooks"][event]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|g| g["enabled"] != false)
                        .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
                        .filter(|h| good(h, expected))
                        .count()
                        == 1
                })
            })
        });
    }
    let actual = &config[scope.group()];
    actual["enabled"] != false
        && agy_spec(base, scope).as_object().is_some_and(|events| {
            events.iter().all(|(event, expected)| {
                actual[event]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|h| good(h, &expected[0]))
                    .count()
                    == 1
            })
        })
}

struct Change {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

fn replace(path: &Path, expected: Option<&[u8]>, updated: Option<&[u8]>) -> Result<()> {
    ensure!(
        snapshot(path)?.as_deref() == expected,
        "配置刚被其他进程修改，请重新执行"
    );
    if expected == updated {
        return Ok(());
    }
    let Some(updated) = updated else {
        fs::remove_file(path)?;
        return Ok(());
    };
    let dir = path.parent().context("找不到配置目录")?;
    fs::create_dir_all(dir)?;
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(updated)?;
    if expected.is_some() {
        tmp.as_file()
            .set_permissions(fs::metadata(path)?.permissions())?;
    }
    tmp.as_file().sync_all()?;
    if expected.is_some() {
        ensure!(snapshot(path)?.as_deref() == expected, "写入前发现并发修改");
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

fn commit(changes: &[Change]) -> Result<()> {
    for (idx, step) in changes.iter().enumerate() {
        if let Err(error) = replace(&step.path, step.before.as_deref(), step.after.as_deref()) {
            let mut failures = Vec::new();
            for prior in changes[..idx].iter().rev() {
                if let Err(e) =
                    replace(&prior.path, prior.after.as_deref(), prior.before.as_deref())
                {
                    failures.push(format!("{} ({e})", prior.path.display()));
                }
            }
            return Err(error).with_context(|| {
                if failures.is_empty() {
                    format!("无法修改 {}，已撤回本次写入", step.path.display())
                } else {
                    format!(
                        "无法修改 {}。这些位置未能撤回，请核对 {}",
                        step.path.display(),
                        failures.join(", ")
                    )
                }
            });
        }
    }
    Ok(())
}

struct Install {
    scope: Scope,
    codex: PathBuf,
    agy: PathBuf,
    marker: PathBuf,
    base: String,
}

/// Only files that did not exist before installation may be deleted. A legacy
/// one-line marker proves the old prefix, but never ownership of an entire file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    paths: [PathBuf; 2],
    created: [bool; 2],
}

fn decode_config(before: Option<&[u8]>, path: &Path) -> Result<Value> {
    match before {
        Some(bytes) => {
            decode(bytes).with_context(|| format!("无效 JSON，未覆盖 {}", path.display()))
        }
        None => Ok(json!({})),
    }
}

/// Without an origin marker, a path alone cannot establish ownership. Recover
/// only when both hosts have a complete, unmodified set from the same executable.
fn recover_origin(codex: &Value, agy: &Value, current: &str) -> Result<Option<String>> {
    let mut candidates = BTreeSet::<&str>::new();
    let group = Scope::Global.group();
    let mut count = 0;
    for (host, handler) in codex_handlers(codex)
        .map(|h| ("codex", h))
        .chain(agy_handlers(&agy[group]).map(|h| ("agy", h)))
    {
        let Some(cmd) = handler["command"].as_str() else {
            continue;
        };
        let Some((prefix, _)) = cmd.split_once(&format!(" hook {host} --global")) else {
            continue;
        };
        if executable_is_hiai(prefix) || prefix == current {
            if host == "codex" {
                count += 1;
            }
            candidates.insert(prefix);
        }
    }
    if candidates.is_empty() {
        ensure!(
            agy.get(group).is_none(),
            "现有 {group} 配置来源不明，拒绝覆盖"
        );
        return Ok(None);
    }
    let previous = *candidates.first().unwrap();
    let complete = EVENTS.iter().all(|event| {
        codex["hooks"][*event]
            .as_array()
            .is_some_and(|groups| groups.contains(&commands(previous, Scope::Global, event)))
    });
    ensure!(
        candidates.len() == 1
            && count == 8
            && complete
            && agy[group] == agy_spec(previous, Scope::Global),
        "缺少 global-origin.txt，旧处理器不完整、路径不一致或有自定义内容，未修改配置。请核对旧路径 {candidates:?}"
    );
    Ok(Some(previous.to_owned()))
}

impl Install {
    fn run(&self, remove: bool, dry_run: bool) -> Result<Value> {
        ensure!(
            !self
                .codex
                .to_string_lossy()
                .eq_ignore_ascii_case(&self.agy.to_string_lossy()),
            "两个宿主不能共用 hooks.json"
        );
        let paths = [self.codex.clone(), self.agy.clone()];
        let marker = snapshot(&self.marker)?;
        let mut lines = std::str::from_utf8(marker.as_deref().unwrap_or_default())?.lines();
        let prefix = lines.next();
        let mut origin = Origin {
            paths: paths.clone(),
            created: [false, false],
        };
        if self.scope == Scope::Global
            && let Some(meta) = lines.next()
        {
            origin = serde_json::from_str(meta).context("全局安装来源记录无效")?;
            ensure!(
                origin.paths == paths,
                "宿主配置路径已变动。请先用原配置目录卸载，原路径为 {} 和 {}",
                origin.paths[0].display(),
                origin.paths[1].display()
            );
        }
        ensure!(
            lines.next().is_none() && (marker.is_none() || prefix.is_some()),
            "安装标记内容无效"
        );
        let old = [snapshot(&self.codex)?, snapshot(&self.agy)?];
        let configs = [
            decode_config(old[0].as_deref(), &self.codex)?,
            decode_config(old[1].as_deref(), &self.agy)?,
        ];
        let recovered = if self.scope == Scope::Global && marker.is_none() {
            recover_origin(&configs[0], &configs[1], &self.base)?
        } else {
            None
        };
        let previous = prefix.or(recovered.as_deref()).unwrap_or(&self.base);
        ensure!(
            !previous.is_empty() && !previous.chars().any(char::is_control),
            "安装标记无效，拒绝覆盖"
        );
        let command_root = if remove {
            previous.to_owned()
        } else {
            self.base.clone()
        };
        let mut plan = Vec::new();
        for (index, (before, config)) in old.into_iter().zip(configs).enumerate() {
            let path = &paths[index];
            let codex = index == 0;
            if remove && before.is_none() {
                continue;
            }
            if self.scope == Scope::Global {
                if before.is_none() {
                    origin.created[index] = true;
                } else if origin.created[index] {
                    let clean = merge(json!({}), previous, self.scope, codex, false)?;
                    let pristine =
                        before.as_deref() == Some(serde_json::to_vec_pretty(&clean)?.as_slice());
                    if remove && pristine {
                        plan.push(Change {
                            path: path.clone(),
                            before,
                            after: None,
                        });
                        continue;
                    }
                    // Once edited, never infer whole-file ownership again.
                    if !pristine {
                        origin.created[index] = false;
                    }
                }
            }
            let cleaned = if previous != self.base || remove {
                merge(config.clone(), previous, self.scope, codex, true)?
            } else {
                config.clone()
            };
            let updated = if remove {
                cleaned
            } else {
                merge(cleaned, &self.base, self.scope, codex, false)?
            };
            if updated != config {
                let mut buf = Vec::new();
                if before.as_ref().is_some_and(|v| v.starts_with(BOM)) {
                    buf.extend_from_slice(BOM);
                }
                serde_json::to_writer_pretty(&mut buf, &updated)?;
                plan.push(Change {
                    path: path.clone(),
                    before,
                    after: Some(buf),
                });
            }
        }
        let new_marker = if remove {
            None
        } else if self.scope == Scope::Global {
            Some(format!("{}\n{}", self.base, serde_json::to_string(&origin)?).into_bytes())
        } else {
            Some(self.base.as_bytes().to_vec())
        };
        if marker != new_marker {
            plan.push(Change {
                path: self.marker.clone(),
                before: marker,
                after: new_marker,
            });
        }
        for change in &plan {
            if change.before.is_some() {
                ensure!(
                    !fs::metadata(&change.path)?.permissions().readonly(),
                    "配置文件只读，未覆盖 {}",
                    change.path.display()
                );
            }
        }
        if !dry_run {
            commit(&plan)?;
        }
        Ok(json!({
            "action":if remove{"uninstall"}else{"install"},
            "scope":if self.scope==Scope::Global{"global"}else{"project"},
            "dry_run":dry_run,
            "changed":plan.iter().map(|p|&p.path).collect::<Vec<_>>(),
            "command_root":command_root,
            "trust":if remove{""}else{"请在 Codex 桌面版「设置 → 钩子」或 CLI /hooks 中审查并信任 HIAI。仅配置处理器，不修改宿主信任设置。"}
        }))
    }
}

pub fn apply(root: &Path, remove: bool, dry_run: bool) -> Result<Value> {
    Install {
        scope: Scope::Project,
        codex: root.join(".codex/hooks.json"),
        agy: root.join(".agents/hooks.json"),
        marker: root.join(".hiai/hook-origin.txt"),
        base: format!("{} --project {}", executable()?, quote(root)?),
    }
    .run(remove, dry_run)
}

pub fn apply_global(
    codex_dir: &Path,
    agy_dir: &Path,
    state_dir: &Path,
    remove: bool,
    dry_run: bool,
) -> Result<Value> {
    Install {
        scope: Scope::Global,
        codex: codex_dir.join("hooks.json"),
        agy: agy_dir.join("hooks.json"),
        marker: state_dir.join("global-origin.txt"),
        base: executable()?,
    }
    .run(remove, dry_run)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(root: &Path) -> Install {
        Install {
            scope: Scope::Global,
            codex: root.join("test-codex/hooks.json"),
            agy: root.join("test-agy/hooks.json"),
            marker: root.join("state/global-origin.txt"),
            base: "C:/test/hiai.exe".to_string(),
        }
    }
    fn write(file: &Path, body: &[u8]) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, body).unwrap();
    }

    #[test]
    fn preserves_other_hooks_and_is_idempotent() {
        for scope in [Scope::Project, Scope::Global] {
            for codex in [true, false] {
                let orig = if codex {
                    json!({"hooks":{"Stop":[{"custom":1}]},"v":4})
                } else {
                    json!({"custom":{"Stop":[{}]}})
                };
                let added = merge(orig.clone(), "hiai", scope, codex, false).unwrap();
                assert_eq!(
                    added,
                    merge(added.clone(), "hiai", scope, codex, false).unwrap()
                );
                assert_eq!(orig, merge(added, "hiai", scope, codex, true).unwrap());
            }
        }
    }

    #[test]
    fn new_install_preview_migration_and_remove() -> Result<()> {
        let d = tempfile::tempdir()?;
        let mut f = fixture(d.path());
        let empty = f.run(true, false)?;
        assert_eq!(empty["changed"], json!([]));
        let preview = f.run(false, true)?;
        assert_eq!(preview["changed"].as_array().unwrap().len(), 3);
        assert_eq!(d.path().read_dir()?.count(), 0);
        assert_eq!(f.run(false, false)?["changed"], preview["changed"]);
        assert_eq!(f.run(false, false)?["changed"], json!([]));
        let c = decode(&fs::read(&f.codex)?)?;
        let a = decode(&fs::read(&f.agy)?)?;
        assert_eq!(
            c["hooks"]["PostToolUse"][0]["hooks"][1]["command"],
            "C:/test/hiai.exe hook codex --global --watch"
        );
        assert_eq!(
            a["hiai-global"]["PreInvocation"][0]["command"],
            "C:/test/hiai.exe hook agy --global"
        );
        assert!(!c.to_string().contains("--project") && !a.to_string().contains("--project"));
        f.base = "C:/new/hiai.exe".to_string();
        f.run(false, false)?;
        assert!(!fs::read_to_string(&f.codex)?.contains("C:/test"));
        assert!(!fs::read_to_string(&f.agy)?.contains("C:/test"));
        assert_eq!(
            fs::read_to_string(&f.marker)?.lines().next(),
            Some(f.base.as_str())
        );
        let v = f.run(true, true)?;
        assert!(f.marker.exists());
        assert_eq!(f.run(true, false)?["changed"], v["changed"]);
        assert!(!f.marker.exists());
        assert!(!f.codex.exists() && !f.agy.exists());
        assert_eq!(f.run(true, false)?["changed"], json!([]));
        Ok(())
    }

    #[test]
    fn preserve_bom_and_unknown_settings() -> Result<()> {
        let d = tempfile::tempdir()?;
        let f = fixture(d.path());
        let c = json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"backup"}]}]},"meta":"保留"});
        let a = json!({"hiai":{"SessionStart":[{"command":"local"}]},"another":{"enabled":false}});
        write(&f.codex, &[BOM, c.to_string().as_bytes()].concat());
        write(&f.agy, a.to_string().as_bytes());
        f.run(false, false)?;
        f.run(true, false)?;
        assert!(fs::read(&f.codex)?.starts_with(BOM));
        assert_eq!(decode(&fs::read(&f.codex)?)?, c);
        assert_eq!(decode(&fs::read(&f.agy)?)?, a);
        Ok(())
    }

    #[test]
    fn corrupted_or_custom_config_is_never_replaced() -> Result<()> {
        let d = tempfile::tempdir()?;
        let f = fixture(d.path());
        let c = b"{}";
        write(&f.codex, c);
        for invalid in ["{", "[]", r#"{"hiai-global":{"custom":true}}"#] {
            write(&f.agy, invalid.as_bytes());
            assert!(f.run(false, false).is_err());
            assert_eq!(fs::read(&f.codex)?, c);
            assert_eq!(fs::read_to_string(&f.agy)?, invalid);
            assert!(!f.marker.exists());
        }
        Ok(())
    }

    #[test]
    fn rollback_keeps_a_concurrent_edit() -> Result<()> {
        let d = tempfile::tempdir()?;
        let f = fixture(d.path());
        write(&f.codex, b"initial");
        write(&f.agy, b"concurrent");
        let changes = [
            Change {
                path: f.codex.clone(),
                before: Some(b"initial".to_vec()),
                after: Some(b"installed".to_vec()),
            },
            Change {
                path: f.agy.clone(),
                before: Some(b"expected".to_vec()),
                after: Some(b"installed".to_vec()),
            },
        ];
        assert!(commit(&changes).is_err());
        assert_eq!(fs::read(&f.codex)?, b"initial");
        assert_eq!(fs::read(&f.agy)?, b"concurrent");
        Ok(())
    }

    #[test]
    fn custom_codex_groups_and_overlapping_targets_are_rejected() -> Result<()> {
        let d = tempfile::tempdir()?;
        let mut f = fixture(d.path());
        f.run(false, false)?;
        let mut changed = decode(&fs::read(&f.codex)?)?;
        changed["hooks"]["Stop"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"command":"user-command"}));
        let old = changed.to_string();
        write(&f.codex, old.as_bytes());
        assert!(f.run(true, false).is_err());
        assert_eq!(fs::read_to_string(&f.codex)?, old);
        assert!(f.marker.exists());
        f.codex = f.agy.clone();
        assert!(f.run(false, true).is_err());
        Ok(())
    }

    #[test]
    fn stale_marker_does_not_suppress_global_handlers() -> Result<()> {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let root = parent.path().canonicalize()?;
        let p = Install {
            scope: Scope::Project,
            codex: root.join(".codex/hooks.json"),
            agy: root.join(".agents/hooks.json"),
            marker: root.join(".hiai/hook-origin.txt"),
            base: format!("hiai --project {}", quote(&root)?),
        };
        write(&p.marker, p.base.as_bytes());
        assert!(!has_project_handlers(&root, Host::Codex));
        p.run(false, false)?;
        assert!(has_project_handlers(&root, Host::Codex));
        assert!(has_project_handlers(&root, Host::AgyCli));
        fs::remove_file(&p.codex)?;
        assert!(!has_project_handlers(&root, Host::Codex));
        assert!(has_project_handlers(&root, Host::Agy));
        Ok(())
    }

    #[test]
    fn partial_project_handlers_are_detected_without_origin() -> Result<()> {
        let d = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let root = d.path().canonicalize()?;
        let base = format!("C:/tools/hiai.exe --project {}", quote(&root)?);
        let c = root.join(".codex/hooks.json");
        let a = root.join(".agents/hooks.json");
        let mut group = commands(&base, Scope::Project, "UserPromptSubmit");
        group["hooks"][0]["timeout"] = json!(27);
        group["hooks"].as_array_mut().unwrap().pop();
        let project = json!({"hooks":{"UserPromptSubmit":[group]}});
        write(&c, &serde_json::to_vec(&project)?);
        let mut agy = agy_spec(&base, Scope::Project);
        agy.as_object_mut().unwrap().remove("Stop");
        agy["PreInvocation"][0]["timeout"] = json!(20);
        write(&a, &serde_json::to_vec(&json!({"hiai":agy}))?);
        assert!(has_project_handlers(&root, Host::Codex));
        assert!(has_project_handlers(&root, Host::Agy));
        write(
            &root.join(".hiai/hook-origin.txt"),
            format!("{base}\r\n").as_bytes(),
        );
        assert!(has_project_handlers(&root, Host::Codex));
        for cmd in [
            "C:/tools/hiai.exe hook codex --global".to_string(),
            format!("C:/other/helper.exe --project {} hook codex", quote(&root)?),
            format!("echo {base} hook codex"),
            "hiai.exe --project D:/different hook codex".to_string(),
        ] {
            let unrelated = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{"command":cmd}]}]}});
            write(&c, &serde_json::to_vec(&unrelated)?);
            assert!(!has_project_handlers(&root, Host::Codex));
        }
        write(
            &a,
            &serde_json::to_vec(&json!({"hiai-global":agy_spec("hiai",Scope::Global)}))?,
        );
        assert!(!has_project_handlers(&root, Host::AgyCli));
        Ok(())
    }

    #[test]
    fn missing_marker_requires_a_complete_pair_and_never_deletes_files() -> Result<()> {
        let d = tempfile::tempdir()?;
        let mut f = fixture(d.path());
        f.run(false, false)?;
        fs::remove_file(&f.marker)?;
        f.base = "C:/new/hiai.exe".into();
        assert_eq!(f.run(true, true)?["command_root"], "C:/test/hiai.exe");
        f.run(false, false)?;
        assert!(fs::read_to_string(&f.codex)?.contains("C:/new/"));
        fs::remove_file(&f.marker)?;
        let good = fs::read(&f.codex)?;
        let mut altered = decode(&good)?;
        altered["hooks"]["Stop"][0]["hooks"][0]["timeout"] = json!(99);
        write(&f.codex, &serde_json::to_vec(&altered)?);
        let previous = fs::read(&f.agy)?;
        let err = f.run(true, false).unwrap_err().to_string();
        assert!(err.contains("C:/new/hiai.exe"));
        assert!(f.run(false, false).is_err());
        assert_eq!(fs::read(&f.agy)?, previous);
        write(&f.codex, &good);
        f.run(true, false)?;
        assert!(f.codex.is_file() && f.agy.is_file());
        assert_eq!(decode(&fs::read(f.agy)?)?, json!({}));
        Ok(())
    }

    #[test]
    fn existing_or_modified_files_survive_and_moved_profiles_require_review() -> Result<()> {
        let d = tempfile::tempdir()?;
        let mut f = fixture(d.path());
        write(&f.codex, b"{}");
        f.run(false, false)?;
        let previous = f.codex.clone();
        f.codex = d.path().join("different/hooks.json");
        assert!(f.run(true, false).is_err());
        assert!(f.run(false, true).is_err());
        assert!(!f.codex.exists() && f.marker.exists());
        f.codex = previous;
        let mut agy = decode(&fs::read(&f.agy)?)?;
        agy["custom"] = json!({"enabled":false});
        write(&f.agy, &serde_json::to_vec(&agy)?);
        f.run(true, false)?;
        assert!(f.codex.is_file());
        assert_eq!(
            decode(&fs::read(&f.agy)?)?,
            json!({"custom":{"enabled":false}})
        );
        Ok(())
    }
}
