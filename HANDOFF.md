# NGTM — Handoff

## Current state (2026-12-11)

- **Session 2026-12-11 (afternoon, owner awake):** owner visual pass on the scrollbar build
  closed with "Looks good" (15:46 UTC). Owner directive (15:48 UTC): **"Keep going until
  you're ready to start 3.4"** — working the Phase 2c polish queue (Details live-refresh ✅
  `2662f23` → Services context menu ✅ `53748e6` → svchost service name ✅ `864bf01` →
  on-demand UAC ✅ `b11efec` → Disk column),
  then 3.1 themes, stopping at 3.4's starting line to report (3.4 needs owner input:
  benchmark methodology, TM baseline confirmation, Process Explorer availability). Release
  rebuild + schtasks relaunch + smoke at the end of the polish queue and after 3.1 (natural
  checkpoints); owner instance stays on the current build between them.

- **Overnight session (owner asleep ~06:50 UTC, autonomy granted, ~6h window):** building
  toward the final vision solo; defer-not-block on anything owner-input; per-chunk commits.
  Landed: **2.4b Run new task** (`1beb3d1`) + **2.4c pass 1 glyph icons** (`3da6035`) +
  **2.5 Performance page** (`3a84429`) + **app identity icons** (`ce75e80`) + **2.6a Startup
  page** (`d75b29a`) + **2.6b Services page** (`754d6c2`) + **2.6c Details page** (`0659ad6`) +
  **2.7a Users page** (`0956f5e`) + **2.7b tray + global hotkey** (`663d860`) + **2.7c title
  + ghost-free tray retirement** (`6dc348f`) + **2.8 Services Restart** (`049870c`) +
  **hide-to-tray fix** (`1c0be82`) + **2.9 column machinery on all tabs** (`c18a863`) +
  **visible scrollbars on every page + scroll-extent fix** (`3ca9d8e`). Suite
  180/7 green. **Phase 2 UI pages complete + summonable.** Clean-exit
  mystery CLOSED by owner ("don't hunt") — operational note: owner-delivered instances must be
  launched **detached** (schtasks one-shot task); Start-Process children of exec sessions get
  reaped when the session ends (verified: detached instance survives, session children vanish
  clean — no crash artifacts either way). **Current instance: none** — pid 15080 (scrollbar
  build `3ca9d8e`) exited cleanly around 16:2x UTC (0 stderr bytes, no Application-error event;
  almost certainly the owner exiting from the tray). It will be relaunched detached (schtasks)
  on the next release build. Predecessor 7456 (2.9 build) was already closed when
  this build landed.

- **Phase:** 2 — UI shell. Phase 1 data layer COMPLETE (1.1–1.5c); **2.1 bootstrap + 2.2a tokens
  done**. Owner decision 2026-12-10: **keep GPUI, leave egui-fallback scaffolding**.
- **Commits:** `1aeb7ad` (docs) · `faf8596` (scaffold + 1.1 spike) · `078659e` (docs) ·
  `e34b173` (1.2 memory column) · `b72d0ae` (1.5a services, worker) · `f86f7f5` (docs) ·
  `272356a` (1.1b NT spike, gated off) · `3fa5129` (docs) · `1ddf8b1` (1.3 system counters) ·
  `48e43ee` (1.4a tree + grouping) · `2ef9f22` (docs) · `8dd20fc` (1.5b startup apps, worker) ·
  `25975f1` (1.4b sampler) · `a8ff6b4` (docs) · `13dd68a` (1.5c sessions, worker) · `db924e2`
  (docs) · `d380007` (2.1 bootstrap + footprint gate) · `6016302` (2.2a tokens) · `ad34c95`
  (scrollbar) · `b21b307` (sortable/resizable columns) · `23d0565` (docs) · `95bee7a`
  (TM-style grouping + owner interaction batch) · `7dbbcf0` (docs) · `7201aee`
  (nav labels + collapsible sections) · `da9b00f` (docs) · `29f2fec`
  (hover repaint immediate — id fix) · `29b1b5d` (docs) · `f072a14`
  (tiny-window resize crash fixed) · `e9efb4b` (docs) · `6232d52`
  (friendly process names) · `9b3707b` (truncate long labels) · `7efdd80` (docs) ·
  `d22fb7c` (double-click column auto-fit) · `6061cd7` (columns refit to window width on
  resize) · `37f0e19` (wider 7px column-resize grab target) · `ec26633` (Mem one-decimal
  below 10 MiB) · `b69ff89` (adaptive Mem precision — no false 0) · `29834ad`
  (NT bulk path primary — protected processes show real memory/CPU) · `0beb065` (docs) ·
  **`1beb3d1`** (2.4b Run new task — dialog + persistent toolbar) · `3da6035` (2.4c pass 1
  glyph icons) · `d97e02f` (docs) · `3a84429` (2.5 Performance page) · `ce75e80` (app
  identity icons) · **`d75b29a`** (2.6a Startup page) · **`754d6c2`** (2.6b Services page) ·
  **`0659ad6`** (2.6c Details page) · **`0956f5e`** (2.7a Users page) · `663d860` (2.7b tray
  + global hotkey) · `5ad2ccf` (docs 2.7a+2.7b) · `6dc348f` (2.7c title + ghost-free tray) ·
  `f1b2246` (docs 2.7c) · `049870c` (2.8 Services Restart) · `1c0be82` (hide-to-tray fix) ·
  `ee16ffa` (docs hide-to-tray) · `c18a863` (2.9 column machinery on all tabs) · `8094971`
  (test: render-level 2.9 coverage) · `4329bc5` (docs suite counts) · **`3ca9d8e`** (visible
  scrollbars on every page + scroll-extent fix) · `991d1da` (docs scrollbar state) ·
  `6795046` (docs plan-board hygiene) · `2662f23` (2.c1 Details live-refresh) ·
  **`53748e6`** (2.c2 Services context menu) · `767611b` (docs 2.c2) · `864bf01` (2.c3 svchost
  hosted-service name) · `9473b3c` (docs 2.c3) · **`b11efec`** (2.c4 on-demand UAC — current).
