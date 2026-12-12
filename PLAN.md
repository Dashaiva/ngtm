# NGTM — Build Plan & Status Board

Legend: `⬜ todo` · `🟡 in progress` · `✅ done` · `⛔ blocked`. Owner = `lead` (main agent) or
`worker` (single spawned subagent). Every chunk ends with **build + test + measured numbers**
recorded here before moving on.

## Phase 0 — Foundations

- ✅ **0.1** Project record structure (VISION/PLAN/HANDOFF/docs), git init (`1aeb7ad`). — lead
- ✅ **0.2** Cargo workspace scaffold (`ngtm-core/platform/ui/app`), MIT `LICENSE`, `README.md`,
  `release` + `release-fast` profiles. Builds clean. (`faf8596`) — lead
- ✅ **0.3** Toolchain verified: Rust MSVC (x86_64-pc-windows-msvc). — lead

## Phase 1 — Sampling engine (the heart: ngtm-core + ngtm-platform)

- ✅ **1.1** Process enumeration via documented **Toolhelp32** + per-process `GetProcessTimes`/
  `GetProcessIoCounters` → `ProcCounters`. Headless CLI (`--list/--watch/--bench`) + tests.
  Bench: 221 procs, tick p50 3.01 ms / p99 3.20 ms. (`faf8596`) — lead
- ✅ **1.2** Memory column: working set + private bytes via `GetProcessMemoryInfo`
  (`PROCESS_MEMORY_COUNTERS_EX`). **10 tests green.** Tick cost rose to **p50 3.76 ms / p99 4.46 ms**
  (one more syscall per process) — over the ≤3 ms target; **1.1b recovers it.** (`e34b173`) — lead
- ✅ **1.1b** NT bulk enumeration (`NtQuerySystemInformation`) — **LANDED** (`29834ad`):
  build-26100 record layout decoded empirically + verified against Toolhelp (210/210
  pid/ppid/name/threads, 99/99 working set); NT is now primary and protected processes show
  real memory/CPU. Startup self-check falls back to Toolhelp on any mismatch (R3 downgraded
  🟡). Bench: p50 ~3.4 ms / p99 ~3.9 ms (212 procs). — lead
- ✅ **1.3** System-wide counters: total CPU (`GetSystemTimes`), memory (`GlobalMemoryStatusEx`),
  network (`GetIfTable2` octets). **17 tests green**; live: CPU 10%, MEM 89%, NET rx/tx working.
  System disk deferred to the sampler (sums per-process IO). (`1ddf8b1`) — lead
- ✅ **1.4a** Process tree + Apps-vs-Background grouping: `process_tree`/`group_processes` in core
  (cycle-safe DFS, name-sorted siblings), `visible_pids()` via EnumWindows, `--tree` CLI.
  **23 tests green**; live: 12 apps / 213 background, tick cost unchanged (EnumWindows ~free).
  (`48e43ee`) — lead
- ✅ **1.4b** Sampler thread: adaptive tick (1 Hz visible / 5 s hidden via `set_visible`), bounded
  `HistoryBuffer` (cap 120), system disk = sum of per-process IO (`total_disk_mbps`). **31 tests
  green**; live `--hist`: CPU 6–13%, MEM 89.3%, disk ~33–42 MiB/s. (`25975f1`) — lead
- ✅ **1.5a** **Services** enumerator + control (SCM): `list_services`/`start_service`/
  `stop_service` with state-poll outcomes. **713 services in <100 ms; 12 tests green.**
  (`b72d0ae`, worker `f88dde48`) — worker
- ✅ **1.5b** **Startup apps**: Run/RunOnce (HKCU+HKLM+Wow6432Node) + user/common Startup folders
  + StartupApproved enabled-state. **26 tests green**; sub-ms on this box. (`8dd20fc`,
  worker run `75c249da`) — worker
- ✅ **1.5c** **Users/sessions**: `list_sessions()` (WTSEnumerateSessionsExW level 1) +
  on-demand `session_of_pid()`. **33 tests green.** Lead review moved session lookup OFF the tick
  path (per-tick ProcessIdToSessionId cost ~0.5 ms; Users page resolves per displayed row).
  (`13dd68a`, worker run `9911d3ce`) — worker

## Phase 2 — UI shell (ngtm-ui + ngtm-app, GPUI)

- ✅ **2.1** GPUI window bootstrap: `ngtm-ui::run()` opens the dark charcoal window via
  `gpui_platform::application()`; `--ui` CLI mode; single-instance named mutex; **footprint gate
  measured** (exe 9.7 MB ✅; idle WS 59–66 MB / private ~130 MB ✗ vs ≤40 MB internal target —
  R9 flagged to owner). Mica/Acrylic + window title deferred into 2.2 theme work.
  (`<this commit>`) — lead
