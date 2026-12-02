# Cross-platform builds

Mesa is a Tauri 2 app, so one codebase targets Windows, macOS, and Linux
natively from the same Rust + web front-end. There is no separate port.

## What runs where

| Surface | Engine | Notes |
|---------|--------|-------|
| Windows | WebView2 111+ | Ships on Windows 10/11; the installer bootstraps or rejects an older runtime. |
| macOS | WKWebView | macOS 13.3+; universal (Apple Silicon + Intel) via `--target universal-apple-darwin`. |
| Linux | WebKitGTK | Needs `libwebkit2gtk-4.1` at build + run time. |
| Browser preview | any browser | The `dist/` web build (demo vault only; no native file access). |

The frontend build target is explicit: Chrome/WebView2 111 or newer and
Safari/WKWebView 16.4 or newer. This matches Windows 10/11 with Evergreen
WebView2 and macOS 13.3+ while still compiling away JavaScript syntax that an
older supported webview would not parse. Do not use Vite's `esnext` target for
desktop bundles; it is a moving build-host promise, not a Mesa support matrix.

The machine and runtime checks required before claiming release support, and
the commands that generate and check records, are in
[Native Acceptance](native-acceptance.md#support-matrix).

Priority order for first-class support: **Windows first, Linux last** (macOS is
the current dev platform and already works).

## Windows and macOS parity

The core Mesa feature set is shared: vault open and watch, Markdown editing and
verified saves, search, graph, previews and PDF editing, Pi, Deep Research,
sync, and Mesa-owned detached views. The front-end and Rust contracts do not
fork these features by operating system.

The practical differences are platform dependencies and native window details:

| Area | Windows | macOS |
|------|---------|-------|
| Desktop webview | WebView2 must be installed or bootstrapped. | WKWebView is supplied by macOS. |
| Desktop build | Rust requires the MSVC compiler and linker. `run.cmd` activates the Visual Studio environment before launch. | Rust uses the installed Apple toolchain; the build script supports a universal binary. |
| Pi launch | The resolver handles `PATHEXT`, `.cmd`/`.bat` wrappers, Node shebangs, and the shorter desktop PATH. | The normal executable and shell PATH are used. |
| Native windows | Mesa-owned document, Pi, Research, Preview, Tasks, and Calendar windows use dark launch chrome; Graph follows the OS. Native creation failures restore the surface inside Mesa. | The same surfaces are available, with macOS title-bar treatment where needed; native creation failures also restore the surface inside Mesa. |
| Local-network sync | Windows Firewall can block inbound pairing or discovery until the user allows Mesa, and always blocks them on a Public network profile; the Sync window says so when no device answers. | The local firewall can impose the same kind of network permission. |
| Sync key storage | Credential Manager caps one entry at 2,560 bytes, so keys span several entries behind a verified index entry. | Keychain holds all keys in one item, so more peers never add Keychain prompts. |
| Path limits | Long paths can require an administrator-enabled Windows setting; the bootstrap warns before the first Rust build. | No equivalent 260-character Windows limit applies. |
| Browser keys and menus | WebView2's browser accelerator keys are off and its context menu keeps only Undo, Redo, Cut, Copy, Paste, Paste as plain text, Select all, Emoji, Copy link and Copy image, in every Mesa window. A capture-phase guard also stops Ctrl+R, Ctrl+Shift+R, F5 and F7; Ctrl+S saves pending edits now; Ctrl+P opens the palette in the main window and does nothing elsewhere. | WKWebView has no such browser keys; nothing is installed. |
| Menus and Quit | Windows has no window menubar; Quit is in the tray icon's right-click menu (Show Mesa, Settings, Quit Mesa) and in its popover. Linux keeps one File menu with Quit (Ctrl+Q). Both use the same save-before-quit guard. Closing the main window hides it only behind a Windows tray icon; on Linux, or when the tray icon could not be created, closing it saves and quits. Tray labels show a literal `&`. | The application menu's Mesa-owned Cmd+Q and the menu bar item's Quit use the save-before-quit guard. |
| Tray popover | A left click on the tray icon opens the same popover as macOS (mini graph, sync switch, search, recent notes, commands) as a Windows 11 flyout: rounded corners, the Acrylic flyout backdrop on Windows 11 22H2 and later (an opaque surface on older versions or when transparency effects are off), placed beside the taskbar on whichever edge it is docked, on that monitor and at its scale. Escape, a click elsewhere, focusing another Mesa window or a second click closes it. Linux has no popover: its tray menu shows the status. | A left click on the menu bar item opens the popover under it with the native popover material; a right click shows the status menu. |
| Hardware acceleration | Settings → Appearance → **Hardware acceleration** (on by default). Off adds `--disable-gpu` to `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` before the first webview; WebView2 appends it to Mesa's own browser arguments and every Mesa window shares it. On Linux, off sets `WEBKIT_DISABLE_COMPOSITING_MODE=1` and `WEBKIT_DISABLE_DMABUF_RENDERER=1` unless the user already set them. Pi and the programs it starts inherit these variables. A change applies after Mesa restarts; the row says so until then. The preference is `graphics.json` in the app config folder, read natively at launch; a missing or unreadable file means on. | WKWebView has no public switch for GPU or Metal drawing (the SDK's `WKPreferences.h` lists none), so the row reads "Always on" and offers no toggle. The renamed "Layered overlays" toggle (formerly "Smooth graph motion") only adds CSS layers and is not this switch. |
| Pi terminal | Ctrl+C copies when text is selected (the selection clears once the clipboard has it; the next Ctrl+C interrupts; a failed copy keeps the selection and says so). Ctrl+V and Ctrl+Shift+V paste. xterm is told it runs on ConPTY and whether that ConPTY reflows (Windows 11) or not (Windows 10). | Cmd+C and Cmd+V copy and paste; every Ctrl chord goes to Pi. |

