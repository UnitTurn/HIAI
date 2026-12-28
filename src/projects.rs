//! Project selection belongs to the browser tab. A grant, never a path from
//! the page, is the authority for reading, editing and messaging in a project.
use crate::{global::Profile, routing, store::Store, team, team_registry};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

const LOCAL: &str = "launch";
pub const WRITING: &str = include_str!("../templates/writing-team.toml");

pub struct Library {
    profile: Profile,
    initial: Option<String>,
    local: Option<PathBuf>,
    local_enrolled: AtomicBool,
    busy: Mutex<HashSet<PathBuf>>,
}

pub struct Operation<'a>(&'a Library, PathBuf);

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        if let Ok(mut busy) = self.0.busy.lock() {
            busy.remove(&self.1);
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Template {
    Development,
    Writing,
    Empty,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Create {
        parent: String,
        name: String,
        template: Template,
        #[serde(default)]
        modes: BTreeMap<String, team_registry::Provision>,
    },
    Attach {
        path: String,
    },
    Detach {
        id: String,
    },
    OpenFolder {
        id: String,
    },
    Pick,
}

fn display(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    if let Some(path) = raw.strip_prefix(r"\\?\") {
        return path.to_owned();
    }
    raw.into_owned()
}

fn checked_name(name: &str) -> Result<()> {
    let path = Path::new(name);
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p)
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    });
    ensure!(
        name == name.trim()
            && !name.is_empty()
            && name.chars().count() <= 100
            && !name.chars().any(char::is_control)
            && !name.ends_with('.')
            && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !reserved
            && !matches!(
                name.to_ascii_lowercase().as_str(),
                ".git" | ".hiai" | ".hiai-user"
            )
            && path.components().count() == 1
            && matches!(path.components().next(), Some(Component::Normal(_))),
        "请输入单个有效的目录名称，不能包含路径或保留名称"
    );
    Ok(())
}

fn folder(raw: &str) -> Result<PathBuf> {
    ensure!(raw.len() <= 32768, "目录路径过长");
    routing::local_root(Path::new(raw))
        .context("请指定已存在的本地绝对目录，不支持网络盘、目录跳转和链接")
}

fn template_text(
    template: Template,
    name: &str,
    mut modes: BTreeMap<String, team_registry::Provision>,
) -> Result<Option<String>> {
    let raw = match template {
        Template::Empty => {
            ensure!(modes.is_empty(), "空白项目尚未配置角色");
            return Ok(None);
        }
        Template::Development => team::SAMPLE,
        Template::Writing => WRITING,
    };
    let mut value: toml::Value = toml::from_str(raw)?;
    value["team"]["name"] = toml::Value::String(name.to_owned());
    for entry in value["members"]
        .as_array_mut()
        .context("内置成员模板无效")?
    {
        let role = entry["role"].as_str().context("模板缺少角色")?;
        if let Some(mode) = modes.remove(role)
            && mode != team_registry::Provision::Managed
        {
            entry
                .as_table_mut()
                .context("角色格式错误")?
                .insert("mode".to_string(), toml::Value::try_from(mode)?);
        }
    }
    ensure!(
        modes.is_empty(),
        "所选角色与模板不一致，请重新打开新建项目窗口"
    );
    let text = toml::to_string_pretty(&value)?;
    team_registry::parse(&text)?;
    Ok(Some(text))
}

impl Library {
    pub fn new(root: Option<&Path>) -> Result<Self> {
        let profile = Profile::discover()?;
        let mut local = None;
        let mut initial = None;
        if let Some(path) = root {
            // Preserve explicit local-only workspaces without implicitly enrolling them.
            let root = profile.checked_root(path)?;
            if !root.join(".hiai/mail.sqlite3").is_file() {
                Store::open(&root)?;
            }
            if let Some(id) = profile.registered_id(&root) {
                initial = Some(id);
            } else {
                initial = Some(LOCAL.to_string());
                local = Some(root);
            }
        }
        Ok(Self {
            profile,
            initial,
            local,
            local_enrolled: AtomicBool::new(false),
            busy: Mutex::new(HashSet::new()),
        })
    }
    pub fn default_id(&self) -> Option<&str> {
        self.initial.as_deref()
    }