- **Builds/tests:** `cargo test --workspace` → **193 passed, 7 ignored** (19 core, 49 platform,
  127 ui lib, 2 app, 3 scroll_probe), zero warnings. The 7 ignored: the NT offset-discovery probe
  (re-derive only on a Windows layout shift), `nt_matches_toolhelp_baseline` (AV-crashes on
  this harness — known), the real-launch smoke (`launch_smoke_direct_creates_process`;
  verified once at 2.4b), the live explorer icon check (verified once at `ce75e80`), the
  Details live probe (`details_live_reads_foreign_child_command_line`; verified once at
  `0659ad6`), and the two 2.7b shell probes (`shell_live_spawns_and_shuts_down` +
  `hotkey_probe_running_app_holds_ctrl_alt_t`; both verified once at `663d860` — the hotkey
  probe registers Ctrl+Alt+T from a FOREIGN process and must fail 1409 while the app holds it). Release bench (212 procs, NT bulk +
  EnumWindows): **tick p50 ~3.4 ms / p99 ~3.9 ms** (Toolhelp era was ~3.5–3.8 / ~3.9–4.2).
  Session lookups are on-demand (per-tick ProcessIdToSessionId cost ~0.5 ms — rejected in
  1.5c review). The NT bulk path (1.1b) is now **primary and verified** (`29834ad`): record
  layout decoded empirically for build 26100, guarded by a startup self-check that falls back
  to Toolhelp on any mismatch (R3).
- **What exists:** workspace (`ngtm-core/platform/ui/app`); `snapshot_processes()` (NT bulk
  record decode + per-process IO/friendly-name extras + EnumWindows visibility; Toolhelp
  fallback); `sample_system()` (CPU/mem/network); `list_services()`/start/stop;
  `list_startup_apps()`; `list_sessions()` + `session_of_pid()`; `terminate_process`/`set_efficiency_mode`;
  `run_new_task()` (CreateProcessW / ShellExecuteW runas); `app_icon_for_pid`/`encode_bmp32`
  (shell-icon extraction → 32bpp BMP, exe-path cache); `Sampler` (adaptive tick +
  ring-buffer history); `ngtm-core` delta math + process tree/grouping; `ngtm-ui::run()` GPUI
  window (dark charcoal) with the live Processes page (grouping, sort/resize columns,
  virtualization, context menu, search) + persistent toolbar (Run new task dialog / End task) +
  Performance page (sparkline cards from the ring buffer) + app identity icons (worker thread,
  reserved row slot, extension-drop naming rule) + Startup page (activation-time snapshot,
  Name/Status/Command columns) + Services page (SCM snapshot, click selection, text-only
  Start/Stop toolbar gated by selected state, dedicated SCM worker thread, optimistic status
  line with mapped Win32 errors) + Details page (selected-process sheet: command line via
  NtQueryInformationProcess class 60, CPU time, handles, threads; **live per-frame refresh
  while open** (`2662f23`), vanished-selection graceful) + Users page (per-session rows with
  aggregated CPU/Mem) +
  **all four list tabs share the chunk-2.9 column machinery** (`cols.rs`: three-state sort
  cycle, boundary drag resize + shift, double-click autofit, viewport refit, h-scrollbar
  fallback; Processes keeps its inline copy — its caret zone/tree indent are special — and
  delegates its sort cycle to the shared rule) +
  shell (Ctrl+Alt+T global hotkey + code-drawn tray icon + Show/Exit menu on a dedicated
  `ngtm-shell` thread);
  `ngtm.exe` CLI (`--list`, `--watch`, `--bench`, `--sys`, `--tree`, `--hist`, `--ui`).
