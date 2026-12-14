# NGTM — Handoff

## Phase 6 (in progress, 2026-12-13) — diagnostics & lock tools

- **6.1 Ports tab (commits 7d19d68 data, 7a63e64 UI):** GetExtendedTcpTable/UdpTable
  owner-PID join (v4+v6), 7-entry nav, ports page w/ query + listening-only filters,
  context menu, live 2s refresh while open, hermetic live-listener test.
  **Column-alignment fix (this round):** display order is Proto,Local,LocalPort,… (Proto=idx0,
  Local=idx1) per `cell_text`+header CELLS, but `initial_cols` widths/mins and `auto_fit_width`
  mins were written Local-first and `flex` pointed at idx0 — so the flexible column was the
  wrong one (Proto got flex, Local got PROTO_W). Fixed: widths `[PROTO_W,0.0,…]`, mins
  `[MIN_PROTO,MIN_LOCAL,…]`, `flex=1`. Tests updated (`initial_cols_and_chrome` w[1]/flex1,
  `ports_tab_renders_filters_and_sorts` reads `w[flex]`). `auto_fit_tracks_widest` string
  corrected to a true 32-char name. All 7 ports tests green.
- **6.2a lock-finder platform layer (commit f84b5b5):** `locks.rs` deep scan walks
  SystemExtendedHandleInformation (class 64), matches by (volume serial, file index) via
  GetFileInformationByHandle. Empirical entry layout for build 26100: entries at abs offset
  16, stride 40, UniqueProcessId at +8, HandleValue at +16 (documented windows-sys order does
  NOT match — do not "fix" offsets back). RM fast path degrades to empty (RmStartSession
  rc=160 here). 417 insertions, 5 hermetic tests.
- **6.2b lock-finder UI (this round):** `lock_finder.rs` modal (path input + Scan + scrollable
  locker list w/ Jump/End/Close), opened by a FIXED Ctrl+Shift+F chord in `on_key` — deliberately
  NOT a `settings::Action` (adding one shifts the settings-dialog rebind rows and breaks the
  hardcoded-coordinate settings tests). Worker thread `ngtm-locks` + `pump_lock_finder` drain;
  deep-scan deadline 2s, elevated `--close-handle <pid> <handle>` child (20s). `main.rs`
  `--close-handle` CLI mode. Suite: ngtm-ui 219/0, platform 83/0, core 32/0, app 2/0.
- **6.3 Details sub-tabs (this round):** Overview/Environment/Modules strip on the Details
  page (segment control, 5.2 pattern). Platform `proc_inspect.rs`: `peb_info` (PEB env block
  + CWD), `modules` (Toolhelp snapshot), `dir_exists`. Empirical offsets (build 26100, probe
  `peb_offset_probe` #[ignore]): PBI buffer must be EXACTLY 48 bytes (64 gets an 8-byte
  length header PREPENDED, 96+ rejected STATUS_INFO_LENGTH_MISMATCH); PebBaseAddress at +8;
  ProcessParameters at PEB+0x20; Environment at PP+0x080; CWD DosPath ptr at PP+0x040.
  GOTCHA: ReadProcessMemory FAILS WHOLE when a big read crosses an unmapped page boundary
  (256 KB env read, 64 KB string read) — all remote reads are chunked (env 4 KB, strings
  256 B) with NUL early-exit. UI: `details_ensure_fetch` pid+tab gated (called from
  load_details — no-op per tick — and the tab listener); PATH dir-split flags dead entries
  in `theme.danger`; CWD row on Environment. Suites: ui 223/0/1, platform 87/0/12.
- **6.4a Threads sub-tab + wait chains (this round):** platform `threads.rs` —
  `thread_snapshot` (Toolhelp snap + per-thread OpenThread/priority/exit/cpu; start address
  via NtQueryInformationThread class 9), `wait_chains` (advapi32 wait-chain session + per-thread
  GetThreadWaitChain, cycle flag). Empirical facts (build 26100, probes removed after use):
  `GetThreadTimes` FAULTS if any of the four FILETIME pointers is NULL (all four required);
  NtQit class 9 returns ACCESS_DENIED under QUERY/QUERY_LIMITED but works under ALL_ACCESS
  (thread_info tries ALL first, LIMITED fallback → start degrades to 0, R6);
  **GetThreadWaitChain rejects NodeCount > WCT_MAX_NODE_COUNT=16 with INVALID_PARAMETER(87)**
  (count=64 → gle=87 on every call; count=16 → ok) — winapi wct.rs constants re-declared
  (WCT_GETINFO_ALL_FLAGS=0x7, CHAIN_CAP=16). UI: 4th Details tab (Threads) — rows
  TID/Start/Priority/State/CPU-delta-since-baseline (baseline captured on first fetch per
  pid, reset on pid change), "Analyze Wait Chain" button (sync query), cycle rows get the
  danger wash + ⚠ deadlock tag, 2 s refresh via the frame pump (Ports-pattern counter, only
  while the tab is open). Hermetic two-thread mutex deadlock test verifies cycle detection.
  Suites: platform 90/0/12 (+3), ui 225/0/1 (+2).
- **6.4b stack snapshots (this round):** platform `stacks.rs` — dynamic dbghelp.dll
  (LoadLibraryW+GetProcAddress, OnceLock cache; NO static import — RAM ceiling) with
  StackWalk64/SymInitialize/SymFromAddr/SymCleanup. x64: suspend → GetThreadContext
  (CONTEXT_ALL_AMD64) → seed frame RIP/RSP/RBP (AddrModeFlat=3) → walk (NULL fn-table
  routines = pure context walk) → resume on every path. Read callback is chunked 4 KB
  (6.3 page-boundary rule). Module attribution via psapi (EnumProcessModulesEx +
  GetModuleInformation + GetModuleBaseNameW, Win32_System_ProcessStatus feature). Symbol
  server OFF by default: `StackOptions.symbols` + `SRV*<cache>*https://msdl.microsoft.com/
  download/symbols`, cache %LOCALAPPDATA%\NGTM\symbols. Settings: `symbols=` +
  `symbol_cache_dir=` ini keys (NO dialog row — hardcoded test geometry forbids it; the
  Threads tab carries an "MS symbols" toggle chip that persists through settings.ini).
  UI: Threads tab rendered inline in processes.rs (per-row Stacks buttons need listeners;
  pure `threads_page` removed, `priority_label`+`caption` kept). Hermetic tests: parked
  sibling-thread walk yields frames; bogus pid/tid degrade empty; symbols default off;
  settings round-trip; harness test captures a live own-thread stack.
- **6.5 Chromium attribution (this round):** `ngtm_core::chromium_role(cmdline) ->
  Option<&'static str>` — pure classifier (`--type=renderer|gpu-process|utility|
  crashpad-handler|zygote`, `--extension-process` wins over type; standalone-token match,
  `--msg=--type=x` never matches) + tests. UI: `role_map: HashMap<u32, &'static str>` on
  the view, filled lazily by `update_role_tags` in apply_frame — ONE cmdline read per new
  member pid, only for Chromium-family roots (chrome/msedge/msedgewebview2/brave/opera/
  vivaldi/code/electron), pruned to live pids; member rows render "name (Role)" via
  `member_friendly`. Platform `wsl.rs`: `wsl_distros()` (wsl.exe --list --quiet, UTF-16LE
  decode) + `parse_wsl_list` + tests (live probe #[ignore]) — UI hook deferred (roadmap
  marks it optional; zero overhead when absent). Tree-view tagging deferred (Grouped is
  the default surface; Details already shows the full cmdline).
- **6.6 --json CLI + context-menu hooks (this round, commit pending):** core adds
  `json_escape`/`json_str` (RFC 8259, zero-dep). `main.rs`: a `--json` flag anywhere in
  args switches `--list`/`--tree` to JSON and adds modes `--ports [json]`, `--locks <path>
  [json]` (deep scan, 2 s budget), `--inspect <pid> [json]` (details+PEB+threads+wait-cycle).
  New `crates/ngtm-app/tests/cli_json.rs` — CARGO_BIN_EXE_ngtm runs the real binary, a
  minimal structural RFC 8259 validator + 4 tests (list/tree/ports shape + validator
  self-check on malformed input). Platform `shell.rs`: `set_clipboard_text` (Win32
  DataExchange CF_UNICODETEXT=13/GMEM_MOVEABLE=2 GlobalAlloc→clipboard owns the HGLOBAL;
  `Win32_System_DataExchange` feature added to the workspace) + `open_in_terminal` (wt.exe
  -d dir, cmd /k cd fallback) + hermetic tests (clipboard round-trip, empty-path guard).
  UI: process context menu appends Copy path / Copy command line / Copy PID / Open Folder
  in Terminal AFTER "Create dump file" (earlier positions never shift); est_h formula for
  the Process arm updated 6→10 items, 2→3 separators. gpui 0.3 has no entity-listener
  clipboard, so copy goes straight to Win32. Suites: core 34/0/1, platform 97/0/13,
  ui 227/0/1, app cli_json 4/0.
- **Phase 6 COMPLETE (2026-12-13):** full suite green (app 6/0, core 34/0/1,
  platform 97/0/13, ui 227/0/1 — 0 failures); deployed pid 19488 @ 78.7 MB (settled;
  80.7 transient at launch), `--list --json` verified on the deployed exe. Final report
  delivered to owner. Owner visual pass still open: 5.2 switcher / 5.3 confirm modal /
  6.x Details surfaces (Threads tab, Stacks buttons, symbol chip, new menu items).

## Round 37 (2026-12-13) — search-bar reset-on-blur + clear X (owner ask), Phase 8.1 flight recorder

- **Search-bar UX LANDED (`c5eedb6`):** owner: clicking away
  resets the bar to the "Search processes." placeholder; a small clickable X trails the text
  and clears it; clicking away while empty also resets. `widgets::top_bar` gained a
  `clear: Option<impl IntoElement>` param (rendered inside the pill after the caret; only
  processes.rs:8233 calls top_bar). processes.rs render: a blur-reset transition at the top
  (`!focused && view_focused && query non-empty && no menu/dialog/settings/confirm/gov-log
  open` → clear query), then `view_focused = focused`. The X is a 16×16 `#search-clear` div
  (× glyph, wash bg, cursor_pointer) passed only when query is non-empty; its handler clears
  the query + refocuses the view. Test `search_blur_resets_and_x_clears` (keyboard_tests):
  blur-reset half asserts query drops on a focus-loss draw; X half sets a query then
  click-scans the top bar at y=24 (x 100..880 step 2, closing any dialog/menu that opens) and
  asserts some x empties the query. GOTCHA: the old hardcoded pill-scan range missed the X —
  the pill centers in whatever space is left after leading brand + wide trailing page actions,
  so an empirical full-width scan (closing side-effect dialogs) is the robust hit locator.
- **Phase 8.1 SPIKE-ATTRIBUTING FLIGHT RECORDER LANDED (this round):** core `flight.rs` —
  `NameInterner` (dedupe names → u32, `Arc<str>` table), `Contributor`/`BucketAttribution`
  (Copy, 16 B/contributor), `top_cpu_contributors`/`top_disk_contributors` (top-3 from
  ProcCounters deltas; net/GPU slots reserved), `FlightRecorder` bounded ring, frame-path
  `SpikeAttribution`/`compute_attribution` (resolved Arc<str> names). Sampler: `num_cpus`
  resolved once; `compute_attribution(pv, procs, wall_ns)` per tick (before `prev_frame` is
  moved into delta) → `SampleFrame.attr`. UI: `PerfHist.attr` ring parallel to the CPU bucket
  (pushed in apply_frame's `snap.valid` gate via `push_attr`); `hover_text` appends a "top:"
  line for cpu-total + disk graphs. Tests: core flight 6 (interner dedupe, top-3 CPU/disk,
  intern-to-display, evict, structural + scale 3,600-bucket <3 MB bound), ui 2 (spike tooltip
  names an EXITED process at an earlier index; existing hover readout). GOTCHA: core is
  zero-dep so the heap ceiling is a STRUCTURAL bound (`cap * size_of::<Bucket>()` — VecDeque is
  a contiguous ring), not a live heap-walk. GOTCHA: `[SpikeContributor::default(); n]` needs
  Copy — build the 3-array via `empty3()`. Next: 8.2 per-file disk paths.
- **Phase 8.2 PER-FILE DISK PATHS LANDED (this round):** platform `disk_worker.rs` mirrors
  `net_worker` (on-demand UAC child): Kernel-File `{EDD08927-…}` + Kernel-Disk
  `{C7BDE69A-…}` (verified via `logman query providers`), one real-time session +
  `EnableTraceEx2` on both, per-(pid, path) aggregation → `FILEIO` lines ~1 Hz; parent
  start/tail/stop + background runas launch. `main.rs --disk-worker` CLI. UI: "Disk
  Activity..." process-menu item (15th; est_h 14→15), modal panel (rows + status +
  Retry-elevation fallback for declined UAC), Escape closes, worker torn down on close,
  apply_frame drain. Tests: platform disk_worker 6, ui disk_panel 1 + gov est_h update.
  GOTCHAs: `parent_alive` must NOT TerminateProcess the parent (copy net_worker's
  OpenProcess+CloseHandle); FILEIO parse needs `splitn(5)`. R3 caveat: Kernel-File payload
  layout is community-reported, unverified live (like 4.1 net) — first elevated run is the
  empirical decode.
- **Phase 8 remaining** (roadmap §7): 8.3 sensor bridge (nvml/ADLX/HWiNFO) → 8.4
  multi-tray/mini-graphs → 8.5 trust/privacy/Autoruns-lite. Per-chunk protocol unchanged
  (targeted tests → HANDOFF + memory + commit); close with ONE full suite + single deploy +
  RAM ≤80 MB check + final report.

## Round 38 (2026-12-13) — Phase 8.3 sensor bridge (user-mode thermals, zero drivers)

- **8.3 LANDED (this round):** core `sensors.rs` — pure model (`SensorReading`,
  `SensorKind` incl. `is_cpu()`, `SensorUnit::suffix/display`, `SensorSnapshot` with
  `merge` + `SensorSource` Nvml/Hwinfo/None). Cardinal rule: **never fake 0°C** — 0 readings
  are dropped, unavailable sensors are absent. Platform `sensors.rs` — NVML via dynamic
  `LoadLibraryW("nvml.dll")` + `GetProcAddress` (ANSI names! `FARPROC = Option<fn()->isize>`;
  concrete per-signature transmute via `proc!` macro — generic `transmute::<usize,T>` is E0512);
  `sample_sensors()` merges NVML (GPU core temp/fan/power) + HWiNFO (`Global\HWiNFO_SENS_SM2`
  read-only map; bounds-strict `read_u32_at`/`validate_hwinfo_header`, bails empty — layout
  not public, opt-in readers only). GOTCHAs (windows-sys 0.61): `OpenFileMappingW` arg order
  is (dwDesiredAccess, bInheritHandle, lpName); `MapViewOfFile` returns
  `MEMORY_MAPPED_VIEW_ADDRESS` struct → `.Value`. UI: `page()` gained `sensors: &SensorSnapshot`
  param (positional — 3 test call sites + processes.rs:7377 updated); CPU page appends
  Temperature/Package-power rows (HWiNFO when present), GPU page appends GPU-power/Fan-speed
  rows (NVML; core temp stays PDH's). View: `sensors_snap`/`sensors_tick` fields, sampled
  every 2nd frame while the Performance tab is open (apply_frame). Tests: core sensors 4,
  platform sensors 4 + `live_sensor_probe` #[ignore] (VERIFIED on this box: RTX 5080 →
  45.0°C / 33 RPM / 34.1W), ui `page_renders_sensor_rows` smoke. `perf_disk_page_tm_statics_render`
  flaked once under parallel load (formatted-size poll) — passes alone, known load-flake.
- **Phase 8 remaining:** 8.4 multi-tray metrics + detached click-through mini-graphs →
  8.5 trust/privacy/Autoruns-lite → close (ONE full suite + single deploy + RAM ≤80 MB +
  final report).

## Round 39 (2026-12-13) — Phase 8.4a multi-tray metric icons