- ✅ **2.2a** Design tokens module **LANDED** (`6016302`): `tokens.rs` — Theme (dark/light, 18
  color roles), accent set (7), spacing/heights/density/radii/icons/type/window scales, all f32;
  bootstrap refactored onto tokens (zero literals). Toolkit-agnostic (egui-fallback scaffolding
  carries over). — lead
- ✅ **2.2b** Base widgets: top-bar pill search, column header, status bar, placeholder pages
  (sidebar lives in processes.rs — nav clicks need view state). (`314bad6`) — lead
- ✅ **2.3** Processes page: live Apps/Background list from the Sampler (frame pump), CPU%/Mem
  columns, search-as-you-type (type anywhere; Esc clears), row selection, nav sections with
  placeholders. Runtime-verified: window alive, single-instance both paths, idle WS ~75 MB
  (framework baseline). (`314bad6`) — lead
- ✅ **2.3** Processes page: **DONE + extended** — virtualized tree list (`95bee7a`), TM-style
  grouping + carets, three-state sort + resizable columns + autofit + refit (`b21b307` era +
  2.9), search-as-you-type, Apps/Background sections with collapse, status bar. Remaining
  column deltas: per-process **Disk** column (IO counters already collected in `ProcCounters`,
  UI column never built — candidate) and per-process **Net** (needs ETW — Phase 4). — lead
- ✅ **2.4** Actions: End task (tree-aware, `8e4e1d5` + context menu/Delete `e84b34b`),
  Efficiency mode (EcoQoS, `8e4e1d5`; toolbar toggle deferred — readback broken on 26100),
  **Run new task** dialog (`1beb3d1`: CreateProcessW direct + ShellExecuteW `runas` elevated,
  toolbar slot, dialog owns keyboard). **2.4c UI-basics:** pass 1 glyph icons (`3da6035`: nav +
  toolbar, hand-drawn PathBuilder) + app identity icons (tonight: shell-icon extraction →
  dependency-free BMP → icon worker thread → reserved row slot + extension-drop naming rule).
  Status glyphs deferred with rationale (no trustworthy state source). — lead
- ✅ **2.5** Performance page: sparkline graphs from ring buffers (CPU/mem/disk/net) — landed
  `3a84429` (stacked TM-style cards, pure-tested scaling math, units follow the data layer).
  — lead
- ✅ **2.6** UI pages 2.6a–2.6c **ALL LANDED** (tonight): **Startup** `d75b29a`
  (activation-time snapshot, TM-style Name/Status/Command, worker icons via path keys) ·
  **Services** `754d6c2` (SCM snapshot + activation/post-action refresh, click selection,
  text-only Start/Stop toolbar gated by selected state, dedicated SCM worker, optimistic status
  line with mapped Win32 errors; Restart/context-menu/UAC deferred — documented deltas) ·
  **Details** `0659ad6` (selected-process sheet: command line via NtQueryInformationProcess
  class 60, CPU time, handles, threads; activation-time snapshot, vanished-selection graceful).
  — lead (services data from 1.5a)
- ✅ **2.7a** Users page **LANDED** (`0956f5e`): per-session rows
  [User | Session | Status | Processes | CPU | Mem] from `list_sessions` (wtsapi32) + a one-shot
  pid→session map at activation (the ~0.5 ms/call cost rejected for the tick path in 1.5c is fine
  once per activation); pure unit-tested aggregation from the retained per-pid CPU map. Honest
  deltas: per-session rows not per-user trees; unenumerated sessions not counted.
- ✅ **2.7b** Tray + global hotkey **LANDED** (`663d860`): Ctrl+Alt+T (MOD_NOREPEAT) + tray icon
  (drawn in code — brand charcoal tile + accent pulse, pure-tested pixel math + GDI) + right-click
  Show/Exit menu, on a self-contained hidden Win32 window on an `ngtm-shell` thread (gpui 0.3 has
  no raw message hook; activate() is a no-op on Windows; show/raise runs on the shell thread where
  the foreground lock is satisfied). HWND via gpui `HasWindowHandle`. Verified: 152 tests green,
  live spawn/shutdown probe, foreign-process hotkey probe fails 1409 against the running app.
  Honest deltas: X-close leaves the tray icon until Explorer refresh; tooltip constant; no
  single-instance guard (second instance degrades tray-only). — lead
