#[path = "atomic_replace.rs"]
mod atomic_replace;
#[path = "file_metadata.rs"]
pub(crate) mod file_metadata;
#[path = "sync_fs.rs"]
mod filesystem;
#[path = "hex.rs"]
pub(crate) mod hex;
#[path = "platform_fs.rs"]
pub(crate) mod platform_fs;
#[path = "vault_names.rs"]
pub(crate) mod vault_names;
pub(crate) use atomic_replace::*;
pub use filesystem::*;

#[path = "sync_journal.rs"]
mod journal;
#[path = "sync_journal_store.rs"]
mod journal_store;
#[path = "sync_paths.rs"]
mod paths;
#[path = "sync_wire.rs"]
mod wire;
pub use journal::*;
pub use journal_store::*;
pub use paths::*;
pub use wire::*;

// Sync manifests, journals, conflict names, and verified filesystem operations.
// Network transport and TLS identity live in sync.rs.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Keep every ancestor stable until a path-based Windows operation finishes.
/// Denying write/delete sharing also denies junction retargeting and renames.
#[cfg(windows)]
pub struct WindowsParentGuard(Vec<std::fs::File>);

#[cfg(windows)]
impl WindowsParentGuard {
    pub fn acquire(target: &Path, create: bool) -> std::io::Result<Self> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ,
        };
        if !target.is_absolute() {
            return Err(invalid_data("sync path must be absolute"));
        }
        let parent = target
            .parent()
            .ok_or_else(|| invalid_data("sync path has no parent"))?;
        let mut path = PathBuf::new();
        let mut handles = Vec::new();
        for component in parent.components() {
            path.push(component.as_os_str());
            if matches!(component, std::path::Component::Prefix(_)) {
                continue;
            }
            let open = || {
                std::fs::OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES)
                    .share_mode(FILE_SHARE_READ)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(&path)
            };
            let handle = match open() {
                Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
                    match std::fs::create_dir(&path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error),
                    }
                    open()?
                }
                result => result?,
            };
            let metadata = handle.metadata()?;
            // Cloud placeholders (OneDrive) are real directories; links are not.
            if !metadata.is_dir()
                || !platform_fs::handle_is_in_place(&handle, metadata.file_attributes())?
            {
                return Err(invalid_data("sync ancestor is not a real directory"));
            }
            // Every Windows use of recovery storage passes here: hide a new or
            // a still-visible `.mesa-trash` the way the leading dot hides it elsewhere.
            if platform_fs::needs_hiding(component.as_os_str(), metadata.file_attributes()) {
                platform_fs::hide_control_entry(&path);
            }
            handles.push(handle);
        }
        Ok(Self(handles))
    }
}

#[cfg(windows)]
impl Drop for WindowsParentGuard {
    fn drop(&mut self) {
        // Descendants release before their ancestors.
        while self.0.pop().is_some() {}
    }
}

/// Open a regular file for reading without following a final link or
/// blocking on a FIFO or device; the type is checked on the opened handle, so
/// a swap between check and open cannot slip in. Windows: cloud placeholders
/// pass, links do not; no ancestor is pinned, so a path-based caller holds a
/// `WindowsParentGuard` for as long as it needs the parents stable.
/// A non-file fails with `InvalidData`.
pub fn open_regular_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || !platform_fs::handle_is_in_place(&file, metadata.file_attributes())?
        {
            return Err(invalid_data("input is not a regular file"));
        }
        Ok(file)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid_data("input is not a regular file"));
        }
        Ok(file)
    }
    #[cfg(not(any(windows, unix)))]
    {
        std::fs::File::open(path)
    }
}

/// `open_regular_no_follow` with every Windows ancestor pinned for the open.
pub fn open_file_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(windows)]
    let _parents = WindowsParentGuard::acquire(path, false)?;
    open_regular_no_follow(path)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Stable walker output: vault-relative spelling and the corresponding path.