- **8.4a LANDED (this round):** platform `tray_metrics.rs` — pure model (5 slots CPU%/RAM%/GPU
temp/CPU temp/Net; 48-bit pack/unpack with u8::MAX/u16::MAX n/a sentinels; `metric_icon_rgba`/
  `metric_icon_mask` charcoal tile + vertical fill bar — no fonts, legible at 16 px; tips carry
  exact values). shell.rs: `spawn_shell(hwnd, tray_mask)`; ShellState + tray_mask/values/
  last_tips/metric_icons/metric_added/brand_icon/tray_added/taskbar_msg; WM_METRICS (WM_APP+3,
  wParam=low32, lParam=net) → refresh (skip when tip unchanged); "Tray metrics" tray submenu
  (5 checkable toggles, MENU_METRIC_BASE=110) → flip mask + NIM add/remove +
  ShellEvent::TrayMetrics(mask) → UI persists ini; **TaskbarCreated** atom → re-add brand +
  enabled icons (explorer restart survival); metric cleanup in WM_DESTROY (state still live —
  post-loop would be use-after-free); `post_tray_metrics(hwnd, &v)` public. settings.ini:
  `tray_metrics=<mask>` (lenient, &0x1F). UI: lib.rs spawn passes `tray_metrics_mask()`;
  apply_frame posts 1 Hz snapshot (delta cpu/mem/net + sensors_snap temps when temp bits set;
  sensor refresh now also gated on temp-icon bits, tab-independent). Tests: tray_metrics 6,
  shell live probe 5-icon spawn+post+retire (#[ignore], verified), settings round-trip, hover
  test clamp fix. **GOTCHA (latent 8.2):** `menu_items_track_hover_state` broke silently when
  est_h went 14→15 — panel renders at CLAMPED y, raw menu.y hover lands one item low; tests
  must replicate the clamp (gov-log pattern). Suite: ui 248/0/1, platform 129/0/15, core 61/0/1.
- **Phase 8 remaining:** 8.4b detached click-through mini-window → 8.5 trust/privacy/
  Autoruns-lite → close (ONE full suite + single deploy + RAM ≤80 MB + final report).

## Round 40 (2026-12-13) — Phase 8.4b detached click-through mini-graph

- **8.4b LANDED (this round):** platform `mini.rs` — pure model (MiniRing 60-slot f32 ring,
  `ordered()` oldest→newest; `mini_graph_rgba` 220×80 charcoal tile + grid rows + accent
  polyline, right-aligned fill, 2px Bresenham-ish steps). shell.rs: `MiniBoot { open, opacity,
  x, y, clickthrough }` (3rd spawn_shell param); second window class "NGTMMini" (WS_POPUP +
  WS_EX_TOPMOST | WS_EX_LAYERED [| WS_EX_TRANSPARENT]); MiniState in GWLP_USERDATA (ring +
  clickthrough + tx clone); WM_MINI_DATA (WM_APP+4, wParam = CPU% hundredths) UI→shell
  forward→mini push+invalidate; WM_PAINT = SetDIBitsToDevice of the pure painter (top-down
  32bpp DIB); WM_NCHITTEST = HTCAPTION drag-anywhere unless click-through; WM_EXITSIZEMOVE →
  ShellEvent::MiniConfig(x,y) persist; tray menu "Mini graph" + "Mini click-through"
  checkables (MENU_MINI=104/MENU_CLICKTHRU=105) → create/DestroyWindow / ex-style flip →
  ShellEvent::MiniToggled(bit0 open, bit1 ct) → ini; shutdown destroys mini BEFORE shell
  window (WM_SHELL_SHUTDOWN); `post_mini_sample(hwnd, pct)` public. settings.ini: mini_open/
  mini_opacity(10..100)/mini_x/mini_y/mini_clickthrough (lenient). UI: mini_boot() accessor;
  apply_frame feeds CPU% 1 Hz while open; pump persists MiniToggled/MiniConfig. GOTCHA:
  windows-sys 0.61 keeps BeginPaint/EndPaint/InvalidateRect/PAINTSTRUCT in Graphics::Gdi
  (not WindowsAndMessaging), RECT in Foundation. Tests: mini 4 + shell mini live probe
  (#[ignore], verified: open+samples+retire). Settings round-trip + clamp tests.
- **Phase 8 remaining:** 8.5 trust/privacy/Autoruns-lite → close (ONE full suite + single
  deploy + RAM ≤80 MB + final report).

## Round 41 (2026-12-13) — Phase 8.5a Details Security sub-tab

- **8.5a LANDED (this round):** platform `process_security.rs` — `ProcessSecurity` pure
  struct (user/integrity/elevated/dep/aslr/cfg, all Option = R6 em-dash), `security_of_pid`
  (OpenProcess QUERY_LIMITED → OpenProcessToken → TokenUser [reuses process_details
  read_token_user, now pub(crate)] + TokenIntegrityLevel(25) SID last-sub-authority RID →
  `integrity_label` pure (0x1000/2000/3000/4000 → Low/Medium/High/System) + TokenElevation(20)
  → bool; mitigation queries via GetProcessMitigationPolicy with LOCAL repr(C) flag mirrors
  (Win32_System_SystemServices feature NOT enabled — DEP {u32 flags, bool permanent},
  ASLR {u32}, CFG {u32}; bits DEP/CFG=1, ASLR=1|2). UI: DetailsTab::Security (5th tab,
  after Threads) + `security_page` (field rows; `on_off_label` tristate pure helper + test);
  `details_security` pid-gated fetch in details_ensure_fetch; init + clear + render arm.
  Tests: platform 3 (label map, invalid pid, self-process readable) + ui
  `security_tab_fetches_and_degrades`. GOTCHA: windows-sys 0.61 field is `TokenIsElevated`
  (not TokenElevation); OpenProcessToken lives in System::Threading; mitigation structs in
  SystemServices (feature off → local mirrors). Suites: core 61/0/1, platform 136/0/16,
  ui 251/0/1.
- **Phase 8 remaining:** 8.5b Authenticode cache → 8.5c privacy + startup expansion →
  close (ONE full suite + single deploy + RAM ≤80 MB + final report).

## Round 42 (2026-12-14) — Phase 8.5b Authenticode signature cache

- **8.5b LANDED (this round):** platform `signature.rs` — pure `SigVerdict` (Signed/
  Unsigned/Unknown + label), `SigCache` (bounded insertion-ordered (path, mtime-secs, size)
  → verdict map, FIFO eviction, unit-tested), `file_key_of` (stat), `verify_cached`
  (cache-first), live `verify_signature` via windows-sys `Win32_Security_WinTrust`
  bindings (workspace features + `Win32_Security_Cryptography` added — WINTRUST_DATA is
  cfg'd on it) — WinVerifyTrust(null hwnd, GENERIC_VERIFY_V2, WTD_CHOICE_FILE, UI_NONE,
  REVOKE_NONE, STATEACTION_IGNORE); hr 0→Signed, 0x800B0100→Unsigned, else Unknown (R7:
  garbage PE = TRUST_E_SUBJECT_NOT_TRUSTED → Unknown, never guess Unsigned). UI: Security
  tab gains "Digital signature" row; fetch rides the pid-gated Security fetch via
  `exe_path_of_pid` + `verify_cached`; `details_sig_cache` (cap 256) survives selection
  changes. Tests: signature 3 pure + live probe #[ignore] VERIFIED (kernel32.dll Signed,
  signature-stripped whoami.exe copy Unsigned, missing → Unknown). GOTCHAS: WinVerifyTrust
  binding takes *mut c_void + *mut GUID; WINTRUST_DATA needs Win32_Security_Cryptography
  feature; a fake "MZ" file is NOT unsigned (subject-not-trusted).
- **Phase 8 remaining:** close (ONE full suite + single deploy + RAM ≤80 MB + final report).

## Round 43 (2026-12-14) — Phase 8.5c Startup expansion (machine-wide Run visibility)

- **8.5c LANDED (this round, scoped):** platform `startup.rs` — new `StartupLocation::
  RegistryRunMachine`; the plain HKLM Run key now reports as machine-wide (was mixed into
  `RegistryRun`); `StartupApp.machine_wide` flag (both collect sites). UI `StartupRow.
  machine_wide` rides through `build_rows`; Startup menu greys Enable/Disable for
  machine-wide rows (`can_toggle = !subkey.is_empty() && !machine_wide`) — HKLM writes need
  elevation, so the toggle is gated rather than offered-then-failing. Test updated:
  `every_run_key_value_appears_in_the_list` now checks HKCU→RegistryRun / HKLM→
  RegistryRunMachine separately. Suites: core 61/0/1, platform 139/0/17, ui 251/0/1.
  DEFERRED (roadmap 8.5 remainder, not blocking close): Scheduled Tasks section, non-MS
  services filter, cam/mic privacy badge, elevated-helper toggles — all need new UI
  surfaces/COM and are logged as Phase 8 follow-ups.

## Phase 8 CLOSED (Round 43 close)

- ONE full suite run: core 61/0/1, platform 139/0/17, ui 251/0/1 — all green.
- Release build clean; deployed pid 19632, working set steady 73.9–75.6 MB over 2+ minutes
  of sampling (≤80 MB budget held; earlier "NOT RUNNING" readings were a monitoring
  artifact — the process was alive the whole time).
- Commits: 8.3 `49e8105` · 8.4a `d4a5267` · 8.4b `1cd1e35` · 8.5a `27cd589` · 8.5b
  `5cda5d6` · 8.5c `83fb14f`. Deferred (logged, not blocking): Scheduled Tasks section,
  non-MS services filter, cam/mic privacy badge, elevated-helper toggles.

## Round 44 (2026-12-14) — 8.5c tail + release hardening (owner: "1 then 2")

- **8.5c tail LANDED (`d2606d3`):** platform `schtasks.rs` (read-only logon/boot task
  visibility via the `C:\Windows\System32\Tasks` XML tree — pure `parse_task_xml` +
  depth-capped walk, Microsoft subtree skipped; rows ride the Startup table through
  `StartupLocation::ApprovedTask`, no toggle); `services.rs` gains `image_path`
  (QueryServiceConfigW first token) + pure `is_microsoft_path`; UI Services toolbar
  "Hide Microsoft" pill (Ports-pill affordance, filters via `resort_services`); platform
  `privacy.rs` (ConsentStore webcam/microphone `NonPackageDevices` `LastUsedTimeStop==0`
  counts → status-bar "Cam n · Mic n" when active, page-activation cached); `set_startup_enabled`
  gains a hive param (hkcu/hklm) + `--set-run <hive> <subkey> <name> <on|off>` headless CLI
  (svc_cli contract) + elevated menu routing for machine-wide rows (2.c4 pattern).
  Tests: schtasks 4+live, services heuristic, startup hive errors, set_run CLI 2, privacy
  hermetic; full suites green (core 61, platform 164, ui 251, app 7).
- **Release hardening LANDED (this round):** exe VERSIONINFO 1.0.0.0 (verified via
  VersionInfo); README rewritten (features/CLI/run); `--bench 200` re-baselined:
  **p50 1.00 ms / p99 1.36 ms** (target ≤3 ms; Phase 3b baseline p50 ~1.19 ms — no
  regression). Deployed pid alive 2+ min @ 76–77 MB.
- **Remaining follow-ups (none blocking):** per-process cam/mic badge (store maps devices,
  not processes), Task Scheduler enable/disable (COM + elevation), installer/packaging.

## Round 45 (2026-12-14) — owner UI batch: search pill, icons, sidebar Settings, Startup Delete

- **LANDED (`d8b2b29`), all four owner items:**
  1. Search pill: `"Process Search"` placeholder shows only when unfocused
     (`widgets::top_bar`); X handler clears query, sets `view_focused=false`, calls
     `window.blur(cx)` + `cx.stop_propagation()` — gpui mouse listeners bubble
     innermost-first, and the root/top-bar `on_mouse_down` focus handlers would
     otherwise re-focus the pill (root handler ~line 9181). Test
     `search_x_clears_and_blurs` (click focus → type → scan-click X → assert blur).
  2. `ngtm_desktop.ico` regenerated full-bleed (256 canvas, tile edge-to-edge,
     logo ~86%; alpha fill fraction 1.000). Tray ico left at HEAD: it was already
     full-bleed; a pulse-line redesign was out of scope and read worse — reverted.
  3. Settings = bottom-anchored sidebar nav row (icon+label, nav-row design), row
     center (100, 573); toolbar gear deleted. GOTCHA: gpui dispatches one click to
     BOTH the settings dismiss layer AND the row underneath (both handlers fire),
     so the outside-click dismiss test moved to (750, 300) — off the row.
  4. Startup menu: `Delete` candidate added (Enable/Disable/Delete/Open file
     location); `MenuTarget::Startup` carries `source_subkey`/`source_folder`;
     platform `delete_startup_entry` (hermetic `delete_removes_folder_file`);
     CLI `--del-run <source-subkey> <source-folder> <value-name> <approved-subkey>`
     (hklm root hardcoded); UI test `startup_menu_carries_delete_target_fields`.
- **Trailing-toolbar shift gotcha:** the top-bar trailing group is right-anchored
  (center pill wrapper is `flex_1`), so deleting the 36px gear shifted every
  trailing element +44px (36 + gap_2). View-mode switcher test constants are now
  GROUPED/FLAT/TREE_X = 304/366/418 (was 260/322/374).
- **Startup-impact question (R7, honest answer):** NOT locally estimable — Task
  Manager's startup-impact rating comes from Microsoft boot telemetry/ETW tracing,
  not any public local API. No fake proxy shipped. If the owner wants a real
  number later: own boot trace (wpr boot trace / Windows Performance Recorder)
  per-process startup cost — heavy, not scheduled.
- Suites: core 61/0, platform 146+18ign, ui 254+1ign (+3 doc), app 8 (4 lib +
  4 cli_json). Deployed from clean tree (pid alive, 75 MB); scratch/ purged.

## Round 46 (2026-12-14) — owner batch: pill focus scope, taskbar icon, tooltips, manual, review brief, General settings

- **1. Search focus scope (owner regression):** caret/pill now activates ONLY on clicks
  inside the pill. New `pill_focused: bool`; typing sets it; `widgets::top_bar` gained
  `cx` + optional `pill_click` callback (stop_propagation); top-bar clicks reset
  `pill_focused` but KEEP text; root clicks reset AND clear the query (event-driven wipe).
  Scan tests re-arm `v.query` + `win.draw()` before each probe (X renders only with text).
- **2. Taskbar icon (owner-confirmed fixed):** assets were already correct (full-bleed,
  all 8 sizes, alpha fill 1.000). Root cause: the window carried NO icon (WM_GETICON 0),
  so the taskbar used the exe group-icon fallback through the shell icon cache, which
  rendered tiny; cache clears didn't stick. Fix: `shell::set_main_window_icon()` sends
  WM_SETICON (big+small) with icon 101 to the visible "NGTM" window (EnumWindows, process-
  own); `ui()` in main.rs spawns a 10s retry thread (window appears after run() starts).
  Verified live: WM_GETICON non-zero post-launch. NOTE: my ctypes resource probes are
  unreliable (1812 even on shell32.dll) — trust PIL/PE parsing + live probes instead.
- **3. Tooltips:** `with_tip(el, text, anchor)` wraps a control's `on_hover` (400 ms dwell,
  `pump_tip` reveals; leave clears immediately); overlay div clamped to window bounds, top
  z-order, gated on `settings.tooltips`. Covered: Run new task, Freeze, Pick window, view-mode
  segments, nav toggle. Candidates if owner wants more: column headers, End task, search pill.
- **4. User manual:** `docs/USER_MANUAL.md` (~15.6 KB) — subagent-drafted from verified repo
  facts, reviewed.
- **5. Review handoff:** `CODE_REVIEW_BRIEF.md` (repo root) — architecture map, invariants
  (R6/R7, budgets, hermetic tests), known quirks, prioritized review areas, output format.
- **6. General settings section:** rows "Show hover tooltips" (default on), "Start with
  Windows" (HKCU Run value NGTM; `startup::autostart_set/unset/is_enabled`, state flips only
  on registry success — R6), "Start minimized" (`window.minimize_window()` once per launch,
  `minimized_applied` guard). Dialog body is now a fixed-height scroll viewport
  (`h(SETTINGS_DLG_H - 90)`, `w_full`, own ScrollHandle + scrollbar) so new rows never shift
  frozen test coords. GOTCHA: every section (incl. the "Keyboard shortcuts" LABEL) must be
  parented to `body`, not `panel` — one stranded label shifted everything +22px and broke
  3 settings tests. `win.read` closures take 2 args (`|v, _|`), `win.update` take 3.
- Suites: ui 257+1ign, platform 147+18ign, core 61+1ign, app 8. Release EXIT=0; deployed
  (pid 11024); owner visually confirmed the taskbar icon.

## Round 49 (2026-12-14) — Batch-3 external audit (owner-supplied) — workers/shell/rules/governor/filter fix sweep

- **Criticals fixed:** C1 `stop_disk_worker` leak (stop flag set first, detached cleanup
  thread: bounded child wait + TerminateProcess fallback + tail join, files removed only
  after both exits; pending-launch abort via shared stop flag) · C2 `OpenTraceW` failure is
  `INVALID_PROCESSTRACE_HANDLE` (u64::MAX), not 0 — all three consumers · C3 ETW child
  rework: `ProviderId == KERNEL_FILE` filter + zero-copy slice parsing (no per-event Vec
  copy), `mem::take` delta drains (no clone+sort of historical keys, no dead-pid retention),
  net protocol switched to per-window deltas of ACTIVE pids only (file growth O(activity),
  tail accumulates a window — `window_rates` replaces `rates_from_cumulative`) · C4 power-only
  rules survive `parse_rules` flush (`power_plan`/`keep_awake` count); `[governor]` section
  explicitly skipped · C5 shell: no double `DestroyMenu(sub)` (ownership follows a successful
  MF_POPUP attach), `LWA_ALPHA` scaled to 0..255, RGBA→BGRA swap on the DIB copy (`rgba_to_bgra`,
  unit-tested), `set_main_window_icon` guarded by `GetWindowThreadProcessId == own pid`.
- **Majors fixed:** M1 `stop_net_worker`/`stop_disk_worker` waits off the UI thread; shared
  `Arc<AtomicBool>` aborts a pending launch (late child closed, no endless tail); child
  cleanup order StopTraceW → CloseTrace → join; parent liveness = one SYNCHRONIZE handle
  polled (no recycled-pid re-OpenProcess) · M2 filter zero-alloc ASCII ci matcher + digit-gated
  stack pid formatting + `nan`/`inf` rejected in `parse_numeric`; query tokens cached on the
  view (`tok_cache`) · M3 shell loop INFINITE when minimize-to-tray off (WM_NULL wake on flip),
  `MiniState.clickthrough` synced on toggle, LR_SHARED icon never DestroyIcon'd, shutdown spin
  sleeps 5 ms, `open_in_terminal` cmd fallback passes dir via lpDirectory (no metachar
  injection), clipboard HGLOBAL freed on every error path · M4 governor: Above Normal (0x8000)
  demotes, no per-tick name clones (`GovSample<'a>` borrows), `live` map skipped when idle,
  config validation (finite 1..100 threshold, consecutive >= 1) · M5 rules: `above_normal`
  0x8000 in parse+render, cpu_sets range cap 1024 (OOM guard), `parse_mask` rejects 0,
  `eq_ignore_ascii_case` match_name + `ci_contains` cmdline, dead `!out.contains` dropped ·
  M6 already gated (`#[cfg(test)] mod etw_net_probe` — audit read an older revision).
