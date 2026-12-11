# NGTM Design Language

Living document. Every UI chunk routes through this file; if a chunk introduces a new pattern,
the pattern gets written here first. Owner directive (2026-12-11): act as the UX expert — basic
affordances are never optional, and the design language is embedded in the design, not bolted on.

## 1. Principles

1. **Identity at a glance.** Every process row carries its app's icon; groups carry expand
   state; resource states (efficiency mode, suspended) carry glyphs. Text-only rows are a
   regression, never a feature.
2. **Every action one click or one key away.** Persistent toolbar for primary actions
   (Run new task, End task, Efficiency mode), context menu for row actions, keyboard for the
   rest. Menu-only primary actions are a discoverability failure.
3. **Affordances are always visible when they apply.** Scrollbars when content overflows,
   sort carets on the active column, resize cursors on column boundaries, hover/press states on
   everything interactive. Nothing is discoverable only by accident.
4. **Stable identity under live updates.** Values update in place; list order changes only when
   the user changes the sort. Live numeric sorts reorder on tick — that is expected and
   acknowledged, but never reorder on unrelated ticks.
5. **Density with respect.** 32px rows (BASE density), 30px controls, 24px compact headers.
   Hit targets never below 24px in either axis.
6. **Motion is feedback, never decoration.** Hover 120ms, press 90ms, menus/popovers 150ms
   ease-out. No idle animation anywhere.

## 2. Token layers (`ngtm-ui/src/tokens.rs`)

| Layer | Contents | Status |
|---|---|---|
| Color roles | 19 semantic roles (window/sheet/card/overlay/scrim, text×4, line×2, accent+accent_hover+wash, chart palette×7) | done |
| Type scale | window title / page title / body / secondary / caption | done |
| Spacing | S2…S32 | done |
| Heights | CTRL_LG/MD/SM/XS (32/30/26/24), density rows (26/28/32/38) | done |
| Radii | R4 / R8 / R12 / FULL | done |
| **Icons** | 16 / 20 / 24 grid; 1px stroke optical weight at 16px | new (this doc) |
| **Motion** | durations + easings per Principle 6 | new |
| **Z-layers** | content 0, sticky chrome 10, menu 100, dialog 200, tooltip 300 | new |
| **Focus ring** | 2px accent at 60% outside the control, R8-following | new |
| **Column widths** | per-tab initial widths (design-language §5); minimums 40–140; max is dynamic (viewport − chrome − other minimums) | new |

Tokens are plain `u32` colors + `f32` sizes: they map 1:1 to gpui `rgb()`/`px()` today and to
egui `Color32`/`fe` if the R9 pivot ever happens. Toolkit-agnostic rule stands.

## 3. Component ladder

Everything composes upward; no page reaches for raw gpui primitives when a rung exists.

- **Primitives:** `icon` (svg glyph), `button`, `text-input`, `menu` (floating panel + items +
  separators), `caret` (expand/sort), `col-handle` (resize boundary), `list-row`, `dialog`.
  State matrix per primitive: rest / hover / pressed / selected / disabled / focus-visible.
- **Composites:** `sidebar` (nav + icons + settings), `top-bar` (search pill), `toolbar`
  (page title + primary actions), `column-header` (sortable/resizable), `status-bar`,
  `scrollbar`.
- **Pages:** Processes, Performance, Startup, Services, Details, Users — each composes the
  ladder only.

**Toolbar placement (landed 2.4b):** the persistent toolbar lives in the **top bar's trailing
slot** (right side; the search pill centers in the space left of it, so the two never collide at
any width). A separate toolbar row was rejected: it would add ~40px of chrome above an already
compact list for two buttons. Primary actions today: **Run new task** (opens the dialog) and
**End task** (selection-gated, disabled-look without one). **Efficiency mode stays
context-menu-only** until the EcoQoS readback works (broken on build 26100 — 2.4a finding):
a toolbar toggle could not show trustworthy state, and a toggle that lies is worse than no
toggle. Revisit when `GetProcessInformation(ProcessPowerThrottling)` is queryable.

**Dialog pattern (landed 2.4b, "Run new task"):** floating panel (overlay surface, R12, elevated
shadow) centered over a full-window dismiss layer — the context-menu pattern reused, geometry-
checked dismiss (no stop_propagation). Rows carry explicit heights from named constants so the
estimated panel height (placement + dismiss rect) can never drift from layout. The dialog owns
the keyboard while open (§6). Primary button: accent surface + `accent_hover` under pointer,
disabled-look (card surface, disabled text) when the command line is blank. Failed submits keep
the dialog open with a danger-colored error line (fix-in-place, TM behavior).

