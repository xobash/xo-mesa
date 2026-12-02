//! Recoverable, reviewed multi-file writes. Durable intent precedes publication.
use crate::vaultwrite::{write_atomic, ExpectedCurrent, WRITE_LOCK};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

static ACCESS: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

// Readers may overlap; a research publication excludes Mesa sync/save/scan.
// On restart, recover under exclusive access before handing out a read lease.
pub async fn access(root: &Path) -> Result<tokio::sync::RwLockReadGuard<'static, ()>, String> {
    let guard = ACCESS.read().await;
    if !root.join(RECORD).try_exists().map_err(|e| e.to_string())? {
        return Ok(guard);
    }
    drop(guard);
    let guard = ACCESS.write().await;
    let owned_root = root.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || recover(&owned_root))
        .await
        .map_err(|e| e.to_string())??;
    Ok(tokio::sync::RwLockWriteGuard::downgrade(guard))
}

/// The exclusive side of the access lease: a research publication waits for
/// current readers and holds every later reader until it settles.
pub(crate) async fn exclusive_access() -> tokio::sync::RwLockWriteGuard<'static, ()> {
    ACCESS.write().await
}

/// Refuse a save while a research record waits in a folder from the
/// target's own up to and including `root`, the outermost approved vault
/// that contains it. Recovery only ever handles a vault root's record, so a
/// record above every vault never blocks a save.
pub fn require_recovered_target(path: &Path, root: &Path) -> Result<(), String> {
    let root_depth = root.components().count();
    for parent in path.ancestors().skip(1) {
        if parent.components().count() < root_depth {
            break;
        }
        if parent
            .join(RECORD)
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Err("Research recovery is pending. Reopen the vault before saving.".into());
        }
    }
    Ok(())
}

const RECORD: &str = ".mesa-research-transaction.json";
const LIMIT: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    rel_path: String,
    content: String,
    expected_content: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Entry {
    rel: String,
    #[serde(with = "hex_bytes_option")]
    before: Option<Vec<u8>>,
    #[serde(with = "hex_bytes")]
    after: Vec<u8>,
}

/// Record bytes as hex text: a 16 MiB entry stays near 32 MiB of JSON instead
/// of a number array several times larger. Records written as number arrays by
/// earlier versions still load.
mod hex_bytes {
    use serde::de::{self, SeqAccess, Visitor};
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&crate::hex::encode(bytes))
    }

    struct BytesVisitor;
    impl<'de> Visitor<'de> for BytesVisitor {
        type Value = Vec<u8>;
        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("hex text or a byte array")
        }
        fn visit_str<E: de::Error>(self, text: &str) -> Result<Vec<u8>, E> {
            if !text.len().is_multiple_of(2) {
                return Err(E::custom("odd-length hex"));
            }
            crate::hex::decode(text).ok_or_else(|| E::custom("invalid hex"))
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
            let mut bytes = Vec::new();
            while let Some(byte) = seq.next_element::<u8>()? {
                bytes.push(byte);
            }
            Ok(bytes)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        deserializer.deserialize_any(BytesVisitor)
    }
}

mod hex_bytes_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize)]
    struct Hex<'a>(#[serde(with = "super::hex_bytes")] &'a Vec<u8>);
    #[derive(Deserialize)]
    struct Owned(#[serde(with = "super::hex_bytes")] Vec<u8>);

    pub fn serialize<S: Serializer>(
        bytes: &Option<Vec<u8>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        bytes.as_ref().map(Hex).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<u8>>, D::Error> {
        Ok(Option::<Owned>::deserialize(deserializer)?.map(|owned| owned.0))
    }
}
#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    committed: bool,
    entries: Vec<Entry>,
}