- **Minors/nits fixed:** metric mask OnceLock cache + NIF_TIP-only modify when the bar height
  is unchanged + `InvalidateRect` bErase 0; disk tail window HashMap (was O(N^2) scan);
  dead `EVENT_COUNT`/`whitelised_guard`/`enabled`/`slot` param dropped; `disk_tail_finished`
  wired into the panel pump (mirrors net); `EVENT_TRACE_PROPERTIES` in a repr(C) stack struct
  (alignment guaranteed); governor dry_run/enabled flip clears demotion bookkeeping;
  governor mojibake (â€”/Â§ → —/§); keep_awake accepts "on" (governor parity).
- **Deferred (flagged):** ETW keyword narrowing (u64::MAX at level 5 kept — provider keywords
  are undocumented, narrowing risks silent data loss); shared `etw_session` helper extraction
  (~250 lines duplicated between the two children — bundle with the next ETW round);
  net/disk temp-file keep-open optimization (open/close per 1 Hz flush kept — negligible).
- **Suites at landing:** ui 259+1ign, platform 150+18ign, core 64+1ign, app 4+4+3+0+0+0,
  0 failures. New tests: rgba_to_bgra, window_rates, set_config_flip_clears_bookkeeping,
  power_only_rules_survive_and_governor_section_skipped, text_pid_substring_and_ascii_ci,
  governor Above Normal + config-validation assertions.

## Round 48 (2026-12-14) — external perf/memory/correctness audit (owner-supplied) — fix sweep

- **Criticals fixed:** C1 translation-table parse (`len>=4` + `chunks_exact(2)` slice of the
  ACTUAL length; old fixed `[u16;4]` cast panicked on 3+ pairs and skipped 1-pair PEs);
  C2 use-after-close in `per_process_extras` (early return after `drop_io_handle`);
  C3 UAC boundary hardened — `launch::arg_quote` (CommandLineToArgvW rules: trailing/quote
  backslash runs doubled, `"` escaped) on every elevated arg (svc/set-run/del-run/net/disk),
  plus main.rs validation: worker outfile/stopflag must be `ngtm-*` directly under %TEMP%,
  set-run hive/subkey/value allowlists, del-run source/approved subkey allowlists +
  `startup_folder_ok` (user/common Startup only) + path-shaped value-name rejection;
  C4 `capacity_of` read the 4th param (free bytes) — now 3rd (`total`);
  C5 `nets_static` reads sockaddr through raw ptr guarded by `iSockaddrLength` (no 28-byte
  ref over 16-byte alloc), retry loop capped at 4 + `size>0` check;
  C6 partial: `set_cap` trim now `shrink_to_fit`s when `capacity > cap*2`.
- **Majors fixed:** M4 `display_rows`/proc-row build gated behind `active_page == "Processes"`;
  M9 `gpu_location` ptype `0x12` (DEVPROP_TYPE_STRING); M10 six UI bugs (Run label, Ports/
  SettingsDialog thumb-drag arms, `collapsed_bg` Grouped-only guard, `move_selection` over
  `display_rows()`, both modal carets measure `text[..cursor]` w/ char-boundary walk);
  M2 create_time equality guards on `pair_map`, `total_disk_mbps`, apply_frame cpu/disk maps.
- **Minors fixed:** m1 caret-blink `!pill_focused` early-out + tooltip-leave notify; m5
  `IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED)` (Threading mod, const 21) w/ hypervisor-bit
  fallback; m6 stack `[0u16;512]` path buffers (heap fallback on 122) + in-place UTF-16 NIC scan;
  m7 HistoryBuffer cap 0 = truly disabled, GUI sampler runs 0; m8 bench `n.max(1)`, rules.ini
  read once, menu candidates +5 labels, `max_col_w` COL_GAP*6.0, `Batch end ({ok} of {total})`,
  GPU engine rings advance 0.0 for unreported engines; nit `sample_net` delegates
  `sample_net_split`; workspace version 1.0.0.
- **DEFERRED (flagged to owner, high regression risk bundled):** M1 NT-buffer IO counters
  (undocumented offsets — needs the empirical probe pass like past rounds), M2 full single-pass
  + `Arc<[ProcCounters]>`, M3 PerfData off UI thread (architecture), M6 sparkline decimation +
  hover repaint gating, M7 condvar sampler + bounded channel, M8 icon dedup by exe path,
  C6 full NameInterner wiring + f32 rings, m2/m3/m4 allocation churn, processes.rs split.
- **Suites at landing:** ui 259+1ign, platform 149+18ign, core 61+1ign, app 4+4+3+0+0+0,
  0 failures. Test contracts updated for intentional behavior changes: set_run bad-hive path
  now exits 2 "hive rejected" (main.rs validation before platform), caret blink gated on
  `pill_focused`, arrow-key nav over `display_rows()`, perf test pumps frames (GUI no longer
  keeps the Sampler ring — m7).

## Round 47 (2026-12-14) — owner batch: quality review, minimize-to-tray, perf label, scroll-bleed, Startup toolbar

- **LANDED (`27987f0`), all five owner items:**
- **0. Quality review of round 46:** verdict solid; two accepted minor notes — fixed-buffer
  (`PATH_BUF`) registry read degrades oversized values to "absent" (R6-safe, rare), and
  tooltip anchors are hardcoded per control (fine for a fixed toolbar layout).
- **1. Minimize to tray:** `settings.minimize_to_tray: bool` (default false; parse/to_string/
  round-trip test), General toggle row #4. `shell.rs`: `MINIMIZE_TO_TRAY: AtomicBool` +
  `set_minimize_to_tray`/`minimize_to_tray_enabled`; `apply_settings` mirrors the option in.
  Shell msg loop switched from blocking `GetMessageW` to `MsgWaitForMultipleObjectsEx(250ms,
  QS_ALLINPUT)` + `PeekMessageW(PM_REMOVE)` drain + iconic-poll: while on, `IsIconic &&
  IsWindowVisible` → `ShowWindow(SW_HIDE)` (tray/hotkey `SW_RESTORE` path already existed).
- **2. Perf refresh-interval button:** label now "Refresh interval" (was bare `window_label`),
  tooltip "History window for the performance graphs — currently {label}" at (760,24).
  `with_tip` generalized to `impl Into<String>`.
- **3. Scroll-bleed defect (owner-reported):** gpui dispatches wheel to EVERY listener whose
  hitbox contains the cursor (bubble phase) — the size-full settings layer caught it too.
  Fix: `.on_scroll(|_,_,cx| cx.stop_propagation())` on the dialog layer; body still scrolls
  (innermost-first). NOTE: gpui 0.3 name is `on_scroll` (`on_scroll_wheel` deprecated).
- **4. Startup toolbar:** `pub(crate) startup_sel: Option<usize>`; rows take `selected` param,
  left-click selects (accent wash, hover suppressed on selected), reload clears. Toolbar
  (Startup page, right of pill): Enable/Disable/Delete/Open file location, ids
  `("startup-toolbar", 0..4)`, tooltips, anchors 520/610/700/800 @ y=24. Gating via
  `startup_btn_enabled(row, btn)` mirrors menu: no sel = all inert; RunOnce (empty
  approved_subkey) greys Enable/Disable; Delete/Open always live when a row is selected.
  Actions reuse `startup_toggle`/`startup_delete_prompt`/`startup_open_location`.
- Tests added: `startup_toolbar_availability_mirrors_menu_gating`,
  `startup_selection_state_round_trips`, `minimize_to_tray_mirror_round_trips`.
  Suites: ui 259+1ign, platform 148+18ign, core 61+1ign, app 8. Release EXIT=0; deployed
  (pid 19916). FLAKE NOTE: two parallel `cargo test -p ngtm-ui` runs died at ~175/260 with
  no panic output ("test exited abnormally"); third parallel + full serial run green —
  harness race, not logic; re-run serial if it recurs.

## Round 36 (2026-12-13) — owner feedback round 3 (caret + hover bleed) + Phase 7 start

- **7.1 suspend/resume LANDED (69e6863):** platform `suspend.rs` — dynamic ntdll
  `NtSuspendProcess`/`NtResumeProcess` (windows-sys lacks the NT pair; locks.rs pattern),
  `suspend_block_reason` blocklist (csrss/wininit/lsass/smss/dwm + pid<=4), self-PID refusal;
  UI: `suspended: HashSet<u32>` (pruned to live pids in apply_frame — sampler carries no
  wait reasons, so zero tick syscalls), `toggle_suspend`, menu item appended after "Open
  Folder in Terminal" (batch-aware, label tracks state), muted name + "Suspended" tag in
  proc_row, FIXED Ctrl+Shift+S chord, `BatchOp::Suspend` (reversible → never confirm-gated).
  Tests: platform 4 (blocklist, real busy-loop CPU freeze/resume round-trip, self refusal,
  dead-pid degrade); ui 2 (set tracking + prune + blocklist degrade; chord toggle).
  GOTCHA: failed UI tests left orphan busy-loop cmd children (panic skips cleanup) — killed;
  tests that spawn children must kill on ALL paths or the orphan burns a core forever.
- **7.2 TOPOLOGY + RULES ENGINE LANDED (commit pending):** platform `topology.rs`
  (GetSystemCpuSetInformation snapshot — probe call FAILS by design, only `needed` matters;
  GetCurrentProcess lives in System::Threading; physical/SMT/NUMA/hybrid helpers +
  Physical-Cores-Only preset), core `rules.rs` (declarative Rule: match_name exact /
  match_path glob / match_cmdline substring, AND semantics, inert when keyless; hand-rolled
  INI parse/render round-trip; priority/io/cpu_sets/affinity parsers), platform
  `rule_actions.rs` (SetPriorityClass/GetPriorityClass, SetProcessDefaultCpuSets,
  SetProcessAffinityMask, IoPriority via dynamic ntdll NtSetInformationProcess class 24).
  UI: `rules` loaded once from %APPDATA%\NGTM\rules.ini (empty = hook gated off), new-pid
  sampler diff → `enforce_rules` (exe path + cmdline read once per new pid, role_map
  pattern; no tick syscalls). Tests: core 5, topology 2 (live machine), rule_actions 3,
  ui rules_enforce 1 (real child priority round-trip + junk degrade).
- **7.3 EcoQoS RULES LANDED (commit pending):** core `EcoQosMode` (system_default/
  force_enable/force_disable) + `ecoqos` ini key; UI `apply_ecoqos` (ForceDisable =
  set_efficiency_mode(false) + restore Normal over Idle; SystemDefault = deliberate no-op),
  `eco_watch` (pruned to live pids) + 5 s periodic re-assertion in apply_frame (Chromium
  re-throttles on minimize), "Apply rules to tree" menu item (name-only matching, children
  from new `last_ppid_map` — rows carry no ppid; appended, est_h 12). Tests: core 5,
  ui 5 (ecoqos idle-restore + re-assertion rewind; tree match count).
