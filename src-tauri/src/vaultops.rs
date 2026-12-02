//! Renderer mutation authority is restricted to directories and recoverable moves.
use crate::{sync_core, vaultwrite};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

pub(crate) const RECOVERY_MAIN_ONLY: &str = "recovery belongs to the main workspace";
fn main_only(window: &tauri::Window) -> Result<(), String> {
    crate::require_main_for(window.label(), RECOVERY_MAIN_ONLY)
}
fn visible(rel: &str) -> bool {
    sync_core::vault_join(Path::new(""), rel).is_some()
        && rel
            .split('/')
            .all(|p| !crate::vault_names::is_hidden_name(p))
}
/// A recovery item: an entry below a `.mesa-trash` folder that is not itself
/// under a hidden folder. Restore and purge both use this rule.
pub(crate) fn recovery(rel: &str) -> bool {
    let parts: Vec<_> = rel.split('/').collect();
    sync_core::vault_join(Path::new(""), rel).is_some()
        && parts
            .iter()
            .position(|p| *p == ".mesa-trash")
            .is_some_and(|i| i + 1 < parts.len() && parts[..i].iter().all(|p| !p.starts_with('.')))
}
fn create_directory(root: &Path, rel: &str) -> Result<(), String> {
    if rel.is_empty() {
        return Ok(());
    }
    if !visible(rel) || !crate::vaultscope::resolves_visible(root, rel) {
        return Err("invalid vault directory".into());
    }
    #[cfg(unix)]
    {
        sync_core::RootedTarget::resolve_local(root, &format!("{rel}/.directory-check"), true)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    {
        let path = root.join(rel).join(".directory-check");
        let _guard =
            sync_core::WindowsParentGuard::acquire(&path, true).map_err(|e| e.to_string())?;
    }
    Ok(())
}
/// Move `from` to `to` without replacing anything. The source must exist
/// (no-follow) before any destination folder is created, and folders this
/// call created are removed again, while empty, if the move fails.
pub(crate) fn move_entry(root: &Path, from: &str, to: &str) -> Result<(), String> {
    let source = sync_core::vault_join(root, from).ok_or("invalid source")?;
    fs::symlink_metadata(&source).map_err(|e| format!("recovery source is unavailable: {e}"))?;
    let created = missing_parents(root, to);
    let moved = move_entry_unchecked(root, from, to);
    if moved.is_err() {
        remove_created_parents(root, &created);
    }
    moved
}
/// Parent folders of `to` that do not exist yet, outermost first.
fn missing_parents(root: &Path, to: &str) -> Vec<String> {
    let parts: Vec<_> = to.split('/').collect();
    (1..parts.len())
        .map(|depth| parts[..depth].join("/"))
        .filter(|rel| {
            fs::symlink_metadata(root.join(rel))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
        .collect()
}
/// Remove `created` folders innermost first; stop at the first that is not
/// empty or cannot be removed.
fn remove_created_parents(root: &Path, created: &[String]) {
    for rel in created.iter().rev() {
        #[cfg(unix)]
        let removed = sync_core::RootedTarget::resolve_local(root, rel, false)
            .and_then(|dir| dir.remove_empty_dir());
        #[cfg(not(unix))]
        let removed = match sync_core::vault_join_confined(root, rel) {
            Some(path) => fs::remove_dir(path),
            None => return,
        };
        if removed.is_err() {
            return;
        }
    }
}
fn move_entry_unchecked(root: &Path, from: &str, to: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        let from =
            sync_core::RootedTarget::resolve_local(root, from, false).map_err(|e| e.to_string())?;
        let to =
            sync_core::RootedTarget::resolve_local(root, to, true).map_err(|e| e.to_string())?;
        from.move_entry_no_replace(&to).map_err(|e| e.to_string())
    }
    #[cfg(windows)]
    {
        let from = sync_core::vault_join_confined(root, from).ok_or("invalid source")?;
        let to = sync_core::vault_join_confined(root, to).ok_or("invalid destination")?;
        let _source =
            sync_core::WindowsParentGuard::acquire(&from, false).map_err(|e| e.to_string())?;
        let _target =
            sync_core::WindowsParentGuard::acquire(&to, true).map_err(|e| e.to_string())?;
        let meta = fs::symlink_metadata(&from).map_err(|e| e.to_string())?;
        use std::os::windows::fs::MetadataExt;
        if meta.file_type().is_symlink()
            || !sync_core::platform_fs::path_is_in_place(&from, meta.file_attributes())
                .map_err(|e| e.to_string())?
        {
            return Err("linked recovery source".into());
        }
        sync_core::move_file_no_replace(&from, &to).map_err(|e| e.to_string())
    }
}
#[tauri::command]
pub async fn vault_create_directory(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let (root, rel) = crate::vaultscope::approved_path(&app, &path)?;
    let access = crate::vaulttransaction::access(&root).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _access = access;
        create_directory(&root, &rel)
    })
    .await
    .map_err(|e| e.to_string())?
}
/// Move a visible entry to `.mesa-trash/<stamp>/<rel>`. Callers hold the write gate.
fn move_to_recovery(root: &Path, rel: &str) -> Result<(), String> {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    move_entry(root, rel, &format!(".mesa-trash/{stamp}/{rel}"))
}
#[tauri::command]
pub async fn vault_move_to_recovery(
    app: tauri::AppHandle,
    window: tauri::Window,
    path: String,
) -> Result<(), String> {
    main_only(&window)?;
    let (root, rel) = crate::vaultscope::approved_path(&app, &path)?;
    if !visible(&rel) || !crate::vaultscope::resolves_visible(&root, &rel) {
        return Err("select a visible vault entry".into());
    }
    let access = crate::vaulttransaction::access(&root).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _access = access;
        let _lock = vaultwrite::WRITE_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        move_to_recovery(&root, &rel)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
pub async fn vault_restore_recovery(
    app: tauri::AppHandle,
    window: tauri::Window,
    root: String,
    trash_rel_path: String,
    target_rel_path: String,
) -> Result<(), String> {
    main_only(&window)?;
    let root = crate::vaultscope::require_approved(&app, &root)?;
    if !recovery(&trash_rel_path)
        || !visible(&target_rel_path)
        || !crate::vaultscope::resolves_visible(&root, &target_rel_path)
    {
        return Err("invalid recovery restore".into());
    }
    let access = crate::vaulttransaction::access(&root).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _access = access;
        let _lock = vaultwrite::WRITE_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        move_entry(&root, &trash_rel_path, &target_rel_path)?;
        prune_empty_trash_parents(&root, &trash_rel_path);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// A save/backup/rescue artifact of a visible target: `(target, label)`.
fn artifact(name: &str) -> Option<(&str, &str)> {
    match crate::vaultscope::parse_write_artifact(name)? {
        crate::vaultscope::WriteArtifact::Write { target, label } if visible(target) => {
            Some((target, label))
        }
        _ => None,
    }
}
fn stale(path: &Path) -> Result<bool, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err("recovery artifact must be a regular file".into());
    }
    Ok(meta
        .modified()
        .map_err(|e| e.to_string())?
        .elapsed()
        .is_ok_and(|age| age >= Duration::from_secs(60)))
}
/// Largest original `recover_artifact` restores: `vaultwrite`'s save limit.
const RECOVER_LIMIT: u64 = 1024 * 1024 * 1024;
pub(crate) fn recover_artifact(root: &Path, rel: &str, restore: bool) -> Result<(), String> {
    recover_artifact_limited(root, rel, restore, RECOVER_LIMIT)
}
/// Read at most `limit` bytes; a longer original is refused before any write.
fn read_original(file: fs::File, limit: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("recovery original exceeds the 1 GiB save limit".into());
    }
    Ok(bytes)
}
fn recover_artifact_limited(
    root: &Path,
    rel: &str,
    restore: bool,
    limit: u64,
) -> Result<(), String> {
    let path = sync_core::vault_join_confined(root, rel).ok_or("invalid artifact path")?;
    let name = path
        .file_name()
        .and_then(|p| p.to_str())
        .ok_or("invalid artifact")?;
    let sync_temp = matches!(
        crate::vaultscope::parse_write_artifact(name),
        Some(crate::vaultscope::WriteArtifact::SyncStage)
    );
    let details = artifact(name);
    if details.is_none() && !sync_temp {
        return Err("not a write artifact".into());
    }
    if !stale(&path)? {
        return Err("write artifact is still active".into());
    }
    #[cfg(unix)]
    let held =
        sync_core::RootedTarget::resolve_local(root, rel, false).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let _guard = sync_core::WindowsParentGuard::acquire(&path, false).map_err(|e| e.to_string())?;
    if let Some((target, label)) = details {
        let parent = path.parent().ok_or("artifact has no parent")?;
        let target_path =
            path.with_file_name(crate::vaultscope::artifact_target_name(parent, target)?);
        if matches!(label, "backup" | "rescue") {
            for entry in fs::read_dir(parent).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry
                    .file_name()
                    .to_str()
                    .and_then(artifact)
                    .is_some_and(|(t, l)| t == target && l != "save")
                    && !stale(&entry.path())?
                {
                    return Err("another original artifact is active".into());
                }
            }
        }
        if restore {
            if label == "save" {
                return Err("candidate bytes are not recovery originals".into());
            }
            #[cfg(unix)]
            let file = held.open_read().map_err(|e| e.to_string())?;
            #[cfg(windows)]
            let file = sync_core::open_file_no_follow(&path).map_err(|e| e.to_string())?;
            let bytes = read_original(file, limit)?;
            vaultwrite::write_atomic(&target_path, &bytes, &vaultwrite::ExpectedCurrent::Missing)?;
        } else if label == "rescue" || (label == "backup" && !target_path.is_file()) {
            return Err("original recovery bytes must be retained".into());
        }
    } else if restore {
        return Err("sync staging is not an original".into());
    }
    #[cfg(unix)]
    held.remove_entry().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    fs::remove_file(&path).map_err(|e| e.to_string())?;
    Ok(())
}
#[tauri::command]
pub async fn vault_recover_artifact(
    app: tauri::AppHandle,
    window: tauri::Window,
    root: String,
    path: String,
    restore: bool,
) -> Result<(), String> {
    main_only(&window)?;
    let root = crate::vaultscope::require_approved(&app, &root)?;
    let (path_root, rel) = crate::vaultscope::approved_path(&app, &path)?;
    if path_root != root {
        return Err("artifact is outside the selected vault".into());
    }
    let access = crate::vaulttransaction::access(&root).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _access = access;
        let _lock = vaultwrite::WRITE_LOCK
            .write()
            .unwrap_or_else(|e| e.into_inner());
        recover_artifact(&root, &rel, restore)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryEntry {
    pub(crate) trash_rel_path: String,
    pub(crate) original_rel_path: String,
    name: String,
    is_directory: bool,
}
fn recovery_original(rel: &str) -> Option<String> {
    let parts: Vec<_> = rel.split('/').collect();
    let index = parts.iter().position(|p| *p == ".mesa-trash")?;
    if index == 0 {
        if parts.len() < 3 {
            return None;
        }
        return Some(parts[2..].join("/"));
    }
    if parts.len() != index + 2 {
        return None;
    }
    let name = parts[index + 1];
    let (_, name) = name.split_once('-')?;
    let name = name.strip_prefix("remote--").unwrap_or(name);
    Some(format!("{}/{}", parts[..index].join("/"), name))
}
/// A root-trash delete keeps the original folders (`.mesa-trash/<stamp>/notes/a.md`).
/// Follow a chain of single visible children so the item lists as the deleted
/// entry, not a folder that may still exist in the vault. At most `steps`
/// levels are followed, so the listed path stays within the depth cap.
fn deepest_single_entry(path: std::path::PathBuf, steps: usize) -> (std::path::PathBuf, bool) {
    let mut current = path;
    for _ in 0..steps {
        let Ok(mut entries) = fs::read_dir(&current) else {
            return (current, true);
        };
        let (Some(Ok(only)), None) = (entries.next(), entries.next()) else {
            return (current, true);
        };
        let Ok(kind) = only.file_type() else {
            return (current, true);
        };
        let name = only.file_name();
        if kind.is_symlink() || !name.to_str().is_some_and(visible) || is_reparse(&only) {
            return (current, true);
        }
        if !kind.is_dir() {
            return (only.path(), false);
        }
        current = only.path();
    }
    (current, true)
}
/// A link-like reparse point (junction, mount point); cloud placeholders are not.
#[cfg(windows)]
fn is_reparse(entry: &fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    !entry.metadata().is_ok_and(|meta| {
        sync_core::platform_fs::path_is_in_place(&entry.path(), meta.file_attributes())
            .unwrap_or(false)
    })
}
#[cfg(not(windows))]
fn is_reparse(_entry: &fs::DirEntry) -> bool {
    false
}
pub(crate) fn list_recovery(root: &Path) -> Result<Vec<RecoveryEntry>, String> {
    /// List one folder: recovery items go to `out`, subfolders to `pending`.
    fn scan(
        root: &Path,
        dir: &Path,
        in_trash: bool,
        depth: usize,
        out: &mut Vec<RecoveryEntry>,
        pending: &mut Vec<(std::path::PathBuf, bool, usize)>,
    ) -> Result<(), String> {
        // No recovery item lives deeper than the vault's depth cap.
        if depth > crate::vault_names::MAX_REL_SEGMENTS {
            return Ok(());
        }
        // Only the vault root is fatal; an unreadable folder must not hide
        // every other recovery item.
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if dir == root => return Err(error.to_string()),
            Err(_) => return Ok(()),
        };
        for entry in entries {
            let Ok(entry) = entry else { continue };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() || is_reparse(&entry) {
                continue;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let rel_of = |path: &Path| -> Result<String, String> {
                Ok(path
                    .strip_prefix(root)
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/"))
            };
            let rel = rel_of(&path)?;
            if in_trash {
                if let Some(original) = recovery_original(&rel) {
                    if !visible(&original) {
                        continue;
                    }
                    let (path, is_directory) = if kind.is_dir() && rel.starts_with(".mesa-trash/") {
                        let steps = crate::vault_names::MAX_REL_SEGMENTS
                            .saturating_sub(rel.split('/').count());
                        deepest_single_entry(path, steps)
                    } else {
                        (path, kind.is_dir())
                    };
                    let rel = rel_of(&path)?;
                    let Some(original) = recovery_original(&rel).filter(|o| visible(o)) else {
                        continue;
                    };
                    out.push(RecoveryEntry {
                        name: original.rsplit('/').next().unwrap_or("").into(),
                        trash_rel_path: rel,
                        original_rel_path: original,
                        is_directory,
                    });
                } else if kind.is_dir() {
                    pending.push((path, true, depth + 1));
                }
            } else if kind.is_dir()
                && (name == ".mesa-trash" || !crate::vault_names::is_hidden_name(&name))
            {
                pending.push((path, name == ".mesa-trash", depth + 1));
            }
        }
        Ok(())
    }
    // An explicit folder stack, never recursion: the result is sorted, so
    // visit order does not matter, and a deep tree cannot exhaust the stack.
    let mut entries = Vec::new();
    let mut pending: Vec<(std::path::PathBuf, bool, usize)> = Vec::new();
    scan(root, root, false, 0, &mut entries, &mut pending)?;
    while let Some((dir, in_trash, depth)) = pending.pop() {
        scan(root, &dir, in_trash, depth, &mut entries, &mut pending)?;
    }
    entries.sort_by(|a, b| a.original_rel_path.cmp(&b.original_rel_path));
    Ok(entries)
}
/// After a root-trash restore, remove the now-empty folders it leaves under
/// `.mesa-trash/<stamp>/`, so they never list as deleted items.
pub(crate) fn prune_empty_trash_parents(root: &Path, trash_rel: &str) {
    let parts: Vec<_> = trash_rel.split('/').collect();
    if parts.first() != Some(&".mesa-trash") {
        return;
    }
    for depth in (2..parts.len()).rev() {
        let rel = parts[..depth].join("/");
        #[cfg(unix)]
        let removed = sync_core::RootedTarget::resolve_local(root, &rel, false)
            .and_then(|dir| dir.remove_empty_dir());
        #[cfg(not(unix))]
        let removed = match sync_core::vault_join_confined(root, &rel) {
            Some(path) => fs::remove_dir(path),
            None => return,
        };
        if removed.is_err() {
            return;
        }
    }
}
#[tauri::command]
pub async fn vault_list_recovery(
    app: tauri::AppHandle,
    root: String,
) -> Result<Vec<RecoveryEntry>, String> {
    let root = crate::vaultscope::require_approved(&app, &root)?;
    let access = crate::vaulttransaction::access(&root).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _access = access;
        list_recovery(&root)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
#[path = "vaultops_tests.rs"]
mod tests;
