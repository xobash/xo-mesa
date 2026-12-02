# Vault index and document working set

Mesa reuses text-document metadata and compressed document bodies between vault opens.
The vault files remain authoritative. The index lives in local IndexedDB storage
under `mesa-vault-index`; it is a disposable copy, not a backup or a sync format.
No service or network connection is needed.

## Local storage budget

The index is governed by one 256 MiB budget across all remembered vaults, not a
separate allowance per vault. After an index save, Mesa removes the oldest
disposable snapshots until the profile is within that budget. Diagnostics shows
the current approximate payload and snapshot count. **Clear local cache**
removes only these disposable indexes; it does not change vault files, notes,
or settings.

## Startup and invalidation

Each open scans and recovers files, then publishes the file catalog. The selected
document loads directly and can be edited while the rest of the text corpus is
indexed in bounded background batches. Search, graph, backlinks, and tasks show
when their results are incomplete. The graph draws nothing until the stored
index is shown or the first index pass ends, so it never paints a partial or
previous-vault graph. A vault switch or reopen cancels obsolete
work once the new vault is shown; a switch that fails before that leaves the
current vault's indexing running, restarts its file watcher and rescans it
once for changes the stopped watcher missed. An editor or watcher result that
lands first is never replaced by an older index result.

When a stored index exists, Mesa shows it as soon as it loads, before any
document is re-read. Search, graph, backlinks and tasks then work from the
last indexed text while the check below runs; only files missing from the
stored index count as still indexing. When the check finds changed bytes,
Mesa replaces only those documents, unless an edit, save or watcher refresh
already replaced them. A clean open document shows the checked disk text at
once; a document with unsaved edits keeps them, and its save is refused
because the disk no longer matches the stored text it was based on. An
unchanged index is not written back.

The index validates cached text against native SHA-256
content fingerprints, batched at up to 128 paths per call. Hashing streams source
bytes through a 64 KiB native buffer. A warm open still reads bytes from disk;
it avoids transferring unchanged decoded bodies and rebuilding their metadata.
Size and modification time alone never authorize reuse.

Misses are read and encoded in groups of at most 64 documents and approximately
4 MiB of source bytes. All supported text types can contribute vault links.
Links, tags and tasks come from prose only. In Markdown notes Mesa skips what
the preview shows as code: fenced and indented code blocks (also inside lists
and block quotes) and inline code. Other text files are not rendered as
Markdown, so only their fenced blocks count as code; indentation never does.
Tags start with a letter in any script and may continue with letters,
combining marks, digits, `_`, `/` and `-`; `#123` is not a tag. Index version 9
rebuilds caches written with the older ASCII-only tag rule once.
Cached image targets are resolved against the current file listing, so image
additions and moves remain visible after indexing.

Automatic reads stop at 8 MiB per file, including reads triggered by external changes. Native reads distinguish content,
size-limit skips, and failures. Only a successful read of zero bytes becomes an
empty document. Skipped or failed files remain in the catalog and are matched
by name only until content loads. Opening a failed file retries the read;
opening an oversized file offers a deliberate load. Editing stays disabled
until a real read succeeds. Search reports skipped and failed counts separately.
Background indexing also leaves online-only cloud files unread (and unhashed):
OneDrive Files On-Demand files on Windows and evicted iCloud Drive files on
macOS. A vault open never downloads them; search counts them as online-only. Opening one reads it normally, which downloads it, and it is then
indexed. Files that arrive through the watcher are still read when they appear.

External changes and edits update the shared cache. Saved edits are checked
against their current revision before compaction. A cancelled vault generation
cannot publish its work into the new vault. On the next open, changed bytes rebuild
only their affected entries; deleted paths are absent from the new snapshot.

## Memory and editing

The cache retains compressed text and small search/task records. Decoded strings
use a least-recently-used pool capped at **8 × 1,024 × 1,024 JavaScript characters**.
A document larger than that is decoded for its caller but is not admitted to the
pool. UTF-8 handles normal text; exact UTF-16 encoding preserves unfinished
surrogate pairs. A decode never silently substitutes or truncates cached text.

This is a decoded-cache limit, not a total application memory cap. Compressed
corpus size, note/task metadata, active editors, undo history, unsaved buffers,
worker copies and in-flight batches consume additional memory. PDF and other
binary document engines retain their own lifecycle and budgets. The automatic
8 MiB text read limit remains separate.

Edits use copy-on-write buckets instead of copying or decoding the entire cache.
Older search snapshots retain their values. Compaction waits for two seconds without
new edits, then runs in bounded batches on one shared codec worker that is
released after 30 idle seconds. Only the latest revision of a burst is encoded. Task collection consumes pre-parsed task
records for unchanged indexed notes and reparses live edits by revision.