pub type VaultPath = (String, PathBuf);
/// A completed manifest plus read failures that the caller must surface.
pub type ManifestBuild = (Vec<ManifestEntry>, Vec<(String, String)>);
type VaultWalk = (Vec<VaultPath>, Vec<(String, String)>);

// === Hashing =============================================================

/// SHA-256 content identity shared by manifests, transfers and journal guards.
pub struct ContentHasher(Sha256);
impl ContentHasher {
    pub fn new() -> Self {
        Self(Sha256::new())
    }
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
    pub fn digest(&self) -> [u8; 32] {
        self.0.clone().finalize().into()
    }
    pub fn hex(&self) -> String {
        hex::encode(&self.digest())
    }
}

/// Chunk size of the streaming hasher; files are never loaded whole.
const HASH_CHUNK_BYTES: usize = 64 * 1024;

/// The one streaming SHA-256 over an already-open reader: (bytes read, digest).
/// Reads to end of input; bound it with `Read::take` when the caller needs a
/// limit. With `cancelled`, returns `None` at the next chunk boundary after
/// the flag is set.
pub fn hash_reader_until(
    mut reader: impl Read,
    cancelled: Option<&AtomicBool>,
) -> Option<std::io::Result<(u64, [u8; 32])>> {
    let mut hasher = ContentHasher::new();
    let mut buffer = [0u8; HASH_CHUNK_BYTES];
    let mut size: u64 = 0;
    loop {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return None;
        }
        let n = match reader.read(&mut buffer) {
            Ok(n) => n,
            Err(error) => return Some(Err(error)),
        };
        if n == 0 {
            return Some(Ok((size, hasher.digest())));
        }
        size += n as u64;
        hasher.update(&buffer[..n]);
    }
}

/// `hash_reader_until` without cancellation.
pub fn hash_reader(reader: impl Read) -> std::io::Result<(u64, [u8; 32])> {
    hash_reader_until(reader, None).unwrap_or_else(|| {
        Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "hash cancelled",
        ))
    })
}

/// Hash a file by streaming it through `hash_reader`. Returns (size, hash).
pub fn hash_file_streaming(path: &Path) -> std::io::Result<(u64, String)> {
    hash_file_streaming_until(path, None).unwrap_or_else(|| {
        Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "hash cancelled",
        ))
    })
}

/// Stream a file without allocating it whole. When cancellation is supplied,
/// return `None` at the next chunk boundary so sync can return control without
/// publishing a partial manifest.
fn hash_file_streaming_until(
    path: &Path,
    cancelled: Option<&AtomicBool>,
) -> Option<std::io::Result<(u64, String)>> {
    let file = match open_file_no_follow(path) {
        Ok(file) => file,
        Err(error) => return Some(Err(error)),
    };
    hash_open_file_until(file, cancelled)
}

#[cfg(unix)]
fn hash_rooted_file_until(
    root: &Path,
    rel: &str,
    cancelled: Option<&AtomicBool>,
) -> Option<std::io::Result<(u64, String)>> {
    let file = match RootedTarget::resolve(root, rel, false).and_then(|target| target.open_read()) {
        Ok(file) => file,
        Err(error) => return Some(Err(error)),
    };
    hash_open_file_until(file, cancelled)
}

fn hash_open_file_until(
    file: std::fs::File,
    cancelled: Option<&AtomicBool>,
) -> Option<std::io::Result<(u64, String)>> {
    hash_reader_until(file, cancelled)
        .map(|result| result.map(|(size, digest)| (size, hex::encode(&digest))))
}

// === Vault walking =======================================================

/// Files/dirs sync ignores. Matches the frontend vault walker
/// (`src/lib/vault.ts` `walk`): dot-prefixed names (covers `.git`,
/// `.obsidian`, `.DS_Store`), `node_modules` and Windows shell artifacts
/// (`desktop.ini`, `Thumbs.db`, `$RECYCLE.BIN`, `System Volume Information`).
pub fn ignored_name(name: &str) -> bool {
    vault_names::is_hidden_name(name) || platform_fs::is_windows_shell_artifact(name)
}