- **7.4 POWER PLANS + KEEP-AWAKE LANDED (`cfb4211`):** core `power.rs` pure
  ref-counted `PowerTracker` (Activate on first watcher, Restore only on last exit /
  graceful Drop; `mark_awake` is the UI's job after the platform call succeeds);
  platform `power.rs` (powrprof `PowerGetActiveScheme`/`PowerSetActiveScheme` + GUID
  parse/format mixed-endian round-trip + `SetThreadExecutionState` keep-awake;
  workspace Cargo.toml +`Win32_System_Power` feature); rules `power_plan`/`keep_awake`
  ini keys (parse+render round-trip); UI `power_tracker`/`power_watch` fields, activate/
  restore appliers, graceful-exit Drop restore, per-frame watcher prune.
  GOTCHA: powrprof returns ERROR_SUCCESS (**0**) — the MSDN "nonzero" note is wrong for
  this pair (verified: ok=0 + valid GUID + err 0); SetThreadExecutionState keeps the
  nonzero-prev-state convention. Tests: core power 4 + rules 5, platform 4 (live GUID
  round-trip, same-scheme switch is the mutation-safe probe), ui keep_awake 1.
- **7.5 GOVERNOR + TRIM LANDED (commit pending):** core `governor.rs` pure state machine
  (opt-in, default OFF + dry-run; hot-counter -> one-step demote via `step_down` ladder
  Realtime->High->Normal->BelowNormal floor; restore on CPU drop / focus gain / whitelist;
  64-entry ring buffer; `[governor]` ini section parse). Platform `restraint.rs`
  (`foreground_pid` GetForegroundWindow+GetWindowThreadProcessId; `trim_working_set`
  OpenProcess+EmptyWorkingSet+CloseHandle). UI: governor tick in apply_frame (enabled-only;
  foreground = 1 syscall/tick; priority classes read lazily via `gov_class_cache` role_map
  pattern — only over-threshold pids), "Trim working set" + "Smart restraint log..." menu
  items (est_h 14 items/4 seps), gov-log modal (Escape/Enter/outside-close; caret pump
  gates on it). Tests: core governor 8, platform restraint 3, ui 2.
  GOTCHA: `EmptyWorkingSet` needs `PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION` — MSDN
  names only SET_QUOTA; a SET_QUOTA-only handle fails with error 5 (probe-verified).
  GOTCHA: menu-item click tests must use the CLAMPED panel y (menu.y.min(WIN_H-est_h-8)),
  not the raw menu.y.
  PHASE 7 COMPLETE — next: FULL suite once, single deploy, final phase report.

- **Search caret (owner: "blinking cursor so the user knows they can type"):**
  `widgets::top_bar` gained `caret: bool`; the pill renders a 1.5×16 accent caret bar
  when `view_focused && caret_on`. View fields `caret_on`/`caret_deadline`/`view_focused`;
  `render` caches `focus_handle.is_focused(window)`; `pump_caret_blink()` (called from the
  frame pump) toggles every 530 ms only while focused and no modal (menu/run-dialog/
  lock-finder/settings/confirm) is open. `has_focus` arg now = real focus (border accent
  + placeholder only when unfocused+empty). Test `caret_blinks_only_while_view_focused_and_no_modal`.
- **Row-hover bleed on other right-click pages (owner: "some still have the original
  background highlight issue"):** Services/Startup/Users rows now take a `menu_open: bool`
  and suppress the hover wash while any menu/dialog is open — same guard as Ports (round 33).
  Menu-item highlight itself is shared (`widgets::menu_item` wash_strong, round 35) so all
  pages benefit. Call sites pass `menu.is_some() || lock_finder.is_some() || run_dialog.is_some()`.
- **Phase 7 scoped** (roadmap §6): 7.1 suspend/resume (dynamic ntdll, UI-side suspended set —
  sampler carries no wait reasons, so NO tick syscalls), 7.2 topology + rules.ini, 7.3 EcoQoS
  rules (actions.rs already has set/get), 7.4 power plan + keep-awake refcount, 7.5 governor
  dry-run + EmptyWorkingSet. Settings dialog stays FROZEN — menu-only / fixed chords.

## Round 35 (2026-12-13) — owner retest round 2 (live-path diagnosis)

Harness-vs-live gaps found by reproduction tests (not assumption):

- **Scan button closed the dialog (owner: "Scan button just closes the window"):** round-34
  moved the lock-finder dismiss layer to `top(TOPBAR_H)` but the panel is a CHILD of the
  layer — its absolute `top(y)` is layer-relative, so the panel rendered TOPBAR_H below
  the window-coord dismiss rect; the bottom Scan button fell outside the rect and the
  dismiss handler ate the click (46 = DLG_BTN_H+DLG_PAD < 48 = TOPBAR_H). Fix: panel
  `top(y - TOPBAR_H)` so it renders at window-y again.
- **Menu-item hover invisible (owner: "doesn't work or I can't see it"):** the menu panel
  bg is `theme.overlay` (0x2A2A31) and the hover used `theme.wash` — the SAME color.
  Fix: `wash_strong` (visible step in both themes).
- **Search typing (owner: "doesn't allow you to type"):** harness repro proved keystrokes
  only reach `on_key` when the view is focused; the live window starts unfocused. Fix:
  (1) startup auto-focus via `focus_root` in lib.rs window init, (2) explicit top-bar
  click-to-focus wrapper (pill clicks focus the view), test `search_typing_after_topbar_click`.
- **Freeze:** harness proved the toggle works both ways even with a menu open; added
  `menu = None` on freeze click so the menu-open auto-freeze can't fight the toggle.
  Button tints/renames + status line confirm state. If owner still sees no freeze, the
  open question is expectation (numbers refresh in place by design; order locks).
- **6.2 file picker (owner ask):** "Browse…" button in the lock finder opens the native
  Open-file dialog (`ngtm_platform::pick_file`, comdlg32 GetOpenFileNameW, new
  `Win32_UI_Controls_Dialogs` feature); chosen path lands in the input. Type-in remains.
- Suite: all green in one pass (core 34, platform 97, ui 234, app 3+2+4) — the usual
  perf_disk flake did not trigger this run.

## Round 34 (2026-12-13) — owner retest fixes

- **Freeze button (owner: "clicking it doesn't freeze"):** the lock-finder modal's
  full-window dismiss layer ate toolbar clicks while the modal was open (both the
  "freezes" and "never unfreezes" reports). The dismiss layer now starts below
  `widgets::TOPBAR_H` so the toolbar stays live. Harness test clicks the real
  toolbar button both directions. The button path itself was always correct.
- **Lock finder (owner screenshot):** the Scan button rendered with NO label — added
  `.child("Scan")`. Folder path (`f:\`) now errors "That's a folder — pick a file
  inside it." instead of the generic not-found line (+ test).
- **Hover:** background-row/header suppression extended to lock-finder + run-dialog
  overlays (owner red box: row wash followed the cursor under the modal). Menu items
  now highlight deterministically (`menu_hover` state + per-item move listener —
  owner: "items do not highlight, they should") + harness test.
- Net column: owner reports fine now (transient from the hard kill at deploy).
- Suite: ui 233/0/1 (perf_disk_page_tm_statics_render flaky under load, green
  isolated — same known flake as rounds 30/33).

## Round 33 (2026-12-13) — owner visual-pass fixes

- **Flat/Tree sorting (owner: "sorting doesn't work"):** root cause — `resort_rows_impl`
  early-returns when AppsHeader/BackgroundHeader are absent, and Flat/Tree rows carry none.
  Fixed: headerless path sorts depth-0 segments (Flat = one row each; Tree = subtree keeps
  descendants attached to its root) by the segment root's key. Tests: flat_mode_sorts…,
  tree_mode_sort_moves_subtrees….
- **Menu overflow (screenshot):*** fixed 200 px panel ran long labels off the edge.
  `menu_layer` now measures the widest candidate label (measure_text BODY + 2×S12 + 26
  check slack), clamped 150–340 px; dismiss rect follows.
- **Ports tab menu (owner: items don't belong / don't work):** ports rows now open a
  dedicated `MenuTarget::Port` (Copy local address / Copy remote address / Copy PID /
  Go to process) instead of reusing the process menu. Harness test right-clicks a real
  ports row, asserts the Port target + Copy PID status.
- **Hover bleed (owner: background rows highlight under an open menu):** proc_row, ports
  rows and header cells skip the hover wash while `menu.is_some()`; the group-wash move
  listener clears `hover_group` and stops tracking while a menu is open.
- **Open questions for owner:** 5.1 sentence truncated ("even when you unfreeze, they
  don't…") — needs completion; net column with UAC on needs a live retest (status line
  will say which stage failed; no stuck ETW session found via logman).
- Suite: ui 230/0/1 (perf_disk_page_tm_statics_render flaky under load, green isolated).

## Current state (2026-12-13) — round 30 (post-roadmap Phase 5: power-user UX)

- **5.1 Freeze List (commit 74ca31f):** toolbar Freeze/Unfreeze toggle (always on the
  Processes page, accent tint when active) + `Action::FreezeList` default F5 + auto-freeze
  while a context menu is open + persisted `freeze_list` ini key.
  `Self::freeze_merge(&self.rows, rows)`: locks pid order, refreshes numbers in place,
  drops vanished rows, appends new pids at the end; headers refresh counts. Geometry-test
  constants moved with the toolbar (run 674→574 etc.). Suite 192/0 (+5).
- **5.2 View modes (this commit):** Grouped (default, TM structure) / Flat (Details-style
  PID list) / Tree (full parent-child nesting, depth indent). Toolbar 3-segment switcher
  (Grouped 64px / Flat 44 / Tree 44, accent tint on the active segment) at the head of the
  trailing slot; persisted `view_mode=` ini key. Row build extracted to
  `build_rows_for_mode(procs, cpu_map, disk_map, svchost_map, g)`; the switcher listener
  rebuilds instantly from `prev` + `last_cpu_map` (no one-frame wait), selection/query
  survive. ngtm-core `tree_over_subset` gained a recycled-PID guard: a parent→child link
  is dropped when parent.create_time > child.create_time (both non-zero; 0 = lenient).
- **Toolbar geometry fact (probe-measured; superseded by 5.5 shift below):** the trailing slot is RIGHT-anchored — adding
  the switcher extends page_actions LEFT; run/end/freeze keep their x (run stays [504,628],
  center 574). Segment spans: Grouped [328,392], Flat [400,444], Tree [452,496]. Probe
  technique: scan clicks at 2px steps recording state transitions, panic-print the events.
- **Gotcha found:** the switcher listener passes an EMPTY disk map — every `disk_map[..]`
  index inside `build_rows_for_mode` must be `.get(..).copied().unwrap_or(0.0)` (three
  panics caught by the probe before the fix).
- **5.3 Multi-select + batch ops (this commit):** ctrl-click toggles, shift-click ranges
  (anchor; filtered-out rows fall back), plain click resets to single; `Action::SelectAll`
  (ctrl+a, COUNT 5→6) selects every filtered row; right-click keeps the multi-selection.
  `sel_set`/`anchor`/`pending_confirm` fields; `select_only/toggle_sel/select_range/
  selected_pids` helpers. Toolbar End + context menu "End N processes" + Delete key route
  through `end_target` → confirm modal (`ConfirmState`, same layer idiom as the run dialog;
  Escape/Enter in `on_key`) when >1 pid or a critical pid (`is_critical_pid`: pid<=4 or
  smss/csrss/wininit/lsass/services/winlogon/system/registry). Batch end reports a
  partial-failure summary; all-gone stays quiet. 7 multi-select tests (fixture: ppid 0,
  visible=false → all Background; rows start y≈142).
- **Settings-dialog geometry lesson (Action::COUNT 5→6):** panel top is
  `max(8, (600-H)/2)` — CLAMPED to 8 for both COUNT=5 (H=588) and 6 (H=610). So rows
  ABOVE the inserted action keep their y (EndTask key row stays 333); rows BELOW shift +22
  (toolbar toggles 503→525 / 525→547; Done 563→574). `CHK_X/CHK_Y` live in
  `run_dialog_tests` (run dialog), NOT settings — don't touch them for settings shifts.
  Probe technique that cracked it: scan clicks with state-change recording; a click at
  x=255 was OUTSIDE the 380px panel (x 260..640) and dismissed it, silently zeroing
  later scans.
- **5.4 Structured filter tokens (this commit):** `ngtm-core::filter` — zero-dep tokenizer +
  matcher: plain substring (name/friendly/pid) plus `pid:N` (exact), `cpu:>10` (`>`/`<`/`>=`/
  `<=`/`=`, bare = `>`), `mem:>500m` (k/m/g/t → MiB), `disk:>5` (MiB/s), `svc:`/`cmd:`/
  `state:` substrings, `-token` negation (works on any token). Unparseable input degrades to
  text — never drops what the user typed. Positive tokens AND, negated must miss; uncached
  data (svc/cmd/state None) fails positive, passes negated. `display_rows` matcher replaced;
  svc labels joined from `svchost_map`. cmd/state not cached on rows yet (flagged).
  8 core parser tests + ignored bench (500 rows, median <1 ms — passes) + 1 UI test.
  Suites 32 + 69/0/10 + 204/0/1 + 3/0; deployed pid 5660 (79.6 MB — near the 80 MB ceiling,
  watch steady state).
- **5.5 Window-picker crosshair (this commit):** toolbar "Pick window" button on Processes —
  press arms the crosshair (button tints accent, label flips to Cancel), drag over any desktop
  window, release jumps to the owning process. Platform `window_picker`: `WindowFromPoint` +
  `GetWindowThreadProcessId`, UWP `ApplicationFrameHost` unwrap (EnumChildWindows → first
  visible child with a distinct pid), `GetAsyncKeyState` finish-on-release-outside-window
  (gpui never sees that mouse-up), layered click-through overlay (`WS_EX_LAYERED|TRANSPARENT|
  NOACTIVATE|TOPMOST` + `UpdateLayeredWindow` accent border, DIB recreated on size change).
  Finish clears a conflicting query, expands the target's app group, `select_only` +
  `scroll_handle.scroll_to_item`. Esc / re-press cancels. Tests: 3 platform (pure unwrap
  decisions) + 1 UI state-machine. Overlay render + multi-monitor DPI = owner visual pass.
- **5.5 FIX (owner report 2026-12-13, same day):** the original gesture was view-driven —
  gpui only delivers mouse events INSIDE the NGTM window, so the crosshair froze the moment
  the pointer left and release-outside-window never completed (owner: "drag over an app and
  it did nothing"; a bare click armed then instant-cancelled). Redesigned: `start_pick()`
  spawns a session THREAD polling the GLOBAL cursor + `GetAsyncKeyState` every 40 ms; the
  thread paints the overlay (thread_local stays exact; UI only calls `stop()`) and reports
  `PickEvent::{Done(pid), Cancelled}` over a channel the frame pump drains (shell.rs pattern).
  Quick click (<400 ms, no target) stays ARMED (sticky crosshair — click a window to jump,
  Esc/re-press cancels); targetless release past 400 ms cancels. Status line shows the hint
  and outcome ("Picked pid N" / "Pick cancelled"). Pure `pick_release_action` test added.
- **Toolbar geometry after 5.5 (right-anchored slot):** the Pick button (92px + 8 gap) joins
  page_actions, shifting run/end/freeze/switcher LEFT by 100px: RUN 574→474, END 694→594,
  Grouped 360→260, Flat 422→322, Tree 474→374; gear stays 870. Suites 32 + 72/0/11 +
  205/0/1 + 3/0; deployed pid 4400 (79.3 MB at launch — verify steady state under 80).
- **Deferred (flagged):** power-user columns (PID/Priority/Handles/Threads/CommandLine via
  header right-click) — needs the fixed TabCols machinery reworked; Ctrl-hold auto-freeze
  (gpui 0.3 has no clean modifier-state hook; menu-open freeze covers the main case).
- **Next:** Phase 6 (6.1 Ports, 6.2 lock finder, 6.3 Details CWD/env/modules, 6.4 threads/
  wait chains, 6.5 Chromium/WSL attribution, 6.6 --json CLI).
  5.6 IFEO takeover: owner decision 2026-12-13 — **push to the END of the project**; when
  built, the Shift escape hatch AND the Settings toggle must ship together with the feature
  (no enablement without both).
  Batch Suspend/Resume waits on 7.1 platform NtSuspendProcess (not wired).

## Previous state — round 29 (tab feature parity: Startup/Services/Users/Details/Process menus)

- **Owner: "both tiers, do it all" after the gap analysis. Five chunks shipped:**
  1. **Startup context menu** (r29a, commit 06e625f): right-click row → Enable/Disable
     (writes the HKCU `StartupApproved` 12-byte blob, byte 0 = 0x02 enabled / 0x03 disabled;
     user hive overrides machine hive) + Open file location (explorer /select). RunOnce
     entries grey the toggle (`approved_subkey` empty — no mechanism exists). Platform:
     `startup::set_startup_enabled`, `StartupApp.approved_subkey/value_name`; shell:
     `open_in_explorer(path, select)`.
  2. **Services menu additions** (r29a): Start/Stop/Restart | separator | Open services
     (ShellExecuteW "services.msc") + Go to details (selects host pid, switches page,
     `load_details()`; greyed when pid 0). `MenuTarget::Service` carries `pid`.
  3. **Users context menu** (r29b, commit 0e41f62): Disconnect / Sign off via
     `WTSDisconnectSession`/`WTSLogoffSession` (bWait=false). Gating: Disconnect needs
     Active/Connected/Idle; Sign off needs an assigned user + non-Listen/Down; both grey
     on the process's own session (`session_of_pid(process::id())`). `UserRow.session_id`
     added; platform `users::disconnect_session/logoff_session`.
  4. **Details fields** (r29c): Status (Running / Not responding — EnumWindows + bounded
     `SendMessageTimeoutW(WM_NULL, SMTO_ABORTIFHUNG, 250ms)` probe; collection callback is
     deliberately message-free), User name (`DOMAIN\account` via OpenProcessToken →
     GetTokenInformation(TokenUser) → LookupAccountSidW; TOKEN_QUERY added to the open
     mask), live CPU% from `last_cpu_map`. `ProcessDetails.user` + `hang_status(pid)`;
     `DetailsData` grew status/user/cpu_percent; `from_parts` grew two params.
  5. **Process menu additions** (r29c): Open file location (exe_path_of_pid → explorer
     /select) + Create dump file (`MiniDumpWriteDump`, MiniDumpWithFullMemory, into
     %TEMP% as `ngtm_dump_<pid>_<epoch>.dmp`; needs feature
     `Win32_System_Diagnostics_Debug` — dbghelp link). Menu now 6 items + 2 separators;
     height arm updated. Synchronous by design (TM blocks with progress too).
- **Scoped-down (flagged to owner):** Startup impact column (TM uses proprietary
  telemetry — no local data source; fake column worse than none); Analyze wait chain
  (undocumented kernel structures); native properties sheets (no one-call user-mode API).
- **windows-sys 0.61 map (new):** `LookupAccountSidW`/`TOKEN_QUERY` live in base
  `Win32::Security` (NOT Authorization/Threading); `SID_NAME_USE` is `i32`;
  `EnumWindows` callback is `unsafe extern "system" fn(*mut c_void, isize) -> i32`;
  `MiniDumpWriteDump` + dump-type constants → `Win32::System::Diagnostics::Debug`.
- **Gotcha:** editing source mid-`cargo test` makes the doctest phase compile the new
  source against the old feature set (seen: Diagnostics::Debug unresolved) — rerun after.

## Previous state - round 28 (optimization passes 1 + 2)

- **Owner: "Do pass 1 & 2" after the perf-tab scan. Both passes shipped, suites
  platform 67/0/10, UI 187/0, deployed pid 11156.**
- **Pass 1 (platform hot paths, perf_data.rs):**
  1. GPU-engine agg is now fixed-index `[f64; ENG_N]` + `parse_eng_idx` — the 437
     `\GPU Engine(*)` instances are buffer-scanned and the `_engtype_` suffix mapped
     to a fixed index; kills ~900 String allocs/tick (read_pdh_array no longer
     materializes instance names; `with_capacity` on the counter buffer).
  2. `read_single` uses `PdhGetFormattedCounterValue` (PDH_FMT_DOUBLE,
     `cv.Anonymous.doubleValue`) instead of formatted-string parsing.
  3. Merge-once flags `disk_merged`/`gpu_statics_merged`; `merge_gpu_statics`
     split from `merge_gpu_extras` (volatile nvidia-smi totals still merge every
     tick). **Gotcha: the flags only flip once the async WMI/DX result actually
     lands** — the merge fns return bool; flipping on first tick starved the disk
     statics (perf_disk_page_tm_statics_render caught it).
  4. nvidia-smi poller cadence 5 s → 15 s; removed test `eprintln!` + the
     `#[ignore]` `perf_data_dump` debug helper.
- **Pass 2 (UI):**
  5. Numeric graph keys: `GK_*` u64 (`tag<<40 | idx<<20 | sub`; GK_CPU_TOTAL=1<<40
     … GK_GPU_SHARED=8<<40) replace per-frame `format!` + HashMap<String> keys;
     `ProcessesView::hover_key_str` decodes on the (rare) hover path.
  6. `hover_text` gpu-branch extended: slot graphs resolve via `gpu_slots[i]`,
     plus `gpu-<i>-ded` / `gpu-<i>-shared` fixed readouts (was a dead branch).
  7. spark_points capacity item: no-op — ExactSizeIterator collect pre-reserves.
- **Lesson (violated + repaired):** PS 5.1 `Get-Content`/`Set-Content` without
  `-Encoding` round-trips UTF-8 through ANSI — the two identifier fixes double-
  encoded every non-ASCII char (arrows became 3 chars each → net-col width test
  failed on char count) and added a BOM. Repaired via Python cp1252 reverse-conversion
  (`.git\fix_mojibake.py`) + byte-level BOM strip. NEVER use PS text pipelines on
  source; edit tool or explicit UTF-8 Python scripts only.
- **Round 28b (owner: "another line by line code review ... pure speed"; telemetry
  question answered):**
  1. **GPU Engine raw buffer scan** — the round-28 fix had only removed the *second*
     copy: `read_ctr(GpuUtil)` still materialized ~437 instance-name Strings per
     tick. New `read_gpu_engine_raw`/`parse_engine_name_raw` extract LUID + engtype
     slot straight from the UTF-16 PDH buffer (zero Strings; unit-tested, incl. the
     `luid_0x` prefix skip). `parse_eng_idx(&str)` replaced by `eng_key_idx(&[u16])`
     (single source of truth, tests updated).
  2. `GpuLive.engines` / `PerfHist.gpu_engines` are now `&'static str` labels —
     engine-label `to_string()` per tick gone; comparisons use `*l == metric`.
  3. NV_TEMPS: lock held + values copied instead of cloning the vec every tick.
  4. Dead `big_stat` removed (the only compiler dead-code warning).
  5. GPU slot option list (`opts`) built only while the menu is open (was every
     frame on the GPU page).
  6. Stale poller doc ("every 5 s") corrected to 15 s.
  - **Telemetry audit:** no ETW/net-worker code (main.rs child, lib.rs) touched
    since round 4.1-era `c4f6a3d`; build.rs only compiles icon resources — the
    build process never modifies telemetry code.
  - Suites platform 68/0/10 (new raw-parse test), UI 187/0; deployed pid 9348.
- **Round 28c (owner: full-project sweep + speed test):**
  - **Kept:** `pump_icons` startup loop no longer clones every row's `exe_path`
    String on every interaction frame (clone only when queueing a new icon request;
    the pump rides `on_next_frame`, so this ran per repaint, not per tick).
  - **Tried and reverted (tests caught it):** swap-instead-of-clone in `resort_rows`.
    The swap corrupts `natural` between frames (header clicks clone stale data);
    the clone is ~500 small rows at 1 Hz — negligible. Documented in the fn doc.
  - **Swept clean (no change needed):** frame pump is weak-ref + empty-channel poll
    (µs idle); render() dispatches per active tab (no cross-tab build); list is
    virtualized; sampler adaptive 1 Hz visible / 5 s hidden with 50 ms poll steps;
    shell thread is a blocking GetMessageW loop (zero polling); Users/Startup/
    Services load + resort on activation only; Details re-snapshots only while
    selected; WMI/nvidia/DX prewarms are one-shot threads.
  - **Speed test:** `--bench 200` snapshot cost p50 = 967 µs, p99 = 1.24 ms
    (target ≤ 3 ms). Live: WS 77-79 MB, 0.59 s cumulative CPU over ~15 s,
    72 threads, responding. Suites UI 187/0, platform 68/0/10.
- Next: owner visual pass of GPU page (hover readouts now live on slots + fixed mem
  graphs at narrow widths).

## Previous state — round 27b/27 (GPU page follow-ups)

- **Owner 02:47, five items — all shipped (commit 35e4bc8, pid 6580):**
  1. Memory captions show used/total (dedicated total from nvidia-smi; shared = phys/2).
  2. **Temp bug fixed**: RTX 5080 reports decimal temp ("48.91"); old i32 parse dropped
     the row. `parse_nv_row` parses f64 → round (unit-tested).
  3. Graphs halved (GRAPH_H/2 = 75 px), 2 per row, window-resizable, CPU card pattern
     (rows built by flushing `row` Vec every 2 cells — AnyElement is NOT Clone).
  4. New stats: **DirectX version** (one-shot D3D11CreateDevice via GetProcAddress —
     windows-sys 0.61 has no Dxgi/D3D bindings and no plain FreeLibrary either; local
     extern decl; vtable slot 2 release), **physical location** (cfgmgr32 CM_Locate_DevNodeW
     + CM_Get_DevNode_PropertyW DEVPKEY_Device_LocationInfo; new windows-sys features
     Win32_Devices_DeviceAndDriverInstallation/Properties), **hardware reserved memory**
     (GetPhysicallyInstalledSystemMemory − ullTotalPhys ≈ 413 MB here).
  5. Fixed last row: dedicated + shared memory graphs side by side.
- Suite platform **67/0** (dx_level test caught "12.2" vs runtime "12" display), UI 187/0.

## Previous state — round 26 (console-flash fix)

- **Owner 02:37:** DOS box flashing every few seconds after reboot. Cause: the
  round-25 nvidia-smi poller spawned the console exe without `CREATE_NO_WINDOW`.
  Fix: `.creation_flags(0x08000000)` via `std::os::windows::process::CommandExt`
  in `spawn_nvidia_poller` (commit **5383751**, pid **15208**). TextInputHost was
  verified NOT crash-looping (stable pid over 16 s watch, no event-log entries);
  it runs/relaunches on demand and is harmless.

## Previous state — round 25 (GPU page parity)

- **Round 25 (owner 02:15):** GPU page rebuilt to the Task Manager GPU pane pattern,
  owner-directed: **four graph areas, each selectable from the engine/memory list**
  (CPU page untouched). Slot chips + expandable metric lists live in processes.rs
  (`gpu_slots: [String;4]` default 3D/Video Encode/Video Decode/Dedicated GPU memory,
  `gpu_slot_menu`); page() takes `gpu_slots` and renders 4 caption+sparkline cards.
- Data: `\GPU Engine(*)\Utilization Percentage` instances parsed per `engtype_` suffix,
  max-aggregated per engine-type label (ENGINE_LABELS canonical order) into
  `GpuLive.engines`; PerfHist gained gpu_engines/gpu_ded/gpu_shared rings. Driver
  version/date from Win32_VideoController (prewarm thread, fmt_cim_date M/d/yyyy);
  dedicated VRAM total + temperature from a 5 s nvidia-smi poller thread
  (NV_TEMPS/NV_TOTALS, NVIDIA-name match); shared total = phys/2 (TM pattern).
- **windows-sys 0.61 has NO Dxgi/Direct3D bindings** (features absent from the crate)
  — DirectX feature level + hardware-reserved memory deferred (need `windows` crate);
  physical location also deferred. Suite platform **65/0** (2 new tests), UI 187/0;
  commit **11d85eb**, pid **23076**. Live GPU-page click-through unverified (no input
  node; owner visual pass pending).

## Previous state — round 24 (network DNS field)

- **Round 24 (owner 02:03):** network page kv column: "DNS name:" (was COMPUTERNAME,
  same host value on every adapter) → "DNS:" showing the adapter's configured DNS
  server. New `net_dns_servers(guid)` in perf_data.rs reads
  `SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces\{guid}` →
  DhcpNameServer (DHCP, space-separated) else NameServer (static); first token =
  primary resolver. NetInfo field `dns_name` → `dns_servers`; test now asserts
  `any` adapter has one (virtual adapters may not). Commit **4ac95b7**, pid **16500**.
- Owner also asked (analysis only, not built): CPU page feature gaps vs the Task
  Manager reference image (which is TM's GPU pane) + implementation plan. Data
  sources verified on this machine: PDH `\GPU Engine(*)\Utilization Percentage`
  exposes per-engine instances (`engtype_3d/copy/videodecode/videoencode/security/
  vr/...`, 437 samples); `\GPU Adapter Memory(*)` Dedicated/Shared Usage + Total
  Committed; Win32_VideoController DriverVersion/DriverDate/PNPDeviceID; GPU temps
  need nvidia-smi (no public PDH/WMI); hardware-reserved memory has no public API.
  Our CPU page is at TM parity (utilization/speed/processes/threads/handles/uptime/
  base speed/sockets/cores/logical/virtualization/L1-L3 caches + Total/PerCore
  toggle); only diff vs TM: live % overlay top-right of the graph.

## Previous state — round 23 (tray icon full-bleed)

- **Round 23 (owner 01:49):** owner confirmed logo alignment good; tray icon now
  renders but is tiny — the .ico artwork only filled ~50% of each canvas (16x16
  entry had ink x 4..11). Regenerated `ngtm_tray.ico` from the logo's orange icon
  region (0,0..34,34), resized full-bleed into every entry (16/20/24/32/48,
  PNG entries, same structure LoadImageW already proved). Verified live: overflow
  flyout capture shows the glyph filling its cell (~15-16px vs old 8px); rebuilt
  exe still loads id 102 (fIcon=1). Commit **ca8dd07**, pid **1004**.
- Desktop .ico left as-is (logo-with-padding look is normal for shortcuts; owner
  flagged tray only).

## Previous state — round 22 (logo alignment + tray fix)

- **Round 22 (owner 01:27):** two round-21 follow-up defects.
  (1) **Logo alignment:** owner drew a red vertical line at x=70 on a top-bar
  screenshot (toggle right edge ~52) — the logo's left ink must sit 18px right of
  the 36px nav toggle. Root cause: gpui's `Img` paints from the box edge and
  IGNORES padding, so round 21's `.pl(S8)` never shifted the ink (gap stayed ~1px).
  Fix: `.pl(S8)` → `.ml(px(18.0))` on the logo img in `nav_brand` (margin shifts the
  box; the ink follows). Verified via PrintWindow capture: toggle 23..76 (54px @150%
  DPI = 36 logical), logo ink box ~103 → gap 27px = 18 logical. On the owner's 100%
  monitor: toggle_right(52)+18 = 70 = the red line.
  (2) **Tray icon:** `shell.rs load_resource_icon` passed the resource id as a
  wide-string BUFFER (`[102,0]` → "f"), so `LoadImageW` searched for a resource named
  "f" → null → code-drawn fallback. MAKEINTRESOURCEW requires the id AS the pointer
  value: `(id as usize) as PCWSTR`. Verified: LoadImageW(id-as-pointer,102) → valid
  icon (fIcon=1); old "f" buffer → null. rc ids 101 desktop / 102 tray unchanged.
- Suite platform **63/0**, UI **187/0**; commit **773ecb6**, pid **18184** (WS 79 MB,
  responding). New instance opened on the primary (150% DPI) monitor; the fix is in
  logical px (DPI-independent).

## Previous state — round 21 (branding)

- **Round 21 (owner 01:17):** branding assets wired. (1) Top-bar wordmark: "NGTM" text
  replaced by `ngtm_app_logo.png` (106x35) via `include_bytes!` +
  `img(ImageSource::Image(...))`, height = WINDOW_TITLE scale, bar's items_center aligns
  it (crates/ngtm-ui/assets/). (2) Desktop icon: `ngtm-app/build.rs` + `ngtm.rc` via
  embed-resource 3 (rc.exe found through VS 18 BuildTools/SDK) — id 101 desktop,
  id 102 tray. (3) Tray: `shell.rs load_resource_icon(102)` (LoadImageW +
  MAKEINTRESOURCE buffer, LR_SHARED) with the code-drawn tile as fallback (headless
  tests run outside the exe). Suites 63/0 + 187/0; `.rsrc` verified in the exe via
  dumpbin; pid **19644**.

## Previous state — round 20 (net page parity)

- **Round 20 (owner 01:01):** net card TM-parity. (1) Packed single column Link speed →
  Send → Receive (owner order; `stat_block_tail` gained `split_cols`, net = false).
  (2) Identity kv column right of the stats: Adapter name / DNS name / Connection type /
  IPv4 address / IPv6 address. (3) In-card bottom h-strip, same state-shift pattern
  (`net_stats_scroll` + `net_stats_scroll_x`, drag case `"PerformanceNet"`, bottom gate
  `!is_mem && !is_disk && !is_net`).
- **Data (no WMI):** `NetInfo` extended — adapter name from registry
  `Control\Network\{4d36e972-…}\{uid}\Connection\Name`; conn type from MIB IF type
  (71→Wi-Fi else Ethernet); IPv4/IPv6 from `GetAdaptersAddresses` (joined by GUID;
  skip APIPA; prefer global 2000::/3 IPv6) via `SAProbe` sockaddr cast; DNS name =
  COMPUTERNAME env. `Win32_Networking_WinSock` feature added (IpHelper adapter structs
  are gated behind it). NetInfo lookup by NAME in the Net branch — the sampler sorts
  PDH instances, so index order ≠ GetIfTable2 order.
- **Open question:** reference image shows "DNS name: Ian"; no value on this machine
  matches (hostname DESKTOP-7BLU568, workgroup WORKGROUP, suffix lan, no PTR). Ours
  shows DESKTOP-7BLU568. Awaiting owner clarification on what "Ian" is.
- Suite platform **63/0** (+net_statics sanity), UI **187/0** (+net drag test),
  commit **1727a23**, pid **21432**.

## Previous state — round 19 (disk card narrow-window)

- **Round 19 (owner 20:50):** disk card gets the memory card's narrow-window treatment:
  clip inside the card (scroll wrapper) + in-card h-strip only when overflowing, and it
  scrolls. Own `disk_stats_scroll` handle + `disk_stats_scroll_x` state shift; drag
  dispatch case `"PerformanceDisk"` (distinct from mem's `"Performance"`); page-bottom
  gate now `!is_mem && !is_disk`. Clamps gated on `bounds width > 0` (inert offset when
  the card isn't laid out — drag tests rely on this). `merge_disk_extras` made
  non-destructive (take() starved other consumers in the test process). New tests
  `perf_disk_stats_strip_drag_shifts_row` + render test polls async extras. Suite
  platform **62/0**, UI **186/0**, commit **18900f8**, pid **20780**.
- **Next:** owner visual test — shrink the window, disk card should clip + show a
  working strip under the text.

## Previous state — round 18c (real hang fix)

- **18c (owner 20:38, froze again):** 18b was INCOMPLETE — it added the prewarm thread
  but left `let disks = disk_extras(disks_static());` synchronous inside `PerfData::new()`
  (~63 s on the UI thread every perf-tab open). My 75 s responsiveness check missed it
  because the owner had not opened the tab (new() never ran). Fix: new() uses plain
  `disks_static()`; enrichment only via prewarm thread + `sample()` merge. New guard
  `perf_data_new_is_fast` asserts construction < 5 s. Suite platform **62/0**, UI **185/0**,
  commit **0f4b00d**, pid **22016**.
- **Lesson:** when fixing a UI-thread block, grep for EVERY call site of the slow function
  (the patch added a path without removing the old one); verify by exercising the actual
  trigger path (open the tab), not just process liveness.

## Previous state — round 18b (AppHang fix)

- **18b (owner 20:21):** perf tab click → **AppHang** (event 1002: "stopped interacting
  with Windows and was closed"). Root cause: `disk_extras()` WMI association chain takes
  ~63 s (probe-measured) and ran synchronously on the UI thread inside `PerfData::new()`
  (lazy on first perf-tab open). Fix: `prewarm_disk_extras()` spawns a detached collector
  thread (Once-guarded, called from `main.rs ui()` at startup + `PerfData::new()` fallback);
  result cached in `static DISK_EXTRAS: Mutex<Option<Vec<DiskInfo>>>`, merged by index in
  `sample()` when it lands. UI shows degraded defaults ("—"/bus-only) meanwhile. wmi crate
  inits COM per-thread (CoIncrementMTAUsage) so the background thread is safe. UI disk test
  now polls up to 90 s for the async extras. Verified: app responsive 75 s past deploy
  (WMI window elapsed). Suite platform 61/0, UI 185/0, commit **c4f6a3d**, pid **8640**.
- **Lesson:** anything WMI/association-shaped on the perf path must never run on the UI
  thread — probe-time cost is 60 s+, UI hangs within ~20 s.

## Previous state — round 18 (disk card parity)

- **Round 18 (owner 19:57):** disk card TM parity. Missing elements were:
  Average response time, Formatted, System disk, Page file, Type as "HDD (SATA)".
  - **Avg response time:** new PDH counter `\PhysicalDisk(*)\Avg. Disk sec/Transfer`
    (Key::DiskResp), ×1000 → `DiskLive.resp_ms`.
  - **Formatted / System disk / Page file / media:** `disk_extras()` in perf_data.rs —
    WMI one-shot: SystemDirectory letter; PageFileUsage(+Setting fallback); association
    chain Win32_DiskDriveToDiskPartition → Win32_LogicalDiskToPartition (Antecedent/
    Dependent arrive as `Variant::String` paths — probe-verified); Win32_LogicalDisk.Size
    summed per disk; MSFT_PhysicalDisk (ROOT\Microsoft\Windows\Storage namespace, via
    `with_namespace_path`) DeviceId=index, MediaType UI2: 3=HDD, 4=SSD, 0=unspecified.
    Any failed query degrades to defaults (R6/R7).
  - **Layout:** packed rows [Active time, Read speed | Average response time, Write
    speed] + kv column right of Active time (Capacity/Formatted/System disk/Page file/
    Type). Volume row dropped (header carries the letter). Via stat_block_tail packed.
- **Gotchas:** `if let Ok(x): Result<..> =` is illegal (pattern ascription) — use
  turbofish `raw_query::<T>(...)`; r#".."# content ending in `"` before the `"#`
  terminator collides; PS 5.1 mangles inline `$`/quotes (always .py scripts).
- Suite platform **61/0**, UI **184/0**, commit **ceec613**, pid **8704** (WS 73 MB,
  responding). WMI statics test now takes ~60s (association queries) — normal.
- **Next:** owner visual test of disk cards.

## Previous state — round 17 (mem strip scroll fix)

- **Round 17 (owner 19:44):** strip placement was right but dragging did not scroll.
  Headless probes proved `ScrollHandle::set_offset` never sticks for these wrappers
  (offset reads back 0 after set_offset + draw; even the working sidebar handle reads 0
  the same way — set_offset only takes effect through gesture processing). The bars
  that DO scroll (processes list, services/startup/users columns) use the state-driven
  pattern: a view-state `scroll_x` field, `.ml(px(-scroll_x))` on the content, and the
  strip drawn from that state. Mem card now does the same: `perf_stats_scroll_x` field,
  inner row shifted by `ml(px(-shift_x))` in `stat_block_tail`, drag dispatch case
  `"Performance" => this.perf_stats_scroll_x = new_off`, clamp on shrink, strip reads
  the positive `perf_stats_scroll_x`.
  New regression `perf_mem_stats_strip_drag_shifts_row` (catcher-drag pattern).
  Suite **184/0**, commit **9be7d6a**, pid **11584** (WS 72.1 MB, responding).
- **Lesson:** never rely on `set_offset` for these custom strips; use the state-shift
  pattern. Probe methodology: set_offset+draw reads back 0 even for working handles.

## Previous state — round 16 (memory page parity)

- **Round 16 (owner 17:35 UTC):** memory page feature parity with the reference
  screenshot: (a) caption "Usage in use" → "Memory usage"; (b) header now shows the
  installed size (WMI) across from the title while the caption keeps the visible total
  on the right; (c) composition bar — graph width, 56px, R8 + 1px line_strong border,
  in-use (accents::BLUE) vs available (theme.wash) with proportional `flex_grow` weights
  and `min_w(px(0.))`; (d) right-hand key/value column: Speed (MT/s), Slots used (n of m),
  Form factor, Hardware reserved (= installed − GlobalMemoryStatusEx total).
- **Platform:** `wmi = "0.18"` dep; `MemHardware` + `mem_hw_static()` in perf_data.rs
  (Win32_PhysicalMemory Speed/FormFactor/Capacity + Win32_PhysicalMemoryArray
  MemoryDevices; form factor 6→SODIMM, 8→DIMM). Any failed query degrades to
  zeros/"Unknown", never panics (R6/R7). SMBIOS RSMB parsing was rejected earlier:
  this firmware's Type 17 is non-standard (len=100) — WMI is authoritative and matches
  Task Manager (32 GiB installed, 31.6 visible, 394 MB reserved, 6000 MT/s, 2 of 4 DIMM).
- **Gotchas:** `em` is a String in the page fn → use `em.clone()`; `.min_w(0.)` must be
  `px(0.)`; the lazy `perf_data` init lives in `apply_frame` (tests must call it + sleep
  ~1.1s like `performance_tab_samples_pdh_and_renders`).
- New test `perf_mem_page_hw_statics_and_composition`. Suite **183/0**, commit **3bb31d3**,
  pid **11648** (WS 72.8 MB, responding).
- **16d3 (owner 18:22):** narrow-window overlap fix: col_min 270/200 column floors +
  h-scroll strip around the card (commit d77f407).
- **16d4 (19:01):** card min_w 790 experiment — superseded by 16e.
- **16e (19:13):** packed content-width columns + hw fonts matched (commit b3ee63c).
- **16f (19:20):** Performance drag case added to h-thumb dispatch; strip moved from
  page bottom toward the card (commit 76df25b).
- **16g (owner 19:30):** strip was a 4th child INSIDE the scrolling row → wide: spurious
  top-right bar (strip inflated content); narrow: scrolled out of sight. Now card =
  flex_col [scroll wrapper (columns), h-strip sibling below]. stat_block back to Div.
  Suite 183/0, commit 36b2735, pid 4796.
- **Next:** owner round-17 visual test — drag the strip under the mem stats card.

## Previous state — round 15b (hover tooltip fix + per-core boxes)

- **Round 15b (owner 17:14 UTC):** (1) Tooltip bug root cause: the on_mouse_move
  hover block was on the drag-catcher overlay, which only renders *during a drag* —
  no listener on hover. Moved to an always-present listener on the page-content
  wrapper div (Normal hitbox behavior => clicks pass through); extracted
  `update_perf_hover`. Verified headlessly via simulate_mouse_move over cpu-total
  (new regression test `perf_hover_readout_on_graph`). (2) Per-core graphs now in
  card-style boxes (theme.card bg + R8 + border + padding, mirrors sidebar cards).
  Suite 182/0, commit 6516f4f, pid 16576.

## Previous state — round 15 (hover tooltips + per-core grid fix)

- **Round 15 (owner 17:03 UTC):** (1) hover tooltip + circle marker on ALL large
  graphs: painters write geometry to `perf_graph_geoms` registry each frame; root
  mouse handler hit-tests it → `PerfHover` (key/idx/mx/my); tooltip overlay follows
  cursor, circle marker paints at the hovered sample on series[0]. Keys: cpu-total,
  core-N, mem, disk-N-act, disk-N-rate, net-N, gpu-N. (2) Per-core grid: one graph
  per logical core in wrapping `flex_1` cells, MIN_CORE_W=140 min-width (old w_full
  cells overflowed the right edge → "missing cores" + out-of-bounds were one bug).
  (3) sparkline legacy 2px remap removed; mbps pub; hover_text formatter.
  Suite 181/0, commit 7b1b06d, pid 15620.

## Previous state — round 14c (fixed scale everywhere %)

- **Round 14c (owner 16:51):** Disk + GPU sidebar sparks moved to fixed 0-100 like CPU
  (low % reads low). Memory stays fixed (used/total); NICs stay autoscaled (throughput,
  no fixed max). Geometry fix (stretch + 1px inset) already applied to all cards via
  mini_spark. Suite 181/0, pid 6632.

## Previous state — round 14b (spark inset fix)

- **Round 14b (owner 16:45 UTC):** CPU mini-line measured ~13px above card bottom at
  7% (owner crop, scale 2.1x). Causes: legacy 2px center-compress remap in mini_spark
  fought the round-14 pad; 30px box centered in taller text column. Fix: remap removed,
  spark self_stretches to card content height, 1px inset (4px py + 1px = 5px from card
  edge). Tests updated (pad 5→1). Suite 181/0, pid 6140.

## Previous state — round 14 (clip + CPU spark scale)

- **Round 14 (owner 16:38 UTC):** card text clips at the card edge again (min_w(0)+
  overflow_hidden restored; round-12 min-content floor painted text outside cards);
  CPU mini-graph fixed 0-100 scale with 5px top/bottom inset (spark_points pad on
  fixed scales; autoscale unchanged). Three spark geometry tests updated. Suite 181/0,
  pid 14652.

## Previous state — round 13 (per-bar drag + CPU rows)

- **Round 13 (owner 16:28 UTC):** (1) thumb drags dispatch by the GRABBED bar
  (ThumbDrag.page), not active_page — sidebar scrollbar scrolls the cards, page bar
  scrolls the page (v + h dispatch, sidebar h-strip moves sidebar handle x);
  (2) boundary invisible even on hover (↔ cursor only);
  (3) CPU page: big stats + wide detail card replaced by compact stat_block rows
  (memory/disk pattern) — readable at min width, no forced h-scroll. Suite 181/0,
  pid 5032. Regression: catcher_vertical_thumb_drags_per_bar.

## Previous state — round 12 (auto-hide bars + card h-scroll)

- **Round 12 (owner 16:09 UTC):** (1a) sidebar v-scrollbar only on overflow — round 5/6
  always-visible groove retired, hidden strip = zero width; (1b) card area scrolls
  horizontally: scroll box gains overflow_x_scroll, text column no longer clips (rows
  floor at min-content), bottom h-strip inside the sidebar column, only on x-overflow;
  (2) boundary invisible at rest (transparent, hover tint + drag kept);
  (3) page h-strip (stat row) only when it overflows. Suite 181/0, pid 15900.
  Terminology aligned: sidebar scrollbar / resize boundary / page h-scroll.

## Previous state — round 11 (swap + nowrap)

- **Round 11:** owner swapped the blue/red lines: boundary is back RIGHT of the sidebar
  scrollbar ([cards | scrollbar | boundary | page]) — undoes round 10's inside-left move.
  Sidebar label/detail get whitespace_nowrap; round-9 overflow_hidden clips single-line
  text behind the card edge (no more 3-4 line wraps at the 200px default). 181/0, pid 12896.
  Lesson: round-10 boundary-left interpretation was superseded — owner annotations with
  colored lines are ground truth; re-derive order from the image, not the earlier prose.

## Previous state — round 10 (overlap fix + spark autoscale)

- **Round 10:** boundary strip moved INSIDE the sidebar (cards | boundary | scrollbar | page;
  owner: resize handle left of the scrollbar). Default sidebar width 220 -> 200 (fits generic
  names; drag boundary wider for hardware-name detail). 181/0, pid 16536.


- **Round 9 (587918b):** sidebar-over-page overlap FIXED — the sidebar scroll div's
  min-width:auto floored it at the row min-content (~309px in a 220px sidebar), so long
  NIC names widened it and cards+scrollbar painted over the boundary/page column. Fix:
  min_w(0) on the scroll div + overflow_hidden() on the card text column. CPU/Disk/Gpu
  sidebar sparks now autoscale (y_max None) so low-% series fill the box. Regression
  tests: perf_sidebar_no_page_overlap, spark_autoscale_fills_box_at_low_values. 181/0.
- **Round 7:** h-scrollbar moved into a vertical page column below the scroll box (was a
  row sibling → top strip + wrong clamp); context now clamps right of the sidebar
  scrollbar; sidebar sparks 72×30.
- **Round 6 (c6bebe3):** boundary distinct + locked right of scroll; sidebar scrollbar
  visible pre-overflow; page h-scrollbar via stat-row handle.

- **Round 6:** boundary re-colored (distinct from the groove, locked right of the scroll
  column); sidebar scrollbar visible pre-overflow; page pane horizontal scrollbar driven
  by the stat row's own handle (new h_scrollbar strip).
- **Round 5 (4f9f989):** groove-tone sidebar track + thumb-drag handle fix; default width
  220; gap + 6px boundary; 2px graph buffers; stat row h-scroll box.

- **Round 5 (edb2812):** sidebar scrollbar track gets a visible groove tone + thumb-drag
  handle fixed (PerformanceSidebar was falling through to the wrong ScrollHandle); default
  sidebar width 220; gap between list and scrollbar; 6px hover boundary; sparks get a 2px
  top/bottom buffer; stat row owns its horizontal scroll box (taffy doesn't report nested
  overflow to the column handle — headless test proved x-extent stays 0 there).
- **Round 4 (be5f6fe):** generic Ethernet/WiFi/GPU labels (hardware name on detail line);
  boundary-drag resizable sidebar; overflow_x on page column; fixed-scale sidebar sparks.

- **Round 4 (this commit):** NIC sidebar labels generic (Ethernet/WiFi, numbered per kind),
  GPU "GPU n" — hardware names on the detail line; boundary-drag resizable sidebar
  (150–340px) riding the window-wide catcher; page column overflow_x_scroll (no more
  spill-over the sidebar on short windows); sidebar sparks fixed-scale (0–100 percent
  metrics, 0–total memory) so 6% is a blip.
- **Round 3 (9601bd2):** scrollable sidebar; timeline dropdown 30s–24h driving PerfHist.cap;
  running-max autoscale with caption for unknown-max metrics; dense two-column stats.

- **Round 3 (this commit):** sidebar scrolls on short windows (clipped NIC/GPU rows were
  the "ethernet missing" report — data layer always had the Realtek; PDH instance list is
  live, verified by `.git/perf_data_dump.txt`); timeline-window dropdown left of the gear
  (Performance tab only; 30s…24h, default 60s) drives `PerfHist.cap` via `set_cap`;
  graph scaling: percent metrics 0–100, memory 0–total, unknown-max metrics autoscale to
  running max with the scale shown in the caption; stat blocks dense two-column inline.
- **Round 2 (44ba25b):** sidebar thumbnails + detail lines; CPU Total/Logical toggle +
  per-core grid; Handles/Virtualization/cache fields; warmup spike excluded from history.

- **Owner-tested round 1, delta list closed this round:** sidebar items now carry mini
  activity-graph thumbnails (44×22 autoscaled sparks) + two-line rows ("CPU / 9% 4.20 GHz",
  "28.7/31.6 GB (91%)", "SATA · 0%", "S: 0 R: 0 Kbps"), width 176→190; CPU page gets the
  **Total ↔ Logical-processors toggle chips** (view-owned click listeners in processes.rs)
  and a **per-core graph grid** (4 cols × 64px cells, TM-style); caption rows ("% Utilization
  over 60 seconds" / "100%" axis label); TM big-number stat block (Utilization/Speed/
  Processes/Threads/Handles/Up time) + right info column (Base speed, Sockets, Cores,
  Logical processors, Virtualization, L1/L2/L3 cache).
- **Data-layer additions:** cache topology via `GetLogicalProcessorInformationEx`
  (`RelationCache` is a module-level const; `LOGICAL_PROCESSOR_RELATIONSHIP` is an i32 alias;
  real `Level` field, Size-stride walk); Virtualization = CPUID leaf 1 ECX bit 31 (safe
  intrinsic, no unsafe); Handles = ToolHelp32 snapshot + `GetProcessHandleCount` walk at
  ≥5 s cadence, Performance-tab-only (never the 1 Hz hot path — rule preserved); ToolHelp
  symbols live in `Win32::System::Diagnostics::ToolHelp`; `PerfSnapshot.valid` = false on
  the first PDH collect — warmup frames are kept OUT of history graphs (kills the left-edge
  spike the owner saw) while headline stats still show them.
- **PDH ground truth (empirical, R3):** counter paths REQUIRE a leading backslash;
  `PdhGetFormattedCounterArrayW` item layout = stride 24 (szName PWSTR@0, u32@8, f64@16) —
  windows-sys's 16-byte `PDH_FMT_COUNTERVALUE_ITEM_W` is too small (heap AV when used);
  `PhysicalDisk(*)` instances carry volume letters ("3 C:"); GPU Engine counter is
  `Utilization Percentage` (NOT `% Utilization`); `GPU Local Adapter` object does not exist.
- **Static device info:** storage-descriptor strings are ANSI at byte offsets (BusType@28);
  access-0 handles suffice for `IOCTL_STORAGE_QUERY_PROPERTY` (GENERIC_READ denied in
  restricted contexts; length/extents ioctls stay unverified); capacity via PDH volume
  letter + GetDiskFreeSpaceExW; PDH Network Interface instances = real NICs only (GetIfTable2
  returns 39 filter/virtual rows — never use those for the sidebar); EnumDisplayDevices has
  no adapter LUID → GPU↔name pairing is rank-based on dedicated memory.
- **Remaining deviations (later chunks):** memory composition graph (In use/Modified/
  Standby/Free), disk media type HDD/SSD badge (bus shown for now), GPU per-engine graphs +
  driver version/DirectX/temp, per-core hover tooltips, NIC unit polish.
- **Verification:** suite 264/0 (11 ignored) incl. new perf UI unit tests (sidebar items,
  per-core hist cap, adaptive Kbps/Mbps, char-based truncation); headless
  `performance_tab_samples_pdh_and_renders` drives the integrated path with live PDH;
  ignored `perf_data_dump` writes `.git/perf_data_dump.txt`.
- **Delivered:** pid 14700 via schtasks "NGTM" (WS 71 MB, responding).
- **Next:** owner test of round 3; then memory-composition + disk media-type + GPU-engine
  chunks; then remaining-tabs parity per the inventory.

## Current state (2026-12-11)

- **PHASE 4 REFRAMED + 4.1 IN PROGRESS (owner 23:10 UTC).** Owner: "Phase 4 includes feature
  parity for each tab. Start with the processes tab — network in Mbps — then performance,
  then we work through each tab." Supersedes the old internal order (per-adapter tiles first).
  - **4.1 ETW spike:** `crates/ngtm-platform/src/etw_net_probe.rs` (`#[ignore]`d discovery
    test) — per-process net rates have exactly ONE real Windows source: the
    `Microsoft-Windows-Kernel-Network` ETW provider. Standard-user `StartTraceW` →
    **error 5 ACCESS_DENIED** (verified twice; UAC-filtered admin token; Performance Log
    Users group empty). Props-buffer recipe proven: `Wnode.BufferSize` = total block size,
    `WNODE_FLAG_TRACED_GUID`, `ClientContext=1` (QPC), `LogFileNameOffset=0` for pure
    real-time (fixed ERROR_BAD_LENGTH 24 → the privilege error). Community payload map
    (send 10/26/42/58, recv 11/27/43/59) recorded but **unverified** — empirical decode
    against a live elevated session required before trusting it (R3).
  - **4.1 UI + core landed:** `NetRates` model (core, unit-tested) + the Processes-tab Net
    column: three-state sort on the combined sent+recv total, resize/autofit/refit like
    every column (96px default / 72px min; chrome 79→86; all geometry tests re-derived:
    Name=218 @688vp, H0_X=453.5, H1_X=524.5, shrink vp 620, extreme squeeze vp 500, window
    resize 850), `fmt_net` bands — no reading "—" / idle "0 Mbps" / measured "↑x ↓y Mbps".
    AppRoot rows aggregate member readings; `net_map` prunes against live pids each frame.
    Suite **242/0/8**; bench `--bench 200` p50 **1.07 ms** / p99 1.43 (hot path fine);
    clippy adds zero new warnings. Delivered instance redeployed: **pid 10468** (WS 73 MB,
    70 threads, 773 handles, responding).
  - **OWNER DECISION RESOLVED (23:27 UTC): option A** — on-demand UAC elevated child.
  - **4.1b NET WORKER LANDED:** `crates/ngtm-platform/src/net_worker.rs` — the elevated
    child `ngtm --net-worker <outfile> <parent-pid>` runs the ETW Kernel-Network consumer
    and appends cumulative `NET <pid> <sent> <recv>` lines ~1 Hz; a `ngtm-net-tail`
    thread turns deltas into `NetRates` snapshots (first-seen pids = honest zero).
    Orphan safety: the child self-exits when the parent pid is gone; stop = terminate +
    cleanup; unexpected child death degrades to "—" + a status line (R6/R7). UI: the
    **"Net: off/on" chip is pinned to the status-bar right edge** (Processes page;
    fixed hit x regardless of the right text) — one UAC prompt per enable, never
    automatic (option A). Suite **252/0/8** (+10: 8 platform decode/protocol/rate tests
    + 2 UI wiring tests; the enable path is UAC-gated = owner-verified only); bench p50
    1.07 ms; delivered pid 17344 (WS 73 MB, 70 threads, responding).
  - **OWNER BUG ROUND 1 + HARDENING (23:36-~23:55 UTC).** Owner toggled Net on the
    delivered build: UAC prompted, child ran and wrote REAL data (Firefox ~6.8 MB recv
    cumulative in the temp file), but the UI delivered nothing and the header should read
    "Network" not "Net". Diagnosis: tail code proven correct in isolation (diag test
    pointed the real `tail_worker_file` at the live file: rates + status delivered in 3 s);
    the failure was inside the UI process — rows frozen at their pre-toggle state, rx
    drain receiving nothing. Binary string probes were INCONCLUSIVE about exe-vs-source
    drift (the linker splits string literals into shared runs — "ngtm-net-tail" never
    appears contiguous in ANY build), so root cause was not pinned; shipped hardening so
    any recurrence self-reports instead of failing silently:
    - column header renamed "Net" → **"Network"** (owner rule; chip stays "Net: off/on");
    - child NETERR: 15 s grace period before the one-shot warning (a healthy worker's
      first flush used to fire a false alarm that overwrites the UI status line), and a
      second case — events arriving but none decoded → "payload layout unverified" line
      (the R3 signal, previously silent);
    - tail: open-retry window 5 s → 30 s, and give-up now REPORTS on the status line
      (was a silent return); tail thread wrapped in `catch_unwind` (R6) reporting a panic;
    - UI `apply_frame`: `net_tail_finished` liveness check — tail thread done while the
      child lives → teardown + "tail stream ended; Net is off (toggle again)" (no more
      frozen column behind an "on" chip);
    - tests: `net_updates_from_the_worker_channel_reach_the_rows` (the previously
      untested channel→rows link, via `net_worker_for_test_with_sender`), plus the
      `#[ignore]`d `diag_tail_live_worker_file` (NGTM_DIAG_NETFILE) for live-file triage.
    Suite **253/0/9**; clippy clean for the new code; child failure path smoke-verified
    as standard user (exit 1 + "NETERR kernel-network session start failed (error 5)").
    Redelivered: **pid 16544** (WS 72.2 MB, 70 threads, 775 handles, responding).
  - **OWNER FIRST-RUN PENDING (R3):** the community payload map (send ids 10/26/42/58,
    recv 11/27/43/59; pid u32 + size u32 LE @0/@4) is **unverified** — the first enable
    on this machine is the empirical decode. If numbers don't track reality, or a NETERR
    status line appears ("no kernel-network events seen after 15 s" or "events are
    arriving but none decoded"), re-derive the offsets with the probe harness before
    trusting anything.

- **PHASE 3 COMPLETE (owner 22:32 UTC "add to p4 and finish p3").** Parity gaps folded into
  Phase 4 (`58c34af`); 3.2 and 3.3 landed this session.
  - **3.2 (`7e4adc4` + `eec704d`):** keybinding model (Action/KeyChord, `key_<id>=` ini
    lines, defaults EndTask=Delete / FocusSearch=Ctrl+F), binding dispatch FIRST in on_key,
    Up/Down selection navigation; settings dialog gains a shortcut rebind editor (click →
    capture next key; Esc cancels, Backspace clears) + toolbar layout toggles (hide Run-new-
    task / End-task buttons, persisted, render respects them). Geometry re-measured by
    click-scan (dialog 340→566 est; all settings_tests y-constants re-derived). **Real bug
    caught en route:** a scan test wrote `show_end_task=false` into the REAL %APPDATA%
    settings.ini — repaired (file removed; predated no owner change) and `open_view` made
    hermetic (full Settings::default() reset + per-test scratch settings_path). Suite 236/0/7.
  - **3.3 (`8c31aaa` + `5f44306`):** buildable scope done — installer/NGTM.iss (Inno Setup 6,
    per-user), installer/scoop/ngtm.json (template; hash auto-refreshed), scripts/package.ps1
    (PS 5.1-compatible: release → portable zip → SHA256SUMS → manifest refresh → optional
    iscc), THIRD_PARTY_LICENSES.md from the real build graph (`cargo tree --workspace`, 268
    crates, zero unknown; scripts/third_party_licenses.py), docs/distribution.md. **Portable
    exe verified standalone** (clean-dir extract, ran with no other instance, liveness/threads/
    handles/responding). **Owner blockers RESOLVED (23:05 UTC):** code-signing cert →
    **defer**; Scoop bucket repo + release URLs → **defer**; update infra → acknowledged,
    no action; Inno Setup install → **owner to-do list** (install only on explicit go-ahead).
  - Delivered instance redeployed WITH 3.2: **pid 9336** via schtasks "NGTM" (WS 69.9 MB,
    70 threads, 771 handles, responding).
- **PHASE 5+ ROADMAP LANDED (owner 23:05 UTC).** Owner authored `docs/post_parity_roadmap.md`
  (committed with this handoff): detailed Phases 5–8 spec — 5 power-user UX (freeze list,
  view modes, multi-select, filter tokens, window-picker, IFEO takeover), 6 deep inspection
  (ports, lock finder, details inspector, wait chains, attribution, CLI --json), 7 process
  control + rules engine, 8 flight recorder / sensors / security. Board carries it as the
  **Phase 5+ section**; its activation gate: **no Phase 5 chunks while Phase 4 parity work
  is open, unless explicitly instructed.** Guardrails in the spec: zero-dep ngtm-core, no
  serde/toml/tokio without owner approval, no per-process syscalls on the 1 Hz tick, re-run
  `--bench 200` on hot-path-touching chunks.

- **3.5 visual pass DONE (owner 22:30 UTC: "3.5 looks great").** Grouping parity + heat gradient
  confirmed. Owner then asked when old-TM **feature parity** lands (Processes has no Net column;
  the Performance tab is far from TM's screenshot). Gaps recorded on the PLAN board as an
  **UNSCHEDULED "TM feature parity" section** pending owner ordering; per-process net + GPU were
  already Phase 4 (deferred), the rest (per-disk tiles, per-adapter Net tiles, CPU GHz) were not
  on the board at all. **Resolved by owner 22:32 UTC: "add to p4"** — gaps folded into the
  Phase 4 board (`58c34af`), recommended internal order: per-adapter Net tiles → per-disk
  tiles → CPU GHz → machine-wide GPU → GPU detail pane → per-process Net.

- **3.4 COMPLETE (owner "finish 3.4" 21:42 UTC).** Both remaining sub-items landed; benchmark
  round 1 was already reported 20:25 UTC. Suite **226/0/7** throughout.
  - **Crash isolation (`740030b`):** posture audit kept unwind (panic=abort would defeat
    containment; gpui 0.3 verified to have NO callback containment — only test/diagnostic
    catch_unwind — so a UI-thread panic exits the process). Hardening: per-tick `catch_unwind`
    in the sampler (bad tick skipped, `prev` untouched → delta baseline stays consistent, last
    good frame stays on screen); icon worker per-request (replies None); svc worker per-action
    (replies `Direct(Err(...))`). Audit: **zero** unguarded unwrap/expect on live-data paths in
    all four crates (single UI unwrap guarded by is_empty above; only expect = deliberate
    startup sampler spawn). Doc: `docs/crash-isolation.md` (containment matrix + residuals).
  - **ARM64:** code is ARM64-clean — `cargo check --workspace --target aarch64-pc-windows-msvc`
    PASSES on final code (whole workspace incl. gpui 0.3 + gpui_platform_windows). Artifact
    link blocked by the missing VS ARM64 component: BuildTools 18 has no `bin\Hostx64\arm64\
    link.exe` and NO ARM64 CRT anywhere (um\arm64 = Win32 imports only, 439 libs; ucrt\arm64 =
    libucrt only; MSVC lib\arm64 = clang_rt/sancov only — no msvcrt.lib, no libvcruntime).
    rust-lld fallback tried with correct flags (CARGO_ENCODED_RUSTFLAGS, unit-separated) —
    fails only on `could not open 'msvcrt.lib'`. Fix would be the VS Installer "ARM64 build
    tools" component (multi-GB) — **owner declined the install (22:25 UTC): ARM64 stands as
    check-verified, no artifact.**

- **S1 LANDED (owner "do s1" 21:34 UTC) — telemetry perf work COMPLETE.** Cross-tick IO handle
  cache (`IO_HANDLES`): open+close pair was 0.178 ms/tick of the 0.384 ms IO core; one handle
  per live pid, pruned against the live set each snapshot (CloseHandle on eviction), dropped on
  failed query, poison-recovering lock, R6 throughout. Safety probed first (zombie check: held
  handles don't pollute the NT table; pid-reuse: impossible while the handle is held).
  Suite **226/0/7** (+2 tests incl. NtQueryInformationProcess basic-info pid validation — note:
  PROCESS_BASIC_INFORMATION.UniqueProcessId is at offset 32, ExitStatus leads; first read of
  offset 0 was wrong and the test caught it). Measured: snapshot 1.22 → 1.15 ms, `--bench` p50
  1.19 → **1.08–1.12** / p99 ~1.4, sampler tick 1.60 → 1.55 ms. WS unchanged (71.6 MB).
  Delivered build: pid 17576 via schtasks "NGTM". Full arc: tick p50 2.76 → 1.08 ms (−61%).
  Review doc: docs/telemetry-perf-review.md. telprof at `..\telprof` (scratch, uncommitted).

- **PERF CHUNKS P1+P2+P3 ALL LANDED (owner "go" 20:54 UTC).** Tick p50 **2.76 → 1.22 ms
  (−56%)**, p99 3.24 → ~1.65 ms (213 procs; review projected ~1.6 — beat it). Suite 221/0/7.
  - **P1** `3fa4b43`: friendly-name cache keyed (pid, create_time); `ProcCounters.create_time`;
    gate create_time agreement. Snapshot 2.90 → 1.44 ms.
  - **P2** `33b9739`: private usage → Details on-demand handle (`ProcessDetails.private_bytes`);
    `ProcCounters.private_bytes` retired. Snapshot → 1.22–1.30 ms.
  - **P3** `29f70b1`: five core sorts → `sort_by_cached_key((name, pid))`; M5 0.106 → 0.031 ms.
  - **P4** `ace3ec9`: NT buffer warm-starts from previous `ret_len` + 256 KiB headroom
    (`LAST_NT_BUF`); suite 222/0/7; p99 ~1.65 → ~1.49 ms.
  - **P5** (this commit): net parity — `GetIfTable2` every 2nd tick, holds between; exact
    2-tick-interval rates via core `net_mbps`; platform split `sample_system_core`/`sample_net`.
    Suite 224/0/7; sampler tick 1.82 → 1.60 ms. Net graph now updates at 0.5 Hz (honest
    averages); CPU/mem/disk unchanged.
  - **Perf arc complete (P1-P5):** sampler tick ~3.4 → ~1.6 ms; `--bench` snapshot p50
    2.76 → 1.19 ms. Review doc: docs/telemetry-perf-review.md. telprof at `..\telprof`
    (scratch, uncommitted; M9 = P5 tick composition).
  - Delivered build: pid 12232 via schtasks "NGTM" (WS 71.1 MB, 70 threads, responding).

- **Telemetry pipeline perf review DONE 20:49-21:10 UTC (owner ask: "full review ... come back
  with recommendations") — review doc: `docs/telemetry-perf-review.md`.** Measured stage costs
  (telprof scratch crate, 210 procs, p50): full tick ~3.4 ms = enumeration 2.8-2.9 ms (per-proc
  handle extras 1.85 ms = 65%: path query ~1.26 ms + priv ~0.45 ms + irreducible IO core
  0.366 ms; NT query+decode ~1.0 ms) + system 0.54 ms (GetIfTable2 = 96% of it). Recommendations:
  P1 friendly-name cache keyed (pid, create_time) — NT record already decodes create_time and
  drops it (~1.26 ms/tick); P2 private-usage query moved to Details page on-demand handle (~0.45
  ms); P3 core sorts → sort_by_cached_key (~0.09 ms); P4 NT buffer sizing from ret_len (small);
  P5 net table — owner's call. Measured-and-rejected: Arc prev-clone (0.008 ms), handle caching,
  ETW, EnumWindows caching. Projected post-P1..P3: ~1.6 ms tick. Awaiting owner pick of first
  chunk (suggested order P1 → P2 → P3). telprof lives at `..\telprof` (uncommitted scratch).

- **3.5 grouping parity + utilization heat gradient (owner spec 2026-12-11 20:34 UTC, TM
  screenshot reference) CODE COMPLETE — pending owner visual pass.** What landed: (1) child rows
  visibly indented — INDENT_STEP 16→24, formula (depth-1)→depth, so depth-1 members sit one step
  right of the root (previously they aligned with it); (2) whole-group hover wash — hovering any
  row of an app group washes root + members in `theme.wash` via `row_group` (pid→root, rebuilt
  each frame) + `hover_group` state; rows, section headers and column headers set-or-clear it on
  `on_mouse_move` (notify only on change); (3) TM-style two-line header strip — HDR_STRIP_H 40 px
  (was CTRL_XS 24), heat-tinted totals above labels: CPU/Mem = % of machine totals (from
  `frame.delta` + `frame.sys`), Disk = absolute MiB/s on DISK_FULL_SCALE=100 (machine disk
  capacity isn't sampled — documented deviation from "% of total"); (4) per-row gradient on
  CPU/Mem/Disk values via `tokens::util_color` (anchors: 0-5% idle tone = theme.text_secondary —
  the owner's "black", per-theme for legibility; 25% green 0x3FB950; 50% orange 0xD29922;
  100%+ red 0xF85149; linear blends fill the open 25-50 range). **Gotchas:** gpui 0.3
  `InteractiveElement::on_mouse_move` takes `mut self` and returns Self (fluent, by-value) —
  statement-form calls on Stateful<Div> MOVE the element; always `x = x.on_mouse_move(...)`. The
  header strip 24→40 px shifted list top 73→89 — test geometry constants updated (ROOT_Y
  115→131, APPS_HDR_Y 86→102, BG_HDR_Y 144→160; HDR_Y=60 still inside [48,88)). Suite **220/0/7**
  (+6 tests: row_group map, header totals, indent, row util scales, ramp anchors, whole-group
  hover). Release build delivered: live instance pid 2280 (schtasks, WS 72.1 MB, 70 threads,
  responding). Visual verification is the owner's pass (no desktop node here).

- **3.4 benchmark round 1 (owner engaged 20:02 UTC "do it"; run complete 20:23 UTC) DONE —
  methodology agreed, measured, reported.** Protocol: 5 cold-start rounds, alternating launch
  order, kill-verified before each launch; metrics = window-ready time, footprint
  (`Working Set - Private` — TM's own column metric) + WS + private bytes at t+5/15/60 s, idle
  CPU (delta processor-time over t+15..60), startup CPU burst (0..15 s), threads/handles;
  medians of 5, identical counters for both apps. **Results: NGTM footprint 23.0 MB vs TM
  71.7 MB (3.1x smaller — the <=40 MB internal target is MET on footprint; WS 71.6 vs 163.5);
  window-ready 0.21 s vs 0.38 s; idle CPU 0.09% vs 0.17% of machine; startup CPU 0.27% vs
  0.77%. Honest deltas: NGTM private commit 138.7 vs 123.4 MB (+12%), threads 67 vs 48 (gpui
  runtime); handles ~696 vs ~1131.** Tick bench (`--bench 200`, 206 procs): **p50 2.76 ms /
  p99 3.24 ms** — sub-5 ms owner bar met, p50 meets the <=3 ms internal target (prior release
  bench was ~3.4/~3.9). Run 1 was INVALID: TM resisted Stop-Process/taskkill on this build
  (Access Denied), so "cold" launches re-focused the warm instance (see Gotchas). Log:
  `.git\bench_results.txt` (run 1 kept as `.run1`). Delivered instances relaunched at the end:
  NGTM pid 2104 (schtasks, responding); TM pid 19148 was up at 14:23 machine time, closed
  since (owner likely closed it). Process-count mystery closed: the machine really has ~214
  processes (Get-Process agrees with NGTM; TM's screenshot view was partial). Next 3.4
  candidates awaiting owner steer: grouping parity, further reduction, ARM64, crash-isolation.

- **Nav-rail round (16:48 UTC owner ask + TM screenshot, refined 17:11 UTC owner feedback) LANDED
  (`7a6bd34` + `b75666e`):** collapsible left nav rail. The top bar spans the FULL WIDTH above
  the rail; the hamburger toggle leads it at the TOP-LEFT corner and no longer shifts when the
  rail collapses (a click at x=26 lands in both states). The NGTM wordmark lives in the top bar
  beside the toggle so the brand stays visible in both rail states; the rail itself is nav items
  only (labelled expanded / icon-only collapsed) + the phase caption. Persisted
  `nav=expanded|collapsed` in settings.ini; settings dialog has a Navigation section. Viewport
  refits on toggle (688↔832 at 900w). Suite 214/0/7. Live instance is pid 1780 on this build
  (direct-exe schtasks, WS ~71 MB, 70 threads).
  Geometry note (superseded): the original `7a6bd34` led the toggle from the CONTENT-column top
  bar, so it moved 226→82 when collapsed; `b75666e` moved the toggle to a full-width bar (fixed
  x=26) and the wordmark out of the collapsible rail.

- **Session 2026-12-11 (afternoon, owner awake):** owner visual pass on the scrollbar build
  closed with "Looks good" (15:46 UTC). Owner directive (15:48 UTC): **"Keep going until
  you're ready to start 3.4"** — the Phase 2c polish queue is COMPLETE (Details live-refresh
  ✅ `2662f23` → Services context menu ✅ `53748e6` → svchost service name ✅ `864bf01` →
  on-demand UAC ✅ `b11efec` → Disk column ✅ `d99eae7`), and **3.1 themes/density LANDED**
  (`9fa1928` theme settings + `b94afd3` density). Owner feedback round (16:18 UTC): theme
  switches + density confirmed good; three fixes landed as `03f28f4` — Disk column "MB/s"
  unit suffix, default generic icon for icon-less rows, and the stray console window fixed
  (it was the schtasks `cmd /c` wrapper, NOT the exe — launch pattern is now `/tr` directly
  at the exe, no wrapper; stderr capture dropped, smoke is liveness/WS/threads). Suite
  211/0/7 after a test-determinism fix (see below). **This is the 3.4 starting line — report
  to the owner and await input before 3.4** (3.4 needs owner input: benchmark methodology,
  TM baseline confirmation, Process Explorer availability).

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
  clean — no crash artifacts either way). pid 15080 exited cleanly around 16:2x UTC (almost
  certainly the owner exiting from the tray). Lineage continues: 12248 (disk build) → 14512
  (3.1b build) → 15308 (owner-fixes build `03f28f4`) → 6980 (nav-rail build `7a6bd34`) →
  **1780** (nav-toggle follow-up build `b75666e`, WS ~71 MB, 70 threads, direct-exe schtasks
  launch — NO cmd wrapper, the DOS-window fix). **Launch pattern (owner ask
  2026-12-11): `/tr` = exe path directly.** The old `cmd /c ngtm.exe 2> log` wrapper kept a
  console window alive for the app's whole lifetime; stderr capture is gone with it (the
  exe itself is `windows` subsystem and opens no console). Smoke = liveness + WS + threads.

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
  hosted-service name) · `9473b3c` (docs 2.c3) · `b11efec` (2.c4 on-demand UAC) · `25d2418`
  (docs 2.c4) · `d99eae7` (2.c5 Disk column) · `26fc374` (docs 2.c5) · **`9fa1928`** (3.1a
  theme settings) · **`b94afd3`** (3.1b density) · **`03f28f4`** (owner-feedback fixes) ·
  **`7a6bd34`** (3.2 collapsible nav rail) · **`b75666e`** (nav toggle to the top-left corner +
  wordmark always visible — current).
- **Builds/tests:** `cargo test --workspace` → **214 passed, 7 ignored** (19 core, 50 platform,
  147 ui lib, 2 app, 3 scroll_probe), zero warnings. **Test-determinism lesson (`03f28f4`):**
  `virtualization_keeps_full_scroll_extent` read the LIVE process table AND the owner's
  persisted `%APPDATA%\NGTM\settings.ini` — the saved `density=comfortable` (38px rows)
  diverged from the test's Base-pixel extent math and broke it deterministically (gap =
  rows × 6px). It now pins `Density::Base`, stops the sampler, and swaps in a synthetic
  603-row table. Any future geometry test must likewise not depend on live state. The 7 ignored: the NT offset-discovery probe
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
  window (dark charcoal) with the live Processes page (grouping, sort/resize columns + the
  2.c5 Disk column, virtualization, context menu, search) + persistent toolbar (Run new task dialog / End task) +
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
  `ngtm-shell` thread) + **settings dialog (3.1: gear in every page's toolbar — Dark/Light/
  System theme, 7 accents, row density; persisted to %APPDATA%\NGTM\settings.ini)**;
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
  (events outside never reach the app). **Stale-hitbox trap (nav rail, `7a6bd34`):** a click
  at coordinates from a PREVIOUS layout silently misses after the layout changed (no error —
  the listener just never fires). The nav toggle leads the top bar, so collapsing the rail
  moved it 226→82; the first test run "failed" because it clicked the stale x. When a state
  change moves the thing you're about to click, re-derive the position (a small x-sweep
  finds it); beware "proofs" from no-redraw paths — a stale hitbox can make a wrong click
  appear to work.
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

0. **Phase 8 IN PROGRESS** (owner directive 2026-12-13 22:11: "finish phase 8"). Done this
   session: search-bar reset-on-blur + clear X (`c5eedb6`); **8.1 spike-attributing flight
   recorder** (`869d622` — core `flight.rs` interner + top-3 CPU/disk attribution +
   FlightRecorder; sampler `SampleFrame.attr`; `PerfHist.attr` ring feeds the hover tooltip,
   naming the culprit even after exit; core flight 6 + ui hover 2 green; 3,600-bucket <3 MB
   structural bound). **Next: 8.2 live per-file disk paths.** Mirror `net_worker.rs` (the
   elevated ETW-child pattern): pure decode/aggregate helpers FIRST (hermetic), then the
   `--disk-worker` runas child (Kernel-Disk / Kernel-File, DISK_IO/FILE_IO), parent tail +
   split Send/Receive net tooltips + unelevated fallback prompt. CAVEAT: the ETW live session
   is NOT hermetically testable (needs elevation) — ship the pure model + worker with unit
   tests on the decode/aggregate helpers, exactly how 4.1/4.1b shipped net with the R3 payload
   caveat. Then 8.3 sensors, 8.4 multi-tray/mini-graphs, 8.5 trust/privacy/Autoruns-lite.
   Close phase 8 with ONE full suite + single deploy + RAM <=80 MB + final report.

1. **Phase 7 COMPLETE + deployed** (7.1 69e6863, 7.2 3d7d46b, 7.3 13add29, 7.4
   cfb4211, 7.5 26e9a5). FULL suite 416/0/15 green; single deploy done: pid **3988**,
   RAM 75.7 MB. Final phase report delivered to owner. Owner visual pass pending (new menu
   items, governor opt-in via rules.ini [governor]). Next roadmap phase: 8 (bounded flight
   recorder, pluggable sensors, security) on owner steer.
2. **Owner to-do (not agent action):** Inno Setup install decision; code-signing cert and
   Scoop bucket deferred by owner — revisit only if owner raises them.
3. **Optional follow-ups (values-aligned, do not act without steer):** event-driven sampler
   wake; scroll-into-view for arrow navigation; benchmark round 3; TM comparison reopen;
   dump-file async worker if the synchronous block ever bites (large processes).

## Gotchas (learned this session)

- **windows-sys has no 0.62.** Pinned **0.61**. Module map (verified by grepping the registry src):
  - Toolhelp32 → `Win32::System::Diagnostics::ToolHelp` (feature `Win32_System_Diagnostics_ToolHelp`)
  - ETW → `Win32::System::Diagnostics::Etw` (feature `Win32_System_Diagnostics_Etw`);
    `StartTraceW` against Kernel-Network needs admin or Performance Log Users membership
    (error 5 for a UAC-filtered standard token). Types: `CONTROLTRACE_HANDLE`/`PROCESSTRACE_HANDLE`
    are `{ Value: u64 }` structs; `EVENT_TRACE_LOGFILEW` unions carry
    `Anonymous1.ProcessTraceMode` / `Anonymous2.EventRecordCallback`.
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
- **Taskmgr resists `Stop-Process`/`taskkill /F` on this build (Access Denied — even for a TM
  the same shell just launched: medium integrity, same user, same session).** What works: WMI
  `Get-CimInstance Win32_Process -Filter "ProcessId=N" | Invoke-CimMethod -MethodName Terminate`
  (rc=0, verified). NGTM kills fine via Stop-Process. Automation lesson: **single-instance apps
  silently invalidate cold-start measurements** — launching TM/NGTM while one runs just
  re-focuses the old window (same pid, stale CPU); always kill-verify (process actually gone)
  and assert the measured pid is NEW before trusting the numbers.
- **`ngtm.exe` is a `windows`-subsystem exe: CLI output from exec sessions needs
  `Start-Process -FilePath ... -ArgumentList '--bench','200' -RedirectStandardOutput file
  -NoNewWindow -Wait`** — a bare `& .\ngtm.exe --list` captures nothing (no console to attach
  to). `--bench [n]` prints tick p50/p99; `--list` prints the process table.
- Keep this file, VISION.md, PLAN.md, docs/ current at the end of every task. Commit before reporting.
  - **Bug round 2 (owner: \"Still nothing\"):** verified multi-protocol traffic on the
    machine (1 MB TCP download + UDP DNS/ICMP) produced ZERO classified events in the
    child's live ETW session - and the shipped build could not tell raw-zero from
    classified-zero (event_count incremented only on classification). Diagnosis build:
    RAW_COUNT counts every non-empty record before classification; NETERR now splits
    \"N events arrived but none matched the id map\" (R3 signal, fires at 15 s) from
    \"no network events in 120 s\" (informational); the consumer thread reports a ProcessTrace
    early exit (silent stream death). Redelivered pid 11288; owner re-toggle will localize
    provider-vs-idmap-vs-UI in one status line.

**Bug round 3 resolved to root cause (00:15 UTC):** child self-test (loopback UDP burst
through its own session) = 0 events -> Kernel-Network provider SILENT machine-wide for
new sessions. Timeline: worked ~17:40 local (run 1 Firefox data), silent from ~17:47;
only ETW-relevant event between = TerminateProcess on attached child 8500 during the
77ff900 redeploy. Hard kill of an attached real-time consumer wedged the kernel provider.
Shipped: graceful stop (stopflag file; child unwinds session; terminate only fallback),
self-test quiet on success. REBOOT required to clear the wedged provider (owner action).
Relaunch via schtasks after reboot, owner toggles Net to verify.

**Resolution (00:45 UTC):** Net column LIVE for owner (fast.com: Firefox d851, pia d925).
Root cause chain closed: provider wedge (reboot-cleared) + UAC-launch frame-pump kill
(e38072a, launch off-thread) + my Set-Content encoding mishap (restored via git).
4.1c (3916c45): Network header = system rx/tx aggregate via row formatter, heat vs
NET_FULL_SCALE=1000. Next: owner confirms header, then Performance-tab parity.

**Bug round (00:59 UTC):** owner re-reported header inaccuracy + runs-when-toggle-off
(3x). Root cause: 4.1c used sampler sample_net() = ALL GetIfTable2 interfaces -> PIA
virtual adapter + loopback double-count (4489 vs ~1540 real), and sampler ignores the
toggle. Fix 4.1d: header aggregate = sum_net_rates(net_map) fold -> equals column sum,
worker off -> dash. Fields hdr_net_rx/tx removed. Suite 170/56 green, pid 9144.
Next: owner confirms header; then Performance-tab parity.

**4.1e (net width):** owner snip showed clipping at 4-digit speeds. Net col 96->128,
MIN 72->116; auto_fit header-aware (BODY aggregate counted); geometry tests re-measured
(Name 218->186, H0_X 421.5, H1_X 492.5, X_PID 458, X_CPU 528, refit viewport 640).
171 green, pid 18176. Awaiting owner visual confirm; then Performance-tab parity.

**4.1f (04:55 UTC):** header math fix. Probe (dump_interface_table, #[ignore]) showed
Realtek x4 (filter bindings) + WireGuard tunnel double-count. Header now = physical-NIC
rate (sample_net_split filter: IfType 6/71, no '-0000' suffix, no 'Virtual'), worker-gated.
sum_net_rates removed. 171/57 green, pid 2164. Awaiting owner confirm; then Perf-tab parity.

**4.1g (05:20 UTC):** Disk col: rows+header one decimal ("24.0 MB/s"), idle "0 MB/s";
width 88 (fits "99999.9 MB/s" at BODY). Geometry re-measured (+8px shift). Extreme-squeeze
viewport 560. 171 green, pid 18280. Network section owner-confirmed done. Next: owner
confirms Disk, then Performance-tab parity (standing order).

**4.1h (03:15 UTC):** Name header left-aligned (owner ask): items_start + 22px icon-slot
pad, sits under row name text; header_cell left flag. 171 green, pid 10400.
Processes tab polish complete pending owner sign-off.

**4.1i (03:32 UTC):** header polish: Name flush-left (icon-start alignment, pad removed
per owner); label-only headers (Name/PID) get BODY-size spacer row so labels sit at same
y as numeric-column labels. 171 green, pid 14016.


## Round 50 landed (6c14892) - TM benchmark harness + pre-optimization baseline
- scripts/bench_vs_tm.ps1 (-Label/-SoakSeconds/-SkipInteractive); raw JSON in benchmarks/; side-by-side table + env header + notes in docs/benchmarks.md.
- Baseline @ 8ff10ce: cold median 409ms (target <300, flagged); WS p50 73.5 vs TM 163.3 MiB (budget <=80 OK);
  tick p50 1.00ms p99 1.23ms (<=3 OK); idle CPU 0/0; handles 795 vs 1122; threads 72 vs 49 (flagged);
  GPU 45.1 vs 18.9 MiB (flagged); private commit 141 vs 122 MiB (flagged); t70 post-prewarm +0.35 MiB.
- GOTCHAS: exec cleanup kills Start-Process children -> launch via Win32_Process Create; PDH process instances
  are name/#N not pid (resolve via wildcard sample); PDH Thread set corrupt on this host -> cs null per R6;
  SendKeys backspace key is {BACKSPACE} not {BACK}; Start-AppStd sleeps 400ms before returning (cold timer starts
  before the call). Performance-tab scenario needs interactive run (no -SkipInteractive).


## Round 51 landed (b4cab43) - startup/idle attribution + optimization pass
- Prewarm deferred ~2s off-thread; dx_version/nvidia-smi gated to Performance-tab open (nvidia child exits on
  NotFound); ngtm-svc/ngtm-locks workers lazy-spawned on first use (-2 idle threads: 72 -> 69 p50).
- Sampler: 50ms poll -> Mutex+Condvar (wake_req swap under lock; hidden ~0.2 Hz), unbounded channel ->
  latest-wins mailbox. Hide-to-tray: SetProcessWorkingSetSizeEx WS trim. --startup-timing/NGTM_STARTUP_TIMING=1
  flag prints view_new_ms/first_render_ms (probes in lib.rs run() + ProcessesView::render FIRST_RENDER_DONE swap).
- Bench round51 @ b4cab43 (benchmarks/20261213_233602_round51_b4cab43.json, docs/benchmarks.md section):
  cold 410ms vs 409 baseline (noise; startup-timing: view_new 179ms, first_render 355ms => harness overhead ~55ms);
  WS 74.5, privWs 25.4, commit 140.9, handles 792, threads 69, GPU 44.7, tick p50 0.998/p99 1.11ms, t70 -0.18 MiB.
  Unchanged items (cold/WS/commit/GPU) are GPUI/wgpu/dxgi-bound -> Round 52 decision surface.
- ATTRIBUTION NULL (R7): per-thread start-address module breakdown unreadable on 26100 (THREAD_BASIC_INFORMATION
  demands exactly 48B shifted layout; WMI StartAddress=0). Thread-count deltas used instead.
- Suites green: core 64+1ign, platform 150+18ign, ui 259+1ign, scroll_probe 3, app 8. Deployed: release exe relaunched.
- GOTCHA: bench JSON records HEAD at run time - commit code BEFORE benching or the label is stale (first r51 run
  labeled 1829f9b from an uncommitted tree; re-run after committing b4cab43).

## Round 52 landed (1822ded) - NT IO decode + Performance-tab off-threading
- IO_HANDLES cache REMOVED: IO counters decoded from the NT record (0xD0..0xF8; empirically
  verified - nt_io_offset_discovery dump + live bracket test + IO-agreement gate in
  nt_records_pass, R3 fallback intact). Protected procs now show real IO. Handles 792 -> 705.
- PerfData (PDH+WMI statics) moved to ngtm-perf worker on first tab visit; UI drains a
  latest-wins mailbox (PerfReply = snapshot + PerfStatics clone). PdhCloseQuery off-thread.
- PerfHist interning: rejected as pennies (docs/telemetry-perf-review.md S1 section updated).
- Bench round52 @ 1822ded (benchmarks/20261214_075050_round52_1822ded.json, docs section):
  tick p50 0.765ms p99 0.817ms (-24%/-33% vs baseline); handles 705 (-87); WS 74.3;
  cold 408 (noise); commit 141.5; GPU 45.1; t70 -0.10; search delta -0.08.
- Suites: core 64+1ign, platform 149+19ign, ui 259+1ign+scroll 3, app 8. Test gotcha:
  perf tests now pump frames until the worker mailbox delivers (async handoff).
- Deployed: release exe relaunched (standard user).

## Round 53 landed (642e72a) - final responsiveness, blind-spot verification & cleanup
- Cold-start isolation (measure-only): 5 launches with NGTM_STARTUP_TIMING=1 — internal
  view_new ~181 ms, first_render median 410 ms vs harness 409 ms. Frame-1 blocking work is
  off-thread, so the remainder is GPUI/DX11 loader floor — no startup surgery (>50 ms rule).
- Off-thread the last UI-thread blockers: svchost map -> one-shot ngtm-svchost worker;
  role tags -> ngtm-roletags worker (role_pending set, degrade-to-"" on Disconnected);
  sensors -> ngtm-sensors poller (~1 Hz, Arc<AtomicBool> needed-flag, respawn on death).
  All catch_unwind-wrapped; svchost friendly names now land 1+ frames after the first
  svchost frame (test svchost_row_displays_hosted_service pre-seeds the map — unaffected).
- Perf guards: hover notify only on (key, idx) bucket transitions; sparkline decimates to
  <= width columns (stride div_ceil, newest sample kept) and the hover dot reuses the first
  series' pts (ring index / stride); PerfHist.attr capped at ATTR_MAX=3600 independently
  (spike_lines maps graph idx through cpu.len()-attr.len() offset).
- Item 4 security audit: verdict SOUND, no changes — arg_quote (launch.rs:43) is a correct
  CommandLineToArgvW escaper; all elevated call sites use it; child allowlists complete
  (APPROVED_SUBKEYS/SOURCE_SUBKEYS, temp_path_ok, numeric parse, hive allowlist).
- Test hardening: perf_disk_page_tm_statics_render poll budget 45->90 (load flake; WMI
  statics latency-bound, passes isolated at 67 s).
- Bench round53 @ 642e72a (benchmarks/20261214_085327_round53_642e72a.json, docs section) —
  FIRST FULL-INTERACTIVE run (no -SkipInteractive; Performance-tab soak + hover scrub):
  tick p50 0.764ms p99 0.848ms; handles 705; threads 69; WS 74.52; cold 409; GPU 45.09;
  search delta -0.38; perf soak WS 74.47 / CPU 0%. All budgets hold.
- Suites: core 64+1ign, platform 149+19ign, ui 259+1ign+3, app 4+4. All green.
- Deployed: release exe relaunched via WMI.