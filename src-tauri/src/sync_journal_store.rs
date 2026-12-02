//! Where the sync journal lives on disk: the journal file and, beside it, the
//! file lists it refers to.
//!
//! The journal file holds the operations, acknowledgements and peer records.
//! The two kinds of file list (the last known manifest, and one common base
//! per peer) are as large as the vault, and most journal steps do not read
//! them. Each list is therefore its own file, a "part", named by the SHA-256
//! of its bytes, and the journal file names the parts it uses.
//!
//! The journal file is the one commit point. A part is written, flushed and
//! in place before the journal that names it replaces the old journal, and a
//! part is removed only after a journal that no longer names it is in place.
//! A crash between those steps leaves the old journal with all of its parts.
use super::*;

/// Name prefix of a part; the SHA-256 of its bytes and `.json` follow.
pub const JOURNAL_PART_PREFIX: &str = ".mesa-sync-part-";
const JOURNAL_PART_SUFFIX: &str = ".json";

/// The parts a journal file names, by the SHA-256 (lowercase hex) of their bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartRefs {
    /// The last known manifest; absent when it is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known: Option<String>,
    /// One common base per peer fingerprint.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub peer_bases: HashMap<String, String>,
}

impl PartRefs {
    pub fn is_empty(&self) -> bool {
        self.known.is_none() && self.peer_bases.is_empty()
    }

    fn names(&self, digest: &str) -> bool {
        self.known.as_deref() == Some(digest) || self.peer_bases.values().any(|d| d == digest)
    }

    /// Drops every reference that is not 64 lowercase hex characters. A
    /// reference becomes a file name, so nothing else may reach the disk.
    fn keep_only_digests(&mut self) {
        if self
            .known
            .as_deref()
            .is_some_and(|d| !hex::is_lowercase_hex64(d))
        {
            self.known = None;
        }
        self.peer_bases.retain(|_, d| hex::is_lowercase_hex64(d));
    }
}

/// Which file lists a `SyncJournal` value holds in memory. A list that is not
/// held is empty in memory and keeps its stored part when the journal is saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldParts {
    pub known: bool,
    pub peer_bases: bool,
}

impl HeldParts {
    pub const ALL: Self = Self {
        known: true,
        peer_bases: true,
    };
    /// Operations, acknowledgements and peer records only.
    pub const CORE: Self = Self {
        known: false,
        peer_bases: false,
    };
    pub const KNOWN: Self = Self {
        known: true,
        peer_bases: false,
    };
}

/// A journal built in memory or received from a peer holds what it has.
impl Default for HeldParts {
    fn default() -> Self {
        Self::ALL
    }
}

fn part_path(root: &Path, digest: &str) -> PathBuf {
    root.join(format!(
        "{JOURNAL_PART_PREFIX}{digest}{JOURNAL_PART_SUFFIX}"
    ))
}

/// The part references in a journal file's bytes; none for a file written
/// before parts existed, or when the field is not what Mesa writes.
pub(super) fn stored_part_refs(journal_bytes: &[u8]) -> PartRefs {
    #[derive(Deserialize)]
    struct Stored {
        #[serde(default)]
        parts: PartRefs,
    }
    let mut refs = serde_json::from_slice::<Stored>(journal_bytes)
        .map(|stored| stored.parts)
        .unwrap_or_default();
    refs.keep_only_digests();
    refs
}

/// Serializes as `{}`.
#[derive(Serialize)]
struct EmptyObject {}

/// The journal file: every field of `SyncJournal` in its order, the two file
/// lists empty, then the part references. A version without parts reads this
/// as a journal with empty lists, which is its safe first-sync state: it
/// infers no delete and treats every difference with a peer as a conflict.
#[derive(Serialize)]
struct StoredJournal<'a> {
    version: u32,
    device: &'a str,
    next_sequence: u64,
    operations: &'a [JournalOperation],
    applied: &'a [String],
    acked_by: &'a HashMap<String, Vec<String>>,
    peers_seen: &'a [String],
    known: [JournalEntry; 0],
    peer_bases: EmptyObject,
    peer_bindings: &'a HashMap<String, Vec<String>>,
    retired_peers: &'a [String],
    retired_fingerprints: &'a [String],
    #[serde(skip_serializing_if = "no_parts")]
    parts: &'a PartRefs,
}

fn no_parts(parts: &&PartRefs) -> bool {
    parts.is_empty()
}