/// Longest relative path a peer may name, in UTF-8 bytes.
pub const MAX_PEER_REL_BYTES: usize = 4096;

/// Peer-facing sync path policy: everything `safe_join` accepts, minus any
/// segment the vault walk ignores. Peers may never read or change `.git/`,
/// `.obsidian/`, `.mesa-trash/`, the journal or `node_modules`; Mesa's own
/// recovery paths use `safe_join` directly and never come from a peer.
pub fn is_peer_rel(rel: &str) -> bool {
    rel.len() <= MAX_PEER_REL_BYTES
        && !vault_names::rel_too_deep(rel)
        && safe_join(Path::new("."), rel).is_some()
        && !rel
            .split('/')
            .any(|seg| ignored_name(seg) || peer_reserved_name(seg))
}

/// A path an older Mesa may still exchange: otherwise valid, but naming a
/// Windows shell file (`desktop.ini`, `Thumbs.db`, ...). Current peers drop such
/// entries instead of refusing the whole manifest or journal, so they never
/// become downloads, uploads or deletions.
pub fn is_retired_shell_rel(rel: &str) -> bool {
    let shell = |seg: &str| platform_fs::is_windows_shell_artifact(seg);
    safe_join(Path::new("."), rel).is_some()
        && rel.split('/').any(shell)
        // Every other segment must be one peers accept, so a hidden or
        // reserved path is still refused rather than dropped.
        && rel
            .split('/')
            .all(|seg| shell(seg) || !(ignored_name(seg) || peer_reserved_name(seg)))
}

/// Names a local walk would include but peers refuse (`is_peer_rel`). The
/// walkers report them as scan errors so a manifest or journal never holds a
/// path the receiving side rejects.
pub fn peer_reserved_name(seg: &str) -> bool {
    // Case-insensitive on purpose, unlike `is_hidden_name`: on a
    // case-insensitive peer filesystem (Windows) `Node_Modules` is `node_modules`.
    seg.eq_ignore_ascii_case("node_modules") || short_name_alias(seg)
}

const TOO_DEEP_ERROR: &str =
    "folder nesting is deeper than sync supports; move this file or folder closer to the vault root";
const PEER_RESERVED_NAME_ERROR: &str =
    "name is reserved for sync (Windows short name or node_modules); rename this file or folder before syncing";

