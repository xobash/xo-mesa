//! Durable operation journal, peer acknowledgements and conflict-preserving reconciliation.
use super::*;

/// Hidden, vault-local state for delete/rename replication.  It is deliberately
/// outside the normal manifest: syncing the journal as an ordinary vault file
/// would make it visible to users and let one device overwrite another's log.
pub const JOURNAL_FILE: &str = ".mesa-sync-journal.json";
pub const JOURNAL_VERSION: u32 = 2;
pub const SYNC_PROTOCOL_VERSION: u32 = 3;
/// Bounded control traffic. The local manifest baseline never travels on wire.
pub const MAX_JOURNAL_WIRE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct JournalEntry {
    pub rel: String,
    pub size: u64,
    pub hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct JournalOperation {
    pub id: String,
    pub device: String,
    pub sequence: u64,
    pub at_ms: u64,
    #[serde(rename = "kind")]
    pub kind: JournalOperationKind,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    pub size: u64,
    pub hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum JournalOperationKind {
    Delete,
    Rename,
    Restore,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncJournal {
    pub version: u32,
    pub device: String,
    pub next_sequence: u64,
    pub operations: Vec<JournalOperation>,
    #[serde(default)]
    pub applied: Vec<String>,
    /// Per-peer acknowledgement gossip.  `applied` is this device's direct ack;
    /// `acked_by[peer]` records IDs another known device has already applied,
    /// learned from that peer's own journal and from transitive gossip.  This is
    /// what lets compaction stay safe for an offline third device.
    #[serde(default)]
    pub acked_by: HashMap<String, Vec<String>>,
    /// Devices this vault has exchanged journals with.  Operations are compacted
    /// only after every known participant except the operation origin has acked.
    #[serde(default)]
    pub peers_seen: Vec<String>,
    /// The last known vault manifest lets the next sync reconstruct an action
    /// after a crash or an edit made outside Mesa.
    pub known: Vec<JournalEntry>,
    /// Last content known to be identical on this device and each peer. A
    /// shared-key holder may submit it under any bound, self-reported
    /// fingerprint; it is intersected with current local bytes. The shared key
    /// is fully trusted, so this is bookkeeping, not per-device authentication.
    #[serde(default)]
    pub peer_bases: HashMap<String, Vec<JournalEntry>>,
    #[serde(default, deserialize_with = "deserialize_peer_bindings")]
    pub peer_bindings: HashMap<String, Vec<String>>,
    #[serde(default)]
    pub retired_peers: Vec<String>,
    #[serde(default)]
    pub retired_fingerprints: Vec<String>,
    /// The stored parts that hold `known` and `peer_bases`
    /// (`sync_journal_store.rs`). Local state, set only when the journal file
    /// is read: it is never serialized with the journal, so a journal from a
    /// peer cannot carry one.
    #[serde(skip)]
    pub(super) parts: PartRefs,
    /// Which of the two file lists this value holds. A list that is not held
    /// is empty here and keeps its stored part on save.
    #[serde(skip)]
    pub(super) held: HeldParts,
}

/// Equal content: every stored field and the part references. `held` is not
/// content; it says how much of the stored journal a value loaded, and a list
/// that is not held compares as the empty list it is in memory.
impl PartialEq for SyncJournal {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version
            && self.device == other.device
            && self.next_sequence == other.next_sequence
            && self.operations == other.operations
            && self.applied == other.applied
            && self.acked_by == other.acked_by
            && self.peers_seen == other.peers_seen
            && self.known == other.known
            && self.peer_bases == other.peer_bases
            && self.peer_bindings == other.peer_bindings
            && self.retired_peers == other.retired_peers
            && self.retired_fingerprints == other.retired_fingerprints
            && self.parts == other.parts
    }
}

impl Eq for SyncJournal {}

pub(super) fn deserialize_peer_bindings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<String, Vec<String>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Binding {
        One(String),
        Many(Vec<String>),
    }
    let bindings = HashMap::<String, Binding>::deserialize(deserializer)?;
    Ok(bindings
        .into_iter()
        .map(|(fingerprint, binding)| {
            let devices = match binding {
                Binding::One(device) => vec![device],
                Binding::Many(devices) => devices,
            };
            (fingerprint, devices)
        })
        .collect())
}

impl SyncJournal {
    pub(super) fn empty(device: String) -> Self {
        Self {
            version: JOURNAL_VERSION,
            device,
            next_sequence: 1,
            operations: Vec::new(),
            applied: Vec::new(),
            acked_by: HashMap::new(),
            peers_seen: Vec::new(),
            known: Vec::new(),
            peer_bases: HashMap::new(),
            peer_bindings: HashMap::new(),
            retired_peers: Vec::new(),
            retired_fingerprints: Vec::new(),
            parts: PartRefs::default(),
            held: HeldParts::ALL,
        }
    }
}

pub(super) fn journal_path(root: &Path) -> PathBuf {
    root.join(JOURNAL_FILE)
}

/// A new journal's operation-origin identifier: 128 OS-random bits. It is
/// never an authentication credential; an existing journal keeps its stored ID.
pub(super) fn journal_device() -> std::io::Result<String> {
    super::hex::random_hex::<16>()
        .ok_or_else(|| std::io::Error::other("could not generate a sync journal identity"))
}

pub(super) fn journal_mutex() -> &'static Mutex<()> {
    static JOURNAL_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();
    JOURNAL_MUTEX.get_or_init(|| Mutex::new(()))
}

pub(crate) fn journal_guard() -> std::io::Result<MutexGuard<'static, ()>> {
    journal_mutex()
        .lock()
        .map_err(|_| std::io::Error::other("sync journal coordinator poisoned"))
}

/// Load for a read-modify-save step with the file lists in `want`. The second
/// value is the journal as the file holds it, or `None` when the file is
/// missing or the load repaired it, so `save_journal_if_changed` can skip a
/// save that would change nothing.
///
/// The value may hold more than `want` (a journal file from before parts
/// existed carries both lists itself): read `held`, not `want`, to know.
pub(super) fn load_journal_for_update(
    root: &Path,
    want: HeldParts,
) -> std::io::Result<(SyncJournal, Option<SyncJournal>)> {
    let (journal, stored) = load_journal_with_state(root, want)?;
    let on_disk = stored.then(|| journal.clone());
    Ok((journal, on_disk))
}

/// Fills the file lists of a journal just parsed from `body`. Lists inside
/// the journal file itself (a file from before parts existed) are taken as
/// they are, all held, and move to parts at the next save. Otherwise each
/// list in `want` comes from its part; a missing or damaged part is an empty
/// list (`read_part`).
fn resolve_file_lists(
    root: &Path,
    body: &[u8],
    journal: &mut SyncJournal,
    want: HeldParts,
) -> std::io::Result<()> {
    journal.parts = stored_part_refs(body);
    if !journal.known.is_empty() || !journal.peer_bases.is_empty() {
        journal.held = HeldParts::ALL;
        if journal.known.is_empty() {
            if let Some(digest) = journal.parts.known.clone() {
                journal.known = read_part(root, &digest)?.unwrap_or_default();
            }
        }
        for (fingerprint, digest) in journal.parts.peer_bases.clone() {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                journal.peer_bases.entry(fingerprint)
            {
                slot.insert(read_part(root, &digest)?.unwrap_or_default());
            }
        }
        return Ok(());
    }
    journal.held = want;
    if want.known {
        if let Some(digest) = journal.parts.known.clone() {
            journal.known = read_part(root, &digest)?.unwrap_or_default();
        }
    }
    if want.peer_bases {
        for (fingerprint, digest) in journal.parts.peer_bases.clone() {
            let base = read_part(root, &digest)?.unwrap_or_default();
            journal.peer_bases.insert(fingerprint, base);
        }
    }
    Ok(())
}

