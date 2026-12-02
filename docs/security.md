# Security model

Mesa stores vault files locally. Device sync sends them to configured peers;
Pi providers receive prompts and tool results; browsing and approved HTML online resources
can contact websites. Mesa has no telemetry integration or hosted account service.
Update checks contact only the signed release feed and install only packages
signed by the release key ([updates](updates.md)).

## Model version and scope

**TM-6 · 2026-10-12.** Covers native permissions, vault writes/recovery, sync,
saved-content rendering, Pi/browser integration and release admission. Change
this version when those boundaries change; bind test results to a source revision.

- Protect vault bytes, unsaved edits, recovery copies, credentials and source identity.
- Treat imported files, peer data, browser pages and page reports as untrusted.
  A paired peer can propose changes; pairing does not make its content safe.
- Trust the OS, webview, dependencies and configured Pi process. Pi has normal
  process permissions. Other local processes can change files during an operation.

## Validation status

Regression tests cover selected inputs and failures. They do not establish an
independent security assessment.

| Evidence | Status |
| --- | --- |
| Versioned model | TM-6; no external review recorded |
| Automated rejection/recovery coverage | Markdown/HTML, archive bounds, sync proof/pin/path checks, native URL/reader isolation and sync parser, write interruption and stale-baseline tests |
| Penetration testing | No independent report recorded |
| Coverage-guided fuzzing, including native IPC | Not yet in place |
| Malicious-vault, hostile-peer, corrupt-file, traversal, SSRF and hostile-HTML corpora | Synthetic regression cases exist; complete versioned native corpora are not established |
| Native Windows/macOS/Linux acceptance | Incomplete; see [native acceptance](native-acceptance.md) |
| Signed releases and independent reproducibility | Not established; see [release process](release.md) |

Record revision, platform, command/corpus and outcome with any new evidence.

## Contract boundaries and evidence

The table links each failure to code, coverage and the behavior that depends on
it. Publication controls are listed in the [control register](security-controls.md).

