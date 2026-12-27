//! Match only by local, absolute path and exact project name. Never resolve
//! or inspect folders returned by a desktop client (they may be remote).
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use uuid::{Uuid, Variant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub roots: Vec<PathBuf>,
}

fn component_ok(s: &str) -> bool {
    if matches!(s, "." | "..")
        || s.ends_with([' ', '.'])
        || s.contains([':', '*', '?', '"', '<', '>', '|'])
    {
        return false;
    }
    let stem = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix)
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    })
}

/// Lexical only. The caller has already verified the local project root.
/// Handle Windows drive paths even for cross-platform test fixtures.
fn local(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    #[cfg(not(windows))]
    if raw.starts_with('/') && !raw.starts_with("//") && !raw.contains('\\') {
        let mut parts = Vec::new();
        for part in raw.split('/').filter(|p| !p.is_empty()) {
            if matches!(part, "." | "..") {
                return None;
            }
            parts.push(part);
        }
        return Some(format!("/{}", parts.join("/")));
    }
    let slash = raw.replace('\\', "/");
    let path = slash.strip_prefix("//?/").unwrap_or(&slash);
    if !matches!(path.as_bytes(), [d, b':', b'/', ..] if d.is_ascii_alphabetic()) {
        return None;
    }
    let mut parts = Vec::new();
    for part in path[3..].split('/').filter(|p| !p.is_empty()) {
        if !component_ok(part) {
            return None;
        }
        parts.push(part);
    }
    Some(format!("{}\\{}", &path[..2], parts.join("\\")))
}

pub fn display(root: &Path) -> Result<String> {
    local(root).context("桌面项目路径必须是有效的本机绝对目录")
}

pub fn name(root: &Path) -> Result<String> {
    let path = display(root)?;
    let leaf = path.rsplit(['\\', '/']).next().unwrap_or("");
    ensure!(
        !leaf.is_empty() && leaf.trim() == leaf,
        "无法从目录取得有效的桌面项目名称"
    );
    Ok(leaf.to_owned())
}

fn matches_local(root: &str, target: &Path) -> bool {
    let Some(target) = local(target) else {
        return false;
    };
    if root.starts_with('/') {
        root == target
    } else {
        root.eq_ignore_ascii_case(&target)
    }
}

pub fn matches_root(root: &Path, target: &Path) -> bool {
    local(root).is_some_and(|root| matches_local(&root, target))
}

