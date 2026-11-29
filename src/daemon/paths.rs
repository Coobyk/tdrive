//! Remote path normalization and resolution against a namespace snapshot.
//! This layer is deliberately pure: daemon state supplies a cwd folder id and
//! callers receive object/folder ids without any Telegram or IPC dependency.

use crate::project::Namespace;

/// Resolve a folder path. `cwd` is a folder id (empty means root). Absolute
/// paths start at root; relative paths first resolve to their parent chain.
pub fn resolve_dir(ns: &Namespace, cwd: &str, path: &str) -> Option<String> {
    if path.trim().is_empty() || path == "." {
        return Some(cwd.to_string());
    }
    let mut cur = if path.starts_with('/') {
        String::new()
    } else {
        cwd.to_string()
    };
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if !cur.is_empty() && !ns.folders.contains_key(&cur) {
            return None;
        }
        if seg == ".." {
            cur = if cur.is_empty() {
                String::new()
            } else {
                ns.folders.get(&cur)?.parent.clone()
            };
            continue;
        }
        cur = ns
            .folders
            .iter()
            .find(|(_, f)| f.parent == cur && f.name == seg && !f.tombstoned)
            .map(|(id, _)| id.clone())?;
    }
    Some(cur)
}

pub fn resolve_file(ns: &Namespace, cwd: &str, path: &str) -> Option<String> {
    if crate::wire::is_file_id(path) {
        return Some(path.to_string());
    }
    let (dir, name) = split_parent(path);
    let parent = resolve_dir(ns, cwd, dir)?;
    ns.files
        .iter()
        .find(|(_, f)| f.parent == parent && f.name == name && !f.tombstoned)
        .map(|(id, _)| id.clone())
}

pub fn resolve_obj(ns: &Namespace, cwd: &str, path: &str) -> Option<String> {
    if crate::wire::is_file_id(path) || ns.folders.contains_key(path) {
        return Some(path.to_string());
    }
    resolve_file(ns, cwd, path).or_else(|| resolve_dir(ns, cwd, path))
}

fn split_parent(path: &str) -> (&str, &str) {
    if let Some((dir, name)) = path.rsplit_once('/') {
        if dir.is_empty() && path.starts_with('/') {
            ("/", name)
        } else {
            (dir, name)
        }
    } else {
        (".", path)
    }
}

pub fn folder_path<'a>(ns: &'a Namespace, mut id: &'a str) -> String {
    let mut parts = Vec::new();
    let mut depth = 0;
    while !id.is_empty() && depth < 64 {
        let Some(folder) = ns.folders.get(id) else {
            break;
        };
        parts.push(folder.name.clone());
        id = &folder.parent;
        depth += 1;
    }
    parts.reverse();
    format!("/{}", parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::FolderEntry;

    fn folder(id: &str, name: &str, parent: &str) -> FolderEntry {
        FolderEntry {
            id: id.into(),
            name: name.into(),
            parent: parent.into(),
            tombstoned: false,
            revision: 1,
        }
    }

    fn ns() -> Namespace {
        let mut ns = Namespace::new();
        for f in [
            folder("a", "photos", ""),
            folder("b", "2024", "a"),
            folder("c", "docs", ""),
        ] {
            ns.folders.insert(f.id.clone(), f);
        }
        ns
    }

    #[test]
    fn resolves_relative_and_absolute_dirs() {
        let ns = ns();
        assert_eq!(resolve_dir(&ns, "", "/photos/2024").as_deref(), Some("b"));
        assert_eq!(resolve_dir(&ns, "a", "2024").as_deref(), Some("b"));
        assert_eq!(resolve_dir(&ns, "a", "../docs").as_deref(), Some("c"));
        assert_eq!(resolve_dir(&ns, "a", ".").as_deref(), Some("a"));
    }

    #[test]
    fn dotdot_at_root_stays_root() {
        let ns = ns();
        assert_eq!(resolve_dir(&ns, "", "..").as_deref(), Some(""));
    }

    #[test]
    fn invalid_cwd_is_not_silently_root() {
        let ns = ns();
        assert_eq!(resolve_dir(&ns, "missing", "photos"), None);
    }
}