| Boundary / failure | Enforcing code | Regression evidence | Dependent behavior and limit |
| --- | --- | --- | --- |
| Release: substituted packages or an unverified revision | `scripts/release-gate.mjs`, `release-products.mjs`, `release-acceptance.mjs`; release workflows | `scripts/release-gate.check.mjs` rejects bad tags, changed packages and stale acceptance | Download verification binds a candidate to its revision; no signed public release is established here. |
| Public files: accidental private content or omitted build inputs | `scripts/public-release-audit.mjs`, `independent-privacy.mjs`, `asset-metadata.mjs` | `scripts/public-release-audit.check.mjs` executes staged-tree rejection cases | Exact-tree and reachable-history scans include a pinned independent secret scanner. Every binary is inventoried and metadata-checked. Candidate release admission requires exact-hash human pixel review; provider caches remain outside this check. |
| Native acceptance: CI or a different artifact presented as desktop evidence | `scripts/native-acceptance-check.mjs`, `release-acceptance.mjs` | `scripts/release-gate.check.mjs` rejects missing, stale, failed or private records | Platform support depends on real installation and interaction records. The checker validates submitted records, not the truth of observations. |
| Bootstrap: unverified code execution or loss of existing source work | `install.sh`, `install.ps1`, `run.sh`, `run.cmd`, `scripts/launch-cache.mjs` | `scripts/install-behavior.check.mjs`, `launch-cache.check.mjs`, `windows-installer-behavior.check.ps1` | Versioned setup verifies bytes/tags and preserves local work; native setup remains a separate acceptance requirement. |
| Dependency floors: return to a known vulnerable version | Lockfiles; `scripts/native-advisory-check.mjs`; CI advisory gates | `src/lib/supplyChainContract.test.ts`; advisory cases in `scripts/release-gate.check.mjs` | Builds reject known covered regressions; new advisories require current registry checks. |
| Untrusted markup: executable content in Mesa's privileged document | `src/lib/markdown.ts`, `markdownDom.ts`, `html.ts`; Tauri CSP | `src/lib/markdown.test.ts`, `markdownNode.test.ts`, `htmlFrame.test.ts`, `src/components/HtmlView.test.tsx` | Notes render sanitized; saved HTML is offline by default. Sanitized views block scripts; separate local Run scripts and network consent are per-version. Packaged webview checks remain incomplete. |
| Unviewable files: active book content, ZIP bombs, traversal names or whole-file reads | `src/lib/epub.ts`, `zipView.ts`, `zipCodec.ts`, `hexView.ts`, `byteSource.ts`, `vaultByteRead.ts`; `src-tauri/src/vaultrange.rs`; `src/components/FileFallbackView.tsx`, `EpubView.tsx` | `src/lib/epub.test.ts`, `zipView.test.ts`, `hexView.test.ts`, `fileSniff.test.ts`, `vaultByteRead.test.ts`, `auditGuards.test.ts`, `src/components/MediaView.test.tsx`, `src-tauri/src/vaultrange_tests.rs` | EPUB chapters keep only package resources as data URLs and render through the saved-HTML frame policy in `sandbox=""`. ZIP entries decode in memory only, with declared and actual size limits; unsafe names are shown, never extracted. Hex, ZIP and EPUB reads use `vault_read_range` (≤ 1 MiB per call, visible vault files only, no-follow open, offset checked against the size on that handle, size and modification time returned and re-checked after the read); no viewer reads a whole file. |
| Legacy Office files: hostile OLE structures, sector or record loops, huge counts | `src/lib/cfb.ts` (via `src/lib/legacyOffice/cfb.ts`), `wordBinary.ts`, `excelBinary.ts`, `pptBinary.ts`, `src/components/LegacyOfficeView.tsx` | `src/lib/cfb.test.ts`, `src/lib/legacyOffice/legacyOffice.test.ts`, `src/components/MediaView.test.tsx` | Read-only, through `vault_read_range` (64 MiB cap, one file version). Every chain and record walk is bounded and loop-checked, with no recursion; malformed or encrypted files are refused with the reason. Editable copies are new files (missing-file precondition), never writes to the original. |
| Vault access and writes: unauthorized roots, stale overwrite, truncation or lost recovery | `src-tauri/src/vaultscope.rs`, `vaultwrite.rs`, `vaultops.rs`, `vaulttransaction.rs`; `src/lib/verifiedWrite.ts` | Native module tests; `src/lib/nativeScope.test.ts`, `verifiedWrite.test.ts`, `writeRecovery.test.ts`, `vaultRecovery.test.ts` | Approved-folder saves check expected bytes, retain recovery and preserve Unix access metadata; new stages/files are private. External processes are not locked out; Windows power-loss durability remains unverified. |
| Sync: wrong peer, escaping path, corrupt bytes or destructive stale journal | `src-tauri/src/sync.rs`, `sync_core.rs`; `src/lib/syncWorkflow.ts` | Native proof/pin/path/transfer tests; `src/lib/syncWorkflow.test.ts`, `syncConflicts.test.ts` | Direct sync checks key proof, TLS pin and file bytes. Windows parent handles block ancestor replacement during operations; physical Windows and multi-device acceptance remain pending. |
| Research: unsupported proposals or overwriting an unreviewed baseline | `src/lib/deepResearch.ts`, `src/controllers/research.ts`, `src/lib/deepResearchRun.ts`; `src-tauri/src/vaulttransaction.rs` | `src/lib/deepResearch.test.ts`, `deepResearchRun.test.ts`; native transaction tests | Mesa's apply path requires review and expected bytes. Accepted-source archives are automatic; Pi shell actions remain outside this transaction. Observed text changes retain the last known clean revision and preserve dirty edits. |
| Browser: a second DNS path bypasses public-address checks | `src-tauri/src/browse.rs`; `src/lib/browserReader.ts` | Native URL/final-resolver tests; `browserReader.test.ts`, `BrowserHarness.test.tsx`, `browserExtension.test.ts` | Only the native broker connects to remote sites. Website scripts, remote webviews and page snapshot ingestion are removed; image/font/CSS subresources use the cookie-less bounded native broker. Packaged CSP acceptance remains pending. |