**Performance page (landed 2.5):** stacked fixed-height metric cards (CPU / Memory / Disk /
Network) — caption title + big current value on one row, sub-caption under it, then a 48px
sparkline from the sampler ring buffer (≤120 samples ≈ 2 minutes at the 1 Hz visible tick). Line
language: CPU accent + wash fill, Memory blue + wash fill, Disk violet + wash, Network **two
unfilled lines** (Rx accent / Tx blue — overlapping area fills would muddy). The scaling math is
pure and unit-tested (`performance::spark_points`): x spans the full width, y auto-scales with
10% headroom (CPU pinned to 0–100, Memory to total), overflow clamps to the top edge, and empty
or all-zero history flattens to a bottom line. Units follow the data layer: disk **MiB/s**, net
**Mb/s** (bits-based), memory banded MiB/GiB. Empty history renders em-dash headlines — never a
panic (R6). The scroll wrapper reuses the Processes-page pattern (flex_1 + min_h(0) + id-bearing
`overflow_y_scroll` — gpui 0.3 only exposes the scroll overflow methods on `Stateful<Div>`).

**Startup page (landed 2.6a):** one-shot snapshot from the platform (`list_startup_apps`),
re-fetched on **every nav activation** (the registry can change while the app runs; the call is
a handful of keys + two folder listings). TM-style fixed columns **[Name | Status | Command]**:
name = FileDescription when known, else the source name (parity with the Processes page); status
= "Disabled" only when StartupApproved says so (no blob = enabled by default); command dimmed.
Row derivation is pure + unit-tested: icon/friendly-name qualification = **absolute + existing**
exe (relative paths would resolve against the GUI app's CWD — meaningless; `%var%` commands stay
unresolved until environment expansion lands). Icons reuse the Processes worker via
`IconKey::Path` (same reserved-slot, no-jump rule). **2.9:** full column machinery — sortable
headers, drag-resize strips, autofit, refit (the Command column is the flexible one; the icon
slot is reserved chrome).