Windows should therefore be functionally comparable after its runtime and build
prerequisites are present. CI compiles and tests the Windows Rust code and the
bootstrap contracts. A clean Windows install, WebView2 bootstrap, firewall
prompt, native window painting and a Windows Pi session are checked during
[native acceptance](native-acceptance.md).

## Local builds

```bash
npm install
npm run mesa           # run the desktop app (debug)  [= tauri dev]
npm run mesa:build     # produce a release bundle for the current OS  [= tauri build]
npm run mesa:build:windows:offline # Windows bundle with an offline WebView2 runtime
```

The first `run.sh` / `run.cmd` does all of this for you (and installs Rust
locally if needed). From an existing checkout, use `.\run.cmd` in Windows
PowerShell and `bash ./run.sh` in a macOS/Linux terminal. PowerShell cannot
execute the Bash wrapper; opening `.\run.sh` through a file association may
return without launching the app.

Versioned source bootstrap requires a published signed tag, the [release guide's](release.md#versioned-source-bootstrap)
reviewed installer checksum, and a tag signature from the pinned [release signing identity](release.md#release-signing-identity). The commands
remain pending until that release exists. Never substitute mutable main or an
unchecked `irm ... | iex` / `curl ... | bash` download. `install.sh` installs Git when needed, clones or fast-forwards the
checkout, and then hands off to `run.sh`; `install.ps1` does the same before
handing off to `run.cmd`. `run.cmd` installs Node.js from the pinned official
archive (see below). For Git and Rust it uses existing Scoop and falls back to
`winget`. It executes `cargo --version` rather than
trusting executable presence because Rustup can install a Cargo proxy before a
default toolchain exists. If that check fails while Rustup is available,
`run.cmd` configures the pinned `1.96.0-msvc` toolchain and verifies Cargo again. It also verifies
Microsoft C++ Build Tools before launching Tauri, so setup stops at the missing
dependency instead of failing later in `cargo metadata` or the Rust link step.
The setup scripts also clear a stale Rust build cache if the project folder was
moved or renamed.

Development, ordinary CI, candidate builds and release tooling use Node
`22.22.3` (`.node-version`) and Rust `1.96.0` (`rust-toolchain.toml`). The browser
preview container uses the same Node version and an immutable image digest.
`run.cmd` and `run.sh` keep an existing Node only when it is exactly that
version. Otherwise they install the official Node archive for the architecture
into a Mesa-owned user folder only after its reviewed SHA-256 matches, and reuse
it offline on later starts: `%LOCALAPPDATA%\Mesa\toolchains` on Windows,
`~/Library/Application Support/Mesa/toolchains` on macOS and
`${XDG_DATA_HOME:-~/.local/share}/mesa/toolchains` on Linux. `run.sh` does not
install or modify nvm; it can use an nvm copy of the exact version by path.
`run.cmd` keeps the pinned Node ahead of later PATH changes and checks
`node -v` again before `npm ci`. When the pinned download fails it tries
`winget` for the same exact version. `npm run mesa` and `npm run mesa:build` stop
unless the running Node is exactly the `.node-version` pin (npm itself only
warns about the `engines` range). `run.sh` accepts a Rust without Rustup only when
`rustc` is exactly the pin; otherwise it installs Rustup user-locally from the
reviewed `rustup-init` digest, puts `~/.cargo/bin` first on PATH and leaves the
system Rust installed. The wrappers verify versions before launch.
Windows on ARM64 runs `run.cmd` with the arm64 Node, but source and release
builds target `x86_64-pc-windows-msvc`, so Mesa runs there as an emulated x64
app. Mesa does not build or test native ARM64 Windows binaries.
Lockfiles plus fixed tools reduce drift; OS SDKs and system packages remain
external inputs, so builds are not bit-for-bit reproducible.
`npm run test:toolchains` checks those contracts.

## CI build matrix

`.github/workflows/build.yml` runs on pushes to `main` and `verification/**`,
on pull requests and on manual dispatch:

1. **frontend** — on Linux: typecheck, lint, tests with coverage floors, asset,
   toolchain, document, capability, release, bootstrap, index, activity-API,
   Markdown and notice checks (the notice check also runs the web `build` from
   the Docker image's inputs), the public and independent
   privacy audits, and `npm audit` (the full list is in `CONTRIBUTING.md`).
2. **rust** — `cargo fmt --check`, `cargo test` and `cargo clippy -D warnings` on `ubuntu-latest`,
   `windows-latest`, and `macos-latest`. Windows is in the matrix because the
   PTY resolver's PATHEXT lookup, the Node-shebang launch path, and the
   `cmd.exe` wrapper fallback are all `#[cfg(target_os = "windows")]` — a
   Linux-only run never compiles them. macOS is in the matrix so Rust tests and
   lints exercise the same platform family that ships the WKWebView desktop
   bundle, rather than only building it.
   The Windows job also runs `scripts/windows-installer-behavior.check.ps1`.
3. **frontend (windows-latest)** — Vitest, toolchain, release, bootstrap,
   activity-API and notice checks on a stock Windows runner. It is advisory
   (`continue-on-error`) until it has passed on GitHub and is promoted to a
   required check; until then a failure shows on the run but does not fail the
   workflow, branch rules or release admission.
4. **rust-advisory** — `node scripts/native-advisory-check.mjs` (registry-backed
   `cargo audit` with the tracked exceptions) and the native notice check on
   Linux, so RustSec vulnerabilities gate the Rust dependency tree just as
   `npm audit` gates the web dependency tree. The weekly `advisory-review`
   workflow repeats the audit and fails seven days before the tracked
   exceptions expire.
5. **desktop** — needs the frontend, rust and rust-advisory jobs, then a matrix of `windows-latest`,
   `macos-latest`, `ubuntu-latest`. Each runner builds with the command its
   release runs, `npm run mesa:build` (Mesa's launcher, the locked Tauri CLI
   and that platform's own packaging tools), with no wrapper action, and
   uploads the bundle as an artifact. `fail-fast: false` so one OS failing
   doesn't cancel the others.

Linux runners install the WebKitGTK/GTK dev packages first and build the
AppImage and `.deb` bundles a release ships; macOS builds a
universal binary; Windows builds the release target `x86_64-pc-windows-msvc`,
explicitly produces NSIS and MSI installers and uses
the Windows-specific Tauri config (`tauri.windows.conf.json`) with the small
Evergreen download bootstrapper. Use
`npm run mesa:build:windows:offline` only for disconnected deployment media;
it overlays `tauri.windows.offline.conf.json` and includes the much larger
offline runtime. The Windows bootstrap also verifies that the versioned
WebView2 runtime executable exists after the install attempt and stops with a
repair message if it does not.
Both packaged formats enforce `bundle.windows.minimumWebview2Version` at
`111.0.0.0`, matching the launcher's major-version floor. Use Tauri CLI 2.11+
for the shared NSIS/MSI option. Configuration and build checks do not replace
installation tests on Windows or signing verification of release artifacts.

Releases are published only by the signed-tag pipeline; see
[Protected release pipeline](release.md#protected-release-pipeline).

## Docker

A `Dockerfile` builds and serves the **web** build (browser preview) behind
nginx — useful for a headless demo, hosting the preview, or front-end CI:

```bash
docker build -t mesa-web .
docker run --rm -p 8080:8080 mesa-web   # http://localhost:8080
```

A GUI desktop app is **not** a natural Docker target (no system webview / display
in a container), so the desktop bundles come from the CI matrix above, not Docker.

## Per-OS considerations in the code

- **Paths** — all vault paths are normalized to forward slashes in `lib/vault.ts`;
  the Rust side (`sync.rs`) joins safely and rejects traversal. `canonicalRoot`
  also uppercases Windows drive letters (`c:/…` → `C:/…`) so one folder is never
  remembered under two spellings. `normalizeVaultRelPath` maps every external
  path form Windows produces — backslash absolutes, `file:///C:/…` drive-letter
  URLs, `file://server/share/…` UNC URLs — and matches the vault root
  case-insensitively (vault filesystems are case-insensitive on Windows and by
  default on macOS) while requiring a real path-segment boundary, so the graph
  flickers and the watcher resolves files no matter how a tool spells the path.
- **Verbatim paths (Windows)** — `fs::canonicalize` returns `\\?\C:\…` and
  `\\?\UNC\server\share\…`. Mesa keeps that form only for in-process
  checks. Paths it stores (recent vaults, approved roots), sends to the
  frontend, or gives to another program (Pi's working folder, the system
  opener) drop the prefix (`plain_path` and `strip_verbatim_prefix` in
  `vaultscope.rs`, `stripVerbatimPrefix` in `lib/vault.ts`), network shares
  included (`\\?\UNC\server\share` becomes `\\server\share`); records written
  by older builds are rewritten on first read. The native watcher sends
  vault-relative paths, so it never depends on how the root is spelled. Saved
  HTML asset paths keep a UNC `//server/share` or drive root and never climb
  above it. On macOS and Linux none of this changes stored ids or keys.
  One-time effect on Windows: the per-vault storage id is computed from the
  root without the prefix, so a vault that an older build opened from the
  recent list (which handed back the `\\?\` spelling) gets a new id once and
  loses the per-vault state stored under the old id (UI state, caches and
  draft recovery). Vault files are not affected. Opening it through the folder dialog already
  used the plain spelling and keeps its state.
- **Mapped drives and Pi (Windows)** — Pi starts in the spelling the user
  opened (for example `Z:\Vault` on a mapped share) when that spelling still
  resolves to the approved folder; otherwise in the resolved folder. The
  cmd.exe launch route refuses a folder opened by its UNC path.
- **Watcher paths** — the native watcher sends `./`-prefixed vault-relative
  paths, so a first folder named like a drive (`C:`, legal on Unix) is never
  read as an absolute path.
- **File names** — `safeBaseName` (`lib/fsnames.ts`) sanitizes user-entered
  names on *every* platform to the Windows rules: strips `\ / : * ? " < > |`
  and control characters, trailing dots/spaces, and refuses reserved device
  names (`CON`, `NUL`, `COM1`…). A vault created on macOS therefore never
  contains a name that breaks it on a synced Windows device.
- **Launcher** — `scripts/dev.mjs` prepends Cargo's bin dir, then runs the
  project-local Tauri CLI through the current Node executable. It does not
  depend on `npx`/`npx.cmd` being installed or discoverable on Windows.
- **Pi terminal** — the Rust PTY resolver checks normal executable names plus
  Windows `PATHEXT` shims (`.exe`, `.cmd`, `.bat`, etc.), so npm-installed Pi
  commands under the user npm bin directory can launch. On Windows Mesa now
  prefers those real `PATHEXT` launchers before a same-name extensionless file,
  launches Node shebang scripts through `node.exe`, and only falls back to
  `cmd.exe /d /c call` (with
  `NoDefaultCurrentDirectoryInExePath=1`) for `.cmd`/`.bat` wrappers when
  necessary. A standard npm `.cmd` shim is read and its Node entry started
  directly with `node.exe`, because cmd.exe cannot use a UNC working folder (it
  falls back to `C:\Windows`). If only the cmd.exe route remains and the vault
  is on a UNC path, Pi does not start and the error says to map a drive or set
  `MESA_PI_BIN`. Within one folder, `.exe`, `.com`, `.cmd` and `.bat` are tried
  before other `PATHEXT` entries such as `.ps1` or `.js`. That avoids
  `CreateProcessW ... %1 is not a valid Win32 application` from Unix-style
  shims. When Mesa is launched from the desktop (not a terminal) it may inherit
  a minimal PATH, so the resolver also checks the standard Windows install
  locations directly: `%USERPROFILE%\scoop\shims` (what `run.cmd` installs
  through), `%APPDATA%\npm`, `%ProgramFiles%\nodejs`, and
  `%LOCALAPPDATA%\Programs\nodejs`.
- **IPC round-trip count is a Windows performance concern, not just a latency
  one.** Every Tauri `invoke` uses the custom-protocol IPC on every platform
  except Android (`tauri/scripts/ipc-protocol.js`). On Windows that becomes a
  WebView2 `WebResourceRequested` event raised on the app's **UI thread**, and
  because commands are async, wry returns the response by posting a window
  message to the main HWND and calling `RedrawWindow(.., RDW_INTERNALPAINT)` for
  every one (`wry/src/webview2/mod.rs`). Tauri **events** and **channel sends**
  are worse: each is a JS source string delivered by `eval`, so the webview
  parses and compiles a fresh script per message. macOS has no equivalent
  forced-redraw step. The practical rule: a per-item IPC pattern that measures
  acceptable on macOS can still be *input* latency on Windows, because each
  response competes with `WM_KEYDOWN` and `WM_PAINT` in the same message pump.
  This is why the vault listing (`vault_scan`) and the vault text reads
  (`vault_read_text`) are single bulk commands rather than per-file calls — the
  reads alone were ~2,400 round-trips per vault open on the reference vault and
  are now 20, with the search-corpus share of them running while the user is
  already typing.
- **Sync server** (`src-tauri/src/sync.rs`) binds the selected literal IP (loopback by default) and serves HTTPS
  through Hyper + Tokio-Rustls on Rustls 0.23. `tiny_http` remains only for
  plain loopback helper/test servers and must not regain its old TLS feature.
- **File watching** prefers Mesa's native `vault_watch`
  (`src-tauri/src/vaultwatch.rs`), falling back to the Tauri fs plugin's `watch`
  (both portable). See the Windows UI-thread note below for why the native path
  exists.
- **Long paths (Windows)** — Windows refuses paths over 260 characters unless
  `LongPathsEnabled` is set machine-wide, and Git enforces the same cap itself
  unless `core.longpaths` is on. Cargo and Tauri nest build artifacts roughly
  150 characters below the project root (crate out-dirs carry a 16-hex-digit
  hash), so a long root — a OneDrive-redirected `Documents` folder gets there
  unaided — fails partway through the *first* Rust build, well after setup
  looked successful. `install.ps1` passes `-c core.longpaths=true` for its own
  clone/pull only, never touching the user's global Git config. `run.cmd`
  checks the registry value up front and, when long paths are off *and* the
  project path is past 90 characters, prints both remedies (move the folder, or
  run one `reg add` from an admin terminal). It reports rather than applies:
  that key is a machine-wide admin change, and it never blocks the run.
  The Windows CI job exercises the installer and WebView2 version probe.
- **Private app storage (Windows)** — `vault-state` and the sync identity get a
  protected DACL (current user, full control, inheritance off) through
  `SetNamedSecurityInfoW`; files inside are reset to inherit only that entry.
  No PowerShell or `icacls` process runs, so AppLocker, WDAC or a locked-down
  script host cannot stop a vault from opening. The descriptor is read first
  and written only when it differs, and the result is verified.
- **Reparse points (Windows)** — OneDrive Files On-Demand placeholders are
  reparse points. Mesa reads the reparse tag and accepts cloud, dedup and WOF
  tags; links, junctions, mount points and unknown tags are refused (see
  [vault-safety.md](vault-safety.md)).
- **Online-only cloud files (Windows)** — a OneDrive Files On-Demand file that
  is not on the device has `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS` (or
  `RECALL_ON_OPEN` / `OFFLINE`). Background text indexing does not read it, so
  opening a vault never downloads the whole OneDrive folder; search matches it
  by name and says how many files are online-only. Opening the note reads it
  through the ordinary file read, which lets OneDrive download it, and then it
  is indexed. Sync never hashes such a file and never leaves it out silently
  (a peer could read a missing file as a deletion): the scan lists it and sync
  stops before planning any change, with the remedy "make this folder
  available offline". Acceptance with a real online-only OneDrive file is
  pending ([native-acceptance.md](native-acceptance.md)).
- **Online-only cloud files (macOS)** — an iCloud Drive file evicted by
  "Optimise Mac Storage" (or any File Provider placeholder) carries the
  `SF_DATALESS` flag. Mesa reads that flag from the file's metadata, which
  does not download it, and then applies the same rules as on Windows:
  indexing and fingerprints leave it unread, byte and range reads refuse it as
  online-only, opening the note downloads it, and sync stops with the same
  remedy ("Keep Downloaded"). Acceptance with a real evicted iCloud file is
  pending.
- **Transient file locks (Windows)** — saves and the sync journal retry
  sharing/lock/access errors briefly (a real access denial fails after about
  700 ms of retries); a read-only file gets a clear message.
- **Release diagnostics (Windows)** — the release build has no console, so
  `main.rs` sends stderr to `%LOCALAPPDATA%\dev.xo.mesa\logs\mesa.log`
  (1 MiB, one rotated `mesa.1.log`). Stderr moves only after both log threads
  run; output is queued in memory (256 KiB) and dropped with a count when the
  disk is slow, so logging never blocks the app, and stderr falls back to `NUL`
  if the pipe reader stops. A panic line keeps only the source file name and
  line, never the payload. A console or redirected stderr is left alone. Log
  lines are short operational errors; they never contain note bytes or sync keys.
- **Windows shell files** — `desktop.ini`, `Thumbs.db`, `$RECYCLE.BIN` and
  `System Volume Information` are skipped by walks, the index and sync on every
  platform.
- **App exit** — `lib.rs` handles `RunEvent::Exit` to kill every PTY child and
  stop the activity server. On Windows each ConPTY leader is assigned to a
  kill-on-close Job Object immediately after spawn. portable-pty owns the
  `CreateProcessW` call, so the process cannot start suspended; a child it
  spawns before the assignment (microseconds, before Node loads) would escape. Closing the Job Object
  takes its complete process tree with it, including a wrapper-launched Node or
  Pi grandchild that would otherwise keep vault/build files locked.
- **UI-thread cost of IPC and events (Windows only)** — on every OS except
  Android a Tauri `invoke` uses the custom-protocol `fetch` IPC. On Windows
  that is a WebView2 `WebResourceRequested` event **raised on the app's UI
  thread**, and wry's dispatcher calls `RedrawWindow(.., RDW_INTERNALPAINT)`
  after every dispatched response. Tauri **events** and **Channel** sends are
  worse still: each is a JS source string `eval`'d into every webview holding a
  listener for it, so each one is a fresh script parse + compile, again on the
  UI thread. All of it serializes against `WM_KEYDOWN`, `WM_PAINT`, and resize.

  macOS has no equivalent step, which is why Mesa's optimization history —
  measured on macOS — did not catch these. The rule is to batch at the Rust
  boundary: `vault_read_text` reads the whole vault in 20 framed round-trips
  instead of ~2,400, `vault_scan` collects entries and crash artifacts in one
  walk, and `terminal.rs` coalesces PTY reads into batched `terminal://output`
  events (a measured 1.3 MB Pi response was 1,303 events in 0.02 s before that
  pump existed — enough to bury the message pump and freeze the window).

  The vault watcher was the same class of problem, now fixed:
  `tauri-plugin-fs`'s `watch` hands its debouncer's `Vec<DebouncedEvent>` to
  `on_event.send` **one event at a time** (`tauri-plugin-fs-2.5.1/src/
  watcher.rs`), so a bulk vault change (git checkout, sync run, agent batch
  write) floods the UI thread — and `.git/` churn crosses the bridge before
  Mesa's JS filter can drop it. `watchVault` now prefers the native
  `vault_watch` (`src-tauri/src/vaultwatch.rs`): the SAME debouncer engine, but
  it filters with `is_indexable_rel` (the `isIndexableVaultRelPath` predicate)
  and coalesces a whole window into ONE `Channel::send`. A `.git`-only window
  sends nothing; a 300-file checkout sends one message instead of hundreds. The
  plugin `watch` remains the fallback. The reduction is pinned in `vaultwatch.rs`
  tests (a 3,301-event window → 1 send; a 5,000-event `.git` storm → 0) — that
  count transfers across OSes because it is set by the workload's distinct paths,
  not by the notify backend; the felt Windows latency win is the on-Windows
  acceptance step.

  The sync console was the same class of problem, now fixed: a full-vault sync
  emitted one `sync://log` plus one `sync://progress` per transferred file on the
  device that started it, and one `[serve]` line per received file on the device
  serving the push — so a first sync of a ~2,400-file vault was ~4,800 UI-thread
  evals + forced repaints on the initiator (plus one per file on the receiver),
  every one competing with `WM_KEYDOWN` while the user keeps editing. `emit_log`
  and `emit_progress` (`src-tauri/src/sync.rs`) now stage into a process-global
  coalescer whose single flusher thread (`sync_emitter`, condvar — zero wakeups
  when idle) batches a whole ~33 ms window into ONE `sync://log` array event and
  collapses `sync://progress` to its latest value; sync end force-drains so the
  final report line is immediate. The frontend's `mergeSyncLog` applies the batch
  in one array copy. The collapse is pinned deterministically (`sync::tests`:
  3,301 staged lines → one drained batch; the frontend caps a 4,000-line batch to
  the retained 1,000 in one pass), so it transfers across OSes for the same
  reason the watcher's does; the felt Windows win is again the on-Windows step.

- **Local timing marks** — `src/lib/mesaPerf.ts` records bounded marks for
  vault-open request, vault readiness, file-open request, search completion,
  and detached-document visibility. The ring is local to the renderer, keeps 256 events, contains no
  vault path, and has a `Date.now()` fallback when an evaluator does not expose
  `window.performance`. The top-bar Diagnostics window reads this same local
  ring along with cache, indexing, save, and sync state. These marks enable
  native macOS and Windows acceptance runs; browser-fixture timings remain
  separate evidence.

- **Launch flash (Windows)** — the `main` window sets `backgroundColor`
  alongside `theme: "Dark"`, and `src/lib/windowChrome.ts` applies the same
  pair to the document popout and the detached Pi surface. Without it, tao's
  `WM_ERASEBKGND` falls through to a NULL window-class brush and the WebView2
  controller keeps its white `DefaultBackgroundColor`, so a dark app flashes
  light until WebView2 boots and paints — on every launch, and again under the
  cursor on every tear-out. `index.html`'s `color-scheme: dark` only covers the
  document canvas, not either native layer. The detached Graph panel follows the OS window appearance.

- **Identifier** `dev.xo.mesa` is fixed; it determines the per-OS app-data dir,
  so keep it stable across releases.

- **Filesystem editing support** — existing-file saves require atomic exchange
  on Linux, atomic swap on macOS, or ReplaceFile with retained displaced bytes
  on Windows. Some removable and network volumes do not support these operations.
  Opening/indexing a NAS vault does not establish editing support. Unsupported
  replacements keep the original untouched and offer a clear save error; save
  copies outside the vault or move it to a compatible filesystem. Mesa keeps
  atomic replacement required and does not use a two-rename fallback.

- **NAS vault opening** — mounted NAS folders use local-looking filesystem APIs,
  but directory enumeration and metadata reads still pay network latency. Mesa
  keeps local-vault behavior unchanged, while UNC roots and macOS `/Volumes/`
  roots use one overlapping 128-file native read batch and a two-worker limit.
  The local renderer timeline records scan completion, Markdown completion, and
  vault readiness so a real NAS run can distinguish listing latency from note
  reads. Unusual mount paths remain on the local profile until measured.

  A remembered network/removable root is availability-checked before Mesa
  replaces the current workspace. If it is missing, Mesa preserves that root as
  the selected vault, shows an explicit disconnected state with Retry/Choose
  actions, and retries every five seconds plus whenever the window regains
  focus. Reconnecting the same mount therefore repopulates the same workspace;
  it is never accepted as a new empty vault. `vault_scan` independently treats
  a root `read_dir` failure as fatal, closing the check-to-scan race and the
  stale-mount case. Child folders that disappear during a scan remain
  best-effort so one transient subtree does not hide the rest of a reachable
  vault.

## Code signing (release hardening)

Unsigned builds run everywhere but show OS warnings. They are development
artifacts, not end-user release artifacts. For distribution:

- **Windows** — an Authenticode certificate (`scripts/release-windows.ps1`).
- **macOS** — Apple Developer ID signing + notarization.
- **Linux** — AppImage/`.deb` are typically distributed unsigned; optionally GPG-sign.

See `docs/release.md` for the manual release inputs, signing/notarization
requirements, privacy audit, and publishing sequence.


## Repeatable acceptance

Run `npm run typecheck`, `npm test`, `npm run test:bootstrap`, and `npm run build`.
The bootstrap check executes the actual macOS/Linux wrapper with isolated fake
Git/launch commands; it validates control flow and preservation, not clean-machine
package installation. Windows bootstrap execution still requires Windows.

Native desktop runs follow [Native Acceptance](native-acceptance.md): the
required workflows, the evidence boundary, and the record template and checker.

For browser interaction, start `npm run dev` and visit `/scripts/acceptance.html`.
This development-only fixture creates two synthetic demo notes. Compare them in
Sync, combine their text, save, and open the original, retained previous version,
and conflict copy. Check Keep both, Tab/Escape, narrow layout, and console errors.
Reload resets the two test-note contents. The fixture never opens a personal vault.

## Blocking native commands

Vault authorization, artifact authorization, watcher setup/teardown, file flush,
identity loading, and sync/discovery/activity shutdown run in blocking workers.
Their IPC names and arguments are unchanged. Authorization retains its managed
state lock inside the worker; removed watchers are dropped outside the registry
lock. The synchronous exit callback calls the activity shutdown helper directly.
The native command threading regression covers worker dispatch and exit cleanup.

Watch and authorization requests can overlap; vault controllers must reject late
watcher results. Server start commands retain their existing lifecycle. Native
acceptance checks vault open and switch, Sync close, PDF save and activity port
release on quit on each target.