## Markdown rendering

`src/lib/markdown.ts` and `markdownDom.ts` sanitize markup with DOMPurify before
inserting it into Mesa's document. Worker output passes through the same boundary.
Raw HTML spanning Markdown blocks is sanitized as one context. Rendering fails
if the sanitizer is unavailable.

The policy removes scripts, event handlers, executable URLs, embedded frames,
forms, plugins, base elements, dialogs, `style` attributes, popover and invoker
command attributes, and every class the Markdown renderer does not emit itself
(fenced-code `language-*` classes remain). A note therefore cannot borrow Mesa's
own classes or open top-layer UI to overlay or hide Mesa's interface. It keeps
Mesa's links, callouts, tasks and benign formatting. `markdown.test.ts` tests both rejection and retained markup;
`markdownNode.test.ts` checks the missing-DOM path.

Math and Mermaid diagrams render after this sanitization, from escaped
placeholders. KaTeX runs with `trust: false`, so TeX cannot add links, classes
or remote loads. Mermaid runs in strict mode with SVG labels and locked
directive settings; `sanitizeMermaidSvg` then removes scripts, handlers, links,
images, `foreignObject`, animation elements and external `url()` references
before insertion. Both load lazily and contact no server. Tests:
`markdownMath.test.ts`, `markdownMermaid.test.ts`. See
[note-features.md](note-features.md).