/// The flag is true only when the returned value is exactly what the file
/// holds.
pub(super) fn load_journal_with_state(
    root: &Path,
    want: HeldParts,
) -> std::io::Result<(SyncJournal, bool)> {
    #[cfg(windows)]
    let _root_guard = WindowsParentGuard::acquire(&root.join(JOURNAL_FILE), false)?;
    let path = journal_path(root);
    let body = match open_file_no_follow(&path) {
        Ok(mut file) => {
            let mut body = Vec::new();
            file.read_to_end(&mut body)?;
            body
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((SyncJournal::empty(journal_device()?), false));
        }
        Err(error) => return Err(error),
    };
    let mut journal: SyncJournal = serde_json::from_slice(&body).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid Mesa sync journal: {error}"),
        )
    })?;
    resolve_file_lists(root, &body, &mut journal, want)?;
    let dropped = drop_unexchangeable_records(&mut journal);
    let mut stored = true;
    if journal.version == 1 {
        migrate_legacy_journal(root, &mut journal)?;
        save_journal_unlocked(root, &journal)?;
        stored = false;
    } else if dropped {
        validate_journal(&journal, "Mesa sync journal")?;
        save_journal_unlocked(root, &journal)?;
        stored = false;
    }
    validate_journal(&journal, "Mesa sync journal")?;
    Ok((journal, stored))
}

/// Older walks could record names peers refuse (`draft~1.md`,
/// `Node_Modules/`). No current peer accepts an operation on such a path, so
/// it can never be delivered; keeping it would make every load fail.
fn drop_unexchangeable_records(journal: &mut SyncJournal) -> bool {
    let before = (journal.operations.len(), journal.known.len());
    journal
        .operations
        .retain(|op| is_peer_rel(&op.from) && op.to.as_deref().is_none_or(is_peer_rel));
    journal.known.retain(|entry| is_peer_rel(&entry.rel));
    before != (journal.operations.len(), journal.known.len())
}

// Only local version-one records need this compatibility digest. It never
// accepts peer content or guards a version-two filesystem operation.
pub(super) fn legacy_fingerprint(path: &Path) -> std::io::Result<(u64, String, String)> {
    let mut file = open_file_no_follow(path)?;
    let mut weak = 0xcbf2_9ce4_8422_2325u64;
    let mut strong = ContentHasher::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        strong.update(&buffer[..n]);
        for byte in &buffer[..n] {
            weak ^= *byte as u64;
            weak = weak.wrapping_mul(0x0000_0100_0000_01b3);
        }
        size += n as u64;
    }
    Ok((size, format!("{weak:016x}"), strong.hex()))
}
pub(super) fn migrated_hash(
    root: &Path,
    rels: &[&str],
    size: u64,
    hash: &str,
) -> std::io::Result<String> {
    for rel in rels {
        let Some(path) = safe_join_confined(root, rel) else {
            continue;
        };
        let mut candidates = vec![path.clone()];
        if let Some(parent) = path.parent() {
            if let Ok(items) = std::fs::read_dir(parent.join(".mesa-trash")) {
                candidates.extend(items.filter_map(Result::ok).map(|e| e.path()));
            }
        }
        for candidate in candidates {
            if std::fs::symlink_metadata(&candidate)
                .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            {
                if let Ok((length, old, new)) = legacy_fingerprint(&candidate) {
                    if length == size && old.eq_ignore_ascii_case(hash) {
                        return Ok(new);
                    }
                }
            }
        }
    }
    Err(invalid_data("Sync journal upgrade needs original bytes that are no longer available. The old journal is retained; restore its recovery files before retrying."))
}
pub(super) fn migrate_legacy_journal(
    root: &Path,
    journal: &mut SyncJournal,
) -> std::io::Result<()> {
    // Upgrade every destructive guard before changing the durable record.
    // An unavailable original fails closed instead of weakening its guard.
    for op in &mut journal.operations {
        let mut rels = vec![op.from.as_str()];
        if let Some(to) = &op.to {
            rels.push(to);
        }
        op.hash = migrated_hash(root, &rels, op.size, &op.hash)?;
    }
    let old_known = std::mem::take(&mut journal.known);
    let mut index = OperationIndex::new(&journal.operations);
    for entry in old_known {
        let path = safe_join_confined(root, &entry.rel)
            .ok_or_else(|| invalid_data("unsafe old journal path"))?;
        if !path.exists() {
            if !journal.operations.iter().any(|op| op.from == entry.rel) {
                let hash = migrated_hash(root, &[&entry.rel], entry.size, &entry.hash)?;
                append_operation(
                    journal,
                    &mut index,
                    JournalOperationKind::Delete,
                    entry.rel,
                    None,
                    entry.size,
                    hash,
                );
            }
            continue;
        }
        let (size, hash) = hash_file_streaming(&path)?;
        journal.known.push(JournalEntry {
            rel: entry.rel,
            size,
            hash,
        });
    }
    // Old common versions cannot authorize strong-hash replacement; establish
    // them again through a complete new exchange (divergence keeps both files).
    journal.peer_bases.clear();
    journal.version = JOURNAL_VERSION;
    validate_journal(journal, "upgraded Mesa sync journal")
}

