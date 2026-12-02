# Pi Agent

Pi is Mesa's lightweight agent harness. Press `Cmd/Ctrl + Left Shift + Space`
to open the dedicated Pi overlay. Pi is still available from the Shift+Tab
overlay dock, and it can be placed into the main workspace or torn into its own
native window by dragging its `Pi agent` title bar to a workspace edge and
releasing. Focus that bar and press `Ctrl/Cmd+Shift+Enter` for the equivalent
keyboard transfer. The surface launches the actual `pi` CLI in a PTY, not a custom Mesa
chat interface.

Docking Pi into the main workspace replaces the full side pane, normally on
the right, whatever views it currently contains. The document pane and saved
pane width stay intact; a deliberately flipped dock stays on its chosen side.
Full-screen Graph exits so the docked Pi is visible. In an empty workspace Pi
fills the workspace. Explicit drag placement can still stack Pi with other views.

## Token Boundary

Pi does not call a model in the background. Mesa exposes the current vault
location and direct view context only when the user asks for it.

The native global shortcut only opens the dedicated Pi overlay. It does not send
context to a provider or start a model call.

The model-facing system context contains only what the user is directly accessing:

- vault name
- the current document name and vault-relative path
- up to 12 other open document paths, vault-relative only
- center/right pane layout

Mesa does not send the whole vault file list. Mesa sends the current document's
vault-relative path, not its absolute local path or contents. Pi starts in the
selected vault, so normal file operations remain relative to that working
directory. Absolute paths stay in local tool/process context and are not copied
into the model prompt.

## Terminal

Pi is a trusted external process, not a vault sandbox. Before its first launch
for a vault, a native dialog explains full OS file access,
command execution, networking and the absence of Mesa save guarantees. Cancel
creates no process. The Pi toolbar labels the external-process boundary.
Mesa saves an approval with the vault's native approval record in its private
app-data folder on macOS, Windows and Linux, so later launches do not ask
again. Each vault needs its own decision. Cancel is not saved. Removing the vault
from the recent list in the vault menu removes the approval. Terminal session IDs contain 128 OS-random bits;
they are identifiers, not authentication credentials.

In the desktop app, Pi starts in the current vault folder through Mesa's native
PTY layer. On Windows this maps to the platform pseudoconsole path exposed by
the same PTY dependency; on macOS/Linux it uses the native pseudoterminal path.
The frontend renders that terminal protocol with xterm.js, so Pi receives raw
keystrokes, ANSI output, cursor movement, terminal resizing, paste, selection,
and provider setup inside the CLI.

Mesa keeps one live Pi PTY session across every Pi surface: the
floating Pi window (opened by the dedicated shortcut, and reused as the
fallback surface when a feature needs Pi or a native pop-out fails), the
Mesa overlay Pi window, the workspace pane, and the popped-out Pi OS
window. All Pi surfaces render one shared `AgentSurface`
implementation with the same combined title bar (Pi label, terminal status,
research/workspace/browser/close tools), drag-to-move, drag-to-edge tear-off,
keyboard transfer, and named stateful controls — they cannot drift apart.
The workspace host keeps a usable minimum terminal width and height instead of
allowing Pi to collapse into a thin strip. Switching between the in-window
surfaces reattaches the same xterm instance instead of spawning a new Pi
process, because they share one JS module singleton within that window.

Popping Pi out into its own OS window is a different kind of transition: a
Tauri `WebviewWindow` is a separate JS realm, so it can't see that singleton
at all. To avoid silently orphaning the running `pi` process and starting a
second, contextless one, Mesa hands the live session id to the new window
through its launch URL (`openAgentWindow` in `store.ts`); the new window
atomically claims the backend session with `terminal_attach` and reattaches its
own xterm instance to that
same session (`adoptSharedPiSession` in `piSession.ts`) instead of calling
`terminal_start`. Rust retains a bounded output history for each PTY. The new
window subscribes to live output first, requests `terminal_snapshot`, replays
its ordered resize/output timeline, then drains only events with a newer
sequence number. Preserving the grid-size timeline matters for full-screen
terminal UIs: replaying cursor-up/rewrite bytes at only the new window's width
changes line wrapping and leaves stale or duplicated lines. This preserves the
visible conversation without losing or duplicating bytes during the handoff.
Because Rust's `TerminalState` is app-global and terminal output uses authorized native IPC channels
(not per-window), both windows can stay attached to the same live session
during the handoff.