/// A Windows 8.3 short name (`GIT~1`, `OBSIDI~1.JSO`) can open an ignored
/// directory or file under a different spelling, so peers may not use one.
fn short_name_alias(seg: &str) -> bool {
    let (base, ext) = seg.split_once('.').unwrap_or((seg, ""));
    if base.len() > 8 || ext.len() > 3 || ext.contains('.') {
        return false;
    }
    base.rsplit_once('~').is_some_and(|(_, number)| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// `safe_join_confined` restricted to `is_peer_rel` paths.
pub fn peer_join_confined(root: &Path, rel: &str) -> Option<PathBuf> {
    if !is_peer_rel(rel) {
        return None;
    }
    safe_join_confined(root, rel)
}

#[cfg(not(unix))]
fn rel_for_error(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .ok()
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .filter(|rel| !rel.is_empty())
        .unwrap_or_else(|| ".".to_string())
}

fn list_vault_files_with_errors_until(
    root: &Path,
    cancelled: Option<&AtomicBool>,
) -> Option<VaultWalk> {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let mut names = Vec::new();
    #[cfg(unix)]
    let completed = match RootedTarget::open_root_dir(root) {
        Ok(root_dir) => walk_rooted(root, root_dir, &mut out, &mut names, &mut errors, cancelled),
        Err(error) => {
            errors.push((".".to_string(), format!("open vault root failed: {error}")));
            true
        }
    };
    #[cfg(not(unix))]
    let completed = walk(root, root, &mut out, &mut names, &mut errors, cancelled);
    if !completed {
        return None;
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    // Check directories as well as files: differently cased folder names can
    // collide even when their contained file names differ.
    let mut seen = std::collections::HashMap::<String, String>::new();
    for rel in &names {
        let key = portable_name_key(rel);
        if let Some(first) = seen.get(&key) {
            if first != rel {
                errors.push((
                    first.clone(),
                    format!("portable name collision with {rel:?}"),
                ));
                errors.push((
                    rel.clone(),
                    format!("portable name collision with {first:?}"),
                ));
            }
        } else {
            seen.insert(key, rel.clone());
        }
    }
    Some((out, errors))
}

/// Names that one supported filesystem treats as the same entry: case-insensitive
/// (APFS, NTFS) and normalization-insensitive (APFS), so NFC first, then lowercase.
pub(crate) fn portable_name_key(rel: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(rel)
        .to_lowercase()
}

/// One open folder of the walk: its listing and, on Windows, the guard that
/// keeps its parents in place while the listing is read.
#[cfg(not(unix))]
struct WalkFrame {
    dir: PathBuf,
    entries: std::fs::ReadDir,
    #[cfg(windows)]
    _parents: WindowsParentGuard,
}

#[cfg(not(unix))]
enum WalkOpen {
    Ready(Box<WalkFrame>),
    /// The folder is reported in `errors` and left out.
    Skipped,
    Cancelled,
}

#[cfg(not(unix))]
fn open_walk_frame(
    root: &Path,
    dir: PathBuf,
    errors: &mut Vec<(String, String)>,
    cancelled: Option<&AtomicBool>,
) -> WalkOpen {
    #[cfg(windows)]
    let parents = match WindowsParentGuard::acquire(&dir.join("candidate"), false) {
        Ok(guard) => guard,
        Err(error) => {
            errors.push((
                rel_for_error(root, &dir),
                format!("lock directory failed: {error}"),
            ));
            return WalkOpen::Skipped;
        }
    };

    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return WalkOpen::Cancelled;
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push((
                rel_for_error(root, &dir),
                format!("read directory failed: {error}"),
            ));
            return WalkOpen::Skipped;
        }
    };
    WalkOpen::Ready(Box::new(WalkFrame {
        dir,
        entries,
        #[cfg(windows)]
        _parents: parents,
    }))
}

/// Depth-first walk on an explicit stack of open folders, never recursion:
/// a nested call per folder level overflows the thread stack on Windows.
/// The stack holds at most `MAX_REL_SEGMENTS` folders.
#[cfg(not(unix))]
fn walk(
    root: &Path,
    dir: &Path,
    out: &mut Vec<VaultPath>,
    names: &mut Vec<String>,
    errors: &mut Vec<(String, String)>,
    cancelled: Option<&AtomicBool>,
) -> bool {
    let mut stack: Vec<WalkFrame> = Vec::new();
    match open_walk_frame(root, dir.to_path_buf(), errors, cancelled) {
        WalkOpen::Ready(frame) => stack.push(*frame),
        WalkOpen::Skipped => return true,
        WalkOpen::Cancelled => return false,
    }
    while let Some(frame) = stack.last_mut() {
        let Some(entry) = frame.entries.next() else {
            stack.pop();
            continue;
        };
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return false;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                errors.push((
                    rel_for_error(root, &frame.dir),
                    format!("read directory entry failed: {error}"),
                ));
                continue;
            }
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if ignored_name(&name) {
            continue;
        }
        let path = entry.path();
        let rel = rel_for_error(root, &path);
        if peer_reserved_name(&name) {
            errors.push((rel, PEER_RESERVED_NAME_ERROR.to_string()));
            continue;
        }
        if vault_names::rel_too_deep(&rel) {
            errors.push((rel, TOO_DEEP_ERROR.to_string()));
            continue;
        }
        if safe_join(root, &rel).is_none() {
            errors.push((
                rel,
                "name cannot sync to Windows; rename this file or folder before syncing"
                    .to_string(),
            ));
            continue;
        }
        names.push(rel);
        let ftype = match entry.file_type() {
            Ok(t) => t,
            Err(error) => {
                errors.push((
                    rel_for_error(root, &path),
                    format!("file type failed: {error}"),
                ));
                continue;
            }
        };
        if ftype.is_dir() {
            match open_walk_frame(root, path, errors, cancelled) {
                WalkOpen::Ready(child) => stack.push(*child),
                WalkOpen::Skipped => {}
                WalkOpen::Cancelled => return false,
            }
        } else if ftype.is_file() {
            // An online-only cloud file is reported, never hashed or omitted.
            if platform_fs::path_is_not_downloaded(&path) {
                errors.push((
                    rel_for_error(root, &path),
                    platform_fs::NOT_DOWNLOADED_SYNC_ERROR.to_string(),
                ));
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root) {
                let rel = rel.to_string_lossy().replace('\\', "/");
                out.push((rel, path));
            }
        }
    }
    true
}