- ✅ **2.7c** Window title + ghost-free tray retirement **LANDED** (`6dc348f`): title was
  blank (gpui `WindowOptions` has no title field) — now `SetWindowTextW` from init (constant
  `NGTM`, runtime-verified via MainWindowTitle); X-close retires the tray icon cleanly via
  `on_app_quit` (gpui awaits quit handlers before exit; shutdown is bounded-blocking so
  NIM_DELETE lands first). View holds the Subscription (gpui deregisters on drop).
- ✅ **2.8** Services **Restart** **LANDED** (`049870c`): closes 2.6b delta #1 — stop-then-start
  with the existing state-poll outcomes (TM semantics: enabled for Running + Paused); rides the
  ngtm-svc worker + optimistic status line; toolbar is now Start/Stop/Restart; bogus-name
  round-trips verified (mapped 1060). Remaining Services deltas: context menu, on-demand UAC.
- ✅ **Hide-to-tray fix** **LANDED** (`1c0be82`): owner report "app didn't load with ctrl/alt/t"
  — root cause: X-close quit the whole app, leaving nothing to summon. X / Alt+F4 now hide the
  window to the tray (`on_window_should_close` veto + `ShowWindow SW_HIDE`); the app stays
  resident (sampler slows to 5 s ticks) and Ctrl+Alt+T / tray / Show always bring it back.
  Exit-from-tray is the only full-quit path. Suite 153/7 green; hotkey probe re-passed. — lead
- ✅ **2.9** Column machinery on **all tabs** **LANDED** (`c18a863`): owner ask "all the work we
  did on the columns, sorting, resizing, etc. need to be implemented on all of the tabs." New
  shared `cols.rs` (pure, unit-tested geometry: three-state sort cycle, `refit`/`max_col_w`/
  `content_w`, `TabCols<N>` state, header-cell + drag-strip builders); Startup / Services /
  Users get sortable headers (▲ → ▼ → default), 7px boundary drag strips (shift semantics),
  double-click autofit, viewport refit, and the h-scrollbar fallback. Per-tab natural-order
  snapshots back the resorts; sorts survive page reloads; the drag catcher applies column/thumb
  drags to the active page. Processes keeps its inline copy and delegates its cycle to the
  shared rule. Suite 178/7 green. — lead
- ✅ **2.9b** Visible scrollbars on **every page** + scroll-extent fix **LANDED** (`3ca9d8e`):
  owner report "the performance, startup, details and services tabs don't have scroll bars, the
  rest looks good." Root cause was two-layer: gpui 0.3's `overflow_y_scroll` draws no visible
  bar (only Processes had the custom one), AND the tabular pages' `page_col` lacked the
  `flex_1 + min_h(0)` constraint chain, so their scroll divs never shrank — `max_offset` stayed
  0 and wheel scrolling was dead there too. Fix: per-page `ScrollHandle`s + the custom slim bar
  on all five scrollable pages (`scrollbar_for` dispatch by page), catcher dispatches vertical
  thumb drags by active page, constraint chain mirrored from the Processes list. New gpui
  finding recorded in HANDOFF: the scroll element and its handle SHARE the offset `Rc` and every
  paint clamps it to `[-scroll_max, 0]` — fitting pages eat external offsets (headless thumb
  tests must inject overflow). Suite 180/7 green (+2 render tests). — lead

### Phase 2c — polish deltas (owner queue, 2026-12-11)

Small documented deltas inside Phase 2, worked in the owner's order. Each lands as its own
chunk (code + tests + docs). Queue: Details live-refresh → Services context menu → svchost→
service name → on-demand UAC → Disk column. Then Phase 3 (3.1 themes, …) up to the 3.4 start.

- ✅ **2.c1** Details **live-refresh** **LANDED** (`2662f23`): closes the 2.6c "activation-time
  snapshot" delta. While the Details page is active and a process is selected, `apply_frame`
  re-snapshots the sheet every sampler frame (CPU time / mem / threads / parent tick live);
  cost is two single-pid platform reads at sampler rate (~1 Hz visible), inside the idle budget.
  Vanished-selection still degrades gracefully (R6). +2 render tests, suite 182/0/7. — lead
