// Filesystem policy shared by vault reads, saves, recovery and sync.
// The classifiers and the retry policy are pure, so every platform tests them;
// only the thin handle and flag queries are platform-specific. Classifiers
// that only one platform calls carry a per-item `allow(dead_code)` elsewhere.

use std::io;
use std::time::Duration;

/// `FILE_ATTRIBUTE_REPARSE_POINT`.
#[cfg_attr(not(windows), allow(dead_code))]
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

// Reparse tags from winnt.h.
#[cfg_attr(not(windows), allow(dead_code))]
pub const IO_REPARSE_TAG_DEDUP: u32 = 0x8000_0013;
#[cfg_attr(not(windows), allow(dead_code))]
pub const IO_REPARSE_TAG_WOF: u32 = 0x8000_0017;
/// `IO_REPARSE_TAG_CLOUD`; `CLOUD_1`..`CLOUD_F` differ only in bits 12-15.
#[cfg_attr(not(windows), allow(dead_code))]
pub const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
#[cfg_attr(not(windows), allow(dead_code))]
const CLOUD_TAG_MASK: u32 = 0xFFFF_0FFF;
/// Set on every tag that names another entry (symlink, junction, WSL link).
#[cfg_attr(not(windows), allow(dead_code))]
const NAME_SURROGATE_BIT: u32 = 0x2000_0000;

/// True when a reparse point keeps the entry's own data at this path:
/// cloud placeholders (OneDrive Files On-Demand and other Cloud Files
/// providers), Data Deduplication and WOF-compressed files. Everything else,
/// including every link-like and every unknown tag, is refused, so a new
/// redirecting tag cannot open a path outside the vault.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn reparse_tag_keeps_data_in_place(tag: u32) -> bool {
    if tag & NAME_SURROGATE_BIT != 0 {
        return false;
    }
    tag & CLOUD_TAG_MASK == IO_REPARSE_TAG_CLOUD
        || matches!(tag, IO_REPARSE_TAG_DEDUP | IO_REPARSE_TAG_WOF)
}

/// An entry Mesa may treat as itself: no reparse point, or one whose tag keeps
/// the data in place. Symlinks, junctions and mount points never pass.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn entry_is_in_place(attributes: u32, tag: u32) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 || reparse_tag_keeps_data_in_place(tag)
}

/// Read attributes and reparse tag from an open handle. Open it with
/// `FILE_FLAG_OPEN_REPARSE_POINT` so the handle is the entry itself.
#[cfg(windows)]
pub fn handle_attribute_tag(file: &std::fs::File) -> io::Result<(u32, u32)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileAttributeTagInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_TAG_INFO,
    };
    let mut info = FILE_ATTRIBUTE_TAG_INFO {
        FileAttributes: 0,
        ReparseTag: 0,
    };
    // SAFETY: the handle is open for the call and `info` is a valid buffer of
    // the size passed.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.FileAttributes, info.ReparseTag))
}

/// [`entry_is_in_place`] for an open handle. `attributes` from the handle's
/// metadata skips the tag query for ordinary entries.
#[cfg(windows)]
pub fn handle_is_in_place(file: &std::fs::File, attributes: u32) -> io::Result<bool> {
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(true);
    }
    let (attributes, tag) = handle_attribute_tag(file)?;
    Ok(entry_is_in_place(attributes, tag))
}

/// [`entry_is_in_place`] for a path, without following a final reparse point.
/// `attributes` from existing metadata skips the extra open for ordinary entries.
#[cfg(windows)]
pub fn path_is_in_place(path: &std::path::Path, attributes: u32) -> io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(true);
    }
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    handle_is_in_place(&file, attributes)
}

/// Data of this file is not on the device: reading it starts a download from
/// the cloud provider (OneDrive Files On-Demand, other Cloud Files providers,
/// HSM). FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
/// FILE_ATTRIBUTE_OFFLINE.
#[cfg_attr(not(windows), allow(dead_code))]
pub const NOT_DOWNLOADED_ATTRIBUTES: u32 = 0x0040_0000 | 0x0004_0000 | 0x0000_1000;