- **2.1 footprint gate (R9 — flagged to owner):** release exe **9.7 MB** (≤20 target ✅). Idle GUI:
  **WS 59–66 MB, private commit ~130 MB, 66 threads, ~620 handles** — bare gpui spike identical →
  framework baseline, no feature trims. ✗ vs ≤40 MB internal target; likely still below TM
  (TM not launchable in this env — compare in 3.4). Owner decision pending: keep GPUI vs egui
  fallback. Proceeding with GPUI (approved stack, matches Arke) unless redirected.
- **GPUI API notes (0.3.0, verified):** bootstrap = `gpui_platform::application().run(|cx| {
  cx.open_window(WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)),
  ..Default::default() }, init).detach_and_log_err(cx); cx.activate(true); })`. `WindowOptions`
  has NO title field (title deferred to 2.2/2.7); `div().size_full()` + `.text_size(px(N))` work;
  examples live in the registry src (`gpui-0.3.0/examples/`). Renderer: D3D11
  (`gpui_renderer_d3d11`); gpui pulls the `windows` 0.62 crate ecosystem (coexists with our
  windows-sys 0.61).
- **GPUI 0.3.0 API map (verified the hard way — examples in the registry ship are VERSION-SKEWED,
  trust the lib src):**
  - Entity creation: `cx.new(|cx| ...)` via the **`AppContext`** trait (prelude exports it as `_`).
  - `Div` has **no fluent `on_click`** — that's `StatefulInteractiveElement` only. Use
    `InteractiveElement::on_mouse_down(MouseButton::Left, listener)` (fluent, consumes self).
  - `on_key_down`/`track_focus`/`hover`/`id` are on `InteractiveElement`; style methods
    (`bg`, `text_size`, `overflow_y_scroll`...) on `Styled`. `prelude::*` covers all + `Render`.
  - **`.id()` CHANGES THE TYPE: `Div` → `Stateful<Div>`** (functions returning `gpui::Div`
    must widen to `gpui::Stateful<gpui::Div>`; fluent chains still work — `Stateful<E>` impls
    `Styled` + `InteractiveElement`).
  - **HOVER INVALIDATION REQUIRES AN ELEMENT ID (root-caused `29f2fec`):** gpui 0.3 only
    allocates element state for id-bearing elements. An id-less `div().hover(...)` registers
    the hover listener but `hover_state == None` → hover transitions never `cx.notify` → the
    window stays clean → the highlight only paints at the next frame some OTHER source demands
    (looked like "1–2 s refresh lag"). Wheel scroll looked fine because its listener notifies
    unconditionally on offset change. **Rule: every interactive div gets an explicit unique
    `.id(...)`** (rows use `("row", pid)` — sibling ids must be distinct or element state
    collides). Verified headlessly: `hover_repaint_tests` in processes.rs (cfg(test) render
    counter + `simulate_mouse_move` sweep; the harness does NOT register the frame pump, so a
    repaint can only come from the interaction itself).
  - **Production frame loop on Windows (verified gpui_platform_windows src):** the vsync thread
    re-invalidates every window each vsync → WM_PAINT → `request_frame` callback; gpui draws
    when `invalidator.is_dirty()`. `PlatformWindow::schedule_frame` is a no-op default and
    `frame_waker()` returns `None` on Windows — `on_next_frame` rides the vsync invalidation,
    it does not create its own frame source. Implication: any invalidation paints within one
    vsync (~16 ms); interaction repaints are vsync-bound, not sampler-bound.
  - **`App::spawn` needs unstable `AsyncFnOnce` (async closures) — unusable from stable Rust.**
    (2026-12-11: possibly stale — `async_fn_in_trait` stabilized in Rust 1.85 and we're on 1.100;
    re-verify empirically before planning an async pump replacement.)
    For main-thread periodic work use **`Window::on_next_frame(callback)`** (public, stable):
    callback gets `(&mut Window, &mut App)`, runs after the frame, re-schedule inside to pump.
    The Processes page rides this (`schedule_frame_pump`): poll `sampler.try_recv()` per frame,
    repaint only on change. Idle pump cost ≈ µs/frame.
  - **No raw message hook + `PlatformWindow::activate()` is a no-op on Windows** (verified in
    gpui_platform_windows src): global hotkey/tray messages cannot ride the gpui window. The
    2.7b shell is a self-contained hidden Win32 window on an `ngtm-shell` thread with its own
    message pump; the gpui window's HWND comes from `HasWindowHandle` (raw-window-handle 0.6,
    the same crate gpui uses — `Win32WindowHandle.hwnd: NonZeroIsize`). Show/raise must run on
    the thread that received the summoning input (Windows foreground lock); `App::quit(&self)`
    serves the tray Exit path.
  - `Entity::update(&self, cx: &mut C, ...)` / `WeakEntity::upgrade()/update()` (C: AppContext);
    `Entity::downgrade()`; `Task::detach_and_log_err(cx)` is inherent (no TaskExt import needed
    for it; TaskExt exists for Result tasks).
  - `Keystroke.key` is a **String** ("backspace"), `key_char: Option<String>`; `Modifiers`
    fields: control/alt/shift/platform/function.
  - `WindowOptions` has no title; `px()` takes **f32**.
  - **SCROLLING TRAP (owner-reported, fixed `944bf8f`):** gpui flex items default to
    `min_size: auto` (CSS min-height:auto → content-based minimum). A `flex_1` +
    `overflow_y_scroll` list therefore never shrinks below its content height → `scroll_max`
    stays 0 → wheel does nothing. Fix: `.min_h(px(0.))` on every flex item in the shrink chain
    (list + its column parent). gpui has NO automatic wheel→overflow bridge beyond this; the
    Div auto-registers its scroll listener once overflow is set (div.rs `paint_scroll_listener`),
    hitbox included via `scroll_offset.is_some()` in `should_insert_hitbox`.