- ✅ **2.c2** Services **context menu** **LANDED** (`53748e6`): right-click a service row →
  name-keyed menu (Start/Stop/Restart gated by the row's state, unavailable greyed TM-style);
  item click selects the row + rides the existing SCM worker path. `MenuState` refactored to a
  `MenuTarget` enum (Process / Service) with per-target panel contents + height estimate.
  Drive-by fix: Delete key page-guarded to Processes (pid selection used to leak across
  pages). +2 tests, suite 184/0/7. — lead
- ✅ **2.c3** svchost → **hosted-service name** **LANDED** (`864bf01`): svchost rows display
  their first hosted service (TM shows what an svchost hosts, not "Host Process for Windows
  Services"). pid→service map built from `list_services` (SCM order), once lazily on the
  first svchost frame + refreshed by `load_services` (zero extra SCM pass). Row `name` stays
  `svchost.exe` (search/sort identity intact); unknown pids fall back (R6). Test fix: Name-sort
  check now mirrors the comparator (display + pid tie-break). +3 tests, suite 187/0/7. — lead
- ✅ **2.c4** On-demand UAC for service control **LANDED** (`b11efec`): access-denied direct
  attempts retry through an elevated NGTM child (`--svc <start|stop|restart> <name>` headless
  CLI mode — no window/mutex contention) via ShellExecuteW runas; the child's exit code is the
  confirmation channel (GUI subsystem = no console). UAC prompt = consent gate; declining maps
  to an error; other errors never elevate. Elevated successes read "(with administrator
  rights)". +6 tests across platform/app/ui, suite 193/0/7; real-binary exit-code verified. — lead
- ✅ **2.c5** Per-process Disk column **LANDED** (`d99eae7`): fifth column (read+write MiB/s,
  pid-matched delta like CPU%, AppRoot aggregates the group, TM semantics). New `SortColumn::Disk`
  on the shared three-state cycle; `fmt_disk` mirrors `fmt_mem`'s no-false-zero bands; auto-fit
  measures the painted string. Suite 196/0/7. **Phase 2c polish queue complete.** — lead

## Phase 3 — Polish & release

- ✅ **3.1** Themes **LANDED** (`9fa1928` + `b94afd3`): settings gear → dialog with
  Dark/Light/System segments (System reads the Windows app mode, re-resolved on open), 7
  accent swatches (default orange byte-for-byte verbatim; the other six derive by explicit
  color-math rules), Density Compact/Standard/Comfortable (Base = the approved 26/32
  geometry). Persisted to %APPDATA%\NGTM\settings.ini (key=value, lenient parse, missing/
  corrupt → defaults). Suite 211/0/7. — lead
- ✅ **Owner feedback round (16:18 UTC) LANDED** (`03f28f4`): theme switches + density
  visually confirmed good by owner. Three fixes: (1) Disk column shows the unit — "MB/s"
  next to the number in every band, default width 56→80px; (2) icon-less processes get a
  generic app-window glyph in the reserved slot so every row has an icon (name extension-drop
  rule stays keyed to REAL icons); (3) the stray console window on launch was the schtasks
  `cmd /c` wrapper, not the exe — launch pattern corrected to `/tr` directly at the exe
  (stderr capture dropped; smoke = liveness/WS/threads). Plus a test-determinism fix:
  the virtualization extent test now pins density + synthetic rows instead of reading live
  state (the owner's persisted comfort density broke it). Suite 211/0/7. — lead
- ✅ **Collapsible nav rail (16:48 UTC owner ask, TM screenshot) LANDED** (`7a6bd34`),
  refined per owner feedback 17:11 UTC (`b75666e`): the top bar now spans the FULL WIDTH
  above the rail, so the hamburger toggle sits at the top-left corner and no longer shifts
  when the rail collapses; the NGTM wordmark moved into the top bar beside the toggle so the
  brand stays visible in both rail states (the rail itself is nav items only, caption when
  expanded). Persisted as `nav=expanded|collapsed` in settings.ini; the settings dialog has a
  Navigation section (With labels / Icons only). Viewport/columns refit on toggle (688↔832 at
  900w). Suite 214/0/7. — lead
- ✅ **3.2** Keyboard-first + remappable shortcuts; layout editor (hide toolbar buttons).
  **LANDED (owner 22:32 UTC "finish p3").** 3.2a (`7e4adc4`): Action enum (EndTask/
  RunNewTask/FocusSearch/Efficiency) + KeyChord parse/format/matches; bindings persisted
  as `key_<id>=` ini lines (missing line keeps default, empty unassigns); defaults
  EndTask=Delete, FocusSearch=Ctrl+F, others unassigned. `on_key` dispatches bindings
  FIRST (rebindings always win over type-anywhere); Up/Down move the selection through
  the list (headers skipped, clamped). 3.2b (`eec704d`): settings dialog grows Keyboard
  shortcuts (click row → capture next keystroke; Esc cancels, Backspace clears, bare
  modifiers inert) + Toolbar layout toggles (show/hide Run-new-task / End-task buttons,
  persisted `show_run_task=`/`show_end_task=`; toolbar render respects them). Geometry
  re-measured by click-scan (dialog grew 340→566 est; all section y-constants shifted up).
  Test hygiene bug caught en route: a scan test wrote `show_end_task=false` into the REAL
  %APPDATA% ini — file repaired (removed; predated no owner change) and `open_view` made
  hermetic (full Settings::default() reset + per-test scratch settings_path). Suite 236/0/7.
- ✅ **3.3** Installer + Scoop bucket + portable exe + signed updates (mirror Arke model).
  **BUILDABLE SCOPE LANDED (owner 22:32 UTC "finish p3"); remaining items are owner-resource
  blockers, surfaced not guessed.** `8c31aaa` + `5f44306`: installer/NGTM.iss (Inno Setup 6,
  per-user/no-admin, close-apps guard); installer/scoop/ngtm.json (manifest template with
  checkver/autoupdate); scripts/package.ps1 (release build → portable zip → SHA256SUMS →
  manifest refresh; compiles the installer when iscc is present — PS 5.1-compatible);
  THIRD_PARTY_LICENSES.md generated from the REAL build graph (`cargo tree --workspace`:
  268 crates, zero unknown) by scripts/third_party_licenses.py; docs/distribution.md.
  **Portable exe VERIFIED standalone** (zip extracted clean, ran with no other instance,
  liveness + 70 threads + 794 handles + responding). **Owner blockers — RESOLVED (owner
  23:05 UTC):** (1) code-signing cert → **defer for now**; (2) Scoop bucket repo + release
  URLs → **defer for now**; (3) update infrastructure → **acknowledged, no action**;
  (4) Inno Setup install → **noted, added to the owner to-do list** (install only on
  explicit go-ahead).
  Delivered instance redeployed with 3.2: pid 9336, WS 69.9 MB.
- ✅ **3.4** Benchmarks vs TM / Process Explorer; ARM64 build; crash-isolation review. — lead.
  **Benchmark round 1 DONE (2026-12-11 20:23 UTC):** 5-round cold-start protocol (alternating
  launch order, kill-verified, new-pid guards; footprint/WS/private bytes + idle/startup CPU +
  threads/handles; medians of 5, identical counters for both apps). **NGTM footprint 23.0 MB vs
  TM 71.7 MB (3.1x smaller — the <=40 MB internal target is MET on footprint), window-ready
  0.21 s vs 0.38 s, idle CPU 0.09% vs 0.17% of machine, tick p50 2.76 / p99 3.24 ms
  (`--bench 200`).** Process Explorer not installed → scripted Windows counters (identical
  treatment both apps). **Crash isolation LANDED (`740030b`):** per-unit panic containment
  (sampler tick / icon worker / svc worker `catch_unwind`), audit clean (zero unguarded
  unwrap/expect on live-data paths, all four crates), doc `docs/crash-isolation.md`; suite
  226/0/7. **ARM64:** code is ARM64-clean — workspace type-checks for
  `aarch64-pc-windows-msvc`; artifact link blocked on the un-installed VS ARM64 build-tools
  component (no arm64 link.exe / CRT libs) — **owner declined the install (22:25 UTC): ARM64
  stands as check-verified, no artifact.** Grouping-parity decision LANDED as 3.5 (owner chose
  option (a) 20:34 UTC + visual spec). Log: `.git\bench_results.txt` (invalid run 1 kept as `.run1`). Full table
  reported to owner 20:25 UTC.
- ✅ **3.5** Grouping parity + utilization heat gradient (owner spec 2026-12-11 20:34 UTC, TM
  screenshot reference) — **LANDED + owner visual pass DONE (22:30 UTC: "3.5 looks great");**
  suite 226/0/7. Child rows
  visibly indented (INDENT_STEP 24, depth-based); hovering any app-group row washes the whole
  group (root + members) in the hover shade (`row_group` pid→root map + `hover_group` state;
  gpui 0.3 `InteractiveElement::on_mouse_move` is by-value/fluent — `x = x.on_mouse_move(...)`);
  TM-style two-line header strip (40 px) with heat-tinted totals (CPU/Mem % of machine totals,
  Disk absolute MiB/s on a documented 100 MiB/s full-scale); per-row gradient on CPU/Mem/Disk
  values (`tokens::util_color`: 0-5% idle tone, 25% green, 50% orange, 100%+ red, linear blends).
  Geometry shifts: header strip 24→40 px (list top 73→89; test constants ROOT_Y/APPS_HDR_Y/
  BG_HDR_Y updated). New tests: row_group map, header totals, indent, row scales, ramp anchors,
  whole-group hover. Delivered pid 2280. — lead

## Phase 3b — Telemetry perf optimization (owner-approved 20:54 UTC "go")

Review: `docs/telemetry-perf-review.md` (`c3cd9e4`). Chunked P1→P2→P3, re-benching between.

- ✅ **P1** Friendly-name cache keyed (pid, create_time). — lead
  **LANDED (`3fa4b43`):** `ProcCounters.create_time` (NT 0x20 / Toolhelp GetProcessTimes),
  platform `FRIENDLY_BY_PID` cache + per-tick prune, gate create_time agreement. Suite
  **221/0/7**. Measured: snapshot 2.90 → 1.44 ms, `--bench` tick p50 2.76 → **1.44** / p99 ~2.0 ms.
- ✅ **P2** Private-usage query → Details page (on-demand handle). — lead
  **LANDED (`33b9739`):** `ProcessDetails.private_bytes` rides the existing Details handle;
  `ProcCounters.private_bytes` retired. Tick p50 → **1.22** ms.
- ✅ **P3** Core sorts → `sort_by_cached_key`. — lead
  **LANDED (`29f70b1`):** five sorts in `group_processes`/`tree_over_subset`; M5 0.106 → 0.031 ms.
  **Tick p50 1.22 / p99 ~1.65 ms (−56% from 2.76/3.24); projection ~1.6 beat.**
- ✅ **P4** NT buffer warm-start from previous `ret_len`. — lead
  **LANDED:** `LAST_NT_BUF` records each success's need; next buffer = need + 256 KiB headroom
  (mismatch probe still grows on demand). Suite 222/0/7; p99 ~1.65 → ~1.49 ms.
- ✅ **P5** Network table every-2nd-tick ("keep it fast", owner 21:20 UTC). — lead
  **LANDED:** net parity in the sampler — `GetIfTable2` (~0.52 ms) every 2nd tick, holds
  between; exact 2-tick-interval rates (core `net_mbps`); platform split
  `sample_system_core`/`sample_net`. Suite 224/0/7; sampler tick 1.82 → 1.60 ms.
  Net graph updates at 0.5 Hz (honest averages); CPU/mem/disk per-tick unchanged.
  **PERF ARC COMPLETE: tick ~3.4 → ~1.6 ms; --bench p50 2.76 → 1.19 ms.**

## Phase 4 — Feature parity, tab by tab (owner reframe 2026-12-11 23:10 UTC)

**Owner: "Phase 4 includes feature parity for each tab. Start with the processes tab — we
need to add network in Mbps — then move to performance and we will work our way through each
tab."** This supersedes the earlier recommended internal order (per-adapter Net tiles first).
Working queue = tab by tab; the gap inventory below stays as the parity list, sequenced by
the tab that owns each item.

### 4.1 Processes tab — Net column (Mbps) — IN PROGRESS

- ✅ **ETW spike** (`crates/ngtm-platform/src/etw_net_probe.rs`, `#[ignore]`d discovery
  test): per-process net rates have exactly one real Windows source — the
  `Microsoft-Windows-Kernel-Network` ETW provider ({7DD42A49-5329-4832-8DFD-43D979153A88}).
  **Standard-user `StartTraceW` → error 5 ACCESS_DENIED** (verified twice on this machine;
  owner account is Administrators but UAC-filtered, and the Performance Log Users group is
  empty). Privilege strategy = **owner decision** (A: on-demand UAC elevated child, the
  established 2.c4 pattern / B: add the account to Performance Log Users — one-time admin
  change / C: elevated scheduled task) — presented with the 4.1 report. Community payload
  map (send ids 10/26/42/58, recv 11/27/43/59; `pid, size, daddr, saddr`) recorded but
  **NOT verified** — must be decoded empirically against a live elevated session before
  trusting (R3).
- ✅ **Core model**: `NetRates { sent_mbps, recv_mbps }` in ngtm-core with `total()`,
  `is_idle()`, `from_bytes_delta`, `bytes_to_mbps` — unit-tested (unknown vs measured-idle
  is a real distinction in the model).
- ✅ **UI**: Net column on the Processes tab — three-state sort (combined sent+recv total;
  missing readings sort as 0), resizable/autofit/refit like every column (96px default,
  72px min), `fmt_net` bands: no reading → "—", idle → "0 Mbps", measured →
  "↑x ↓y Mbps" (unit next to the number, owner rule). AppRoot rows aggregate member
  readings; `net_map` prunes against live pids every frame (pid-reuse guard). Rows show
  "—" until the net worker lands — live plumbing, never a fake zero (R7).
- ✅ **Net worker (4.1b) LANDED (owner picked A, 23:27 UTC):** on-demand UAC elevated
  child (`ngtm --net-worker`): the ETW Kernel-Network consumer streams cumulative per-pid
  counters to a temp file ~1 Hz; a tail thread turns deltas into `NetRates` snapshots.
  Orphan safety (child self-exits when the parent is gone), terminate-on-disable, mapped
  errors (R7). UI: **"Net: off/on" chip pinned to the status-bar right edge** (Processes
  page) — one UAC prompt per enable, never automatic. Column header reads **"Network"**
  (owner rule, bug round 1).
  - **Bug round 1 hardening (23:55 UTC):** owner's first toggle ran the child (real data
    in the temp file) but the UI delivered nothing; root cause not pinned (exe-vs-source
    binary probes inconclusive — the linker splits string literals), so every silent
    failure mode now self-reports: tail give-up/panic → status line; tail-thread liveness
    (`net_tail_finished`) checked in `apply_frame`; NETERR gets a 15 s grace period and a
    decode-failure variant; new test covers the channel→rows delivery link. Suite 253/0/9.
  - **Owner first-run pending (R3):** the community payload map is still unverified —
    the first enable on this machine is the empirical decode; a NETERR status ("no
    kernel-network events seen after 15 s" or "events arriving but none decoded") or
    wrong numbers means the layout needs re-deriving (the probe harness shows how).

### Parity inventory (sequenced per tab)

**Canonical full list: `docs/parity-inventory.md`** (2026-12-12, post-4.1i) — every tab plus
window/shell + Settings, with ✅/❌/⚠️ (no-public-API) markers and the new data-layer
prerequisites. The short board below stays as the sequencing scratch.

- ⬜ Per-adapter Net tiles (friendly name + S/R Kbps). **Cheapest** — `GetIfTable2` already
  returns per-interface octets every 2nd tick; keep per-interface rows + names, tiles are
  display work.
- ⬜ Per-disk tiles (media type HDD/SSD + NVMe/SATA, per-disk %). Per-disk IO queryable; media
  type via storage property/registry. Medium.
- ⬜ CPU current clock (GHz next to %). New small data source (ACPI/NT clock query).
- ⬜ Machine-wide GPU tile (util %, dedicated/shared VRAM via DXGI, driver/DirectX info).
- ⬜ GPU detail pane (3D/Copy/Encode/Decode graphs) — ETW/PDH GPU counters, heavy; temperature
  vendor/WMI-dependent (least reliable).
- ⬜ Per-process network via ETW — **now 4.1 above** (spike done; privilege decision
  pending; genuinely hard: ETW session + per-flow aggregation, admin required).
- ⬜ Per-process GPU counters. ⬜ App history. ⬜ Auto-update hardening.
- Memory tile already at parity (used/total + %).

## Phase 5+ — Post-parity roadmap (owner-authored spec, 2026-12-11 23:05 UTC)

**Spec: `docs/post_parity_roadmap.md`** — owner-authored detailed feature spec for
everything after feature parity. **This is what we work on after Phase 4 parity is done
and signed off.** Headlines:

- ⬜ **Phase 5 — Power-user UX & table ergonomics:** freeze-list toggle + anti-jump sort,
  Grouped/Flat/Tree view modes, multi-select & batch ops, omnibox filter tokens
  (`pid:1234`, `cpu:>10`, `mem:>500m`, `-svchost`…), window-picker crosshair, reversible
  taskmgr.exe IFEO takeover (Shift escape hatch).
- ⬜ **Phase 6 — Developer & deep inspection:** Ports tab, lock finder, Details inspector
  (CWD/env/PATH/modules), threads/wait chains/stacks, Chromium/Electron + WSL2
  attribution, companion CLI `--json`.
- ⬜ **Phase 7 — Process control & rules engine:** suspend/resume, topology-aware core
  picker + persistent `rules.ini`, persistent EcoQoS, power plans/keep-awake,
  smart-restraint governor (dry-run first).
- ⬜ **Phase 8 — Observability & security:** bounded flight recorder, per-file disk paths
  (on-tab ETW), sensor bridge (NVML/ADLX/HWiNFO), multi-tray + click-through mini-graphs,
  Authenticode cache / privacy indicators / Autoruns-lite.

**Activation gate (from the spec):** no Phase 5 chunks while Phase 4 parity work is open,
unless explicitly instructed. The spec also carries the standing guardrails: zero-dep
ngtm-core, no serde/toml/tokio without owner approval, no per-process syscalls on the
1 Hz tick (heavy inspection on-demand/throttled/cached), hot-path budget protection
(re-run `--bench 200` on hot-path-touching chunks), `catch_unwind`-isolated workers,
lenient `key=value` persistence, standard user by default + on-demand UAC via the
elevated-child pattern.

## Current focus

Phase 1 complete (1.1–1.5c; NT bulk 1.1b **LANDED** `29834ad` — NT primary, Toolhelp fallback). **2.1–2.3 done** —
the app window now shows a live process list. Owner decision 2026-12-10: **keep GPUI, leave
egui-fallback scaffolding** (core/platform/tokens are toolkit-agnostic). Since: **friendly process
names** (`6232d52`, TM-style FileDescription display) + **double-click column auto-fit**
(`d22fb7c`) + **columns refit to window width on resize** (`6061cd7`) + **2.4b Run new task**
(`1beb3d1` — dialog + persistent toolbar slot: Run new task / End task) + **2.4c pass 1 glyph
icons** (`3da6035`: hand-drawn 16px PathBuilder glyphs, nav + toolbar) + **2.5 Performance page**
(`3a84429` — sparkline cards from the ring buffer) + **app identity icons** (tonight: shell-icon
extraction → dependency-free BMP → icon worker thread → reserved row slot; owner rule **with an
icon, drop the file extension from the displayed name**). Overnight 2026-12-11 (owner asleep,
autonomy granted): done tonight — 2.4b, 2.4c pass 1, 2.5, app identity icons, 2.6a Startup,
2.6b Services, 2.6c Details, **2.7a Users, 2.7b tray + global hotkey**, hide-to-tray fix
(`1c0be82`), **2.9 column machinery on all tabs** (`c18a863` — Startup/Services/Users behave
exactly like the Processes list: sort cycle, drag resize, autofit, refit), **2.9b visible
scrollbars on every page + scroll-extent fix** (`3ca9d8e` — owner reported the four non-
Processes tabs had no scrollbars; fixed the missing bar AND the dead wheel-scroll extent).
**Owner visual pass CLOSED 2026-12-11 ("Looks good").** Owner directive (15:48 UTC): **"Keep going
until you're ready to start 3.4"** — working the Phase 2c polish queue (Details live-refresh ✅
`2662f23` → Services context menu → svchost service name → on-demand UAC → Disk column), then
3.1 themes, stopping at 3.4's starting line to report. **Update 2026-12-11 evening:** owner
engaged on methodology ("do it" 20:02 UTC), benchmark round 1 ran to completion 20:23 UTC and
was reported — gates cleared (methodology agreed, TM baseline re-measured same-method, ProcExp
N/A → scripted counters). See the 3.4 board line + HANDOFF. Owner feedback round
(16:18 UTC) landed as `03f28f4` (Disk "MB/s" unit, generic icon for icon-less rows, no DOS
window on launch — direct-exe schtasks pattern); live instance pid 15308 on `03f28f4`.
**Update 2026-12-11 (20:34 UTC round):** owner picked grouping parity (option a) plus a visual
spec — indented children, group-wide hover wash in the mouse-over shade, per-column utilization
heat gradient incl. header totals (TM screenshot reference). Implemented + tested (220/0/7),
release delivered as pid 2280. See the 3.5 board line + HANDOFF.
**Update 2026-12-11 (23:05 UTC round):** **Phase 3 COMPLETE** — 3.2 + 3.3 buildable scope
landed, portable exe verified standalone, delivered pid 9336. Owner ruled the 3.3
distribution blockers (cert + Scoop deferred; update infra acknowledged; Inno Setup on the
owner to-do list). Owner authored `docs/post_parity_roadmap.md` (Phases 5–8 spec) — now
referenced on the board as **Phase 5+**; that is the post-parity work queue.
**Update 2026-12-11 (23:10 UTC round):** owner reframed **Phase 4 = feature parity for each
tab**, Processes tab first (Net column in Mbps), then Performance, then each tab in turn.
**4.1 in progress**: ETW spike done (standard-user ETW denied — privilege strategy is an
owner decision), core `NetRates` model + the full Net column (sort/resize/autofit/refit,
"—"/"0 Mbps"/"↑ ↓ Mbps" bands) landed with tests (suite 242/0; bench p50 1.07 ms). Net
worker (4.1b) waits on the privilege ruling.

## Worker log (running)

| Chunk | Session / run | Status | Commit |
|-------|---------------|--------|--------|
| 1.5a services | `f88dde48` | ✅ reviewed + committed | `b72d0ae` |
| 1.5b startup apps | `f88dde48` / run `75c249da` | ✅ reviewed + committed | `8dd20fc` |
| 1.5c users/sessions | `f88dde48` / run `9911d3ce` | ✅ reviewed + committed | `13dd68a` |

## Worker policy

Up to **one** spawned subagent. Dependent/coupled work stays with `lead`. Each spawn: bounded
objective, explicit write scope, verification command, fixed report format. **Worker never commits**
(lead reviews `git diff` and commits — one verified change per commit). Reuse the same worker session
for follow-up chunks via `sessions_send`. Lead holds concurrent code edits while a worker runs to
avoid build pollution.
