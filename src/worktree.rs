//! A job sees one committed revision, plus an optional already-recorded patch.
use crate::{
    process, routing,
    store::{self, Project, Store},
};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

fn git(dir: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    let mut cmd = process::program("git")?;
    cmd.current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args);
    let o = process::invoke(cmd, input, 120)?;
    ensure!(
        o.status.success(),
        "git {} 失败 · {}",
        args[0],
        String::from_utf8_lossy(&o.stderr)
            .trim()
            .chars()
            .take(800)
            .collect::<String>()
    );
    Ok(o.stdout)
}
fn line(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(dir, args, &[])?)?.trim().to_owned())
}
fn check_root(root: &Path) -> Result<()> {
    let dir = routing::local_root(root).context("原项目目录已变更")?;
    let top = line(root, &["rev-parse", "--show-toplevel"]).context("需要已提交的 Git 仓库")?;
    ensure!(
        dir == Path::new(&top).canonicalize()?,
        "请把 Git 仓库根目录登记为项目"
    );
    Ok(())
}
struct Patch {
    root: PathBuf,
    base: String,
    bytes: Vec<u8>,
    applied: bool,
    valid: bool,
    project: i64,
}
fn patch(db: &Store, id: Uuid) -> Result<Patch> {
    db.conn
        .query_row(
            "SELECT p.root,j.base,j.patch,j.applied IS NOT NULL,p.id,j.state='ok'
         FROM journal j JOIN projects p ON j.project=p.id
         WHERE j.id=? AND j.kind='run' AND j.state IN ('ok','failed') AND length(j.patch)>0",
            [id.to_string()],
            |r| {
                Ok(Patch {
                    root: PathBuf::from(r.get::<_, String>(0)?),
                    base: r.get(1)?,
                    bytes: r.get(2)?,
                    applied: r.get(3)?,
                    project: r.get(4)?,
                    valid: r.get(5)?,
                })
            },
        )
        .context("找不到可用的执行补丁")
}
fn load(root: &Path, patch: &[u8]) -> Result<()> {
    git(
        root,
        &["apply", "--binary", "--whitespace=nowarn", "-"],
        patch,
    )?;
    Ok(())
}
pub fn bytes(db: &Store, id: Uuid) -> Result<Vec<u8>> {
    Ok(patch(db, id)?.bytes)
}
pub fn export(db: &Store, id: Uuid, dest: &Path) -> Result<Value> {
    use std::io::Write;
    let raw = bytes(db, id)?;
    let parent = std::path::absolute(dest)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent.parent().context("请输入文件路径")?)?;
    tmp.write_all(&raw)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(dest)
        .context("无法导出，请指定不存在的目标文件")?;
    Ok(json!({"file":dest,"bytes":raw.len(),"id":id}))
}
pub fn apply(db: &Store, id: Uuid) -> Result<Value> {
    let change = patch(db, id)?;
    ensure!(
        change.valid,
        "这份补丁来自失败任务。可导出、审查或用 run --of 返工后应用。"
    );
    ensure!(!change.applied, "该补丁已应用");
    check_root(&change.root)?;
    git(
        &change.root,
        &["merge-base", "--is-ancestor", &change.base, "HEAD"],
        &[],
    )
    .context("当前项目分支不包含补丁基线，未应用")?;
    // Git applies as a whole, without --reject, --3way, a reset or an automatic commit.
    load(&change.root, &change.bytes).context("存在冲突或补丁不适用，未强制覆盖")?;
    db.conn
        .execute(
            "UPDATE journal SET applied=? WHERE id=?",
            params![store::now(), id.to_string()],
        )
        .context("补丁已写入，登记失败，请检查 git diff")?;
    db.changed();
    Ok(json!({"applied":id,"root":change.root,"committed":false}))
}
pub struct Tree {
    root: PathBuf,
    pub path: PathBuf,
    pub base: String,
    pub before: Vec<u8>,
    owner: fs::File,
}
impl Tree {
    pub fn create(db: &Store, p: &Project, job: Uuid, source: Option<Uuid>) -> Result<Self> {
        let root = PathBuf::from(&p.root);
        check_root(&root)?;
        let (base, before) = if let Some(id) = source {
            let original = patch(db, id)?;
            ensure!(
                original.project == p.id,
                "该补丁属于另一仓库，请指定原项目以还原相同版本"
            );
            (original.base, original.bytes)
        } else {
            (
                line(&root, &["rev-parse", "--verify", "HEAD^{commit}"])
                    .context("派工前需至少一次 Git 提交")?,
                Vec::new(),
            )
        };
        ensure!(
            matches!(base.len(), 40 | 64) && base.bytes().all(|b| b.is_ascii_hexdigit()),
            "无效的 Git 基线"
        );
        let parent = tempfile::Builder::new()
            .prefix(&format!("hiai-job-{job}-"))
            .tempdir()?;
        ensure!(
            !parent
                .path()
                .canonicalize()?
                .starts_with(root.canonicalize()?),
            "请将临时目录放在项目外"
        );
        let owner = fs::File::create_new(parent.path().join("owner"))?;
        owner.try_lock().context("不能占用工作目录")?;
        let path = parent.path().join("work");
        git(
            &root,
            &[
                "worktree",
                "add",
                "--detach",
                "--quiet",
                store::readable(&path),
                &base,
            ],
            &[],
        )?;
        let _ = parent.keep();
        let mut tree = Self {
            root,
            path,
            base,
            before,
            owner,
        };
        if !tree.before.is_empty() {
            let setup = load(&tree.path, &tree.before).and_then(|_| tree.diff());
            match setup {
                Ok(bytes) => {
                    tree.before = bytes;
                }
                Err(e) => {
                    tree.remove()?;
                    return Err(e.context("不能在独立目录还原原始补丁"));
                }
            }
        }
        if let Err(e) = db.conn.execute(
            "UPDATE journal SET base=?,workdir=? WHERE id=? AND state='running'",
            params![tree.base, store::readable(&tree.path), job.to_string()],
        ) {
            tree.remove()?;
            return Err(e.into());
        }
        db.changed();
        Ok(tree)
    }
    pub fn diff(&self) -> Result<Vec<u8>> {
        // This index belongs only to our detached tree. Include new files and local commits.
        git(&self.path, &["add", "-A", "--", "."], &[])?;
        git(
            &self.path,
            &[
                "diff",
                "--cached",
                "--binary",
                "--no-ext-diff",
                "--no-textconv",
                &self.base,
                "--",
            ],
            &[],
        )
    }
    pub fn remove(self) -> Result<()> {
        // Never recursively delete a computed path. Git validates that this is a linked tree.
        git(
            &self.root,
            &["worktree", "remove", "--force", store::readable(&self.path)],
            &[],
        )
        .with_context(|| format!("临时目录未能回收，保留在 {}", self.path.display()))?;
        drop(self.owner);
        let parent = self.path.parent().unwrap();
        fs::remove_file(parent.join("owner"))?;
        fs::remove_dir(parent)?;
        Ok(())
    }
}

