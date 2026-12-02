# Device Sync

Mesa syncs your own devices over LAN or Tailscale. Every transfer is
encrypted in transit with TLS (LocalSend-style), so vault contents and your
sync key are never sent in the clear.
The receiver listens only on the address you select: `127.0.0.1` by default,
or a chosen LAN or Tailscale IP (see Defaults and exposure below). The sync
key and TLS checks apply to every incoming connection.
Discovery advertises protocol version 2.0; both devices need a build that
supports the key-proof handshake.

## Path and request safety

Sync paths are vault-relative only. Mesa rejects traversal, platform drive
prefixes, alternate-data-stream syntax, Windows-forbidden characters and
control characters, reserved Windows device names (including superscript
digit forms), and trailing dots or spaces. Vault scans report unsupported
names and case-insensitive collisions as incomplete, with the affected paths;
sync stops before planning deletes. Mesa leaves the original files untouched.
Sync also rejects paths whose existing parent or target resolves through a
symlink or junction outside the selected vault. Missing destinations are checked through their
canonical parent before a verified commit.

On macOS and Linux, sync traverses vault directories with no-follow directory
handles. File reads, manifest hashing, incoming journal moves, conflict-copy
probes, staging, and publication use the held parent handle. A
directory replaced after validation cannot redirect those operations through
a new symlink. Windows holds ancestor handles without write/delete sharing through
reads, journal moves, staging and publication. That blocks ancestor renames and
junction retargeting while the operation runs. An ancestor or file that is a
symlink, junction, mount point or unknown reparse point is refused; cloud
placeholders (OneDrive Files On-Demand), dedup and WOF files are real entries.
Unix uses handle-relative operations.

The authenticated `POST /activity` route on the sync listener is the public
external-tool activity API ([activity API](activity-api.md)); it shares the sync
key and grants no narrower permission. It accepts at most 1 MiB of metadata per request. File GET
responses use bounded streaming with backpressure; file PUTs remain capped at
64 MiB by default and are staged with bounded chunks and final byte/hash verification.
Missing nested folders are created one component at a time under a held vault
directory on macOS and Linux. A rejected path or oversized request
does not modify the vault: folders created for a rejected upload are removed
again while empty. A pinned fingerprint must be a complete SHA-256 value; only
an absent pin means trust on first use. Sync leaves the vault folder's own ACL
unchanged.

## Security Model

Receive serves the currently open vault. Switching vaults stops the old
listener before the new vault becomes active, then starts a listener for the
new vault if Receive was on. Changing the key, port or bind address while receiving also
restarts the listener with the new setting. Stopping waits at most two seconds
for in-flight server work; unfinished file work completes in the background and
keeps its own vault locks.
Conflict copies use the saved peer name when available; an address-safe label
is used for unnamed peers.

**Transport encryption (TLS).** On first launch each device mints a persistent,
self-signed certificate — its *identity* — stored in the app config directory
(`sync-identity/identity.json`). The private bundle contains both certificate and
key, is flushed and verified in staging, and is published once without replacing
an existing identity. Unix also flushes the directory and new configuration
ancestors. Interrupted staging is
ignored on restart. Windows flushes file bytes; power-loss durability of directory
metadata is not established. Existing `cert.pem` + `key.pem` pairs migrate without
changing the fingerprint and remain as backups. A legacy certificate-only first
run recovers automatically; a key-only, mismatched, or corrupt published identity
stops with an error and preserves its files. The embedded sync server serves over
HTTPS using that certificate. Because the certificate is self-signed, a normal
CA check would reject it, so the client instead **pins the certificate's SHA-256
fingerprint**:

- **Trust-on-first-use.** The first time you contact a peer, Mesa observes its
  certificate fingerprint during a TLS challenge. The peer must prove it knows
  the sync key before Mesa requests a manifest or transfers a file. Mesa then
  remembers and pins that certificate for authenticated requests.
- **Enforced thereafter.** Every later sync — and every individual file transfer
  within a sync — pins that fingerprint. A mismatch aborts the TLS handshake
  *before* any credential or vault data is sent, which detects an active man-in-the-middle
  (or a device that reinstalled Mesa and got a new certificate).