/// One open folder of the Unix walk and the names it still has to visit.
#[cfg(unix)]
struct RootedFrame {
    dir: std::fs::File,
    prefix: String,
    children: std::vec::IntoIter<String>,
}

/// Lists `dir`; a failed listing is reported in `errors` and the folder left out.
#[cfg(unix)]
fn rooted_frame(
    dir: std::fs::File,
    prefix: String,
    errors: &mut Vec<(String, String)>,
) -> Option<RootedFrame> {
    match RootedTarget::list_dir_names(&dir) {
        Ok(children) => Some(RootedFrame {
            dir,
            prefix,
            children: children.into_iter(),
        }),
        Err(error) => {
            let rel = if prefix.is_empty() {
                ".".to_string()
            } else {
                prefix
            };
            errors.push((rel, format!("read directory failed: {error}")));
            None
        }
    }
}

/// Depth-first walk on an explicit stack of open folders, never recursion, in
/// the same order as a nested walk. The stack holds at most `MAX_REL_SEGMENTS`
/// folders.
#[cfg(unix)]
fn walk_rooted(
    root: &Path,
    root_dir: std::fs::File,
    out: &mut Vec<VaultPath>,
    names: &mut Vec<String>,
    errors: &mut Vec<(String, String)>,
    cancelled: Option<&AtomicBool>,
) -> bool {
    use std::os::fd::{AsRawFd, FromRawFd};
    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return false;
    }
    let mut stack: Vec<RootedFrame> = Vec::new();
    if let Some(frame) = rooted_frame(root_dir, String::new(), errors) {
        stack.push(frame);
    }
    while let Some(frame) = stack.last_mut() {
        let Some(name) = frame.children.next() else {
            stack.pop();
            continue;
        };
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return false;
        }
        if ignored_name(&name) {
            continue;
        }
        let rel = if frame.prefix.is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", frame.prefix)
        };
        if peer_reserved_name(&name) {
            errors.push((rel, PEER_RESERVED_NAME_ERROR.to_string()));
            continue;
        }
        if vault_names::rel_too_deep(&rel) {
            errors.push((rel, TOO_DEEP_ERROR.to_string()));
            continue;
        }
        if safe_join(root, &rel).is_none() {
            errors.push((
                rel,
                "name cannot sync to Windows; rename this file or folder before syncing"
                    .to_string(),
            ));
            continue;
        }
        let cname = match std::ffi::CString::new(name) {
            Ok(name) => name,
            Err(_) => {
                errors.push((rel, "name contains NUL".to_string()));
                continue;
            }
        };
        // SAFETY: libc::stat is a plain C output structure; zero initialization is valid before fstatat fills it.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: dir stays open, cname is NUL-terminated, and stat is writable for this call.
        if unsafe {
            libc::fstatat(
                frame.dir.as_raw_fd(),
                cname.as_ptr(),
                &mut stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } < 0
        {
            errors.push((
                rel,
                format!("file type failed: {}", std::io::Error::last_os_error()),
            ));
            continue;
        }
        names.push(rel.clone());
        match stat.st_mode & libc::S_IFMT {
            libc::S_IFDIR => {
                // SAFETY: dir stays open and cname is NUL-terminated; O_NOFOLLOW rejects symlink directories.
                let raw = unsafe {
                    libc::openat(
                        frame.dir.as_raw_fd(),
                        cname.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if raw < 0 {
                    errors.push((
                        rel,
                        format!("open directory failed: {}", std::io::Error::last_os_error()),
                    ));
                    continue;
                }
                // SAFETY: openat returned a nonnegative descriptor that has not been transferred or closed.
                let child = unsafe { std::fs::File::from_raw_fd(raw) };
                if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return false;
                }
                if let Some(next) = rooted_frame(child, rel, errors) {
                    stack.push(next);
                }
            }
            // An online-only cloud file is reported, never hashed or omitted.
            libc::S_IFREG if walked_file_is_online_only(&stat, &rel) => {
                errors.push((rel, platform_fs::NOT_DOWNLOADED_SYNC_ERROR.to_string()))
            }
            libc::S_IFREG => out.push((rel.clone(), root.join(rel))),
            _ => {}
        }
    }
    true
}