## Search

A conservative trigram Bloom filter rejects documents that cannot contain the
query before decoding them. Exact matching, Unicode behavior, counts, snippets,
ranking and result limits still use the shared search engine.

The search surface uses one worker. It sends the compressed corpus initially,
then only changed revisions and deletions. Superseded passes cannot publish stale
results. The worker keeps prefix-narrowing candidates internally. Closing the
surface terminates its worker; unavailable or failed workers use the sliced
compatibility scan.

Compression trades memory for decoding work. Selective or absent queries can skip
most documents; common terms can require more total processing than a fully
resident text corpus. The worker keeps that decoding off the UI thread. The
fallback cannot guarantee the same responsiveness for a single huge document.

## Persistence and recovery

Each record includes integrity protection for its compressed body, candidate
filter, metadata and tasks. Missing, incompatible or corrupt records are rebuilt.
Unavailable storage, quota errors and blocked database opens do not prevent vault
loading. If an obsolete index schema cannot be removed at startup (blocked or
timed out), the open continues, the status line reports it, and Mesa retries on
the next start. Encoding worker errors and timeouts fall back to exact local encoding.

Persistence shares that 256 MiB budget of estimated compressed and metadata
payload across all remembered vaults; the oldest snapshots go first and the
newest is always kept. Documents above 32 Mi characters
are not persisted. Database overhead is additional. Removing a vault from recent
vaults deletes its index and invalidates pending saves without touching vault files.
The cache is local but not encrypted by Mesa; protect the application profile as
well as the vault if the notes are sensitive. Verified file writes, conflict
preconditions and crash recovery remain the save boundary.

## Verification and measurement

- `npm test -- documentWorkingSet vaultIndex indexCodec indexSearch tasks search`
  covers exact text, eviction, snapshot edits, reuse, invalidation, failures and
  search/task parity.
- `npm run test:index` executes the actual worker with edits, deletions, Unicode
  and cancellation through a Node message bridge.
- `npm run bench:index` compares plain and indexed caches in three alternating
  isolated processes. It uses 1,600 synthetic documents, visits every document,
  forces GC, and measures retained JS heap plus ArrayBuffers and 2,000 cache edits.
  This compressible fixture exercises the cache; it is
  not a representative-vault promise or native app memory measurement.
- `/scripts/index-acceptance.html` on the development server opens the browser
  demo and exposes reuse, search-worker and decoded-pool counters. Exercise edits,
  immediate navigation, reopen, search and tasks through the application UI.
- The top-bar Diagnostics window shows the live decoded working-set size,
  indexed/plain cache mode, still-indexing count, and name-only skipped/failed
  count for the active renderer.

Native startup and input performance are measured during [native acceptance](native-acceptance.md).

Search dispatch compares the 256 copy-on-write bucket identities before building
transport deltas. Unchanged queries do not enumerate the document inventory.
Changed buckets supply edits and deletions, including direct cache mutations or
multiple edits between queries. Representation-only compaction does not change
the document revision. Initial indexing still visits the full inventory.

External watcher batches run serially within one vault generation. Queued paths coalesce to the latest event kind before their read starts. An older slow read cannot publish after a newer watcher batch; a vault switch or watcher replacement retires queued work. Unsaved text keeps its original save baseline. A read that overlaps Mesa's own edit or save of that document is dropped; the save's own event follows. Removals in a batch stay pending and commit together (before a rescan, before a change to a known folder, before new files register, and at the end), not once per alternation with other changes. A path that differs from a listed one only by letter case or Unicode form is checked against its folder listing: a rename moves the entry (tabs and the open document follow), and another spelling of the listed file updates that file. Pi activity paths are checked the same way: another spelling of a listed file never adds a second entry, and where a case-sensitive folder lists both names they stay two files.

A resolved external create batch reads each textual addition once with bounded concurrency, then commits one sorted catalogue, notes and text snapshot. Failed reads remain name-only files, without an invented editable baseline. Activity snippets reuse successful reads. Only unresolved paths request a fallback scan.

When the watcher loses events (an inotify queue overflow, another rescan-flagged
or pathless event, or a watcher error), it sends one root-level `rescan` entry.
Mesa then runs one vault scan for that batch and applies the difference as
ordinary creates, removals and size/modification-time changes. An empty listing
never removes the catalog. The status line reports a rescan that found changes.

Pi activity for an already catalogued file records activity and requests a bounded
preview only. Its watcher notification refreshes content; the activity bridge
does not schedule another full scan. Unknown paths retain registration and
missing-file discovery.