- **Out-of-band verification.** The Sync panel shows each device's fingerprint
  (yours under *Receive*, each peer's in its card). Compare them across two
  devices to be certain you trusted the right one, exactly like LocalSend.

Handshake signatures are verified normally, so a party holding only a peer's
public certificate cannot impersonate it — possession of the private key is
proven during the handshake.

**Authorization (sync key).** TLS encrypts the channel; the sync key authorizes
vault access. Before requesting metadata or files, Mesa performs a fresh
SPAKE2 exchange using the Ed25519 group. The server confirms the resulting
session secret with an HMAC bound to the client nonce and observed TLS
certificate. The proof is not an offline verifier for the shared key. The
client then uses the certificate-bound bearer credential over pinned TLS;
the shared key itself is never transmitted. Compare certificate fingerprints
out of band before trusting a new device.

Use the same generated key on every device. **Generate key** creates 32 secure
random bytes encoded as 64 lowercase hexadecimal characters. Both native and
frontend validation reject other formats and obvious repeated patterns. This
heuristic cannot prove randomness; do not invent a memorable key. Five identity
probes or failed authentications from one IPv4 address or IPv6 /64 pause
requests from that source for one minute. SPAKE2 prevents passive offline
key guessing; active guesses remain subject to this limit.

Stored keys never return to the desktop renderer. It holds credential references;
native sync resolves the selected reference and performs authentication. Generate
key uses native randomness. Show key opens a native dialog for manual pairing.
Explicitly typed keys and older settings cross JS during entry or migration;
OS keyring storage does not protect against a compromised OS or trusted Pi.

The key and optional peer keys are saved in the operating system's credential store on
desktop (Keychain on macOS, Credential Manager on Windows, Secret Service on
Linux). Mesa moves keys from older browser settings only after the credential
store confirms a saved copy. If the store is unavailable, Mesa keeps the old
copy for recovery and reports the failure; newly entered keys remain in memory
until they can be saved. Mesa reads the credential store at launch only when
sync is enabled or older settings still hold keys to move; otherwise it reads it
when the Sync or Connect window opens or a sync action starts. On macOS an
unsigned development build counts as a new app after each rebuild, so Keychain
can ask again. Browser demo keys last only for that session. Remove
the shared key from every device when a former peer must lose access.

macOS and Linux keep all keys in one credential-store entry, so the number of
paired devices never adds Keychain items or Keychain prompts. Windows
Credential Manager refuses an entry larger than 2,560 bytes (about eight
peers), so on Windows Mesa splits the same record across numbered entries and
publishes a small index entry only after every part is written and read back.
The index names one of two alternating sets and the record's SHA-256, so an
interrupted save leaves the previous keys or the new keys readable, never a
mix; a damaged or missing part fails closed. Keys saved in the single-entry
format by earlier builds stay readable and move to the new format on the next
save, after which the old entry is removed. If an earlier build saves keys
again after that (for example after a downgrade and a new pairing), the index
recognizes that single entry as newer and Mesa uses it, then moves it into the
new format on the next save. A saved record is limited to 256 peers and 64 KiB.

If saved keys are damaged or incomplete, Mesa does not use them and says so in
Sync. It never resets them by itself. **Reset sync keys…** in Sync asks you to
type RESET, then removes every saved key entry, including peer keys, and
generates a new sync key. Every device must then pair again with the new key.

**Why the whole engine runs natively.** The sync client (`sync_fetch_manifest`,
and `sync_run`, which performs the entire sync — local hashing, diff, and every
per-file pull/push — internally) runs in Rust via reqwest, not the webview's
`fetch`. The system webview refuses to reach a self-signed LAN HTTPS peer
(WKWebView App Transport Security; WebView2 mixed-content / Private Network
Access), and only a native client can express handshake-time fingerprint
pinning. File bytes and hashing never round-trip through the webview — which
also matters for speed with large vaults.

The LAN listener does not opt into browser cross-origin access. It emits no
`Access-Control-Allow-Origin` or Private Network Access headers, and it does
not answer unauthenticated preflights. Mesa's native reqwest client needs none
of those headers. This keeps arbitrary web origins from treating the private
network sync service as a browser API while preserving LAN and Tailscale sync.

`sync_run` is single-flight within one Mesa process. A second request is
rejected while a run is active. This protects the shared cancellation command:
one run cannot clear or receive the cancellation state of another run.

**Master switch.** The **Sync** switch is a hard override. When off, Mesa stops
listening, stops LAN discovery, blocks manual sync, and suppresses scheduled
sync even if saved peers exist.

**Defaults and exposure.** Sync and discovery start off. Receiving binds only
to `127.0.0.1` by default. Choose a specific LAN or Tailscale IP in Advanced
to receive from other devices, or explicitly choose `0.0.0.0` / `::` to listen
on every IPv4 / IPv6 interface. Invalid addresses fail without a broader fallback.
Changing networks can make a chosen address unavailable; select the new address
rather than silently expanding exposure.

**Discovery is temporary and opt-in.** Turn on LAN discovery in the open Sync
menu to announce its device name — a LocalSend-style name like "Toasty Lemon",
minted once at first launch (`lib/deviceName.ts`, persisted as
`settings.syncDeviceName`) and editable in the Receive section, so multiple
devices are distinguishable at a glance — plus its LAN address, port, listening status, and
certificate fingerprint over UDP broadcast (port 47887). The fingerprint is
a stable LAN identifier; device names and addresses can also identify you.
A name longer than 256 bytes is shortened to that length, because peers ignore
packets with longer names.
Closing the menu stops discovery and clears consent; restart never restores it.
Merely opening Sync or enabling Receive does not broadcast. It never broadcasts the
vault path, sync key, or file contents. A discovery packet is unauthenticated,
so the advertised fingerprint is a convenience for first contact — verify it
out-of-band for certainty. Mesa lists a nearby device at the packet's source
address, not at an address written inside the packet. It reports each device at
most once every five seconds unless its details change, and at most 16 devices
per second.

## Default Flow

The Sync menu shows:

1. Turn on **Sync**.
2. Select **Generate key**, then **Show key**, and enter it on each device.
3. Choose a receiving bind address in Advanced, then turn on **Receive**.
4. Opt into temporary LAN discovery to find nearby devices, or add a device manually.
5. Compare the device fingerprints across both machines before trusting a new device.

Port, manual addresses, LAN discovery, and scheduled sync remain under the
Advanced disclosure so the default path stays readable.

## Address Handling

- Sync is HTTPS-only; bare addresses (LAN IP, Tailscale name, `host:port`,
  pairing code) resolve to `https://`.
- Manual entries are validated before they become saved devices. Mesa accepts
  IPv4, bracketed IPv6, DNS/Tailscale hostnames, pairing codes, and `http(s)`
  URLs; whitespace, credentials in URLs, malformed hostnames, and ports outside
  `1`–`65535` are rejected with an inline error.
- The listener port is constrained to the same `1`–`65535` range in the UI,
  persisted-settings loader, and store boundary. Invalid values from an older
  settings file heal to the default `8787` before discovery or native startup.
- A peer's stable identity is its certificate fingerprint, not its address, so a
  device keeps its trust even if its IP changes.

## Scheduled Sync

Set `Auto-sync every` to a positive number of minutes to sync all saved peers
while Mesa is open. `0` keeps sync manual. The master sync switch overrides this
schedule. Mesa schedules the next run only after the current run finishes; an
incomplete, cancelled, or file-failed run backs off before trying again so an
offline peer or locked file cannot create a tight failure loop.

The Sync console exposes the current state explicitly: idle, preparing, waiting,
transferring, retrying, offline, incomplete, complete, cancelled, disabled, or
error. The same state is copied into the troubleshooting package, so a failed
sync can be explained without inferring status from raw log lines.

Problems also show outside the Sync dialog, because scheduled sync runs in the
background. A device whose last sync failed, a sync that stopped before it
reached a device, or conflict copies from the last sync put a red
**Sync: …** button in the status bar (it opens Sync) and replace the menu-bar
sync line. A failed device stays flagged across restarts until a later sync
with it succeeds.

Each peer records:

- pinned certificate fingerprint (trust state)
- last successful sync time
- last checked time
- health state: healthy, error, or unknown
- the last error message, when a sync attempt fails

After a complete sync, each device records the files that had identical bytes
on both sides. If only one side later edits a file from that shared version,
Mesa transfers the edit with a conditional replacement and keeps the previous
bytes in `.mesa-trash`. If both sides edit it, or no shared version is recorded,
Mesa keeps a conflict copy. A second different conflict from the same peer
on the same day gets a numbered sibling (`… (2).md`, `… (3).md`) instead of
replacing the first copy.

**Hidden paths.** A peer can read, create, replace, rename or delete only paths the
vault walk would list: any name starting with `.`, any `node_modules` folder in
any letter case, and any Windows 8.3 short-name segment such as `GIT~1` are
refused on the file routes, in journal operations and in manifest or baseline
entries (`is_peer_rel` in `sync_core`). A short name could otherwise open an
ignored folder under another spelling. A peer therefore cannot reach `.git/`,
`.obsidian/`, `.env`, `.mesa-trash/` or the journal. Windows shell files
(`desktop.ini`, `Thumbs.db`, `$RECYCLE.BIN`, `System Volume Information`, any
letter case) are skipped by the walk and refused as file requests from peers.
An older peer may still list them in its manifest or journal: those entries are
dropped on receipt, so they never become downloads, uploads or deletions and
the rest of the exchange continues. An older peer that tries to upload one gets
a per-file error. On Windows a OneDrive file that is online-only (not on the
device) is never hashed or silently left out, because a missing file could look
like a deletion: the scan lists it with the remedy "make this folder available
offline", and sync stops before any journal or file planning. On macOS an
iCloud Drive file that was evicted (only its placeholder is on the device) is
reported the same way, with the same not-downloaded error. Acceptance with a
real online-only file is pending. The local scan reports a
`node_modules` case variant or a short-name segment (`draft~1.md`) as a scan
error, like a name Windows cannot hold: sync stops until the user renames it,
and such a name never enters the manifest or the journal. A remote manifest
that contains one is refused. A journal written by an older version can hold
an operation on such a name; no peer accepts it, so loading the journal drops
it and rewrites the file. Mesa's own recovery paths never come from a peer.

**Connection limits.** The receiver closes a connection that does not finish its
TLS handshake within 5 seconds or its
request headers within 5 seconds (this also closes idle keep-alive connections),
drains and closes any connection after one hour, and times out silent request bodies after 60
seconds. Of the 8 global connection slots, one source address (IPv6 /64) may hold
6. The client caps a peer's manifest at 256 MiB and its journal at 32 MiB.

**Deletes and renames.** Mesa keeps a hidden, vault-local operation journal
(`.mesa-sync-journal.json`). It is not a vault note and never appears in the
sidebar. Before a sync, Mesa compares its last durable manifest snapshot with
the current vault: a missing file becomes a delete tombstone; a unique missing
file plus a unique new file with the same bytes becomes a rename. This also
recovers an operation made outside Mesa or interrupted between a filesystem
change and the next sync.

The journal file holds the operations, the acknowledgements and the peer
records. The two kinds of file list, the manifest snapshot and one common
version list per peer, are each as large as the vault, and most journal steps
do not read them. Each list is its own hidden file beside the journal
(`.mesa-sync-part-<SHA-256>.json`), named by the SHA-256 of its bytes, and the
journal file names the lists it uses. The journal file is the one commit
point: a list is written and flushed before the journal that names it
replaces the old journal, and a list is removed only after a journal that no
longer names it is in place, so an interruption leaves the old journal with
all of its lists. A list is checked against its name when it is read. A
missing or damaged list is read as empty, which is the state of a first sync:
Mesa infers no delete from it, treats a difference with that peer as a
conflict, and stores the list again after the next complete scan. A list that
cannot be read for another reason (a lock, a permission) stops that sync
instead. Every save that writes the journal also removes temporary journal
files an interrupted save left behind. A journal file from a version without separate lists is read as it
is and converted at its next save. An older version reads the new journal
file as a journal with empty lists, the same first-sync state. Lists never
travel to a peer, and a journal received from a peer cannot name one.
Measured (release build, macOS, synthetic journal for 50,000 files and two
peers): recording a peer, applying a peer journal with no operations and
loading the journal to send it each went from 69 to 98 ms to under 0.1 ms; a
reconcile of an unchanged vault went from 144 to 102 ms.

Operations are exchanged separately from the file manifest. Current peers
deliver operations before the final file manifest is compared, then refresh the
receiver's manifest. This prevents a device that initiates a delete from
pulling the receiver's old path back in that same run. The initiator scans
its vault a second time only when the peer's journal ran a delete, rename or
restore here, or when this device's own sync server changed vault files
(applied another peer's journal or committed a received file) after the first
scan began; otherwise no file was touched, so the first scan stands and the
vault is not hashed again. Each transfer still checks the
file's bytes when it runs. A scan with any
unreadable path is explicitly incomplete: Mesa stops that sync and retains its
last complete journal baseline rather than treating omissions as deletions.
A peer delete or
rename applies only when the local source still has the exact recorded size and
hash. If local bytes changed, Mesa keeps them, reports a journal conflict, and
does not silently delete or move user content. A rename that changes only
letter case or Unicode form (`Note.md` to `note.md`, or a folder `a/` to
`A/`, one operation per file) names one file on a volume that ignores those
differences (macOS, Windows): Mesa renames that file or folder in place to the
new spelling and never removes it. Only two names that are both real entries
in one folder (hard links) make the source name redundant, and only then is it
removed. Ambiguous same-byte copies are
never guessed to be renames. If the original bytes return after a local delete,
Mesa records a causally ordered restore operation instead of merely retracting
the tombstone, so a peer that has already received the delete can recover it.
Matching bytes removed by a peer operation
go to the normal per-folder `.mesa-trash` recovery storage and can be restored
through Mesa's recovery UI. If a local edit lands between the byte check and the
move, Mesa moves the edited file back and reports a conflict instead of
leaving it only in recovery storage.

Every peer must advertise journal version 2 and sync protocol version 3, and serve the journal
endpoint. Missing or unsupported journal data stops sync before file transfers.
Network, authorization, and invalid journal responses also stop sync
before file transfers. The local baseline is not transmitted; a large idle
vault therefore does not fill the journal exchange. Both directions enforce a
32 MiB streaming bound for operation backlogs and report an exceeded limit.
Delivering a journal waits for the upload and for the peer to apply every
operation before it replies: the wait grows with the journal's size and
operation count and is capped at 30 minutes.

Removing a saved device retires all journal identities associated with its
certificate, including identities from earlier vault sessions. Mesa
remembers the removed fingerprint across vaults and applies retirement before
the next sync or listener start in each vault. Incoming journal exchanges
associate their key-authenticated sender identity; gossip cannot reactivate a
retired participant. Re-add the device and explicitly sync to reactivate it.
Journals created before device association may contain unidentified participants.
If Mesa cannot identify the device being removed, removal stops with an
explanation; sync with that device once to establish the association. Mesa
never guesses which offline participant to retire. A permanently unavailable,
unidentified device still requires journal recovery; its acknowledgement
requirement is retained.
Retirement also drops the common version Mesa stored for that device; if it
is re-added, its first sync treats each difference as a conflict.
Retirement does not revoke the shared sync key or delete any vault files.

Mesa serializes journal mutation, incoming application, and durable save for a
vault. Each journal shares direct and gossiped acknowledgements with known
peers. Mesa compacts an operation only after every known participant has
acknowledged it, so an offline device still receives the operation when it
returns. A participant is the exchanging peer or a device that originated an
operation in an exchanged journal; a name that is only gossiped, with no
operation, is not admitted, because it could never acknowledge and would stop
compaction. A journal is refused when it holds more than 131,072 operations,
more than 256 participants or operation origins, a device name over 128 bytes,
or an acknowledgement list longer than 139,264 IDs. Mesa never saves a journal
past these limits or the 32 MiB exchange bound, so the stored journal always
loads. When one pass would record more deletes and renames than fit (for
example, a folder of more than 131,072 files removed at once), Mesa records
none of them, takes the current vault as its new snapshot and logs a warning:
other devices then keep those files and send them back, and nothing is lost.
A peer journal whose operations would take this journal past the limits is
refused before any of its operations runs, and the stored journal stays as it
was. The receiver also bounds concurrent TLS connections and aborts a
handshake that does not finish promptly; a slow or hostile peer cannot create
unbounded server work. Every response to a request without a valid credential,
including the first-contact identity exchange, closes its connection, so
rejected requests cannot keep a connection slot open.

## Built for Large Vaults

A vault with hundreds or thousands of files syncs comfortably:

- **One TLS session, many transfers.** A single pooled, pinned client carries
  the whole sync; up to 4 files move concurrently. (Older builds opened a fresh
  TLS connection per file, serially — the classic large-vault killer.)
- **Streamed file transfers.** Uploads hash and rewind one open file handle,
  then stream its bytes. Downloads and incoming uploads write private sibling
  files in 64 KiB blocks while calculating the hash. Downloads use a two-block
  queue between the network and disk workers, so a slow disk applies
  backpressure. File bodies never need a complete in-memory copy. The receiver
  checks the declared or manifest size and the expected hash before publication.
  Interrupted transfers remove their partial sibling; existing files remain
  unchanged. If sent bytes differ from the upload hash, the receiver rejects
  them and Mesa can use the existing retry. The configured file limit applies before every outgoing transfer.
- **Fresh, streamed, parallel hashing.** Every manifest reads every syncable file
  in 64 KiB chunks with streaming SHA-256. Size, timestamps, platform change
  metadata and watcher events are not proof of unchanged bytes, especially on
  removable or network storage. No metadata hash cache influences file diffs,
  journal reconciliation or shared baselines. Same-size edits with preserved
  timestamps are detected. Concurrent scans share a conservative two-worker
  budget; file bodies are never loaded whole for hashing. Cancellation returns
  no partial manifest, and unreadable files make the scan incomplete.
- **Timeouts everywhere.** Connect 10 s. A file transfer fails after 60 s
  without progress (no reply to a download request, no chunk received, or no
  chunk taken for sending) and has a total budget scaled by size, so a long
  upload on a slow link is not cut off while it keeps moving. After a whole
  upload is handed over, the peer verifies and commits it before it replies;
  only the total budget bounds that wait. Requests that wait for the peer to work (the manifest,
  journal delivery, the sync base) have only their total budget: the peer
  sends nothing while it hashes its vault or applies a journal. A dead peer
  is an error message, not an infinite silent hang.
- **Per-file failure isolation.** One unreadable or failed file is recorded in
  the report and the console; every other file still syncs.
- **Verified commits.** Every pulled file is checked against its
  manifest hash, written to a unique sibling candidate, and read back before
  publication. Mesa uses the operating system's atomic no-replace rename
  (`RENAME_NOREPLACE` on Linux, `RENAME_EXCL` on macOS, and non-replacing
  `MoveFileExW` on Windows), so FAT/exFAT removable vaults do not require hard
  links. A hard link is only a fallback when that volume reports that exclusive
  rename is unsupported; Mesa fails closed if neither safe primitive works.
  A conditional edit checks the exact expected old bytes, gives the verified
  candidate a fresh `.mesa-trash` name, then swaps it into place with one
  atomic replace (`RENAME_EXCHANGE` on Linux, `RENAME_SWAP` on macOS,
  `ReplaceFileW` with a backup on Windows). On macOS and Linux the note is
  never missing; on Windows `ReplaceFileW` can leave the name absent for a
  moment, as for saves. The displaced original lands in `.mesa-trash` in the
  same step. If a local edit
  changed the note before the swap, Mesa swaps it back and reports a conflict.
  A filesystem without atomic replace refuses with `unsupported-filesystem:`
  and leaves the note unchanged; there is no two-rename fallback. The target
  is read back after publication. An identical existing file
  makes a retry succeed without rewriting it; different existing bytes fail
  with no change (`PUT /sync/file` returns `409`). If final read-back fails,
  Mesa reports the failure and preserves the target because portable file-ID
  proof is unavailable; the published candidate was complete and verified
  before it became visible. Pushed files use the same rule on the receiver.
- **Cancellable.** Cancel immediately changes the console to **Stopping** and
  removes a queued sync before native transfer begins. Once a transfer is
  admitted, cancellation is checked during manifest requests, manifest body
  reads, local work admission, retry waits, and upload/download streaming. An
  incomplete candidate is abandoned; a candidate already verified and published
  remains intact. The report marks the run cancelled and lists unfinished work
  so a later sync retries it. A cancel applies only to the active run: one sent
  while the run waits for vault access stops it before any peer contact, and a
  finished run leaves no cancel behind for later identity or manifest probes.
- **Bounded resources.** Concurrent manifest scans share at most two hashing
  workers with 64 KiB buffers. Transfer work is admitted in small batches,
  rather than creating one task per queued file. These are application safety
  budgets, not claims of a measured memory leak or native input slowdown.

Streaming preserves the endpoints, TLS pinning, SHA-256 hashes, manifest
format, and conflict names. Rust regression tests cover real
loopback HTTP uploads and downloads, bounded receive buffers, interrupted and
truncated bodies, invalid hashes, conditional replacement, and create-only
publication.

## The Sync Console & Troubleshooting Package

The moment a sync starts, an embedded console appears in the Sync window: the
Rust engine streams structured log lines (manifest timings, the diff summary,
every transfer, every warning and failure) plus a live progress bar.

The console shows **both directions**. On the device that initiated the sync it
narrates the whole run; on the device being synced *to*, the embedded server's
`[serve]` lines (manifest served, each file received, every rejection) fill the
same console — open the Sync window on the receiving machine to watch an
incoming sync land. The event bridge registers at vault open, so lines are
collected even while the window is closed and are waiting when you open it.

**Copy troubleshooting package** copies a single markdown blob designed to be
pasted at an LLM or into a bug report: app version and environment, vault file
count, peer + trust state, settings, the full sync report (counts, bytes,
duration, every failed file with its error), and the complete log. Sync keys
are scrubbed (`[redacted]`); supplied vault roots become `<vault>` and home
paths become `~`, including generic macOS/Linux/Windows username fallbacks.
The package warns that peer names, network addresses, relative file names and
error details remain: review them before sharing. `syncDiagnostics.test.ts`
covers native collision paths with and without supplied roots.
**Copy log** copies just the raw lines; **Clear** empties the console.
When a run is incomplete, the main sync status names the first failed files
directly. The console also shows a capped failed-file summary with operation and
error details, keeps the full per-file list in the troubleshooting package, and
shows **Retry failed files** when the incomplete run has failed pull, push, or
conflict-copy transfers. Retry still fetches fresh manifests and applies the
journal first, then admits only those failed transfer paths into the job list.
If the incomplete work was a scan or journal failure rather than a transfer
failure, the button says **Retry sync** and runs a normal sync.

## Review different versions

The Sync menu lists dated conflict copies whose original is still in the vault.
Use **Compare** for Markdown or plain text up to 1 MiB per file. Both originals
are shown unchanged, with highlighted line differences and a separate
**Reviewed text** editor. Start with either version, use per-change buttons to
apply the original or conflict side into the reviewed text, edit manually when
needed, then choose **Save reviewed text**. Mesa checks that the original still
matches the reviewed baseline, preserves its text in a unique
`before sync review` sibling, and saves through the verified text queue. The
conflict copy remains. **Keep both** changes no files. For other formats or
larger documents, **Open original** and **Open copy** use the normal viewers.
After a reviewed save, Mesa renames that preserved conflict copy with a
`reviewed` marker. The bytes stay in the vault, but the Sync menu no longer
lists that copy as unresolved.

Lines that differ only in their line endings (CRLF from Windows, LF from macOS
or Linux, or CR) are shown as unchanged, so a copy that passed through another
OS does not look like every line changed. Whenever such lines exist, a
**Line endings** note above the differences says how many there are and which
endings each copy uses, and says plainly when line endings are the only
difference. An added or removed final line break still shows as a change.
Applying a change, or typing in **Reviewed text**, keeps the reviewed text's own
line endings, so a review never produces a mixed file by accident.

The comparison stays fast on a large note. When the two copies differ over a
long stretch (more than about 2,900 lines on each side after the shared
beginning), Mesa finds a smallest set of changed lines without comparing every
line with every other line; where repeated lines allow several equally small
results, it may pick a different one than for a short note. If the copies then
differ in more than 2,048 lines, the whole differing stretch is shown as one
change. Measured (Node 22, 1 MiB note, 20,000 lines, one early and one late
change): 5.2 s and about 800 MB before this rule, 14 ms with it.

A failed read, preservation write, or baseline check stops the review save.
If the final save fails, the reviewed buffer remains in save recovery. Reopen a
stale comparison instead of overriding newer disk content. This is an explicit
local text review, not an automatic three-way merge or permission to overwrite
another device. Later syncs use the recorded common version for conditional
one-sided updates and keep divergent changes as conflict copies. A receiver
records a common version only for a device that already exchanged a journal
under that certificate fingerprint and is not removed, and keeps at most 256.
That fingerprint is reported by the sender, not proven: any shared-key holder
can name another bound device (see the protocol table).

Outgoing sync reserves one operation before setup, saves pending text first,
and owns one cancellable background-queue admission. Cancelling while the job is
queued settles it immediately and performs no native transfer; after admission,
the native cancellation command stops the in-flight transfer cooperatively.
Obsolete operations cannot publish success over a newer operation. Cancelled or
partially failed runs do not update **Last sync** as a success. Successful
transfers refresh additions without resetting the current tabs, selection or
Research run. A vault switch prevents old transfers from refreshing the new vault.

A receive error never ends discovery. Windows reports an oversized datagram
(`WSAEMSGSIZE`) or an ICMP reply to an earlier broadcast (`WSAECONNRESET`) as an
error on a healthy socket, so Mesa keeps listening; repeated errors pause
receives with a doubling delay from 10 ms up to one second, so a persistent
error cannot busy-loop. Pauses wake within 50 ms of a stop, so closing Sync
still stops discovery within the socket's 0.5-second receive timeout. If the
discovery socket cannot start (for example, another app holds UDP port 47887),
Sync shows that error instead of the nearby list.

On Windows, Defender Firewall asks whether to allow Mesa the first time it
listens on the network, and on a network set to **Public** it silently drops
discovery and incoming sync. When a running discovery socket hears nobody for
six seconds, or a saved device at a private or link-local IP address refuses
the connection or times out, the Sync window on Windows suggests allowing Mesa
on private networks or setting the network to **Private**. Name-resolution and
internet failures do not show this note. Mesa adds no firewall rule itself.

Discovery retains at most 64 nearby devices and expires entries after 20 seconds.
Asynchronous discovery registration and shutdown are serialized so rapid opening,
closing and settings changes cannot leave duplicate listeners behind.

## Protocol upgrades and research recovery

Current manifests require `journalVersion: 2` and `syncProtocolVersion: 3`.
All content identities, transfer checks, conditional replacements, and
journal delete/rename guards use 64-character SHA-256 digests. Update both
devices; older peers are refused before file transfers. Local version-one
journals upgrade from live or retained recovery bytes, clear weak common-version
baselines, and retain the old record if required originals are unavailable.
Do not discard recovery files to bypass an upgrade error.

Native sync takes a shared vault-access lease. A reviewed research apply
holds exclusive access through publication and recovery, so Mesa does not
sync a partially applied proposal. A request to this device's sync server
keeps the lease until its file work ends, even when the request itself was
dropped (a client that disconnected, a stopped server). After a crash, recovery runs before a
new transfer. External applications are outside this coordination boundary.

## Transfer budgets

The default per-file transfer cap is 64 MiB. Set `MESA_SYNC_MAX_FILE_MIB` before
starting Mesa to explicitly allow an integer from 1 to 256 MiB. Invalid values
stop listener startup and transfers. Larger files remain in the vault and are
reported as failed sync items; they are not truncated or deleted.

Incoming PUTs reserve their declared length, or the full file cap for unknown
lengths. At most 256 MiB is admitted concurrently. Each IPv4 address or IPv6 /64
can admit at most 1 GiB per hour. Failed attempts retain their hourly charge;
concurrent reservations release on success, failure and cancellation. Unknown
lengths are charged conservatively at the cap. Excess admission returns 429;
files over the cap return 413 before staging. Both idle and total body timeouts
apply. These are source-network budgets, not authenticated per-device identity
quotas; devices behind one address share a budget. Restarting Mesa resets the
in-memory window. A shared-key holder still has access to the served vault.

## Protocol specification (version 3)

| Phase or property | Required behavior |
| --- | --- |
| Pairing | Share a generated 256-bit key through a trusted channel you choose; discovery is an untrusted locator, not authority. |
| First contact | Observe the leaf TLS certificate, exchange fresh SPAKE2/Ed25519 messages and a fresh nonce, verify the session HMAC bound to that nonce and certificate fingerprint, then pin the certificate. |
| Authentication | Protected requests carry HMAC-SHA-256 of the shared key and `mesa-sync-cert-v1:` plus server fingerprint over pinned TLS. The raw shared key never travels on the wire. TLS signature verification proves certificate private-key possession. |
| Replay | Fresh SPAKE2 sessions/nonces prevent replay of identity proofs. The certificate-bound bearer is reusable by design until key or certificate replacement; it is not a per-request replay-resistant credential. |
| Downgrade | Manifests must advertise journal version 2 and protocol version 3; missing/unsupported journal exchange fails before file transfers. No plaintext or legacy authentication fallback. |
| Peer identity | The pinned certificate fingerprint identifies the remote server. Incoming journal and common-version fingerprint headers are self-reported and associate records; they are not TLS client authentication. Every shared-key holder is fully trusted: it can send journal data and record a common version under any bound fingerprint, which is then intersected with the receiver's current bytes. |
| Certificate replacement | A known pin mismatch stops at the TLS handshake before credentials or bodies. Re-pair only after you verify the fingerprint; never silently trust a new certificate. |
| Rotation | Replace the shared key on every remaining device. Running Receive restarts with the new key. There is no automatic key-distribution or certificate-rotation protocol. |
| Revocation | Remove the peer to retire its journal participants, then rotate the shared key to revoke its network authority. Retirement alone is not credential revocation. |
| Journal ordering | Operation identity is device plus numeric sequence; deduplicate IDs, validate operation shape and paths, order per-device sequences numerically. Compact only after every known participant acknowledges; retain offline participants. |
| Conflict semantics | Apply delete/rename only against matching prior size/hash; retain recovery bytes. One-sided edits use the common version; divergent edits retain numbered conflict copies. Cancellation or incomplete scans do not advance a full baseline. |
| Transport/resource limits | No redirects or system proxy on sync clients; bounded TLS admission, manifest/journal bodies, streams, transfer slots and byte budgets. |

This specifies implementation behavior and review scope. It is not an independent
cryptographic review. See the tests in `sync_tests.rs` and `sync_fs_tests.rs` for proof,
pinning, malformed-journal, ordering, conflict, retirement and transfer failures.

## Native review boundaries

`sync.rs` coordinates transfers, cancellation, events and discovery.
`sync_server.rs` owns HTTPS request admission and listener lifecycle;
`sync_identity.rs` owns private TLS identity persistence. `sync_core.rs` owns
manifest/hash/diff contracts, `sync_journal.rs` durable operation reconciliation,
`sync_paths.rs` lexical policy, `sync_wire.rs` serialization and `sync_fs.rs`
held-parent filesystem primitives. The same production functions are exercised
by `sync_tests.rs` and `sync_fs_tests.rs`.
Keep cross-module invariants in this document and executable tests.

## Peer manifest admission

The native client limits each manifest to 256 MiB of streamed bytes, whether
or not Content-Length is present. It admits at most 1,000,000 files, at most
4096 UTF-8 bytes and 255 folder levels per visible relative path (the same
limits apply to journal and transfer paths), unique paths and exactly 64
lowercase hexadecimal hash characters. Invalid/partial manifests do not update
a baseline. Declared-size and chunked-response tests exercise this limit.
Received replacements share the private staging and Unix access-metadata
preservation described in [vault safety](vault-safety.md#unix-access-metadata).