#[cfg(all(test, unix))]
thread_local! {
    /// Vault-relative paths the walk treats as online-only cloud files.
    pub(crate) static ONLINE_ONLY_WALK_FAKE: std::cell::RefCell<std::collections::HashSet<String>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// True when a regular file met by the Unix walk has no data on this device
/// (macOS `SF_DATALESS`). Read from the walk's own no-follow stat, so the
/// file is never opened.
#[cfg(unix)]
fn walked_file_is_online_only(stat: &libc::stat, rel: &str) -> bool {
    #[cfg(test)]
    if ONLINE_ONLY_WALK_FAKE.with(|fake| fake.borrow().contains(rel)) {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = rel;
        platform_fs::flags_are_dataless(stat.st_flags)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (stat, rel);
        false
    }
}

// === Manifest ============================================================

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ManifestEntry {
    pub rel: String,
    pub size: u64,
    pub hash: String,
}

/// Below this many files hashing stays inline to avoid thread startup costs.
const PARALLEL_HASH_MIN_FILES: usize = 8;

/// Hashing threads. Keep a small application-owned budget so a cold sync does
/// not consume every core needed by editing, PDF rendering, or Pi.
fn hash_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(2)
}

/// `(index into files, streamed hash result)`.
type HashOutcome = (usize, std::io::Result<(u64, String)>);

