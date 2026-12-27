//! Read-only project discovery for global hooks. A miss must never create a mailbox
//! or fall back to the hook process's working directory.
use crate::identity::Host;
use serde::Deserialize;
use std::{
    fs::{self, Metadata},
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
struct Location {
    cwd: Option<String>,
    #[serde(rename = "workspacePaths", alias = "workspace_paths")]
    workspaces: Option<Vec<serde_json::Value>>,
}

pub fn candidate(host: Host, bytes: &[u8]) -> Option<PathBuf> {
    let location: Location = serde_json::from_slice(bytes).ok()?;
    let cwd = location.cwd.as_deref().filter(|s| !s.is_empty());
    let Some(roots) = location.workspaces else {
        return from_dir(&input_path(cwd?)?);
    };
    // A malformed or out-of-scope cwd must not silently switch to another folder.
    let cwd = match cwd {
        Some(s) => local_root(&input_path(s)?)?,
        None if host != Host::Codex && roots.len() == 1 => {
            let only = local_root(&input_path(roots[0].as_str()?)?)?;
            return find_root(&only, Some(&only));
        }
        _ => return None,
    };
    let mut scope = None;
    // A disconnected drive or deleted sibling must not hide the workspace
    // containing this valid cwd. Still require exactly one matching local root.
    for hint in roots {
        let Some(root) = hint
            .as_str()
            .and_then(input_path)
            .and_then(|p| local_root(&p))
        else {
            continue;
        };
        if cwd.starts_with(&root) {
            if scope.as_ref().is_some_and(|other| other != &root) {
                return None;
            }
            scope = Some(root);
        }
    }
    find_root(&cwd, Some(scope.as_deref()?))
}

/// Locate a pre-existing, initialized project. The caller separately checks consent.
pub fn from_dir(cwd: &Path) -> Option<PathBuf> {
    find_root(&local_root(cwd)?, None)
}

fn find_root(cwd: &Path, limit: Option<&Path>) -> Option<PathBuf> {
    for dir in cwd.ancestors() {
        let state = dir.join(".hiai");
        match fs::symlink_metadata(&state) {
            Ok(m) if plain(&m) && m.is_dir() => {
                let db = fs::symlink_metadata(state.join("mail.sqlite3")).ok()?;
                return (plain(&db) && db.is_file()).then(|| dir.to_owned());
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            _ => return None,
        }
        // Git worktrees have a .git file. Treat an inaccessible marker as a boundary too.
        if Some(dir) == limit
            || !matches!(fs::symlink_metadata(dir.join(".git")), Err(e) if e.kind()==ErrorKind::NotFound)
        {
            break;
        }
    }
    None
}

/// Accept unescaped native paths or local file:/// URIs. Decode only the latter,
/// once, rejecting encoded separators, non-UTF-8, and ambiguous query strings.
fn input_path(s: &str) -> Option<PathBuf> {
    if !s
        .get(..8)
        .is_some_and(|v| v.eq_ignore_ascii_case("file:///"))
    {
        return Some(PathBuf::from(s));
    }
    let path = &s[8..];
    if path.starts_with('/') || path.contains(['?', '#', '\\']) {
        return None;
    }
    let mut out = Vec::with_capacity(path.len() + 1);
    #[cfg(not(windows))]
    out.push(b'/');
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let hi = char::from(bytes.next()?).to_digit(16)?;
        let lo = char::from(bytes.next()?).to_digit(16)?;
        let decoded = ((hi << 4) | lo) as u8;
        if matches!(decoded, b'/' | b'\\') {
            return None;
        }
        out.push(decoded);
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

/// Validate and canonicalize a local directory before initializing it. This
/// path check does not require or create HIAI state.
pub fn local_root(path: &Path) -> Option<PathBuf> {
    let raw = path.to_str()?;
    if !path.is_absolute()
        || raw.starts_with("//")
        || raw.chars().any(char::is_control)
        || path.components().any(|c| c == Component::ParentDir)
    {
        return None;
    }
    #[cfg(windows)]
    if !local_drive(path) {
        return None;
    }

    // Inspect parents before resolving descendants so a junction cannot silently
    // redirect project discovery into another workspace or a network share.
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let m = fs::symlink_metadata(dir).ok()?;
        if !m.is_dir() || !plain(&m) {
            return None;
        }
    }
    path.canonicalize().ok()
}

#[cfg(windows)]
fn local_drive(path: &Path) -> bool {
    use std::path::Prefix;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return false;
    };
    for part in parts {
        if let Component::Normal(name) = part {
            let Some(name) = name.to_str() else {
                return false;
            };
            if name.ends_with([' ', '.']) || name.contains([':', '*', '?', '"', '<', '>', '|', '/'])
            {
                return false;
            }
        }
    }
    let root = [drive as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: root is a live NUL-terminated UTF-16 drive root. Accept only local
    // removable, fixed and RAM drives. In particular, mapped network drives fail.
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 6)
}

fn plain(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    !meta.is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn initialized(path: &Path) -> PathBuf {
        let state = path.join(".hiai");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("mail.sqlite3"), b"").unwrap();
        path.canonicalize().unwrap()
    }

    fn resolve(host: Host, input: Value) -> Option<PathBuf> {
        candidate(host, &serde_json::to_vec(&input).unwrap())
    }

    #[test]
    fn directory_lookup_is_read_only_and_uses_nearest_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let root = initialized(tmp.path());
        let child = root.join("nested");
        let inner = child.join("inner");
        fs::create_dir_all(&inner).unwrap();
        assert_eq!(resolve(Host::Codex, json!({"cwd":inner})), Some(root));
        assert!(!child.join(".hiai").exists());
        fs::write(child.join(".git"), "gitdir: unused").unwrap();
        assert_eq!(from_dir(&inner), None);
        let nested = initialized(&child);
        assert_eq!(from_dir(&inner), Some(nested));
    }

    #[test]
    fn uninitialized_workspace_and_invalid_state_do_not_leak_to_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = initialized(tmp.path());
        let child = root.join("child");
        fs::create_dir(&child).unwrap();
        assert_eq!(
            resolve(Host::Agy, json!({"cwd":child,"workspacePaths":[child]})),
            None
        );
        fs::create_dir(child.join(".hiai")).unwrap();
        assert_eq!(from_dir(&child), None);
        fs::create_dir(child.join(".hiai/mail.sqlite3")).unwrap();
        assert_eq!(from_dir(&child), None);
        let repo = root.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(from_dir(&repo), None);
    }

    #[test]
    fn workspace_matching_uses_cwd_without_guessing() {
        let tmp = tempfile::tempdir().unwrap();
        let a = initialized(&tmp.path().join("alpha"));
        let b = initialized(&tmp.path().join("alpha2"));
        let inner = initialized(&b.join("sub"));
        for host in [Host::Agy, Host::AgyCli] {
            assert_eq!(
                resolve(host, json!({"cwd":b,"workspacePaths":[a,b]})),
                Some(b.clone())
            );
            assert_eq!(resolve(host, json!({"cwd":b,"workspacePaths":[a]})), None);
            assert_eq!(
                resolve(host, json!({"cwd":inner,"workspacePaths":[inner,b]})),
                None
            );
            assert_eq!(
                resolve(host, json!({"cwd":"","workspacePaths":[a,b]})),
                None
            );
            assert_eq!(
                resolve(host, json!({"cwd":"relative","workspacePaths":[a]})),
                None
            );
            assert_eq!(
                resolve(host, json!({"workspacePaths":[a]})),
                Some(a.clone())
            );
        }
        assert_eq!(resolve(Host::Codex, json!({"workspacePaths":[a]})), None);
    }

    #[test]
    fn invalid_sibling_hints_are_ignored_only_with_an_unambiguous_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let project = initialized(&tmp.path().join("project"));
        let sub = initialized(&project.join("inner"));
        let missing = tmp.path().join("missing");
        let remote = r"\\host\share";
        for host in [Host::Agy, Host::AgyCli] {
            let mixed = json!([remote, null, missing, "file:///a%zz", project, "."]);
            assert_eq!(
                resolve(host, json!({"cwd":project,"workspacePaths":mixed})),
                Some(project.clone())
            );
            assert_eq!(
                resolve(host, json!({"cwd":"","workspacePaths":mixed})),
                None
            );
            assert_eq!(
                resolve(host, json!({"cwd":remote,"workspacePaths":mixed})),
                None
            );
            assert_eq!(
                resolve(host, json!({"cwd":missing,"workspacePaths":mixed})),
                None
            );
            assert_eq!(
                resolve(
                    host,
                    json!({"cwd":sub,"workspacePaths":[missing,sub,remote,project]})
                ),
                None
            );
            assert_eq!(
                resolve(
                    host,
                    json!({"cwd":project,"workspacePaths":[sub,missing,remote]})
                ),
                None
            );
        }
    }

    #[test]
    fn init_root_is_local_and_independent_of_existing_project_state() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().canonicalize().unwrap();
        assert_eq!(local_root(&cwd), Some(cwd.clone()));
        assert!(!cwd.join(".hiai").exists());
        assert!(local_root(&cwd.join("missing")).is_none());
        assert!(local_root(Path::new("relative")).is_none());
        assert!(local_root(Path::new(r"\\host\share")).is_none());
        let sep = std::path::MAIN_SEPARATOR;
        fs::create_dir(cwd.join("child")).unwrap();
        assert!(local_root(Path::new(&format!("{}{sep}child{sep}..", cwd.display()))).is_none());
    }

    #[test]
    fn file_uri_handles_utf8_spaces_and_literal_percent() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().canonicalize().unwrap();
        let root = initialized(&parent.join("中文 100%"));
        let base = parent
            .to_str()
            .unwrap()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/");
        let uri = format!(
            "file:///{}/%E4%B8%AD%E6%96%87%20100%25",
            base.trim_start_matches('/')
                .replace('%', "%25")
                .replace('#', "%23")
                .replace(' ', "%20")
                .replace(':', "%3A")
        );
        assert_eq!(
            resolve(Host::Agy, json!({"cwd":uri,"workspacePaths":[root]})),
            Some(root.clone())
        );
        assert_eq!(resolve(Host::Codex, json!({"cwd":root})), Some(root));
    }

    #[test]
    fn malformed_locations_are_skipped() {
        for s in [
            "",
            ".",
            "../",
            r"C:relative",
            r"\\host\share",
            r"\\?\UNC\server\share",
            r"\\.\pipe\x",
            "file://host/path",
            "file:////host/share",
            "file:///a%",
            "file:///a%ff",
            "file:///c:/a%2fb",
            "file:///c:/a%5cb",
            "file:///c:/a%00",
            "file:///c:/a?x",
            "file:///c:/a#x",
        ] {
            assert_eq!(resolve(Host::Codex, json!({"cwd":s})), None);
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = initialized(tmp.path());
        fs::create_dir(root.join("child")).unwrap();
        // PathBuf::join on a verbatim Windows path folds ".." before the router
        // sees it. Keep the raw spelling the host would actually send.
        let sep = std::path::MAIN_SEPARATOR;
        let raw = format!("{}{sep}child{sep}..", root.display());
        assert_eq!(resolve(Host::Codex, json!({"cwd":raw})), None);
        assert_eq!(candidate(Host::Agy, b"not-json"), None);
        assert_eq!(resolve(Host::Codex, json!({"cwd":1})), None);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn linked_state_is_not_a_project() {
        #[cfg(unix)]
        use std::os::unix::fs::{symlink as symlink_dir, symlink as symlink_file};
        #[cfg(windows)]
        use std::os::windows::fs::{symlink_dir, symlink_file};

        let tmp = tempfile::tempdir().unwrap();
        let root = initialized(tmp.path());
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        if let Err(err) = symlink_dir(root.join(".hiai"), other.join(".hiai")) {
            // Restricted Windows runners may not have SeCreateSymbolicLinkPrivilege.
            if cfg!(windows)
                && (err.raw_os_error() == Some(1314) || err.kind() == ErrorKind::PermissionDenied)
            {
                return;
            }
            panic!("{err}");
        }
        assert_eq!(from_dir(&other), None);
        assert!(local_root(&other.join(".hiai")).is_none());
        let nested = root.join("nested");
        fs::create_dir_all(nested.join(".hiai")).unwrap();
        symlink_file(
            root.join(".hiai/mail.sqlite3"),
            nested.join(".hiai/mail.sqlite3"),
        )
        .unwrap();
        assert_eq!(from_dir(&nested), None);
    }
}