#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_not_downloaded(attributes: u32) -> bool {
    attributes & NOT_DOWNLOADED_ATTRIBUTES != 0
}

/// Sync never reads a file that is only in the cloud: hashing it would
/// download the whole vault, and leaving it out of the manifest could look like
/// a deletion to a peer. The scan reports it instead, and sync stops before it
/// plans any change.
pub const NOT_DOWNLOADED_SYNC_ERROR: &str = "file is online-only (not downloaded from cloud storage); make this folder available offline (OneDrive: Always keep on this device; iCloud Drive: Keep Downloaded), then sync again";

/// Path length, in UTF-16 units, from which a plain Win32 path call fails
/// (`MAX_PATH` is 260 with the terminator; a folder path must leave room for
/// an 8.3 name).
#[cfg_attr(not(windows), allow(dead_code))]
pub const LONG_PATH_UNITS: usize = 248;

/// The `\\?\` form of an absolute, normalized Windows path of
/// `LONG_PATH_UNITS` or more units, which Win32 calls accept at any length.
/// `None` for a shorter path, a relative one, or one already in a `\\?\`
/// or `\\.\` form.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn long_path_form(path: &[u16]) -> Option<Vec<u16>> {
    const SEP: u16 = b'\\' as u16;
    if path.len() < LONG_PATH_UNITS {
        return None;
    }
    let is = |index: usize, unit: u8| path.get(index) == Some(&u16::from(unit));
    let mut out = vec![SEP, SEP, u16::from(b'?'), SEP];
    if is(0, b'\\') && is(1, b'\\') {
        if is(2, b'?') || is(2, b'.') {
            return None;
        }
        // `\\server\share\..` becomes `\\?\UNC\server\share\..`.
        out.extend("UNC\\".encode_utf16());
        out.extend_from_slice(path.get(2..)?);
        return Some(out);
    }
    let drive = path
        .first()
        .and_then(|unit| u8::try_from(*unit).ok())
        .is_some_and(|letter| letter.is_ascii_alphabetic());
    if !(drive && is(1, b':') && is(2, b'\\')) {
        return None;
    }
    out.extend_from_slice(path);
    Some(out)
}

/// `path` as a NUL-terminated wide string for a Win32 call. A long path is
/// made absolute and passed in its `\\?\` form; Rust's own file calls do
/// the same, so saves, moves and replacements work past 260 characters.
#[cfg(windows)]
pub fn wide_path(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let plain: Vec<u16> = path.as_os_str().encode_wide().collect();
    let mut wide = if plain.len() < LONG_PATH_UNITS {
        plain
    } else {
        std::path::absolute(path)
            .ok()
            .and_then(|absolute| {
                long_path_form(&absolute.as_os_str().encode_wide().collect::<Vec<u16>>())
            })
            .unwrap_or(plain)
    };
    wide.push(0);
    wide
}

/// Attributes for `path` without opening it, so a cloud file is not recalled.
#[cfg(windows)]
pub fn path_attributes(path: &std::path::Path) -> Option<u32> {
    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    let wide = wide_path(path);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
    (attributes != INVALID_FILE_ATTRIBUTES).then_some(attributes)
}

/// `SF_DATALESS` (macOS `sys/stat.h`): the file's data is not on the device
/// (iCloud Drive with Optimise Mac Storage, File Provider placeholders).
/// Reading `st_flags` does not download it; opening the file does.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const SF_DATALESS: u32 = 0x4000_0000;

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn flags_are_dataless(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

/// True when `path` is a cloud file whose data is not on this device:
/// Windows recall attributes, macOS `SF_DATALESS`. Never follows a final
/// link and never opens the file. Always false on other platforms.
pub fn path_is_not_downloaded(path: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        path_attributes(path).is_some_and(is_not_downloaded)
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        std::fs::symlink_metadata(path).is_ok_and(|meta| flags_are_dataless(meta.st_flags()))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        false
    }
}

