# Native Acceptance

Native acceptance records observed installation, editing, sync, window behavior,
interruption recovery, and resource use on a named operating system and artifact.
CI and browser fixtures supply different evidence. The record checker validates
completeness and artifact identity; it cannot authenticate the observations.

## Support Matrix

The native acceptance matrix is the list of real desktop targets Mesa promises
to exercise before calling a release healthy.

| Matrix target | Required checks |
| --- | --- |
| Windows 11 current WebView2 | Current Windows install, runtime, firewall, ConPTY/Pi, detached windows, scaling, and sync behavior |
| Windows 10 oldest WebView2 | Oldest supported Windows family with Evergreen WebView2 111 or newer |
| macOS current WKWebView | Current macOS install, universal bundle, Pi, detached windows, gestures, and sync behavior |
| macOS 13.3 oldest WKWebView | Oldest supported macOS family matching Safari/WKWebView 16.4 |
| Linux current WebKitGTK smoke | Build and launch smoke for the lower-priority Linux desktop path |

Every release candidate should have current Windows and current macOS records.
Oldest-supported rows are required before raising or reaffirming the public
support claim. Linux is a smoke target unless the release specifically changes
Linux packaging or WebKitGTK behavior.

## Evidence Boundary

A row is accepted only from the Mesa desktop app running on the named machine
and operating system. These are supporting checks, not native acceptance:

- GitHub Actions builds or uploaded bundles.
- Unit, source-contract, browser-demo, or Node tests.
- A different operating system.
- A source assertion in documentation or code comments.

Keep local records private unless sanitized for release.
They can name local vaults and machines during testing, so write them to a
gitignored path such as `native-acceptance.local.md`.

## Record Template

Generate a fresh local template with:

```bash
npm run acceptance:native-template > native-acceptance.local.md
```

Fill one record per platform/run. Do not edit the generated row names unless
the required workflow changes in this file; the release checks hold the same
names.

Before treating a local record as release evidence, validate that every required
row has a result and evidence:

```bash
npm run acceptance:native-check -- native-acceptance.local.md
```

The checker rejects rows marked passed when their evidence is only CI, browser,
unit-test, source-contract, or another-OS evidence. Those sources remain useful
for diagnosis, but they do not pass native acceptance rows.

## Required Workflows

| Workflow | Required observation |
| --- | --- |
| One-command setup and rerun | Installs missing prerequisites, launches, preserves existing files and settings |
| Interrupted setup or upgrade | Clear failure; rerunning the same command completes without losing local work |
| Edit, rapid tab changes, quit | Every changed note reopens with the final saved bytes |
| OneDrive online-only files (pending) | In a vault inside OneDrive with "Free up space" applied, opening the vault downloads nothing; search reports the online-only count; opening a note downloads and shows it; sync stops with the "available offline" message and changes nothing on either device; "Always keep on this device" lets sync complete |
| iCloud Drive evicted files on macOS (pending) | In a vault inside iCloud Drive with "Optimise Mac Storage" on and files evicted, opening the vault downloads nothing; search reports the online-only count; opening a note downloads and shows it; sync stops with the "available offline" message and changes nothing on either device; "Keep Downloaded" lets sync complete |
| Drive disconnect and reconnect | Failed saves retain edits; failed opens retain the prior workspace; retry succeeds |
| Sleep, wake, and network loss | No duplicate discovery listeners; incomplete sync stays visible and retryable |
| Two-device sync baseline | A real Mac/Windows or oldest/current-platform pair pairs, transfers both directions, restarts, and reruns with no duplicate or missing files |
| Offline third-device sync | A previously paired third device misses changes while offline, returns later, and converges without duplicate, missing, or overwritten files |
| Two-device sync interruption | During real transfer, network loss, peer restart, app quit, sleep/wake, and retry preserve completed files and leave incomplete work visible |
| Sync simultaneous edits | Two devices edit the same text file before syncing; both source versions survive and the conflict review save preserves the reviewed baseline and retained original |
| Sync delete, restore, and rename | Deletes, recovery restores, renames, and rename-plus-edit races preserve user bytes and retract stale local journal intent when restored bytes return |
| Sync certificate change | A peer certificate change stops sync before file data moves, explains the trust problem, and requires deliberate re-trust |
| Interrupted sync journal | A killed or interrupted Mesa instance leaves a journal/report state that retries cleanly without deleting restored files or replaying stale intents |
| Window and keyboard interactions | Native drag/dock, shortcuts, focus, scaling, IME/dead keys, and PDF gestures work on the actual OS |
| Assistive technology and scaling | Keyboard-only use, VoiceOver/Narrator, high DPI, and small displays can reach save, sync, recovery, history, navigation, and PDF controls without overlap or trapped focus |
| Interruption and return flows | After failed save, failed sync, modal close/reopen, app restart, and vault reopen, the same actionable next step remains visible until resolved |
| Long session resources | Repeated document and sync use reaches a stable process-tree memory and CPU plateau |
| Signing, notarization, and OS prompts | Release build identity, permission prompts, and installer warnings are recorded separately from app behavior |
| Hardware acceleration (pending) | Windows 11 and Linux: turning Hardware acceleration off, then restarting, draws every Mesa window (main, document, Pi, tray popover) without GPU compositing (Windows: `edge://gpu`-equivalent check or GPU process absent in Task Manager; Linux: no compositing artefacts on a driver that showed them); turning it on and restarting restores it; the row says a restart is needed until then. macOS on Apple silicon: the row reads Always on with no toggle |
| Silent self-update (pending) | From the previous signed release, the launch check downloads the next one with no dialog, toast, password prompt or installer window; Settings shows progress, then ready; nothing changes on disk until quit; quitting with an unsaved edit saves it first, then installs; Restart to update refuses while Pi runs, else installs and relaunches one Mesa; with Automatic updates off, Check now offers Download and install; the next launch is the new version (MSI, deb and an administrator-owned macOS folder only report the version) |