/// Read every file within the application-owned worker budget. Metadata and
/// watcher events cannot prove content equality on every supported filesystem.
/// Always obtain fresh bytes for manifest, baseline and journal decisions.
///
/// Each file uses streaming SHA-256. Independent files share a bounded worker
/// queue; every digest matches the serial reference regardless of scheduling.
fn hash_manifest_files(
    root: &Path,
    files: &[(String, PathBuf)],
    cancelled: Option<&AtomicBool>,
) -> Option<Vec<HashOutcome>> {
    #[cfg(not(unix))]
    let _ = root;
    let threads = hash_threads().min(files.len());
    if files.len() < PARALLEL_HASH_MIN_FILES || threads <= 1 {
        let mut outcomes = Vec::with_capacity(files.len());
        for (i, (_rel, _path)) in files.iter().enumerate() {
            #[cfg(unix)]
            let result = hash_rooted_file_until(root, _rel, cancelled)?;
            #[cfg(not(unix))]
            let result = hash_file_streaming_until(_path, cancelled)?;
            outcomes.push((i, result));
        }
        return Some(outcomes);
    }
    let cursor = AtomicUsize::new(0);
    let collected: Option<Vec<Vec<HashOutcome>>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let cursor = &cursor;
                s.spawn(move || {
                    let mut local = Vec::new();
                    loop {
                        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                            return None;
                        }
                        let n = cursor.fetch_add(1, Ordering::Relaxed);
                        if n >= files.len() {
                            break;
                        }
                        let i = n;
                        #[cfg(unix)]
                        let result = hash_rooted_file_until(root, &files[i].0, cancelled)?;
                        #[cfg(not(unix))]
                        let result = hash_file_streaming_until(&files[i].1, cancelled)?;
                        local.push((i, result));
                    }
                    Some(local)
                })
            })
            .collect();
        handles
            .into_iter()
            // A panicking hash thread would poison the whole manifest; there is
            // nothing in `hash_file_streaming` that panics on I/O (errors come
            // back as `Err`), so propagate rather than silently dropping files.
            .map(|h| h.join().expect("hash thread panicked"))
            .collect::<Option<Vec<_>>>()
    });
    Some(collected?.into_iter().flatten().collect())
}

/// Build a manifest for `root`. Returns (entries, skipped) where `skipped`
/// is (rel, error) for every file that could not be read — callers surface
/// these instead of silently dropping files from the sync set.
///
/// Both outputs stay in `list_vault_files` rel order regardless of the order
/// the hashing threads finish in, so the serialized manifest is deterministic.
pub fn build_manifest(root: &Path) -> ManifestBuild {
    build_manifest_until(root, None).expect("uncancelled manifest must complete")
}

/// Cancellation-aware manifest build for the client sync path. `None` means
/// the caller requested cancellation; no partial manifest is returned.
pub fn build_manifest_cancellable(root: &Path, cancelled: &AtomicBool) -> Option<ManifestBuild> {
    build_manifest_until(root, Some(cancelled))
}

fn build_manifest_until(root: &Path, cancelled: Option<&AtomicBool>) -> Option<ManifestBuild> {
    let (files, mut skipped) = list_vault_files_with_errors_until(root, cancelled)?;
    let mut resolved: Vec<Option<std::io::Result<(u64, String)>>> =
        (0..files.len()).map(|_| None).collect();
    for (i, result) in hash_manifest_files(root, &files, cancelled)? {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return None;
        }
        resolved[i] = Some(result);
    }

    let mut entries = Vec::with_capacity(files.len());
    for ((rel, _), slot) in files.into_iter().zip(resolved) {
        match slot {
            Some(Ok((size, hash))) => entries.push(ManifestEntry { rel, size, hash }),
            // `None` is unreachable: every work item is written back above.
            None => skipped.push((rel, "hash not computed".to_string())),
            Some(Err(e)) => skipped.push((rel, e.to_string())),
        }
    }
    Some((entries, skipped))
}

/// Serialize a manifest as the wire JSON: {"files":[{"rel","size","hash"}]}.
pub fn manifest_to_json(entries: &[ManifestEntry]) -> String {
    let mut s = format!("{{\"journalVersion\":{JOURNAL_VERSION},\"syncProtocolVersion\":{SYNC_PROTOCOL_VERSION},\"files\":[");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"rel\":{},\"size\":{},\"hash\":\"{}\"}}",
            json_str(&e.rel),
            e.size,
            e.hash
        ));
    }
    s.push_str("]}");
    s
}

// === Diff ================================================================

#[derive(Debug, Default)]
pub struct ManifestDiff {
    /// Present on remote only → create locally.
    pub pull: Vec<String>,
    /// Present locally only → send to remote.
    pub push: Vec<String>,
    /// Remote changed since the shared base; local still has base bytes.
    pub pull_replace: Vec<String>,
    /// Local changed since the shared base; remote still has base bytes.
    pub push_replace: Vec<String>,
    /// Present on both sides with differing content → conflict copy.
    pub conflict: Vec<String>,
    /// Present on both sides with identical content.
    pub same: u32,
}