/// Windows errors that another process (antivirus, the search indexer, a cloud
/// sync client) commonly causes by holding a file for a moment:
/// ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION and
/// ERROR_UNABLE_TO_REMOVE_REPLACED.
pub const TRANSIENT_LOCK_ERRORS: [i32; 4] = [5, 32, 33, 1175];
/// Waits before each retry: at most five retries, 700 ms in all.
pub const TRANSIENT_RETRY_DELAYS_MS: [u64; 5] = [50, 100, 150, 200, 200];

pub fn is_transient_lock_code(code: i32) -> bool {
    TRANSIENT_LOCK_ERRORS.contains(&code)
}

/// Run `op`, retrying with [`TRANSIENT_RETRY_DELAYS_MS`] while `transient`
/// accepts its error. Returns the first success or the last error.
pub fn retry_with<T>(
    mut op: impl FnMut() -> io::Result<T>,
    transient: impl Fn(&io::Error) -> bool,
    mut sleep: impl FnMut(Duration),
) -> io::Result<T> {
    let mut delays = TRANSIENT_RETRY_DELAYS_MS.iter();
    loop {
        match op() {
            Err(error) if transient(&error) => match delays.next() {
                Some(ms) => sleep(Duration::from_millis(*ms)),
                None => return Err(error),
            },
            result => return result,
        }
    }
}

/// True for a Windows transient-lock error. Always false elsewhere: the same
/// numbers mean unrelated Unix errors (EIO, EPIPE, EDOM).
pub fn is_transient_lock(error: &io::Error) -> bool {
    cfg!(windows) && error.raw_os_error().is_some_and(is_transient_lock_code)
}

/// [`retry_with`] using the Windows transient-lock classification. On other
/// platforms `op` runs exactly once.
pub(crate) fn retry_transient_lock<T>(op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_with(op, is_transient_lock, std::thread::sleep)
}

/// Persist the entries (create, rename, remove) of directory `dir`. Unix only:
/// FlushFileBuffers does not document directory handles, so Windows directory
/// durability is not claimed and this is a no-op there.
#[cfg(unix)]
pub fn sync_directory(dir: &std::path::Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
pub fn sync_directory(_dir: &std::path::Path) -> io::Result<()> {
    Ok(())
}

/// Mark a Mesa-owned control entry hidden in Explorer, best effort. Use only for
/// entries that are never published as a user file: a moved or renamed file
/// keeps its attributes, so a hidden save stage would hide the saved note.
pub fn hide_control_entry(path: &std::path::Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileAttributesW, SetFileAttributesW, INVALID_FILE_ATTRIBUTES,
        };
        let wide = wide_path(path);
        // SAFETY: `wide` is a NUL-terminated path that outlives both calls.
        unsafe {
            let current = GetFileAttributesW(wide.as_ptr());
            if current != INVALID_FILE_ATTRIBUTES
                && current & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && current & FILE_ATTRIBUTE_HIDDEN == 0
            {
                SetFileAttributesW(wide.as_ptr(), current | FILE_ATTRIBUTE_HIDDEN);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// FILE_ATTRIBUTE_HIDDEN.
#[cfg_attr(not(windows), allow(dead_code))]
pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;

/// A Mesa control folder (`.mesa-trash`) that Explorer still shows. Checked
/// each time Mesa uses the folder, so one created by an older version, by
/// another OS or by a sync client becomes hidden too.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn needs_hiding(name: &std::ffi::OsStr, attributes: u32) -> bool {
    name == ".mesa-trash"
        && attributes & FILE_ATTRIBUTE_HIDDEN == 0
        && attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

/// Names Windows Explorer and the volume create for itself. Walks, the index
/// and sync skip them on every platform, so peers agree on the file set.
pub fn is_windows_shell_artifact(name: &str) -> bool {
    [
        "desktop.ini",
        "thumbs.db",
        "$recycle.bin",
        "system volume information",
    ]
    .iter()
    .any(|known| name.eq_ignore_ascii_case(known))
}

#[cfg(test)]
#[path = "platform_fs_tests.rs"]
mod tests;