    pub fn operation(&self, path: &Path) -> Result<Operation<'_>> {
        let mut pending = self
            .busy
            .lock()
            .map_err(|_| anyhow::anyhow!("无法读取操作状态"))?;
        ensure!(
            pending.insert(path.to_owned()),
            "该项目正在执行其他操作，请稍后再试"
        );
        Ok(Operation(self, path.to_owned()))
    }

    pub fn is_busy(&self, path: &Path) -> bool {
        self.busy.lock().map(|v| v.contains(path)).unwrap_or(true)
    }

    fn check(&self, id: &str, root: &Path) -> Result<()> {
        ensure!(
            self.profile.checked_root(root)? == root
                && routing::from_dir(root).as_deref() == Some(root),
            "项目已移动或收件箱不可用，请重新接入"
        );
        let current = self.profile.registered_id(root);
        if id == LOCAL {
            ensure!(
                self.local.as_deref() == Some(root)
                    && !self.local_enrolled.load(Ordering::Acquire)
                    && current.is_none(),
                "本地项目登记已变化，请返回项目库"
            );
        } else {
            ensure!(
                current.as_deref() == Some(id),
                "项目登记已失效，请返回项目库"
            );
        }
        Ok(())
    }

    pub fn resolve(&self, id: &str) -> Result<PathBuf> {
        let root = if id == LOCAL {
            self.local.clone().context("未指定本地项目")?
        } else {
            let uuid = Uuid::parse_str(id).context("无效的项目标识")?;
            self.profile
                .grant(uuid)
                .context("项目已取消登记或不存在")?
                .root
        };
        self.check(id, &root)?;
        Ok(root)
    }

    // Summaries never include role prompts, mail bodies or native addresses.
    fn summary(&self, id: &str, root: &Path) -> Result<Value> {
        self.check(id, root)?;
        let db = Store::inspect(root)?;
        let (state, title, roles, ready, codex, agy, native_count, offline, sleeping) =
            match team::status(&db) {
                Ok(t) => {
                    let members = t["members"].as_array().context("缺少团队成员")?;
                    let codex = members.iter().filter(|m| m["harness"] == "codex").count();
                    let ready = members.iter().filter(|m| m["phase"] == "ready").count();
                    (
                        t["state"].clone(),
                        t["name"].clone(),
                        members.len(),
                        ready,
                        codex,
                        members.len() - codex,
                        t["native_count"].as_u64().unwrap_or(0),
                        t["offline"].as_u64().unwrap_or(0),
                        t["sleeping"].as_u64().unwrap_or(0),
                    )
                }
                Err(_) => (json!("invalid"), Value::Null, 0, 0, 0, 0, 0, 0, 0),
            };
        let last:Option<i64>=db.conn.query_row("SELECT max(ts) FROM (SELECT max(created) ts FROM messages UNION ALL SELECT max(touched) FROM peers WHERE host <> 'operator')",[],|row|row.get(0))?;
        let doctor = self.profile.doctor(root);
        Ok(
            json!({"state":state,"team_name":title,"members":roles,"ready":ready,"codex":codex,"agy":agy,
            "last":last,"codex_route":doctor["codex_route"],"agy_route":doctor["agy_route"],"native_count":native_count,"offline":offline,"sleeping":sleeping}),
        )
    }

    fn entries(&self) -> Result<(Vec<(String, PathBuf)>, usize)> {
        let (records, invalid) = self.profile.registrations()?;
        let mut entries: Vec<_> = records.into_iter().map(|g| (g.id, g.root)).collect();
        if let Some(root) = &self.local {
            if self.profile.registered_id(root).is_some() {
                self.local_enrolled.store(true, Ordering::Release);
            }
            if !self.local_enrolled.load(Ordering::Acquire) {
                entries.push((LOCAL.to_string(), root.clone()))
            }
        }
        Ok((entries, invalid))
    }

    // After entries() validates both locations, subscribe to the grant
    // directory or its private parent while waiting for the first grant.
    // Never watch the user's home or create it for a read-only view.
    fn registry_watch(&self) -> HashSet<PathBuf> {
        let grants = self.profile.grants();
        grants
            .ancestors()
            .take(2)
            .find(|p| p.is_dir())
            .map(Path::to_owned)
            .into_iter()
            .collect()
    }

    /// The board needs only eligible IDs and their team sizes for layout.
    /// Skip the management catalog's path, hook diagnostics and activity logs.
    pub(crate) fn board_teams(&self) -> Result<Vec<(String, usize)>> {
        let (entries, _) = self.entries()?;
        let mut rows = Vec::new();
        for (id, root) in entries {
            if self.check(&id, &root).is_ok()
                && let Ok(Some(text)) = team::config(&root)
                && let Ok(spec) = team_registry::parse(&text)
                && !spec.members.is_empty()
                && self.check(&id, &root).is_ok()
            {
                rows.push((id, spec.members.len()));
            }
        }
        rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(rows)
    }

    /// Subscribe before a tab requests its first snapshot. No team contents
    /// are required to discover the approved signal directories.
    pub fn watch_paths(&self) -> Result<HashSet<PathBuf>> {
        let (entries, _) = self.entries()?;
        let mut roots = self.registry_watch();
        for (id, root) in entries {
            if self.check(&id, &root).is_ok() {
                roots.insert(root.join(".hiai"));
                roots.insert(root);
            }
        }
        Ok(roots)
    }

    pub fn catalog(&self) -> Result<(Value, HashSet<PathBuf>)> {
        let (entries, invalid) = self.entries()?;
        let mut roots = self.registry_watch();
        let mut items = Vec::new();
        for (id, root) in entries {
            let mut row = match self.summary(&id, &root) {
                Ok(value) => {
                    roots.insert(root.clone());
                    roots.insert(root.join(".hiai"));
                    value
                }
                Err(err) => {
                    json!({"state":"unavailable","issue":err.to_string().chars().take(240).collect::<String>()})
                }
            };
            row["name"] = json!(root.file_name().and_then(|s| s.to_str()).unwrap_or("HIAI"));
            row["path"] = json!(display(&root));
            row["registered"] = json!(id != LOCAL);
            row["busy"] = json!(self.is_busy(&root));
            row["id"] = json!(id);
            items.push(row);
        }
        items.sort_by(|a, b| {
            b["last"]
                .as_i64()
                .cmp(&a["last"].as_i64())
                .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
        });
        Ok((
            json!({"version":env!("CARGO_PKG_VERSION"),"initial":self.initial,"projects":items,"invalid":invalid,
            "global_installed":self.profile.installed(),"picker":cfg!(windows)}),
            roots,
        ))
    }

    pub fn details(&self, id: &str) -> Result<Value> {
        let root = self.resolve(id)?;
        let db = Store::inspect(&root)?;
        let sessions = crate::native_roles::sessions(&db)?;
        let mut doctor = self.profile.doctor(&root);
        doctor["project"] = json!(display(&root));
        Ok(json!({"id":id,"doctor":doctor,"sessions":sessions}))
    }

    fn attach(&self, path: &Path, config: Option<&str>) -> Result<Value> {
        let root = self.profile.checked_root(path)?;
        let _guard = self.operation(&root)?;
        let db = Store::open(&root)?;
        // Never import a mailbox whose operator belongs to a different root.
        team::operator_id(&db)?;
        if let Some(text) = config {
            team::write_config(&root, None, text)?;
        }
        self.profile.enroll_project(&root)?;
        let id = self
            .profile
            .registered_id(&root)
            .context("未找到刚写入的项目登记")?;
        if self.local.as_deref() == Some(&root) {
            self.local_enrolled.store(true, Ordering::Release);
        }
        Ok(json!({"id":id,"path":display(&root)}))
    }

    pub fn change(&self, change: Change) -> Result<Value> {
        match change {
            Change::Attach { path } => self.attach(&folder(&path)?, None),
            Change::Create {
                parent,
                name,
                template,
                modes,
            } => {
                checked_name(&name)?;
                let root = folder(&parent)?.join(&name);
                let config = template_text(template, &name, modes)?;
                fs::create_dir(&root)
                    .context("无法新建目录。已有目录请使用「接入项目」，也请检查写入权限")?;
                self.attach(&root, config.as_deref())
                    .context("已新建目录但未完成接入，保留目录以供重试")
            }
            Change::Detach { id } => {
                let id = Uuid::parse_str(&id).context("无效的项目标识")?;
                let grant = self.profile.grant(id).context("该登记已不存在，请刷新")?;
                let _guard = self.operation(&grant.root)?;
                let _team = if self.check(&grant.id, &grant.root).is_ok() {
                    Some(team::gate(&grant.root, true)?)
                } else {
                    None
                };
                self.profile.remove_registration(id, &grant.root)?;
                Ok(json!({"id":id.to_string(),"revoked":true,"mail_preserved":true}))
            }
            Change::OpenFolder { id } => {
                let path = self.resolve(&id)?;
                #[cfg(windows)]
                let mut command = Command::new(
                    std::env::var_os("SystemRoot")
                        .map(PathBuf::from)
                        .context("缺少系统路径")?
                        .join("explorer.exe"),
                );
                #[cfg(target_os = "macos")]
                let mut command = Command::new("open");
                #[cfg(not(any(windows, target_os = "macos")))]
                let mut command = Command::new("xdg-open");
                command
                    .arg(display(&path))
                    .spawn()
                    .context("无法打开项目目录")?;
                Ok(json!({"opened":true}))
            }
            Change::Pick => pick(),
        }
    }
}