pub fn diff_manifests_from_base(
    local: &[ManifestEntry],
    remote: &[ManifestEntry],
    base: &[JournalEntry],
) -> ManifestDiff {
    let l: HashMap<&str, &ManifestEntry> = local.iter().map(|e| (e.rel.as_str(), e)).collect();
    let r: HashMap<&str, &ManifestEntry> = remote.iter().map(|e| (e.rel.as_str(), e)).collect();
    let b: HashMap<&str, &JournalEntry> = base.iter().map(|e| (e.rel.as_str(), e)).collect();
    let mut d = ManifestDiff::default();
    for e in remote {
        match l.get(e.rel.as_str()) {
            None => d.pull.push(e.rel.clone()),
            Some(le) if le.size != e.size || le.hash != e.hash => match b.get(e.rel.as_str()) {
                Some(previous) if previous.size == le.size && previous.hash == le.hash => {
                    d.pull_replace.push(e.rel.clone())
                }
                Some(previous) if previous.size == e.size && previous.hash == e.hash => {
                    d.push_replace.push(e.rel.clone())
                }
                _ => d.conflict.push(e.rel.clone()),
            },
            Some(_) => d.same += 1,
        }
    }
    for e in local {
        if !r.contains_key(e.rel.as_str()) {
            d.push.push(e.rel.clone());
        }
    }
    d
}

pub fn common_baseline(local: &[ManifestEntry], remote: &[ManifestEntry]) -> Vec<JournalEntry> {
    let remote_by_rel: HashMap<&str, &ManifestEntry> = remote
        .iter()
        .map(|entry| (entry.rel.as_str(), entry))
        .collect();
    local
        .iter()
        .filter_map(|entry| {
            remote_by_rel
                .get(entry.rel.as_str())
                .filter(|other| other.size == entry.size && other.hash == entry.hash)
                .map(|_| JournalEntry {
                    rel: entry.rel.clone(),
                    size: entry.size,
                    hash: entry.hash.clone(),
                })
        })
        .collect()
}

// === Conflict copies =====================================================

/// Filesystem-safe host label from a peer base URL.
pub fn host_of_base(base: &str) -> String {
    let url = if base.contains("://") {
        base.to_string()
    } else {
        format!("https://{base}")
    };
    url::Url::parse(&url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| "peer".into())
        .trim_matches(['[', ']'])
        .replace([':', '%'], "-")
}

pub fn conflict_source(name: &str, fallback: &str) -> String {
    let label: String = name
        .chars()
        .filter(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_'))
        .take(40)
        .collect();
    let label = label.trim();
    if label.is_empty() {
        fallback.to_string()
    } else {
        label.to_string()
    }
}

/// Filename for a conflict copy, e.g. "Note (conflict from peer 2026-06-23).md".
/// Mirrors `conflictName` in src/lib/sync.ts; `date` is "YYYY-MM-DD".
pub fn conflict_name(rel: &str, host: &str, date: &str) -> String {
    let tag = format!(" (conflict from {} {})", host, date);
    let dot = rel.rfind('.').map(|i| i as i64).unwrap_or(-1);
    let slash = rel.rfind('/').map(|i| i as i64).unwrap_or(-1);
    if dot > slash {
        let d = dot as usize;
        format!("{}{}{}", &rel[..d], tag, &rel[d..])
    } else {
        format!("{}{}", rel, tag)
    }
}

/// Today as "YYYY-MM-DD" (UTC), matching the TS `toISOString().slice(0,10)`.
pub fn utc_date_string() -> String {
    // Days-since-epoch → civil date (Howard Hinnant's algorithm), no chrono dep.
    let days = (now_ms() / 86_400_000) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", y, m, d)
}

// === Paths & verified commits ============================================