- **Launch UX (owner bug report 23:42, fixed same hour):** double-click ran `--list` (console
  flash + instant exit). Fix: no args ⇒ `--ui`, and `#![windows_subsystem = "windows"]` so no
  console window ever appears from Explorer. CLI modes still work from a terminal (inherited
  stdout). Commit after `314bad6`.
- **Scroll verification harness (owner bug 23:48, fixed `944bf8f` + scrollbar `ad34c95`):**
  `crates/ngtm-ui/tests/scroll_probe.rs` proves the scroll mechanism headlessly via gpui's
  `TestApp`/`TestAppWindow` (dev-dep `gpui` feature `test-support`): open sized window →
  replicate flex chain → assert `ScrollHandle` geometry → `simulate_scroll` → assert offset.
  Patterns: `TestApp::new()` (NOT `TestAppContext` — that's the heavier test_context type);
  never `window.draw()` inside `win.update` (double-lease panic — use `cx.notify()` and let
  the executor flush); `Pixels` f32 access is `.as_f32()` (field is private);
  `window.on_mouse_event` listeners get `(event, DispatchPhase, &mut Window, &mut App)`.
  Scrollbar: list `track_scroll(&handle)` + 12px gutter column; thumb geometry from
  handle `bounds()/max_offset()/offset()`; drag via thumb `on_mouse_down` + window-level
  mouse-move/up listeners (weak entity) writing `handle.set_offset()`.
- **2.4a platform actions (worker, `8e4e1d5`):** `actions.rs` — `terminate_process(pid, tree)`
  (WM_CLOSE grace 2s → TerminateProcess; post-order cycle-safe tree), `set_efficiency_mode` /
  `efficiency_mode` (EcoQoS). Build-26100 findings: set needs `PROCESS_SET_INFORMATION` (quota
  alone → err 5); **readback `GetProcessInformation(ProcessPowerThrottling)` is broken on this
  build (err 87 even on own process)** → `efficiency_mode` returns `Ok(None)` here, checkmark
  state unavailable on 24H2 (set path works; toggle functional). windows-sys class is
  `ProcessPowerThrottling`/`PROCESS_POWER_THROTTLING_STATE {Version, ControlMask, StateMask}` —
  semantics live in the `StateMask` bit, there is NO `PowerThrottlingOff` field.
- **2.4 UI (lead, `e84b34b`):** right-click context menu (End task tree-aware for apps /
  End process tree / End process / Efficiency mode toggle) + Delete-key end task + geometry-checked
  dismiss layer (no stop_propagation needed). Headless menu tests in-process (real view + real
  sampler frames + simulated input). 46 tests green.
- **2.4c interaction batch (lead, `95bee7a`, owner spec 2026-12-11):** ALL five owner items landed:
  (1) sort cycles **up→down→default** per column (switching column restarts at up); (2) boundary
  drags **shift** the columns right of them — dynamic per-column max = viewport − others' mins;
  (3) hover wash on every clickable surface (nav items, rows, header cells, resize handles, both
  scrollbar thumbs, menu items); (4) **row virtualization** (viewport slice + overscan + exact
  height spacers) so interaction repaints stay cheap and independent of the 1 Hz sampler pump;
  (5) **TM-style foreground/background split** — `group_processes` now returns
  `ProcessGroups { apps: Vec<AppGroup>, background }`: one group per visible-window **root**
  (a visible-window child of a visible parent is its own root), members nested + aggregated
  CPU/Mem on root rows, cycle-safe ancestor walk, collapsed-by-default carets. Horizontal
  overflow engages a scrollbar (strip shifts via `scroll_x` + negative `ml`).
- **gpui 0.3.0 paint-phase rule (hard-won, column chunk):** `Window::on_mouse_event` is
  PAINT-phase-only (`debug_assert_paint` → `DrawPhase::Paint`); the root view's `render()` runs
  in PREPAINT. View-level drag listeners must NOT register there (works by accident in release,
  panics in debug/tests). Pattern that works: a full-window transparent **drag-catcher overlay**
  div rendered while dragging, carrying `on_mouse_move`/`on_mouse_up` listeners (their hitbox is
  hovered everywhere → listeners fire window-wide). Both col-resize and scrollbar-thumb drags
  use it now; headless tests prove both paths.
- **Test-geometry gotcha:** resizing shifts sibling column boundaries — recompute handle x
  positions after each resize in tests; and simulated drags must stay within window bounds
  (events outside never reach the app).
- **taffy flex-shrink traps (owner batch, `95bee7a` — three instances, same root cause):**
  taffy's default `flex-shrink: 1` silently squashes fixed-size children whenever content
  overflows the container, desyncing rendered geometry from state. (1) A 788px column strip
  inside a 688px viewport squeezed every cell → header handles hit-tested at wrong x →
  "second drag never grabs". (2) The wide strip made the content column's flex-basis exceed
  the root row → **the 200px sidebar itself shrank ~22px**, shifting the whole layout.
  (3) Inside the scroll list, rows/spacers shrank vertically → scroll extent collapsed to
  ~viewport. Fixes: `flex_shrink_0` on every fixed-size strip element, `flex_shrink_0` on the
  sidebar + scrollbar, `min_w(0)`/`min_h(0)` on shrink-chain containers, `flex_shrink_0` on
  list children. Rule: **anything with an explicit px size that must not move gets
  `flex_shrink_0`**.
- **gpui scroll-list content_size traps (bisected the hard way):** `Div::prepaint` computes
  `content_size` as the union of child layout bounds. (1) `.overflow_hidden()` on a row that
  is a child of the scroll list collapsed its bounds → content_size degenerate → max_offset 0.
  Row-level clipping is unnecessary: the list's own `overflow_mask` clips descendants at paint.
  (2) gpui does NOT scroll x-overflow (`max_offset.x` stays 0) — horizontal overflow paints
  outside the list box; the app's own `scroll_x` strip-shift + h-scrollbar is the mechanism.
- **gpui scroll conventions (verified div.rs:2587-2604):** `max_offset = content_size -
  bounds`, POSITIVE when overflowing; scroll `offset` is the negative counterpart (clamped
  `[-max, 0]`). Scrollbar thumbs and tests must use the positive magnitude.
- **Visible scrollbars on every page (owner report 2026-12-11, fixed `3ca9d8e`) — three
  findings:** (1) gpui 0.3's `overflow_y_scroll` gives wheel scrolling but draws **NO visible
  scrollbar** — every scrollable page now renders the custom 12px bar via
  `scrollbar_for(theme, page, cx)` and tracks its own `ScrollHandle` (perf/startup/services/
  details/users_scroll); the drag catcher dispatches vertical thumb drags by `active_page`
  (same pattern as the h-thumb). (2) The tabular pages' `page_col` lacked `flex_1 + min_h(0)`
  — as an auto-height flex item it grew to full rows height, the scroll div never shrank,
  `max_offset` stayed 0, and **wheel scrolling was dead there too** (owner only noticed the
  missing bar). Constraint chain now mirrors the Processes list. (3) **The scroll element and
  its tracked handle SHARE the offset `Rc`**, and every paint clamps it to `[-scroll_max, 0]`
  — a page whose content fits clamps any externally-set offset straight back to 0 (correct
  real-app behavior: no scroll range). Headless thumb-drag tests MUST inject overflowing
  content first; a fitting page silently eats the offset.
- **Worker:** 2.4a done. Session `f88dde48` reusable via `sessions_send`; no chunks queued.
- **egui contingency scaffolding (owner ask, 2026-12-10):** what carries over to a pivot —
  `ngtm-core` (all data math, zero UI deps), `ngtm-platform` (all Win32 enumeration, zero UI deps),
  `ngtm-ui/src/tokens.rs` (plain u32 colors + f32 sizes; gpui `rgb()`/`px()` and egui `Color32`/`
  fe` map 1:1), and every data model (`ProcCounters`, `HistorySample`, `ServiceInfo`,
  `StartupApp`, `SessionInfo`). What would be rebuilt — only `ngtm-ui` widgets/views + `ngtm-app`
  wiring. Keep widgets thin and token-routed so the rebuild stays cheap; never put UI logic in
  core/platform.

## Next task (exact, in order)

1. **Owner test pass on the current build** (overnight build: `663d860` — NT bulk path plus
   2.4b toolbar/dialog, nav/toolbar glyph icons, 2.5 Performance page, app identity icons,
   2.6a Startup, 2.6b Services, 2.6c Details, 2.7a Users, 2.7b tray + global hotkey; a live
   instance is left running for the owner): hover fix +
   tiny-window crash CONFIRMED ("Working great at the limits"). Landed since: **friendly process
   names** (`6232d52`, TM-style FileDescription display, cached, display-only — search matches
   friendly AND raw exe name; `9b3707b` truncates long labels), **double-click column
   auto-fit** (`d22fb7c` — double-click a `<>` boundary resizes that column to its widest
   content), and **columns refit to window width on resize** (`6061cd7` — narrowing the window
   compresses columns to fit instead of overflowing behind the horizontal scrollbar; Name is the
   flexible column, numeric columns squeeze by headroom-share only when Name bottoms out).
   Ask him to (a) eyeball names vs TM, (b) try double-click column autofit, (c) resize the window
   horizontally and confirm columns compress to fit + re-expand makes room, (d) feel the wider
   7px resize grab target (`37f0e19`; owner asked for +2px/side, open to more — one-constant
   tweak if he wants), (e) check the Mem column's adaptive precision (`ec26633` then
   `b69ff89`: KiB under 0.1 MiB, 2 decimals under 1, 1 decimal under 10, whole above —
   no working set rounds to a false 0 anymore), and (f) **the "0M" data fix (`29834ad`):**
   protected/SYSTEM rows (lsass, dwm, MsMpEng, Memory Compression, csrss, Winlogon-class
   services) must now show real memory AND CPU instead of zeros — that was the NT bulk path
   landing. **Clean-exit anomaly: OWNER SAYS DROP IT ("don't hunt", 2026-12-11 06:43 UTC).**
   Three NT-build instances (pids 12236/2336/13468) exited cleanly during owner machine
   activity — no crash dump, no WER event, empty stderr; he did not close them (he was
   clicking/moving screens while working). Do NOT re-investigate unless he raises it again.
   (The only crash artifacts today: the KNOWN `nt_matches_toolhelp_baseline` AV — test
   harness exe, morning diagnosis — plus yesterday's resize-era release dumps.) **App icons**
   (companion ask) are the separate 2.4c platform chunk — lead can do it solo (worker optional).
   Nav labels + section collapse still await confirmation. **NEW overnight items:**
   (g) toolbar buttons top-right — "Run new task" opens the dialog (type → Run launches and the
   status bar reports the pid; blank → Run disabled-look; bad name → error line, dialog stays;
   checkbox → UAC prompt; Esc/Cancel/outside-click dismiss); "End task" ends the selected row
   (disabled-look without a selection); (h) sidebar nav glyphs (accent on the active section) +
   toolbar icon+label buttons render cleanly at the default window size; (i) **Performance
   page** — click the nav's Performance entry: four stacked cards (CPU/Memory/Disk/Network),
   values filling in as the ~1 Hz history accumulates, lines growing left→right, no layout jump
   while switching pages back and forth; (j) **app identity icons** — process rows show their
   exe's shell icon in a reserved slot (names don't shift as icons trickle in); rows whose exe
   has no friendly name show the name WITHOUT the .exe extension ("cmd", not "cmd.exe") once
   the icon arrives; protected/system rows without an extractable icon keep an empty slot;
   (k) **Startup page** — sidebar "Startup": the sign-in list (Name/Status/Command), icons on
   rows that have an exe, disabled entries dimmed, empty list shows a caption; (l) **Services
   page** — sidebar "Services": Name/PID/Status/Startup-type list; click a row to select it;
   Start/Stop/Restart buttons in the top-right toolbar light up per the selected service's state
   (Running → Stop + Restart, Stopped → Start only, Paused → Stop + Restart, pending → all dim;
   2.8 added Restart); a started/stopped/restarted service flips its Status after the action and
   the status bar reports the result (error services show a mapped Win32 message, e.g. code 1060
   for a nonexistent service).
   ⚠ Actions on a REAL service will actually start/stop it — try something harmless
   (e.g. the MapsBroker-class demo services are usually Stopped/Manual); (m) **Details page** —
   select a process on the Processes page, then click "Details" in the sidebar: the sheet shows
   Command line / Path / Parent / CPU time / Memory / Handles / Threads for that process;
   switch to another process and back to re-snapshot; with nothing selected it says so;
   end a selected process, reopen Details — it says the process is gone instead of failing.
   (n) **Users page** — sidebar "Users": one row per session (User / Session / Status /
   Processes / CPU / Mem); the console session shows your username with aggregated process
   counts; a disconnected session row shows its state dimmed. (o) **tray + hotkey (2.7b)** —
   the tray shows the brand mark (charcoal tile + orange pulse line); double-click summons the
   window; right-click → Show / Exit; **Ctrl+Alt+T** summons from anywhere (even while another
   window is focused). Headless-verified (foreign-process RegisterHotKey fails 1409 while the
   app runs) — the owner pass is the visual confirmation. **hide-to-tray fix (`1c0be82`):** X /
   Alt+F4 now hide the window to the tray instead of quitting — the app stays resident (sampler
   slows to a 5 s tick), so Ctrl+Alt+T / tray double-click / "Show NGTM" always bring it back;
   **Exit-from-tray is the only full-quit path** (and when the tray icon finally disappears).
   Owner pass: close via X → the window hides but the app runs (icon stays); Ctrl+Alt+T
   re-summons; tray Exit quits and the icon vanishes.
   **NEW (p) column machinery on all tabs (2.9, `c18a863`):** Startup / Services / Users now
   behave exactly like the Processes list — click a header to sort (▲ → ▼ → default cycle),
   drag the 7px boundary strips to resize (the columns right of them shift over), double-click
   a strip to auto-fit that column to its widest content, resize the window and the flexible
   column absorbs the change (the fixed columns only squeeze when the flexible one bottoms
   out). **Owner response 2026-12-11 15:33: "the rest looks good" — but "the performance,
   startup, details and services tabs don't have scroll bars."** Fixed same hour (`3ca9d8e`):
   every scrollable page now has the same slim visible scrollbar as Processes, and the deeper
   scroll-extent bug is gone (those tabs' wheel scrolling was dead too — see the GPUI notes).
   **NEW (q) owner pass on the scrollbar build (`3ca9d8e`):** each tab that overflows shows the
   slim scrollbar on the right; wheel + thumb drag work on Performance / Startup / Services /
   Details / Users (thumb drag follows the pointer, clamps at the ends); the Performance cards
   scroll when they're taller than the window; tabs whose content fits show no thumb.
2. **Optional follow-up (values-aligned, not blocking):** the `on_next_frame` busy pump is
   vsync-paced on Windows (not a self-driven spin), but an event-driven sampler wake would still
   match "~0% idle CPU" better. Before planning: re-verify `App::spawn`/`AsyncFnOnce` on stable
   Rust 1.100. Owner data-refresh principle (2026-12-11): a refresh may only affect where its
   data is visible — the hover fix restores that separation for repaints.
   **2.6b Services follow-ups (documented deltas, deliberately not half-built):** Restart
   action (needs stop→start state machine + state polling), Services context menu (the existing
   menu is pid-keyed; services need a name-keyed variant), on-demand UAC for service control
   (currently access-denied surfaces as a mapped Win32 message — the app runs non-elevated).
3. **2.4c UI-basics remaining** (lead, per owner UX review + docs/design-language.md):
   **LANDED pass 1 (`3da6035`):** hand-drawn 16px glyph icons (`icons.rs`: canvas +
   `paint_path` — gpui 0.3 has no `svg()`), nav glyphs (accent when active), toolbar
   icon+label buttons; persistent toolbar (Run new task / End task) in the top bar's trailing
   slot. **Deferred with rationale:** status glyphs (eco readback broken on 26100; no
   suspended-state query). **LANDED pass 2 (`ce75e80`):** app identity icons — platform
   `app_icons.rs` (SHGetFileInfo → GetDIBits 32bpp top-down → RGBA, exe-path cache; build-26100
   finding: GetDIBits needs a real DC — NULL fails err 87) + dependency-free top-down BMP
   encoder + UI icon worker thread + reserved 16+6px row slot + owner naming rule (with an icon,
   drop the exe extension — `row_label()` shared by renderer and autofit). Worker `f88dde48`
   stays parked (not revived). LANDED earlier: columns
   sort/resize/shift + double-click auto-fit `d22fb7c` + refit-on-resize `6061cd7`, interaction
   batch `95bee7a`, carets, virtualization, hover layer, nav labels + collapsible sections
   `7201aee`, hover repaint fix `29f2fec`.
4. **2.4b Run new task — LANDED `1beb3d1`** (dialog + ShellExecuteEx/runas on-demand UAC +
   persistent toolbar slot). Design decisions recorded in design-language.md §3 (toolbar lives
   in the top bar's trailing slot; Efficiency mode stays context-menu-only until the EcoQoS
   readback works on 24H2). Owner check when back: the dialog flow (type → Run → new process
   appears; blank → Run disabled-look; bad name → error line; checkbox → UAC prompt).
5. **2.5 Performance page** (lead): sparkline graphs from `Sampler::history_snapshot()`.
6. **1.1b — NT bulk enumeration: LANDED `29834ad`.** Build-26100 layout decoded empirically
   (`nt_offset_discovery`, ignored test), struct offsets guarded in code
   (`nt_struct_offsets_match_verified_layout`), startup self-check falls back to Toolhelp on
   mismatch. If a Windows update shifts the layout: re-run the discovery test, update the
   struct, re-run `nt_matches_toolhelp_baseline`. Do NOT hand-lay-out blind (R3).
7. No worker chunks queued; Phase 1 data is complete.

## Gotchas (learned this session)

- **windows-sys has no 0.62.** Pinned **0.61**. Module map (verified by grepping the registry src):
  - Toolhelp32 → `Win32::System::Diagnostics::ToolHelp` (feature `Win32_System_Diagnostics_ToolHelp`)
  - `GetProcessTimes`/`GetProcessIoCounters`/`OpenProcess`/`IO_COUNTERS` → `Win32::System::Threading`
  - `GetProcessMemoryInfo`/`PROCESS_MEMORY_COUNTERS{,_EX}` → `Win32::System::ProcessStatus` (psapi)
  - `HANDLE`/`FILETIME`/`CloseHandle`/`INVALID_HANDLE_VALUE` → `Win32::Foundation`
  - To find any symbol: grep `~\.cargo\registry\src\index.crates.io-*\windows-sys-0.61.2\src\Windows`.
- **`PROCESS_MEMORY_COUNTERS` has no `PrivateUsage`** — it's on `PROCESS_MEMORY_COUNTERS_EX`.
  `GetProcessMemoryInfo` is typed to the base struct; pass an `_EX` buffer (cb = EX size) cast to
  `*mut PROCESS_MEMORY_COUNTERS` (prefix-compatible layouts) to also get `PrivateUsage`.
- **`GetProcessMemoryInfo` works with a `PROCESS_QUERY_LIMITED_INFORMATION` handle** (test proves it).
- **SCM paging termination (worker's hard-won lesson):** after a *successful*
  `EnumServicesStatusExW`, a **zero resume handle means "that was the last page"** — passing 0 back
  restarts enumeration from the beginning (infinite loop, observed empirically). On a failed
  MORE_DATA call, reset the resume handle to 0 and grow the buffer. Read `GetLastError` immediately
  after the call — any intervening Win32 call (even an `eprintln!`) clobbers it. Running kernel
  drivers legitimately report `dwProcessId == 0`.
- **NT `SYSTEM_PROCESS_INFORMATION` layout on build 26100 — DECODED (`29834ad`).** The canonical
  DDK field list is wrong: it omits `hard_fault_count`/`number_of_threads_high64` (0x10/0x14),
  shifting every later field by 8 bytes, and guesses a u32 working-set tail. Real layout
  (verified 210/210 vs Toolhelp, 99/99 working set): name UNICODE_STRING @0x38 (buffer ptr
  @0x40), pid @0x50, ppid @0x58, handle_count/session_id @0x60/0x64, opaque region @0x68–0x90,
  **working_set u64 @0x90**, user/kernel time @0x28/0x30. Method that worked: walk the chain
  via `next_entry_offset`, value-match candidate fields against Toolhelp ground truth
  (`nt_offset_discovery`, ignored). Class 5 feeds protected-process memory to non-elevated
  callers — the record itself is the fix for the "0M" rows. **Never bulk-edit repo files via
  PowerShell text pipelines** (it mangled an em-dash header line mid-session — restore from
  git + edit tool only).
- **PowerShell reports a bogus exit-1 on cargo stderr** — judge by output text, not `$LASTEXITCODE`.
- **Clean-room is a hard rule.** Never paste Arke source. Tokens re-derived from observation.
- **windows-sys 0.61 + shell facts (2.7b, verified):** HWND/HICON/HMENU/HBITMAP/HGDIOBJ/
  HINSTANCE/HANDLE are `*mut c_void` aliases (pass `ptr::null_mut()`, not `null()`); WPARAM is
  usize, LPARAM/LRESULT is isize, ATOM u16; `RegisterHotKey(hwnd, id: i32, fsmodifiers: u32,
  vk: u32)`; MOD_ALT=1 / MOD_CONTROL=2 / MOD_NOREPEAT=16384; `Shell_NotifyIconW`'s `dwMessage`
  takes NIM_* (ADD=0, DELETE=2) while `uFlags` takes NIF_* (MESSAGE=1, ICON=2, TIP=4).
- **std `mpsc::Sender` has NO `try_send`** (that's crossbeam) — use `send`; on unbounded
  channels it never blocks, which is all the shell pump needs.
- **Single-instance gate gotcha (2.1):** `claim_single_instance` originally returned
  `last_error == ERROR_ALREADY_EXISTS` — INVERTED: every first instance exited as "already
  running" while the mutex was fine. Correct: first instance iff `last_error != ERROR_ALREADY_EXISTS`.
  Test BOTH paths (first stays alive, second exits) — the symptom looked like an OS/namespace
  mystery (stale mutex, .NET probe disagreeing) because the process died instantly each launch.
- **Rust parse gotcha:** `unsafe { f() } == X` as a function tail parses as a statement block +
  stray `==`. Assign first (`let v = unsafe { f() }; v == X`).
- **`CreateMutexW` needs the `Win32_Security` feature** (SECURITY_ATTRIBUTES in its signature);
  `mem::forget` on a Copy raw-pointer HANDLE warns no-op — just don't CloseHandle.
- **GPUI version churn** (Phase 2): `gpui` 0.3.0 just landed; Arke pins a weekly Zed snapshot
  (`gpui-pre` 0.3.14) + patched Windows crates. Pin exact; vendor patches only if a Windows gap forces.
- Keep this file, VISION.md, PLAN.md, docs/ current at the end of every task. Commit before reporting.