// Manual only. A live worker owns an OS lock, released even after abrupt termination.
// Never infer abandonment from a wall clock or scan other repositories.
pub fn recover(db: &Store, id: Uuid) -> Result<Value> {
    let (root,path,base,kind,state,recorded,source)=db.conn.query_row(
        "SELECT p.root,j.workdir,j.base,j.kind,j.state,j.patch,j.target FROM journal j JOIN projects p ON p.id=j.project
         WHERE j.id=? AND j.workdir IS NOT NULL AND j.kind IN ('run','review')",
        [id.to_string()], |r|Ok((PathBuf::from(r.get::<_,String>(0)?),PathBuf::from(r.get::<_,String>(1)?),
            r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<Vec<u8>>>(5)?,r.get::<_,String>(6)?)))
        .context("该任务没有可回收的工作区")?;
    let canonical = routing::local_root(&path).context("工作区缺失或路径异常")?;
    let parent = canonical.parent().context("找不到工作目录")?;
    ensure!(
        canonical.ends_with("work")
            && parent.parent() == Some(std::env::temp_dir().canonicalize()?.as_path())
            && parent
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with(&format!("hiai-job-{id}-"))),
        "工作区不属于此任务"
    );
    let marker = parent.join("owner");
    routing::unique_file(&marker)?;
    let owner = fs::File::options().read(true).write(true).open(&marker)?;
    owner.try_lock().context("任务仍在运行，不能回收")?;
    check_root(&root)?;
    check_root(&path)?;
    let common = |at: &Path| -> Result<PathBuf> {
        Ok(PathBuf::from(line(
            at,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?)
        .canonicalize()?)
    };
    ensure!(
        path.join(".git").is_file()
            && common(&root)? == common(&path)?
            && line(&path, &["rev-parse", "--abbrev-ref", "HEAD"])? == "HEAD",
        "临时目录不再是原项目的分离工作区"
    );
    let tree = Tree {
        root,
        path,
        base,
        before: vec![],
        owner,
    };
    let diff = tree.diff()?;
    if kind == "review" {
        let expected = if source.is_empty() {
            vec![]
        } else {
            bytes(db, source.parse()?)?
        };
        ensure!(diff == expected, "审查副本包含额外改动，保留现场");
    } else if state != "running" {
        ensure!(
            diff == recorded.unwrap_or_default(),
            "保存结果后目录有新变更，保留现场"
        );
    }
    if state == "running" {
        let patch = (kind == "run" && !diff.is_empty()).then_some(&diff);
        let n=db.conn.execute("UPDATE journal SET finished=?,state='failed',error='进程中断，已手动收尾。保留的补丁尚未验收。',patch=?
            WHERE id=? AND state='running'",params![store::now(),patch,id.to_string()])?;
        ensure!(n == 1, "任务状态已变化，保留工作区");
    }
    tree.remove()?;
    db.conn.execute(
        "UPDATE journal SET workdir=NULL WHERE id=?",
        [id.to_string()],
    )?;
    db.changed();
    Ok(json!({"recovered":id,"saved_bytes":if kind=="run"{diff.len()}else{0}}))
}