fn valid_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Selection is deliberately stricter than a "contains this folder" test:
/// a matching multi-root project would also expose the other workspaces.
pub fn select(root: &Path, name: &str, rows: &[Project]) -> Result<Option<String>> {
    let root = display(root)?;
    ensure!(
        !name.is_empty() && name.trim() == name && !name.chars().any(char::is_control),
        "桌面项目名称无效"
    );
    let mut found = None;
    for row in rows {
        let same_name = row.name == name;
        let same_root = row.roots.iter().any(|p| matches_local(&root, p));
        if !same_name && !same_root {
            continue;
        }
        ensure!(
            same_name,
            "该目录已属于其他名称的桌面项目，请先核对项目名称"
        );
        ensure!(same_root, "已有同名桌面项目，但目录不匹配或无法确认");
        ensure!(
            row.roots.len() == 1,
            "项目包含多个根目录，无法保证会话只访问当前工作区"
        );
        ensure!(valid_id(&row.id), "目标桌面项目 ID 无效");
        ensure!(
            found.is_none(),
            "存在多个同名同目录的桌面项目，无法确定归属"
        );
        found = Some(row.id.clone());
    }
    if let Some(id) = found.as_deref() {
        ensure!(
            rows.iter().filter(|p| same_id(&p.id, id)).count() == 1,
            "桌面项目 ID 重复，无法确定归属"
        );
    }
    Ok(found)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarMatch {
    Create,
    Reuse(String),
    /// Only insert missing fields for this exact ID. Never replace or reorder.
    Restore(String),
}

// A UUID written in another spelling is a conflict, not another free ID.
pub(crate) fn same_id(a: &str, b: &str) -> bool {
    a == b || matches!((Uuid::parse_str(a), Uuid::parse_str(b)), (Ok(x), Ok(y)) if x == y)
}

/// Read-only verification of an already known project. Its first root must
/// still be the original project; keep the user's entire ordered layout.
/// Writes must continue to use the stricter, single-root select() above.
pub fn select_existing(root: &Path, expected: &str, rows: &[Project]) -> Result<Project> {
    ensure!(valid_id(expected), "缺少有效的桌面项目 ID");
    let label = name(root)?;
    let path = display(root)?;
    let mut found = None;
    for row in rows {
        if !same_id(&row.id, expected) {
            ensure!(row.name != label, "存在其他同名桌面项目，无法核实原项目");
            ensure!(
                !row.roots.iter().any(|r| matches_local(&path, r)),
                "当前目录同时属于另一个桌面项目"
            );
            continue;
        }
        ensure!(
            row.id == expected && found.is_none(),
            "原桌面项目 ID 重复或格式不一致"
        );
        ensure!(row.name == label, "原桌面项目名称与当前目录名称不一致");
        ensure!(
            row.roots.first().is_some_and(|r| matches_local(&path, r)),
            "原桌面项目主目录不匹配"
        );
        let mut unique = std::collections::HashSet::new();
        for entry in &row.roots {
            let mut normalized = display(entry)?;
            if !normalized.starts_with('/') {
                normalized.make_ascii_lowercase();
            }
            ensure!(unique.insert(normalized), "桌面项目中存在重复目录");
        }
        found = Some(row);
    }
    found.cloned().context("找不到原桌面项目")
}

pub fn same_project(a: &Project, b: &Project) -> bool {
    a.id == b.id
        && a.name == b.name
        && !a.roots.is_empty()
        && a.roots.len() == b.roots.len()
        && a.roots
            .iter()
            .zip(&b.roots)
            .all(|(left, right)| matches_root(left, right))
}

/// Decide whether the local sidebar index can represent an already verified
/// canonical project. Only an explicit repair may pass 'proof': the original
/// legacy ID from an externally verified HIAI write for this host/root/project.
/// Neither a surviving order entry nor an orphaned mapping proves ownership.
/// The caller validates thread assignments separately within its transaction.
pub fn sidebar_match(
    root: &Path,
    canonical: &str,
    rows: &[Project],
    mapping: &Map<String, Value>,
    order: &[Value],
    proof: Option<&str>,
) -> Result<SidebarMatch> {
    let app = Uuid::parse_str(canonical).context("Codex 项目标识无效")?;
    ensure!(
        !app.is_nil() && app.to_string() == canonical,
        "Codex 项目标识格式不规范"
    );
    // An unknown structure might hide an existing link, even if no matching
    // string is visible. Validate before the early Create and Reuse returns.
    ensure!(
        mapping.values().all(Value::is_string) && order.iter().all(Value::is_string),
        "侧栏项目映射或排序格式未知，未修改"
    );
    let local = select(root, &name(root)?, rows)?;
    let mut mapped = None;
    for (legacy, target) in mapping {
        if target.as_str().is_some_and(|id| same_id(id, canonical)) {
            ensure!(target == canonical, "侧栏项目映射中的原生 ID 格式不一致");
            ensure!(mapped.is_none(), "多个旧项目指向同一个 Codex 项目");
            mapped = Some(legacy.as_str());
        }
    }
    let Some(id) = local.as_deref().or(mapped).or(proof) else {
        return Ok(SidebarMatch::Create);
    };
    ensure!(valid_id(id), "无效的侧栏项目 ID");
    ensure!(
        mapped.is_none_or(|m| m == id) && proof.is_none_or(|p| p == id),
        "侧栏目录、项目映射与历史写入记录指向不同的项目"
    );
    ensure!(
        !rows
            .iter()
            .any(|p| same_id(&p.id, id) && local.as_deref() != Some(p.id.as_str())),
        "原侧栏 ID 已被其他项目使用"
    );
    for (key, target) in mapping {
        if same_id(key, id) {
            ensure!(
                key == id && target == canonical,
                "原侧栏 ID 已映射到其他项目或映射不规范"
            );
        }
    }
    let mut ordered = false;
    for item in order {
        if item.as_str().is_some_and(|key| same_id(key, id)) {
            ensure!(!ordered && item == id, "侧栏排序中同一项目 ID 重复或不规范");
            ordered = true;
        }
    }
    if local.is_some() && mapped.is_some() && ordered {
        return Ok(SidebarMatch::Reuse(id.to_owned()));
    }
    ensure!(
        proof == Some(id),
        "侧栏登记不完整，需要明确修复并核实原 HIAI 写入记录"
    );
    let old = Uuid::parse_str(id).context("HIAI 仅支持恢复原有的 UUID v4 标识")?;
    ensure!(
        old.get_version_num() == 4
            && old.get_variant() == Variant::RFC4122
            && old.to_string() == id,
        "历史侧栏项目 ID 必须是规范的 UUID v4"
    );
    ensure!(
        old != app
            && !mapping
                .values()
                .any(|value| value.as_str().is_some_and(|other| same_id(other, id))),
        "历史侧栏 ID 与原生项目 ID 冲突，无法恢复"
    );
    Ok(SidebarMatch::Restore(id.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = r"\\?\E:\Workspace\中文 项目";
    const LABEL: &str = "中文 项目";

    fn project(id: &str, name: &str, roots: &[&str]) -> Project {
        Project {
            id: id.to_owned(),
            name: name.to_owned(),
            roots: roots.iter().map(PathBuf::from).collect(),
        }
    }

    const CANONICAL: &str = "aaaaaaaa-1111-4111-9111-000000000001";
    const LEGACY: &str = "bbbbbbbb-2222-4222-b222-000000000002";
    const OTHER: &str = "cccccccc-3333-4333-9333-000000000003";

    #[test]
    fn select_detects_uuid_aliases_but_keeps_opaque_slugs_literal() {
        let root = Path::new(ROOT);
        for id in [CANONICAL.to_ascii_uppercase(), CANONICAL.replace('-', "")] {
            let rows = [
                project(CANONICAL, LABEL, &[ROOT]),
                project(&id, "other", &["D:/other"]),
            ];
            assert!(select(root, LABEL, &rows).is_err());
        }
        let rows = [
            project("legacy-slug", LABEL, &[ROOT]),
            project("LEGACY-SLUG", "other", &["D:/other"]),
        ];
        assert_eq!(
            select(root, LABEL, &rows).unwrap().as_deref(),
            Some("legacy-slug")
        );
    }

    #[test]
    fn sidebar_rejects_unknown_shapes_before_creating_or_reusing() {
        for reuse in [false, true] {
            let root = Path::new(ROOT);
            let mut rows = Vec::new();
            let mut order = Vec::new();
            let mut mapping = Map::new();
            if reuse {
                rows.push(project("legacy-slug", LABEL, &[ROOT]));
                order.push(Value::from("legacy-slug"));
                mapping = links("legacy-slug", CANONICAL);
            }
            assert!(sidebar_match(root, CANONICAL, &rows, &mapping, &order, None).is_ok());
            let mut bad_order = order.clone();
            bad_order.push(serde_json::json!({"projectId":"legacy-slug"}));
            assert!(sidebar_match(root, CANONICAL, &rows, &mapping, &bad_order, None).is_err());
            mapping.insert(OTHER.into(), serde_json::json!({"id":CANONICAL}));
            assert!(sidebar_match(root, CANONICAL, &rows, &mapping, &order, None).is_err());
        }
    }

    #[test]
    fn existing_multi_root_preserves_order_and_cannot_be_selected_for_writing() {
        let root = Path::new(ROOT);
        let row = project(CANONICAL, LABEL, &[ROOT, "D:/Docs", "C:/用户/材料"]);
        let normalized = project(
            CANONICAL,
            LABEL,
            &["e:/workspace/中文 项目", r"\\?\D:\docs\", r"c:\用户\材料"],
        );
        let actual = select_existing(root, CANONICAL, std::slice::from_ref(&row)).unwrap();
        assert_eq!(actual, row);
        assert!(same_project(&actual, &normalized));
        let mut reordered = normalized.clone();
        reordered.roots.swap(1, 2);
        assert!(!same_project(&actual, &reordered));
        assert!(!same_project(
            &actual,
            &project(CANONICAL, LABEL, &[ROOT, "D:/Docs"])
        ));
        assert!(!same_project(
            &actual,
            &Project {
                id: OTHER.into(),
                ..row.clone()
            }
        ));
        assert!(!same_project(
            &actual,
            &Project {
                name: "改名".into(),
                ..row.clone()
            }
        ));
        assert!(select(root, LABEL, &[row]).is_err());
    }

    #[test]
    fn existing_project_rejects_other_owners_and_ambiguous_records() {
        let root = Path::new(ROOT);
        let rows = [project(CANONICAL, LABEL, &[ROOT, "D:/Docs"])];
        assert!(select_existing(root, OTHER, &rows).is_err());
        assert!(select_existing(root, CANONICAL, &[]).is_err());
        for conflict in [
            project(OTHER, LABEL, &["D:/unrelated"]),
            project(OTHER, "其他", &["D:/unrelated", ROOT]),
            project(CANONICAL, "重用 ID", &["D:/another"]),
            project(&CANONICAL.to_uppercase(), "别名", &["D:/another"]),
        ] {
            assert!(
                select_existing(root, CANONICAL, &[rows[0].clone(), conflict.clone()]).is_err()
            );
            assert!(select_existing(root, CANONICAL, &[conflict, rows[0].clone()]).is_err());
        }
        for bad in [
            project(CANONICAL, "改名", &[ROOT]),
            project(CANONICAL, LABEL, &["D:/other", ROOT]),
            project(CANONICAL, LABEL, &[ROOT, "e:/workspace/中文 项目/"]),
            project(CANONICAL, LABEL, &[ROOT, "D:/Docs", r"d:\docs"]),
            project(CANONICAL, LABEL, &[ROOT, r"\\server\remote"]),
            project(CANONICAL, LABEL, &[ROOT, "../other"]),
        ] {
            assert!(select_existing(root, CANONICAL, &[bad]).is_err());
        }
    }

    fn links(id: &str, canonical: &str) -> Map<String, Value> {
        Map::from_iter([(id.to_owned(), Value::from(canonical))])
    }

    #[test]
    fn sidebar_only_repairs_missing_fields_for_the_original_proven_id() {
        let root = Path::new(ROOT);
        // All combinations of project row, mapping and order being present.
        for mask in 0..8 {
            let mut rows = vec![project("existing", "其他", &["D:/other"])];
            let mut map = links("existing", OTHER);
            let mut order = vec![Value::from("existing")];
            if mask & 1 != 0 {
                rows.push(project(LEGACY, LABEL, &[ROOT]));
            }
            if mask & 2 != 0 {
                map.insert(LEGACY.into(), Value::from(CANONICAL));
            }
            if mask & 4 != 0 {
                order.push(Value::from(LEGACY));
            }
            let run = |proof| sidebar_match(root, CANONICAL, &rows, &map, &order, proof);
            if mask == 7 {
                assert_eq!(run(None).unwrap(), SidebarMatch::Reuse(LEGACY.into()));
            } else {
                // Without a row or mapping, an order string alone identifies no project.
                if mask & 3 == 0 {
                    assert_eq!(run(None).unwrap(), SidebarMatch::Create)
                } else {
                    assert!(run(None).is_err(), "mask={mask}")
                }
                assert_eq!(
                    run(Some(LEGACY)).unwrap(),
                    SidebarMatch::Restore(LEGACY.into()),
                    "mask={mask}"
                );
            }
        }
    }

    #[test]
    fn sidebar_proof_cannot_overwrite_conflicting_projects_ids_or_mappings() {
        let root = Path::new(ROOT);
        let map = links(LEGACY, CANONICAL);
        let order = [Value::from(LEGACY)];
        let repair = |rows: &[Project], mapping: &Map<String, Value>, sorted: &[Value]| {
            sidebar_match(root, CANONICAL, rows, mapping, sorted, Some(LEGACY))
        };
        for row in [
            project(LEGACY, "其他", &["D:/other"]),
            project(&LEGACY.to_ascii_uppercase(), "其他", &["D:/other"]),
            project(OTHER, LABEL, &[ROOT]),
            project(LEGACY, "另一个名称", &[ROOT]),
            project(LEGACY, LABEL, &["E:/other"]),
            project(LEGACY, LABEL, &[ROOT, "E:/other"]),
        ] {
            assert!(repair(&[row], &map, &order).is_err());
        }
        let mut duplicate = map.clone();
        duplicate.insert(OTHER.into(), Value::from(CANONICAL));
        for conflict in [
            duplicate,
            links(LEGACY, OTHER),
            links(OTHER, CANONICAL),
            links(OTHER, LEGACY),
            links(&LEGACY.to_uppercase(), OTHER),
            links(LEGACY, &CANONICAL.to_uppercase()),
        ] {
            assert!(repair(&[], &conflict, &order).is_err());
        }
        assert!(repair(&[], &map, &[Value::from(LEGACY), Value::from(LEGACY)]).is_err());
        assert!(repair(&[], &map, &[Value::from(LEGACY.to_uppercase())]).is_err());
        assert!(repair(&[], &map, &[serde_json::json!({"id":LEGACY})]).is_err());
        let mut unknown_map = map.clone();
        unknown_map.insert(OTHER.into(), serde_json::json!({"project":CANONICAL}));
        assert!(repair(&[], &unknown_map, &order).is_err());
        assert!(sidebar_match(root, CANONICAL, &[], &map, &order, Some(OTHER)).is_err());
    }

    #[test]
    fn sidebar_does_not_restrict_reuse_to_hiai_generated_keys() {
        let root = Path::new(ROOT);
        let key = "legacy-slug";
        let order = [Value::from(key)];
        let rows = [project(key, LABEL, &[ROOT])];
        let map = links(key, CANONICAL);
        assert_eq!(
            sidebar_match(root, CANONICAL, &rows, &map, &order, None).unwrap(),
            SidebarMatch::Reuse(key.into())
        );
        assert!(sidebar_match(root, CANONICAL, &rows, &map, &[], None).is_err());
        for invalid in [
            key,
            CANONICAL,
            "bbbbbbbb-2222-1222-b222-000000000002",
            "bbbbbbbb-2222-4222-0222-000000000002",
            &LEGACY.to_uppercase(),
        ] {
            assert!(sidebar_match(root, CANONICAL, &[], &Map::new(), &[], Some(invalid)).is_err());
        }
        assert!(
            sidebar_match(
                root,
                "00000000-0000-0000-0000-000000000000",
                &[],
                &Map::new(),
                &[],
                Some(LEGACY)
            )
            .is_err()
        );
    }

    #[test]
    fn local_drive_display_and_leaf_work_for_long_and_mixed_paths() {
        let p = Path::new(ROOT);
        assert_eq!(display(p).unwrap(), r"E:\Workspace\中文 项目");
        assert_eq!(name(p).unwrap(), LABEL);
        assert!(matches_root(p, Path::new("e:/workspace/中文 项目/")));
        assert!(matches_root(p, Path::new(r"\\?\e:\Workspace/中文 项目")));
        assert!(!matches_root(p, Path::new("e:/workspace/中文 项目2")));
        assert!(!matches_root(p, Path::new("e:/workspace/中文 项目/sub")));
        assert!(!matches_root(p, Path::new("D:/Workspace/中文 项目")));
        assert!(name(Path::new("E:/")).is_err());
    }

    #[test]
    fn invalid_roots_are_rejected_before_comparison() {
        for raw in [
            "",
            "relative",
            r"E:relative",
            r"\root",
            r"\\host\share",
            "//host/share",
            r"\\?\UNC\host\share",
            r"\\.\E:\Workspace",
            r"\\?\GLOBALROOT\Device\Harddisk",
            "file:///E:/Workspace",
            "E:/a/../b",
            "E:/x/./b",
            "E:/a:stream",
            "E:/NUL.txt",
            "E:/name.",
            "E:/name ",
            "E:/x\0y",
            "E:/x\ny",
        ] {
            let path = Path::new(raw);
            assert!(!matches_root(path, path), "accepted {raw:?}");
            assert!(display(path).is_err(), "displayed {raw:?}");
            assert!(select(path, LABEL, &[]).is_err(), "selected {raw:?}");
        }
    }

    #[test]
    fn unrelated_invalid_and_remote_projects_never_block_creation_or_reuse() {
        let mut rows = vec![
            project("", "其他项目", &[r"\\unreachable\share", "X:/archive"]),
            project("..", "无关局部目录", &["relative"]),
            project("another", "无目录", &[]),
        ];
        let root = Path::new(ROOT);
        assert_eq!(select(root, LABEL, &rows).unwrap(), None);
        rows.push(project(
            "default-cli-project",
            LABEL,
            &["e:/workspace/中文 项目/"],
        ));
        assert_eq!(
            select(root, LABEL, &rows).unwrap().as_deref(),
            Some("default-cli-project")
        );
    }

    #[test]
    fn conflicts_take_precedence_over_an_apparent_match_in_either_order() {
        let root = Path::new(ROOT);
        let exact = project("dddddddd-4444-4444-8444-000000000004", LABEL, &[ROOT]);
        for conflict in [
            project("other", LABEL, &["D:/other"]),
            project("other", "不同名称", &[ROOT]),
            project("other", LABEL, &[]),
            project("other", LABEL, &[r"\\host\share"]),
            project("multi", LABEL, &["D:/private", ROOT]),
            project("same", LABEL, &[ROOT]),
        ] {
            assert!(select(root, LABEL, &[exact.clone(), conflict.clone()]).is_err());
            assert!(select(root, LABEL, &[conflict, exact.clone()]).is_err());
        }
        let duplicate_id = project(&exact.id, "Other", &["D:/other"]);
        assert!(select(root, LABEL, &[exact, duplicate_id]).is_err());
    }

    #[test]
    fn single_invalid_or_multi_root_target_never_routes() {
        let root = Path::new(ROOT);
        for id in [
            "",
            ".",
            "..",
            "bad/id",
            r"..\x",
            "sp ace",
            "bad\nid",
            "x?token=1",
            &"a".repeat(257),
        ] {
            assert!(select(root, LABEL, &[project(id, LABEL, &[ROOT])]).is_err());
        }
        assert!(select(root, LABEL, &[project("id", LABEL, &[ROOT, "D:/second"])]).is_err());
        assert!(select(root, LABEL, &[project("id", LABEL, &[ROOT, ROOT])]).is_err());
        assert!(
            select(
                root,
                LABEL,
                &[project("id", LABEL, &["E:/Workspace/sub/../中文 项目"])]
            )
            .is_err()
        );
    }
}