### Renderer and activity checks within the required workflows

For window interactions, verify that top-level data and unregistered blob
navigation is denied, saved-HTML frames remain usable, and a forced PDF
render-error fallback still displays the open bytes in main and detached
windows. Exact PDF blob grants must disappear on replacement or window close.
For graph activity, run a pinned client against a Receive-mode instance and
verify an activity event reaches the matching note; exercise a `409` during
vault recovery. For interruption flows, kill and restart a synthetic Pi session
and verify only confirmed-dead, non-fresh extension directories are removed,
including a quick restart after the one-minute follow-up sweep.

The Markdown sanitizer matrix, PDF admission tests, TLS example-client tests,
and native navigation/cleanup tests supply regression evidence. They do not
complete these desktop workflow rows or another platform's acceptance.

## Diagnostics

Use the Diagnostics window during long-session and sync runs. Record
process-tree memory, process-tree CPU, process count, resource trend, active
background work, sync state, and the most recent long task.

The process-tree values are partial native resource evidence. Renderer heap and
cache values explain which Mesa-owned surfaces are changing. Neither establishes
whole-app memory coverage by itself.

## Responsiveness and idle targets

These are Mesa product gates for the documented representative Mac and Windows
workload. Record the OS, hardware, workload, sample count, p95, and maximum;
do not treat a browser fixture or CI timing as native evidence.

| Measure | Target |
| --- | --- |
| Input to visible update during background work | p95 ≤ 100 ms |
| Foreground stall during background work | No reproducible stall > 500 ms |
| Warm ordinary note switch | p95 ≤ 200 ms |
| Warm search on the agreed corpus | p95 ≤ 300 ms |
| Repeated mixed-use retained memory after settling | ≤ 50 MiB unexplained increase per identical cycle |
| Idle/minimized app CPU | ≤ 1% of one logical core averaged over five minutes, excluding active sync/research |

Large-file and open exceptions must show visible progress and cancellation.
If a target is not appropriate for the agreed hardware or workload, record the
measured reason and amend this table before changing the grade decision.

Process-tree samples cover Mesa and identified descendants. They do not establish
complete shared WebKit/GPU coverage. A renderer without heap readings cannot
establish a heap plateau. Treat those gaps as incomplete evidence and record
additional OS-level process coverage for a whole-app stability claim. The mixed
workload recorder in Diagnostics adds window-local input timing: collect editing
samples during sync, indexing, PDF operations, and detached-window use, and keep
zero-sample workloads explicitly untested.

## Public release summary

Release records must also name the exact installed package Artifact SHA-256.
Use `npm run acceptance:native-check -- record.local.md --release` to require
every row to pass. The ordinary checker validates record completeness and
may contain failed diagnostic rows; it is not the release gate.
`scripts/release-acceptance.mjs` exports a strict, sanitized matrix tied to the
candidate package hashes and commit. Publication requires this summary after
physical acceptance; CI, another OS, an older build, or a hash alone cannot
stand in for the required observations. See `docs/release.md`.