The detached surface is Mesa's complete `AgentSurface`, not a stripped-down
terminal transcript. It keeps the context strip, Deep Research, workspace and
browser controls, the xterm input path, and the exact same injected session
context and extensions. Mesa creates it as a decorated native Tauri
`WebviewWindow` and makes the OS window visible immediately. `AgentSurface`
uses the authoritative vault path in the launch URL to adopt the existing PTY
without waiting for its separate store to finish a full vault scan. The source
surface remains mounted until the child emits `mesa://agent-window-ready`, so a
failed or slow adoption cannot discard the working terminal. On macOS the native traffic-light controls are retained with
an overlay-style title bar and hidden duplicate title; Windows and Linux retain
their ordinary OS window frame. Mesa's Tauri capability explicitly permits the
post-handshake `setFocus`, `close`, and title-bar drag operations; the
`core:window:default` read-only window operations do not authorize those
mutations; the explicit permissions do. Approved-vault editing and workspace
controls have separate capability grants.
Once PTY adoption succeeds, focus and the initial context mirror are
best-effort conveniences: failure cannot close the working child. Native
dock-back is also disarmed until the user presses the Pi drag region and makes
a sustained native drag (at least three move events spanning 80ms). Ordinary
click/focus interaction disarms without movement, and OS startup frame
corrections are ignored even if one exceeds the normal distance threshold.
`Ctrl/Cmd+Shift+Enter` on the focused bar docks the same native surface back
without requiring pointer geometry. In-window floating headers also accept
Arrow movement and Shift+Arrow resize. Escape closes a floating Pi host in the
capture phase and is never forwarded to the terminal as the same keypress.
The ready acknowledgement is broadcast app-wide. If it is delayed or lost,
Mesa keeps both surfaces alive and reports an unconfirmed handoff; it never
closes a visible child on a timer. Only an explicit native creation error is
eligible for automatic child cleanup.