**Services page (landed 2.6b):** one-shot SCM snapshot (`list_services`), re-fetched on **every
nav activation and after every action reply** (an action changes the state by definition).
TM-style columns **[Name | PID | Status | Startup type]**: Name = localized display name (the SCM
key name stays internal — it's what actions take), PID shows an em-dash when the service has no
process, Status is bright for Running / secondary for Stopped / tertiary for pending + unknown,
Startup type dims when Disabled. Selection uses the same accent-wash highlight as Processes rows.
Actions are **text-only Start/Stop/Restart toolbar buttons** gated by the selected service's
state (Running → Stop + Restart, Stopped → Start only, Paused → Stop + Restart, pending/unknown
offer nothing — the End-task disabled-look rule applies). Every SCM call runs on a dedicated
worker thread (`StartService` / `ControlService` can block for seconds); the status bar shows an
optimistic line ("Starting X…") that the reply resolves, and failures surface mapped Win32
messages (e.g. 1060). **Restart (landed 2.8)** is stop-then-start with the same state-poll
outcomes (TM semantics: enabled for Running + Paused; a stop-then-start race surfaces as the
SCM's own mapped error, no retry/backoff in v1). Remaining honest v1 deltas: context menu
deferred (the existing menu is pid-keyed), on-demand UAC deferred (the app runs non-elevated —
access-denied surfaces as a mapped error).

**Details page (landed 2.6c):** activation-time snapshot of the **selected** process (shared
Processes selection): the latest per-tick row (threads, CPU ticks, ppid, working set, private
bytes) merged with on-demand extras (command line via `NtQueryInformationProcess` class 60,
handle count) + exe path. Field list **[label | value]**: Command line / Path / Parent / CPU
time / Memory (working set) / Memory (private) / Handles / Threads — missing fields render an
em-dash (R6), a selection that vanished from the table renders a pid header + caption + em-dashes
(never a failed page). CPU time formatting is pure + tested ("12.3s" under a minute, "H:MM:SS"
above); memory reuses the Processes column formatter (single source). Honest v1 delta: the sheet
is **not live** — it re-snapshots on every nav activation; the Processes page stays the live
surface (a process that exits while the sheet is open keeps its last snapshot until you switch
away and back).

**Users page (landed 2.7a):** one row per terminal-services session —
**[User | Session | Status | Processes | CPU | Mem]** — from an activation-time snapshot
(`list_sessions` via wtsapi32, re-fetched on every nav activation like the other pages). Session
state maps to label + brightness in one pure function (Active/Connected bright; Disconnected /
Listen / Down / Idle / Unknown secondary); an unassigned session shows `(no user)`. Per-session
aggregates (count, CPU sum, working-set sum) are pure + unit-tested, fed by the retained
per-pid CPU map from the last Processes frame — the `session_of_pid` cost (~0.5 ms/call) that
was rejected for the per-tick path in 1.5c is fine once per activation. Memory reuses the
Processes formatter. Honest v1 deltas: rows are **per session**, not TM's per-user expandable
trees (a typical desktop box has one console session); processes whose session isn't enumerated
(e.g. session-0 services) are counted nowhere — the Sessions column is the scope; no row
selection (no page actions yet).

**Shell — tray + global hotkey (landed 2.7b):** the app can be summoned from anywhere:
**Ctrl+Alt+T** (global hotkey, registered with `MOD_NOREPEAT`) or double-click on the tray
icon; right-click offers **Show / Exit**. Architecture: gpui 0.3 has no raw message hook on
Windows and `PlatformWindow::activate()` is a no-op there — so the shell is a self-contained
hidden Win32 window on a dedicated `ngtm-shell` thread with its own message pump. Show/raise
runs **on the shell thread** (the thread that received the summoning input), which satisfies
Windows foreground rules without tricks; only "was summoned" notes and Exit cross into the UI.
The tray icon is **drawn in code** — no .ico resource: charcoal rounded tile + accent pulse
line (the app's own brand tokens), 32px, pure pixel math (unit-tested) + GDI assembly. The
main window's HWND comes from gpui's `HasWindowHandle` impl. R6 everywhere: a taken hotkey
degrades to tray-only, icon failure means no tray icon, shell failure means no shell — the app
never crashes over it. **2.7c lifecycle polish:** the window title is set via `SetWindowTextW`
from the window init (gpui's `WindowOptions` has no title field; one constant — `NGTM`).
**Hide-to-tray (`1c0be82`):** X / Alt+F4 hides the window to the tray instead of quitting —
gpui's `on_window_should_close` vetoes the close (false → the window lives; verified against
gpui-0.3 source that shutdown destroys windows via `windows.clear → Drop → DestroyWindow` with
no WM_CLOSE, so the quit path is unaffected). The app stays resident (sampler slows to 5 s ticks
via the existing `Sampler::set_visible`) and Ctrl+Alt+T / tray double-click / Show always bring
it back. **Exit-from-tray is the only full-quit path** — gpui then runs `on_app_quit` handlers
before the process exits and the shutdown is bounded-blocking, so NIM_DELETE lands first (no
ghost icon). Honest v1 deltas: the tooltip text
is a constant; no single-instance guard yet (a second instance degrades to tray-only per R6).

## 4. Iconography

- **Chrome/nav/toolbar glyphs:** hand-drawn SVG geometry via `gpui::svg()` — clean-room by
  construction (we draw the paths; no reference-app assets, no glyph-table guessing). Simple
  geometric forms, 16px optical grid, 1px strokes, `currentColor`-style theming via fill color
  passed per use.
- **Process identity icons:** extracted from the OS per executable (shell icon extraction,
  cached by exe path, off the sampling tick path). Extraction failure leaves the **reserved
  empty slot** (no generic glyph in v1 — revisit only if the owner asks). This is the single
  most important scanability feature on the list.
- **Status glyphs:** efficiency leaf, suspended/paused marker — small (12-14px), single-color,
  right-aligned in a status slot. **Deferred (2.4c pass):** both need a reliable per-row state
  source — the EcoQoS readback is broken on build 26100 (2.4a) and no suspended-state query is
  implemented yet; a glyph that can't know the state is worse than no glyph. The `icons` module
  ships the drawing pipeline now; glyphs land with their state sources.

**Glyph pipeline (landed 2.4c):** `ngtm-ui/src/icons.rs` — hand-drawn geometry on a 16px grid
(`PathBuilder` + `canvas` + `window.paint_path`; gpui 0.3 has no `svg()` helper), 1px stroke
optical weight, filled only for play/bolt forms, monochrome with the color passed per use.
Nav sections and toolbar buttons carry glyphs; every glyph is build-tested (all sizes, offset
shifts the geometry, none empty).

**App identity icons (landed 2.4c pass 2):** platform `app_icons.rs` — pid → exe path
(`QueryFullProcessImageNameW`) → shell icon (`SHGetFileInfoW`, `SHGFI_ICON | SHGFI_SMALLICON` —
the 16px list icon) → `GetIconInfo` → color bitmap via `GetDIBits` (32bpp top-down DIB) →
RGBA. **Build-26100 finding (verified empirically):** `GetDIBits` with a NULL hdc fails with
ERROR_INVALID_PARAMETER (87) even for BI_RGB — a real DC is required. Results cache per
lowercased **exe path** (a hundred Chrome tabs cost one extraction); failures cache `None` so a
doomed lookup is never retried. Encoding is dependency-free: top-down 32bpp BMP (gpui decodes
via the `image` crate, whose `bmp` feature gpui enables). UI side: a dedicated **icon worker
thread** owns all GDI work (the UI thread never blocks on it); the frame pump requests missing
icons for process rows and collects replies; every row reserves a fixed 16px + 6px slot inside
the name cell (column geometry, autofit, and overflow math untouched — the fit counts the
slot). The icon cache prunes to live pids every frame: pids get reused, and a stale entry would
permanently show the previous owner's icon. **Owner naming rule:** with an icon and no friendly
name, drop the exe extension from the display ("cmd", not "cmd.exe") — `row_label()` is the
single source shared by the row renderer and the autofit measurer so they cannot diverge.

## 5. Column interaction spec (all list tabs, 2.9)

Every tabular tab — Processes, Startup, Services, Users — carries the same machinery (owner
request 2026-12-11). The shared, pure rules live in `ngtm-ui/src/cols.rs`; the Processes page
keeps an inline copy of its row chrome (caret zone, tree indent) but delegates its sort cycle
to the shared rule, so the behavior has one source.

- **Sort:** click a header cell to cycle **up → down → default** (▲/▼ caret + brightened
  label on the active column; a third click restores the natural/enumeration order). Clicking
  a different column starts it ascending. Rows resort from a natural-order snapshot (stable
  sort — ties keep enumeration order) and the sort survives page reloads. Processes applies
  sorting *within* groups: app siblings at each tree level (roots sort by their own key,
  members follow), background flat.
- **Resize:** 7px boundary strips between columns (cursor: col-resize; the generous grab
  target is an owner request — +2px/side over the original 3px). Dragging a strip resizes the
  column to its **left** and shifts the columns right of it over (TM semantics); max per
  column is dynamic — viewport minus chrome and every other column's minimum. Minimums: 120
  for text columns, 40–80 for the short ones (per-tab constants). **Double-click** a strip to
  auto-fit that column to its widest content (real text metrics + 4px buffer, clamped into
  [min, viewport max]).
- **Refit on window resize:** the flexible column (Processes/Services/Users: Name/User;
  Startup: Command) absorbs slack and deficit first; only when it bottoms out do the other
  columns squeeze, proportional to their headroom above minimum. Manual widths of the fixed
  columns survive until the window size changes.
- **Overflow:** when even all-minimums exceed the viewport, a horizontal scrollbar appears
  (shared per-tab scroll offset; the full-window drag catcher applies column/thumb drags to
  the active page).
- **Alignment:** header cells and row cells share identical widths and 7px boundary spacers —
  pixel-aligned columns are non-negotiable. Headers are fixed (outside the row scroll); rows
  scroll vertically beneath them; every interactive cell carries an id (hover invalidation).
- **Hover:** every header cell and row gets the wash under the pointer (owner rule: feedback
  never waits on data refresh).

## 6. Keyboard map

| Key | Action |
|---|---|
| any printable | search (gated while a menu/dialog is open) |
| Esc | close menu → clear search |
| Delete / Del | End task on selection (tree-aware for apps) |
| ↑ / ↓ | move selection (planned, 2.4c) |
| Enter | open row context (planned) |

**Global (2.7b, outside the app):** Ctrl+Alt+T summons NGTM from anywhere on the desktop
(shown + raised by the shell thread; status line notes the summon). Registered per-process;
when another program already owns it, the app degrades to tray-only (R6).

**While the Run-new-task dialog is open** (2.4b) the dialog owns the keyboard: printable chars /
backspace / ←→ / Home / End edit the command line (caret included), **Enter** runs,
**Esc** cancels. Search typing stays gated off.

## 7. Framework decision (the remainder of the build)

- **Rendering stays gpui 0.3** (owner decision 2026-12-10, R9): footprint proven (~60-75 MB
  idle WS, 9.8 MB exe), live-update pump proven, headless input-simulation harness proven.
  The egui-fallback scaffolding (toolkit-agnostic tokens + data layer) stays in place.
- **The "framework" for the remainder is the component ladder above**, not a new rendering
  framework: tokens → primitives → composites → pages. Every remaining page (Performance,
  Startup, Services, Details, Users) and every remaining interaction (carets, toolbar, dialog,
  graphs) is built as ladder rungs, so pages stay thin and the design language stays embedded.
- **Verification standard (owner directive):** every chunk lands with behavior tests — headless
  gpui input simulation where the behavior is interactive, pure-function tests where it is data
  math, runtime smoke before reporting GUI work done. "It compiles" is never the checkpoint.