/// Bytes of the journal file for `journal` with its lists stored as `refs`.
pub(super) fn stored_journal_bytes(
    journal: &SyncJournal,
    refs: &PartRefs,
) -> std::io::Result<Vec<u8>> {
    serde_json::to_vec(&StoredJournal {
        version: journal.version,
        device: &journal.device,
        next_sequence: journal.next_sequence,
        operations: &journal.operations,
        applied: &journal.applied,
        acked_by: &journal.acked_by,
        peers_seen: &journal.peers_seen,
        known: [],
        peer_bases: EmptyObject {},
        peer_bindings: &journal.peer_bindings,
        retired_peers: &journal.retired_peers,
        retired_fingerprints: &journal.retired_fingerprints,
        parts: refs,
    })
    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Writes `bytes` as the control file `path` in `root`: a new temporary file,
/// flushed, renamed over the target, then the directory entry flushed. The
/// target is never seen half written.
pub(super) fn write_control_file(root: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = root.join(format!(
        "{CONTROL_TEMP_PREFIX}{:x}{CONTROL_TEMP_SUFFIX}",
        now_ms()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    // Journal files are Mesa-owned control state; the rename carries the
    // hidden attribute to the target. An indexer or antivirus may hold the old
    // file for a moment on Windows, so the replace retries those locks.
    platform_fs::hide_control_entry(&tmp);
    if let Err(error) =
        written.and_then(|()| platform_fs::retry_transient_lock(|| std::fs::rename(&tmp, path)))
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    // The rename is durable only once its directory entry is flushed.
    platform_fs::sync_directory(root)
}

/// The file bytes of a part, when the file exists and has that digest.
fn valid_part_bytes(root: &Path, digest: &str) -> std::io::Result<Option<Vec<u8>>> {
    let mut file = match open_file_no_follow(&part_path(root, digest)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((hex::sha256_hex(&bytes) == digest).then_some(bytes))
}

/// Stores `entries` as a part and returns its digest. A part with these exact
/// bytes that is already in place is kept; a damaged one is replaced.
pub(super) fn write_part(root: &Path, entries: &[JournalEntry]) -> std::io::Result<String> {
    #[cfg(windows)]
    let _root_guard = WindowsParentGuard::acquire(&root.join(JOURNAL_FILE), false)?;
    let bytes = serde_json::to_vec(entries)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let digest = hex::sha256_hex(&bytes);
    if valid_part_bytes(root, &digest)?.is_none() {
        write_control_file(root, &part_path(root, &digest), &bytes)?;
    }
    Ok(digest)
}

/// The list stored as part `digest`. `None` when the part is missing, does
/// not have that digest, or is not a file list: the caller then starts from
/// an empty list, the safe first-sync state. A read that fails for another
/// reason (a lock, a permission) is an error, never "empty", because an empty
/// known manifest would discard deletes that are not yet in the journal.
pub(super) fn read_part(root: &Path, digest: &str) -> std::io::Result<Option<Vec<JournalEntry>>> {
    if !hex::is_lowercase_hex64(digest) {
        return Ok(None);
    }
    #[cfg(windows)]
    let _root_guard = WindowsParentGuard::acquire(&root.join(JOURNAL_FILE), false)?;
    Ok(valid_part_bytes(root, digest)?.and_then(|bytes| serde_json::from_slice(&bytes).ok()))
}

/// Removes the parts in `root` that `keep` does not name, and temporary files
/// an interrupted save left (`write_control_file`). Runs only after the
/// journal that names `keep` is in place, under the journal guard every
/// writer holds, so no temporary file is in use. A file that cannot be
/// removed stays until a later run; it is never read without a reference.
pub(super) fn remove_unused_control_files(root: &Path, keep: &PartRefs) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let unused_part = name
            .strip_prefix(JOURNAL_PART_PREFIX)
            .and_then(|rest| rest.strip_suffix(JOURNAL_PART_SUFFIX))
            .is_some_and(|digest| hex::is_lowercase_hex64(digest) && !keep.names(digest));
        if unused_part || is_control_temp_name(name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

const CONTROL_TEMP_PREFIX: &str = ".mesa-sync-journal-";
const CONTROL_TEMP_SUFFIX: &str = ".tmp";

/// A name `write_control_file` gives its temporary file.
fn is_control_temp_name(name: &str) -> bool {
    name.strip_prefix(CONTROL_TEMP_PREFIX)
        .and_then(|rest| rest.strip_suffix(CONTROL_TEMP_SUFFIX))
        .is_some_and(|stamp| !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_hexdigit()))
}
