# The overlay

Shift+Tab fades a full-screen work layer in over the vault. A dock along the
bottom opens floating windows — **Calendar**, **Search**, **Pi**, **Research**,
**Tasks**, **Scratchpad**, **Whiteboard**, **Gallery**, **Settings** — each
movable, resizable, closable, and resettable. Esc closes the overlay. The dock
is for temporary tools, not permanent chrome. Every dock button reports whether
its window is open. Its icon is decorative; assistive technology receives the
surface name and open/close action instead.

Focused floating-window title bars are also keyboard geometry controls: Arrow
keys move a window and Shift+Arrow resizes it, with the same viewport limits as
dragging. Close controls name the exact surface they close. Pressing the floating
Research title bar also gives it keyboard focus, so its movement and transfer
keys act on that window. When Pi or Deep Research owns the focused transfer bar,
`Ctrl/Cmd+Shift+Enter` tears it out or
docks it back. These shortcuts appear in the focused bar's hint.
The floating Research header keeps its transfer shortcut after docking. Dragging
it to a workspace edge and releasing also separates it into a native window;
an ordinary move or cancelled drag leaves it in the overlay.

Shift+Tab toggles immediately on the first keydown of each physical Tab press
when focus is in a workspace region or the Pi terminal. Inside a dialog
(including the open overlay itself), a text input, a search field, or an
editor, Shift+Tab moves focus backward instead; Escape closes the overlay. The
shortcut stays claimed until Tab is released, so a held Tab cannot immediately
close the overlay when Shift is released first. If the webview misses that Tab
release, the next non-repeat physical Tab press recovers instead of leaving the
overlay shortcut stuck. Releasing either Shift or Tab ends the press; neither
key release can trigger a second toggle.
The overlay focus trap defers this exact chord, so closing uses the same
physical shortcut path as opening. Other Tab presses still cycle focus inside
the overlay.

On desktop startup Mesa explicitly focuses both the native window and the main
webview after its first paint. This keeps renderer-owned shortcuts such as
Shift+Tab and `/` available immediately, even when macOS activates the native
window before its webview has become the first responder. Pi's native global
shortcut is a separate path and does not depend on renderer focus.

When the overlay is already open, Search routes into the overlay's own Search
window rather than opening the main-workspace search modal underneath it. Search
keeps reusable saved-search shortcuts in local browser storage, exposes common
file-type filters, preserves the current text term when a filter is applied,
and explains incomplete or name-only coverage while indexing catches up.
When Deep Research starts from the overlay while Pi is cold, Mesa also opens
the overlay's own Pi window as the bootstrap host instead of starting Pi in a
separate floating surface behind the overlay.

Deep Research opened from Pi starts as a downward composer contained within
the Pi surface, so its controls remain above the dock/footer. After submission,
the live research surface uses the right-side wing. Dragging its header tears
it into a separate decorated Mesa native window; dragging that title bar back
over Mesa docks the research view again. The native view observes the same run
owned by the main Mesa renderer and never starts a second Pi session.
Only one Deep Research presentation is visible: opening it in another host
transfers that same run instead of stacking a duplicate window. Browser
navigation during a run keeps Research open and respects a browser wing the
user closed.

## Where each surface keeps its data

This is the part worth reading before you trust a surface with something.
Mesa's promise is that your content is plain files in the folder you chose —
and it holds for most of the overlay, but not all of it.

| Surface | Lives in | Syncs to your other devices | In search / the graph |
|---|---|---|---|
| Calendar | `calendar.json` at the vault root | yes | — |
| Tasks | checkbox lines in your notes | yes | yes |
| Search, Gallery | reads the vault; Search saves shortcuts in browser storage (`mesa:savedSearches:v1`) | — | — |
| Pi, Research | the vault (notes it writes) | yes | yes |
| **Scratchpad** | vault-scoped local draft; editable daily Markdown document after Save | saved document only | saved document only |
| **Whiteboard** | vault-scoped local draft; editable board JSON document after Save | saved document only | saved document only |
| Window layout | browser storage (`mesa:overlayWins`), stored 250 ms after a move or resize stops, and at once when the overlay or the page closes | no | — |

The Scratchpad and the Whiteboard are scratch space on purpose. They are the
back of an envelope: instant, per-device, no file created in your vault for a
half-thought or a diagram you drew while thinking. The cost is real and worth
stating plainly — that content does not sync, does not appear in search or the
graph, gets no verified-write recovery, and is gone if browser storage for the
app is cleared. Use **Save as vault document** when you want to keep Scratchpad
content. Mesa saves it as the stable editable document
`Scratchpad/YYYY-MM-DD.md`, then reloads that document on the same day; it
syncs, appears in the file tree, and uses normal verified-write recovery.
Whiteboard saves its editable strokes as `Whiteboard/Board.mesa-board.json`.
Mesa reloads that board document, and an older local raster can remain as its
background during the first save. That picture is decoded once and drawn under
each stroke as it is drawn, without flicker (`Whiteboard.test.tsx`). The board document syncs and is recoverable;
PNG export is no longer the persistence format.

Drafts belong to the vault and selected day. Refreshing the file list does not
reload a live draft. Delayed reads preserve newer typing; closing and reopening
during a save preserves subsequent edits. Closing Whiteboard during a stroke
retains the partial stroke. Undo stroke removes the last stroke. A save checks
the original disk baseline and vault session, so another editor or sync cannot
silently be overwritten. A conflicting save keeps the local draft and reports
the conflict.
Local draft records use `mesa:overlay-draft:*`, keyed by vault and document.
Existing `mesa:scratch:<date>` and `mesa:whiteboard` values are read as legacy
drafts when no scoped record exists; original legacy storage is retained.

### When storage runs out

Browser storage is one shared, finite budget for the whole app. Mesa does two
things so a scratch surface can never quietly cost you something:

- **A failed save is visible.** If a write does not stick, the surface says so
  instead of accepting the keystroke and dropping it. The content stays on
  screen; what you are being told is that it will not survive a relaunch. The
  remedy is in the message: clear the whiteboard, clear an old scratchpad day,
  or move the content into a note.
- **One surface cannot evict the app's own state.** A single entry is capped
  well below the origin quota, so an ever-growing whiteboard can never crowd
  out your settings, your theme, or your recent-vault list. An oversized write
  is refused, and the last good version stays intact.

The rules live in `src/lib/localNotes.ts` and are pinned by
`src/lib/localNotes.test.ts`, including the quota-error spellings that differ
across WebView2 (Windows), WKWebView (macOS), and WebKitGTK (Linux).

## Calendar

Day / week / month / year views with holiday and event banners. Events are
stored in `calendar.json` at the vault root, so they travel with the vault and
sync like any other file. Keyboard behavior is documented in
[keyboard-navigation.md](keyboard-navigation.md).

## Gallery

A grid of every image in the vault, read live from the current scan. It stores
nothing of its own.

## Pi and Research

The overlay's Pi window renders the same single Pi session as every other Mesa
surface — never a second process. See [pi-agent.md](pi-agent.md) and
[deep-research.md](deep-research.md).

Calendar month grids expose weekday headers and dates inside real ARIA rows.
Arrow keys move by day or week; Home and End move to the row edges. Outside-month
dates remain readable, and the current date uses a contrasting filled marker.