/// Reject malformed peer state before it participates in planning.  A journal
/// is destructive intent, so accepting a syntactically valid but inconsistent
/// operation is not a compatibility fallback.
pub fn validate_journal(journal: &SyncJournal, label: &str) -> std::io::Result<()> {
    if journal.version != JOURNAL_VERSION || !is_valid_device(&journal.device) {
        return Err(invalid_data(format!("unsupported {label}")));
    }
    // Counts bound memory and merge time before any list is trusted.
    if journal.operations.len() > MAX_JOURNAL_OPERATIONS
        || journal.peers_seen.len() > MAX_JOURNAL_PEERS
        || journal.acked_by.len() > MAX_JOURNAL_PEERS
        || journal.applied.len() > MAX_JOURNAL_ACK_IDS
        || journal
            .acked_by
            .values()
            .any(|ids| ids.len() > MAX_JOURNAL_ACK_IDS)
        || !journal.peers_seen.iter().all(|peer| is_valid_device(peer))
        || !journal.acked_by.keys().all(|peer| is_valid_device(peer))
    {
        return Err(invalid_data(format!("{label} exceeds the journal limits")));
    }
    let mut devices = HashSet::new();
    let mut ids = HashSet::new();
    for op in &journal.operations {
        if !is_valid_device(&op.device)
            || op.sequence == 0
            || op.id != format!("{}:{}", op.device, op.sequence)
            || !ids.insert(op.id.clone())
            || !is_peer_rel(&op.from)
            || super::hex::normalize_hex64(&op.hash).is_none()
        {
            return Err(invalid_data(format!("invalid {label} operation")));
        }
        devices.insert(op.device.as_str());
        if devices.len() > MAX_JOURNAL_PEERS {
            return Err(invalid_data(format!("{label} exceeds the journal limits")));
        }
        match op.kind {
            JournalOperationKind::Delete | JournalOperationKind::Restore if op.to.is_some() => {
                return Err(invalid_data(format!(
                    "invalid {label} operation destination"
                )));
            }
            JournalOperationKind::Rename => {
                let Some(to) = op.to.as_deref() else {
                    return Err(invalid_data(format!("invalid {label} rename destination")));
                };
                if !is_peer_rel(to) || to == op.from {
                    return Err(invalid_data(format!("invalid {label} rename destination")));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Validate a journal received from a peer. Records for Windows shell files,
/// which older versions still synced, are dropped first: they never apply here,
/// and refusing them would stop every exchange with that peer.
pub fn accept_peer_journal(journal: &mut SyncJournal, label: &str) -> std::io::Result<()> {
    journal.operations.retain(|op| {
        !is_retired_shell_rel(&op.from)
            && op.to.as_deref().is_none_or(|to| !is_retired_shell_rel(to))
    });
    journal
        .known
        .retain(|entry| !is_retired_shell_rel(&entry.rel));
    validate_journal(journal, label)
}

/// The journal for sending to a peer: operations, acknowledgements and peer
/// records. The file lists never travel, so their parts are not read.
pub fn load_journal_for_wire(root: &Path) -> std::io::Result<SyncJournal> {
    let _guard = journal_guard()?;
    load_journal_with_state(root, HeldParts::CORE).map(|(journal, _)| journal)
}

/// The common base stored for one peer; only that peer's part is read.
pub fn peer_baseline(root: &Path, fingerprint: &str) -> std::io::Result<Vec<JournalEntry>> {
    let _guard = journal_guard()?;
    let (mut journal, _) = load_journal_with_state(root, HeldParts::CORE)?;
    if journal.held.peer_bases {
        return Ok(journal.peer_bases.remove(fingerprint).unwrap_or_default());
    }
    match journal.parts.peer_bases.get(fingerprint) {
        Some(digest) => Ok(read_part(root, digest)?.unwrap_or_default()),
        None => Ok(Vec::new()),
    }
}

pub fn save_peer_baseline(
    root: &Path,
    fingerprint: &str,
    common: Vec<JournalEntry>,
) -> std::io::Result<()> {
    store_peer_baseline(root, fingerprint, common, false)
}

/// Incoming `/sync/base`: the fingerprint is self-reported, so only a peer
/// that already exchanged a journal under it, and is not retired, may store a
/// baseline.
pub fn save_bound_peer_baseline(
    root: &Path,
    fingerprint: &str,
    common: Vec<JournalEntry>,
) -> std::io::Result<()> {
    store_peer_baseline(root, fingerprint, common, true)
}

fn store_peer_baseline(
    root: &Path,
    fingerprint: &str,
    common: Vec<JournalEntry>,
    require_binding: bool,
) -> std::io::Result<()> {
    let _guard = journal_guard()?;
    let (mut journal, on_disk) = load_journal_for_update(root, HeldParts::CORE)?;
    if require_binding
        && (!journal.peer_bindings.contains_key(fingerprint)
            || journal
                .retired_fingerprints
                .iter()
                .any(|peer| peer == fingerprint))
    {
        return Err(invalid_data("sync base requires a journal exchange first"));
    }
    let (stored, count) = if journal.held.peer_bases {
        (
            journal.peer_bases.contains_key(fingerprint),
            journal.peer_bases.len(),
        )
    } else {
        (
            journal.parts.peer_bases.contains_key(fingerprint),
            journal.parts.peer_bases.len(),
        )
    };
    if !stored && count >= MAX_JOURNAL_PEERS {
        return Err(invalid_data("too many peer sync bases"));
    }
    if journal.held.peer_bases {
        journal.peer_bases.insert(fingerprint.to_string(), common);
    } else {
        // Only this peer's part changes: it is in place before the journal
        // that names it is saved, and the other bases are not read.
        let digest = write_part(root, &common)?;
        journal
            .parts
            .peer_bases
            .insert(fingerprint.to_string(), digest);
    }
    save_journal_if_changed(root, journal, on_disk.as_ref())?;
    Ok(())
}

/// A `SyncJournal` as a peer receives it: the exchanged fields borrowed, the
/// local-only ones empty. Field names and order match `SyncJournal`, so the
/// bytes equal a journal serialized with those fields cleared, and the local
/// manifest copies are never cloned to be thrown away.
#[derive(Serialize)]
struct WireJournal<'a> {
    version: u32,
    device: &'a str,
    next_sequence: u64,
    operations: &'a [JournalOperation],
    applied: &'a [String],
    acked_by: &'a HashMap<String, Vec<String>>,
    peers_seen: &'a [String],
    known: [JournalEntry; 0],
    peer_bases: EmptyObject,
    peer_bindings: EmptyObject,
    retired_peers: [String; 0],
    retired_fingerprints: [String; 0],
}

/// Serializes as `{}`.
#[derive(Serialize)]
struct EmptyObject {}

impl<'a> WireJournal<'a> {
    fn of(journal: &'a SyncJournal) -> Self {
        Self {
            version: journal.version,
            device: &journal.device,
            next_sequence: journal.next_sequence,
            operations: &journal.operations,
            applied: &journal.applied,
            acked_by: &journal.acked_by,
            peers_seen: &journal.peers_seen,
            known: [],
            peer_bases: EmptyObject {},
            peer_bindings: EmptyObject {},
            retired_peers: [],
            retired_fingerprints: [],
        }
    }
}

const WIRE_LIMIT_MESSAGE: &str = "Journal operation backlog exceeds the 32 MiB exchange limit";

/// The baseline is local crash-reconstruction state, not peer intent. Omitting
/// it keeps a 12,000-file idle journal small without weakening reconciliation.
pub fn journal_wire_bytes(journal: &SyncJournal) -> std::io::Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&WireJournal::of(journal))
        .map_err(|error| invalid_data(error.to_string()))?;
    if bytes.len() > MAX_JOURNAL_WIRE_BYTES {
        return Err(invalid_data(WIRE_LIMIT_MESSAGE));
    }
    Ok(bytes)
}

/// Counts written bytes and keeps none.
struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A journal every later load and exchange accepts: the limits
/// `validate_journal` checks and the exchange size limit. Checked before
/// any save, so a stored journal always loads.
pub(super) fn check_storable(journal: &SyncJournal) -> std::io::Result<()> {
    validate_journal(journal, "Mesa sync journal")?;
    let mut count = ByteCount(0);
    serde_json::to_writer(&mut count, &WireJournal::of(journal))
        .map_err(|error| invalid_data(error.to_string()))?;
    if count.0 > MAX_JOURNAL_WIRE_BYTES {
        return Err(invalid_data(WIRE_LIMIT_MESSAGE));
    }
    Ok(())
}

pub fn bind_journal_peer(
    root: &Path,
    fingerprint: &str,
    device: &str,
    reactivate: bool,
) -> std::io::Result<()> {
    let _guard = journal_guard()?;
    let (mut journal, on_disk) = load_journal_for_update(root, HeldParts::CORE)?;
    bind_peer_in(&mut journal, fingerprint, device, reactivate);
    save_journal_if_changed(root, journal, on_disk.as_ref())?;
    Ok(())
}

/// Record that `device` exchanged a journal under TLS identity `fingerprint`.
fn bind_peer_in(journal: &mut SyncJournal, fingerprint: &str, device: &str, reactivate: bool) {
    push_unique(
        journal
            .peer_bindings
            .entry(fingerprint.to_string())
            .or_default(),
        device,
    );
    if reactivate {
        journal
            .retired_fingerprints
            .retain(|peer| peer != fingerprint);
    }
    if journal
        .retired_fingerprints
        .iter()
        .any(|peer| peer == fingerprint)
    {
        push_unique(&mut journal.retired_peers, device);
    } else {
        journal.retired_peers.retain(|peer| peer != device);
        note_peer_seen(journal, device);
    }
}

pub fn retire_journal_peers(root: &Path, fingerprints: &[String]) -> std::io::Result<()> {
    if fingerprints.is_empty() {
        return Ok(());
    }
    let _guard = journal_guard()?;
    let (mut journal, _) = load_journal_with_state(root, HeldParts::CORE)?;
    // Old journals did not associate their random participant IDs with a TLS
    // identity. Never guess which offline participant a settings row represents.
    let has_unbound_participants = journal.peers_seen.iter().any(|device| {
        device != &journal.device
            && !journal.retired_peers.contains(device)
            && !journal
                .peer_bindings
                .values()
                .any(|devices| devices.contains(device))
    });
    if has_unbound_participants
        && fingerprints
            .iter()
            .any(|fingerprint| !journal.peer_bindings.contains_key(fingerprint))
    {
        return Err(invalid_data("This vault has older journal participants that are not yet linked to saved devices. Sync with the device once before removing it; its acknowledgement requirement has been preserved."));
    }
    for fingerprint in fingerprints {
        push_unique(&mut journal.retired_fingerprints, fingerprint);
        // A retired peer's common base is never used again; the save then
        // removes its part.
        journal.parts.peer_bases.remove(fingerprint);
        journal.peer_bases.remove(fingerprint);
        if let Some(devices) = journal.peer_bindings.get(fingerprint).cloned() {
            for device in devices {
                push_unique(&mut journal.retired_peers, device.clone());
                journal.peers_seen.retain(|peer| peer != &device);
                journal.acked_by.remove(&device);
            }
        }
    }
    save_journal_if_changed(root, journal, None)?;
    Ok(())
}

const MAX_APPLIED_IDS: usize = 8192;
const MAX_ACKED_IDS_PER_PEER: usize = 8192;
/// Upper bounds for a stored or received journal. Retained acknowledgement
/// lists hold the recent IDs plus every live operation ID.
pub(super) const MAX_JOURNAL_OPERATIONS: usize = 131_072;
pub(super) const MAX_JOURNAL_PEERS: usize = 256;
pub(super) const MAX_JOURNAL_ACK_IDS: usize = MAX_ACKED_IDS_PER_PEER + MAX_JOURNAL_OPERATIONS;
const MAX_DEVICE_ID_BYTES: usize = 128;

fn is_valid_device(device: &str) -> bool {
    !device.is_empty() && device.len() <= MAX_DEVICE_ID_BYTES
}

pub(super) fn push_unique(list: &mut Vec<String>, value: impl Into<String>) {
    let value = value.into();
    if !value.is_empty() && !list.iter().any(|item| item == &value) {
        list.push(value);
    }
}

pub(super) fn dedupe_ordered(list: &mut Vec<String>) {
    let mut seen = HashSet::new();
    list.retain(|value| !value.is_empty() && seen.insert(value.clone()));
}

pub(super) fn retain_recent_or_live(
    list: &mut Vec<String>,
    live_ids: &HashSet<String>,
    max: usize,
) {
    dedupe_ordered(list);
    if list.len() <= max {
        return;
    }
    let mut to_drop = list.len().saturating_sub(max);
    list.retain(|id| {
        if live_ids.contains(id) || to_drop == 0 {
            true
        } else {
            to_drop -= 1;
            false
        }
    });
}

pub(super) fn sort_journal_operations(journal: &mut SyncJournal) {
    // IDs are human-readable (`device:sequence`), but their string spelling
    // is not an ordering contract: `:10` sorts before `:2`.  Preserve each
    // device's numeric causal order, then use the stable ID only as a total
    // ordering tie-breaker for malformed duplicate sequence values.
    journal.operations.sort_by(|a, b| {
        a.device
            .cmp(&b.device)
            .then_with(|| a.sequence.cmp(&b.sequence))
            .then_with(|| a.id.cmp(&b.id))
    });
}

pub(super) fn note_peer_seen(journal: &mut SyncJournal, device: &str) {
    if !device.is_empty()
        && device != journal.device
        && !journal.retired_peers.iter().any(|peer| peer == device)
    {
        push_unique(&mut journal.peers_seen, device.to_string());
    }
}

pub(super) fn merge_remote_into(
    local: &mut SyncJournal,
    remote: &SyncJournal,
) -> std::io::Result<()> {
    validate_journal(remote, "peer sync journal")?;

    // Only the exchanging peer and devices that carry an actual operation may
    // become participants. A gossiped name with no operation could never ack,
    // so admitting it would stop compaction for good.
    let mut admissible: HashSet<String> = local.peers_seen.iter().cloned().collect();
    admissible.insert(remote.device.clone());
    admissible.extend(local.operations.iter().map(|op| op.device.clone()));
    admissible.extend(remote.operations.iter().map(|op| op.device.clone()));

    note_peer_seen(local, &remote.device);
    for peer in &remote.peers_seen {
        if admissible.contains(peer) {
            note_peer_seen(local, peer);
        }
    }
    let mut known_ids: HashSet<String> = local.operations.iter().map(|op| op.id.clone()).collect();
    for op in &remote.operations {
        note_peer_seen(local, &op.device);
        if known_ids.insert(op.id.clone()) {
            local.operations.push(op.clone());
        }
    }

    if remote.device != local.device {
        let mut remote_applied = remote.applied.clone();
        if let Some(gossiped) = remote.acked_by.get(&remote.device) {
            remote_applied.extend(gossiped.iter().cloned());
        }
        extend_unique(
            local.acked_by.entry(remote.device.clone()).or_default(),
            remote_applied,
        );
    }
    for (peer, ids) in &remote.acked_by {
        if peer.is_empty() || peer == &local.device || !admissible.contains(peer) {
            continue;
        }
        note_peer_seen(local, peer);
        if local.peers_seen.contains(peer) {
            extend_unique(
                local.acked_by.entry(peer.clone()).or_default(),
                ids.iter().cloned(),
            );
        }
    }
    if local.peers_seen.len() > MAX_JOURNAL_PEERS {
        return Err(invalid_data("Sync journal has too many participants"));
    }
    Ok(())
}

/// Appends values not yet present, in order, with one hash set per call.
pub(super) fn extend_unique(list: &mut Vec<String>, values: impl IntoIterator<Item = String>) {
    let mut seen: HashSet<String> = list.iter().cloned().collect();
    for value in values {
        if !value.is_empty() && seen.insert(value.clone()) {
            list.push(value);
        }
    }
}

pub(super) fn operation_acked_by(
    participant: &str,
    local_device: &str,
    local_applied: &HashSet<String>,
    acked_by: &HashMap<String, HashSet<String>>,
    op: &JournalOperation,
) -> bool {
    if participant == op.device {
        return true;
    }
    if participant == local_device {
        return op.device == local_device || local_applied.contains(&op.id);
    }
    acked_by
        .get(participant)
        .is_some_and(|ids| ids.contains(&op.id))
}

pub(super) fn compact_journal(journal: &mut SyncJournal) {
    sort_journal_operations(journal);
    dedupe_ordered(&mut journal.applied);
    dedupe_ordered(&mut journal.peers_seen);
    let local_device = journal.device.clone();
    journal.peers_seen.retain(|peer| {
        !peer.is_empty() && peer != &local_device && !journal.retired_peers.contains(peer)
    });
    for peer in journal.acked_by.keys().cloned().collect::<Vec<_>>() {
        if peer.is_empty() || peer == local_device || journal.retired_peers.contains(&peer) {
            journal.acked_by.remove(&peer);
        } else {
            push_unique(&mut journal.peers_seen, peer);
        }
    }
    journal.peers_seen.sort();

    let mut participants = journal.peers_seen.clone();
    push_unique(&mut participants, local_device.clone());
    if participants.len() > 1 {
        let local_applied: HashSet<String> = journal.applied.iter().cloned().collect();
        let acked_by: HashMap<String, HashSet<String>> = journal
            .acked_by
            .iter()
            .map(|(peer, ids)| (peer.clone(), ids.iter().cloned().collect()))
            .collect();
        journal.operations.retain(|op| {
            !participants.iter().all(|participant| {
                operation_acked_by(participant, &local_device, &local_applied, &acked_by, op)
            })
        });
    }
    sort_journal_operations(journal);

    let live_ids: HashSet<String> = journal.operations.iter().map(|op| op.id.clone()).collect();
    retain_recent_or_live(&mut journal.applied, &live_ids, MAX_APPLIED_IDS);
    journal.acked_by.retain(|peer, ids| {
        retain_recent_or_live(ids, &live_ids, MAX_ACKED_IDS_PER_PEER);
        !peer.is_empty() && peer != &local_device
    });
}

pub(super) fn save_journal_unlocked(
    root: &Path,
    journal: &SyncJournal,
) -> std::io::Result<SyncJournal> {
    save_journal_if_changed(root, journal.clone(), None)
}

/// The digest of the part that holds `entries`. `prior` is the same list as
/// the journal file held it and its stored digest: when the list is unchanged
/// its part is already in place and nothing is written.
fn part_for(
    root: &Path,
    entries: &[JournalEntry],
    prior: Option<(&[JournalEntry], &String)>,
) -> std::io::Result<String> {
    match prior {
        Some((old, digest)) if old == entries => Ok(digest.clone()),
        _ => write_part(root, entries),
    }
}

/// Stores the file lists `saved` holds as parts and returns the references
/// for its journal file. A list that is not held keeps its reference.
fn store_held_parts(
    root: &Path,
    saved: &SyncJournal,
    on_disk: Option<&SyncJournal>,
) -> std::io::Result<PartRefs> {
    let mut refs = saved.parts.clone();
    if saved.held.known {
        let prior = on_disk
            .filter(|disk| disk.held.known)
            .and_then(|disk| Some((disk.known.as_slice(), disk.parts.known.as_ref()?)));
        refs.known = if saved.known.is_empty() {
            None
        } else {
            Some(part_for(root, &saved.known, prior)?)
        };
    }
    if saved.held.peer_bases {
        let mut bases = HashMap::with_capacity(saved.peer_bases.len());
        for (fingerprint, entries) in &saved.peer_bases {
            let prior = on_disk
                .filter(|disk| disk.held.peer_bases)
                .and_then(|disk| {
                    Some((
                        disk.peer_bases.get(fingerprint)?.as_slice(),
                        disk.parts.peer_bases.get(fingerprint)?,
                    ))
                });
            bases.insert(fingerprint.clone(), part_for(root, entries, prior)?);
        }
        refs.peer_bases = bases;
    }
    Ok(refs)
}

/// Save the compacted journal unless it equals `on_disk` (from
/// `load_journal_for_update`). A sync run with no changes then rewrites and
/// flushes nothing. Returns the compacted journal in both cases. It takes the
/// journal by value: a read-modify-save step is done with it, and a copy
/// would hold a second full manifest.
///
/// Order: changed file lists are stored as parts first, then the journal
/// file that names them replaces the old one, then parts nothing names are
/// removed. The journal file is the commit point (`sync_journal_store.rs`).
pub(super) fn save_journal_if_changed(
    root: &Path,
    mut saved: SyncJournal,
    on_disk: Option<&SyncJournal>,
) -> std::io::Result<SyncJournal> {
    compact_journal(&mut saved);
    if on_disk == Some(&saved) {
        return Ok(saved);
    }
    check_storable(&saved).map_err(|error| {
        invalid_data(format!(
            "The sync journal was not saved and stays as it was: {error}"
        ))
    })?;
    #[cfg(windows)]
    let _root_guard = WindowsParentGuard::acquire(&root.join(JOURNAL_FILE), false)?;
    let refs = store_held_parts(root, &saved, on_disk)?;
    let bytes = stored_journal_bytes(&saved, &refs)?;
    write_control_file(root, &journal_path(root), &bytes)?;
    // Every written save sweeps: an interrupted save can leave a temporary
    // even when no file list changes.
    remove_unused_control_files(root, &refs);
    saved.parts = refs;
    Ok(saved)
}

/// Exact-duplicate lookup for `append_operation`. Indices are bucketed by a
/// hash of the compared fields (hash text ASCII-folded, as it is compared) and
/// confirmed with the full comparison, so a reconcile of N changes over M
/// operations costs O(N + M) instead of O(N x M).
pub(super) struct OperationIndex(HashMap<u64, Vec<usize>>);

impl OperationIndex {
    pub(super) fn new(operations: &[JournalOperation]) -> Self {
        let mut index = Self(HashMap::with_capacity(operations.len()));
        for (at, op) in operations.iter().enumerate() {
            let key = operation_key(&op.kind, &op.from, op.to.as_deref(), op.size, &op.hash);
            index.0.entry(key).or_default().push(at);
        }
        index
    }
}

fn operation_key(
    kind: &JournalOperationKind,
    from: &str,
    to: Option<&str>,
    size: u64,
    hash: &str,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    kind.hash(&mut hasher);
    from.hash(&mut hasher);
    to.hash(&mut hasher);
    size.hash(&mut hasher);
    for byte in hash.bytes() {
        byte.to_ascii_lowercase().hash(&mut hasher);
    }
    hasher.finish()
}

/// `index` must cover exactly `journal.operations`; appends keep it current.
pub(super) fn append_operation(
    journal: &mut SyncJournal,
    index: &mut OperationIndex,
    kind: JournalOperationKind,
    from: String,
    to: Option<String>,
    size: u64,
    hash: String,
) {
    let key = operation_key(&kind, &from, to.as_deref(), size, &hash);
    let operations = &journal.operations;
    if index.0.get(&key).is_some_and(|bucket| {
        bucket.iter().any(|&at| {
            let op = &operations[at];
            op.kind == kind
                && op.from == from
                && op.to == to
                && op.size == size
                && op.hash.eq_ignore_ascii_case(&hash)
        })
    }) {
        return;
    }
    let sequence = journal.next_sequence;
    journal.next_sequence = journal.next_sequence.saturating_add(1);
    let device = journal.device.clone();
    index
        .0
        .entry(key)
        .or_default()
        .push(journal.operations.len());
    journal.operations.push(JournalOperation {
        id: format!("{device}:{sequence}"),
        device,
        sequence,
        at_ms: now_ms(),
        kind,
        from,
        to,
        size,
        hash,
    });
}

/// True when a reconcile of `manifest` can change nothing: the known list is
/// exactly the manifest's peer-visible entries in order, so no file appeared,
/// vanished or changed, and this device has no delete in the journal that a
/// reappeared file could turn into a restore. The usual sync of a quiet vault
/// then skips the lookup tables over every file.
fn manifest_is_known(journal: &SyncJournal, manifest: &[ManifestEntry]) -> bool {
    let mut known = journal.known.iter().peekable();
    for entry in manifest {
        let same = known.peek().is_some_and(|old| {
            old.rel == entry.rel && old.size == entry.size && old.hash == entry.hash
        });
        if same {
            known.next();
        } else if is_peer_rel(&entry.rel) {
            // A peer-visible file that is not the next known entry.
            return false;
        }
        // Otherwise the walk listed a name peers refuse; it is never known.
    }
    known.next().is_none()
        && !journal
            .operations
            .iter()
            .any(|op| op.device == journal.device && op.kind == JournalOperationKind::Delete)
}

/// A reconciled journal and, when the pass could not record its deletes and
/// renames, a warning for the sync log.
pub struct Reconciled {
    pub journal: SyncJournal,
    pub warning: Option<String>,
}

/// [`reconcile_journal_noting`] without its warning, for tests.
#[cfg(test)]
pub fn reconcile_journal(root: &Path, manifest: &[ManifestEntry]) -> std::io::Result<SyncJournal> {
    reconcile_journal_noting(root, manifest).map(|reconciled| reconciled.journal)
}

/// Reconcile the durable snapshot with the current manifest. A deleted entry
/// becomes a tombstone. A unique same-byte disappearance/appearance becomes a
/// rename; ambiguous copies deliberately remain delete + add so content is not
/// guessed away. When this pass's operations would
/// take the journal past its limits, none of them is recorded and the
/// snapshot becomes the current manifest: the safe first-sync state, where
/// other devices keep their copies and send them back.
fn reconcile_journal_noting(
    root: &Path,
    manifest: &[ManifestEntry],
) -> std::io::Result<Reconciled> {
    let _guard = journal_guard()?;
    let (mut journal, on_disk) = load_journal_for_update(root, HeldParts::KNOWN)?;
    if manifest_is_known(&journal, manifest) {
        let journal = save_journal_if_changed(root, journal, on_disk.as_ref())?;
        return Ok(Reconciled {
            journal,
            warning: None,
        });
    }
    let first_new_sequence = journal.next_sequence;
    let current: HashMap<&str, &ManifestEntry> = manifest
        .iter()
        .map(|entry| (entry.rel.as_str(), entry))
        .collect();
    let local_device = journal.device.clone();
    // A reappeared delete target is a deliberate restore, not a local
    // retraction.  Other devices may already have moved it into recovery, so
    // they need a causally ordered operation that says to bring it back.
    let restores: Vec<_> = journal
        .operations
        .iter()
        .filter(|op| op.device == local_device && op.kind == JournalOperationKind::Delete)
        .filter_map(|op| {
            current
                .get(op.from.as_str())
                .filter(|entry| entry.size == op.size && entry.hash.eq_ignore_ascii_case(&op.hash))
                .map(|_| (op.from.clone(), op.size, op.hash.clone()))
        })
        .collect();
    let mut index = OperationIndex::new(&journal.operations);
    for (from, size, hash) in restores {
        append_operation(
            &mut journal,
            &mut index,
            JournalOperationKind::Restore,
            from,
            None,
            size,
            hash,
        );
    }
    let old: HashMap<&str, &JournalEntry> = journal
        .known
        .iter()
        .map(|entry| (entry.rel.as_str(), entry))
        .collect();
    // Same-byte candidates grouped by size and ASCII-folded hash. A group is
    // consumed only when it holds exactly one candidate, as a unique rename.
    let mut added: HashMap<(u64, String), Vec<&ManifestEntry>> = HashMap::new();
    for entry in manifest
        .iter()
        .filter(|entry| !old.contains_key(entry.rel.as_str()))
    {
        added
            .entry((entry.size, entry.hash.to_ascii_lowercase()))
            .or_default()
            .push(entry);
    }
    let prior_known = journal.known.clone();
    for entry in &prior_known {
        if current.contains_key(entry.rel.as_str()) {
            continue;
        }
        let unique = added
            .get_mut(&(entry.size, entry.hash.to_ascii_lowercase()))
            .filter(|matches| matches.len() == 1)
            .and_then(Vec::pop);
        if let Some(candidate) = unique {
            append_operation(
                &mut journal,
                &mut index,
                JournalOperationKind::Rename,
                entry.rel.clone(),
                Some(candidate.rel.clone()),
                entry.size,
                entry.hash.clone(),
            );
        } else {
            append_operation(
                &mut journal,
                &mut index,
                JournalOperationKind::Delete,
                entry.rel.clone(),
                None,
                entry.size,
                entry.hash.clone(),
            );
        }
    }
    journal.known = manifest
        .iter()
        .filter(|entry| is_peer_rel(&entry.rel))
        .map(|entry| JournalEntry {
            rel: entry.rel.clone(),
            size: entry.size,
            hash: entry.hash.clone(),
        })
        .collect();
    let warning = drop_pass_beyond_limits(&mut journal, first_new_sequence);
    let journal = save_journal_if_changed(root, journal, on_disk.as_ref())?;
    Ok(Reconciled { journal, warning })
}

/// Removes this pass's operations (this device, sequence from `first`) when
/// the journal with them could not be stored, and says so.
fn drop_pass_beyond_limits(journal: &mut SyncJournal, first: u64) -> Option<String> {
    if journal.next_sequence == first {
        return None;
    }
    compact_journal(journal);
    if check_storable(journal).is_ok() {
        return None;
    }
    let device = journal.device.clone();
    let before = journal.operations.len();
    journal
        .operations
        .retain(|op| op.device != device || op.sequence < first);
    journal.next_sequence = first;
    Some(format!(
        "{} deletes and renames are more than one sync journal can hold; none were recorded, so other devices keep those files and send them back",
        before.saturating_sub(journal.operations.len())
    ))
}

/// Reconciliation is destructive intent generation.  A scan that could not
/// account for every reachable path is useful diagnostic information, but it
/// is never evidence that a prior file was deleted.  Keep the last complete
/// `known` snapshot and return it unchanged until the next complete scan.
pub fn reconcile_complete_journal(
    root: &Path,
    manifest: &[ManifestEntry],
    scan_errors: &[(String, String)],
) -> std::io::Result<Reconciled> {
    if scan_errors.is_empty() {
        reconcile_journal_noting(root, manifest)
    } else {
        let _guard = journal_guard()?;
        load_journal_with_state(root, HeldParts::CORE).map(|(journal, _)| Reconciled {
            journal,
            warning: None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalApply {
    Applied,
    AlreadyApplied,
    Conflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalOperationOutcome {
    pub operation: JournalOperation,
    pub result: Result<JournalApply, String>,
}

/// Merge and apply a peer journal under one serialized coordinator so receiving
/// intent, acknowledging durable operations, and writing the updated journal
/// cannot interleave with another manifest or sync request.
pub fn apply_incoming_journal(
    root: &Path,
    incoming: &SyncJournal,
) -> std::io::Result<(SyncJournal, Vec<JournalOperationOutcome>)> {
    apply_bound_incoming_journal(root, None, incoming)
}

/// `apply_incoming_journal` for a journal that arrived under the TLS identity
/// `sender`: the binding of `incoming.device` to it and the apply are one
/// load and one save. As with the two separate steps, the binding is stored
/// even when the journal itself is refused.
pub fn apply_bound_incoming_journal(
    root: &Path,
    sender: Option<&str>,
    incoming: &SyncJournal,
) -> std::io::Result<(SyncJournal, Vec<JournalOperationOutcome>)> {
    let _guard = journal_guard()?;
    let (mut local, on_disk) = load_journal_for_update(root, HeldParts::CORE)?;
    if let Some(fingerprint) = sender {
        bind_peer_in(&mut local, fingerprint, &incoming.device, false);
    }
    let merged = merge_remote_into(&mut local, incoming).and_then(|()| {
        // Refuse before any operation runs when the merged journal could not
        // be stored; the stored journal stays as it was.
        compact_journal(&mut local);
        check_storable(&local)
    });
    if let Err(refused) = merged {
        if let Some(fingerprint) = sender {
            // The merge may have changed `local` before it failed: store the
            // binding alone, from the file as it is.
            let (mut bound, on_disk) = load_journal_for_update(root, HeldParts::CORE)?;
            bind_peer_in(&mut bound, fingerprint, &incoming.device, false);
            save_journal_if_changed(root, bound, on_disk.as_ref())?;
        }
        return Err(refused);
    }
    let applied: HashSet<&str> = local.applied.iter().map(String::as_str).collect();
    let mut pending: Vec<_> = incoming
        .operations
        .iter()
        .filter(|op| op.device != local.device && !applied.contains(op.id.as_str()))
        .cloned()
        .collect();
    // Peers may serialize a valid journal in any array order.  Apply each
    // device's causally ordered chain numerically, never in wire-array or
    // lexical-ID order (`:10` must not precede `:2`).
    pending.sort_by(|a, b| {
        a.device
            .cmp(&b.device)
            .then_with(|| a.sequence.cmp(&b.sequence))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut outcomes = Vec::with_capacity(pending.len());
    let mut acknowledged = Vec::new();
    for operation in pending {
        let result = apply_journal_operation(root, &operation).map_err(|error| error.to_string());
        if matches!(
            result,
            Ok(JournalApply::Applied | JournalApply::AlreadyApplied)
        ) {
            acknowledged.push(operation.id.clone());
        }
        outcomes.push(JournalOperationOutcome { operation, result });
    }
    extend_unique(&mut local.applied, acknowledged);
    let saved = save_journal_if_changed(root, local, on_disk.as_ref())?;
    Ok((saved, outcomes))
}

/// Move a user file without ever replacing a destination created by another
/// writer. Shared by sync journal replay and the interactive vault rename IPC.
pub fn move_file_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    ensure_real_parent(to)?;
    match publish_candidate(&StdCommitFs, from, to)? {
        PublishMethod::ExclusiveRename => {}
        PublishMethod::HardLink => {
            // A hard link is an exclusive, byte-preserving fallback when the
            // platform does not offer native no-replace rename. If source
            // removal fails, undo the link where possible so callers never see
            // a successful rename with two live user paths.
            if let Err(error) = std::fs::remove_file(from) {
                let _ = std::fs::remove_file(to);
                return Err(error);
            }
        }
    }
    Ok(())
}

/// `Applied` when the step changed the vault, else `AlreadyApplied`.
fn applied_if(changed: bool) -> JournalApply {
    if changed {
        JournalApply::Applied
    } else {
        JournalApply::AlreadyApplied
    }
}

/// A source changed after its check was moved back; report it as a conflict.
fn moved_or_conflict(result: std::io::Result<()>) -> std::io::Result<JournalApply> {
    match result {
        Ok(()) => Ok(JournalApply::Applied),
        Err(error) if is_source_changed(&error) => Ok(JournalApply::Conflict),
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
pub(super) fn move_no_replace(
    from: &Path,
    to: &Path,
    size: u64,
    hash: &str,
) -> std::io::Result<()> {
    #[cfg(windows)]
    let _source_parents = WindowsParentGuard::acquire(from, false)?;
    #[cfg(windows)]
    let _target_parents = WindowsParentGuard::acquire(to, true)?;
    #[cfg(test)]
    run_before_move_hook();
    move_file_no_replace(from, to)?;
    match hash_file_streaming(to) {
        Ok(actual) if fingerprint_matches(&actual, size, hash) => Ok(()),
        // A writer changed the source after the caller's check: move it back.
        _ => match move_file_no_replace(to, from) {
            Ok(()) => Err(source_changed()),
            Err(restore) => Err(invalid_data(format!(
                "journal move failed final verification; moved bytes kept at {}: {restore}",
                to.display()
            ))),
        },
    }
}

/// Apply a remote operation only when its old content still matches exactly.
/// A concurrent local edit is retained and reported as a conflict; deletion
/// therefore never silently wins over user content.
pub fn apply_journal_operation(
    root: &Path,
    op: &JournalOperation,
) -> std::io::Result<JournalApply> {
    #[cfg(unix)]
    {
        apply_journal_operation_rooted(root, op)
    }
    #[cfg(not(unix))]
    {
        let from = safe_join_confined(root, &op.from)
            .ok_or_else(|| invalid_data("unsafe journal source"))?;
        #[cfg(windows)]
        let _source_parents = WindowsParentGuard::acquire(&from, true)?;
        match op.kind {
            JournalOperationKind::Delete => match hash_file_streaming(&from) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Ok(JournalApply::AlreadyApplied)
                }
                Err(error) => Err(error),
                Ok(actual) if !fingerprint_matches(&actual, op.size, &op.hash) => {
                    Ok(JournalApply::Conflict)
                }
                Ok(_) => {
                    // Remote deletion must have the same recovery path as an
                    // explicit Mesa delete.  A hidden sibling that is immediately
                    // removed is neither discoverable nor safe if verification
                    // fails after the move.
                    let parent = from
                        .parent()
                        .ok_or_else(|| invalid_data("journal source has no parent"))?;
                    let trash = parent.join(".mesa-trash");
                    #[cfg(windows)]
                    let _trash_parents =
                        WindowsParentGuard::acquire(&trash.join("candidate"), true)?;
                    std::fs::create_dir_all(&trash)?;
                    let original = from
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("file");
                    // The double separator makes the remote provenance marker
                    // unambiguous to the frontend recovery parser while retaining
                    // the exact original filename for restore.
                    let tomb = trash.join(format!("{}-remote--{}", now_ms(), original));
                    #[cfg(test)]
                    run_before_move_hook();
                    move_file_no_replace(&from, &tomb)?;
                    let moved = hash_file_streaming(&tomb)?;
                    if !fingerprint_matches(&moved, op.size, &op.hash) {
                        // Do not strand changed bytes in an invisible artifact.
                        // Restore the visible source when possible; if a racing
                        // writer occupied it, preserve the verified recovery copy
                        // and report a conflict instead of overwriting that writer.
                        if !from.exists() {
                            let _ = move_file_no_replace(&tomb, &from);
                        }
                        return Ok(JournalApply::Conflict);
                    }
                    Ok(JournalApply::Applied)
                }
            },
            JournalOperationKind::Rename => {
                let Some(to_rel) = op.to.as_deref() else {
                    return Err(invalid_data("rename journal entry missing destination"));
                };
                let to = safe_join_confined(root, to_rel)
                    .ok_or_else(|| invalid_data("unsafe journal destination"))?;
                #[cfg(windows)]
                let _target_parents = WindowsParentGuard::acquire(&to, true)?;
                match (hash_file_streaming(&from), hash_file_streaming(&to)) {
                    (Err(from_error), Ok(target))
                        if from_error.kind() == std::io::ErrorKind::NotFound
                            && fingerprint_matches(&target, op.size, &op.hash) =>
                    {
                        Ok(JournalApply::AlreadyApplied)
                    }
                    (Err(from_error), Err(to_error))
                        if from_error.kind() == std::io::ErrorKind::NotFound
                            && to_error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        Ok(JournalApply::Conflict)
                    }
                    (Ok(source), Err(target_error))
                        if target_error.kind() == std::io::ErrorKind::NotFound
                            && fingerprint_matches(&source, op.size, &op.hash) =>
                    {
                        moved_or_conflict(move_no_replace(&from, &to, op.size, &op.hash))
                    }
                    (Ok(source), Ok(target))
                        if fingerprint_matches(&source, op.size, &op.hash)
                            && fingerprint_matches(&target, op.size, &op.hash) =>
                    {
                        if same_entry_paths(&from, &to)? {
                            // One entry under two spellings: change the
                            // spelling, never remove. Renaming an ancestor
                            // folder needs it unheld; each step holds its own
                            // parents.
                            #[cfg(windows)]
                            {
                                drop(_target_parents);
                                drop(_source_parents);
                            }
                            return Ok(applied_if(respell_paths(root, &op.from, to_rel)?));
                        }
                        std::fs::remove_file(&from)?;
                        Ok(JournalApply::AlreadyApplied)
                    }
                    _ => Ok(JournalApply::Conflict),
                }
            }
            JournalOperationKind::Restore => match hash_file_streaming(&from) {
                Ok(actual) if fingerprint_matches(&actual, op.size, &op.hash) => {
                    Ok(JournalApply::AlreadyApplied)
                }
                Ok(_) => Ok(JournalApply::Conflict),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let parent = from
                        .parent()
                        .ok_or_else(|| invalid_data("journal source has no parent"))?;
                    let trash = parent.join(".mesa-trash");
                    let original = from
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("file");
                    #[cfg(windows)]
                    let _trash_parents =
                        WindowsParentGuard::acquire(&trash.join("candidate"), true)?;
                    let candidate = std::fs::read_dir(&trash)
                        .ok()
                        .into_iter()
                        .flatten()
                        .filter_map(Result::ok)
                        .map(|entry| entry.path())
                        .filter(|path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| name.ends_with(&format!("--{original}")))
                        })
                        .find(|path| {
                            hash_file_streaming(path).ok().is_some_and(|actual| {
                                fingerprint_matches(&actual, op.size, &op.hash)
                            })
                        });
                    match candidate {
                        Some(recovered) => {
                            moved_or_conflict(move_no_replace(&recovered, &from, op.size, &op.hash))
                        }
                        // The regular manifest transfer may still supply these
                        // bytes, but never mark this restore acknowledged until a
                        // recovery copy or matching live file is actually present.
                        None => Ok(JournalApply::Conflict),
                    }
                }
                Err(error) => Err(error),
            },
        }
    }
}

#[cfg(unix)]
pub(super) fn apply_journal_operation_rooted(
    root: &Path,
    op: &JournalOperation,
) -> std::io::Result<JournalApply> {
    let from = match RootedTarget::resolve(root, &op.from, false) {
        Ok(path) => Some(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let from_hash = match &from {
        Some(path) => match path.fingerprint(&path.name) {
            Ok(hash) => Some(hash),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        },
        None => None,
    };
    match op.kind {
        JournalOperationKind::Delete => {
            let Some(actual) = from_hash else {
                return Ok(JournalApply::AlreadyApplied);
            };
            if !fingerprint_matches(&actual, op.size, &op.hash) {
                return Ok(JournalApply::Conflict);
            }
            let from = from.ok_or_else(|| invalid_data("journal source vanished"))?;
            let (parent, name) = op.from.rsplit_once('/').unwrap_or(("", op.from.as_str()));
            let tomb_rel = format!(
                "{}{}.mesa-trash/{}-remote--{}",
                if parent.is_empty() { "" } else { parent },
                if parent.is_empty() { "" } else { "/" },
                now_ms(),
                name
            );
            let tomb = RootedTarget::resolve(root, &tomb_rel, true)?;
            match from.move_no_replace(&tomb, op.size, &op.hash) {
                Ok(()) => Ok(JournalApply::Applied),
                // Changed bytes were moved back, or kept as visible recovery.
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                    Ok(JournalApply::Conflict)
                }
                Err(error) => Err(error),
            }
        }
        JournalOperationKind::Rename => {
            let to_rel = op
                .to
                .as_deref()
                .ok_or_else(|| invalid_data("rename journal entry missing destination"))?;
            let to = RootedTarget::resolve(root, to_rel, true)?;
            let to_hash = match to.fingerprint(&to.name) {
                Ok(hash) => Some(hash),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            match (from_hash, to_hash) {
                (None, Some(target)) if fingerprint_matches(&target, op.size, &op.hash) => {
                    Ok(JournalApply::AlreadyApplied)
                }
                (Some(source), None) if fingerprint_matches(&source, op.size, &op.hash) => {
                    let from = from.ok_or_else(|| invalid_data("journal source vanished"))?;
                    moved_or_conflict(from.move_no_replace(&to, op.size, &op.hash))
                }
                (Some(source), Some(target))
                    if fingerprint_matches(&source, op.size, &op.hash)
                        && fingerprint_matches(&target, op.size, &op.hash) =>
                {
                    let from = from.ok_or_else(|| invalid_data("journal source vanished"))?;
                    if from.same_entry(&to)? {
                        // One entry under two spellings (letter case or
                        // Unicode form): change the spelling, never unlink.
                        return Ok(applied_if(RootedTarget::respell(root, &op.from, to_rel)?));
                    }
                    from.unlink(&from.name)?;
                    Ok(JournalApply::AlreadyApplied)
                }
                _ => Ok(JournalApply::Conflict),
            }
        }
        JournalOperationKind::Restore => {
            if let Some(actual) = from_hash {
                return Ok(if fingerprint_matches(&actual, op.size, &op.hash) {
                    JournalApply::AlreadyApplied
                } else {
                    JournalApply::Conflict
                });
            }
            let from = RootedTarget::resolve(root, &op.from, true)?;
            let (parent, name) = op.from.rsplit_once('/').unwrap_or(("", op.from.as_str()));
            let probe_rel = format!(
                "{}{}.mesa-trash/_",
                if parent.is_empty() { "" } else { parent },
                if parent.is_empty() { "" } else { "/" }
            );
            let trash = match RootedTarget::resolve(root, &probe_rel, false) {
                Ok(path) => path,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(JournalApply::Conflict)
                }
                Err(error) => return Err(error),
            };
            for candidate_name in trash.list_parent_names()? {
                if !candidate_name.ends_with(&format!("--{name}")) {
                    continue;
                }
                let candidate = trash.child(&candidate_name)?;
                if candidate
                    .fingerprint(&candidate.name)
                    .ok()
                    .is_some_and(|actual| fingerprint_matches(&actual, op.size, &op.hash))
                {
                    return moved_or_conflict(candidate.move_no_replace(&from, op.size, &op.hash));
                }
            }
            Ok(JournalApply::Conflict)
        }
    }
}

#[cfg(test)]
mod hash_spelling_tests {
    use super::*;

    /// Rename matching case-folds hashes, so either case is a valid operation
    /// hash; anything but 64 hex digits is malformed.
    #[test]
    fn journal_operation_hashes_are_64_hex_digits_in_either_case() {
        let journal = |hash: String| {
            let mut journal = SyncJournal::empty("peer".into());
            journal.operations.push(JournalOperation {
                id: "d:1".into(),
                device: "d".into(),
                sequence: 1,
                at_ms: 0,
                kind: JournalOperationKind::Delete,
                from: "gone.md".into(),
                to: None,
                size: 4,
                hash,
            });
            journal
        };
        let hash = super::super::hex::sha256_hex(b"gone");
        assert!(validate_journal(&journal(hash.clone()), "j").is_ok());
        assert!(validate_journal(&journal(hash.to_uppercase()), "j").is_ok());
        assert!(validate_journal(&journal(format!("{}g", &hash[..63])), "j").is_err());
        assert!(validate_journal(&journal(hash[..63].to_string()), "j").is_err());
    }
}