Remote images and media (`http:`, `https:`, `//` sources) are not requested when a
note renders or a hover preview opens, because the request would tell a third
party that you opened the note. All sanitized tags are checked for URL carriers,
including SVG images/filters, image inputs and legacy backgrounds. URL
classification strips browser-ignored whitespace/control characters and reads
`\` as `/`, so `\\host` and `/\host` count as remote. Authored
`data-remote-*` attributes are removed so they cannot bypass URL sanitization.
The tag/attribute/scheme regression matrix checks surviving live attributes
with an independent URL parser. The sanitizer parks each URL in `data-remote-*`
and `MarkdownView` shows a notice with **Load remote images for this note**; the
SVG XLink namespace is restored with the URL after consent. The
choice lasts while that rendered source remains unchanged in the open view.
A new source requires new consent, including navigation in a reused viewer.
Consented media loads through the window-owned `mesa-web` image broker, which
fetches public addresses natively within the reader's request, size and type
budgets; Deep Research source icons use the same broker. The app and browser
demo CSPs therefore omit `https:` from `img-src`, so a URL that escapes the
sanitizer still cannot load directly. Windows without broker access keep
consented media unloaded and say so. Sanitizer-produced URL markers remain on approved media so a
source change can revoke live URLs before paint, even on unchanged reused blocks. Links in a note never navigate
Mesa's own window: `http(s)` links
ask before opening in Mesa's read-only reader (it needs a mounted Pi surface),
vault-relative links open the note, and every other scheme is ignored. Pi
terminal hyperlinks (OSC 8) follow the same rule: `http(s)` targets ask before
opening in the reader, and other schemes are ignored. A native
navigation guard (`navigation_allowed` in `src-tauri/src/lib.rs`) also refuses
data and unregistered blob navigation as well as non-app origins. Local executable frames additionally require a
valid window-owned `mesa-html` session route; their sandbox denies top navigation. PDF
fallbacks and the native first-paint cover load blobs of the verified in-memory
bytes, never a fresh disk read. They register exact app-origin blobs for their
own window and revoke them on replacement, unmount or destruction. These frames
are not sandboxed: sandboxing blocks the PDF viewer in Chromium-based WebView2.
pdf.js runs with `isEvalSupported: false`. Wry does not expose frame identity on
every platform. The guard is unit-tested; its behavior in a packaged webview is not yet accepted on each platform.

Bounded linkification prevents covered repeated-input parser failures.
`markdown.test.ts` and `scripts/markdown-behavior.check.mjs` exercise them.
Their success is not a timing guarantee for arbitrary documents.

## Content-Security-Policy

`src-tauri/tauri.conf.json` defines the app policy. It allows the local bundle,
IPC, scoped assets, viewer data/blob URLs and workers; it denies plugins, hostile
base URLs, form submission (`form-action 'none'`) and framing of Mesa. Top-level
navigation to `asset:` URLs is refused; asset URLs load only as images, media
and fetches. Inline styles support React. Arbitrary inline scripts are blocked. The privileged renderer's connection policy
permits local IPC and asset endpoints only; arbitrary HTTPS connections are blocked. The read-only browser navigation bridge
is allowed by its exact SHA-256 hash; the test recomputes that hash from the
executed script. Saved markup enables scripts only through separate, exact-version
Run scripts consent and the token-scoped opaque local frame. The privileged
app script policy is not relaxed. See [saved HTML](saved-html.md).

The Word layout engine runs under this policy unchanged. Mesa gives it no font
sources and its stylesheet has no remote URLs. A document with embedded fonts
can make the engine load its bundled HarfBuzz WebAssembly module (same
origin); without `'wasm-unsafe-eval'` in `script-src` that load fails and
layout keeps its built-in estimate (Inferred from the engine source, not run
in the webview). See [Office editing](office-editing.md).

The demo nginx policy has the same directive/source sets with native IPC and
asset sources removed. The production build checks this parity; demo scripts
cannot run arbitrary inline code or connect/frame arbitrary HTTPS origins. The
demo server also hides its version (`server_tokens off`), denies camera,
microphone, location, payment and device APIs through `Permissions-Policy`, and
sets `Cross-Origin-Opener-Policy: same-origin`. All headers are set at server
level; a location block with its own `add_header` would drop them.

Saved HTML has an additional policy placed before its markup. Offline mode blocks
scripts, remote resources, network connections, forms and navigation. Online-resource mode requires per-document/version consent and retains an
empty sandbox, opaque origin and no referrer. Sanitization, script blocking and
frame navigation restrictions apply in both modes. Main, detached and preview viewers share this sanitized boundary.
The separate Run scripts mode serves original files under a folder-scoped,
window-owned expiring token with its own CSP. The token serves the consented
HTML bytes, and each other file only with the bytes it had when first served in
that session; a file changed later is refused. Offline scripts have no remote
network permission; online script mode explicitly permits direct HTTPS
requests, including webview DNS and possible private HTTPS targets. It can
exfiltrate accessible folder content. Windows refuses this mode because its
pinned initialization path injects Tauri scripts into subframes. macOS/Linux
frame isolation remains subject to native checks.
See [saved HTML](saved-html.md). Packaged webview checks remain incomplete.

## Window authority and page observations

Native folder selection grants recursive vault access; a renderer-provided path
cannot create approval. Remembered roots require the native approval record.

Main alone controls sync secrets, receive/discovery, peer retirement, sync cancellation, activity lifecycle/context, recent-root resolution and reviewed research application. Browse IPC is restricted to main and Pi windows. Only main has arbitrary native window creation. The narrow `workspace_open_surface` helper preserves secondary document/panel/research creation without granting main/agent labels. Terminal grants are revoked on window destruction or explicit main reclaim. Terminal output and exit data use caller-bound IPC channels; general event target filters are not an authorization boundary. Terminal operations require native session grants; IDs alone cannot attach or control a session. Detached document/panel/agent windows can edit approved
vault content through expected-state native transactions. No app window has
filesystem-plugin write, mkdir, remove, rename, copy, create or open authority.
Directories and recoverable moves use narrow native operations; recovery
restores publish only when the destination is missing. Renderer writes cannot
omit their expected-byte or missing-target precondition.
Pi terminal control belongs to main and detached agent windows. No remote
browser webview is created. Read-only page frames cannot invoke native commands.

Native fetch response URLs supply source identity. Source titles, text and links
remain untrusted and are encoded as evidence, not instructions or authorization.
No remote page can submit a DOM snapshot into Mesa. Direct connection and
timeout errors explain that Mesa ignores system proxies; a proxy-only network
is unsupported because proxy DNS could bypass public-address validation.

## Security domains

| Domain | Authority and communication |
| --- | --- |
| Trusted workspace/editor | Main renderer controls sync credentials and reviewed apply; approved-vault saves enforce expected bytes and verification. |
| Read-only document renderer | Sanitized markup; saved-HTML scripts and navigation blocked. Optional online resources cannot grant IPC or origin access. |
| Web reader | Native public-only fetch, opaque frame, fixed hash-pinned link bridge; same-document anchors scroll locally and other links return to the broker. |
| Local executable HTML | Explicit version-bound consent; opaque frame, document-folder token, 32 MiB response cap and ten-minute idle expiry. Separate online consent allows direct HTTPS and possible folder-data disclosure. Windows unavailable pending absent-IPC isolation. |
| Trusted external Pi process | Separate native consent and visible label. Normal OS permissions remain; it is not an isolated AI sandbox. |
| Vault/sync broker | Approved roots, recovery coordination, protocol admission, file verification and bounded transfers. Windows holds ancestor guards. |
| Credential broker | Main-only reference broker. Stored keys stay native; read/write replies return credential references. Native sync resolves them; explicit user entry and legacy migration pass through JS transiently. |

## Residual risks

- **Online HTML resources:** approved resource URLs can reveal document data
  to websites. Scripts remain blocked; keep untrusted documents offline.
- **Executable HTML:** consent authorizes untrusted code to read supported folder files.
  Online mode bypasses broker DNS checks and may disclose those files. Windows
  isolation is unavailable; packaged macOS/Linux evidence is required.
- **Browser compatibility:** script-only pages and browser sign-in are unavailable.
  Packaged validation of the fixed bridge and opaque-frame isolation remains pending.
- **Pi:** native consent is required, but tool hooks do not sandbox shell commands
  or external extensions. The approved process remains unrestricted. Only Mesa's reviewed apply path supplies its transaction.
- **Windows sync acceptance:** ancestor handles deny write/delete sharing and leaf
  reads reject link-like and unknown reparse points (cloud placeholders pass);
  these paths still require execution on Windows.
  Unix transfers use root-anchored directory handles.
- **Persistence:** external writers are not locked out. Windows directory-metadata
  power-loss durability is unverified. Multi-file research updates are recoverable,
  but external applications can observe a partial set.
- **Office passwords:** the password of an open protected Office file lives in
  that file's decryption worker until the view closes; the browser engine
  gives no way to wipe the string from memory, and the text field's value can
  stay in the page heap until garbage collection. It is never stored, logged
  or sent anywhere. See [Office editing](office-editing.md#password-protected-files).
- **Removal:** deleting to recovery preserves bytes; confirmed permanent removal
  does not establish forensic erasure from SSDs, snapshots or backups.

See [vault safety](vault-safety.md), [sync](sync.md) and
[research apply](deep-research.md#apply-and-rollback) for operation details.

## Supply chain

`src/lib/supplyChainContract.test.ts` checks patched dependency floors in the
lockfiles, including nested installs. `npm audit` and
`scripts/native-advisory-check.mjs` check current advisory registries at release
time. A passed version check does not cover new advisories.

The locked Quinn protocol dependency is 0.11.18 or newer, outside the
peer-triggered panic ranges in RUSTSEC-2026-0338, RUSTSEC-2026-0340 and
RUSTSEC-2026-0343. The supply-chain regression pins that floor; the registry
audit remains the check for newly reported advisories. See the
[upstream advisory](https://rustsec.org/advisories/RUSTSEC-2026-0343.html).

The native audit admits only these documented advisory/version pairs. The one
vulnerability is admitted only while its proof holds on every run:

| Advisory | Dependency path | Mesa usage | Acceptance and removal path |
| --- | --- | --- | --- |
| `glib 0.18.5` (`RUSTSEC-2024-0429`, unsound `VariantStrIter` iterator impls) | Linux-only GTK/WebKitGTK stack: `tauri`/`tauri-runtime-wry` -> `wry`/`webkit2gtk`/`gtk` -> `glib` | Mesa does not import `glib` or call `VariantStrIter`; it arrives through Tauri's Linux webview/menu stack. | Reviewed 2026-11-28 against the registry and locked Linux dependency tree; no vulnerabilities. Locked Tauri 2.12.1 keeps the old GTK chain; Tauri 2.13.0 uses `gtk` 0.19 and `glib` 0.22. Exception expires after 2027-01-27. Removal path: an upstream Tauri/wry/WebKitGTK binding line that uses a patched `glib`; after that upgrade, rerun Linux smoke and native acceptance. |
| `proc-macro-error 1.0.4` (`RUSTSEC-2024-0370`, unmaintained) | Linux GTK macro chain: `gtk3-macros`/`glib-macros` -> `proc-macro-error` | Build-time proc macro dependency only; Mesa does not import it directly. | Reviewed 2026-11-28 against the registry and locked Linux dependency tree; no vulnerabilities. Locked Tauri 2.12.1 keeps the old GTK chain; Tauri 2.13.0 uses `gtk` 0.19 and `glib` 0.22. Exception expires after 2027-01-27. Removal path: the same Tauri/wry/GTK binding upgrade that removes the old `glib` line. |
| `zvariant 5.15.0`, `zbus_names 4.3.4`, `zvariant_derive 5.15.0` (`RUSTSEC-2026-0370`, `-0371`, `-0372`, unmaintained) | Linux D-Bus chain: `keyring` -> `secret-service`, `tauri-plugin-opener` and `tauri-plugin-single-instance` -> `zbus` 5 -> these crates | Mesa does not import them. The advisories are informational: the crates merged into `zbus` 6.0.0 (2026-10-16) and no vulnerability is reported. | Reviewed 2026-11-28 against the registry. `keyring` 4.2.0 (through `zbus-secret-service-keyring-store` 1.0.1 and `secret-service` 5), `tauri-plugin-opener` 2.7.3 and `tauri-plugin-single-instance` 2.5.5 (the newest releases) still require `zbus` 5, so no fixed path exists. Exception expires after 2027-01-27. Removal path: upgrade to releases of those three crates that use `zbus` 6, then rerun Linux smoke and native acceptance. |
| `chrono 0.4.45` (`RUSTSEC-2026-0543`, unmaintained) | Locked only: optional `chrono_0_4` dependency of `serde_with` (via `tauri-utils`); Cargo locks optional dependencies even when no feature enables them | Never compiled: `cargo tree` over all targets, features and edge kinds finds no use, and `native-advisory-check.mjs` re-proves that on every run and fails if any build starts using it. | Reviewed 2026-11-28: `serde_with` 3.25.0 (newest) still declares the optional dependency, so it stays in the lock. Exception expires after 2027-01-27. Removal path: a `serde_with` release without the optional `chrono` dependency, or a Tauri release without `serde_with`. |
| `curve25519-dalek 4.1.3` (`RUSTSEC-2026-0620`, vulnerability: wrong scalar multiplication results in the AVX-512 backend, x86_64; patched in 5.1.0) | `spake2` 0.4.0 (device sync pairing) -> `curve25519-dalek` | Not affected while built with stable Rust: in the pinned source, the AVX-512 backend is compiled only under `cfg(nightly)` (`src/backend/mod.rs`, `src/backend/vector/mod.rs`), and the crate's `build.rs` sets that only for a nightly compiler. Mesa pins stable Rust 1.96.0 for development, CI and release. `native-advisory-check.mjs` admits only this exact advisory, crate and version, and only while `rust-toolchain.toml` pins one exact stable release and no Cargo config, workflow, launcher, build script or `*RUSTFLAGS` variable sets `cfg(nightly)` or a `curve25519_dalek_backend`; a failed proof fails the check. Strongly inferred from source, not proven on a built binary. | Reviewed 2026-12-01: `spake2` 0.4.0 requires `curve25519-dalek` ^4, the only 4.x after 4.1.3 (4.2.0) is yanked, and the only newer `spake2` is `0.5.0-pre.0`, so no stable fixed path exists. Exception expires after 2027-01-27. Removal path: a stable `spake2` release on `curve25519-dalek` 5.1.0 or later, after a pairing compatibility check. |

Recent vault roots and native remembered approvals live in protected native app-data
storage with owner-only permissions and inherited macOS ACL grants removed. Main receives IDs/labels and resolves a root for restore/open. Forget/clear
revokes remembered access without deleting vault files. Legacy renderer recent/last
keys are removed only after successful migration. Main startup migrates legacy draft/history identities even with no available vault.
Draft/history/cache identities use a native HMAC namespace; recovery migration preserves original data on failure.
Graph handoff records use relative paths. This removes incidental root metadata,
not absolute paths deliberately authored in note or revision content. Diagnostic
exports scrub common home/install prefixes and recognized credentials.

Peer manifests have a 256 MiB streamed-byte ceiling even without Content-Length,
1,000,000-file ceiling, 4096-byte visible relative-path ceiling, unique paths and
fixed lowercase SHA-256 hashes. Rejected or partial manifests never become a baseline.

## Release and private-storage controls

[Release admission](release.md) checks signed revisions, exact CI/package identity,
provenance and artifact-bound native records. The [control register](security-controls.md)
names enforcement and regressions.

Sync TLS identity directories/keys use 0700/0600 on Unix. Windows applies a
current-user ACL through a write limited to changed owner/access sections;
audit rules are left unchanged. This also protects native vault-state storage
without requiring audit privileges. Existing permissions are repaired and
checked; identity symlinks are rejected, and a failed check stops loading.
The shared sync key uses the OS
credential store. Windows ACL behavior still needs native acceptance.

Native overwrites retain displaced bytes and check them against the reviewed
baseline. A race preserves both versions and reports a conflict. Unsupported
swap/backup filesystems refuse a destructive fallback.

Run relevant regression coverage from a reviewed checkout:

```bash
npm test
npm run test:markdown
npm run test:index
npm run test:release
cargo test --locked --manifest-path src-tauri/Cargo.toml
```

`npm run test:documents` executes deterministic hostile-document mutations in
frontend CI. Native IPC and document-format fuzzing are not yet in place.

PDF text replacement removes selected glyphs and unreachable original content streams, preserves surrounding selectable text, and refuses unsupported structures without output. It is not document-wide redaction: metadata, attachments, other pages, retained source copies and undo history are outside the selected text edit. See [PDF editing](pdf-editing.md).

## Static resource broker and confirmations

The `mesa-web` scheme serves image/font bytes only to an opaque frame. It is
never an allowed top-level navigation and supplies no page or script content.
`browse_fetch_stylesheet` returns bounded CSS text for sanitized inline styles;
it neither changes Pi's current source nor emits research navigation. Both
paths recheck public literal addresses, all final DNS answers and every
redirect, disable proxies and use a separate client without a cookie jar.
MIME types, per-resource sizes, per-view requests/bytes, token ownership and
expiry are enforced natively. Responses use `nosniff`, no-store, CORS for opaque
font requests and a restrictive sandbox CSP, including for SVG. The app CSP
adds the scheme only to image and font sources; script, connection and frame
sources retain their prior restrictions. Browser-demo CSP excludes this native
scheme. See [reader limits](pi-agent.md#browser-reader) and
[saved HTML consent](saved-html.md).

`confirmAction` awaits the dialog plugin's message-based confirmation and
returns false on rejection or unavailable dialogs. Lint rejects synchronous
window confirm/prompt/alert calls in production source. Destructive callers
recheck their vault/session or draft after the wait. Recovery uses an in-app
exact-phrase DELETE/EMPTY dialog with Cancel and Escape. This prevents a Promise
from being treated as consent and supplies a text-input workflow on WKWebView.
Regression tests cover cancellation, rejection, delayed answers and partial
purge failure.