fn target(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel
        .split('/')
        .any(|s| s.is_empty() || s.starts_with('.') || s.contains('\\'))
    {
        return Err("unsafe research path".into());
    }
    if !crate::vaultscope::resolves_visible(root, rel) {
        return Err("unsafe research path".into());
    }
    let path = crate::sync_core::safe_join_confined(root, rel).ok_or("unsafe research path")?;
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return Err("research target is not a regular file".into());
    }
    Ok(path)
}
/// One no-follow, non-blocking open; size is checked on that handle and the
/// read stops one byte past the limit even if the file grows.
fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    const UNSUPPORTED: &str = "research file is unsupported or too large";
    let file = match crate::sync_core::open_file_no_follow(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(UNSUPPORTED.into()),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Err(UNSUPPORTED.into()),
        Err(e) => return Err(e.to_string()),
    };
    if file.metadata().map_err(|e| e.to_string())?.len() > LIMIT as u64 {
        return Err(UNSUPPORTED.into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > LIMIT {
        return Err(UNSUPPORTED.into());
    }
    Ok(Some(bytes))
}
fn expected(bytes: Option<&[u8]>) -> ExpectedCurrent {
    match bytes {
        None => ExpectedCurrent::Missing,
        Some(bytes) => ExpectedCurrent::Hash {
            sha256: crate::hex::sha256_hex(bytes),
            size: bytes.len() as u64,
        },
    }
}
fn flush_folder(root: &Path) -> Result<(), String> {
    crate::sync_core::platform_fs::sync_directory(root).map_err(|e| e.to_string())
}
fn flush_parents(root: &Path, target: &Path) -> Result<(), String> {
    let mut folder = target.parent().ok_or("research target has no parent")?;
    loop {
        if !folder.starts_with(root) {
            return Err("research parent escaped the vault".into());
        }
        flush_folder(folder)?;
        if folder == root {
            return Ok(());
        }
        folder = folder.parent().ok_or("research parent escaped the vault")?;
    }
}
/// Publish `record` only over the exact record bytes this transaction last
/// wrote (`previous`), or into a missing record for the first write. A record
/// changed underneath is refused and kept, never overwritten. Returns the
/// bytes now on disk for the next precondition.
fn save_record(root: &Path, record: &Record, previous: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let bytes = serde_json::to_vec(record).map_err(|e| e.to_string())?;
    write_atomic(&root.join(RECORD), &bytes, &expected(previous))?;
    Ok(bytes)
}
/// After a failed completion marker the record holds either the rollback
/// intent (the marker never landed) or the marker (a later step failed).
/// Restore the intent only over one of those two exact versions.
fn restore_rollback_intent(root: &Path, intent: &[u8], marker: &Record) -> Result<(), String> {
    let marker = serde_json::to_vec(marker).map_err(|e| e.to_string())?;
    let current = read_record_bytes(root)?;
    if current.as_deref() == Some(intent) {
        return Ok(());
    }
    if current.as_deref() != Some(marker.as_slice()) {
        return Err("the recovery record changed outside the transaction".into());
    }
    write_atomic(&root.join(RECORD), intent, &expected(Some(&marker)))
}
/// One no-follow, non-blocking, bounded read of the record.
fn read_record_bytes(root: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    // A FIFO or device at the record path must not stall under WRITE_LOCK.
    let file = match crate::sync_core::open_file_no_follow(&root.join(RECORD)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Err("invalid record file".into())
        }
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take((LIMIT * 8 + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > LIMIT * 8 {
        return Err("Research recovery is pending: record exceeds limit".into());
    }
    Ok(Some(bytes))
}
fn remove_record(root: &Path) -> Result<(), String> {
    fs::remove_file(root.join(RECORD)).map_err(|e| e.to_string())?;
    flush_folder(root)
}
fn validate(record: &Record) -> Result<(), String> {
    let mut paths = HashSet::new();
    let size: usize = record
        .entries
        .iter()
        .map(|e| e.after.len() + e.before.as_ref().map_or(0, Vec::len))
        .sum();
    if record.version != 1
        || record.entries.len() > 256
        || size > LIMIT
        || record.entries.iter().any(|e| !paths.insert(e.rel.clone()))
    {
        return Err("invalid research recovery record".into());
    }
    Ok(())
}
/// Move a file the transaction created to Deleted files instead of deleting
/// authored bytes, in the form that lists and restores the exact original
/// path. Recheck at once; an external replacement goes back, and if it cannot,
/// the error names where its bytes are (vault-relative, never absolute).
fn trash_created(root: &Path, entry: &Entry, path: &Path) -> Result<(), String> {
    let stamp = crate::sync_core::now_ms();
    let trash_rel = match entry.rel.rsplit_once('/') {
        Some((parent, name)) => format!("{parent}/.mesa-trash/{stamp}-{name}"),
        None => format!(".mesa-trash/{stamp}/{}", entry.rel),
    };
    crate::vaultops::move_entry(root, &entry.rel, &trash_rel)?;
    #[cfg(test)]
    tests::after_trash_move(root, &entry.rel, &trash_rel);
    let rescue = crate::sync_core::safe_join_confined(root, &trash_rel)
        .ok_or("unsafe research recovery path")?;
    if read(&rescue)?.as_deref() != Some(entry.after.as_slice()) {
        return Err(match crate::vaultops::move_entry(root, &trash_rel, &entry.rel) {
            Ok(()) => format!("{} changed during recovery", entry.rel),
            Err(error) => format!(
                "{} changed during recovery and could not be put back ({error}); its bytes are in {trash_rel}",
                entry.rel
            ),
        });
    }
    // Make both the source unlink and rescued bytes durable.
    flush_parents(root, path)?;
    flush_parents(root, &rescue)
}
fn rollback(root: &Path, record: &Record) -> Result<(), String> {
    let mut failures = Vec::new();
    for entry in record.entries.iter().rev() {
        let result = (|| {
            let path = target(root, &entry.rel)?;
            let current = read(&path)?;
            if current == entry.before {
                return Ok(());
            }
            if current.as_deref() != Some(entry.after.as_slice()) {
                return Err(format!("{} changed outside the transaction", entry.rel));
            }
            match &entry.before {
                Some(bytes) => write_atomic(&path, bytes, &expected(Some(&entry.after))),
                None => trash_created(root, entry, &path),
            }
        })();
        if let Err(error) = result {
            failures.push(error);
        }
    }
    if failures.is_empty() {
        remove_record(root)
    } else {
        Err(format!(
            "Research recovery is pending: {}. The recovery record and originals were retained.",
            failures.join("; ")
        ))
    }
}
fn recover_unlocked(root: &Path) -> Result<(), String> {
    let path = root.join(RECORD);
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    if fs::symlink_metadata(&path)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("Research recovery is pending: invalid record path".into());
    }
    let Some(bytes) = read_record_bytes(root)? else {
        return Ok(());
    };
    let record: Record = serde_json::from_slice(&bytes)
        .map_err(|_| "Research recovery is pending: unreadable record")?;
    validate(&record)?;
    if record.committed {
        remove_record(root)
    } else {
        rollback(root, &record)
    }
}
pub fn recover(root: &Path) -> Result<(), String> {
    let _guard = WRITE_LOCK.write().unwrap_or_else(|p| p.into_inner());
    recover_unlocked(root).map_err(|e| format!("Research recovery is pending: {e}"))
}
fn apply(
    root: &Path,
    changes: Vec<Change>,
    stop_after: Option<usize>,
) -> Result<Vec<String>, String> {
    recover_unlocked(root)?;
    if changes.len() > 256
        || changes
            .iter()
            .try_fold(0usize, |n, c| {
                n.checked_add(c.content.len())?
                    .checked_add(c.expected_content.as_ref().map_or(0, String::len))
            })
            .is_none_or(|n| n > LIMIT)
    {
        return Err("research transaction exceeds limits".into());
    }
    let mut record = Record {
        version: 1,
        committed: false,
        entries: Vec::new(),
    };
    for change in changes {
        let path = target(root, &change.rel_path)?;
        let before = read(&path)?;
        if before.as_deref() != change.expected_content.as_ref().map(|s| s.as_bytes()) {
            return Err(format!("{} changed since review", change.rel_path));
        }
        record.entries.push(Entry {
            rel: change.rel_path,
            before,
            after: change.content.into_bytes(),
        });
    }
    validate(&record)?;
    if record.entries.is_empty() {
        return Ok(Vec::new());
    }
    let intent = save_record(root, &record, None)?;
    for (index, entry) in record.entries.iter().enumerate() {
        if stop_after == Some(index) {
            return Err("simulated interruption".into());
        }
        let result = (|| {
            let path = target(root, &entry.rel)?;
            crate::sync_core::ensure_real_parent(&path).map_err(|e| e.to_string())?;
            write_atomic(&path, &entry.after, &expected(entry.before.as_deref()))?;
            if read(&path)?.as_deref() != Some(entry.after.as_slice()) {
                return Err(format!(
                    "{} changed before research verification",
                    entry.rel
                ));
            }
            // The leaf write flushes its folder; also flush new ancestor
            // entries before the durable completion marker can discard intent.
            flush_parents(root, &path)
        })();
        if let Err(error) = result {
            return match rollback(root, &record) {
                Ok(()) => Err(format!("{error}. The original files were restored.")),
                Err(recovery) => Err(format!("{error}. {recovery}")),
            };
        }
    }
    if stop_after == Some(record.entries.len()) {
        return Err("simulated interruption".into());
    }
    record.committed = true;
    #[cfg(test)]
    tests::before_completion_marker(root);
    if let Err(error) = save_record(root, &record, Some(&intent)) {
        // Without durable completion, recovery must undo this transaction.
        // A failed cleanup may leave the completed marker on disk. Publish
        // durable rollback intent before undoing any target. If that fails,
        // keep the complete file set and recovery record for the next open.
        if let Err(recovery) = restore_rollback_intent(root, &intent, &record) {
            return Err(format!("{error}. Research recovery is pending: {recovery}"));
        }
        record.committed = false;
        return match rollback(root, &record) {
            Ok(()) => Err(format!("{error}. The original files were restored.")),
            Err(recovery) => Err(format!("{error}. {recovery}")),
        };
    }
    let paths = record.entries.iter().map(|e| e.rel.clone()).collect();
    // A committed record left after cleanup failure is harmless and retryable.
    let _ = remove_record(root);
    Ok(paths)
}
pub(crate) const RESEARCH_APPLY_MAIN_ONLY: &str = "research apply belongs to the main workspace";
#[tauri::command]
pub async fn vault_apply_research(
    app: tauri::AppHandle,
    window: tauri::Window,
    root: String,
    changes: Vec<Change>,
) -> Result<Vec<String>, String> {
    crate::require_main_for(window.label(), RESEARCH_APPLY_MAIN_ONLY)?;
    let root = crate::vaultscope::require_approved(&app, &root)?;
    // Avoid queuing a writer behind an outgoing sync whose network requests
    // need this server to keep accepting readers. Applies and outgoing sync
    // reserve the same run slot before taking the access lease.
    let run = crate::sync::SyncRunGuard::acquire()?;
    let access = exclusive_access().await;
    tauri::async_runtime::spawn_blocking(move || {
        let _run = run;
        let _access = access;
        let _guard = WRITE_LOCK.write().unwrap_or_else(|p| p.into_inner());
        apply(&root, changes, None)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
#[path = "vaulttransaction_tests.rs"]
mod tests;