#[cfg(windows)]
fn pick() -> Result<Value> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    // Constant script, no interpolation. The browser receives the selected
    // folder only; cancellation never enrolls or creates a project.
    let ps = PathBuf::from(std::env::var_os("SystemRoot").context("缺少系统路径")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let output=Command::new(ps)
        .args(["-NoLogo","-NoProfile","-STA","-NonInteractive","-Command",r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Windows.Forms
[Windows.Forms.Application]::EnableVisualStyles()
$d=New-Object System.Windows.Forms.FolderBrowserDialog
$d.Description='HIAI - Select a local folder'
$d.ShowNewFolderButton=$false
try { if ($d.ShowDialog() -eq [Windows.Forms.DialogResult]::OK) {[Console]::Write($d.SelectedPath)} } finally {$d.Dispose()}
"#]).creation_flags(0x08000000).stdin(Stdio::null()).output()?;
    ensure!(
        output.status.success(),
        "无法打开系统目录选择器，请粘贴绝对路径"
    );
    let raw = String::from_utf8(output.stdout)?;
    if raw.is_empty() {
        return Ok(json!({"path":null}));
    }
    Ok(json!({"path":display(&folder(&raw)?)}))
}

#[cfg(not(windows))]
fn pick() -> Result<Value> {
    anyhow::bail!("请粘贴本地绝对路径")
}