Deep Research can also be torn out from the Pi surface by dragging its own
header. That creates a decorated Mesa native research window which observes
the main renderer's single run. It is a monitoring surface, so it does not
create a second Pi session; the complete-run log export remains available
when the run reaches review or done.
See Tauri's
[WebviewWindow API](https://v2.tauri.app/reference/javascript/api/namespacewebviewwindow/)
and [window customization guide](https://v2.tauri.app/learn/window-customization/).

A live Pi session is never silently restarted just because the workspace
context drifted (the user switched files), and changing files never re-runs
session setup, takes keyboard focus or relaunches a stopped Pi. When Pi exits
or cannot start, the surface shows a status banner with **Restart Pi**; a
restart launches with the current context — relaunching would drop the
conversation and shed any session-scoped launch env a feature injected at
spawn (e.g. Deep Research's read-only write-block). Instead, the main Mesa
renderer publishes the same path-only context shown in the context strip to
the authenticated loopback activity bridge. The bundled `mesa-context`
extension reads it before every agent turn and appends an authoritative
`Current Mesa document` block to that turn's system prompt. If the loopback
bridge is temporarily unavailable, the extension uses the bounded launch
context from `MESA_CONTEXT`. Detached
AgentSurface renderers receive the same typed update over an app-local Tauri
event, so their visible strip follows the main workspace too. The session
restarts only on an explicit feature request (the shared-session restart bridge
in `lib/piSessionBridge.ts`), a vault change, or an app restart.
Mesa serializes Pi startup, awaits the previous Tauri output listener cleanup,
and accepts terminal output only when both the session id and listener
generation match the active shared session. That prevents stale PTY output from
rendering twice into the shared xterm during overlay/workspace switches or
feature-requested restarts.

PTY dimensions have one owner at a time. `terminal_start` assigns the spawning
Mesa window; `terminal_attach` atomically transfers ownership when Pi tears out
or docks back; focus changes reclaim it for the active Mesa surface. Resize
bursts from FitAddon/ResizeObserver/font changes run through a serialized
latest-wins queue, and the native backend ignores resize calls from non-owners.
This prevents two webviews—or two out-of-order async calls—from fighting over
one PTY width and breaking Pi's TUI redraw arithmetic. Snapshot replay is the
one path allowed to resize the grid without telling the PTY, because it is
reproducing the historical timeline; it therefore always reconciles the grid
with the PTY when it finishes, since a real resize can land during the replay
and a later `fit()` cannot detect it.

Every byte Mesa reads from the PTY is decoded through one incremental UTF-8
decoder per session. A read returns whatever the kernel had buffered, so a
multi-byte character routinely straddles two reads; decoding each read on its
own replaced one character with several replacement characters and made the
line wider than Pi wrote it. Pi's redraw then landed a row below its previous
render and left it on screen — text appearing twice, with the first word of a
wrapped line stranded on its own row. Mesa holds an incomplete trailing
sequence back until the next read instead, so the emulator lays out exactly the
columns Pi counted.

Decoded bytes do not go straight out. Each session runs two threads: one reads
the PTY and only *stages* what it decodes, and one emits. Emitting per read
meant a bulk Pi response — a long file dump, a big tool result — became one
`terminal://output` message per ~1 KB. A measured 1.3 MB of output was 1,303
messages in 0.02 s. On Windows every message is work on the app's UI thread
plus a forced repaint, which is enough to bury the message pump and freeze the
window mid-answer.

So the emitter coalesces: bytes that arrive within 8 ms of the last send go out
together, capped at 64 KB per event. Output that arrives after a quiet moment —
your keystroke echo, a single line after a pause — is sent immediately and pays
no delay at all; only bytes arriving inside an already-open window wait, and 8
ms is half a frame. The reader waits only when 1 MiB of decoded output is
already staged ahead of the emitter, which bounds memory without dropping
bytes. Bytes and their order are preserved exactly, and any
output read before a terminal resize is recorded ahead of that resize, which is
what keeps a detached window's replay wrapping lines the way Pi wrote them.

When Pi exits by itself, Mesa sends the last output, then the exit and its
code, and the session ends, so **Restart Pi** starts a new one. On Windows the
terminal's output only ends when Mesa closes the pseudoconsole, so a thread
that waits on the Pi process (no polling) closes it as soon as Pi exits. If the
terminal closes but Pi keeps running, Mesa waits up to one second, then ends Pi
and reports the exit without a code.

Mesa checks the cached Pi executable before each launch, resolves it again
when it is no longer executable, and starts the PTY at the terminal's current columns/rows to avoid a visible resize
round trip during startup.

On Windows, Mesa prefers a real `PATHEXT` launcher (`.exe`, `.com`, `.cmd`,
`.bat`) over a same-name extensionless file, because npm installs can ship Unix-style `pi` scripts beside Windows launch shims. If Mesa resolves
an extensionless Node shebang script it launches it through `node.exe`. It also
reads the `.cmd` wrappers that npm, yarn, pnpm and Pi's own Windows installer
write, and starts the Node script they name directly. Pi's installer wrapper
uses its standalone Node when the installer set one up. Any other wrapper runs
through `cmd.exe`, which cannot start in a vault opened by its network (UNC)
path; open such a vault through a mapped drive letter. `cmd.exe` also acts on
`% ! ^ "` anywhere in a path, and on `& | < >` in a path that has no space
(a path with a space is passed in quotes), so Mesa refuses that route, before
asking for consent, when the temporary folder that holds Mesa's Pi extensions
or any argument would be misread; set `MESA_PI_BIN` to Pi's Node script
instead. The vault folder's own name is not on the command line and is never
a reason to refuse. A `node.exe` beside the script is
used only when it exists.

Pi's `PATH` starts with Pi's own folder, then the inherited `PATH`, then common
install folders as fallbacks, so a common folder never shadows the user's tools.

Mesa does not fake a transcript with styled text. It also does not substitute
Terminal.app, Windows Terminal, cmd.exe, or PowerShell for the detached Pi
surface. Those programs can attach to a byte stream, but they cannot host
Mesa's context strip, Deep Research and browser controls, app state, or
review-before-apply workflow. Mesa therefore owns the one PTY process and
renders it with xterm.js inside a real movable/resizable OS window.

Mesa launches `pi` directly in the current vault folder and passes the launch
values through `MESA_*` environment variables. If Mesa cannot start its
loopback bridge and bundled extensions, it does not start Pi: the activity
extension is what blocks text writes to binary files, so Pi never runs in Mesa
without it. A launch value that contains a NUL character is refused and Pi
does not start: on Windows a NUL ends one environment entry, so the rest could
add variables that override Mesa's own. `MESA_CONTEXT` is a path-only
fallback: Mesa's `mesa-context` extension adds it to the prompt before a turn
only when the live context bridge does not answer.

- `MESA_VAULT_NAME`
- `MESA_VAULT_PATH`
- `MESA_ACTIVE_PATH`
- `MESA_ACTIVE_FILE_PATH`
- `MESA_OPEN_PATHS`
- `MESA_OPEN_FILE_PATHS`
- `MESA_CENTER_VIEW`
- `MESA_RIGHT_VIEWS`
- `MESA_CONTEXT` (bounded launch fallback)

The current document is the document currently selected in Mesa's editor or
preview. The per-turn context names this document explicitly. It does not
include document contents.
The immutable launch values remain useful to tools that read process env, but
the per-turn `mesa-context` block is the model-facing authority after the
workspace changes. When Pi is popped into its own OS window, Mesa carries the
selected file in the launch URL for first paint, then replaces that snapshot
with every main-workspace context update while adopting the already-running
PTY. It never restarts Pi merely to refresh context.

The dedicated shortcut overlay uses one title bar for its title, terminal
status, and controls. While that bar is dragged to a workspace edge Mesa shows
`Release to move outside Mesa`; releasing there opens the native window under
the same grabbed point on the desktop and hands off the live Pi session. No
separate pop-out button is required. The detached Pi surface has real native
window decorations; on macOS its combined Pi bar is also marked with Tauri's
`data-tauri-drag-region` inside the overlay title bar, leaving room for the
native traffic lights. Drag that Pi bar over the main Mesa window and release
to dock it; there is no permanent Dock button.
The focused Pi bar displays `Ctrl/Cmd+Shift+Enter` as the keyboard alternative.

Provider setup belongs inside the terminal workflow the user chooses to run.
Mesa does not maintain a separate provider panel, provider/model setting, or
API-key field for Pi. Provider credentials remain owned by the terminal tool's
own configuration rather than Mesa browser storage or troubleshooting exports.
On upgrade, Mesa removes obsolete provider, model, endpoint, and key fields
from its settings record while retaining unrelated future-version fields.

`Shift+Tab` is reserved for Mesa's overlay. The embedded terminal intercepts
that key before xterm sends it to Pi, so Pi's own Shift+Tab binding is not used
inside Mesa. To rotate Pi's reasoning level while embedded, use `Ctrl+Shift+Tab`
(Control, not Command); xterm.js drops modifiers on Tab, so Mesa synthesizes the
`ESC [ Z` sequence Pi's default `shift+tab` binding reads as a reasoning
rotation. `Alt+Shift+Tab` is also accepted as an alternate. (Windows key
keyboards use the same `Ctrl+Shift+Tab` / `Alt+Shift+Tab` paths.)

## Living-graph reporting (reads *and* writes)

Mesa's graph reacts when Pi touches a note. Writes and creations are visible to
the filesystem watcher, but **reads never touch disk**, so they need a separate
signal. Mesa provides one that works no matter which model or provider Pi is
driving:

- On launch, Mesa starts a **loopback-only** activity server (`127.0.0.1`, fresh
  per-run bearer token) and loads a bundled Pi extension via `--extension`,
  handing it the port and token through `MESA_ACTIVITY_PORT` /
  `MESA_ACTIVITY_TOKEN`.
- The extension listens on Pi's `tool_call` event — the harness-level hook that
  fires for each built-in `read` / `edit` / `write` before it executes,
  regardless of the underlying model — and reports the path and operation to
  that server. Mesa then flickers the node and floats a live preview card.

The extension returns no result, so it can
never block or alter a tool call, and it is a no-op when the `MESA_ACTIVITY_*`
env vars are absent (i.e. when `pi` runs outside Mesa). Nothing leaves the
device — the report never travels beyond loopback. See
[activity-api.md](activity-api.md) for the wire format and the public LAN
endpoint used by other external tools.

## Writes made by Pi are not made by Mesa

Pi is a real native process with the vault as its cwd. Its `write`/`edit`
tools write straight to disk from that external process, whatever the
provider — this is the one write path in Mesa that `persistVerifiedBytes`
(`src/lib/verifiedWrite.ts`) never sees, so none of Mesa's own backup/atomic-
rename/read-back guarantees apply to it.

Text tools can still overwrite concurrent edits or lose recovery versions.
Mesa treats these as external writes, even when the resulting text is valid. For a binary file it is not an edit but destruction.
`write`/`edit`/`apply_patch` carry string content, so reaching disk means a
UTF-8 decode/encode cycle that mangles every byte sequence which isn't valid
UTF-8. On a PDF, one altered byte invalidates the xref table and the document
stops opening.

So Mesa blocks those tools on binary paths. The same pre-execution `tool_call`
hook the activity extension already uses returns `{ block: true, reason }` and
the write never happens. The reason string tells the model the two routes that
do work — a format-aware tool via `bash` (qpdf, ImageMagick, a Python library),
or Mesa's own editor — because without that a capable agent just retries the
same corrupting write. `bash` itself is never blocked, so agent-driven binary
work still functions; only the text-encoder path is closed. Reads are never
blocked either.

Full detail — the blocked extension list, the lockstep contract between the
extension and its tested reference in `src/lib/agent.ts`, and why the previous
snapshot-based safety net was removed — is in
[vault-safety.md](vault-safety.md).

## /goal command

The embedded Pi agent ships with a built-in `/goal` slash command, provided by
a second bundled extension (`mesa-goal.ts`) loaded alongside the activity
extension via Pi's repeatable `--extension` flag.

- `/goal <text>` pins a session goal. It is re-appended to the system prompt on
  every agent turn (so it cannot fade out of the context window) and shown as a
  widget above Pi's editor.
- `/goal` alone shows the current goal.
- `/goal clear` (also `done` / `none` / `off`) removes it.

The goal persists as a custom session entry, so resuming or branching a session
restores the goal that was active at that point in history. The extension is
dependency-free — no imports, no npm packages, no network or filesystem access —
and is compiled into the Mesa binary (`include_str!`), so what ships is exactly
what is code-reviewed in this repo. Nothing is fetched at runtime, which keeps
this path outside the blast radius of npm supply-chain attacks.

## Browser reader

Bare domains navigate over HTTPS; phrases still search. Same-page fragments
scroll within the reader without another fetch, including an address-bar
fragment on initial load. Root theme/language/direction attributes, `noscript`
fallbacks, lazy images and asynchronous CSS patterns survive static reading.
Non-HTML text is shown literally; small JSON responses are indented.
A status notice reports failed or timed-out stylesheets and offers reload.
Mislabeled raster/font responses can use bounded magic-byte recognition; HTML
and untyped SVG are not admitted as subresources. CSS `text/plain` is accepted
only from a final `.css` URL. The reader user agent remains unchanged.

The Pi wing reads public HTTP(S) pages through Mesa's native network broker.
The broker validates literal addresses, checks every resolved address at the
final connection, disables system proxies and rechecks redirects. Responses
are capped at 4 MiB and report truncation.

The viewer sanitizes fetched HTML and renders it in an opaque sandbox. Only
Mesa's fixed navigation bridge runs, authorized by its exact script hash.
Website scripts, forms, nested frames and live remote webviews are unavailable.
Styles, images and fonts load through a cookie-less native subresource broker;
there is no webview DNS path to remote hosts. The text document appears first,
then one styled document replaces it after preparation (at most six seconds
of stylesheet waiting). Relative URLs, authored base URLs and lazy images are
resolved before sanitization. CSS imports are limited to three nested levels
and thirty stylesheets. A page view has at most 400 requests and 48 MiB of
resource bytes, with 6 MiB per image/font and 2 MiB per stylesheet. Resource
tokens belong to one window, expire after ten minutes, and are revoked on
navigation, viewer close or window destruction; at most eight are retained.
The persisted **Text only** toggle skips brokered assets. HTTP error statuses
remain visible. **Open in system browser** opens the current HTTPS URL in
the user's normal browser outside Mesa, including normal scripts/sign-in. The
native opener admits only HTTPS; for a plain-HTTP page Mesa asks before it
opens the HTTPS form of the same address.
Subresource requests can reveal reading activity to the page's CDNs; the page
host already sees the page request. These assets never receive the user's or
Pi's page cookies. JavaScript-only and signed-in pages may not be readable.
The browser demo displays the controls but needs the desktop broker to fetch.

Search and address entry, Back, Forward, Reload and Archive remain available.
Links route through the broker again. Archive uses verified create-only vault
writes under `Web Archives/`; the saved document opens offline.

Pi's `browse(url)` returns native-fetched source data and mirrors navigation
into the reader. Mesa fetches one page at a time; a browse the user cancelled
keeps fetching until its 20-second limit, so the next `browse` waits it out
(bounded, and it stops at once when cancelled) instead of failing. The result carries the page title, up to 40 absolute http(s) links from
`<a href>` and whether the 4 MiB fetch limit cut the page short. `browse_read()` returns the latest fetched source and its age,
not a page-controlled DOM snapshot or proof of what the user saw. User browsing
and Pi browsing retain separate in-memory cookie jars. The reader fetches a page
Pi opened, and links followed from it, with Pi's jar; only addresses the user
enters use the user's jar. Page data is untrusted
and is encoded as evidence rather than instructions or authorization.

## Seeing the current view

The per-turn context names the current document by path only. To see what the
user sees, Pi calls the bundled `mesa_view` tool (in `mesa-context.ts`). It
sends an authenticated `GET /view` to the loopback bridge. Rust asks the main
renderer for one capture (`mesa://view-request`) and waits at most 10 seconds.
The renderer composites the visible `<canvas>` and `<img>` layers of the live
document pane (or the center view when no document is open, but never Pi
itself) into one JPEG of at most 1568 px on the long side. It answers with
`activity_view_respond`, with the image as the raw IPC body. The tool returns
that image to the model as an image block, with the document path and notes.

The image travels in Pi's normal request to the configured provider, so it
works with local, LAN/Tailscale and hosted providers alike. Pi forwards it only
when the model entry in Pi's own `models.json` lists `"image"` in `input`;
otherwise Pi replaces it with a text placeholder.

Captured: rendered PDF pages, images, whiteboards, the graph and other canvas
views. Not captured: embedded frames (saved HTML, the native PDF fallback and
first-paint frame, the browser reader) and video frames. The tool says so in
its notes; for web pages Pi uses `browse_read`, and for text notes it reads the
file. One capture runs at a time; a second concurrent call receives `409`.

## Session and bridge authority

Every terminal operation checks native caller grants. A session ID is not a
credential. Main prepares a random, single-use handoff bound to the new Pi
window label for 30 seconds; successful adoption revokes the prior Pi-window
grant. Output and exit data reach only authorized native IPC channel subscribers. Main retains
control for docking. Destroying the detached window or explicit main reclaim
revokes its grant, including for a later reused window label. Only main has arbitrary native window creation; secondary surfaces use a
native-validated document/panel/research factory that cannot mint main/agent labels. Native launch injects the loopback bearer token, port and
bundled extension arguments; Pi renderers do not receive those credentials.
Normal launcher errors list search categories without home/install prefixes;
troubleshooting exports scrub common local prefixes. Pi itself still has the
OS permissions approved in the external-process consent dialog. If the vault
is removed from Mesa while that dialog is open, **Allow Pi** does not start Pi.
