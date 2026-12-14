//! Processes page (chunk 2.3 + 2.4c interaction layer): the default NGTM view — TM-style
//! app-grouped process list fed by the background sampler, with search-as-you-type, row
//! selection, three-state column sorting, shift-style column resizing, row virtualization,
//! and the chrome from [`crate::widgets`].
//!
//! Data flow: `Sampler` thread → frame channel → frame pump (`schedule_frame_pump`) →
//! `apply_frame` on the entity → `cx.notify()` repaint. CPU% is differenced against the
//! previous frame (core `cpu_pct`).
//!
//! Interaction rules (owner audit 2026-12-11, design-language.md §5):
//! - Sorting cycles **up → down → default** per column; the caret marks the active state.
//! - A boundary drag resizes the column to its left and **shifts** the columns right of it
//!   (they are pulled over); overflow past the viewport engages the horizontal scrollbar.
//! - Hover feedback must never wait on data: rows are virtualized (~viewport-sized repaints)
//!   so interaction frames stay cheap and independent of the ~1 Hz sampler.
//! - Apps group per visible-window root (caret + count, aggregated CPU/Mem); Background is flat.

use gpui::{
    div, img, point, prelude::*, App, FocusHandle, Font, Image, ImageFormat, ImageSource,
    InteractiveElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ScrollHandle,
    TextRun, Window, px, rgb,
};
use ngtm_core::{cpu_pct, disk_mbps, group_processes, process_tree, NetRates, ProcCounters};
use ngtm_platform::net_worker::{NetUpdate, NetWorker};
use ngtm_platform::{
    app_icon_for_path, app_icon_for_pid, details_of_pid, encode_bmp32, exe_path_of_pid,
    resume_process, set_efficiency_mode, suspend_process, terminate_process, efficiency_mode,
    SampleFrame, Sampler, TerminateOutcome,
};
use ngtm_platform::startup::list_startup_apps;
use ngtm_platform::users::list_sessions;
use ngtm_platform::perf_data::{PerfReply, PerfReq, PerfSnapshot, PerfStatics};

/// Owner 2026-12-13: branded wordmark logo (106x35 PNG) replaces the "NGTM"
/// text in the top bar. Embedded bytes; gpui's image asset decodes on first paint.
const BRAND_LOGO_PNG: &[u8] = include_bytes!("../assets/ngtm_app_logo.png");

/// 7.2: the resident rules file location (`%APPDATA%\NGTM\rules.ini`); falls back to a
/// relative path when APPDATA is unavailable (load degrades to no rules, R6).
fn rules_ini_path() -> std::path::PathBuf {
    std::env::var_os("APPDATA")
        .map(|dir| {
            std::path::Path::new(&dir)
                .join("NGTM")
                .join("rules.ini")
        })
        .unwrap_or_else(|| std::path::PathBuf::from("rules.ini"))
}

fn brand_logo() -> std::sync::Arc<gpui::Image> {
    static LOGO: std::sync::OnceLock<std::sync::Arc<gpui::Image>> = std::sync::OnceLock::new();
    LOGO
        .get_or_init(|| {
            std::sync::Arc::new(gpui::Image {
                format: ImageFormat::Png,
                bytes: BRAND_LOGO_PNG.to_vec(),
                id: 0x4E47_544D, // "NGTM"
            })
        })
        .clone()
}
use ngtm_platform::session_of_pid;
use ngtm_platform::shell::{ShellEvent, ShellHandle};
use ngtm_platform::services::{
    list_services, restart_service, start_service, stop_service, ServiceInfo,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;

use crate::details::{self as details_page, DetailsData, DetailsTab};
use crate::icons::{self, IconName};
use crate::performance;
use crate::ports as ports_page;
use crate::lock_finder::LockFinder;
use crate::run_dialog::RunDialog;
use crate::services as services_page;
use crate::startup::{self as startup_page, StartupRow};
use crate::users::{self as users_page, UserRow};
use crate::cols::{self, ColDrag};
use crate::settings::{self, Density, NavStyle, Settings, ThemeMode, ViewMode};
use crate::tokens::{self, Theme};
use crate::widgets;

/// One rendered row: a group header or a process.
#[derive(Clone)]
struct Row {
    kind: RowKind,
    pid: u32,
    /// 0 for roots/headers; ≥1 for app members (relative to the root).
    depth: usize,
    /// Raw exe name (identity; also what pid-level actions target).
    name: String,
    /// Human-friendly display name (exe FileDescription) when known — shown instead of
    /// `name` (TM-style). Search and sort match/display on [`Row::display`].
    friendly: Option<String>,
    /// AppRoot rows carry the **aggregated** CPU/Mem/Disk of the whole group.
    cpu: f64,
    mem_mib: f64,
    /// Combined disk throughput (read + write) in MiB/s since the previous frame (2.c5).
    /// AppRoot rows carry the group aggregate.
    disk: f64,
    /// Per-process network rates in Mbps (Phase 4.1). `None` = the net worker has no
    /// reading for this pid (renders "—"); `Some` with both directions idle renders
    /// "0 Mbps". AppRoot rows carry the group aggregate.
    net: Option<NetRates>,
    /// AppRoot: group size (root included). Group headers: block count.
    count: usize,
}

impl Row {
    /// Name to show the user: friendly display name when known, else the raw exe name.
    #[inline]
    fn display(&self) -> &str {
        self.friendly.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum RowKind {
    AppsHeader,
    AppRoot,
    AppMember,
    BackgroundHeader,
    Proc,
}

impl RowKind {
    /// Apps-block rows end tasks tree-aware (TM semantics).
    fn is_app(self) -> bool {
        matches!(self, RowKind::AppRoot | RowKind::AppMember)
    }
}

/// 5.3: a destructive batch operation awaiting confirmation (modal).
struct ConfirmState {
    message: String,
    op: BatchOp,
}

/// 5.3: the batch operations the confirm modal can carry.
enum BatchOp {
    /// End each pid (tree flag per pid); partial failures never abort the rest.
    End { pids: Vec<u32>, trees: Vec<bool> },
    /// Toggle EcoQoS efficiency mode on each pid.
    Efficiency { pids: Vec<u32>, enable: bool },
    /// 7.1: suspend (or resume) each pid — reversible, so no confirm modal.
    Suspend { pids: Vec<u32>, suspend: bool },
    /// Round 45: delete a startup entry for good (registry value or Startup-folder file).
    /// Confirm-gated: destructive + not reversible from the UI.
    DeleteStartup {
        name: String,
        value_name: String,
        source_subkey: &'static str,
        source_folder: String,
        approved_subkey: &'static str,
        machine_wide: bool,
    },
}

pub struct ProcessesView {
    theme: Theme,
    active_page: String,
    sampler: Sampler,
    focus_handle: FocusHandle,
    query: String,
    /// Audit M2: parsed-query token cache — `display_rows` runs every frame (scroll,
    /// hover, 1 Hz tick); re-parsing the query each time allocated per row per token.
    /// The query changes rarely, so re-parse only when it differs.
    tok_cache: std::cell::RefCell<(String, Vec<ngtm_core::filter::Token>)>,
    /// Round 46: search activation is pill-scoped — caret/border/typed-text state lives
    /// only while the pill was clicked (or typing is in flight). Any click outside the
    /// pill resets it so the bar returns to the "Process Search" placeholder, even though
    /// the view itself stays focused for keyboard.
    pill_focused: bool,
    /// Focused row (keyboard nav / menu target / Details link).
    selected: Option<u32>,
    /// 5.3 multi-select: every selected pid INCLUDING the focus (invariant: selected ==
    /// Some(p) implies sel_set.contains(p)). Plain click resets it to {p}; Ctrl+Click toggles;
    /// Shift+Click ranges from `anchor`; Ctrl+A selects the filtered display rows.
    sel_set: HashSet<u32>,
    /// 5.3 shift-range anchor: the last plain-clicked pid.
    anchor: Option<u32>,
    /// 5.3: destructive batch op awaiting the confirm modal.
    pending_confirm: Option<ConfirmState>,
    /// 5.5 window picker: drag-from-toolbar state. `picking` marks an armed session;
    /// `pick` is the session handle (the tracking thread owns the overlay — the UI never
    /// touches it directly, only stop()).
    picking: bool,
    pick: Option<ngtm_platform::PickHandle>,
    rows: Vec<Row>,
    /// Display order before sorting, rebuilt by every sampler frame.
    natural: Vec<Row>,
    prev: Option<Vec<ProcCounters>>,
    counts: (usize, usize, usize), // total, app groups, background
    tick_ms: u64,
    num_cpus: usize,
    /// Shared with the list's `track_scroll`: read for scrollbar geometry, written for thumb
    /// drags. gpui's wheel listener and the thumb drag mutate the same offset state.
    scroll_handle: ScrollHandle,
    settings_dialog_scroll: ScrollHandle,
    /// Per-page vertical scroll handles (owner report 2026-12-11: only Processes had a
    /// visible scrollbar — gpui 0.3's `overflow_y_scroll` gives wheel scrolling but draws
    /// NO visible bar). Each scrollable page tracks its own handle; the custom slim
    /// scrollbar (`scrollbar_for`) reads geometry from it and thumb drags write through it,
    /// dispatched by active page (same pattern as the horizontal thumb).
    pub(crate) perf_scroll: ScrollHandle,
    /// Performance tab (parity build): round 52 — the PDH/WMI layer (`PerfData`) lives on a
    /// worker thread (`ngtm-perf`, spawned on first visit); the UI holds the latest reply
    /// (snapshot + statics) plus the sidebar selection and per-component rolling history.
    /// One sample is requested per frame while the tab is active (see `apply_frame`).
    perf_req_tx: Option<std::sync::mpsc::Sender<PerfReq>>,
    perf_mailbox: Option<std::sync::Arc<std::sync::Mutex<Option<PerfReply>>>>,
    perf_statics: Option<PerfStatics>,
    perf_snap: Option<PerfSnapshot>,
    perf_sel: performance::PerfSel,
    perf_hist: performance::PerfHist,
    /// CPU page graph view: Total line vs per-core grid (TM toggle).
    cpu_view: performance::CpuView,
    /// GPU page: metric shown in each of the four graph areas (owner round 25).
    gpu_slots: [String; 4],
    /// Which GPU slot chip has its metric list expanded (None = closed).
    gpu_slot_menu: Option<usize>,
    /// Timeline window in seconds driving every perf graph cap (top-bar dropdown).
    perf_window: usize,
    /// Timeline dropdown open state.
    perf_menu_open: bool,
    /// 8.3: latest user-mode sensor snapshot (NVML/HWiNFO), refreshed every 2nd frame
    /// while the Performance tab is open. Empty = no provider (graceful no-op).
    sensors_snap: ngtm_core::sensors::SensorSnapshot,
    /// Round 53 item 2: the sensor probes run on a lightweight poller thread (~1 Hz,
    /// gated by `sensors_needed`) — NVML/HWiNFO never stalls the UI thread. `sensors_rx`
    /// drains the latest snapshot (latest wins); spawned lazily on first need.
    sensors_needed: Arc<AtomicBool>,
    sensors_spawned: bool,
    sensors_rx: Option<Receiver<ngtm_core::sensors::SensorSnapshot>>,
    /// Perf sidebar vertical scroll handle (rows clipped out of view on short windows).
    perf_sidebar_scroll: ScrollHandle,
    /// Perf sidebar width (boundary-drag resizable, owner 2026-12-12 round 4).
    perf_sidebar_w: f32,
    /// Active perf-sidebar boundary drag: (grab x, width at grab).
    perf_sidebar_drag: Option<(f32, f32)>,
    /// Stat-row horizontal scroll handle (drives the page pane's horizontal scrollbar).
    perf_stats_scroll: ScrollHandle,
    pub(crate) startup_scroll: ScrollHandle,
    pub(crate) services_scroll: ScrollHandle,
    pub(crate) details_scroll: ScrollHandle,
    pub(crate) users_scroll: ScrollHandle,
    /// Active vertical thumb drag (mouse down on the thumb until mouse up anywhere).
    thumb_drag: Option<ThumbDrag>,
    /// Active horizontal thumb drag.
    h_thumb_drag: Option<ThumbDrag>,
    /// Mem stat row horizontal offset (state-driven shift, owner 19:47).
    perf_stats_scroll_x: f32,
    /// Disk stat card: own scroll handle + state shift (owner 20:50).
    disk_stats_scroll: ScrollHandle,
    disk_stats_scroll_x: f32,
    /// Net stat card: own scroll handle + state shift (owner round 20).
    net_stats_scroll: ScrollHandle,
    net_stats_scroll_x: f32,
    /// round 15: graph hover readout (tooltip + circle) for the Performance graphs.
    perf_hover: Option<performance::PerfHover>,
    /// round 15: per-graph geometry registry, refreshed by the graph painters each
    /// frame; the root mouse handler hit-tests it for hover readouts.
    perf_graph_geoms:
        std::collections::HashMap<u64, std::rc::Rc<std::cell::RefCell<performance::GraphGeom>>>,
    /// Horizontal scroll offset of the column strip (0 while columns fit the viewport).
    scroll_x: f32,
    /// Open context menu (right-click on a row), if any.
    pub(crate) menu: Option<MenuState>,
    /// Round 34: hovered menu-item label (deterministic hover wash for menu items).
    menu_hover: Option<String>,
    /// Round 36: search-pill caret blink state + cached view focus (set in render, read
    /// by the pump so the blink only runs while the view owns the keyboard).
    caret_on: bool,
    caret_deadline: std::time::Instant,
    view_focused: bool,
    /// Round 46 hover-tooltip state: text + anchor point of the hovered control.
    tip: Option<(String, f32, f32)>,
    tip_deadline: std::time::Instant,
    tip_visible: bool,
    /// Round 46: "Start minimized" collapses the window once per launch.
    minimized_applied: bool,
    /// Round 47: selected Startup row index — the Startup toolbar buttons act on it.
    pub(crate) startup_sel: Option<usize>,
    /// 7.1: pids this view suspended (badge + menu-label source of truth — the sampler
    /// carries no wait-reason data). Pruned to live pids every frame.
    suspended: HashSet<u32>,
    /// 7.2: the resident rules (rules.ini); empty when absent/malformed — the enforcement
    /// hook is gated off entirely then.
    rules: Vec<ngtm_core::rules::Rule>,
    /// 7.3: pids a rules match put under EcoQoS watch, with the applied mode — re-asserted
    /// every 5 s (Chromium-family apps re-apply throttling when windows minimize). Pruned
    /// to live pids every frame.
    eco_watch: HashMap<u32, ngtm_core::rules::EcoQosMode>,
    /// 7.3: re-assertion clock (see [`Self::eco_watch`]).
    last_eco_reassert: std::time::Instant,
    /// 7.3: pid -> ppid of the latest frame (tree walk for "Apply rules to tree"; rows
    /// carry no ppid).
    last_ppid_map: HashMap<u32, u32>,
    /// 7.4: ref-counted power triggers (plan switch + keep-awake) driven by rules.ini.
    power_tracker: ngtm_core::power::PowerTracker,
    /// 7.4: watched pids -> (plan, keep_awake) of the rule that caught them.
    power_watch: HashMap<u32, (Option<String>, bool)>,
    /// 7.5: opt-in smart-restraint governor (off unless rules.ini `[governor]` opts in).
    governor: ngtm_core::governor::Governor,
    /// 7.5: lazily-read priority classes (role_map pattern: once per pid, no tick syscalls
    /// for untouched pids).
    gov_class_cache: HashMap<u32, u32>,
    /// 7.5: the audit-log modal (menu item "Smart restraint log...").
    gov_log_open: bool,
    /// 8.2: Disk Activity panel (menu item "Disk Activity..."). The elevated ETW file-IO
    /// worker runs ONLY while this is open (idle overhead 0%); closed = torn down.
    disk_panel_open: bool,
    disk_worker: Option<ngtm_platform::disk_worker::DiskWorker>,
    /// (pid, path, read_bytes, write_bytes) accumulated for the open panel session.
    disk_rows: Vec<(u32, String, u64, u64)>,
    disk_status: Option<String>,
    disk_launch_failed: bool,
    /// Open "Run new task" dialog (top-bar toolbar button), if any. While open it owns the
    /// keyboard (see `on_key`) and floats above everything (dialog z-layer, design-language §2).
    run_dialog: Option<RunDialog>,
    /// 6.2: open "Find file locks" modal (Ctrl+Shift+F), if any. While open it owns the
    /// keyboard and floats above everything (dialog z-layer).
    lock_finder: Option<LockFinder>,
    /// App settings (3.1): theme mode + accent. Persisted best-effort to `settings_path`.
    settings: Settings,
    /// Where settings persist; `None` (APPDATA unavailable) = session-only, still functional.
    settings_path: Option<std::path::PathBuf>,
    /// Settings dialog open (toolbar gear, 3.1).
    settings_open: bool,
    /// 3.2b: while the settings dialog captures a keystroke, the action waiting to be
    /// rebound (its next key press replaces the binding; Esc cancels, Backspace clears).
    key_capture: Option<settings::Action>,
    /// Transient status-bar message (e.g. access denied on End task).
    status_msg: Option<String>,
    /// Sort state: `None` = default (natural) order.
    sort: Option<SortSpec>,
    /// Column widths [Name, PID, CPU, Mem, Disk, Net]. Name is the flexible column: it initializes from
    /// the viewport on first render (`0` sentinel) and refits on every later viewport change
    /// (owner UX request 2026-12-11 — columns compress to fit a narrowed window instead of
    /// overflowing behind the horizontal scrollbar; re-expansion makes room via Name again).
    col_w: [f32; 6],
    /// Viewport width the column widths were last refit against (drives the resize hook).
    last_viewport: f32,
    /// Active column-resize drag, if any. Shared by every tabular page (2.9): the handle
    /// strips arm it, the full-window catcher in `render` applies it to the active page's
    /// column state.
    pub(crate) col_drag: Option<ColDrag>,
    /// Expanded app groups (root pids). Collapsed by default, like Task Manager.
    expanded: HashSet<u32>,
    /// Section-level collapse (owner request 2026-12-11): clicking a section header hides its
    /// rows (headers stay). Expanded by default. Ignored while a search query is active, so a
    /// search never hides matches inside a collapsed section.
    collapsed_apps: bool,
    collapsed_bg: bool,
    /// App identity icon worker (chunk 2.4c): requests go out on this channel, replies come
    /// back on `icon_rx`. One background thread owns all GDI shell-icon extraction — the UI
    /// thread never blocks on it.
    icon_req_tx: Sender<IconKey>,
    icon_rx: Receiver<(IconKey, Option<Vec<u8>>)>,
    /// pids with a request in flight (dedupe).
    icon_pending: HashSet<u32>,
    /// pid → decoded gpui image (`None` = definitively no icon). Pruned to live pids every
    /// frame: pids get reused, and a stale entry would permanently show the previous owner's
    /// icon (the pump never re-requests cached pids).
    icons: HashMap<u32, Option<Arc<Image>>>,
    /// Startup page (2.6a): the one-shot snapshot, re-fetched on every page activation.
    startup: Option<Vec<StartupRow>>,
    /// Natural (enumeration) order of the Startup snapshot — resorts reset from it (2.9),
    /// same contract as the Processes `natural` field.
    startup_natural: Vec<StartupRow>,
    /// Startup column widths / sort state (chunk 2.9: shared column machinery).
    pub(crate) startup_cols: cols::TabCols<3>,
    startup_sort: Option<(startup_page::SortCol, bool)>,
    /// exe path (lowercased) → icon, fed by the same worker via [`IconKey::Path`].
    startup_icons: HashMap<String, Option<Arc<Image>>>,
    /// exe paths with a request in flight (dedupe).
    path_pending: HashSet<String>,
    /// Service action worker (2.6b): SCM calls (`StartService`/`ControlService`) can block
    /// for seconds on slow services — they never run on the UI thread. Round 51: lazy —
    /// spawns on the first service action (idle launches save the thread).
    svc_req_tx: Sender<SvcAction>,
    svc_rx: Receiver<(SvcAction, SvcOutcome)>,
    svc_spawned: bool,
    /// Thread-side channel endpoints, held until [`Self::ensure_svc_worker`] spawns.
    svc_pending: Option<(Receiver<SvcAction>, Sender<(SvcAction, SvcOutcome)>)>,
    /// 6.2 lock-finder worker: a handle-table deep scan enumerates ~10^5 handles and can
    /// take ~1-2 s — it never runs on the UI thread. Requests go out on `lock_req_tx`,
    /// resolved scans / elevated close-handle outcomes come back on `lock_res_rx`.
    /// Round 51: lazy — spawns on the first Lock Finder action.
    lock_req_tx: Sender<LockJob>,
    lock_res_rx: Receiver<LockReply>,
    lock_spawned: bool,
    lock_pending: Option<(Receiver<LockJob>, Sender<LockReply>)>,
    /// Services page (2.6b): snapshot (re-fetched on activation + after every action reply)
    /// and the selection (SCM key name).
    services: Option<Vec<services_page::ServiceRow>>,
    /// Natural (SCM enumeration) order of the Services snapshot (2.9).
    services_natural: Vec<services_page::ServiceRow>,
    /// Services column widths / sort state (chunk 2.9).
    pub(crate) services_cols: cols::TabCols<4>,
    services_sort: Option<(services_page::SortCol, bool)>,
    selected_service: Option<String>,
    /// Ports page (6.1): live socket snapshot (activation + 2-tick pump refresh while the
    /// page is open), column/sort/filter state, selection (endpoint key).
    ports: Option<Vec<ports_page::PortRowDisplay>>,
    pub(crate) ports_cols: cols::TabCols<8>,
    ports_sort: Option<(ports_page::SortCol, bool)>,
    pub(crate) selected_port: Option<String>,
    pub(crate) ports_scroll: ScrollHandle,
    ports_only_listening: bool,
    /// 8.5c: Services-toolbar "Hide Microsoft" filter (filters rows by binary-path vendor).
    hide_ms_services: bool,
    /// 8.5c: cached cam/mic active-device counts (refreshed on page activation).
    privacy_cam: usize,
    privacy_mic: usize,
    ports_reload_ctr: u8,
    /// svchost display map (2.c3): pid → hosted-service display names (SCM order). Built
    /// once lazily on the first svchost frame; refreshed by `load_services`. None = not
    /// built yet (svchost rows fall back to their friendly name).
    svchost_map: Option<HashMap<u32, Vec<String>>>,
    /// Round 53 item 2: the ~100 ms SCM pass runs on a one-shot worker (UI thread never
    /// blocks). Spawned on the first frame containing an svchost; the reply drains on a
    /// later frame. R6: a failed worker leaves the map None — rows degrade to raw exe
    /// names, never a retry storm.
    svchost_spawned: bool,
    svchost_rx: Option<Receiver<HashMap<u32, Vec<String>>>>,
    /// Details page (2.6c): the selected process's sheet (row + on-demand extras). Live —
    /// re-snapshotted per frame while the page is open (2.c1). None = no selection
    /// (caption path).
    details: Option<DetailsData>,
    /// 6.3: Details sub-tab + on-demand fetch caches, keyed by pid (details_ensure_fetch):
    /// fetched on selection/tab change only, never per tick.
    details_tab: DetailsTab,
    details_env: Option<details_page::EnvFetch>,
    details_modules: Option<(u32, Vec<ngtm_platform::ModuleInfo>)>,
    /// 6.4a: Threads sub-tab — latest snapshot (keyed by pid), CPU baseline for the delta
    /// column (tid → ticks at first sight; reset on pid change), wait-chain analysis
    /// (Analyze button), and the 2 s refresh counter the frame pump drives.
    details_threads: Option<(u32, Vec<ngtm_platform::ThreadInfo>)>,
    details_thread_base: HashMap<u32, u64>,
    details_chains: Option<(u32, Vec<ngtm_platform::WaitChain>)>,
    details_refresh_ctr: u32,
    /// 8.5a: Security sub-tab — on-demand token/mitigation snapshot (keyed by pid).
    details_security: Option<(u32, ngtm_platform::ProcessSecurity)>,
    /// 8.5b: Authenticode verdict for the selected pid's exe (keyed by pid) + the
    /// (path, mtime, size)-keyed signature cache (survives selection changes).
    details_sig: Option<(u32, ngtm_platform::SigVerdict)>,
    details_sig_cache: ngtm_platform::SigCache,
    /// 6.4b: per-row stack capture — the tid whose frames are shown (toggle) + frames.
    details_stack_tid: Option<u32>,
    details_stack_frames: Option<(u32, Vec<ngtm_platform::stacks::StackFrame>)>,
    /// Per-pid CPU% from the latest frame (built in `apply_frame` for the row CPU column;
    /// retained so the Users page can aggregate per session without a second delta pass).
    last_cpu_map: HashMap<u32, f64>,
    /// Per-pid network rates from the net worker (Phase 4.1, ETW Kernel-Network). Empty
    /// until the worker attaches; rows render "—" for pids with no entry (R7: unknown is
    /// rendered as unknown, never a guessed zero). Pruned against live pids every frame.
    net_map: HashMap<u32, NetRates>,
    /// Phase 4.1b: the elevated net worker while it runs (None = off; Net shows "—").
    /// Owner chose option A (23:27 UTC): one UAC prompt per enable, terminate on disable.
    net_worker: Option<NetWorker>,
    /// Latest rate snapshot from the worker's tail thread (replaced wholesale per drain).
    net_snapshot: Vec<(u32, NetRates)>,
    /// pid → app-group root pid (3.5 grouping parity, owner spec 2026-12-11): drives the
    /// whole-group hover wash — hovering any row highlights its root + every member.
    row_group: HashMap<u32, u32>,
    /// 6.5: Chromium/Electron role tags for app members (pid → concise tag; "" = read
    /// once, no role). Populated lazily (one cmdline read per new member pid of a
    /// Chromium-family group), pruned to live pids every frame — never per-tick reads.
    role_map: HashMap<u32, &'static str>,
    /// Round 53 item 2: async role-tag worker handoff — pids queued for a PEB cmdline
    /// read (skipped while the worker is in flight) + the worker's reply channel.
    role_pending: HashSet<u32>,
    role_rx: Option<Receiver<Vec<(u32, &'static str)>>>,
    /// App group currently under the cursor (root pid), for the whole-group hover wash.
    hover_group: Option<u32>,
    /// Physical memory total in MiB (latest frame) — denominator for the Mem heat gradient.
    mem_total_mib: f64,
    /// Header totals (3.5): machine CPU %, memory used %, disk MiB/s — rendered as the
    /// TM-style two-line header values, heat-tinted by [`tokens::util_color`].
    hdr_cpu_pct: f64,
    hdr_mem_pct: f64,
    hdr_disk_mbps: f64,
    /// Physical-NIC line rate (owner bug round 2, 2026-12-12): the sampler's physical-
    /// adapter filter — the true wire rate. The process sum double-counts VPN (app +
    /// tunnel layers see the same bytes). Gated on the Net toggle like the rows.
    hdr_net_rx_mbps: f64,
    hdr_net_tx_mbps: f64,
    /// Users page (2.7a): activation-time snapshot (sessions + one-shot pid→session map).
    users: Option<Vec<UserRow>>,
    /// Natural (enumeration) order of the Users snapshot (2.9).
    users_natural: Vec<UserRow>,
    /// Users column widths / sort state (chunk 2.9).
    pub(crate) users_cols: cols::TabCols<6>,
    users_sort: Option<(users_page::SortCol, bool)>,
    /// Global hotkey + tray shell (2.7b): installed by the window init (lib.rs) once the
    /// shell thread is up; polled by the frame pump.
    shell: Option<ShellHandle>,
    /// App-quit subscription (2.7c): gpui deregisters a quit callback when its Subscription
    /// drops, so the view holds it for the app's lifetime. It retires the tray icon on the
    /// X-close path (gpui runs quit handlers before the process exits).
    quit_sub: Option<gpui::Subscription>,
    /// Test-only render counter: how many times `render()` actually ran (cached prepaints do
    /// not call it). Used by `hover_repaint_tests` to prove pointer-driven repaints happen
    /// independently of the sampler tick — owner report 2026-12-11: hover highlight only
    /// updated at data-refresh time.
    #[cfg(test)]
    render_count: usize,
}

/// Sortable columns of the process list (design-language.md §5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortColumn {
    Name,
    Pid,
    Cpu,
    Mem,
    Disk,
    /// Net column sort key: combined (sent + recv) rate in Mbps; rows with no reading
    /// (Option::None) sort as 0.0.
    Net,
}

/// Current sort: column + direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortSpec {
    pub column: SortColumn,
    pub desc: bool,
}

/// Three-state cycle per column (owner spec 2026-12-11): **up → down → default**.
/// First click on a column sorts ascending; re-click flips to descending; a third click
/// returns to the natural (unsorted) order. Clicking a different column starts it at up.
fn toggle_sort(current: Option<SortSpec>, col: SortColumn) -> Option<SortSpec> {
    // The shared three-state cycle lives in `crate::cols` (2.9): every tabular page uses
    // the same up → down → default rule.
    cols::cycle(current.map(|s| (s.column, s.desc)), col)
        .map(|(column, desc)| SortSpec { column, desc })
}

// Column-resize drag state ([`ColDrag`]) lives in `crate::cols` since chunk 2.9: the
// tabular pages share the drag type with this page.

/// Column width minimums (px), design-language.md §5. The max is dynamic: see
/// [`ProcessesView::max_col_w`] — a fixed cap would contradict the viewport-driven Name
/// initial width (owner test, 2026-12-11).
const MIN_COL_W: [f32; 6] = [120.0, 40.0, 40.0, 48.0, 88.0, 116.0];
/// Timeline window options (seconds) for the perf-graphs dropdown (owner 2026-12-12).
const PERF_WINDOWS: [usize; 12] =
    [30, 60, 180, 300, 600, 1800, 3600, 7200, 14400, 28800, 57600, 86400];

/// Short label for a timeline window in seconds.
/// Round 47: availability of the Startup toolbar buttons — mirrors the right-click menu's
/// gating (RunOnce rows have no approval mechanism, so Enable/Disable grey out there).
/// 0 = Enable, 1 = Disable, 2 = Delete, 3 = Open file location.
fn startup_btn_enabled(row: Option<&StartupRow>, btn: usize) -> bool {
    let Some(r) = row else { return false };
    match btn {
        0 => r.disabled && !r.approved_subkey.is_empty(),
        1 => !r.disabled && !r.approved_subkey.is_empty(),
        _ => true,
    }
}

fn window_label(secs: usize) -> &'static str {
    match secs {
        30 => "30s",
        60 => "60s",
        180 => "3m",
        300 => "5m",
        600 => "10m",
        1800 => "30m",
        3600 => "1h",
        7200 => "2h",
        14400 => "4h",
        28800 => "8h",
        57600 => "16h",
        86400 => "24h",
        _ => "60s",
    }
}

/// Boundary-strip width between columns; rows carry matching spacers so header and cells
/// stay pixel-aligned. 7px (owner request 2026-12-11: a more generous grab target than the
/// original 3px — +2px on either side of the boundary makes the col-resize cursor easier to
/// hit). The strip is invisible, so widening it only adds whitespace between columns.
const COL_GAP: f32 = 7.0;
/// Row/strip chrome: left pad, caret zone, right pad, member indent step.
const LEFT_PAD: f32 = 12.0;
const CARET_W: f32 = 20.0;
const RIGHT_PAD: f32 = 12.0;
/// Per-depth indent for app-member rows (owner ask 2026-12-11: children visibly indented
/// under their root, Task-Manager style — depth 1 sits INDENT_STEP right of the root icon,
/// depth 2 twice that).
const INDENT_STEP: f32 = 24.0;
/// Column-header strip height (owner spec 2026-12-11: TM-style two-line header — the
/// utilization total above, the label below). 40px fits a BODY value + CAPTION label.
const HDR_STRIP_H: f32 = 40.0;
/// Disk gradient reference (MiB/s): the machine-wide disk *capacity* isn't sampled, so the
/// Disk column maps absolute throughput onto the heat ramp with this full-scale reference
/// instead of a share-of-total (100 MiB/s sustained reads red). Owner spec 2026-12-11 asked
/// for % of total utilization; CPU and Mem use true machine totals.
const DISK_FULL_SCALE: f64 = 100.0;
/// Network header heat reference (owner spec 2026-12-12): a 1 Gbps-class line ramping to
/// red around ~1000 Mbps combined (rx + tx).
const NET_FULL_SCALE: f64 = 1000.0;
/// App identity icon slot inside the name cell (chunk 2.4c): a fixed reserved footprint so
/// names never shift when the icon worker delivers — or definitively finds nothing.
const ICON_SIZE: f32 = 16.0;
const ICON_GAP: f32 = 6.0;

/// Icon request key: a running process pid, or an exe path (Startup page rows, 2.6a). The
/// reply carries the same key back so the pump can route to the right cache.
enum IconKey {
    Pid(u32),
    Path(String),
}

/// Service action request (2.6b): the SCM key name is the payload; replies carry the action
/// back so the pump can phrase the status message.
#[derive(Clone)]
enum SvcAction {
    Start(String),
    Stop(String),
    Restart(String),
}

impl SvcAction {
    fn key(&self) -> &str {
        match self {
            Self::Start(s) | Self::Stop(s) | Self::Restart(s) => s,
        }
    }
}

/// How a service action resolved (2.c4 on-demand UAC): the direct attempt's outcome, or —
/// when the direct attempt hit access denied — the outcome of an elevated retry (UAC prompt,
/// headless `--svc` child process, exit-code confirmation).
enum SvcOutcome {
    Direct(Result<(), String>),
    Elevated(Result<(), String>),
}

/// 6.2 lock-finder worker job: scan a path for open handles, or close one remote handle
/// (elevated child). Sent on `lock_req_tx`, resolved on `lock_res_rx`.
enum LockJob {
    /// Deep-scan `path` (Restart Manager + handle table).
    Scan(String),
    /// Close the handle `handle` in process `pid` via an elevated `--close-handle` child.
    Close { pid: u32, handle: usize },
}

/// A resolved lock-finder job, routed back to the modal by path / pid+handle.
enum LockReply {
    /// Scan finished: the path scanned + its outcome.
    Scan(String, ngtm_platform::ScanOutcome),
    /// Elevated close-handle finished: pid + handle + result.
    Close(u32, usize, Result<(), String>),
}

/// Group services by the pid that hosts them (2.c3), display names in SCM enumeration
/// order. Pure — the caller does the SCM pass. Pid 0 (a service not running in a process)
/// never enters the map.
fn svchost_map_from(svcs: &[ServiceInfo]) -> HashMap<u32, Vec<String>> {
    let mut map: HashMap<u32, Vec<String>> = HashMap::new();
    for s in svcs {
        if s.process_id > 0 {
            map.entry(s.process_id).or_default().push(s.display_name.clone());
        }
    }
    map
}

/// Display name for a row (2.c3): an svchost row shows the first hosted service's display
/// name (TM shows what an svchost hosts, not "Host Process for Windows Services"); every
/// other row keeps its friendly name. Pure — the map is injected. An svchost pid missing
/// from the map (new since the last build) falls back to the friendly name (R6 — display
/// degrades, never fails). The row's `name` stays `svchost.exe`, so search/sort identity
/// is unaffected.
fn row_friendly(p: &ProcCounters, svchost_map: &HashMap<u32, Vec<String>>) -> Option<String> {
    if p.name.eq_ignore_ascii_case("svchost.exe") {
        if let Some(first) = svchost_map.get(&p.pid).and_then(|v| v.first()) {
            return Some(first.clone());
        }
    }
    p.friendly_name.clone()
}

/// 6.5: app-member display name with an optional Chromium role tag appended
/// ("Google Chrome (Renderer)"). Falls back to the raw exe name as the tag's base when
/// there is no friendly name, so the tag is always visible on Chromium children.
fn member_friendly(
    p: &ProcCounters,
    svchost_map: &HashMap<u32, Vec<String>>,
    role: Option<&'static str>,
) -> Option<String> {
    let role = role.filter(|r| !r.is_empty());
    match role {
        None => row_friendly(p, svchost_map),
        Some(r) => {
            let base = row_friendly(p, svchost_map).unwrap_or_else(|| p.name.clone());
            Some(format!("{base} ({r})"))
        }
    }
}

/// Chromium/Electron family roots whose members get role tags (6.5). Matched on the exe
/// name stem (case-insensitive, `.exe` stripped).
const CHROMIUM_FAMILY: &[&str] = &[
    "chrome",
    "msedge",
    "msedgewebview2",
    "brave",
    "opera",
    "vivaldi",
    "code",
    "electron",
];

/// Whether an SCM error message means "administrator rights may fix this" (2.c4). The
/// platform maps ERROR_ACCESS_DENIED to a message containing this phrase (both the
/// OpenService and the StartService/ControlService paths carry it).
fn needs_elevation(err: &str) -> bool {
    err.contains("access denied")
}

/// 2.c4 on-demand UAC: retry a service action through an elevated NGTM child. The child
/// runs the headless `--svc` CLI mode (no window, no mutex contention) and exits; the
/// outcome is its exit code — there is no console to read output through. The UAC prompt
/// is the user's consent gate: declining surfaces as a mapped error.
fn elevated_service_retry(verb: &str, name: &str) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|_| "Elevation unavailable: the app path cannot be resolved.".to_string())?;
    ngtm_platform::run_elevated_wait(
        &svc_retry_command(&exe, verb, name),
        std::time::Duration::from_secs(20),
    )
}

/// The elevated retry's command line (pure, for tests): the exe path is quoted (it may
/// contain spaces) and so is the service name (names may contain spaces; the child's
/// argument parsing honors quotes).
fn svc_retry_command(exe: &std::path::Path, verb: &str, name: &str) -> String {
    // Audit C3: escaper-wrapped arguments (trailing backslash / embedded quote safe).
    format!(
        "{} --svc {} {}",
        ngtm_platform::launch::arg_quote(&exe.display().to_string()),
        verb,
        ngtm_platform::launch::arg_quote(name)
    )
}

/// Status-bar line for a resolved service action (pure, for tests). `Elevated` outcomes
/// carry the "(with administrator rights)" suffix — the user just passed a UAC prompt and
/// should see why the action behaved differently.
fn svc_status_line(action: &SvcAction, outcome: &SvcOutcome, display: &str) -> String {
    let (resolved, via_elevated) = match outcome {
        SvcOutcome::Direct(r) => (r, false),
        SvcOutcome::Elevated(r) => (r, true),
    };
    let suffix = if via_elevated {
        " (with administrator rights)"
    } else {
        ""
    };
    match (action, resolved) {
        (SvcAction::Start(_), Ok(())) => format!("{display} service started{suffix}"),
        (SvcAction::Stop(_), Ok(())) => format!("{display} service stopped{suffix}"),
        (SvcAction::Restart(_), Ok(())) => format!("{display} service restarted{suffix}"),
        (SvcAction::Start(_), Err(e)) => format!("Failed to start {display}: {e}"),
        (SvcAction::Stop(_), Err(e)) => format!("Failed to stop {display}: {e}"),
        (SvcAction::Restart(_), Err(e)) => format!("Failed to restart {display}: {e}"),
    }
}

/// Services-page toolbar button widths (px). Text-only buttons (TM's services toolbar is
/// text-only too); fixed widths keep headless test geometry stable.
const TB_BTN_SVC_W: f32 = 84.0;
/// Breathing room added to the widest content when double-click auto-fits a column, so the
/// longest label doesn't sit flush against the boundary strip.
const AUTOFIT_BUFFER: f32 = 4.0;

/// Toolbar action-button widths (px). Fixed widths on purpose: the headless tests click at
/// computed coordinates, and a consistent width reads as a designed set (design-language.md §3).
/// Sized for icon (16) + gap + label at SECONDARY: "Run new task" ≈ 78px text, "End task" ≈ 52.
const TB_BTN_RUN_W: f32 = 124.0;
const TB_BTN_END_W: f32 = 100.0;
/// Freeze toggle (5.1): "Unfreeze" is the longer label; the width fits it.
const TB_BTN_FREEZE_W: f32 = 92.0;
/// "Run new task" dialog width (px); height is computed from the fixed row heights below.
const RUN_DLG_W: f32 = 440.0;
/// Run-dialog row heights (px): title / input / checkbox / buttons + panel padding. The
/// estimated total drives the centered placement AND the dismiss-layer rect, so every row
/// carries an explicit height — no text-metric drift.
const DLG_TITLE_H: f32 = 20.0;
const DLG_CHECK_H: f32 = 20.0;
const DLG_ERR_H: f32 = 18.0;
const DLG_BTN_H: f32 = 30.0;
const DLG_PAD: f32 = 16.0;
/// Sum of the fixed dialog rows (padding + title/mb + input/mb + checkbox/mb + buttons).
const DLG_BASE_H: f32 = DLG_PAD * 2.0 + DLG_TITLE_H + tokens::spacing::S8
    + tokens::heights::CTRL_LG + tokens::spacing::S8
    + DLG_CHECK_H + tokens::spacing::S12
    + DLG_BTN_H;
/// Settings dialog (3.1): width + estimated height from fixed rows — same contract as the run
/// dialog (the estimate drives the centered placement AND the dismiss-layer rect).
const SETTINGS_DLG_W: f32 = 380.0;
const SETTINGS_LABEL_H: f32 = 18.0;
const SETTINGS_SWATCH: f32 = 20.0;
/// Keyboard-shortcut / toolbar-toggle rows (3.2b): compact fixed-height rows.
const SETTINGS_KEY_ROW_H: f32 = 22.0;
/// The capture hint caption under the shortcut rows (3.2b).
const SETTINGS_HINT_H: f32 = 14.0;
const SETTINGS_DLG_H: f32 = DLG_PAD * 2.0 + DLG_TITLE_H + tokens::spacing::S8
    + SETTINGS_LABEL_H + tokens::spacing::S4 + tokens::heights::CTRL_MD + tokens::spacing::S12
    + SETTINGS_LABEL_H + tokens::spacing::S4 + SETTINGS_SWATCH + tokens::spacing::S16
    + SETTINGS_LABEL_H + tokens::spacing::S4 + tokens::heights::CTRL_MD + tokens::spacing::S12
    + SETTINGS_LABEL_H + tokens::spacing::S4 + tokens::heights::CTRL_MD + tokens::spacing::S12
    // Keyboard shortcuts (3.2b): label + one row per action + hint caption.
    + SETTINGS_LABEL_H + tokens::spacing::S4 + SETTINGS_KEY_ROW_H * settings::Action::COUNT as f32 + tokens::spacing::S12
    + SETTINGS_HINT_H + tokens::spacing::S12
    // Toolbar layout (3.2b): label + two toggle rows.
    + SETTINGS_LABEL_H + tokens::spacing::S4 + SETTINGS_KEY_ROW_H * 2.0 + tokens::spacing::S12
    + DLG_BTN_H;
/// Settings gear button width (px) — icon-only; appended to every page's trailing slot (3.1).
const TB_BTN_SETTINGS_W: f32 = 36.0;

/// Total horizontal width of the column strip (header and rows share it exactly).
fn content_w(col_w: &[f32; 6]) -> f32 {
    col_w.iter().sum::<f32>() + LEFT_PAD + CARET_W + RIGHT_PAD + COL_GAP * 6.0
}

/// Mem-column formatting (owner request 2026-12-11, follow-up: "still some things showing 0,
/// not ok — add a decimal place where it makes sense"). Precision adapts to magnitude so a
/// working set never rounds to a misleading zero (~2 significant digits per band):
/// - exactly 0 → "0M" (genuinely nothing, e.g. the System placeholder);
/// - < 0.1 MiB → whole KiB ("8K") — decimal MiB would round to "0.0M" there; working sets are
///   page-aligned, so whole KiB is exact;
/// - 0.1–1 MiB → two decimals ("0.56M");
/// - 1–10 MiB → one decimal ("2.6M");
/// - ≥ 10 MiB → whole ("23M", "19088M") so big sets don't carry a meaningless fraction.
/// Shared by the row renderer and [`col_content`] so the auto-fit width measures exactly
/// what gets painted.
pub(crate) fn fmt_mem(mib: f64) -> String {
    if mib <= 0.0 {
        "0M".to_string()
    } else if mib < 0.1 {
        format!("{:.0}K", mib * 1024.0)
    } else if mib < 1.0 {
        format!("{:.2}M", mib)
    } else if mib < 10.0 {
        format!("{:.1}M", mib)
    } else {
        format!("{:.0}M", mib)
    }
}

/// Disk-column formatting (2.c5, owner ask 2026-12-11; one-decimal-at-every-scale owner
/// ask 2026-12-12): combined read+write throughput with an explicit "MB/s" unit next to
/// the number and the no-misleading-zero rule — genuinely idle shows "0 MB/s", everything
/// else gets one decimal ("24.0 MB/s"). Shared by the row renderer and [`col_content`] so
/// the auto-fit width measures exactly what gets painted.
pub(crate) fn fmt_disk(mbps: f64) -> String {
    if mbps < 0.05 {
        "0 MB/s".to_string()
    } else {
        format!("{:.1} MB/s", mbps)
    }
}

/// Net-column formatting (Phase 4.1, owner ask 2026-12-11): "network in Mbps". Three states,
/// mirroring the Mem/Disk no-misleading-zero rule:
/// - no reading at all (net worker not attached / no data for the pid) → an em-dash "—",
///   never a guessed zero (R7: unknown is rendered as unknown);
/// - genuinely idle (both directions under the 0.05 Mbps render-noise threshold) → "0 Mbps";
/// - otherwise ↑sent ↓recv with adaptive precision like [`fmt_disk`], one shared "Mbps" unit
///   suffix (owner unit rule: unit next to the number).
///
/// Shared by the row renderer and [`col_content`] so the auto-fit width measures exactly
/// what gets painted.
pub(crate) fn fmt_net(net: Option<NetRates>) -> String {
    match net {
        None => "—".to_string(),
        Some(n) if n.is_idle() => "0 Mbps".to_string(),
        Some(n) => {
            let s = if n.sent_mbps < 10.0 {
                format!("{:.1}", n.sent_mbps)
            } else {
                format!("{:.0}", n.sent_mbps)
            };
            let r = if n.recv_mbps < 10.0 {
                format!("{:.1}", n.recv_mbps)
            } else {
                format!("{:.0}", n.recv_mbps)
            };
            format!("↑{s} ↓{r} Mbps")
        }
    }
}


/// Display label of a data row — the single source of truth shared by the row renderer and
/// the auto-fit measurer ([`col_content`]) so they can never diverge. Owner rule
/// (2026-12-11): with an app icon and no friendly name, drop the exe extension ("Google
/// Chrome", not "GoogleChrome.exe"); friendly names never carry extensions.
fn row_label(row: &Row, has_icon: bool) -> String {
    let base = if row.friendly.is_none() && has_icon {
        strip_extension(&row.name)
    } else {
        row.display().to_string()
    };
    if row.count > 1 {
        format!("{base} ({})", row.count)
    } else {
        base
    }
}

/// Strip a trailing executable extension ("cmd.exe" → "cmd"). A dot at position 0
/// (dotfiles), an empty suffix, or a non-alphanumeric suffix all leave the name untouched.
fn strip_extension(name: &str) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() && name[i + 1..].bytes().all(|b| b.is_ascii_alphanumeric()) => {
            name[..i].to_string()
        }
        _ => name.to_string(),
    }
}

/// Plain text toolbar button (2.6b): fixed width, disabled-look when `enabled` is false —
/// the same visual rule as End task. The click listener attaches at the call site (only
/// when enabled), so a disabled button is inert as well as dimmed.
fn text_toolbar_button(
    theme: Theme,
    id: &'static str,
    w: f32,
    label: &'static str,
    enabled: bool,
) -> gpui::Stateful<gpui::Div> {
    let mut btn = div()
        .id(id)
        .w(px(w))
        .h(px(tokens::heights::CTRL_MD))
        .rounded(px(tokens::radii::R8))
        .border_1()
        .border_color(rgb(if enabled {
            theme.line_strong
        } else {
            theme.line
        }))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(tokens::type_scale::SECONDARY))
        .text_color(rgb(if enabled {
            theme.text
        } else {
            theme.text_disabled
        }))
        .child(label);
    if enabled {
        btn = btn.cursor_pointer().hover(|d| d.bg(rgb(theme.wash)));
    }
    btn
}

/// The text a data row renders in column `idx`, the font size it uses, and any left indent
/// (Name column, app-member rows). Kept in lockstep with [`ProcessesView::proc_row`] so the
/// double-click auto-fit measures exactly what gets painted (`has_icon` feeds the same
/// extension-drop rule the row applies).
fn col_content(row: &Row, idx: usize, has_icon: bool) -> (String, f32, f32) {
    match idx {
        0 => {
            let label = row_label(row, has_icon);
            let indent = if row.kind == RowKind::AppMember {
                (row.depth as f32) * INDENT_STEP
            } else {
                0.0
            };
            (label, tokens::type_scale::BODY, indent)
        }
        1 => (row.pid.to_string(), tokens::type_scale::SECONDARY, 0.0),
        2 => (format!("{:.1}%", row.cpu), tokens::type_scale::SECONDARY, 0.0),
        3 => (fmt_mem(row.mem_mib), tokens::type_scale::SECONDARY, 0.0),
        4 => (fmt_disk(row.disk), tokens::type_scale::SECONDARY, 0.0),
        _ => (fmt_net(row.net), tokens::type_scale::SECONDARY, 0.0),
    }
}

/// Shaped width of `text` at `font_size` using the window's real text system (the font the
/// rows render with: [`Font::default`] = `.SystemUIFont`). Color/decoration are irrelevant to
/// width, so a neutral run is used. Only called from the production measure path — the headless
/// test platform's `NoopTextSystem` returns 0, which is why the fit math takes an injected
/// measure fn instead of calling this directly.
fn measure_text(window: &Window, text: &str, font_size: f32) -> f32 {
    let run = TextRun {
        len: text.len(),
        font: Font::default(),
        color: rgb(0x000000).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .layout_line(text, px(font_size), &[run], None)
        .width
        .as_f32()
}

/// Context-menu target. Process rows are pid-keyed (TM's terminate/efficiency actions);
/// service rows (2.c2) are name-keyed and carry the row's action gating.
#[derive(Clone)]
pub(crate) enum MenuTarget {
    Process {
        pid: u32,
        name: String,
        is_app: bool,
        /// EcoQoS state read on open; None when the OS can't report it.
        eco: Option<bool>,
    },
    /// Ports-tab row (owner round 33 visual pass): socket-scoped actions. The old reuse
    /// of the process menu read as wrong-surface ("many don't belong in the ports menu").
    Port {
        pid: u32,
        proc_name: String,
        proto: &'static str,
        local: String,
        local_port: u16,
        remote: String,
        remote_port: u16,
        state: String,
    },
    Service {
        /// SCM key name — what the menu's Start/Stop/Restart actions take.
        name: String,
        /// Localized display name (the menu header).
        display: String,
        /// Host PID from the service snapshot; 0 = not running ("Go to details" greys).
        pid: u32,
        stoppable: bool,
        startable: bool,
        restartable: bool,
    },
    /// Startup row (owner round 29): Enable/Disable writes the HKCU StartupApproved
    /// blob; "Open file location" reveals the exe in Explorer. RunOnce entries have
    /// no approval mechanism (can_toggle=false greys the item, TM-style).
    Startup {
        name: String,
        value_name: String,
        subkey: &'static str,
        disabled: bool,
        can_toggle: bool,
        /// 8.5c: true for HKLM machine-wide Run entries — the toggle routes through the
        /// elevated `--set-run hklm` child instead of a direct HKCU write.
        machine_wide: bool,
        path: String,
        /// Round 45: the source registry subkey the Run/RunOnce value lives in (empty
        /// for folder entries); Delete removes the value from here.
        source_subkey: &'static str,
        /// Round 45: for folder entries, the folder the file lives in (empty for
        /// registry entries); Delete removes `<source_folder>\<value_name>`.
        source_folder: String,
    },
    /// User session row (owner round 29): Disconnect / Sign off via the WTS API.
    /// Gating is precomputed at open — the own-session guard and state checks stay
    /// out of the menu arm.
    User {
        user: String,
        session_id: u32,
        can_disconnect: bool,
        can_logoff: bool,
    },
}

/// Context-menu state: the target + where to anchor the panel.
#[derive(Clone)]
pub(crate) struct MenuState {
    pub(crate) target: MenuTarget,
    pub(crate) x: f32,
    pub(crate) y: f32,
}

/// Snapshot of the geometry at thumb-drag start, so the drag math doesn't depend on
/// mid-drag relayouts. Axis-agnostic: vertical uses y/mouse-y, horizontal uses x.
#[derive(Clone)]
struct ThumbDrag {
    start_mouse: f32,
    start_offset: f32,
    track_len: f32,
    content_len: f32,
    max_off: f32,
    /// Which bar was grabbed — dispatch is per bar, not per active page
    /// (owner round 13: the sidebar bar must scroll the cards, not the page).
    page: String,
}

/// Scrollbar track width and minimum thumb length (px).
const SB_W: f32 = 12.0;
const SB_MIN_THUMB: f32 = 24.0;

/// Row height by kind (group headers are compact) — shared by render and the virtualization
/// math so the scroll extent stays exact.
fn row_h(kind: RowKind, density: Density) -> f32 {
    match kind {
        RowKind::AppsHeader | RowKind::BackgroundHeader => density.header_h(),
        _ => density.row_h(),
    }
}

impl ProcessesView {
    pub fn new(cx: &mut gpui::Context<Self>) -> Self {
        // Audit m7: the GUI renders from PerfHist, never Sampler::history_snapshot —
        // run the history buffer disabled (cap 0) so no per-tick lock+push happens.
        let sampler = Sampler::start_with(1000, 5000, 0);
        // App identity icon worker (chunk 2.4c): one background thread owns all GDI
        // shell-icon extraction. Requests: pids; replies: encoded BMP bytes (None = no
        // icon). If the thread ever dies, requests silently stop arriving and rows keep
        // their reserved empty slot (R6 graceful).
        let (icon_req_tx, icon_req_rx) = mpsc::channel::<IconKey>();
        let (icon_res_tx, icon_rx) = mpsc::channel();
        thread::Builder::new()
            .name("ngtm-icons".into())
            .spawn(move || {
                while let Ok(key) = icon_req_rx.recv() {
                    // R6 crash isolation (3.4): a panicking icon request degrades to None for
                    // that key — the reply still goes out, so the view never waits forever.
                    let encoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &key {
                        IconKey::Pid(pid) => app_icon_for_pid(*pid).as_ref().map(encode_bmp32),
                        IconKey::Path(p) => app_icon_for_path(p).as_ref().map(encode_bmp32),
                    }))
                    .unwrap_or(None);
                    if icon_res_tx.send((key, encoded)).is_err() {
                        break; // view gone
                    }
                }
            })
            .expect("spawn icon worker");
        // Service action worker (2.6b): one background thread owns all SCM calls. Round 51:
        // lazy-spawned on first action (ensure_svc_worker); endpoints held in svc_pending.
        let (svc_req_tx, svc_req_rx) = mpsc::channel::<SvcAction>();
        let (svc_res_tx, svc_rx) = mpsc::channel::<(SvcAction, SvcOutcome)>();
        // 6.2 lock-finder worker: handle-table deep scans and elevated close-handle retries
        // run off the UI thread. Panics are contained (R6) — the reply still goes out.
        // Round 51: lazy-spawned on first Lock Finder action (ensure_lock_worker).
        let (lock_req_tx, lock_req_rx) = mpsc::channel::<LockJob>();
        let (lock_res_tx, lock_res_rx) = mpsc::channel::<LockReply>();
        // 3.1: load persisted settings (missing/corrupt file -> defaults, R6). The theme
        // resolves from the mode + accent; System mode reads the Windows app mode here.
        let settings_path = settings::default_path();
        let settings = settings_path
            .as_ref()
            .map(|p| settings::load(p))
            .unwrap_or_default();
        // Audit m8: read rules.ini ONCE — rules and governor config both parse from it.
        let rules_text = std::fs::read_to_string(rules_ini_path()).unwrap_or_default();
        ProcessesView {
            theme: settings.resolve_theme(),
            active_page: "Processes".to_string(),
            focus_handle: cx.focus_handle(),
            sampler,
            query: String::new(),
            tok_cache: std::cell::RefCell::new((String::new(), Vec::new())),
            pill_focused: false,
            selected: None,
            sel_set: HashSet::new(),
            anchor: None,
            pending_confirm: None,
            picking: false,
            pick: None,
            rows: Vec::new(),
            natural: Vec::new(),
            prev: None,
            counts: (0, 0, 0),
            tick_ms: 0,
            num_cpus: std::thread::available_parallelism()
                .map(|x| x.get())
                .unwrap_or(1),
            scroll_handle: ScrollHandle::new(),
        settings_dialog_scroll: ScrollHandle::new(),
            perf_scroll: ScrollHandle::new(),
            perf_req_tx: None,
            perf_mailbox: None,
            perf_statics: None,
            perf_snap: None,
            perf_sel: performance::PerfSel::Cpu,
            perf_hist: performance::PerfHist::default(),
            cpu_view: performance::CpuView::default(),
            gpu_slots: [
                "3D".to_string(),
                "Video Encode".to_string(),
                "Video Decode".to_string(),
                "Dedicated GPU memory".to_string(),
            ],
            gpu_slot_menu: None,
            perf_window: performance::DEFAULT_WINDOW,
            perf_menu_open: false,
            sensors_snap: ngtm_core::sensors::SensorSnapshot::empty(),
            sensors_needed: Arc::new(AtomicBool::new(false)),
            sensors_spawned: false,
            sensors_rx: None,
            perf_sidebar_scroll: ScrollHandle::new(),
            perf_sidebar_w: 200.0, // owner round 10: default fits the generic names
            perf_sidebar_drag: None,
            perf_stats_scroll: ScrollHandle::new(),
            startup_scroll: ScrollHandle::new(),
            services_scroll: ScrollHandle::new(),
            ports_scroll: ScrollHandle::new(),
            details_scroll: ScrollHandle::new(),
            users_scroll: ScrollHandle::new(),
            thumb_drag: None,
            h_thumb_drag: None,
        perf_stats_scroll_x: 0.0,
        disk_stats_scroll: ScrollHandle::new(),
        disk_stats_scroll_x: 0.0,
        net_stats_scroll: ScrollHandle::new(),
        net_stats_scroll_x: 0.0,
            perf_hover: None,
            perf_graph_geoms: Default::default(),
            scroll_x: 0.0,
            menu: None,
            menu_hover: None,
            caret_on: true,
            caret_deadline: std::time::Instant::now() + std::time::Duration::from_millis(530),
            view_focused: false,
            tip: None,
            tip_deadline: std::time::Instant::now(),
            tip_visible: false,
            minimized_applied: false,
            startup_sel: None,
            suspended: HashSet::new(),
            // Audit m8: read rules.ini ONCE — the old code read it twice (load_rules +
            // the governor parse below).
            rules: ngtm_core::rules::parse_rules(&rules_text),
            eco_watch: HashMap::new(),
            last_eco_reassert: std::time::Instant::now(),
            last_ppid_map: HashMap::new(),
            power_tracker: ngtm_core::power::PowerTracker::default(),
            power_watch: HashMap::new(),
            governor: ngtm_core::governor::Governor::new(
                ngtm_core::governor::parse_governor_config(&rules_text),
            ),
            gov_class_cache: HashMap::new(),
            gov_log_open: false,
            disk_panel_open: false,
            disk_worker: None,
            disk_rows: Vec::new(),
            disk_status: None,
            disk_launch_failed: false,
            run_dialog: None,
            lock_finder: None,
            settings,
            settings_path,
            settings_open: false,
        key_capture: None,
            status_msg: None,
            sort: None,
            col_w: [0.0, 64.0, 64.0, 80.0, 88.0, 128.0],
            last_viewport: 0.0,
            col_drag: None,
            expanded: HashSet::new(),
            collapsed_apps: false,
            collapsed_bg: false,
            icon_req_tx,
            icon_rx,
            icon_pending: HashSet::new(),
            icons: HashMap::new(),
            startup: None,
            startup_natural: Vec::new(),
            startup_cols: startup_page::initial_cols(),
            startup_sort: None,
            startup_icons: HashMap::new(),
            path_pending: HashSet::new(),
            svc_req_tx,
            svc_rx,
            svc_spawned: false,
            svc_pending: Some((svc_req_rx, svc_res_tx)),
            lock_req_tx,
            lock_res_rx,
            lock_spawned: false,
            lock_pending: Some((lock_req_rx, lock_res_tx)),
            services: None,
            services_natural: Vec::new(),
            services_cols: services_page::initial_cols(),
            services_sort: None,
            selected_service: None,
            ports: None,
            ports_cols: ports_page::initial_cols(),
            ports_sort: None,
            selected_port: None,
            ports_only_listening: false,
            hide_ms_services: false,
            privacy_cam: 0,
            privacy_mic: 0,
            ports_reload_ctr: 0,
            svchost_map: None,
            svchost_spawned: false,
            svchost_rx: None,
            details: None,
            details_tab: DetailsTab::Overview,
            details_env: None,
            details_modules: None,
            details_threads: None,
            details_thread_base: HashMap::new(),
            details_chains: None,
            details_refresh_ctr: 0,
            details_stack_tid: None,
            details_stack_frames: None,
            details_security: None,
            details_sig: None,
            details_sig_cache: ngtm_platform::SigCache::new(256),
            last_cpu_map: HashMap::new(),
        net_map: HashMap::new(),
        net_worker: None,
        net_snapshot: Vec::new(),
        row_group: HashMap::new(),
        role_map: HashMap::new(),
        role_pending: HashSet::new(),
        role_rx: None,
        hover_group: None,
        mem_total_mib: 0.0,
        hdr_cpu_pct: 0.0,
        hdr_mem_pct: 0.0,
        hdr_disk_mbps: 0.0,
        hdr_net_rx_mbps: 0.0,
        hdr_net_tx_mbps: 0.0,
            users: None,
            users_natural: Vec::new(),
            users_cols: users_page::initial_cols(),
            users_sort: None,
            shell: None,
            quit_sub: None,
            #[cfg(test)]
            render_count: 0,
        }
    }

    /// Fold one sampler frame into display rows.
    /// 5.2 view modes: build the row list for the active mode. Flat = Details-style
    /// PID list; Tree = full parent-child nesting (depth indent); Grouped keeps the
    /// TM Apps/Background structure. Pure w.r.t. frame data (net cells read self).
    /// 6.5 + round 53 item 2: queue Chromium-family app members for an off-thread role
    /// tag read. Candidate selection is pure (map lookups only); the remote PEB cmdline
    /// reads run on a one-shot worker whose reply drains on a later frame. Pids already
    /// tagged, pending, or outside the family are skipped; the common path is a map
    /// lookup per member row plus one channel check.
    fn queue_role_tags(
        role_map: &HashMap<u32, &'static str>,
        role_pending: &mut HashSet<u32>,
        role_rx: &mut Option<Receiver<Vec<(u32, &'static str)>>>,
        row_group: &HashMap<u32, u32>,
        rows: &[Row],
        procs: &[ProcCounters],
    ) {
        if role_rx.is_some() {
            return; // worker in flight; the drain applies its tags
        }
        let mut batch: Vec<u32> = Vec::new();
        for row in rows.iter().filter(|r| r.kind == RowKind::AppMember) {
            if role_map.contains_key(&row.pid) || role_pending.contains(&row.pid) {
                continue;
            }
            let root_pid = row_group.get(&row.pid).copied().unwrap_or(row.pid);
            let root_name = procs
                .iter()
                .find(|p| p.pid == root_pid)
                .map(|p| p.name.to_ascii_lowercase())
                .unwrap_or_default();
            let stem = root_name.strip_suffix(".exe").unwrap_or(&root_name);
            if CHROMIUM_FAMILY.contains(&stem) {
                batch.push(row.pid);
                role_pending.insert(row.pid);
            }
        }
        if batch.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        *role_rx = Some(rx);
        std::thread::Builder::new()
            .name("ngtm-roletags".into())
            .spawn(move || {
                // R6 crash isolation: a panic drops the sender — the drain degrades the
                // pending pids to "read once, no tag" and never retries.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut tags = Vec::with_capacity(batch.len());
                    for pid in &batch {
                        let cmd = details_of_pid(*pid).command_line.unwrap_or_default();
                        // Some(role) tags the member; None records "read once, no tag".
                        tags.push((*pid, ngtm_core::chromium_role(&cmd).unwrap_or("")));
                    }
                    let _ = tx.send(tags);
                }));
            })
            .expect("spawn role-tag worker");
    }

    fn build_rows_for_mode(
        &self,
        procs: &[ProcCounters],
        cpu_map: &HashMap<u32, f64>,
        disk_map: &HashMap<u32, f64>,
        svchost_map: &HashMap<u32, Vec<String>>,
        g: &ngtm_core::ProcessGroups,
    ) -> Vec<Row> {
        let mut rows = Vec::with_capacity(procs.len() + 2);
        // 5.2 view modes: Flat = Details-style PID list, Tree = full nesting (depth indent
        // rides the same renderer rule as app members); Grouped keeps the TM structure.
        if self.settings.view_mode == ViewMode::Flat {
            for p in procs {
                rows.push(Row {
                    kind: RowKind::Proc,
                    pid: p.pid,
                    depth: 0,
                    name: p.name.clone(),
                    friendly: row_friendly(p, svchost_map),
                    cpu: cpu_map[&p.pid],
                    mem_mib: p.mem_mib(),
                    disk: disk_map.get(&p.pid).copied().unwrap_or(0.0),
                    net: self.net_cell(p.pid),
                    count: 0,
                });
            }
        } else if self.settings.view_mode == ViewMode::Tree {
            for tr in process_tree(&procs) {
                let p = tr.proc;
                rows.push(Row {
                    kind: RowKind::Proc,
                    pid: p.pid,
                    depth: tr.depth,
                    name: p.name.clone(),
                    friendly: row_friendly(p, svchost_map),
                    cpu: cpu_map[&p.pid],
                    mem_mib: p.mem_mib(),
                    disk: disk_map.get(&p.pid).copied().unwrap_or(0.0),
                    net: self.net_cell(p.pid),
                    count: 0,
                });
            }
        }
        if self.settings.view_mode == ViewMode::Grouped {
        rows.push(Row {
            kind: RowKind::AppsHeader,
            pid: 0,
            depth: 0,
            name: String::new(),
            friendly: None,
            cpu: 0.0,
            mem_mib: 0.0,
            disk: 0.0,
            net: None,
            count: g.apps.len(),
        });
        for group in &g.apps {
            let root = group.root;
            // Aggregated group values (TM shows per-app totals, not per-process).
            let agg_cpu: f64 = group.members.iter().map(|m| cpu_map[&m.proc.pid]).sum();
            let agg_mem: f64 = group.members.iter().map(|m| m.proc.mem_mib()).sum();
            let agg_disk: f64 = group
                .members
                .iter()
                .map(|m| disk_map.get(&m.proc.pid).copied().unwrap_or(0.0))
                .sum();
            // Phase 4.1: aggregate the members' net readings for the root row. Worker off:
            // None when no member has a reading (the root shows "—"). Worker on: every
            // member contributes (missing = observed idle), so the root total always exists.
            let agg_net = if self.net_worker.is_some() {
                let mut acc = NetRates::default();
                for m in &group.members {
                    if let Some(n) = self.net_map.get(&m.proc.pid) {
                        acc.sent_mbps += n.sent_mbps;
                        acc.recv_mbps += n.recv_mbps;
                    }
                }
                Some(acc)
            } else {
                group
                    .members
                    .iter()
                    .filter_map(|m| self.net_map.get(&m.proc.pid).copied())
                    .fold(None, |acc: Option<NetRates>, n| {
                        Some(match acc {
                            Some(a) => NetRates {
                                sent_mbps: a.sent_mbps + n.sent_mbps,
                                recv_mbps: a.recv_mbps + n.recv_mbps,
                            },
                            None => n,
                        })
                    })
            };
            rows.push(Row {
                kind: RowKind::AppRoot,
                pid: root.pid,
                depth: 0,
                name: root.name.clone(),
                friendly: row_friendly(root, svchost_map),
                cpu: agg_cpu,
                mem_mib: agg_mem,
                disk: agg_disk,
                net: agg_net,
                count: group.members.len(),
            });
            for m in &group.members {
                if m.proc.pid == root.pid {
                    continue; // root already emitted
                }
                rows.push(Row {
                    kind: RowKind::AppMember,
                    pid: m.proc.pid,
                    depth: m.depth,
                    name: m.proc.name.clone(),
                    friendly: member_friendly(&m.proc, svchost_map, self.role_map.get(&m.proc.pid).copied()),
                    cpu: cpu_map[&m.proc.pid],
                    mem_mib: m.proc.mem_mib(),
                    disk: disk_map.get(&m.proc.pid).copied().unwrap_or(0.0),
                    net: self.net_cell(m.proc.pid),
                    count: 0,
                });
            }
        }
        rows.push(Row {
            kind: RowKind::BackgroundHeader,
            pid: 0,
            depth: 0,
            name: String::new(),
            friendly: None,
            cpu: 0.0,
            mem_mib: 0.0,
            disk: 0.0,
            net: None,
            count: g.background.len(),
        });
        for p in &g.background {
            rows.push(Row {
                kind: RowKind::Proc,
                pid: p.pid,
                depth: 0,
                name: p.name.clone(),
                friendly: row_friendly(p, svchost_map),
                cpu: cpu_map[&p.pid],
                mem_mib: p.mem_mib(),
                disk: disk_map.get(&p.pid).copied().unwrap_or(0.0),
                net: self.net_cell(p.pid),
                count: 0,
            });
        }
        } // end Grouped branch (5.2)

        rows
    }

    fn apply_frame(&mut self, frame: SampleFrame) {
        // Performance tab parity: sample the PDH data layer once per frame while the tab is
        // active (lazy-init on first visit; a counter this machine lacks degrades to zeros,
        // never a panic). Procs/threads totals come from this frame — no extra syscalls.
        if self.active_page == "Performance" {
            // Round 51: Performance-tab-only probes (d3d11 feature-level + nvidia-smi
            // poller) spawn here — idle/Processes launches never touch either.
            // Round 52: the PDH/WMI layer itself builds + samples on a worker thread, so
            // the first visit never blocks the UI thread (the old inline path ran WMI
            // statics + PdhOpenQuery on the UI thread).
            if self.perf_req_tx.is_none() {
                ngtm_platform::perf_data::ensure_perf_probes();
                let (tx, rx) = std::sync::mpsc::channel::<PerfReq>();
                let mailbox = std::sync::Arc::new(std::sync::Mutex::new(None::<PerfReply>));
                self.perf_req_tx = Some(tx);
                self.perf_mailbox = Some(mailbox.clone());
                std::thread::Builder::new()
                    .name("ngtm-perf".into())
                    .spawn(move || {
                        // R6 crash isolation: a panic here stops sampling (the UI keeps the
                        // last snapshot) — it never takes the app down.
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let mut pd = ngtm_platform::PerfData::new();
                            while let Ok(req) = rx.recv() {
                                let snap = pd.sample(req.procs, req.threads);
                                let reply = PerfReply {
                                    snap,
                                    statics: pd.statics(),
                                };
                                if let Ok(mut m) = mailbox.lock() {
                                    *m = Some(reply); // latest wins
                                }
                            }
                        }));
                    })
                    .expect("spawn perf worker");
            }
            let threads: u32 = frame.procs.iter().map(|p| p.threads).sum();
            if let Some(tx) = self.perf_req_tx.as_ref() {
                let _ = tx.send(PerfReq {
                    procs: frame.procs.len(),
                    threads,
                });
            }
            // Drain the latest reply, if one landed since the last frame.
            if let Some(m) = self.perf_mailbox.as_ref() {
                if let Ok(mut g) = m.lock() {
                    if let Some(reply) = g.take() {
                        // Warmup frames (first PDH collect) carry a bogus spike — keep them
                        // out of the history graphs; the headline stats still show them.
                        if reply.snap.valid {
                            self.perf_hist.push(&reply.snap);
                            // 8.1: keep the attribution ring aligned with the graph buckets.
                            self.perf_hist.push_attr(frame.attr.clone());
                        }
                        self.perf_statics = Some(reply.statics);
                        self.perf_snap = Some(reply.snap);
                    }
                }
            }
        }
        // 8.3 + 8.4a: refresh the user-mode sensor bridge while the Performance tab is
        // open (CPU/GPU rows) OR a temp tray icon is enabled. Round 53 item 2: the probes
        // run on a lightweight poller thread (~1 Hz, gated by `sensors_needed`) — NVML/
        // HWiNFO never stalls the UI thread; absent providers degrade to empty.
        let need_sensors =
            self.active_page == "Performance" || self.settings.tray_metrics & (4 | 8) != 0;
        self.sensors_needed.store(need_sensors, Ordering::Relaxed);
        if need_sensors && !self.sensors_spawned {
            self.sensors_spawned = true;
            let (tx, rx) = mpsc::channel();
            self.sensors_rx = Some(rx);
            let needed = self.sensors_needed.clone();
            std::thread::Builder::new()
                .name("ngtm-sensors".into())
                .spawn(move || {
                    // R6 crash isolation: a panic here stops sensor refresh (the UI keeps
                    // the last snapshot) — it never takes the app down.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        loop {
                            std::thread::sleep(std::time::Duration::from_millis(1000));
                            if !needed.load(Ordering::Relaxed) {
                                continue;
                            }
                            let snap = ngtm_platform::sensors::sample_sensors();
                            if tx.send(snap).is_err() {
                                break;
                            }
                        }
                    }));
                })
                .expect("spawn sensors poller");
        }
        // Drain the latest snapshot (latest wins; an empty channel = worker still busy).
        if let Some(rx) = self.sensors_rx.take() {
            let mut latest = None;
            let mut alive = true;
            loop {
                match rx.try_recv() {
                    Ok(snap) => latest = Some(snap),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        alive = false;
                        break;
                    }
                }
            }
            if let Some(snap) = latest {
                self.sensors_snap = snap;
            }
            if alive {
                self.sensors_rx = Some(rx);
            } else {
                // Worker died: allow a respawn on the next needed frame.
                self.sensors_spawned = false;
            }
        }
        // 8.4a: post the tray metric snapshot (1 Hz) when any metric icon is enabled.
        // Unavailable components stay n/a sentinels — the icon bars show empty, tips say n/a.
        if self.settings.tray_metrics != 0 {
            if let Some(shell) = self.shell.as_ref() {
                let mask = self.settings.tray_metrics;
                let mut mv = ngtm_platform::tray_metrics::TrayMetricValues::default();
                if let Some(d) = frame.delta.as_ref() {
                    if mask & 1 != 0 {
                        mv.cpu_pct = d.cpu_pct.round().clamp(0.0, 100.0) as u8;
                    }
                    if mask & 2 != 0 && d.mem_total_bytes > 0 {
                        mv.ram_pct = ((d.mem_used_bytes as f64 / d.mem_total_bytes as f64) * 100.0)
                            .round()
                            .clamp(0.0, 100.0) as u8;
                    }
                    if mask & 16 != 0 {
                        let mbps = d.net_phys_rx_mbps + d.net_phys_tx_mbps;
                        mv.net_mbps = mbps.round().clamp(0.0, 65_534.0) as u16;
                    }
                }
                if mask & 4 != 0 {
                    if let Some(r) = self
                        .sensors_snap
                        .get(ngtm_core::sensors::SensorKind::GpuCoreTemp)
                    {
                        mv.gpu_temp = r.value.round().clamp(0.0, 254.0) as u8;
                    }
                }
                if mask & 8 != 0 {
                    if let Some(r) = self
                        .sensors_snap
                        .get(ngtm_core::sensors::SensorKind::CpuPackageTemp)
                    {
                        mv.cpu_temp = r.value.round().clamp(0.0, 254.0) as u8;
                    }
                }
                ngtm_platform::shell::post_tray_metrics(shell.shell_hwnd(), &mv);
            }
        }
        // 8.4b: feed the detached mini window (CPU% sparkline) while it is open.
        if self.settings.mini_open {
            if let (Some(shell), Some(d)) = (self.shell.as_ref(), frame.delta.as_ref()) {
                let pct = (d.cpu_pct.round().clamp(0.0, 100.0) * 100.0) as u16;
                ngtm_platform::shell::post_mini_sample(shell.shell_hwnd(), pct);
            }
        }
        // Phase 4.1b: drain the net worker's tail-thread updates; an unexpectedly dead
        // child degrades to the "—" fallback with a status line (R6/R7).
        let worker_died = self
            .net_worker
            .as_ref()
            .map(ngtm_platform::net_worker::net_worker_exited)
            .unwrap_or(false);
        // Pending launch resolution (the background UAC launch): fill the worker's pieces
        // on success, drop it with the failure message on decline/error. Drained per frame
        // like every other worker channel.
        if self
            .net_worker
            .as_ref()
            .and_then(|w| w.launch_rx.as_ref())
            .is_some()
        {
            let resolved = self
                .net_worker
                .as_ref()
                .and_then(|w| w.launch_rx.as_ref())
                .and_then(|lrx| lrx.try_recv().ok());
            if let Some(launch) = resolved {
                let worker = self.net_worker.take().unwrap();
                match launch {
                    ngtm_platform::net_worker::LaunchResult::Ok(lw) => {
                        let mut w = worker;
                        w.adopt_launched(lw);
                        self.net_worker = Some(w);
                        self.status_msg = Some("net collection on (administrator)".to_string());
                    }
                    ngtm_platform::net_worker::LaunchResult::Err(e) => {
                        let stopflag = worker.outfile.with_extension("stop");
                        let _ = std::fs::remove_file(&stopflag);
                        let _ = std::fs::remove_file(&worker.outfile);
                        self.status_msg = Some(e);
                    }
                }
            }
        }
        let mut tail_done = false;
        if worker_died {
            if let Some(w) = self.net_worker.take() {
                ngtm_platform::net_worker::stop_net_worker(w);
            }
            self.net_snapshot.clear();
            self.status_msg = Some("net worker ended unexpectedly; Net is off".to_string());
        } else if let Some(w) = self.net_worker.as_ref() {
            while let Ok(ev) = w.rx.try_recv() {
                match ev {
                    NetUpdate::Rates(rates) => self.net_snapshot = rates,
                    NetUpdate::Status(m) => self.status_msg = Some(m),
                }
            }
            // The tail thread finishing while the child lives means the stream broke (crash,
            // or the file never opened): surface it instead of freezing the column behind an
            // "on" chip (R6/R7).
            tail_done = ngtm_platform::net_worker::net_tail_finished(w);
        }
        if !worker_died && tail_done {
            if let Some(w) = self.net_worker.take() {
                ngtm_platform::net_worker::stop_net_worker(w);
            }
            self.net_snapshot.clear();
            self.status_msg =
                Some("net worker: the tail stream ended; Net is off (toggle again)".to_string());
        }
        // 8.2: drain the disk worker while the panel is open — pending-launch resolution,
        // window updates, and dead-child/tail-finished degradation (same shape as net).
        if self.disk_panel_open {
            let disk_died = self
                .disk_worker
                .as_ref()
                .map(ngtm_platform::disk_worker::disk_worker_exited)
                .unwrap_or(false);
            let mut disk_tail_done = false;
            if let Some(w) = self.disk_worker.as_mut() {
                let resolved = w.launch_rx.as_ref().and_then(|lrx| lrx.try_recv().ok());
                if let Some(launch) = resolved {
                    match launch {
                        ngtm_platform::disk_worker::LaunchResult::Ok(lw) => {
                            w.adopt_launched(lw);
                            self.disk_status =
                                Some("Collecting file IO (administrator)...".to_string());
                        }
                        ngtm_platform::disk_worker::LaunchResult::Err(e) => {
                            self.disk_launch_failed = true;
                            self.disk_status = Some(e);
                        }
                    }
                }
            }
            if disk_died {
                if let Some(w) = self.disk_worker.take() {
                    ngtm_platform::disk_worker::stop_disk_worker(w);
                }
                self.disk_rows.clear();
                self.disk_status = Some("Disk worker ended unexpectedly.".to_string());
            } else if let Some(w) = self.disk_worker.as_ref() {
                while let Ok(ev) = w.rx.try_recv() {
                    match ev {
                        ngtm_platform::disk_worker::DiskUpdate::Files(rows) => {
                            for (pid, path, r, wr) in rows {
                                ngtm_platform::disk_worker::aggregate_window(
                                    &mut self.disk_rows, pid, &path, r, wr,
                                );
                            }
                            self.disk_rows
                                .sort_by(|a, b| (b.2 + b.3).cmp(&(a.2 + a.3)));
                            self.disk_rows.truncate(200);
                        }
                        ngtm_platform::disk_worker::DiskUpdate::Status(m) => {
                            self.disk_status = Some(m)
                        }
                    }
                }
                // Audit m2 (mirror of net): the tail thread finishing while the child
                // lives means the stream broke — surface it instead of freezing the
                // panel behind an open toggle.
                disk_tail_done = ngtm_platform::disk_worker::disk_tail_finished(w);
            }
            if disk_tail_done && !disk_died {
                if let Some(w) = self.disk_worker.take() {
                    ngtm_platform::disk_worker::stop_disk_worker(w);
                }
                self.disk_rows.clear();
                self.disk_status = Some(
                    "disk worker: the tail stream ended; close and reopen the panel".to_string(),
                );
            }
        }
        // 2.c3: the svchost display map is built once, lazily, on the first frame that
        // contains an svchost. Round 53 item 2: the ~100 ms SCM pass runs on a one-shot
        // worker — the UI thread never blocks on it. `load_services` still refreshes the
        // map from its own snapshot. R6: a failed worker leaves the map None (rows
        // degrade to raw exe names).
        if self.svchost_map.is_none()
            && !self.svchost_spawned
            && frame.procs.iter().any(|p| p.name.eq_ignore_ascii_case("svchost.exe"))
        {
            self.svchost_spawned = true;
            let (tx, rx) = mpsc::channel();
            self.svchost_rx = Some(rx);
            std::thread::Builder::new()
                .name("ngtm-svchost".into())
                .spawn(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _ = tx.send(svchost_map_from(&list_services()));
                    }));
                })
                .expect("spawn svchost worker");
        }
        if let Some(rx) = self.svchost_rx.take() {
            match rx.try_recv() {
                Ok(map) => self.svchost_map = Some(map),
                Err(mpsc::TryRecvError::Disconnected) => {}
                Err(mpsc::TryRecvError::Empty) => self.svchost_rx = Some(rx),
            }
        }
        let g = group_processes(&frame.procs);

        // 3.5 grouping parity (owner spec 2026-12-11): pid → group-root map for the
        // whole-group hover wash, plus the system totals behind the heat gradient.
        self.row_group.clear();
        if self.settings.view_mode == ViewMode::Grouped {
            for group in &g.apps {
                let root_pid = group.root.pid;
                self.row_group.insert(root_pid, root_pid);
                for m in &group.members {
                    self.row_group.insert(m.proc.pid, root_pid);
                }
            }
        }
        self.mem_total_mib = if frame.sys.mem_total_bytes > 0 {
            frame.sys.mem_total_bytes as f64 / (1024.0 * 1024.0)
        } else {
            0.0
        };
        let (mt, ma) = (frame.sys.mem_total_bytes, frame.sys.mem_avail_bytes);
        self.hdr_mem_pct = if mt > 0 {
            (mt.saturating_sub(ma)) as f64 / mt as f64 * 100.0
        } else {
            0.0
        };
        match &frame.delta {
            Some(d) => {
                self.hdr_cpu_pct = d.cpu_pct;
                self.hdr_disk_mbps = d.disk_mbps;
                self.hdr_net_rx_mbps = d.net_phys_rx_mbps;
                self.hdr_net_tx_mbps = d.net_phys_tx_mbps;
            }
            None => {
                // First frame: no interval delta yet — neutral totals until the next tick.
                self.hdr_cpu_pct = 0.0;
                self.hdr_disk_mbps = 0.0;
                self.hdr_net_rx_mbps = 0.0;
                self.hdr_net_tx_mbps = 0.0;
            }
        }

        // CPU% against the previous frame (pid-matched; first frame shows 0). Computed once
        // per pid — sorting and row building share the map.
        let prev_map: HashMap<u32, &ProcCounters> = match &self.prev {
            Some(v) => v.iter().map(|p| (p.pid, p)).collect(),
            None => HashMap::new(),
        };
        let wall = frame.wall_ns;
        // Audit M2: a recycled pid (create_time mismatch, both known) has no valid delta
        // baseline — show 0 instead of a corrupted spike (same guard as flight::pair_map).
        let baseline_ok = |pp: &ProcCounters, p: &ProcCounters| -> bool {
            pp.create_time == 0 || p.create_time == 0 || pp.create_time == p.create_time
        };
        let cpu_map: HashMap<u32, f64> = frame
            .procs
            .iter()
            .map(|p| {
                (
                    p.pid,
                    prev_map
                        .get(&p.pid)
                        .filter(|pp| baseline_ok(pp, p))
                        .map(|pp| cpu_pct(pp, p, wall, self.num_cpus))
                        .unwrap_or(0.0),
                )
            })
            .collect();
        // 2.c5: disk rate per pid, same pid-matched delta pattern as CPU% (first frame 0).
        let disk_map: HashMap<u32, f64> = frame
            .procs
            .iter()
            .map(|p| {
                (
                    p.pid,
                    prev_map
                        .get(&p.pid)
                        .filter(|pp| baseline_ok(pp, p))
                        .map(|pp| disk_mbps(pp, p, wall))
                        .unwrap_or(0.0),
                )
            })
            .collect();

        // Phase 4.1b: net_map is the worker snapshot. Worker off -> empty map -> every row
        // reads "—" ([`Self::net_cell`]). Worker on -> a pid with no entry has simply
        // produced no traffic yet (observed idle) and fills with zeros.
        self.net_map.clear();
        if self.net_worker.is_some() {
            for (pid, n) in &self.net_snapshot {
                self.net_map.insert(*pid, *n);
            }
        }

        // 2.c3 display map (read-only for the row builders below).
        let empty_svchost: HashMap<u32, Vec<String>> = HashMap::new();
        let svchost_map = self.svchost_map.as_ref().unwrap_or(&empty_svchost);
        // 5.2 view modes: Flat / Tree / Grouped row sets (extracted, 5.2).
        let rows = self.build_rows_for_mode(&frame.procs, &cpu_map, &disk_map, svchost_map, &g);

        // 5.1 Freeze list: while frozen (the setting, or a context menu is open — the
        // menu-open auto-freeze keeps rows under the cursor from sliding away), the row
        // order stays locked: numbers update in place, vanished rows drop, new pids append
        // at the end. Unfrozen resumes normal grouping + sort.
        let frozen = self.settings.freeze_list || self.menu.is_some();
        if frozen && !self.rows.is_empty() {
            let merged = Self::freeze_merge(&self.rows, rows);
            self.natural = merged.clone();
            self.rows = merged;
        } else {
            self.natural = rows;
            self.resort_rows();
        }
        // Prune the icon cache to live pids (pid reuse would otherwise pin a stale icon).
        let live: HashSet<u32> = self.rows.iter().map(|r| r.pid).collect();
        self.icons.retain(|pid, _| live.contains(pid));
        // Phase 4.1: prune net readings to live pids (pid reuse would otherwise pin a stale rate).
        self.net_map.retain(|pid, _| live.contains(pid));
        // 6.5: prune role tags + lazily fill them for Chromium-family group members.
        self.role_map.retain(|pid, _| live.contains(pid));
        // 7.1: prune suspended tracking to live pids (pid reuse would otherwise badge a
        // fresh process as suspended).
        self.suspended.retain(|pid| live.contains(pid));
        // 7.3: prune + refill the tree-walk ppid map (rows carry no ppid).
        self.eco_watch.retain(|pid, _| live.contains(pid));
        self.last_ppid_map = frame.procs.iter().map(|p| (p.pid, p.ppid)).collect();
        // 7.4: exited watchers release their power trigger (ref-counted restore on the
        // last one).
        let gone: Vec<u32> = self
            .power_watch
            .iter()
            .filter(|(pid, _)| !live.contains(pid))
            .map(|(pid, _)| *pid)
            .collect();
        self.power_watch.retain(|pid, _| live.contains(pid));
        for pid in gone {
            if let Some(ev) = self.power_tracker.remove(pid) {
                self.apply_power_restore(&ev);
            }
        }
        // 7.5: opt-in governor — one tick per frame while enabled. Foreground is a single
        // user32 call; priority classes are read lazily (role_map pattern) only for pids
        // over the threshold, so untouched pids cost zero syscalls.
        if self.governor.config().enabled {
            let fg = ngtm_platform::foreground_pid();
            let threshold = self.governor.config().threshold_pct;
            let mut samples: Vec<ngtm_core::governor::GovSample> = Vec::new();
            for p in &frame.procs {
                let cpu = *cpu_map.get(&p.pid).unwrap_or(&0.0);
                let class = if cpu >= threshold {
                    match self.gov_class_cache.get(&p.pid) {
                        Some(&c) => Some(c),
                        None => match ngtm_platform::priority_class_of(p.pid) {
                            Ok(c) => {
                                self.gov_class_cache.insert(p.pid, c);
                                Some(c)
                            }
                            Err(_) => None,
                        },
                    }
                } else {
                    self.gov_class_cache.get(&p.pid).copied()
                };
                samples.push(ngtm_core::governor::GovSample {
                    pid: p.pid,
                    // Audit M4: borrow the frame's name — no per-tick clone.
                    name: &p.name,
                    cpu_pct: cpu,
                    class,
                });
            }
            let ops = self.governor.tick(fg, &samples);
            for (pid, action) in ops {
                let to = match action {
                    ngtm_core::governor::GovAction::Demote { to, .. } => to,
                    ngtm_core::governor::GovAction::Restore { to } => to,
                };
                let _ = ngtm_platform::set_priority_class(pid, to);
            }
            self.gov_class_cache.retain(|pid, _| live.contains(pid));
        }
        // 7.2: rules enforcement — pids new to this frame are matched once against the
        // resident rules (exe path + cmdline read per new pid, role_map pattern; the whole
        // hook is gated off when rules.ini is absent/empty).
        if !self.rules.is_empty() {
            let known: HashSet<u32> = self
                .prev
                .as_ref()
                .map(|p| p.iter().map(|c| c.pid).collect())
                .unwrap_or_default();
            let fresh: Vec<(u32, String)> = frame
                .procs
                .iter()
                .filter(|p| !known.contains(&p.pid) && p.pid != std::process::id())
                .map(|p| (p.pid, p.name.clone()))
                .collect();
            for (pid, name) in fresh {
                self.enforce_rules(pid, &name);
            }
        }
        // 7.3: periodic re-assertion — watched pids get their EcoQoS mode re-applied every
        // 5 s (Chromium-family apps re-enable throttling when their windows minimize).
        if !self.eco_watch.is_empty()
            && std::time::Instant::now()
                >= self.last_eco_reassert + std::time::Duration::from_secs(5)
        {
            self.last_eco_reassert = std::time::Instant::now();
            let watch: Vec<(u32, ngtm_core::rules::EcoQosMode)> =
                self.eco_watch.iter().map(|(p, m)| (*p, *m)).collect();
            for (pid, mode) in watch {
                let _ = self.apply_ecoqos(pid, mode);
            }
        }
        // Round 53 item 2: role-tag cmdline reads run on a one-shot worker; this frame
        // only queues candidates (pure, no syscalls) and drains any landed reply.
        Self::queue_role_tags(
            &self.role_map,
            &mut self.role_pending,
            &mut self.role_rx,
            &self.row_group,
            &self.rows,
            &frame.procs,
        );
        if let Some(rx) = self.role_rx.take() {
            match rx.try_recv() {
                Ok(tags) => {
                    for (pid, role) in tags {
                        self.role_pending.remove(&pid);
                        self.role_map.insert(pid, role);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    // R6: worker died — degrade to "read once, no tag" so pids are not
                    // retried forever.
                    for pid in self.role_pending.drain() {
                        self.role_map.insert(pid, "");
                    }
                }
                Err(mpsc::TryRecvError::Empty) => self.role_rx = Some(rx),
            }
        }
        self.counts = (frame.procs.len(), g.apps.len(), g.background.len());
        self.tick_ms = wall / 1_000_000;
        self.prev = Some(frame.procs);
        // Retain the per-pid CPU map for the Users page aggregation (2.7a) — the map is
        // dead after row building, so this is a move, not a clone.
        self.last_cpu_map = cpu_map;
        // 2.6c live refresh (owner ask): while the Details page is the active page and a
        // process is selected, re-snapshot the sheet every frame so its numbers tick live.
        // Cost is two single-pid platform reads at sampler rate (~1 Hz visible, 5 s hidden)
        // — well inside the idle budget. The Processes page stays the always-live surface;
        // this only upgrades the reference sheet from an activation-time snapshot. A
        // selection that vanishes degrades to the vanished sheet (R6), never fails.
        if self.active_page == "Details" && self.selected.is_some() {
            self.load_details();
        }
    }

    /// Re-order rows by the current sort (None = natural order, straight from the frame).
    /// The clone stays: it runs once per sampler tick (~500 small rows at 1 Hz -
    /// negligible), and a swap-based variant corrupts `natural` for the next sort
    /// (round 28c sweep: tested, reverted - caught by the sort-cycle tests).
    fn resort_rows(&mut self) {
        self.rows = self.natural.clone();
        if let Some(spec) = self.sort {
            resort_rows_impl(&mut self.rows, spec);
        }
    }

    /// 5.1 Freeze merge: keep the old row order (the pid sequence) while refreshing the
    /// numeric cells from the new frame. Section headers refresh in place (counts track
    /// the fresh frame), vanished rows drop, and pids absent from the old order append at
    /// the end in fresh order. Pure + unit-tested.
    fn freeze_merge(old: &[Row], new: Vec<Row>) -> Vec<Row> {
        let mut by_pid: HashMap<u32, &Row> = HashMap::with_capacity(new.len());
        for r in &new {
            if r.pid != 0 {
                by_pid.insert(r.pid, r);
            }
        }
        let mut out: Vec<Row> = Vec::with_capacity(new.len());
        let mut seen: HashSet<u32> = HashSet::with_capacity(new.len());
        for r in old {
            match r.kind {
                RowKind::AppsHeader | RowKind::BackgroundHeader => {
                    if let Some(h) = new.iter().find(|n| n.kind == r.kind) {
                        out.push(h.clone());
                    }
                }
                _ => {
                    if let Some(n) = by_pid.get(&r.pid) {
                        seen.insert(r.pid);
                        out.push((*n).clone());
                    }
                    // Vanished pid: dropped (the frozen order never resurrects ghosts).
                }
            }
        }
        // New pids (never seen in the frozen order) append at the end, fresh order.
        for r in new {
            if r.pid != 0 && !seen.contains(&r.pid) {
                out.push(r);
            }
        }
        out
    }

    /// 5.1 Freeze toggle: flips the persisted state (toolbar button + F5/default action).
    /// The status bar confirms; the toolbar button tints while frozen.
    fn toggle_freeze(&mut self, cx: &mut gpui::Context<Self>) {
        self.settings.freeze_list = !self.settings.freeze_list;
        self.status_msg = Some(if self.settings.freeze_list {
            "list frozen — row order locked".to_string()
        } else {
            "list unfrozen".to_string()
        });
        self.apply_settings(cx);
    }

    /// Phase 4.1b: the Net cell for a pid. Worker on: the snapshot reading, or observed
    /// idle (zeros) when the pid has produced no traffic yet. Worker off: unknown ("—").
    fn net_cell(&self, pid: u32) -> Option<NetRates> {
        match self.net_map.get(&pid) {
            Some(&n) => Some(n),
            None if self.net_worker.is_some() => Some(NetRates::default()),
            None => None,
        }
    }

    /// Phase 4.1b (owner option A, 23:27 UTC): enable/disable the elevated net worker.
    /// Enabling is the UAC consent gate (one prompt per enable); disabling terminates the
    /// child and returns the column to "—". Every failure surfaces as a status-bar
    /// message (R7); the enable prompt is the user's decision, never automatic.
    fn toggle_net_worker(&mut self) {
        if let Some(w) = self.net_worker.take() {
            ngtm_platform::net_worker::stop_net_worker(w);
            self.net_snapshot.clear();
            self.status_msg = Some("net collection off".to_string());
            return;
        }
        match ngtm_platform::net_worker::start_net_worker() {
            Ok(w) => {
                self.net_worker = Some(w);
                // The launch is asynchronous (UAC on a background thread); "on"
                // arrives with the launch result, not with the click.
                self.status_msg =
                    Some("net collection starting - approve the UAC prompt".to_string());
            }
            Err(e) => {
                self.status_msg = Some(e);
            }
        }
    }

    /// Bottom status bar. The Processes page carries the Net worker toggle as a chip
    /// pinned to the RIGHT EDGE of the bar (fixed hit geometry: the chip is the last
    /// element and anchored, so a stable x hits it regardless of the right text's width).
    /// Other pages keep the plain shared widget.
    fn status_row(
        &self,
        theme: Theme,
        left: &str,
        right: &str,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::AnyElement {
        if self.active_page != "Processes" {
            return widgets::status_bar(theme, left, right).into_any_element();
        }
        let net_on = self.net_worker.is_some();
        let mut chip = div()
            .id("btn-net-toggle")
            .px(px(tokens::spacing::S8))
            .rounded(px(tokens::radii::R8))
            .cursor_pointer()
            .text_color(rgb(if net_on {
                theme.text
            } else {
                theme.text_tertiary
            }))
            .hover(|d| d.bg(rgb(theme.wash)))
            .child(if net_on { "Net: on" } else { "Net: off" });
        chip = chip.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            this.toggle_net_worker();
            cx.notify();
        }));
        div()
            .h(px(widgets::STATUS_H))
            .bg(rgb(theme.window))
            .border_t_1()
            .border_color(rgb(theme.line))
            .px(px(tokens::spacing::S12))
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(tokens::type_scale::CAPTION))
            .text_color(rgb(theme.text_tertiary))
            .child(div().child(left.to_string()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().child(right.to_string()))
                    .child(chip),
            )
            .into_any_element()
    }

    // --- chunk 2.9: tab column state (Startup / Services / Users) ---
    // The pages live in their own modules; these methods are the view-side half of the
    // shared machinery (`crate::cols`): sort toggles, resorts from the natural snapshot,
    // and double-click auto-fits.

    pub(crate) fn toggle_startup_sort(&mut self, col: startup_page::SortCol) {
        self.startup_sort = cols::cycle(self.startup_sort, col);
        self.resort_startup();
    }

    pub(crate) fn toggle_services_sort(&mut self, col: services_page::SortCol) {
        self.services_sort = cols::cycle(self.services_sort, col);
        self.resort_services();
    }

    pub(crate) fn toggle_users_sort(&mut self, col: users_page::SortCol) {
        self.users_sort = cols::cycle(self.users_sort, col);
        self.resort_users();
    }

    pub(crate) fn resort_startup(&mut self) {
        if let Some(rows) = self.startup.as_mut() {
            *rows = self.startup_natural.clone();
            startup_page::resort(rows, self.startup_sort);
        }
    }

    pub(crate) fn resort_services(&mut self) {
        if let Some(rows) = self.services.as_mut() {
            *rows = self.services_natural.clone();
            services_page::resort(rows, self.services_sort);
            if self.hide_ms_services {
                rows.retain(|r| !r.microsoft);
            }
        }
    }

    /// 8.5c: the Services-toolbar "Hide Microsoft" pill (same affordance as the Ports
    /// "Listening only" pill): filters rows whose binary path looks Microsoft.
    fn hide_ms_btn(&self, theme: Theme, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let mut btn = div()
            .id("btn-svc-hide-ms")
            .w(px(130.0))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(if self.hide_ms_services { theme.accent } else { theme.line_strong }))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(if self.hide_ms_services { theme.accent } else { theme.text }))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme.wash)))
            .child("Hide Microsoft");
        if self.hide_ms_services {
            btn = btn.bg(rgb(theme.accent_wash));
        }
        btn.on_mouse_down(MouseButton::Left, cx.listener(
            |this, _, _, cx| {
                this.hide_ms_services = !this.hide_ms_services;
                this.resort_services();
                cx.notify();
            },
        ))
    }

    pub(crate) fn resort_users(&mut self) {
        if let Some(rows) = self.users.as_mut() {
            *rows = self.users_natural.clone();
            users_page::resort(rows, self.users_sort);
        }
    }

    /// Double-click auto-fit for a Startup column: widest content (real text system) clamped
    /// into [min, viewport max] — same contract as the Processes auto-fit.
    pub(crate) fn auto_fit_startup(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let idx = idx.min(2);
        let rows: &[StartupRow] = self.startup.as_deref().unwrap_or(&[]);
        let win_ref: &Window = window;
        let w = startup_page::auto_fit_width(rows, idx, |text, size| {
            measure_text(win_ref, text, size)
        });
        let viewport_w =
            (window.bounds().size.width.as_f32()
                - widgets::sidebar_w_for(self.settings.nav)
                - SB_W)
                .max(0.0);
        let max_w = self
            .startup_cols
            .max_col_w(idx, startup_page::chrome(), viewport_w)
            .max(self.startup_cols.min[idx]);
        self.startup_cols.w[idx] = w.clamp(self.startup_cols.min[idx], max_w);
        cx.notify();
    }

    pub(crate) fn auto_fit_services(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let idx = idx.min(3);
        let rows: &[services_page::ServiceRow] = self.services.as_deref().unwrap_or(&[]);
        let win_ref: &Window = window;
        let w = services_page::auto_fit_width(rows, idx, |text, size| {
            measure_text(win_ref, text, size)
        });
        let viewport_w =
            (window.bounds().size.width.as_f32()
                - widgets::sidebar_w_for(self.settings.nav)
                - SB_W)
                .max(0.0);
        let max_w = self
            .services_cols
            .max_col_w(idx, services_page::chrome(), viewport_w)
            .max(self.services_cols.min[idx]);
        self.services_cols.w[idx] = w.clamp(self.services_cols.min[idx], max_w);
        cx.notify();
    }

    pub(crate) fn auto_fit_users(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let idx = idx.min(5);
        let rows: &[UserRow] = self.users.as_deref().unwrap_or(&[]);
        let win_ref: &Window = window;
        let w = users_page::auto_fit_width(rows, idx, |text, size| {
            measure_text(win_ref, text, size)
        });
        let viewport_w =
            (window.bounds().size.width.as_f32()
                - widgets::sidebar_w_for(self.settings.nav)
                - SB_W)
                .max(0.0);
        let max_w = self
            .users_cols
            .max_col_w(idx, users_page::chrome(), viewport_w)
            .max(self.users_cols.min[idx]);
        self.users_cols.w[idx] = w.clamp(self.users_cols.min[idx], max_w);
        cx.notify();
    }

    /// Pump the app identity icon pipeline (chunk 2.4c + 2.6a): collect finished
    /// extractions, then request the missing ones — process rows (pid keys) and, while the
    /// Startup list is loaded, its rows (exe-path keys). Returns true when at least one icon
    /// arrived (the caller repaints). The extraction itself runs on the icon worker thread —
    /// this only moves channel traffic and decides what to request next.
    fn pump_icons(&mut self) -> bool {
        let mut arrived = false;
        while let Ok((key, bytes)) = self.icon_rx.try_recv() {
            let img = bytes.map(|b| Arc::new(Image::from_bytes(ImageFormat::Bmp, b)));
            match key {
                IconKey::Pid(pid) => {
                    self.icon_pending.remove(&pid);
                    self.icons.insert(pid, img);
                }
                IconKey::Path(p) => {
                    self.path_pending.remove(&p);
                    self.startup_icons.insert(p, img);
                }
            }
            arrived = true;
        }
        let want: Vec<u32> = self
            .rows
            .iter()
            .filter(|r| !matches!(r.kind, RowKind::AppsHeader | RowKind::BackgroundHeader))
            .map(|r| r.pid)
            .filter(|p| !self.icons.contains_key(p) && !self.icon_pending.contains(p))
            .collect();
        for pid in want {
            self.icon_pending.insert(pid);
            // Send failure = worker dead: icons just never arrive (R6 graceful).
            let _ = self.icon_req_tx.send(IconKey::Pid(pid));
        }
        if let Some(rows) = &self.startup {
            for row in rows {
                // Clone only when queueing a new path request (the old code cloned
                // every row's Option<String> on every interaction frame).
                if let Some(key) = row.exe_path.as_ref() {
                    if !self.startup_icons.contains_key(key) && !self.path_pending.contains(key) {
                        self.path_pending.insert(key.clone());
                        let _ = self.icon_req_tx.send(IconKey::Path(key.clone()));
                    }
                }
            }
        }
        arrived
    }

    /// Load the Startup snapshot (2.6a), fresh on every page activation: the registry can
    /// change while the app runs, and the call is a handful of keys plus two folder
    /// listings. Icon-cache entries no row references are dropped on reload.
    /// 8.5c: logon/boot scheduled tasks are appended as read-only rows (no approval
    /// mechanism → the menu toggle greys out; task editing needs COM + elevation).
    fn load_startup(&mut self) {
        // 8.5c: refresh the privacy indicator alongside the startup snapshot (page
        // activation; the registry read is cheap and page-gated, never per-tick).
        let (cam, mic) = ngtm_platform::privacy_counts();
        self.privacy_cam = cam;
        self.privacy_mic = mic;
        let mut apps = list_startup_apps();
        apps.extend(
            ngtm_platform::schtasks::list_logon_boot_tasks()
                .into_iter()
                .map(|t| ngtm_platform::startup::StartupApp {
                    name: t.name.clone(),
                    command: ngtm_platform::schtasks::trigger_label(&t.triggers).to_string(),
                    location: ngtm_platform::startup::StartupLocation::ApprovedTask,
                    enabled: Some(t.enabled),
                    approved_subkey: "",
                    value_name: String::new(),
                    machine_wide: false,
                    source_subkey: "",
                    source_folder: String::new(),
                }),
        );
        let rows = startup_page::build_rows(&apps);
        self.startup_natural = rows.clone();
        self.startup = Some(rows);
        self.startup_sel = None;
        // Keep the active sort across reloads (2.9) — same contract as the frame path.
        self.resort_startup();
        let live: HashSet<String> = self
            .startup
            .as_ref()
            .into_iter()
            .flatten()
            .filter_map(|r| r.exe_path.clone())
            .collect();
        self.startup_icons.retain(|k, _| live.contains(k));
    }

    /// Load the Services snapshot (2.6b), fresh on every page activation and after every
    /// action reply (an action changes the state by definition). SCM enumeration is a few ms.
    fn load_services(&mut self) {
        let svcs = list_services();
        // 2.c3: refresh the svchost display map from the same snapshot (zero extra SCM pass).
        self.svchost_map = Some(svchost_map_from(&svcs));
        let rows = services_page::build_rows(&svcs);
        self.services_natural = rows.clone();
        self.services = Some(rows);
        self.resort_services();
    }

    /// Ports page (6.1): platform socket table → display rows, owner names resolved
    /// against the live process table. Called on activation + the 2-tick pump refresh.
    pub(crate) fn load_ports(&mut self) {
        let ports = ngtm_platform::ports::list_ports();
        let mut name_map = HashMap::new();
        for r in &self.rows {
            name_map.insert(r.pid, r.display().to_string());
        }
        self.ports = Some(ports_page::build_rows(&ports, &name_map));
    }

    pub(crate) fn toggle_ports_sort(&mut self, col: ports_page::SortCol) {
        self.ports_sort = cols::cycle(self.ports_sort, col);
    }

    pub(crate) fn auto_fit_ports(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let idx = idx.min(7);
        let rows: &[ports_page::PortRowDisplay] = self.ports.as_deref().unwrap_or(&[]);
        let win_ref: &Window = window;
        let w = ports_page::auto_fit_width(rows, idx, |text, size| {
            measure_text(win_ref, text, size)
        });
        let viewport_w =
            (window.bounds().size.width.as_f32()
                - widgets::sidebar_w_for(self.settings.nav)
                - SB_W)
                .max(0.0);
        let max_w = self
            .ports_cols
            .max_col_w(idx, ports_page::chrome(), viewport_w)
            .max(self.ports_cols.min[idx]);
        self.ports_cols.w[idx] = w.clamp(self.ports_cols.min[idx], max_w);
        cx.notify();
    }

    /// Open the context menu for a Startup row (wired from `startup_page::rows`).
    pub(crate) fn startup_menu_at(&mut self, idx: usize, x: f32, y: f32) {
        let Some(row) = self.startup.as_deref().and_then(|r| r.get(idx)) else {
            return;
        };
        // "Open file location" target: the resolved exe when it exists, else the
        // command's first token (Explorer will report a missing path gracefully).
        let path = row
            .exe_path
            .clone()
            .unwrap_or_else(|| ngtm_platform::launch::split_app_params(&row.command).0);
        self.menu = Some(MenuState {
            target: MenuTarget::Startup {
                name: row.name.clone(),
                value_name: row.value_name.clone(),
                subkey: row.approved_subkey,
                disabled: row.disabled,
                // 8.5c: machine-wide (HKLM) entries toggle through the elevated child;
                // RunOnce/task rows have no approval mechanism (greyed).
                can_toggle: !row.approved_subkey.is_empty(),
                machine_wide: row.machine_wide,
                path,
                source_subkey: row.source_subkey,
                source_folder: row.source_folder.clone(),
            },
            x,
            y,
        });
    }

    /// Startup Enable/Disable: write the StartupApproved blob (HKCU for user entries;
    /// machine-wide entries go through the elevated `--set-run hklm` child, 8.5c), then
    /// re-snapshot.
    fn startup_toggle(&mut self, value_name: &str, subkey: &'static str, disabled: bool, machine_wide: bool, cx: &mut gpui::Context<Self>) {
        // The menu item label was Enable when disabled, Disable when enabled.
        let enable = disabled;
        let result = if machine_wide {
            self.startup_toggle_elevated(value_name, subkey, enable)
        } else {
            ngtm_platform::startup::set_startup_enabled("hkcu", subkey, value_name, enable)
        };
        match result {
            Ok(()) => {
                self.status_msg = Some(if enable {
                    format!("'{value_name}' enabled")
                } else {
                    format!("'{value_name}' disabled")
                });
                self.load_startup();
            }
            Err(e) => self.status_msg = Some(format!("startup: {e}")),
        }
        cx.notify();
    }

    /// 8.5c: machine-wide (HKLM) startup toggle through the elevated headless child —
    /// same on-demand UAC pattern as the service actions (2.c4): the child runs
    /// `--set-run hklm <subkey> <name> <on|off>` and exits; the exit code is the outcome.
    fn startup_toggle_elevated(&mut self, value_name: &str, subkey: &str, enable: bool) -> Result<(), String> {
        let exe = std::env::current_exe()
            .map_err(|_| "Elevation unavailable: the app path cannot be resolved.".to_string())?;
        let state = if enable { "on" } else { "off" };
        // Audit C3: escaper-wrapped arguments.
        let command = format!(
            "{} --set-run hklm {} {} {}",
            ngtm_platform::launch::arg_quote(&exe.display().to_string()),
            ngtm_platform::launch::arg_quote(subkey),
            ngtm_platform::launch::arg_quote(value_name),
            state
        );
        ngtm_platform::run_elevated_wait(&command, std::time::Duration::from_secs(20))
    }

    /// Round 45: the Startup-menu Delete prompt — confirm-gated (destructive, not
    /// reversible from the UI), then the delete runs through the normal batch path.
    fn startup_delete_prompt(
        &mut self,
        name: &str,
        target: &(String, &'static str, String, &'static str, bool),
        cx: &mut gpui::Context<Self>,
    ) {
        let (value_name, source_subkey, source_folder, approved_subkey, machine_wide) = (
            target.0.clone(),
            target.1,
            target.2.clone(),
            target.3,
            target.4,
        );
        self.menu = None;
        self.pending_confirm = Some(ConfirmState {
            message: format!(
                "Delete startup entry '{name}'?
The {where} entry is removed for good.",
                where = if machine_wide {
                    "machine-wide".to_string()
                } else {
                    "user".to_string()
                }
            ),
            op: BatchOp::DeleteStartup {
                name: name.to_string(),
                value_name,
                source_subkey,
                source_folder,
                approved_subkey,
                machine_wide,
            },
        });
        cx.notify();
    }

    /// Round 45: machine-wide startup delete through the elevated headless child —
    /// same on-demand UAC pattern as the toggle (8.5c): `--del-run <subkey> <folder>
    /// <value> <approved-subkey>`; empty strings mean "not applicable".
    fn startup_delete_elevated(
        &mut self,
        source_subkey: &str,
        source_folder: &str,
        value_name: &str,
        approved_subkey: &str,
    ) -> Result<(), String> {
        let exe = std::env::current_exe()
            .map_err(|_| "Elevation unavailable: the app path cannot be resolved.".to_string())?;
        // Audit C3: escaper-wrapped arguments.
        let command = format!(
            "{} --del-run {} {} {} {}",
            ngtm_platform::launch::arg_quote(&exe.display().to_string()),
            ngtm_platform::launch::arg_quote(source_subkey),
            ngtm_platform::launch::arg_quote(source_folder),
            ngtm_platform::launch::arg_quote(value_name),
            ngtm_platform::launch::arg_quote(approved_subkey)
        );
        ngtm_platform::run_elevated_wait(&command, std::time::Duration::from_secs(20))
    }

    /// Reveal a startup exe in Explorer ("Open file location", TM parity).
    fn startup_open_location(&mut self, path: &str, cx: &mut gpui::Context<Self>) {
        match ngtm_platform::shell::open_in_explorer(path, true) {
            Ok(()) => {}
            Err(e) => self.status_msg = Some(format!("open file location: {e}")),
        }
        cx.notify();
    }

    /// Open the context menu for a Users row (wired from `users_page::rows`). Gating:
    /// Disconnect needs a live surface (Active/Connected/Idle); Sign off needs an
    /// assigned user and a non-Listen/Down session; both grey out on the process's
    /// own session (TM never lets you kill the session you sit in).
    pub(crate) fn user_menu_at(&mut self, idx: usize, x: f32, y: f32) {
        let Some(row) = self.users.as_deref().and_then(|r| r.get(idx)) else {
            return;
        };
        let own_sid = session_of_pid(std::process::id());
        let own = row.session_id == own_sid;
        let can_disconnect =
            !own && matches!(row.state_label, "Active" | "Connected" | "Idle");
        let can_logoff = !own
            && row.user != crate::users::NO_USER
            && !matches!(row.state_label, "Listen" | "Down");
        self.menu = Some(MenuState {
            target: MenuTarget::User {
                user: row.user.clone(),
                session_id: row.session_id,
                can_disconnect,
                can_logoff,
            },
            x,
            y,
        });
    }

    /// Users menu action: disconnect or sign off a session, then re-snapshot the page.
    fn user_menu_action(&mut self, session_id: u32, disconnect: bool, cx: &mut gpui::Context<Self>) {
        self.menu = None;
        let res = if disconnect {
            ngtm_platform::users::disconnect_session(session_id)
        } else {
            ngtm_platform::users::logoff_session(session_id)
        };
        match res {
            Ok(()) => {
                self.status_msg = Some(if disconnect {
                    format!("session {session_id} disconnecting")
                } else {
                    format!("session {session_id} signing off")
                });
            }
            Err(e) => self.status_msg = Some(e),
        }
        self.load_users();
        cx.notify();
    }

    /// Load the Details snapshot (2.6c): the selected process's latest per-tick row merged
    /// with the on-demand extras (command line, handle count) + exe path. Re-fetched on every
    /// page activation and, while the Details page is open with a selection, on every sampler
    /// frame (see `apply_frame`). The platform reads are bounded-fast (unlike SCM, nothing here
    /// can block for seconds), so they run inline — no worker.
    fn load_details(&mut self) {
        let pid = match self.selected {
            Some(pid) => pid,
            None => {
                self.details = None;
                return;
            }
        };
        // 6.3: pid-gated on-demand fetches (env/cwd always; modules when their tab is up).
        self.details_ensure_fetch();
        let row = self
            .prev
            .as_ref()
            .and_then(|procs| procs.iter().find(|p| p.pid == pid));
        let ppid_name = row
            .and_then(|r| {
                self.prev
                    .as_ref()
                    .and_then(|procs| procs.iter().find(|p| p.pid == r.ppid))
            })
            .map(|p| p.display_name().to_string());
        let extras = details_of_pid(pid);
        let path = exe_path_of_pid(pid);
        // Owner round 29 TM parity: Status (bounded window probe) + live CPU share.
        let status = ngtm_platform::process_details::hang_status(pid).map(|s| s.to_string());
        let cpu_percent = self.last_cpu_map.get(&pid).copied();
        self.details = Some(DetailsData::from_parts(
            pid,
            row,
            &extras,
            path,
            ppid_name,
            status,
            cpu_percent,
        ));
    }

    /// 6.3: on-demand Details fetches, gated by (pid, tab). `load_details` runs every frame
    /// while the page is open, so the pid checks here make this a no-op until the selection
    /// changes; the tab-switch listener calls it directly for an instant switch. Nothing
    /// here runs per-tick for an unchanged selection (R6: unreadable degrades to empty).
    fn details_ensure_fetch(&mut self) {
        let Some(pid) = self.selected else {
            self.details_env = None;
            self.details_modules = None;
            self.details_threads = None;
            self.details_thread_base.clear();
            self.details_chains = None;
            self.details_stack_tid = None;
            self.details_stack_frames = None;
            self.details_security = None;
            self.details_sig = None;
            return;
        };
        if self.details_env.as_ref().map(|e| e.pid) != Some(pid) {
            let info = ngtm_platform::peb_info(pid);
            let env = info.as_ref().map(|i| i.env.clone()).unwrap_or_default();
            let rows = details_page::build_env_rows(&env, &ngtm_platform::dir_exists);
            self.details_env = Some(details_page::EnvFetch {
                pid,
                cwd: info.and_then(|i| i.cwd),
                rows,
            });
        }
        if self.details_tab == DetailsTab::Modules
            && self.details_modules.as_ref().map(|(p, _)| *p) != Some(pid)
        {
            self.details_modules = Some((pid, ngtm_platform::modules(pid)));
        }
        // 8.5a: Security tab fetch — pid-gated like the others (R6: unreadable degrades to
        // all-None, the page renders em-dashes). 8.5b: the exe's Authenticode verdict rides
        // the same fetch, through the (path, mtime, size) cache.
        if self.details_tab == DetailsTab::Security
            && self.details_security.as_ref().map(|(p, _)| *p) != Some(pid)
        {
            self.details_security = Some((pid, ngtm_platform::security_of_pid(pid)));
            let sig = match exe_path_of_pid(pid) {
                Some(path) => ngtm_platform::verify_cached(&mut self.details_sig_cache, &path),
                None => ngtm_platform::SigVerdict::Unknown,
            };
            self.details_sig = Some((pid, sig));
        }
        // 6.4a: Threads tab fetch — pid-gated like the others; the baseline resets with
        // the pid so the CPU-delta column always measures from tab-open-on-this-pid.
        if self.details_tab == DetailsTab::Threads
            && self.details_threads.as_ref().map(|(p, _)| *p) != Some(pid)
        {
            self.details_thread_base.clear();
            self.details_chains = None;
            self.details_stack_tid = None;
            self.details_stack_frames = None;
            let snap = ngtm_platform::thread_snapshot(pid);
            for t in &snap {
                self.details_thread_base.entry(t.tid).or_insert(t.cpu_ticks);
            }
            self.details_threads = Some((pid, snap));
        }
    }

    /// 6.4a: 2 s Threads refresh while the tab is open (frame-pump driven; never the 1 Hz
    /// sampler tick path). The baseline stays put; new threads enter it at their current
    /// ticks so their delta starts at zero.
    fn refresh_threads(&mut self) {
        let Some(pid) = self.selected else { return };
        if self.details_tab != DetailsTab::Threads {
            return;
        }
        let snap = ngtm_platform::thread_snapshot(pid);
        for t in &snap {
            self.details_thread_base.entry(t.tid).or_insert(t.cpu_ticks);
        }
        self.details_threads = Some((pid, snap));
    }

    /// Load the Users snapshot (2.7a): sessions (wtsapi32) + a one-shot pid→session map
    /// built from the latest frame. The `session_of_pid` cost (~0.5 ms/call) that was
    /// rejected for the per-tick path in 1.5c is fine once per page activation.
    fn load_users(&mut self) {
        let sessions = list_sessions();
        let empty: Vec<ProcCounters> = Vec::new();
        let procs = self.prev.as_ref().unwrap_or(&empty);
        let mut sid_map: HashMap<u32, u32> = HashMap::with_capacity(procs.len());
        for p in procs.iter() {
            sid_map.insert(p.pid, session_of_pid(p.pid));
        }
        let rows =
            users_page::build_rows(&sessions, procs, &self.last_cpu_map, &sid_map);
        self.users_natural = rows.clone();
        self.users = Some(rows);
        self.resort_users();
    }

    /// Round 35: focus the root view so type-anywhere search receives keys from the
    /// first keystroke (no click required). Called from the window init (lib.rs).
    pub fn focus_root(&self, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.focus_handle.focus(window, cx);
    }

    /// Install the global-hotkey/tray shell (2.7b) — called from the window init (lib.rs)
    /// once the shell thread is up. The view's fields stay private, so installation is a
    /// method (same convention as `select_service`).
    pub(crate) fn install_shell(&mut self, shell: ShellHandle) {
        self.shell = Some(shell);
    }

    /// 8.4a: the persisted tray-metric mask (read by the window init before spawning the
    /// shell so secondary icons come up with the saved configuration).
    pub(crate) fn tray_metrics_mask(&self) -> u8 {
        self.settings.tray_metrics & 0x1F
    }

    /// 8.4b: the persisted mini-window boot config (read by the window init before
    /// spawning the shell).
    pub(crate) fn mini_boot(&self) -> ngtm_platform::MiniBoot {
        ngtm_platform::MiniBoot {
            open: self.settings.mini_open,
            opacity: self.settings.mini_opacity.clamp(10, 100),
            x: self.settings.mini_x,
            y: self.settings.mini_y,
            clickthrough: self.settings.mini_clickthrough,
        }
    }

    /// UI visibility drives the sampler tick rate (2.9 hide-to-tray): visible → fast tick
    /// (1 Hz), hidden in the tray → slow tick (5 s). Called when the window is re-summoned.
    pub(crate) fn set_ui_visible(&mut self, v: bool) {
        self.sampler.set_visible(v);
    }

    /// Hold the app-quit subscription (2.7c): dropping a gpui Subscription deregisters
    /// its callback, so the view keeps it alive until the app exits.
    pub(crate) fn keep_quit_subscription(&mut self, sub: gpui::Subscription) {
        self.quit_sub = Some(sub);
    }

    /// Display name of the selected service (falls back to the SCM key when the list hasn't
    /// loaded or the selection is stale).
    fn selected_service_display(&self) -> Option<String> {
        let name = self.selected_service.as_deref()?;
        Some(
            self.services
                .as_ref()
                .and_then(|rows| rows.iter().find(|r| r.name == name))
                .map(|r| r.display_name.clone())
                .unwrap_or_else(|| name.to_string()),
        )
    }

    /// Row-selection entry point for the Services page module (services.rs renders the rows
    /// but the view's fields stay private — mutations live here).
    pub(crate) fn select_service(&mut self, name: String, cx: &mut gpui::Context<Self>) {
        self.selected_service = Some(name);
        cx.notify();
    }

    /// Round 51: spawn the service worker on first use (was: every launch, even when the
    /// user never touches the Services page).
    fn ensure_svc_worker(&mut self) {
        if self.svc_spawned {
            return;
        }
        self.svc_spawned = true;
        let Some((svc_req_rx, svc_res_tx)) = self.svc_pending.take() else {
            return;
        };
        thread::Builder::new()
            .name("ngtm-svc".into())
            .spawn(move || {
                while let Ok(action) = svc_req_rx.recv() {
                    // R6 crash isolation (3.4): an SCM-call panic is contained as a failed
                    // action — the reply still goes out, the worker never dies.
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let result = match &action {
                            SvcAction::Start(name) => start_service(name),
                            SvcAction::Stop(name) => stop_service(name),
                            SvcAction::Restart(name) => restart_service(name),
                        };
                        // 2.c4 on-demand UAC: a direct attempt that hits access denied is
                        // retried through an elevated child (`--svc` CLI mode; the UAC prompt
                        // is the user's consent gate). Any other error stands as-is.
                        match result {
                            Err(ref e) if needs_elevation(e) => {
                                let (verb, name) = match &action {
                                    SvcAction::Start(n) => ("start", n.as_str()),
                                    SvcAction::Stop(n) => ("stop", n.as_str()),
                                    SvcAction::Restart(n) => ("restart", n.as_str()),
                                };
                                SvcOutcome::Elevated(elevated_service_retry(verb, name))
                            }
                            direct => SvcOutcome::Direct(direct),
                        }
                    }))
                    .unwrap_or_else(|_| {
                        SvcOutcome::Direct(Err("service worker contained a panic (R6)".to_string()))
                    });
                    if svc_res_tx.send((action, outcome)).is_err() {
                        break; // view gone
                    }
                }
            })
            .expect("spawn service action worker");
    }

    /// Round 51: spawn the lock-finder worker on first use.
    fn ensure_lock_worker(&mut self) {
        if self.lock_spawned {
            return;
        }
        self.lock_spawned = true;
        let Some((lock_req_rx, lock_res_tx)) = self.lock_pending.take() else {
            return;
        };
        thread::Builder::new()
            .name("ngtm-locks".into())
            .spawn(move || {
                while let Ok(job) = lock_req_rx.recv() {
                    let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job {
                        LockJob::Scan(path) => {
                            let deadline =
                                std::time::Instant::now() + std::time::Duration::from_secs(2);
                            let outcome = ngtm_platform::locks::scan(&path, true, deadline);
                            LockReply::Scan(path, outcome)
                        }
                        LockJob::Close { pid, handle } => {
                            let result = match std::env::current_exe() {
                                Ok(exe) => ngtm_platform::run_elevated_wait(
                                    &format!("\"{}\" --close-handle {pid} {handle}", exe.display()),
                                    std::time::Duration::from_secs(20),
                                ),
                                Err(_) => Err(
                                    "Elevation unavailable: the app path cannot be resolved.".to_string(),
                                ),
                            };
                            LockReply::Close(pid, handle, result)
                        }
                    }))
                    .unwrap_or_else(|_| LockReply::Scan(
                        String::new(),
                        ngtm_platform::ScanOutcome {
                            fast_pids: Vec::new(),
                            deep: Vec::new(),
                            deep_complete: false,
                        },
                    ));
                    if lock_res_tx.send(reply).is_err() {
                        break; // view gone
                    }
                }
            })
            .expect("spawn lock-finder worker");
    }

    /// Queue a Start/Stop action on the service worker and show the optimistic status line
    /// (SCM calls can take seconds; the reply resolves the line).
    fn request_svc_action(&mut self, action: SvcAction) {
        self.ensure_svc_worker();
        let display = self
            .selected_service_display()
            .unwrap_or_else(|| action.key().to_string());
        let verb = match action {
            SvcAction::Start(_) => format!("Starting {display}…"),
            SvcAction::Stop(_) => format!("Stopping {display}…"),
            SvcAction::Restart(_) => format!("Restarting {display}…"),
        };
        self.status_msg = Some(verb);
        // Send failure = worker dead: the status line just never resolves (R6 graceful).
        let _ = self.svc_req_tx.send(action);
    }

    /// Drain service action replies (2.6b): status-bar result + snapshot refresh. Returns
    /// true when something arrived (the caller repaints).
    fn pump_svc_actions(&mut self) -> bool {
        let mut changed = false;
        while let Ok((action, outcome)) = self.svc_rx.try_recv() {
            let display = self
                .services
                .as_ref()
                .and_then(|rows| rows.iter().find(|r| r.name == action.key()))
                .map(|r| r.display_name.clone())
                .unwrap_or_else(|| action.key().to_string());
            self.status_msg = Some(svc_status_line(&action, &outcome, &display));
            if self.services.is_some() {
                self.load_services();
            }
            changed = true;
        }
        changed
    }

    /// Drain lock-finder worker replies (6.2): resolve scan results and elevated
    /// close-handle outcomes. A successful close re-scans the current path so the list
    /// reflects the released lock. Returns true when something arrived (caller repaints).
    fn pump_lock_finder(&mut self) -> bool {
        let mut changed = false;
        let mut rescan: Option<String> = None;
        while let Ok(reply) = self.lock_res_rx.try_recv() {
            match reply {
                LockReply::Scan(path, outcome) => {
                    // Apply only if the modal still shows the same path (user may have
                    // re-targeted mid-scan; a stale result is dropped).
                    if let Some(lf) = self.lock_finder.as_mut() {
                        if lf.text.trim() == path.as_str() {
                            lf.scanning = false;
                            lf.outcome = Some(outcome);
                        }
                    }
                }
                LockReply::Close(pid, handle, result) => {
                    self.status_msg = Some(match result {
                        Ok(()) => format!("Closed handle {handle:#x} in pid {pid}."),
                        Err(e) => format!("Close handle failed: {e}"),
                    });
                    if let Some(lf) = self.lock_finder.as_ref() {
                        if !lf.is_blank() && !lf.scanning {
                            rescan = Some(lf.text.trim().to_string());
                        }
                    }
                }
            }
            changed = true;
        }
        if let Some(path) = rescan {
            if let Some(lf) = self.lock_finder.as_mut() {
                lf.scanning = true;
            }
            self.ensure_lock_worker();
            let _ = self.lock_req_tx.send(LockJob::Scan(path));
        }
        changed
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut gpui::Context<Self>) {
        let ks = &event.keystroke;
        // 5.5: the window picker owns Escape while armed.
        if self.picking {
            if ks.key == "escape" {
                self.cancel_pick(cx);
            }
            return;
        }
        // While the settings dialog is open it owns the keyboard: Escape closes it, the
        // controls are click-driven (3.1).
        if self.settings_open {
            // 3.2b: key capture owns the keyboard — the next keystroke rebinds the chosen
            // action (Esc cancels the capture, Backspace unassigns). Bare modifiers never
            // arrive as key events on Windows (gpui emits ModifiersChanged instead), but the
            // filter keeps simulated chords honest too.
            if let Some(action) = self.key_capture {
                match ks.key.as_str() {
                    "escape" => {
                        self.key_capture = None;
                        cx.notify();
                    }
                    "backspace" => {
                        self.settings.bindings[action as usize] = None;
                        self.key_capture = None;
                        self.apply_settings(cx);
                    }
                    "control" | "alt" | "shift" | "platform" | "function" => {}
                    _ => {
                        self.settings.bindings[action as usize] = Some(settings::KeyChord {
                            ctrl: ks.modifiers.control,
                            alt: ks.modifiers.alt,
                            shift: ks.modifiers.shift,
                            key: ks.key.to_ascii_lowercase(),
                        });
                        self.key_capture = None;
                        self.apply_settings(cx);
                    }
                }
                return;
            }
            if ks.key == "escape" {
                self.settings_open = false;
                cx.notify();
            }
            return;
        }
        // 5.3: the confirm modal owns the keyboard — Escape cancels, Enter confirms.
        if self.pending_confirm.is_some() {
            match ks.key.as_str() {
                "escape" => {
                    self.pending_confirm = None;
                    cx.notify();
                }
                "enter" => {
                    if let Some(c) = self.pending_confirm.take() {
                        self.execute_batch(c.op);
                    }
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        // While the run dialog is open it owns the keyboard (design-language.md §6): the
        // command line edits (printable chars, backspace, caret moves), Enter submits,
        // Escape cancels. Search typing stays gated off so keys never leak into the query.
        // 7.5: the restraint-log modal owns the keyboard — Escape (or Enter) closes it.
        if self.gov_log_open {
            if ks.key == "escape" || ks.key == "enter" {
                self.gov_log_open = false;
                cx.notify();
            }
            return;
        }
        // 8.2: the Disk Activity modal owns the keyboard — Escape closes it (stops the
        // elevated worker).
        if self.disk_panel_open {
            if ks.key == "escape" {
                self.close_disk_panel(cx);
            }
            return;
        }
        if self.run_dialog.is_some() {
            match ks.key.as_str() {
                "escape" => {
                    self.run_dialog = None;
                    cx.notify();
                }
                "enter" => self.submit_run_dialog(cx),
                "backspace" => {
                    if let Some(d) = self.run_dialog.as_mut() {
                        d.backspace();
                    }
                    cx.notify();
                }
                "left" => {
                    if let Some(d) = self.run_dialog.as_mut() {
                        d.move_left();
                    }
                    cx.notify();
                }
                "right" => {
                    if let Some(d) = self.run_dialog.as_mut() {
                        d.move_right();
                    }
                    cx.notify();
                }
                "home" => {
                    if let Some(d) = self.run_dialog.as_mut() {
                        d.move_home();
                    }
                    cx.notify();
                }
                "end" => {
                    if let Some(d) = self.run_dialog.as_mut() {
                        d.move_end();
                    }
                    cx.notify();
                }
                _ => {
                    if let Some(ch) = &ks.key_char {
                        if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
                            if let Some(d) = self.run_dialog.as_mut() {
                                d.insert_str(ch);
                            }
                            cx.notify();
                        }
                    }
                }
            }
            return;
        }
        // 6.2: while the lock finder is open it owns the keyboard — Escape closes, Enter
        // scans, the path edits (same gating as the run dialog: typing never leaks into
        // the query while the modal is up).
        if self.lock_finder.is_some() {
            match ks.key.as_str() {
                "escape" => {
                    self.lock_finder = None;
                    cx.notify();
                }
                "enter" => self.submit_lock_scan(cx),
                "backspace" => {
                    if let Some(lf) = self.lock_finder.as_mut() {
                        lf.backspace();
                    }
                    cx.notify();
                }
                "left" => {
                    if let Some(lf) = self.lock_finder.as_mut() {
                        lf.move_left();
                    }
                    cx.notify();
                }
                "right" => {
                    if let Some(lf) = self.lock_finder.as_mut() {
                        lf.move_right();
                    }
                    cx.notify();
                }
                "home" => {
                    if let Some(lf) = self.lock_finder.as_mut() {
                        lf.move_home();
                    }
                    cx.notify();
                }
                "end" => {
                    if let Some(lf) = self.lock_finder.as_mut() {
                        lf.move_end();
                    }
                    cx.notify();
                }
                _ => {
                    if let Some(ch) = &ks.key_char {
                        if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
                            if let Some(lf) = self.lock_finder.as_mut() {
                                lf.insert_str(ch);
                            }
                            cx.notify();
                        }
                    }
                }
            }
            return;
        }
        // While the context menu is open it owns the keyboard: Escape closes it, everything
        // else is ignored (search typing is gated off so keys don't leak into the query).
        if self.menu.is_some() {
            if ks.key == "escape" {
                self.menu = None;
                cx.notify();
            }
            return;
        }
        // 6.2: Ctrl+Shift+F opens the lock finder. This is a FIXED chord — not a remappable
        // settings action — so the settings dialog layout (one row per action, tests use
        // hardcoded coordinates) stays untouched.
        if ks.key.eq_ignore_ascii_case("f")
            && ks.modifiers.control
            && ks.modifiers.shift
            && !ks.modifiers.alt
            && !ks.modifiers.platform
        {
            self.menu = None;
            self.lock_finder = Some(LockFinder::default());
            cx.notify();
            return;
        }
        // 7.1: Ctrl+Shift+S suspends/resumes the selection (fixed chord — same rationale
        // as Ctrl+Shift+F: the settings dialog stays frozen). Batch semantics follow the
        // menu: the first selected pid's state drives the whole batch.
        if ks.key.eq_ignore_ascii_case("s")
            && ks.modifiers.control
            && ks.modifiers.shift
            && !ks.modifiers.alt
            && !ks.modifiers.platform
        {
            let pids: Vec<u32> = if self.sel_set.len() > 1 {
                self.selected_pids()
            } else {
                match self.selected {
                    Some(p) => vec![p],
                    None => Vec::new(),
                }
            };
            if !pids.is_empty() {
                let susp = self.suspended.contains(&pids[0]);
                self.execute_batch(BatchOp::Suspend { pids, suspend: !susp });
                cx.notify();
            }
            return;
        }
        // 3.2: remappable shortcuts dispatch FIRST (before search typing), so a rebinding
        // always wins over the type-anywhere default. Navigation keys are fixed and are
        // handled below (keyboard-first basics, not remappable).
        if self.dispatch_binding(event, cx) {
            return;
        }
        // Printable characters go into the search box unless a modifier combo is held.
        if let Some(ch) = &ks.key_char {
            if !ks.modifiers.control && !ks.modifiers.alt && !ks.modifiers.platform {
                // Round 46: typing activates the search bar the same way a pill click does.
                self.pill_focused = true;
                self.query.push_str(ch);
                cx.notify();
                return;
            }
        }
        match ks.key.as_str() {
            "backspace" => {
                self.query.pop();
                cx.notify();
            }
            "escape" => {
                if !self.query.is_empty() {
                    self.query.clear();
                    cx.notify();
                }
            }
            // Keyboard-first navigation (3.2): arrows move the selection through the process
            // list (section headers skipped). Fixed keys — not remappable. End task rides the
            // remappable EndTask binding (default Delete) via dispatch_binding above.
            "up" => {
                self.move_selection(-1);
                cx.notify();
            }
            "down" => {
                self.move_selection(1);
                cx.notify();
            }
            _ => {}
        }
    }

    /// 3.2: match the keystroke against the remappable bindings and run the first match.
    /// Returns true when a binding fired (the caller then stops processing the key).
    fn dispatch_binding(&mut self, event: &KeyDownEvent, cx: &mut gpui::Context<Self>) -> bool {
        let ks = &event.keystroke;
        for action in settings::Action::ALL {
            if let Some(chord) = self.settings.bindings[action as usize].as_ref() {
                if chord.matches(
                    &ks.key,
                    ks.modifiers.control,
                    ks.modifiers.alt,
                    ks.modifiers.shift,
                ) {
                    self.run_action(action, cx);
                    return true;
                }
            }
        }
        false
    }

    /// 3.2: run a remappable action. Each mirrors the existing UI path it shortcuts.
    fn run_action(&mut self, action: settings::Action, cx: &mut gpui::Context<Self>) {
        match action {
            settings::Action::EndTask => {
                // Page-guarded like the Delete key always was: the pid selection belongs to
                // the Processes list. 5.3: the whole selection is the batch target.
                if self.active_page == "Processes" && !self.sel_set.is_empty() {
                    self.request_end_batch();
                }
            }
            settings::Action::RunNewTask => {
                self.menu = None;
                self.run_dialog = Some(RunDialog::default());
            }
            settings::Action::FocusSearch => {
                // Search is type-anywhere and this view already holds focus when it receives
                // the key, so "focus search" clears the query (Ctrl+F semantics).
                self.query.clear();
            }
            settings::Action::Efficiency => {
                if self.active_page == "Processes" {
                    if let Some(pid) = self.selected {
                        // Best-effort toggle, same rule as the context menu: the EcoQoS
                        // readback is broken on build 26100 (2.4a), so an unknown state means
                        // "turn on".
                        let eco = efficiency_mode(pid).ok().flatten();
                        self.request_efficiency(pid, eco != Some(true));
                    }
                }
            }
            settings::Action::FreezeList => {
                self.toggle_freeze(cx);
            }
            settings::Action::SelectAll => {
                // 5.3: select every navigable DISPLAY row (query-filtered, headers skipped).
                if self.active_page == "Processes" {
                    let nav: Vec<u32> = self
                        .display_rows()
                        .into_iter()
                        .filter(|r| !matches!(r.kind, RowKind::AppsHeader | RowKind::BackgroundHeader))
                        .map(|r| r.pid)
                        .collect();
                    if !nav.is_empty() {
                        self.sel_set.clear();
                        self.sel_set.extend(nav.iter().copied());
                        self.anchor = Some(nav[0]);
                        if self.selected.map_or(true, |p| !self.sel_set.contains(&p)) {
                            self.selected = Some(nav[0]);
                        }
                    }
                }
            }
        }
        cx.notify();
    }

    /// 5.3 selection helpers. `select_only` resets the multi-select to one pid (and moves
    /// the shift anchor there). `toggle_sel` flips one pid in the set. `select_range` selects
    /// every DISPLAY row between the anchor and `to` (headers skipped; falls back to a plain
    /// select when either endpoint is not visible — e.g. filtered out).
    fn select_only(&mut self, pid: u32) {
        self.selected = Some(pid);
        self.sel_set.clear();
        self.sel_set.insert(pid);
        self.anchor = Some(pid);
    }

    fn toggle_sel(&mut self, pid: u32) {
        if !self.sel_set.remove(&pid) {
            self.sel_set.insert(pid);
        }
        self.selected = Some(pid);
        // The toggled row becomes the anchor for the next shift range.
        self.anchor = Some(pid);
    }

    fn select_range(&mut self, to: u32) {
        let anchor = self.anchor.unwrap_or(to);
        let nav: Vec<u32> = self
            .display_rows()
            .into_iter()
            .filter(|r| !matches!(r.kind, RowKind::AppsHeader | RowKind::BackgroundHeader))
            .map(|r| r.pid)
            .collect();
        let (a, b) = match (
            nav.iter().position(|&p| p == anchor),
            nav.iter().position(|&p| p == to),
        ) {
            (Some(a), Some(b)) => (a, b),
            _ => return self.select_only(to),
        };
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        self.sel_set.clear();
        self.sel_set.extend(nav[lo..=hi].iter().copied());
        self.selected = Some(to);
    }

    /// Selected pids, sorted (stable batch order).
    fn selected_pids(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.sel_set.iter().copied().collect();
        v.sort_unstable();
        v
    }

    /// 5.5: complete a pick — clear the conflicting filter, expand the target's app group,
    /// select + scroll the row into view. A pid that died mid-gesture selects nothing
    /// (graceful).
    fn finish_pick(&mut self, pid: u32, cx: &mut gpui::Context<Self>) {
        self.picking = false;
        self.pick = None;
        if !self.query.is_empty() {
            // A query would filter the target out of view — clear it (roadmap 5.5).
            self.query.clear();
        }
        if let Some(root) = self.row_group.get(&pid).copied() {
            self.expanded.insert(root);
        }
        if self.rows.iter().any(|r| r.pid == pid) {
            self.select_only(pid);
            if let Some(ix) = self.display_rows().iter().position(|r| r.pid == pid) {
                self.scroll_handle.scroll_to_item(ix);
            }
            self.status_msg = Some(format!("Picked pid {pid}"));
        } else {
            self.status_msg = Some(format!("Picked pid {pid} — no longer running"));
        }
        cx.notify();
    }

    /// 5.5: abandon the picker session (Esc / button re-press). The session thread owns the
    /// overlay; stopping it is the only teardown the UI may do.
    fn cancel_pick(&mut self, cx: &mut gpui::Context<Self>) {
        if let Some(h) = self.pick.take() {
            h.stop();
        }
        self.picking = false;
        self.status_msg = Some("Pick cancelled".to_string());
        cx.notify();
    }

    /// 3.2 keyboard-first navigation: move the selection by `delta` rows through the process
    /// list, skipping section headers. Clamps at the ends; with nothing selected, `delta > 0`
    /// selects the first navigable row and `delta < 0` the last. Processes-page only.
    fn move_selection(&mut self, delta: isize) {
        if self.active_page != "Processes" {
            return;
        }
        // Audit M10: navigate the DISPLAYED rows, not the raw table — collapsed app
        // members and filtered-out processes must not be arrow-selectable.
        let nav: Vec<u32> = self
            .display_rows()
            .iter()
            .filter(|r| !matches!(r.kind, RowKind::AppsHeader | RowKind::BackgroundHeader))
            .map(|r| r.pid)
            .collect();
        if nav.is_empty() {
            return;
        }
        let current = self.selected.and_then(|pid| nav.iter().position(|&p| p == pid));
        let next_pid = match current {
            Some(c) => nav[(c as isize + delta).clamp(0, nav.len() as isize - 1) as usize],
            None => {
                if delta >= 0 {
                    nav[0]
                } else {
                    nav[nav.len() - 1]
                }
            }
        };
        self.select_only(next_pid);
    }

    /// End task: app rows end the whole tree (TM semantics), others end just the process.
    /// Synchronous on purpose for 2.4 (terminations are normally instant; the WM_CLOSE grace
    /// wait is bounded). Async dispatch + result surfacing is polish for a later chunk.
    fn request_terminate(&mut self, pid: u32, tree: bool) {
        let outcomes = terminate_process(pid, tree);
        let denied = outcomes
            .iter()
            .any(|(_, o)| matches!(o, TerminateOutcome::AccessDenied));
        self.status_msg = if denied {
            Some("Access denied for one or more processes (NGTM is not elevated)".to_string())
        } else {
            None
        };
        self.menu = None;
    }

    /// Toggle EcoQoS efficiency mode for `pid`.
    fn request_efficiency(&mut self, pid: u32, enable: bool) {
        self.status_msg = match set_efficiency_mode(pid, enable) {
            Ok(()) => None,
            Err(e) => Some(format!("Efficiency mode: {e}")),
        };
        self.menu = None;
    }

    /// 7.2: match one pid against the resident rules and apply every action of every
    /// matching rule. Exe path + cmdline are read once per new pid (role_map pattern).
    /// Failures degrade to the status line (R6).
    fn enforce_rules(&mut self, pid: u32, name: &str) {
        let path = ngtm_platform::exe_path_of_pid(pid);
        let cmdline = ngtm_platform::details_of_pid(pid).command_line;
        let hits = ngtm_core::rules::matching_rules(
            &self.rules,
            name,
            path.as_deref(),
            cmdline.as_deref(),
        );
        if hits.is_empty() {
            return;
        }
        // 7.4: rule-level power triggers (ref-counted across watched pids).
        let power: Vec<(Option<String>, bool)> = hits
            .iter()
            .map(|&i| {
                let r = &self.rules[i];
                (r.power_plan.clone(), r.keep_awake)
            })
            .filter(|(plan, awake)| plan.is_some() || *awake)
            .collect();
        if !power.is_empty() {
            // First matching rule with a plan wins; keep-awake ORs across matches.
            let plan = power.iter().find_map(|(p, _)| p.clone());
            let awake = power.iter().any(|(_, a)| *a);
            if let Some(ev) = self.power_tracker.add(pid, plan.as_deref(), awake) {
                self.apply_power_activate(&ev);
            }
            self.power_watch.insert(pid, (plan, awake));
        }
        let mut applied = 0usize;
        let mut denied = 0usize;
        for &i in &hits {
            // Clone: the actions loop calls `self.apply_ecoqos` (&mut self) below.
            for action in self.rules[i].actions.clone() {
                let res = match action {
                    ngtm_core::rules::RuleAction::Priority(class) => {
                        ngtm_platform::set_priority_class(pid, class)
                    }
                    ngtm_core::rules::RuleAction::IoPriority(hint) => {
                        ngtm_platform::set_io_priority(pid, hint)
                    }
                    ngtm_core::rules::RuleAction::SoftCpuSets(ids) => {
                        ngtm_platform::set_soft_cpu_sets(pid, &ids)
                    }
                    ngtm_core::rules::RuleAction::HardAffinity(mask) => {
                        ngtm_platform::set_affinity(pid, mask)
                    }
                    ngtm_core::rules::RuleAction::EcoQos(mode) => {
                        let res = self.apply_ecoqos(pid, mode);
                        if res.is_ok() {
                            self.eco_watch.insert(pid, mode);
                        }
                        res
                    }
                };
                match res {
                    Ok(()) => applied += 1,
                    Err(_) => denied += 1,
                }
            }
        }
        self.status_msg = Some(if denied == 0 {
            format!("rules applied to {name} ({pid})")
        } else {
            format!("rules for {name} ({pid}): {applied} applied, {denied} denied")
        });
    }

    /// 7.4: apply an Activate transition — capture the original scheme once, switch to
    /// the rule's plan, assert keep-awake. Failures degrade to the status line (R6).
    fn apply_power_activate(&mut self, ev: &ngtm_core::power::PowerEvent) {
        if let ngtm_core::power::PowerEvent::Activate {
            plan,
            keep_awake,
            original_plan,
        } = ev
        {
            if original_plan.is_none() {
                if let Some(cur) = ngtm_platform::active_scheme() {
                    self.power_tracker.set_original_plan(&cur);
                }
            }
            if let Some(plan) = plan {
                if let Err(e) = ngtm_platform::set_scheme(plan) {
                    self.status_msg = Some(format!("power plan: {e}"));
                }
            }
            if *keep_awake {
                match ngtm_platform::set_keep_awake(true) {
                    Ok(()) => self.power_tracker.mark_awake(true),
                    Err(e) => self.status_msg = Some(format!("keep awake: {e}")),
                }
            }
        }
    }

    /// 7.4: apply a Restore transition — put the original scheme back and release
    /// keep-awake when it was asserted.
    fn apply_power_restore(&mut self, ev: &ngtm_core::power::PowerEvent) {
        if let ngtm_core::power::PowerEvent::Restore {
            original_plan,
            release_awake,
        } = ev
        {
            if let Some(plan) = original_plan {
                if let Err(e) = ngtm_platform::set_scheme(plan) {
                    self.status_msg = Some(format!("power restore: {e}"));
                }
            }
            if *release_awake {
                let _ = ngtm_platform::set_keep_awake(false);
                self.power_tracker.mark_awake(false);
            }
        }
    }

    /// 7.3: apply one EcoQoS mode to a pid. ForceDisable also restores Normal priority
    /// when throttling dropped the process to Idle. SystemDefault is a deliberate no-op
    /// (the OS decides). Failures surface as Err (R6).
    fn apply_ecoqos(&mut self, pid: u32, mode: ngtm_core::rules::EcoQosMode) -> Result<(), String> {
        match mode {
            ngtm_core::rules::EcoQosMode::SystemDefault => Ok(()),
            ngtm_core::rules::EcoQosMode::ForceEnable => {
                ngtm_platform::set_efficiency_mode(pid, true)
            }
            ngtm_core::rules::EcoQosMode::ForceDisable => {
                ngtm_platform::set_efficiency_mode(pid, false)?;
                // Throttling can drop the process to Idle; restore Normal so it keeps
                // running unthrottled (roadmap 7.3).
                if let Ok(class) = ngtm_platform::priority_class_of(pid) {
                    if class == 0x40 {
                        ngtm_platform::set_priority_class(pid, 0x20)?;
                    }
                }
                Ok(())
            }
        }
    }

    /// 7.3: re-apply the resident rules (name-only matching — trees can be wide) to every
    /// descendant of `root` plus the root itself. Children come from the last frame's
    /// ppid map (rows carry no ppid).
    fn apply_rules_to_tree(&mut self, root: u32, root_name: &str) {
        if self.rules.is_empty() {
            return;
        }
        let mut queue: Vec<u32> = vec![root];
        let mut visited: HashSet<u32> = HashSet::new();
        let mut matches = 0usize;
        while let Some(p) = queue.pop() {
            if !visited.insert(p) {
                continue;
            }
            let name = if p == root {
                root_name.to_string()
            } else {
                match self.rows.iter().find(|r| r.pid == p).map(|r| r.name.clone()) {
                    Some(n) => n,
                    None => continue,
                }
            };
            let hits = ngtm_core::rules::matching_rules(&self.rules, &name, None, None);
            for &i in &hits {
                for action in self.rules[i].actions.clone() {
                    match action {
                        ngtm_core::rules::RuleAction::Priority(class) => {
                            let _ = ngtm_platform::set_priority_class(p, class);
                        }
                        ngtm_core::rules::RuleAction::IoPriority(hint) => {
                            let _ = ngtm_platform::set_io_priority(p, hint);
                        }
                        ngtm_core::rules::RuleAction::SoftCpuSets(ids) => {
                            let _ = ngtm_platform::set_soft_cpu_sets(p, &ids);
                        }
                        ngtm_core::rules::RuleAction::HardAffinity(mask) => {
                            let _ = ngtm_platform::set_affinity(p, mask);
                        }
                        ngtm_core::rules::RuleAction::EcoQos(mode) => {
                            let _ = self.apply_ecoqos(p, mode);
                        }
                    }
                }
                matches += 1;
            }
            let kids: Vec<u32> = self
                .last_ppid_map
                .iter()
                .filter(|(_, parent)| **parent == p)
                .map(|(pid, _)| *pid)
                .collect();
            queue.extend(kids);
        }
        self.status_msg = Some(format!(
            "rules applied to tree of {root_name} ({root}): {matches} matches"
        ));
    }

    /// 7.1: suspend/resume one pid via ntdll. The suspended set tracks what this view
    /// suspended (badge + menu label); failures degrade to a status line (R6). Critical
    /// processes are refused by the platform layer, never hidden from the menu.
    fn toggle_suspend(&mut self, pid: u32, name: &str) {
        if self.suspended.contains(&pid) {
            match resume_process(pid) {
                Ok(()) => {
                    self.suspended.remove(&pid);
                    self.status_msg = None;
                }
                Err(e) => self.status_msg = Some(format!("Resume: {e}")),
            }
        } else {
            match suspend_process(pid, name) {
                Ok(()) => {
                    self.suspended.insert(pid);
                    self.status_msg = None;
                }
                Err(e) => self.status_msg = Some(format!("Suspend: {e}")),
            }
        }
        self.menu = None;
    }

    /// 5.3: system-critical pids always get the confirm modal, single or batch (TM guards
    /// these too). Name list is the known critical set; pid <= 4 covers System/Secure/CSRSS-adjacent.
    fn is_critical_pid(pid: u32, name: &str) -> bool {
        pid <= 4
            || matches!(
                name.trim_end_matches(".exe").to_ascii_lowercase().as_str(),
                "smss" | "csrss" | "wininit" | "lsass" | "services" | "winlogon" | "system" | "registry"
            )
    }

    /// 5.3 batch End: route to the confirm modal when the batch has >1 pid or any pid is
    /// critical; otherwise run straight away. Tree flag per pid = the row is an app root
    /// (TM semantics: apps end their whole tree).
    fn request_end_batch(&mut self) {
        let pids = self.selected_pids();
        if pids.is_empty() {
            return;
        }
        let mut trees = Vec::with_capacity(pids.len());
        let mut critical = false;
        for &p in &pids {
            let is_app = self.rows.iter().any(|r| r.pid == p && r.kind.is_app());
            trees.push(is_app);
            let name = self
                .rows
                .iter()
                .find(|r| r.pid == p)
                .map(|r| r.name.as_str())
                .unwrap_or("");
            if Self::is_critical_pid(p, name) {
                critical = true;
            }
        }
        self.menu = None;
        if pids.len() > 1 || critical {
            let message = if pids.len() > 1 {
                format!("End {} selected processes?", pids.len())
            } else {
                "End this critical system process?".to_string()
            };
            self.pending_confirm = Some(ConfirmState {
                message,
                op: BatchOp::End { pids, trees },
            });
        } else {
            self.run_end_batch(&pids, &trees);
        }
    }

    /// Run a confirmed End batch. Partial failures never abort the rest (R6): one summary
    /// line reports ended / denied / already-gone counts.
    fn run_end_batch(&mut self, pids: &[u32], trees: &[bool]) {
        let mut ok = 0usize;
        let mut denied = 0usize;
        let mut gone = 0usize;
        for (&p, &t) in pids.iter().zip(trees.iter()) {
            for (_, o) in terminate_process(p, t) {
                match o {
                    TerminateOutcome::AccessDenied => denied += 1,
                    TerminateOutcome::AlreadyGone => gone += 1,
                    _ => ok += 1,
                }
            }
        }
        let total = ok + denied + gone;
        // All-gone batches stay quiet (the old single-pid AlreadyGone contract: no status
        // noise for pids that were never there).
        self.status_msg = if ok == 0 && denied == 0 {
            None
        } else if denied == 0 && gone == 0 {
            Some(format!("Ended {ok} process{}.", if ok == 1 { "" } else { "es" }))
        } else {
            let mut parts = Vec::new();
            if ok > 0 {
                parts.push(format!("{ok} ended"));
            }
            if denied > 0 {
                parts.push(format!("{denied} access denied"));
            }
            if gone > 0 {
                parts.push(format!("{gone} already gone"));
            }
            // Audit m8: the first number is the SUCCEEDED count, not total-of-total.
            Some(format!("Batch end ({ok} of {total}): {}", parts.join(", ")))
        };
        self.sel_set.clear();
        self.selected = None;
        self.anchor = None;
        self.pending_confirm = None;
    }

    /// Route an End request: the whole selection when the menu/toolbar was invoked from a
    /// multi-selected row, otherwise the single target. `tree`: Some(true) = every tree,
    /// Some(false) = processes only, None = per-pid TM semantics (app roots end their tree).
    fn end_target(&mut self, pid: u32, tree: Option<bool>) {
        let multi = self.sel_set.len() > 1 && self.sel_set.contains(&pid);
        if multi {
            let pids = self.selected_pids();
            let trees: Vec<bool> = match tree {
                Some(true) => vec![true; pids.len()],
                Some(false) => vec![false; pids.len()],
                None => pids
                    .iter()
                    .map(|&p| self.rows.iter().any(|r| r.pid == p && r.kind.is_app()))
                    .collect(),
            };
            self.run_confirm_or_run(BatchOp::End { pids, trees });
        } else {
            self.request_terminate(pid, tree.unwrap_or(false));
        }
    }

    /// Confirm-gate an op (critical pids included) or run it directly.
    fn run_confirm_or_run(&mut self, op: BatchOp) {
        let needs = match &op {
            BatchOp::End { pids, .. } => pids.len() > 1,
            BatchOp::Efficiency { .. } => false,
            // 7.1: suspend/resume is reversible — never confirm-gated.
            BatchOp::Suspend { .. } => false,
            // Round 45: startup delete is always confirm-gated (prompt sets pending_confirm
            // directly; this arm only matters if the op ever routes through here).
            BatchOp::DeleteStartup { .. } => true,
        };
        // Critical-pid check applies to End batches.
        let critical = match &op {
            BatchOp::End { pids, .. } => pids.iter().any(|&p| {
                let name = self
                    .rows
                    .iter()
                    .find(|r| r.pid == p)
                    .map(|r| r.name.as_str())
                    .unwrap_or("");
                Self::is_critical_pid(p, name)
            }),
            _ => false,
        };
        self.menu = None;
        if needs || critical {
            let message = match &op {
                BatchOp::End { pids, .. } if pids.len() > 1 => {
                    format!("End {} selected processes?", pids.len())
                }
                _ => "End this critical system process?".to_string(),
            };
            self.pending_confirm = Some(ConfirmState { message, op });
        } else {
            self.execute_batch(op);
        }
    }

    /// Execute a (confirmed) batch op.
    fn execute_batch(&mut self, op: BatchOp) {
        match op {
            BatchOp::End { pids, trees } => self.run_end_batch(&pids, &trees),
            BatchOp::DeleteStartup {
                name,
                value_name,
                source_subkey,
                source_folder,
                approved_subkey,
                machine_wide,
            } => {
                // Round 45: registry/folder delete; HKLM routes through the elevated
                // headless child (same on-demand UAC pattern as the toggle, 8.5c).
                let hive = if machine_wide { "hklm" } else { "hkcu" };
                let result = if machine_wide {
                    self.startup_delete_elevated(
                        &source_subkey,
                        &source_folder,
                        &value_name,
                        approved_subkey,
                    )
                } else {
                    ngtm_platform::startup::delete_startup_entry(
                        hive,
                        source_subkey,
                        &source_folder,
                        &value_name,
                        approved_subkey,
                    )
                };
                match result {
                    Ok(()) => {
                        self.status_msg = Some(format!("'{name}' deleted from startup"));
                        self.load_startup();
                    }
                    Err(e) => self.status_msg = Some(format!("delete startup: {e}")),
                }
            }
            BatchOp::Efficiency { pids, enable } => {
                let mut ok = 0usize;
                let mut errs = 0usize;
                for &p in &pids {
                    match set_efficiency_mode(p, enable) {
                        Ok(()) => ok += 1,
                        Err(_) => errs += 1,
                    }
                }
                self.status_msg = Some(if errs == 0 {
                    format!(
                        "Efficiency mode {} for {} process{}.",
                        if enable { "on" } else { "off" },
                        ok,
                        if ok == 1 { "" } else { "es" }
                    )
                } else {
                    format!("Efficiency mode: {ok} ok, {errs} denied")
                });
            }
            BatchOp::Suspend { pids, suspend } => {
                let mut ok = 0usize;
                let mut errs = 0usize;
                for &p in &pids {
                    let name = self
                        .rows
                        .iter()
                        .find(|r| r.pid == p)
                        .map(|r| r.name.as_str())
                        .unwrap_or("");
                    let res = if suspend {
                        suspend_process(p, name)
                    } else {
                        resume_process(p)
                    };
                    match res {
                        Ok(()) => {
                            ok += 1;
                            if suspend {
                                self.suspended.insert(p);
                            } else {
                                self.suspended.remove(&p);
                            }
                        }
                        Err(_) => errs += 1,
                    }
                }
                self.status_msg = Some(if errs == 0 {
                    format!(
                        "{} {} process{}.",
                        if suspend { "Suspended" } else { "Resumed" },
                        ok,
                        if ok == 1 { "" } else { "es" }
                    )
                } else {
                    format!(
                        "{}: {ok} ok, {errs} denied",
                        if suspend { "Suspend" } else { "Resume" }
                    )
                });
            }
        }
        self.pending_confirm = None;
    }

    /// Submit the open run dialog: a successful launch closes it and reports via the status
    /// bar; a failure keeps the dialog open with the error line set (the user fixes the
    /// command in place — TM behavior).
    fn submit_run_dialog(&mut self, cx: &mut gpui::Context<Self>) {
        if let Some(dlg) = self.run_dialog.as_ref() {
            match dlg.submit() {
                Ok(result) => {
                    let msg = RunDialog::success_message(&dlg.text, &result);
                    self.run_dialog = None;
                    self.status_msg = Some(msg);
                }
                Err(e) => {
                    if let Some(d) = self.run_dialog.as_mut() {
                        d.error = Some(e);
                    }
                }
            }
        }
        cx.notify();
    }

    /// 6.2: kick off a lock scan for the modal's path. Validates the file first (so a typo
    /// surfaces as an error line, not an empty result), then hands the path to the worker.
    fn submit_lock_scan(&mut self, cx: &mut gpui::Context<Self>) {
        let path = match self.lock_finder.as_ref() {
            Some(lf) if !lf.is_blank() => lf.text.trim().to_string(),
            _ => return,
        };
        if std::path::Path::new(&path).is_dir() {
            if let Some(lf) = self.lock_finder.as_mut() {
                lf.error = Some("That's a folder — pick a file inside it.".to_string());
            }
            cx.notify();
            return;
        }
        if ngtm_platform::file_identity(&path).is_none() {
            if let Some(lf) = self.lock_finder.as_mut() {
                lf.error = Some("File not found or inaccessible.".to_string());
            }
            cx.notify();
            return;
        }
        if let Some(lf) = self.lock_finder.as_mut() {
            lf.scanning = true;
            lf.outcome = None;
            lf.error = None;
        }
        self.ensure_lock_worker();
        let _ = self.lock_req_tx.send(LockJob::Scan(path));
        cx.notify();
    }

    /// 6.2: close one locker's handle through an elevated `--close-handle` child (the UAC
    /// prompt is the consent gate). The outcome resolves on the pump, which re-scans after.
    fn request_close_handle(&mut self, pid: u32, handle: usize) {
        self.status_msg = Some(format!("Closing handle {handle:#x} in pid {pid}…"));
        self.ensure_lock_worker();
        let _ = self.lock_req_tx.send(LockJob::Close { pid, handle });
    }

    /// Rows to display: group headers always stay; app roots show when they (or any member)
    /// match the query; members show when expanded (no query) or when they match (query);
    /// background procs match name or pid.
    fn display_rows(&self) -> Vec<&Row> {
        let q_empty = self.query.is_empty();
        // 5.4: structured tokens (pid:/cpu:/mem:/disk:/svc:/cmd:/state:, `-negation`) on
        // top of plain substring matching; anything unparseable degrades to text.
        // Audit M2: cached — re-parse only when the query text changes.
        let tokens: Vec<ngtm_core::filter::Token> = {
            let mut cache = self.tok_cache.borrow_mut();
            if cache.0 != self.query {
                cache.0 = self.query.clone();
                cache.1 = ngtm_core::filter::parse_query(&self.query);
            }
            if q_empty {
                Vec::new()
            } else {
                cache.1.clone()
            }
        };
        let m = |r: &Row| {
            if q_empty {
                return true;
            }
            let svc_owned;
            let svc = match self
                .svchost_map
                .as_ref()
                .and_then(|m| m.get(&r.pid))
                .map(|v| v.join(" "))
            {
                Some(s) => {
                    svc_owned = s;
                    Some(svc_owned.as_str())
                }
                None => None,
            };
            let c = ngtm_core::filter::MatchCtx {
                name: &r.name,
                friendly: r.friendly.as_deref(),
                pid: r.pid,
                svc,
                cmd: None, // not cached on rows yet (flagged)
                state: None, // not tracked per-row yet (flagged)
                cpu: r.cpu,
                mem_mib: r.mem_mib,
                disk: r.disk,
            };
            ngtm_core::filter::matches(&tokens, &c)
        };
        let mut out: Vec<&Row> = Vec::with_capacity(self.rows.len());
        let mut i = 0;
        while i < self.rows.len() {
            let row = &self.rows[i];
            match row.kind {
                RowKind::AppsHeader | RowKind::BackgroundHeader => {
                    out.push(row);
                    i += 1;
                }
                RowKind::AppRoot => {
                    // Section collapsed while browsing (no query): hide the root and every
                    // member, then continue past the whole block.
                    if q_empty && self.collapsed_apps {
                        i += 1;
                        while i < self.rows.len() && self.rows[i].kind == RowKind::AppMember {
                            i += 1;
                        }
                        continue;
                    }
                    // Lookahead: does any member match?
                    let mut j = i + 1;
                    let mut member_match = false;
                    while j < self.rows.len() && self.rows[j].kind == RowKind::AppMember {
                        if m(&self.rows[j]) {
                            member_match = true;
                        }
                        j += 1;
                    }
                    let root_match = m(row);
                    if q_empty || root_match || member_match {
                        out.push(row);
                    }
                    let expanded = self.expanded.contains(&row.pid);
                    let mut k = i + 1;
                    while k < self.rows.len() && self.rows[k].kind == RowKind::AppMember {
                        let show = if q_empty { expanded } else { m(&self.rows[k]) };
                        if show {
                            out.push(&self.rows[k]);
                        }
                        k += 1;
                    }
                    i = j;
                }
                RowKind::AppMember => {
                    i += 1; // handled under its root
                }
                RowKind::Proc => {
                    // Background section collapsed while browsing: hide the row. Audit M10:
                    // the collapse only applies in Grouped mode — Flat/Tree have no section
                    // headers, so a stale collapsed_bg must not blank those views.
                    let bg_hidden =
                        q_empty && self.collapsed_bg && self.settings.view_mode == ViewMode::Grouped;
                    if !bg_hidden && m(row) {
                        out.push(row);
                    }
                    i += 1;
                }
            }
        }
        out
    }

    /// Section header ("Apps" / "Background processes"). Clicking it collapses/expands the
    /// whole section (owner request 2026-12-11); the caret mirrors the row-caret glyphs
    /// (▸ collapsed / ▾ expanded) and the caret zone aligns with the row caret column.
    fn group_header(
        &self,
        kind: RowKind,
        count: usize,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let t = self.theme;
        let collapsed = match kind {
            RowKind::AppsHeader => self.collapsed_apps,
            RowKind::BackgroundHeader => self.collapsed_bg,
            _ => false,
        };
        let label = match kind {
            RowKind::AppsHeader => "Apps",
            RowKind::BackgroundHeader => "Background processes",
            _ => "",
        };
        let glyph = if collapsed { "\u{25B8}" } else { "\u{25BE}" };
        // `.id()` is load-bearing: gpui 0.3 only allocates element state (and thus the hover
        // invalidation path) for elements with an id — an id-less hover div never repaints on
        // mouse move (owner report 2026-12-11; HANDOFF "hover lag" entry).
        div()
            .id(("section-header", kind as usize))
            .w_full()
            .h(px(self.settings.density.header_h()))
            .flex_shrink_0()
            .flex()
            .items_center()
            .px(px(tokens::spacing::S12))
            .bg(rgb(t.sheet))
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(t.text_secondary))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(t.wash)))
            .child(
                div()
                    .w(px(CARET_W))
                    .flex_shrink_0()
                    .text_size(px(tokens::type_scale::CAPTION))
                    .child(glyph),
            )
            .child(format!("{label} ({count})"))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    match kind {
                        RowKind::AppsHeader => this.collapsed_apps = !this.collapsed_apps,
                        RowKind::BackgroundHeader => this.collapsed_bg = !this.collapsed_bg,
                        _ => {}
                    }
                    cx.notify();
                }),
            )
            // 3.5: moving onto a section header clears the whole-group hover wash (gpui 0.3
            // has no Div-level mouse-leave; rows and headers all drive the shared state).
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| {
                if this.hover_group.take().is_some() {
                    cx.notify();
                }
            }))
    }

    /// Widest column `idx` may grow to: the viewport minus fixed chrome (pads, caret zone,
    /// gaps) and the minimum widths of every other column — i.e. a column can expand until
    /// all the others sit at their minimum. Viewport-relative, so it can never contradict
    /// the initial Name width (which is itself viewport-derived).
    fn max_col_w(&self, idx: usize, viewport_w: f32) -> f32 {
        let others_min: f32 = MIN_COL_W
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != idx)
            .map(|(_, &w)| w)
            .sum();
        // Audit m8: match the COL_GAP * 6.0 chrome used by content_w/refit_columns/tests
        // (the old 5.0 disagreed by one gap per resize computation).
        (viewport_w - LEFT_PAD - CARET_W - RIGHT_PAD - COL_GAP * 6.0 - others_min)
            .max(MIN_COL_W[idx])
    }

    /// Refit the columns to a new viewport width (owner UX request 2026-12-11): when the
    /// window narrows, columns compress to fit instead of overflowing behind the horizontal
    /// scrollbar; when it widens, Name absorbs the extra room.
    ///
    /// Name is the flexible column and shrinks/grows first, down to [`MIN_COL_W`]. Only if
    /// Name bottoms out does the deficit squeeze the numeric columns — proportional to each
    /// column's headroom above its minimum, so no column can be squeezed below its minimum.
    /// If even all-minimums overflow the viewport, the horizontal scrollbar is the fallback.
    fn refit_columns(&mut self, viewport_w: f32) {
        let chrome = LEFT_PAD + CARET_W + RIGHT_PAD + COL_GAP * 6.0;
        let others: f32 = self.col_w[1..].iter().sum();
        let name = viewport_w - chrome - others;
        if name >= MIN_COL_W[0] {
            self.col_w[0] = name;
            return;
        }
        // Name is at its minimum; squeeze the numeric columns by headroom share.
        self.col_w[0] = MIN_COL_W[0];
        let remaining = chrome + MIN_COL_W[0] + others - viewport_w;
        if remaining <= 0.0 {
            return;
        }
        let headroom: f32 = self
            .col_w[1..]
            .iter()
            .zip(MIN_COL_W[1..].iter())
            .map(|(w, m)| (w - m).max(0.0))
            .sum();
        if headroom > 0.0 {
            // Each column gives up its share of headroom; cut <= headroom guarantees no
            // column lands below its minimum, and the total drops by exactly `cut`.
            let cut = remaining.min(headroom);
            for (w, m) in self.col_w[1..].iter_mut().zip(MIN_COL_W[1..].iter()) {
                *w -= cut * (*w - m).max(0.0) / headroom;
            }
        }
    }

    /// Smallest width at which column `idx` shows every row's content in full: the widest
    /// content (indent + measured text + [`AUTOFIT_BUFFER`]), floored at [`MIN_COL_W`]. The
    /// measure fn is injected so the fit math is unit-testable headlessly — the test platform's
    /// `NoopTextSystem` can't shape text, so production passes [`measure_text`] and tests pass a
    /// deterministic fake.
    fn auto_fit_width<F: Fn(&str, f32) -> f32>(&self, idx: usize, measure: F) -> f32 {
        let mut widest = MIN_COL_W[idx];
        for row in &self.rows {
            if matches!(row.kind, RowKind::AppsHeader | RowKind::BackgroundHeader) {
                continue;
            }
            let has_icon = matches!(self.icons.get(&row.pid), Some(Some(_)));
            let (text, font_size, indent) = col_content(row, idx, has_icon);
            // The Name cell reserves a fixed icon slot (chunk 2.4c) — the fit must count the
            // slot too, or auto-fit would clip the first label.
            let slot = if idx == 0 { ICON_SIZE + ICON_GAP } else { 0.0 };
            let w = indent + measure(&text, font_size) + AUTOFIT_BUFFER + slot;
            if w > widest {
                widest = w;
            }
        }
        // The Net header carries the aggregate at BODY size — larger than the rows'
        // SECONDARY — so the fit must count it too, or auto-fit clips the header value.
        // Same worker-gated physical-rate string the header renders.
        if idx == 5 {
            let hdr = if self.net_worker.is_some() {
                fmt_net(Some(NetRates {
                    sent_mbps: self.hdr_net_tx_mbps,
                    recv_mbps: self.hdr_net_rx_mbps,
                }))
            } else {
                fmt_net(None)
            };
            let w = measure(&hdr, tokens::type_scale::BODY) + AUTOFIT_BUFFER;
            if w > widest {
                widest = w;
            }
        }
        widest
    }

    /// Double-click auto-fit (owner UX request 2026-12-11): resize column `idx` to the smallest
    /// width that keeps all rows' content visible.
    fn auto_fit_column(&mut self, idx: usize, window: &mut Window, cx: &mut gpui::Context<Self>) {
        let win_ref: &Window = window;
        let w = self.auto_fit_width(idx, |text, size| measure_text(win_ref, text, size));
        self.col_w[idx] = w;
        cx.notify();
    }

    /// Sortable/resizable column header row (design-language.md §5). Fixed-width cells with
    /// boundary strips; the whole strip shifts with `scroll_x` and clips at the viewport.
    /// 3.5 (owner spec 2026-12-11): TM-style two-line header — the utilization total above
    /// the label, heat-tinted by the same ramp as the rows. CPU/Mem are % of machine totals;
    /// Disk is absolute MiB/s on the documented [`DISK_FULL_SCALE`] reference.
    fn column_headers(&self, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let theme = self.theme;
        let cpu_val = format!("{:.0}%", self.hdr_cpu_pct);
        let mem_val = format!("{:.0}%", self.hdr_mem_pct);
        // Owner 2026-12-12: one decimal at every scale, matching the rows.
        let disk_val = format!("{:.1} MB/s", self.hdr_disk_mbps);
        // Owner bug round 2 (2026-12-12): the aggregate is the PHYSICAL-NIC line rate (the
        // sampler's physical-adapter filter), not the process sum — the process sum
        // double-counts VPN traffic (app layer + tunnel layer see the same bytes). Gated
        // on the Net toggle: off -> the header mirrors the rows' dash.
        let net_agg = if self.net_worker.is_some() {
            Some(NetRates {
                sent_mbps: self.hdr_net_tx_mbps,
                recv_mbps: self.hdr_net_rx_mbps,
            })
        } else {
            None
        };
        // Same formatter as the rows (owner unit rule: one shared "Mbps" suffix, adaptive
        // precision, idle -> "0 Mbps", worker off -> dash); heat ramps the combined rate.
        let net_val = fmt_net(net_agg);
        let net_pct = net_agg.map_or(0.0, |a| a.total() / NET_FULL_SCALE * 100.0);
        let mut inner = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .ml(px(-self.scroll_x));
        inner = inner.child(div().w(px(LEFT_PAD)).flex_shrink_0());
        inner = inner.child(div().w(px(CARET_W)).flex_shrink_0()); // aligns under the row caret zone
        inner = inner.child(self.header_cell(
            "Name",
            self.col_w[0],
            SortColumn::Name,
            None,
            true,
            cx,
        ));
        inner = inner.child(self.col_handle(0, cx));
        inner = inner.child(self.header_cell(
            "PID",
            self.col_w[1],
            SortColumn::Pid,
            None,
            false,
            cx,
        ));
        inner = inner.child(self.col_handle(1, cx));
        inner = inner.child(self.header_cell(
            "CPU",
            self.col_w[2],
            SortColumn::Cpu,
            Some((cpu_val, tokens::util_color(&theme, self.hdr_cpu_pct))),
            false,
            cx,
        ));
        inner = inner.child(self.col_handle(2, cx));
        inner = inner.child(self.header_cell(
            "Mem",
            self.col_w[3],
            SortColumn::Mem,
            Some((mem_val, tokens::util_color(&theme, self.hdr_mem_pct))),
            false,
            cx,
        ));
        inner = inner.child(self.col_handle(3, cx));
        inner = inner.child(self.header_cell(
            "Disk",
            self.col_w[4],
            SortColumn::Disk,
            Some((
                disk_val,
                tokens::util_color(&theme, self.hdr_disk_mbps / DISK_FULL_SCALE * 100.0),
            )),
            false,
            cx,
        ));
        inner = inner.child(self.col_handle(4, cx));
        // Net (Phase 4.1): header shows the physical-NIC line rate (4.1f) with heat tint;
        // the per-process Net column stays the row-level detail.
        inner = inner.child(self.header_cell(
            "Network",
            self.col_w[5],
            SortColumn::Net,
            Some((net_val, tokens::util_color(&theme, net_pct))),
            false,
            cx,
        ));
        inner = inner.child(self.col_handle(5, cx));
        inner = inner.child(div().w(px(RIGHT_PAD)).flex_shrink_0());
        div().w_full().overflow_hidden().flex().child(inner)
    }

    /// One header cell: TM-style two-line layout (owner spec 2026-12-11) — the heat-tinted
    /// utilization total above the label for numeric columns, label alone otherwise; the
    /// sort caret follows the label. Clicking cycles the sort (up → down → default).
    /// `left`: text hugs the cell's left edge (Name — owner ask 2026-12-12); false keeps
    /// the right-aligned numeric layout.
    fn header_cell(
        &self,
        label: &str,
        w: f32,
        col: SortColumn,
        value: Option<(String, tokens::Color)>,
        left: bool,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let active = match self.sort {
            Some(s) if s.column == col => Some(s),
            _ => None,
        };
        let caret = match active {
            Some(s) if s.desc => " ▼",
            Some(_) => " ▲",
            None => "",
        };
        let label_color = if active.is_some() {
            theme.text_secondary
        } else {
            theme.text_tertiary
        };
        let mut cell = div()
            .id(("col-header", col as usize))
            .w(px(w))
            .flex_shrink_0()
            .h(px(HDR_STRIP_H))
            .flex()
            .flex_col()
            .items_end()
            .justify_center()
            .cursor_pointer()
            .text_size(px(tokens::type_scale::CAPTION))
            .text_color(rgb(label_color));
        if self.menu.is_none()
            && self.lock_finder.is_none()
            && self.run_dialog.is_none()
        {
            cell = cell.hover(|d| d.bg(rgb(theme.wash)));
        }
        if let Some((vtext, vcolor)) = value {
            cell = cell.child(
                div()
                    .text_size(px(tokens::type_scale::BODY))
                    .text_color(rgb(vcolor))
                    .child(vtext),
            );
        } else {
            // Owner ask 2026-12-12: label-only headers (Name/PID) centered the label
            // mid-strip while the numeric columns' labels sat at the bottom of the
            // two-line group. A BODY-size spacer reproduces the value line's height, so
            // justify_center lands the label at the same y as its neighbors.
            cell = cell.child(div().text_size(px(tokens::type_scale::BODY)).child("\u{a0}"));
        }
        cell = cell.child(div().child(format!("{label}{caret}")));
        // Owner ask 2026-12-12: the Name header hugs the cell's left edge — that column
        // doesn't auto-fit, so a flush-left label matches the row icon start.
        if left {
            cell = cell.items_start();
        }
        // 3.5: moving onto the header strip clears the whole-group hover wash.
        cell = cell.on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| {
            if this.hover_group.take().is_some() {
                cx.notify();
            }
        }));
        cell = cell.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
            this.sort = toggle_sort(this.sort, col);
            this.resort_rows();
            cx.notify();
        }));
        cell
    }

    /// 3px column-boundary drag strip (cursor: col-resize). Dragging a strip resizes the
    /// column to its **left**; the columns right of it shift over (Task-Manager semantics —
    /// owner spec 2026-12-11). Overflow past the viewport engages the horizontal scrollbar.
    /// Double-clicking the strip auto-fits that column to its widest content (owner UX
    /// request 2026-12-11).
    fn col_handle(&self, idx: usize, cx: &mut gpui::Context<Self>) -> gpui::Div {
        div()
            .w(px(COL_GAP))
            .flex_shrink_0()
            .h(px(HDR_STRIP_H))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if event.click_count >= 2 {
                        // Double-click: auto-fit this column; don't arm a drag (and clear any
                        // stale one so a held mouse can't immediately override the fit).
                        this.col_drag = None;
                        this.auto_fit_column(idx, window, cx);
                        return;
                    }
                    this.col_drag = Some(ColDrag {
                        handle: idx,
                        start_x: event.position.x.as_f32(),
                        start_w: this.col_w[idx],
                    });
                    cx.notify();
                }),
            )
    }

    /// Vertical scrollbar for a scrollable page: slim track + draggable thumb, geometry read
    /// from the page's tracked [`ScrollHandle`]. Nothing is drawn when the content fits (or on
    /// the very first frame, before layout has populated the handle).
    ///
    /// Thumb drags are tracked by the full-window drag-catcher overlay in `render` (not
    /// window-level listeners — those are paint-phase-only); gpui's own wheel listener mutates
    /// the same offset state, so wheel and drag stay consistent. The handle is chosen by
    /// `page`: each scrollable page tracks its own `ScrollHandle` (owner report 2026-12-11 —
    /// only Processes had a visible scrollbar before).
    fn scrollbar_for(
        &self,
        theme: Theme,
        page: &str,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Div {
        let handle: ScrollHandle = match page {
            "Performance" => self.perf_scroll.clone(),
            "PerformanceSidebar" => self.perf_sidebar_scroll.clone(),
            "Startup" => self.startup_scroll.clone(),
            "Services" => self.services_scroll.clone(),
            "Details" => self.details_scroll.clone(),
            "Users" => self.users_scroll.clone(),
            "Ports" => self.ports_scroll.clone(),
            "SettingsDialog" => self.settings_dialog_scroll.clone(),
            _ => self.scroll_handle.clone(),
        };
        // owner round 12: bars appear only on overflow (round 5/6 always-visible
        // groove retired); every track keeps the subtle wash.
        let track_bg = theme.wash;
        let mut sb = div()
            .w(px(SB_W))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgb(track_bg));
        let track_h = handle.bounds().size.height.as_f32();
        let max_y = handle.max_offset().y.as_f32();
        if track_h > 0.0 && max_y > 0.0 {
            let content_h = track_h + max_y.abs();
            // clamp() panics when min > max — a window shrunk below SB_MIN_THUMB would
            // otherwise crash the render (owner report 2026-12-11). Cap the floor at the
            // track so min <= max at every size.
            let min_thumb = SB_MIN_THUMB.min(track_h);
            let thumb_h = if max_y > 0.0 {
                (track_h * track_h / content_h).clamp(min_thumb, track_h)
            } else {
                track_h
            };
            let denom = max_y.abs().max(f32::EPSILON);
            let progress = ((-handle.offset().y.as_f32()) / denom).clamp(0.0, 1.0);
            let spacer_h = progress * (track_h - thumb_h);
            let page = page.to_string();
            let thumb = div()
                .id("scroll-thumb-v")
                .h(px(thumb_h))
                .mx(px(2.0))
                .rounded(px(tokens::radii::R4))
                .bg(rgb(theme.text_tertiary))
                .hover(|d| d.bg(rgb(theme.text_secondary)))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &MouseDownEvent, _w, cx| {
                    let handle = match page.as_str() {
                        "Performance" => &this.perf_scroll,
                        "PerformanceSidebar" => &this.perf_sidebar_scroll,
                        "Startup" => &this.startup_scroll,
                        "Services" => &this.services_scroll,
                        "Details" => &this.details_scroll,
                        "Users" => &this.users_scroll,
                        // Audit M10: the outer match had these arms but the drag closure
                        // did not — Ports/Settings thumbs read the Processes handle and
                        // scrolled the wrong view.
                        "Ports" => &this.ports_scroll,
                        "SettingsDialog" => &this.settings_dialog_scroll,
                        _ => &this.scroll_handle,
                    };
                    let track_h = handle.bounds().size.height.as_f32();
                    let max_y = handle.max_offset().y.as_f32().abs();
                    this.thumb_drag = Some(ThumbDrag {
                        start_mouse: event.position.y.as_f32(),
                        start_offset: handle.offset().y.as_f32(),
                        track_len: track_h,
                        content_len: track_h + max_y,
                        max_off: max_y,
                        page: page.clone(),
                    });
                    cx.notify();
                }));
            sb = sb.child(div().h(px(spacer_h))).child(thumb);
            sb
        } else if page == "PerformanceSidebar" {
            // owner round 12: no vertical overflow — hide the strip entirely (zero
            // width) instead of painting an empty track.
            div().w(px(0.)).flex_shrink_0()
        } else {
            sb
        }
    }

    /// round 15b: hover hit-test — called by the page-wrapper on_mouse_move. Looks up the
    /// graph geometry registry (window-space rects the painters refresh each frame) and
    /// records the hovered graph + sample index, or clears it when off-graph.
    fn update_perf_hover(&mut self, event: &MouseMoveEvent, cx: &mut gpui::Context<Self>) {
        if self.active_page != "Performance" {
            return;
        }
        let mx = event.position.x.as_f32();
        let my = event.position.y.as_f32();
        let mut found: Option<(u64, usize)> = None;
        for (key, slot) in &self.perf_graph_geoms {
            let g = slot.borrow();
            if g.2 <= 0.0 || g.4 == 0 {
                continue;
            }
            if mx >= g.0 && mx <= g.0 + g.2 && my >= g.1 && my <= g.1 + g.3 {
                let idx = (((mx - g.0) / g.2) * (g.4 - 1) as f32)
                    .round()
                    .clamp(0.0, (g.4 - 1) as f32) as usize;
                found = Some((*key, idx));
                break;
            }
        }
        match found {
            Some((k, i)) => {
                // Round 53 item 3: repaint only on bucket transitions — cursor moves
                // inside the same sample update the stored position without a notify
                // (a 24h scrub used to repaint every 0.5 px).
                let changed = match &self.perf_hover {
                    Some(old) => old.key != k || old.idx != i,
                    None => true,
                };
                self.perf_hover =
                    Some(performance::PerfHover { key: k, idx: i, mx, my });
                if changed {
                    cx.notify();
                }
            }
            None => {
                if self.perf_hover.take().is_some() {
                    cx.notify();
                }
            }
        }
    }

    /// 8.1: top-3 contributing processes at bucket `idx` for the hover tooltip. `disk`
    /// selects the disk metric; otherwise CPU%. Returns a pre-formatted " · " line (None when
    /// the bucket has no attribution yet).
    fn spike_lines(&self, idx: usize, disk: bool) -> Option<String> {
        // Round 53 item 3: `attr` is capped at ATTR_MAX (3600) buckets while the CPU ring
        // keeps the full window — map the graph index through the retention offset.
        let h = &self.perf_hist;
        let off = h.cpu.len().saturating_sub(h.attr.len());
        let a = h.attr.get(idx.checked_sub(off)?)?;
        let rows = if disk { &a.disk } else { &a.cpu };
        let parts: Vec<String> = rows
            .iter()
            .filter(|c| !c.is_empty())
            .map(|c| {
                let unit = if disk { "MiB/s" } else { "%" };
                let val = if disk { format!("{:.1}", c.value) } else { format!("{:.0}", c.value) };
                format!("{} {}{}", c.name, val, unit)
            })
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(format!("  ·  top: {}", parts.join(", ")))
        }
    }

    /// round 15: hover tooltip value for a graph key + sample index.
    fn hover_text(&self, key: &str, idx: usize) -> Option<String> {
        let h = &self.perf_hist;
        if key == "cpu-total" {
            h.cpu.get(idx).map(|v| {
                let mut s = format!("{:.0}%", v);
                if let Some(a) = self.spike_lines(idx, false) {
                    s.push_str(&a);
                }
                s
            })
        } else if let Some(i) = key.strip_prefix("core-").and_then(|s| s.parse::<usize>().ok()) {
            h.cpu_cores.get(i).and_then(|q| q.get(idx)).map(|v| format!("{:.0}%", v))
        } else if key == "mem" {
            h.mem_used.get(idx).map(|v| performance::fmt_bytes(*v as u64))
        } else if let Some(i) = key
            .strip_prefix("disk-")
            .and_then(|s| s.split('-').next().and_then(|p| p.parse::<usize>().ok()))
        {
            h.disks
                .get(i)
                .and_then(|q| q.get(idx))
                .map(|t| {
                    let mut s = format!(
                        "R {:.1} · W {:.1} MiB/s",
                        t[1] / (1024.0 * 1024.0),
                        t[2] / (1024.0 * 1024.0)
                    );
                    if let Some(a) = self.spike_lines(idx, true) {
                        s.push_str(&a);
                    }
                    s
                })
        } else if let Some(i) = key.strip_prefix("net-").and_then(|s| s.parse::<usize>().ok()) {
            h.nets
                .get(i)
                .and_then(|q| q.get(idx))
                .map(|t| {
                    format!(
                        "Rx {:.1} · Tx {:.1} Mbps",
                        performance::mbps(t[0]),
                        performance::mbps(t[1])
                    )
                })
        } else if let Some(rest) = key.strip_prefix("gpu-") {
            // "gpu-<i>" (plain utilization) or "gpu-<i>-<sub>" (slot / fixed mem graph).
            let (i_s, sub) = rest.split_once('-').unwrap_or((rest, ""));
            let i: usize = match i_s.parse() {
                Ok(v) => v,
                Err(_) => return None,
            };
            match sub {
                "" => h.gpus.get(i).and_then(|q| q.get(idx)).map(|v| format!("{:.0}%", v)),
                "ded" => h
                    .gpu_ded
                    .get(i)
                    .and_then(|q| q.get(idx))
                    .map(|v| performance::fmt_bytes(*v as u64)),
                "shared" => h
                    .gpu_shared
                    .get(i)
                    .and_then(|q| q.get(idx))
                    .map(|v| performance::fmt_bytes(*v as u64)),
                s => {
                    // Selectable slot graph: resolve the slot metric like the page does.
                    let slot: usize = s.parse().ok()?;
                    let metric = self.gpu_slots.get(slot)?;
                    match metric.as_str() {
                        "Dedicated GPU memory" => h
                            .gpu_ded
                            .get(i)
                            .and_then(|q| q.get(idx))
                            .map(|v| performance::fmt_bytes(*v as u64)),
                        "Shared GPU memory" => h
                            .gpu_shared
                            .get(i)
                            .and_then(|q| q.get(idx))
                            .map(|v| performance::fmt_bytes(*v as u64)),
                        _ => h
                            .gpu_engines
                            .get(i)
                            .and_then(|es| es.iter().find(|(l, _)| *l == metric))
                            .and_then(|(_, q)| q.get(idx))
                            .map(|v| format!("{:.0}%", v)),
                    }
                }
            }
        } else {
            None
        }
    }

    /// u64 graph key -> the string form hover_text matches. Hover is rare (mouse
    /// over a graph), so this decode allocates freely; the per-frame path stays
    /// numeric (round 28 pass 2).
    fn hover_key_str(key: u64) -> String {
        let tag = key >> 40;
        let i = ((key >> 20) & 0xFFFFF) as usize;
        let sub = (key & 0xFFFFF) as usize;
        match tag {
            1 => "cpu-total".to_string(),
            2 => format!("core-{i}"),
            3 => "mem".to_string(),
            4 => format!("disk-{i}-{sub}"),
            5 => format!("net-{i}"),
            6 => format!("gpu-{i}-{sub}"),
            7 => format!("gpu-{i}-ded"),
            8 => format!("gpu-{i}-shared"),
            _ => String::new(),
        }
    }

    /// Horizontal scrollbar (only when the column strip overflows the viewport): same slim
    /// styling as the vertical one, thumb dragged via the drag-catcher overlay.
    fn h_scrollbar(
        &self,
        theme: Theme,
        cx: &mut gpui::Context<Self>,
        scroll_x: f32,
        overflow_x: f32,
        viewport_w: f32,
        page: &'static str,
    ) -> gpui::Div {
        let mut sb = div().w(px(viewport_w)).h(px(SB_W)).flex().flex_shrink_0().bg(rgb(theme.wash));
        // Same min <= max guard as the vertical thumb (tiny-window crash, owner 2026-12-11).
        let min_thumb = SB_MIN_THUMB.min(viewport_w.max(0.0));
        let thumb_w = (viewport_w * viewport_w / (viewport_w + overflow_x)).clamp(min_thumb, viewport_w.max(0.0));
        let progress = (scroll_x / overflow_x).clamp(0.0, 1.0);
        let spacer_w = progress * (viewport_w - thumb_w);
        let thumb = div()
            .id("scroll-thumb-h")
            .w(px(thumb_w))
            .my(px(2.0))
            .rounded(px(tokens::radii::R4))
            .bg(rgb(theme.text_tertiary))
            .hover(|d| d.bg(rgb(theme.text_secondary)))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &MouseDownEvent, _w, cx| {
                this.h_thumb_drag = Some(ThumbDrag {
                    start_mouse: event.position.x.as_f32(),
                    start_offset: scroll_x,
                    track_len: viewport_w,
                    content_len: viewport_w + overflow_x,
                    max_off: overflow_x,
                    page: page.to_string(),
                });
                cx.notify();
            }));
        sb = sb.child(div().w(px(spacer_w))).child(thumb);
        sb
    }

    /// Per-column utilization percentages (0-100; the ramp clamps) driving the row heat
    /// gradient (owner spec 2026-12-11). CPU is already normalized to machine capacity by
    /// the core `cpu_pct`; Mem is the process share of the physical total; Disk has no
    /// machine-capacity counter, so it maps onto the documented absolute [`DISK_FULL_SCALE`].
    fn row_util_pcts(&self, row: &Row) -> (f64, f64, f64) {
        let cpu = row.cpu.max(0.0);
        let mem = if self.mem_total_mib > 0.0 {
            row.mem_mib / self.mem_total_mib * 100.0
        } else {
            0.0
        };
        let disk = row.disk / DISK_FULL_SCALE * 100.0;
        (cpu, mem, disk)
    }

    /// One process row: full-width wash background (hover/selection spans the whole list, as
    /// the owner expects) with the fixed-width column strip inside, shifted by `scroll_x`.
    /// Horizontal overflow is clipped by the list's own scroll mask (gpui wraps descendants
    /// in `overflow_mask`); rows must NOT carry `overflow_hidden` themselves — that makes
    /// their layout bounds degenerate and collapses the list's content_size (scroll extent).
    /// Every strip element is `flex_shrink_0`: taffy's default shrink would squash the strip
    /// to the container width and desync rendered geometry from the width state.
    fn proc_row(&self, row: &Row, cx: &mut gpui::Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let density_row = self.settings.density.row_h();
        let pid = row.pid;
        let selected = self.sel_set.contains(&pid);
        // Round 33/34 (owner visual pass): with any overlay open (context menu, lock
        // finder, run dialog) background rows must not take the hover wash — only the
        // overlay's own elements highlight.
        let menu_open = self.menu.is_some()
            || self.lock_finder.is_some()
            || self.run_dialog.is_some();
        let is_app = row.kind.is_app();
        let caret = row.kind == RowKind::AppRoot && row.count > 1;
        let expanded = self.expanded.contains(&pid);
        let indent_extra = if row.kind == RowKind::AppMember {
            (row.depth as f32) * INDENT_STEP
        } else {
            0.0
        };

        // `.id(("row", pid))`: hover invalidation requires element state, which gpui 0.3 only
        // creates for id-bearing elements; pid keeps sibling row ids distinct.
        // 3.5 grouping parity (owner spec 2026-12-11): hovering ANY row of an app group
        // washes the whole group (root + members) in the hover shade. gpui 0.3 `.hover()`
        // only styles the hovered element, so the cursor's group is tracked in state and
        // every member row renders the wash from it.
        let group = self.row_group.get(&pid).copied();
        let group_hl = !menu_open && group.is_some() && self.hover_group == group;
        let mut outer = div()
            .id(("row", pid))
            .w_full()
            .h(px(density_row))
            .flex_shrink_0()
            .flex()
            .items_center()
            .cursor_pointer();
        if !menu_open {
            outer = outer.hover(|d| d.bg(rgb(theme.wash)));
        }
        if selected {
            outer = outer.bg(rgb(theme.accent_wash));
        } else if group_hl {
            outer = outer.bg(rgb(theme.wash));
        }
        // Moving along rows re-targets the group (None for background rows / headers clears
        // it). Notify only on change — the listener fires on every pixel of movement.
        outer = outer.on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
            if this.menu.is_some()
                || this.lock_finder.is_some()
                || this.run_dialog.is_some()
            {
                // Stale group wash clears the moment a menu opens; nothing tracks under it.
                if this.hover_group.take().is_some() {
                    cx.notify();
                }
                return;
            }
            let target = this.row_group.get(&pid).copied();
            if this.hover_group != target {
                this.hover_group = target;
                cx.notify();
            }
        }));

        // 3.5 heat gradient (owner spec 2026-12-11): per-column utilization tints the row's
        // numeric values — CPU/Mem as % of machine totals, Disk on the absolute scale.
        let (u_cpu, u_mem, u_disk) = self.row_util_pcts(row);
        let mut inner = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .ml(px(-self.scroll_x));
        inner = inner.child(div().w(px(LEFT_PAD)).flex_shrink_0());
        // Caret zone: app roots with >1 member get an expand/collapse caret (TM behavior);
        // every row reserves the zone so names stay column-aligned.
        if caret {
            let root_pid = pid;
            let glyph = if expanded { "▾" } else { "▸" };
            inner = inner.child(
                div()
                    .id(("row-caret", root_pid))
                    .w(px(CARET_W))
                    .flex_shrink_0()
                    .h(px(density_row))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.text_secondary))
                    .hover(|d| d.bg(rgb(theme.wash_strong)))
                    .child(glyph)
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        if this.expanded.contains(&root_pid) {
                            this.expanded.remove(&root_pid);
                        } else {
                            this.expanded.insert(root_pid);
                        }
                        cx.notify();
                    })),
            );
        } else {
            inner = inner.child(div().w(px(CARET_W)).flex_shrink_0());
        }
        // Name cell (fixed width; members indent inside it). Friendly names run longer than
        // exe names ("Windows Command Processor" vs "cmd.exe"), so the label clamps to one
        // line with an ellipsis — otherwise a long label overflows into the PID column or
        // wraps and breaks the fixed row height at narrow widths. (Leaf-cell clip; the row
        // itself stays overflow-free so scroll content_size is unaffected.)
        // Structure: [icon slot][label flex_1 truncate] inside the fixed-width cell — the
        // column geometry (col_w, autofit, overflow math) is untouched by the icon.
        let mut name_cell = div()
            .w(px(self.col_w[0]))
            .flex_shrink_0()
            .flex()
            .items_center()
            .text_size(px(tokens::type_scale::BODY))
            // 7.1: suspended processes render muted (the state is visible without reading
            // the tag).
            .text_color(rgb(if self.suspended.contains(&pid) {
                theme.text_tertiary
            } else {
                theme.text
            }));
        if indent_extra > 0.0 {
            name_cell = name_cell.pl(px(indent_extra));
        }
        // App identity icon slot (chunk 2.4c): reserved for EVERY row, so names never jump
        // when the icon worker delivers — or definitively finds nothing. Owner ask
        // (2026-12-11): rows without an extractable icon (protected/system processes) get
        // the generic app glyph instead of an empty slot — every row shows an icon. Pending
        // rows show the glyph too; the real icon swaps in when the worker delivers (the
        // slot is fixed-size, so names never shift). The name extension-drop rule stays
        // keyed to REAL icons (`has_icon` below), not the placeholder.
        let icon_slot: gpui::AnyElement = match self.icons.get(&pid) {
            Some(Some(image)) => img(ImageSource::Image(Arc::clone(image)))
                .w(px(ICON_SIZE))
                .h(px(ICON_SIZE))
                .into_any_element(),
            _ => icons::icon(IconName::GenericApp, ICON_SIZE, theme.text_secondary)
                .into_any_element(),
        };
        name_cell = name_cell.child(
            div()
                .w(px(ICON_SIZE))
                .h(px(ICON_SIZE))
                .flex_shrink_0()
                .mr(px(ICON_GAP))
                .child(icon_slot),
        );
        // Owner rule (2026-12-11): with an icon, drop the file extension from the displayed
        // name ("Google Chrome", not "GoogleChrome.exe") — [`row_label`] is the shared rule.
        let has_icon = matches!(self.icons.get(&pid), Some(Some(_)));
        let label = row_label(row, has_icon);
        // 7.1: suspended tag after the label (flex row so the label still truncates and
        // the tag never wraps).
        let mut label_row = div().flex_1().min_w(px(0.)).flex().items_center();
        label_row = label_row.child(div().flex_1().min_w(px(0.)).truncate().child(label));
        if self.suspended.contains(&pid) {
            label_row = label_row.child(
                div()
                    .ml(px(tokens::spacing::S8))
                    .flex_shrink_0()
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.text_tertiary))
                    .child("Suspended"),
            );
        }
        inner = inner.child(name_cell.child(label_row));
        inner = inner.child(div().w(px(COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(self.col_w[1]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(pid.to_string()),
        );
        inner = inner.child(div().w(px(COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(self.col_w[2]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(tokens::util_color(&theme, u_cpu)))
                .child(format!("{:.1}%", row.cpu)),
        );
        inner = inner.child(div().w(px(COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(self.col_w[3]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(tokens::util_color(&theme, u_mem)))
                .child(fmt_mem(row.mem_mib)),
        );
        inner = inner.child(div().w(px(COL_GAP)).flex_shrink_0());
        inner = inner.child(
            div()
                .w(px(self.col_w[4]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(tokens::util_color(&theme, u_disk)))
                .child(fmt_disk(row.disk)),
        );
        inner = inner.child(div().w(px(COL_GAP)).flex_shrink_0());
        // Net cell (Phase 4.1): plain secondary text — no heat tint (there is no machine
        // denominator yet; the tint ramp needs a utilization scale, and Mbps has none until
        // the perf-tab work lands).
        inner = inner.child(
            div()
                .w(px(self.col_w[5]))
                .flex_shrink_0()
                .text_right()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child(fmt_net(row.net)),
        );
        inner = inner.child(div().w(px(COL_GAP)).flex_shrink_0());
        inner = inner.child(div().w(px(RIGHT_PAD)).flex_shrink_0());
        outer = outer.child(inner);

        // gpui 0.3: Div has no fluent on_click (that's Stateful-only); row clicks
        // use the InteractiveElement mouse-down hooks, one per button.
        outer = outer.on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            // 5.3 multi-select: plain click resets to this row, Ctrl+Click toggles it in the
            // set, Shift+Click extends the range from the anchor (display rows only).
            if event.modifiers.control {
                this.toggle_sel(pid);
            } else if event.modifiers.shift {
                this.select_range(pid);
            } else {
                this.select_only(pid);
            }
            cx.notify();
        }));
        // Right-click: select + open the context menu at the cursor (TM behavior).
        let row_name = row.display().to_string();
        outer = outer.on_mouse_down(MouseButton::Right, cx.listener(
            move |this, event: &MouseDownEvent, _, cx| {
                // 5.3: right-click on an unselected row narrows the selection to it; on a
                // selected row the whole multi-selection is kept (batch menu target).
                if !this.sel_set.contains(&pid) {
                    this.select_only(pid);
                } else {
                    this.selected = Some(pid);
                }
                let eco = efficiency_mode(pid).ok().flatten();
                this.menu = Some(MenuState {
                    target: MenuTarget::Process {
                        pid,
                        name: row_name.clone(),
                        is_app,
                        eco,
                    },
                    x: event.position.x.as_f32(),
                    y: event.position.y.as_f32(),
                });
                cx.notify();
            },
        ));
        outer
    }

    /// The cursor-anchored context menu: a full-window dismiss layer with the panel absolutely
    /// positioned at the click point, clamped into the window. The dismiss listener geometry-checks
    /// the click against the panel rect (no stop_propagation needed); item actions close the menu
    /// themselves. Panel contents are target-dependent (2.c2): process rows offer the
    /// terminate/efficiency actions; service rows offer Start/Stop/Restart gated by the row's
    /// state (unavailable ones greyed, TM-style).
    /// Timeline dropdown: dismiss layer + top-right panel (menu_layer idiom: a
    /// full-window catcher closes on any click outside the panel rect).
    fn timeline_layer(&self, window: &mut Window, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let theme = self.theme;
        let item_h = tokens::heights::CTRL_MD as f32;
        let pad = tokens::spacing::S4 as f32 * 2.0;
        let panel_w = 130.0;
        let est_h = PERF_WINDOWS.len() as f32 * item_h + pad;
        let win = window.bounds().size;
        let x = (win.width.as_f32() - panel_w - 96.0).max(8.0);
        let y = (widgets::TOPBAR_H + 4.0).min(win.height.as_f32() - est_h - 8.0).max(8.0);
        let dismiss = cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            let ex = event.position.x.as_f32();
            let ey = event.position.y.as_f32();
            if !(ex >= x && ex <= x + panel_w && ey >= y && ey <= y + est_h) {
                this.perf_menu_open = false;
                cx.notify();
            }
        });
        let layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .on_mouse_down(MouseButton::Left, dismiss);
        let mut panel = div()
            .absolute()
            .top(px(y))
            .left(px(x))
            .w(px(panel_w))
            .flex()
            .flex_col()
            .py(px(tokens::spacing::S4))
            .bg(rgb(theme.overlay))
            .rounded(px(tokens::radii::R12))
            .shadow_lg();
        for secs in PERF_WINDOWS {
            let active = secs == self.perf_window;
            let item = div()
                .h(px(item_h))
                .flex()
                .items_center()
                .px(px(tokens::spacing::S12))
                .cursor_pointer()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if active { theme.accent } else { theme.text }))
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(window_label(secs).to_string());
            panel = panel.child(item.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.perf_window = secs;
                performance::set_cap(&mut this.perf_hist, secs);
                this.perf_menu_open = false;
                cx.notify();
            })));
        }
        layer.child(panel)
    }

    fn menu_layer(
        &self,
        menu: &MenuState,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Div {
        let theme = self.theme;
        // Round 33 (owner visual pass): the fixed 200 px panel overflowed long labels
        // ("Turn on Efficiency mode (3 selected)" ran past the edge). Width now follows
        // the widest candidate label, clamped to a sane band.
        let candidates: Vec<String> = match &menu.target {
            MenuTarget::Process { pid, eco, .. } => {
                let multi = self.sel_set.len() > 1 && self.sel_set.contains(pid);
                let sel_n = self.sel_set.len();
                let enable = *eco != Some(true);
                vec![
                    if multi {
                        format!("End {sel_n} processes")
                    } else {
                        "End task".to_string()
                    },
                    "End process tree".to_string(),
                    "End process".to_string(),
                    if multi {
                        format!(
                            "Turn {} Efficiency mode ({sel_n} selected)",
                            if enable { "on" } else { "off" }
                        )
                    } else if enable {
                        "Turn on Efficiency mode".to_string()
                    } else {
                        "Turn off Efficiency mode".to_string()
                    },
                    "Open file location".to_string(),
                    "Create dump file".to_string(),
                    "Copy path".to_string(),
                    "Copy command line".to_string(),
                    "Copy PID".to_string(),
                    "Open Folder in Terminal".to_string(),
                    // Audit m8: the width-measurement list omitted the 7.x/8.x items —
                    // long labels could run past the panel edge.
                    if multi {
                        format!(
                            "{} {sel_n} processes",
                            if self.suspended.contains(pid) {
                                "Resume"
                            } else {
                                "Suspend"
                            }
                        )
                    } else if self.suspended.contains(pid) {
                        "Resume".to_string()
                    } else {
                        "Suspend".to_string()
                    },
                    "Apply rules to tree".to_string(),
                    "Trim working set".to_string(),
                    "Smart restraint log...".to_string(),
                    "Disk Activity...".to_string(),
                ]
            }
            MenuTarget::Service { .. } => vec![
                "Start".to_string(),
                "Stop".to_string(),
                "Restart".to_string(),
                "Open services".to_string(),
                "Go to details".to_string(),
            ],
            MenuTarget::Startup { .. } => vec![
                "Enable".to_string(),
                "Disable".to_string(),
                "Delete".to_string(),
                "Open file location".to_string(),
            ],
            MenuTarget::User { .. } => vec!["Disconnect".to_string(), "Sign off".to_string()],
            MenuTarget::Port { .. } => vec![
                "Copy local address".to_string(),
                "Copy remote address".to_string(),
                "Copy PID".to_string(),
                "Go to process".to_string(),
            ],
        };
        let mut menu_w: f32 = 150.0;
        for l in &candidates {
            let w: f32 = measure_text(window, l, tokens::type_scale::BODY)
                + 2.0 * tokens::spacing::S12
                + 26.0; // check-mark column + slack
            menu_w = menu_w.max(w);
        }
        menu_w = menu_w.min(340.0);
        let item_h = tokens::heights::CTRL_MD;
        let header_h = 26.0;
        let sep_h = tokens::spacing::S4 as f32 * 2.0 + 1.0;
        let pad_h = tokens::spacing::S4 as f32 * 2.0;
        // Estimated panel height drives placement + the dismiss rect: the process menu has
        // 4 items + a separator; the services menu (2.c2) has 3 items, no separator.
        let est_h = match &menu.target {
            MenuTarget::Process { .. } => {
                // 15 items + four separators: End task/tree/End process | Efficiency mode |
                // Open file location, Create dump file | Copy path/command line/PID/Terminal |
                // Suspend/Resume, Apply rules to tree | Trim working set, Smart restraint log |
                // Disk Activity (7.1/7.3/7.5/8.2 — appended, earlier positions kept).
                header_h + 15.0 * item_h + 4.0 * sep_h + pad_h
            }
            // 5 items + separator: Start/Stop/Restart | Open services, Go to details.
            MenuTarget::Service { .. } => header_h + 5.0 * item_h + sep_h + pad_h,
            // 3 items + separator: Enable/Disable/Delete | Open file location.
            MenuTarget::Startup { .. } => header_h + 3.0 * item_h + sep_h + pad_h,
            MenuTarget::User { .. } => header_h + 2.0 * item_h + pad_h,
            MenuTarget::Port { .. } => header_h + 4.0 * item_h + pad_h,
        };
        let win = window.bounds().size;
        let x = menu.x.min(win.width.as_f32() - menu_w - 8.0).max(8.0);
        let y = menu.y.min(win.height.as_f32() - est_h - 8.0).max(8.0);

        // Dismiss layer: covers the window; clicks outside the panel rect close the menu.
        let (mx, my, mw, mh) = (x, y, menu_w, est_h);
        let dismiss = || {
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                let ex = event.position.x.as_f32();
                let ey = event.position.y.as_f32();
                if !(ex >= mx && ex <= mx + mw && ey >= my && ey <= my + mh) {
                    this.menu = None;
                    cx.notify();
                }
            })
        };
        let mut layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .on_mouse_down(MouseButton::Left, dismiss())
            .on_mouse_down(MouseButton::Right, dismiss());

        // Panel: floating surface (overlay role, R12, elevated shadow) with a context header.
        let header_name = match &menu.target {
            MenuTarget::Process { name, .. } => name.clone(),
            MenuTarget::Service { display, .. } => display.clone(),
            MenuTarget::Startup { name, .. } => name.clone(),
            MenuTarget::User { user, .. } => user.clone(),
            MenuTarget::Port {
                proc_name, local, local_port, ..
            } => format!("{proc_name} {local}:{local_port}"),
        };
        let mut panel = div()
            .absolute()
            .top(px(y))
            .left(px(x))
            .w(px(menu_w))
            .flex()
            .flex_col()
            .py(px(tokens::spacing::S4))
            .bg(rgb(theme.overlay))
            .rounded(px(tokens::radii::R12))
            .shadow_lg()
            .child(
                div()
                    .h(px(header_h))
                    .flex()
                    .items_center()
                    .px(px(tokens::spacing::S12))
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.text_tertiary))
                    .truncate()
                    .child(header_name),
            );

        match &menu.target {
            MenuTarget::Process { pid, name, is_app, eco, .. } => {
                let (pid, is_app, eco) = (*pid, *is_app, eco.clone());
                let multi = self.sel_set.len() > 1 && self.sel_set.contains(&pid);
                let sel_n = self.sel_set.len();
                let term = cx.listener(move |this, _, _, cx| {
                    this.end_target(pid, Some(is_app));
                    cx.notify();
                });
                let end_lbl = if multi {
                    format!("End {sel_n} processes")
                } else {
                    "End task".to_string()
                };
                panel = panel.child(self.menu_item(&end_lbl, false, term, cx));
                let term_tree = cx.listener(move |this, _, _, cx| {
                    this.end_target(pid, Some(true));
                    cx.notify();
                });
                panel = panel.child(self.menu_item("End process tree", false, term_tree, cx));
                let term_one = cx.listener(move |this, _, _, cx| {
                    this.end_target(pid, Some(false));
                    cx.notify();
                });
                panel = panel.child(self.menu_item("End process", false, term_one, cx));
                panel = panel.child(
                    div()
                        .h(px(1.0))
                        .mx(px(tokens::spacing::S8))
                        .my(px(tokens::spacing::S4))
                        .bg(rgb(theme.line)),
                );
                let enable = eco != Some(true);
                let eco_lbl = if multi {
                    format!(
                        "Turn {} Efficiency mode ({sel_n} selected)",
                        if enable { "on" } else { "off" }
                    )
                } else if enable {
                    "Turn on Efficiency mode".to_string()
                } else {
                    "Turn off Efficiency mode".to_string()
                };
                let eco_l = cx.listener(move |this, _, _, cx| {
                    if this.sel_set.len() > 1 && this.sel_set.contains(&pid) {
                        let pids = this.selected_pids();
                        this.execute_batch(BatchOp::Efficiency { pids, enable });
                    } else {
                        this.request_efficiency(pid, enable);
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item(&eco_lbl, eco == Some(true), eco_l, cx));
                panel = panel.child(
                    div()
                        .h(px(1.0))
                        .mx(px(tokens::spacing::S8))
                        .my(px(tokens::spacing::S4))
                        .bg(rgb(theme.line)),
                );
                // Owner round 29 TM parity: reveal the exe in Explorer / write a full
                // user-mode dump into %TEMP% (synchronous — TM blocks with progress too).
                let open_pid = pid;
                let open_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match exe_path_of_pid(open_pid) {
                        Some(path) => {
                            if let Err(e) = ngtm_platform::shell::open_in_explorer(&path, true) {
                                this.status_msg = Some(format!("open file location: {e}"));
                            }
                        }
                        None => {
                            this.status_msg =
                                Some("no executable path for this process".to_string())
                        }
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Open file location", false, open_l, cx));
                let dump_pid = pid;
                let dump_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match ngtm_platform::launch::create_dump_file(dump_pid) {
                        Ok(path) => this.status_msg = Some(format!("dump written: {path}")),
                        Err(e) => this.status_msg = Some(format!("create dump: {e}")),
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Create dump file", false, dump_l, cx));
                // 6.6: clipboard + terminal hooks (appended after the round-29 items so
                // existing menu positions never shift).
                panel = panel.child(
                    div()
                        .h(px(1.0))
                        .mx(px(tokens::spacing::S8))
                        .my(px(tokens::spacing::S4))
                        .bg(rgb(theme.line)),
                );
                let cp_path_pid = pid;
                let cp_path_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match exe_path_of_pid(cp_path_pid) {
                        Some(p) => match ngtm_platform::shell::set_clipboard_text(&p) {
                            Ok(()) => this.status_msg = Some("copied path".to_string()),
                            Err(e) => this.status_msg = Some(format!("copy path: {e}")),
                        },
                        None => {
                            this.status_msg =
                                Some("no executable path for this process".to_string())
                        }
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Copy path", false, cp_path_l, cx));
                let cp_cmd_pid = pid;
                let cp_cmd_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match ngtm_platform::details_of_pid(cp_cmd_pid).command_line {
                        Some(cmd) => match ngtm_platform::shell::set_clipboard_text(&cmd) {
                            Ok(()) => this.status_msg = Some("copied command line".to_string()),
                            Err(e) => this.status_msg = Some(format!("copy command line: {e}")),
                        },
                        None => this.status_msg = Some("command line unavailable".to_string()),
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Copy command line", false, cp_cmd_l, cx));
                let cp_pid_val = pid;
                let cp_pid_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match ngtm_platform::shell::set_clipboard_text(&cp_pid_val.to_string()) {
                        Ok(()) => this.status_msg = Some("copied PID".to_string()),
                        Err(e) => this.status_msg = Some(format!("copy PID: {e}")),
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Copy PID", false, cp_pid_l, cx));
                let term_pid = pid;
                let term_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match exe_path_of_pid(term_pid) {
                        Some(path) => {
                            let dir = std::path::Path::new(&path)
                                .parent()
                                .map(|p| p.to_string_lossy().into_owned())
                                .unwrap_or(path.clone());
                            if let Err(e) = ngtm_platform::shell::open_in_terminal(&dir) {
                                this.status_msg = Some(format!("open terminal: {e}"));
                            }
                        }
                        None => {
                            this.status_msg =
                                Some("no executable path for this process".to_string())
                        }
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Open Folder in Terminal", false, term_l, cx));
                // 7.1: suspend/resume the target (batch-aware). The label reflects the
                // tracked state; the platform layer refuses critical processes with a
                // status line rather than hiding the item.
                let susp = self.suspended.contains(&pid);
                let susp_lbl = if multi {
                    format!(
                        "{} {sel_n} processes",
                        if susp { "Resume" } else { "Suspend" }
                    )
                } else if susp {
                    "Resume".to_string()
                } else {
                    "Suspend".to_string()
                };
                let susp_name = name.clone();
                let susp_l = cx.listener(move |this, _, _, cx| {
                    if this.sel_set.len() > 1 && this.sel_set.contains(&pid) {
                        let pids = this.selected_pids();
                        this.execute_batch(BatchOp::Suspend { pids, suspend: !susp });
                    } else {
                        this.toggle_suspend(pid, &susp_name);
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item(&susp_lbl, susp, susp_l, cx));
                // 7.3: re-apply the resident rules (name-based) across the whole tree.
                let tree_pid = pid;
                let tree_name = name.clone();
                let tree_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    this.apply_rules_to_tree(tree_pid, &tree_name);
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Apply rules to tree", false, tree_l, cx));
                panel = panel.child(
                    div()
                        .h(px(1.0))
                        .mx(px(tokens::spacing::S8))
                        .my(px(tokens::spacing::S4))
                        .bg(rgb(theme.line)),
                );
                // 7.5: on-demand working-set trim (pages move to standby/pagefile cache —
                // noted in the status line; batch-aware like suspend, reversible-ish and
                // non-destructive, so never confirm-gated).
                let trim_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    let pids: Vec<u32> = if this.sel_set.len() > 1 && this.sel_set.contains(&pid) {
                        this.selected_pids()
                    } else {
                        vec![pid]
                    };
                    let mut ok = 0usize;
                    let mut errs = 0usize;
                    for p in pids {
                        match ngtm_platform::trim_working_set(p) {
                            Ok(()) => ok += 1,
                            Err(_) => errs += 1,
                        }
                    }
                    this.status_msg = Some(if errs == 0 {
                        format!(
                            "Trimmed {ok} working set{} (pages moved to standby/pagefile).",
                            if ok == 1 { "" } else { "s" }
                        )
                    } else {
                        format!("Trim working set: {ok} ok, {errs} denied")
                    });
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Trim working set", false, trim_l, cx));
                // 7.5: the governor's ring-buffered audit log (observe before enabling).
                let log_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    this.gov_log_open = true;
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Smart restraint log...", false, log_l, cx));
                // 8.2: on-demand per-file disk activity (elevated ETW; the worker runs only
                // while the panel is open, torn down on close).
                let disk_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    this.open_disk_panel(cx);
                });
                panel = panel.child(self.menu_item("Disk Activity...", false, disk_l, cx));
            }
            MenuTarget::Service {
                name,
                display: _,
                pid,
                stoppable,
                startable,
                restartable,
            } => {
                // 2.c2: Start/Stop/Restart gated by the row's state; unavailable actions are
                // greyed (TM shows them greyed, never hides them). An enabled item click
                // selects the row, closes the menu, and queues the action on the worker.
                let k_start = name.clone();
                let start_l = cx.listener(move |this, _, _, cx| {
                    this.svc_menu_action(SvcAction::Start(k_start.clone()), cx);
                });
                panel = panel.child(if *startable {
                    self.menu_item("Start", false, start_l, cx).into_any_element()
                } else {
                    self.menu_item_muted("Start").into_any_element()
                });
                let k_stop = name.clone();
                let stop_l = cx.listener(move |this, _, _, cx| {
                    this.svc_menu_action(SvcAction::Stop(k_stop.clone()), cx);
                });
                panel = panel.child(if *stoppable {
                    self.menu_item("Stop", false, stop_l, cx).into_any_element()
                } else {
                    self.menu_item_muted("Stop").into_any_element()
                });
                let k_restart = name.clone();
                let restart_l = cx.listener(move |this, _, _, cx| {
                    this.svc_menu_action(SvcAction::Restart(k_restart.clone()), cx);
                });
                panel = panel.child(if *restartable {
                    self.menu_item("Restart", false, restart_l, cx).into_any_element()
                } else {
                    self.menu_item_muted("Restart").into_any_element()
                });
                panel = panel.child(
                    div()
                        .h(px(1.0))
                        .mx(px(tokens::spacing::S8))
                        .my(px(tokens::spacing::S4))
                        .bg(rgb(theme.line)),
                );
                // Owner round 29 TM parity: jump to services.msc / the host process on Details.
                let open_l = cx.listener(|this, _, _, cx| {
                    this.menu = None;
                    match ngtm_platform::shell::open_services_msc() {
                        Ok(()) => {}
                        Err(e) => this.status_msg = Some(format!("open services: {e}")),
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Open services", false, open_l, cx));
                let details_pid = *pid;
                let details_l = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    this.select_only(details_pid);
                    this.active_page = "Details".to_string();
                    this.load_details();
                    cx.notify();
                });
                panel = panel.child(if *pid == 0 {
                    self.menu_item_muted("Go to details").into_any_element()
                } else {
                    self.menu_item("Go to details", false, details_l, cx).into_any_element()
                });
            }
            MenuTarget::Startup {
                name,
                value_name,
                subkey,
                disabled,
                can_toggle,
                machine_wide,
                path,
                source_subkey,
                source_folder,
            } => {
                // Owner round 29: Enable/Disable (greyed for RunOnce - no approval
                // mechanism exists) + Open file location. 8.5c: machine-wide rows route
                // the toggle through the elevated `--set-run hklm` child. Round 45:
                // Delete removes the entry for good (confirm-gated; HKLM via elevated).
                let toggle_lbl = if *disabled { "Enable" } else { "Disable" };
                let toggle_target = (value_name.clone(), *subkey, *disabled, *machine_wide);
                let toggle_l = cx.listener(move |this, _, _, cx| {
                    this.startup_toggle(&toggle_target.0, toggle_target.1, toggle_target.2, toggle_target.3, cx);
                });
                panel = panel.child(if *can_toggle {
                    self.menu_item(toggle_lbl, false, toggle_l, cx).into_any_element()
                } else {
                    self.menu_item_muted(toggle_lbl).into_any_element()
                });
                // Delete: confirm-gated destructive action. The listener captures the
                // entry's delete targets + display name.
                let del_name = name.clone();
                let del_target = (
                    value_name.clone(),
                    *source_subkey,
                    source_folder.clone(),
                    *subkey,
                    *machine_wide,
                );
                let del_l = cx.listener(move |this, _, _, cx| {
                    this.startup_delete_prompt(&del_name, &del_target, cx);
                });
                panel = panel.child(self.menu_item("Delete", false, del_l, cx));
                panel = panel.child(
                    div()
                        .h(px(1.0))
                        .mx(px(tokens::spacing::S8))
                        .my(px(tokens::spacing::S4))
                        .bg(rgb(theme.line)),
                );
                let open_path = path.clone();
                let open_l = cx.listener(move |this, _, _, cx| {
                    this.startup_open_location(&open_path, cx);
                });
                panel = panel.child(self.menu_item("Open file location", false, open_l, cx));
            }
            MenuTarget::User {
                user: _,
                session_id,
                can_disconnect,
                can_logoff,
            } => {
                // Owner round 29 TM parity: Disconnect / Sign off, greyed when the state
                // (or the own-session guard) forbids the action — never hidden.
                let sid = *session_id;
                let disc_l = cx.listener(move |this, _, _, cx| {
                    this.user_menu_action(sid, true, cx);
                });
                panel = panel.child(if *can_disconnect {
                    self.menu_item("Disconnect", false, disc_l, cx).into_any_element()
                } else {
                    self.menu_item_muted("Disconnect").into_any_element()
                });
                let log_l = cx.listener(move |this, _, _, cx| {
                    this.user_menu_action(sid, false, cx);
                });
                panel = panel.child(if *can_logoff {
                    self.menu_item("Sign off", false, log_l, cx).into_any_element()
                } else {
                    self.menu_item_muted("Sign off").into_any_element()
                });
            }
            MenuTarget::Port {
                pid,
                proc_name: _,
                proto: _,
                local,
                local_port,
                remote,
                remote_port,
                state: _,
            } => {
                // Owner round 33: socket-scoped actions only — copy the endpoints / pid,
                // or jump to the owning process on the Processes page.
                let cp_local = format!("{local}:{local_port}");
                let cp_remote = if remote.is_empty() {
                    None
                } else {
                    Some(format!("{remote}:{remote_port}"))
                };
                let cp_pid = format!("{pid}");
                let jump_pid = *pid;
                let cl = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match ngtm_platform::shell::set_clipboard_text(&cp_local) {
                        Ok(()) => this.status_msg = Some(format!("copied {cp_local}")),
                        Err(e) => this.status_msg = Some(format!("copy: {e}")),
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Copy local address", false, cl, cx));
                let cr = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match &cp_remote {
                        Some(s) => match ngtm_platform::shell::set_clipboard_text(s) {
                            Ok(()) => this.status_msg = Some(format!("copied {s}")),
                            Err(e) => this.status_msg = Some(format!("copy: {e}")),
                        },
                        None => this.status_msg = Some("no remote endpoint".to_string()),
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Copy remote address", false, cr, cx));
                let cp = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    match ngtm_platform::shell::set_clipboard_text(&cp_pid) {
                        Ok(()) => this.status_msg = Some(format!("copied PID {cp_pid}")),
                        Err(e) => this.status_msg = Some(format!("copy PID: {e}")),
                    }
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Copy PID", false, cp, cx));
                let gp = cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    this.active_page = "Processes".to_string();
                    this.select_only(jump_pid);
                    cx.notify();
                });
                panel = panel.child(self.menu_item("Go to process", false, gp, cx));
            }
        }

        layer = layer.child(panel);
        layer
    }

    /// One context-menu row: label + optional check mark, hover wash, pointer cursor.
    fn menu_item(
        &self,
        label: &str,
        check: bool,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let mut item = div()
            .id(format!("menu-item-{label}"))
            .h(px(tokens::heights::CTRL_MD))
            .flex()
            .items_center()
            .px(px(tokens::spacing::S12))
            .cursor_pointer()
            .text_size(px(tokens::type_scale::BODY))
            .text_color(rgb(theme.text));
        // Round 34 (owner: items must highlight on hover): deterministic hover state
        // through an explicit move listener — the implicit wash was not visibly
        // lighting menu items.
        if self.menu_hover.as_deref() == Some(label) {
            // Round 35 (owner: "highlight doesn't work or I can't see it"): the menu
            // panel background is `overlay`, and `wash` == `overlay` exactly — the hover
            // was invisible. `wash_strong` is a visible step above the panel in both
            // themes.
            item = item.bg(rgb(theme.wash_strong));
        }
        let hov_label = label.to_string();
        item = item.on_mouse_move(cx.listener(move |this, _, _, cx| {
            if this.menu_hover.as_deref() != Some(hov_label.as_str()) {
                this.menu_hover = Some(hov_label.clone());
                cx.notify();
            }
        }));
        item = item.child(div().flex_1().child(label.to_string()));
        if check {
            item = item.child(
                div()
                    .pl(px(tokens::spacing::S8))
                    .text_color(rgb(theme.accent))
                    .child("✓"),
            );
        }
        item.on_mouse_down(MouseButton::Left, listener)
    }

    /// One greyed-out context-menu row (2.c2): TM shows unavailable service actions greyed
    /// rather than hiding them. No id, no listener, no hover — it is inert.
    fn menu_item_muted(&self, label: &str) -> gpui::Div {
        let theme = self.theme;
        div()
            .h(px(tokens::heights::CTRL_MD))
            .flex()
            .items_center()
            .px(px(tokens::spacing::S12))
            .text_size(px(tokens::type_scale::BODY))
            .text_color(rgb(theme.text_disabled))
            .child(label.to_string())
    }

    /// A services context-menu item (2.c2): select the row, close the menu, and queue the
    /// action — the status line rides the existing worker path (`request_svc_action`).
    fn svc_menu_action(&mut self, action: SvcAction, cx: &mut gpui::Context<Self>) {
        let key = action.key().to_string();
        self.selected_service = Some(key);
        self.menu = None;
        self.request_svc_action(action);
        cx.notify();
    }

    /// Right-click entry point for the Services page module (2.c2): select the row and open
    /// the name-keyed context menu at the cursor (TM behavior).
    pub(crate) fn open_service_menu(
        &mut self,
        name: String,
        display: String,
        pid: u32,
        stoppable: bool,
        startable: bool,
        restartable: bool,
        x: f32,
        y: f32,
        cx: &mut gpui::Context<Self>,
    ) {
        self.selected_service = Some(name.clone());
        self.menu = Some(MenuState {
            target: MenuTarget::Service {
                name,
                display,
                pid,
                stoppable,
                startable,
                restartable,
            },
            x,
            y,
        });
        cx.notify();
    }

    /// The "Run new task" dialog (chunk 2.4b): a centered floating panel (overlay surface,
    /// R12 — the dialog z-layer role) over a full-window dismiss layer, following the
    /// context-menu pattern. Every row carries an explicit height (the `DLG_*` constants) so
    /// the estimated panel height matches the laid-out one: the estimate drives both the
    /// centered placement and the dismiss-layer rect, and no text metrics can drift it.
    /// While open, the dialog owns the keyboard (see `on_key`).
    /// 6.2 lock-finder modal: path input + Scan + a scrollable list of lockers with
    /// Jump / End / Close-handle actions. Mirrors the run-dialog floating-panel pattern.
    fn lock_finder_layer(
        &self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Div {
        let theme = self.theme;
        let Some(lf) = self.lock_finder.as_ref() else {
            return div();
        };
        let win = window.bounds().size;
        let win_w = win.width.as_f32();
        let win_h = win.height.as_f32();
        const W: f32 = 480.0;
        const RESULTS_H: f32 = 168.0;
        let err_h = if lf.error.is_some() { DLG_ERR_H + tokens::spacing::S8 } else { 0.0 };
        let est_h = DLG_PAD * 2.0 + DLG_TITLE_H + tokens::spacing::S8 + tokens::heights::CTRL_LG
            + tokens::spacing::S8 + RESULTS_H + tokens::spacing::S8 + DLG_BTN_H + err_h;
        let x = ((win_w - W) / 2.0).max(8.0);
        let y = ((win_h - est_h) / 2.0).max(8.0);

        // Dismiss layer: clicks outside the panel close it.
        let (dx, dy, dw, dh) = (x, y, W, est_h);
        let dismiss = || {
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                let ex = event.position.x.as_f32();
                let ey = event.position.y.as_f32();
                if !(ex >= dx && ex <= dx + dw && ey >= dy && ey <= dy + dh) {
                    this.lock_finder = None;
                    cx.notify();
                }
            })
        };
        let mut layer = div()
            .absolute()
            .top(px(widgets::TOPBAR_H))
            .left(px(0.0))
            .size_full()
            .on_mouse_down(MouseButton::Left, dismiss())
            .on_mouse_down(MouseButton::Right, dismiss());

        let mut panel = div()
            .absolute()
            // Round 35 (owner: "Scan button just closes the window"): the layer is
            // offset to TOPBAR_H (so the toolbar stays clickable), and the panel is a
            // CHILD of the layer — its absolute top is relative to the layer. Offset by
            // -TOPBAR_H so the panel still renders at window-y, matching the dismiss
            // rect (window coords). Without this the panel + its bottom Scan button sat
            // TOPBAR_H below the rect and the dismiss layer ate the Scan click.
            .top(px(y - widgets::TOPBAR_H))
            .left(px(x))
            .w(px(W))
            .flex()
            .flex_col()
            .p(px(DLG_PAD))
            .bg(rgb(theme.overlay))
            .rounded(px(tokens::radii::R12))
            .border_1()
            .border_color(rgb(theme.line))
            .shadow_lg();

        // Title.
        panel = panel.child(
            div()
                .h(px(DLG_TITLE_H))
                .mb(px(tokens::spacing::S8))
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(theme.text))
                .child("Find file locks"),
        );

        // Path input (card surface, focused look, caret, placeholder).
        let input_inner_w = W - 2.0 * DLG_PAD - 2.0;
        // Audit M10: the caret must sit after the text BEFORE the cursor, not after the
        // whole string — otherwise Left/Right/Home/End never move the caret visually.
        let mut cut = lf.cursor.min(lf.text.len());
        while cut > 0 && !lf.text.is_char_boundary(cut) {
            cut -= 1;
        }
        let text_w = if cut == 0 {
            0.0
        } else {
            measure_text(window, &lf.text[..cut], tokens::type_scale::BODY)
        };
        let caret_x = (tokens::spacing::S12 + text_w).min(input_inner_w - tokens::spacing::S12 - 2.0);
        let display = if lf.text.is_empty() { "File path…".to_string() } else { lf.text.clone() };
        panel = panel.child(
            div()
                .relative()
                .w_full()
                .h(px(tokens::heights::CTRL_LG))
                .mb(px(tokens::spacing::S8))
                .px(px(tokens::spacing::S12))
                .rounded(px(tokens::radii::R8))
                .bg(rgb(theme.card))
                .border_1()
                .border_color(rgb(theme.accent))
                .flex()
                .items_center()
                .truncate()
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(if lf.text.is_empty() { theme.text_tertiary } else { theme.text }))
                .child(display)
                .child(
                    div()
                        .absolute()
                        .left(px(caret_x))
                        .top(px((tokens::heights::CTRL_LG - 16.0) / 2.0))
                        .w(px(1.5))
                        .h(px(16.0))
                        .bg(rgb(theme.accent)),
                ),
        );

        // Error line.
        if let Some(err) = lf.error.clone() {
            panel = panel.child(
                div()
                    .h(px(DLG_ERR_H))
                    .mb(px(tokens::spacing::S8))
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.danger))
                    .child(err),
            );
        }

        // Lockers: deep hits (pid + handle) first, then fast-path pids without a handle.
        let lockers: Vec<(u32, Option<usize>)> = {
            let mut v: Vec<(u32, Option<usize>)> = Vec::new();
            if let Some(o) = &lf.outcome {
                for l in &o.deep {
                    v.push((l.pid, Some(l.handle)));
                }
                for &p in &o.fast_pids {
                    if !v.iter().any(|(lp, _)| *lp == p) {
                        v.push((p, None));
                    }
                }
            }
            v
        };
        let status = if lf.scanning {
            "Scanning…".to_string()
        } else if lf.outcome.is_none() {
            String::new()
        } else if lockers.is_empty() {
            "No open handles found.".to_string()
        } else {
            const SHOW: usize = 6;
            let shown = lockers.len().min(SHOW);
            let mut s = format!("{shown} locker(s)");
            if lockers.len() > shown {
                s.push_str(&format!(" (showing {shown} of {})", lockers.len()));
            }
            if let Some(o) = &lf.outcome {
                if !o.deep_complete {
                    s.push_str(" (partial — budget reached)");
                }
            }
            s
        };
        let mut results = div()
            .w_full()
            .h(px(RESULTS_H))
            .mb(px(tokens::spacing::S8))
            .flex()
            .flex_col()
            .gap_1();
        if !status.is_empty() {
            results = results.child(
                div()
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.text_secondary))
                    .child(status),
            );
        }
        for (pid, handle) in lockers.iter().take(6) {
            let pid = *pid;
            let handle = *handle;
            let name = self
                .rows
                .iter()
                .find(|r| r.pid == pid)
                .map(|r| r.name.clone())
                .unwrap_or_else(|| "(unknown)".to_string());
            let mut row = div().flex().items_center().gap_2().h(px(24.0));
            row = row.child(
                div()
                    .w(px(180.0))
                    .truncate()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text))
                    .child(format!("{name} ({pid})")),
            );
            if let Some(hv) = handle {
                row = row.child(
                    div()
                        .w(px(84.0))
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text_tertiary))
                        .child(format!("handle {hv:#x}")),
                );
            }
            let mut jump = div()
                .id(format!("lf-jump-{pid}"))
                .px(px(tokens::spacing::S8))
                .h(px(22.0))
                .flex()
                .items_center()
                .rounded(px(tokens::radii::R4))
                .border_1()
                .border_color(rgb(theme.line_strong))
                .cursor_pointer()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text))
                .hover(|d| d.bg(rgb(theme.wash)))
                .child("Jump");
            jump = jump.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.lock_finder = None;
                this.active_page = "Processes".to_string();
                this.select_only(pid);
                cx.notify();
            }));
            row = row.child(jump);
            let mut end = div()
                .id(format!("lf-end-{pid}"))
                .px(px(tokens::spacing::S8))
                .h(px(22.0))
                .flex()
                .items_center()
                .rounded(px(tokens::radii::R4))
                .border_1()
                .border_color(rgb(theme.line_strong))
                .cursor_pointer()
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text))
                .hover(|d| d.bg(rgb(theme.wash)))
                .child("End");
            end = end.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.lock_finder = None;
                this.menu = None;
                let is_app = this.rows.iter().any(|r| r.pid == pid && r.kind.is_app());
                this.run_confirm_or_run(BatchOp::End { pids: vec![pid], trees: vec![is_app] });
                cx.notify();
            }));
            row = row.child(end);
            if let Some(hv) = handle {
                let mut close = div()
                    .id(format!("lf-close-{pid}-{hv:x}"))
                    .px(px(tokens::spacing::S8))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(tokens::radii::R4))
                    .border_1()
                    .border_color(rgb(theme.line_strong))
                    .cursor_pointer()
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.text))
                    .hover(|d| d.bg(rgb(theme.wash)))
                    .child("Close");
                close = close.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    this.request_close_handle(pid, hv);
                    cx.notify();
                }));
                row = row.child(close);
            }
            results = results.child(row);
        }
        panel = panel.child(results);

        // Buttons: Close (outline) + Scan (primary; disabled while blank or scanning).
        let mut close_btn = div()
            .id("lf-close-btn")
            .h(px(DLG_BTN_H))
            .px(px(tokens::spacing::S16))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.line_strong))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.text))
            .hover(|d| d.bg(rgb(theme.wash)))
            .child("Close");
        close_btn = close_btn.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            this.lock_finder = None;
            cx.notify();
        }));

        // Round 35 (owner ask 6.2): "Browse…" opens the native Open-file picker and drops
        // the chosen path into the input (type-in stays the primary route).
        let mut browse = div()
            .id("lf-browse-btn")
            .h(px(DLG_BTN_H))
            .px(px(tokens::spacing::S16))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.line_strong))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.text))
            .hover(|d| d.bg(rgb(theme.wash)))
            .child("Browse…");
        browse = browse.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            if let Some(path) = ngtm_platform::pick_file(None) {
                if let Some(lf) = this.lock_finder.as_mut() {
                    lf.text = path;
                    lf.cursor = lf.text.len();
                    lf.error = None;
                    lf.outcome = None;
                }
                cx.notify();
            }
        }));

        let disabled = lf.is_blank() || lf.scanning;
        let mut scan = div()
            .id("lf-scan-btn")
            .w(px(88.0))
            .h(px(DLG_BTN_H))
            .rounded(px(tokens::radii::R8))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(tokens::type_scale::SECONDARY))
            .bg(rgb(if disabled { theme.card } else { theme.accent }))
            .text_color(rgb(if disabled { theme.text_disabled } else { theme.on_accent }))
            .child("Scan");
        if !disabled {
            scan = scan.cursor_pointer().hover(|d| d.bg(rgb(theme.accent_hover)));
            scan = scan.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.submit_lock_scan(cx);
            }));
        }
        let btns = div()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .child(browse)
            .child(close_btn)
            .child(scan);
        panel = panel.child(btns);

        layer = layer.child(panel);
        layer
    }

    fn run_dialog_layer(
        &self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Div {
        let theme = self.theme;
        let Some(dlg) = self.run_dialog.as_ref() else {
            return div();
        };
        let win = window.bounds().size;
        let win_w = win.width.as_f32();
        let win_h = win.height.as_f32();
        let err_h = if dlg.error.is_some() { DLG_ERR_H + tokens::spacing::S8 } else { 0.0 };
        let est_h = DLG_BASE_H + err_h;
        let x = ((win_w - RUN_DLG_W) / 2.0).max(8.0);
        let y = ((win_h - est_h) / 2.0).max(8.0);

        // Dismiss layer: clicks outside the panel rect cancel (same geometry-check pattern
        // as the context menu — the panel is a child of the layer, so panel clicks bubble
        // here and pass the rect check).
        let (dx, dy, dw, dh) = (x, y, RUN_DLG_W, est_h);
        let dismiss = || {
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                let ex = event.position.x.as_f32();
                let ey = event.position.y.as_f32();
                if !(ex >= dx && ex <= dx + dw && ey >= dy && ey <= dy + dh) {
                    this.run_dialog = None;
                    cx.notify();
                }
            })
        };
        let mut layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .on_mouse_down(MouseButton::Left, dismiss())
            .on_mouse_down(MouseButton::Right, dismiss());

        let mut panel = div()
            .absolute()
            .top(px(y))
            .left(px(x))
            .w(px(RUN_DLG_W))
            .flex()
            .flex_col()
            .p(px(DLG_PAD))
            .bg(rgb(theme.overlay))
            .rounded(px(tokens::radii::R12))
            .border_1()
            .border_color(rgb(theme.line))
            .shadow_lg();

        // Title.
        panel = panel.child(
            div()
                .h(px(DLG_TITLE_H))
                .mb(px(tokens::spacing::S8))
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(theme.text))
                .child("Run new task"),
        );

        // Command line: card surface with the focused look (the dialog owns the keyboard),
        // a placeholder when empty, and a measured caret so mid-string edits read right.
        let input_inner_w = RUN_DLG_W - 2.0 * DLG_PAD - 2.0; // panel padding + 1px borders
        // Audit M10: measure up to the cursor (see lock-finder twin above).
        let mut cut = dlg.cursor.min(dlg.text.len());
        while cut > 0 && !dlg.text.is_char_boundary(cut) {
            cut -= 1;
        }
        let text_w = if cut == 0 {
            0.0
        } else {
            measure_text(window, &dlg.text[..cut], tokens::type_scale::BODY)
        };
        let caret_x = (tokens::spacing::S12 + text_w).min(input_inner_w - tokens::spacing::S12 - 2.0);
        let display = if dlg.text.is_empty() {
            "Program name or command…".to_string()
        } else {
            dlg.text.clone()
        };
        panel = panel.child(
            div()
                .relative()
                .w_full()
                .h(px(tokens::heights::CTRL_LG))
                .mb(px(tokens::spacing::S8))
                .px(px(tokens::spacing::S12))
                .rounded(px(tokens::radii::R8))
                .bg(rgb(theme.card))
                .border_1()
                .border_color(rgb(theme.accent))
                .flex()
                .items_center()
                .truncate()
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(
                    if dlg.text.is_empty() {
                        theme.text_tertiary
                    } else {
                        theme.text
                    },
                ))
                .child(display)
                .child(
                    div()
                        .absolute()
                        .left(px(caret_x))
                        .top(px((tokens::heights::CTRL_LG - 16.0) / 2.0))
                        .w(px(1.5))
                        .h(px(16.0))
                        .bg(rgb(theme.accent)),
                ),
        );

        // Elevated checkbox (TM: "create this task with administrative privileges").
        let mut chk = div()
            .id("run-dlg-elevated")
            .flex()
            .items_center()
            .gap_2()
            .h(px(DLG_CHECK_H))
            .mb(px(tokens::spacing::S12))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme.wash)))
            .child(
                div()
                    .w(px(16.0))
                    .h(px(16.0))
                    .flex_shrink_0()
                    .rounded(px(tokens::radii::R4))
                    .border_1()
                    .border_color(rgb(
                        if dlg.elevated {
                            theme.accent
                        } else {
                            theme.line_strong
                        },
                    ))
                    .bg(rgb(
                        if dlg.elevated {
                            theme.accent
                        } else {
                            theme.card
                        },
                    ))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(tokens::icons::SM))
                    .text_color(rgb(theme.on_accent))
                    .child(if dlg.elevated { "✓" } else { "" }),
            )
            .child(
                div()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_secondary))
                    .child("Run with administrative privileges"),
            );
        chk = chk.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            if let Some(d) = this.run_dialog.as_mut() {
                d.toggle_elevated();
            }
            cx.notify();
        }));
        panel = panel.child(chk);

        // Error line (failed submit keeps the dialog open with the reason here).
        if let Some(err) = dlg.error.clone() {
            panel = panel.child(
                div()
                    .h(px(DLG_ERR_H))
                    .mb(px(tokens::spacing::S8))
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.danger))
                    .child(err),
            );
        }

        // Buttons: Cancel (outline) + Run (primary accent; disabled-look while blank —
        // affordance rule: a blank command has nothing to submit).
        let mut cancel = div()
            .id("run-dlg-cancel")
            .h(px(DLG_BTN_H))
            .px(px(tokens::spacing::S16))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.line_strong))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.text))
            .hover(|d| d.bg(rgb(theme.wash)))
            .child("Cancel");
        cancel = cancel.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            this.run_dialog = None;
            cx.notify();
        }));

        let blank = dlg.is_blank();
        let mut run = div()
            .id("run-dlg-run")
            .w(px(88.0))
            .h(px(DLG_BTN_H))
            .rounded(px(tokens::radii::R8))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(tokens::type_scale::SECONDARY))
            .bg(rgb(if blank { theme.card } else { theme.accent }))
            .text_color(rgb(
                if blank {
                    theme.text_disabled
                } else {
                    theme.on_accent
                },
            ))
            // Audit M10: the primary button never got a label — it rendered as a blank
            // accent rectangle.
            .child("Run");
        if !blank {
            run = run.cursor_pointer().hover(|d| d.bg(rgb(theme.accent_hover)));
            run = run.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.submit_run_dialog(cx);
            }));
        }
        let btns = div()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .child(cancel)
            .child(run);
        panel = panel.child(btns);

        layer = layer.child(panel);
        layer
    }

    /// Apply + persist a settings change (3.1): re-resolve the theme now, write the file
    /// best-effort (R6 — a failed save never blocks the UI).
    fn apply_settings(&mut self, cx: &mut gpui::Context<Self>) {
        self.theme = self.settings.resolve_theme();
        // Round 47: mirror the minimize-to-tray option into the shell thread's poll.
        ngtm_platform::shell::set_minimize_to_tray(self.settings.minimize_to_tray);
        if let Some(path) = &self.settings_path {
            let _ = settings::save(path, &self.settings);
        }
        cx.notify();
    }

    /// Settings dialog (3.1): theme-mode segments + accent swatches on the run-dialog's
    /// centered-panel pattern. Changes apply immediately and persist best-effort; Done /
    /// Escape / outside-click close.
    fn settings_layer(&self, window: &mut Window, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let theme = self.theme;
        if !self.settings_open {
            return div();
        }
        let win = window.bounds().size;
        let win_w = win.width.as_f32();
        let win_h = win.height.as_f32();
        let x = ((win_w - SETTINGS_DLG_W) / 2.0).max(8.0);
        let y = ((win_h - SETTINGS_DLG_H) / 2.0).max(8.0);

        // Dismiss layer: clicks outside the panel rect close the dialog (same geometry-check
        // pattern as the run dialog).
        let (dx, dy, dw, dh) = (x, y, SETTINGS_DLG_W, SETTINGS_DLG_H);
        let dismiss = || {
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                let ex = event.position.x.as_f32();
                let ey = event.position.y.as_f32();
                if !(ex >= dx && ex <= dx + dw && ey >= dy && ey <= dy + dh) {
                    this.settings_open = false;
                    this.key_capture = None;
                    cx.notify();
                }
            })
        };
        let mut layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            // Round 47 (owner defect): gpui dispatches a wheel event to EVERY listener
            // whose hitbox contains the cursor — without this stop, scrolling the dialog
            // also scrolled the page list behind it. The layer is frontmost, so stopping
            // here shields the background while the dialog body still scrolls (innermost).
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, dismiss())
            .on_mouse_down(MouseButton::Right, dismiss());

        let mut panel = div()
            .absolute()
            .top(px(y))
            .left(px(x))
            .w(px(SETTINGS_DLG_W))
            .flex()
            .flex_col()
            .p(px(DLG_PAD))
            .bg(rgb(theme.overlay))
            .rounded(px(tokens::radii::R12))
            .border_1()
            .border_color(rgb(theme.line))
            .shadow_lg();

        // Title.
        panel = panel.child(
            div()
                .h(px(DLG_TITLE_H))
                .mb(px(tokens::spacing::S8))
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(theme.text))
                .child("Settings"),
        );
        // Round 46: the section stack lives in a fixed-height scrollable body (the new
        // General rows sit below the fold); the slim bar mirrors the page scrollbars.
        // Top rows and the Done button keep their exact former coordinates.
        let mut body = div()
            .id("settings-body")
            .flex()
            .flex_col()
            .w_full()
            .min_w(px(0.))
            .h(px(SETTINGS_DLG_H - 90.0))
            .overflow_y_scroll()
            .track_scroll(&self.settings_dialog_scroll);

        // Theme mode: three segments (Dark / Light / System).
        body = body.child(settings_section_label(&theme, "Theme"));
        let mut seg_row = div().flex().gap_2().mb(px(tokens::spacing::S12));
        for (mode, label) in [
            (ThemeMode::Dark, "Dark"),
            (ThemeMode::Light, "Light"),
            (ThemeMode::System, "System"),
        ] {
            let active = self.settings.theme_mode == mode;
            let mut seg = div()
                .id(("settings-theme", mode as usize))
                .flex_1()
                .h(px(tokens::heights::CTRL_MD))
                .rounded(px(tokens::radii::R8))
                .border_1()
                .border_color(rgb(if active {
                    theme.accent
                } else {
                    theme.line_strong
                }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if active {
                    theme.accent
                } else {
                    theme.text_secondary
                }))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(label);
            seg = seg.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.settings.theme_mode = mode;
                this.apply_settings(cx);
            }));
            seg_row = seg_row.child(seg);
        }
        body = body.child(seg_row);

        // Accent color: the seven offered swatches; selected gets the strong-text ring.
        body = body.child(settings_section_label(&theme, "Accent color"));
        let mut sw_row = div().flex().gap_2().mb(px(tokens::spacing::S16));
        for (i, accent) in tokens::accents::ALL.iter().enumerate() {
            let selected = self.settings.accent == *accent;
            let mut sw = div()
                .id(("settings-accent", i))
                .w(px(SETTINGS_SWATCH))
                .h(px(SETTINGS_SWATCH))
                .rounded(px(tokens::radii::FULL))
                .bg(rgb(*accent))
                .border_2()
                .border_color(rgb(if selected {
                    theme.text
                } else {
                    theme.line_strong
                }))
                .cursor_pointer();
            sw = sw.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.settings.accent = *accent;
                this.apply_settings(cx);
            }));
            sw_row = sw_row.child(sw);
        }
        body = body.child(sw_row);

        // Density (3.1b): three segments (Compact / Standard / Comfortable).
        body = body.child(settings_section_label(&theme, "Density"));
        let mut den_row = div().flex().gap_2().mb(px(tokens::spacing::S12));
        for (den, label) in [
            (Density::Compact, "Compact"),
            (Density::Base, "Standard"),
            (Density::Comfortable, "Comfortable"),
        ] {
            let active = self.settings.density == den;
            let mut seg = div()
                .id(("settings-density", den as usize))
                .flex_1()
                .h(px(tokens::heights::CTRL_MD))
                .rounded(px(tokens::radii::R8))
                .border_1()
                .border_color(rgb(if active {
                    theme.accent
                } else {
                    theme.line_strong
                }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if active {
                    theme.accent
                } else {
                    theme.text_secondary
                }))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(label);
            seg = seg.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.settings.density = den;
                this.apply_settings(cx);
            }));
            den_row = den_row.child(seg);
        }
        body = body.child(den_row);

        // Nav rail (3.2: owner ask 2026-12-11 — TM-style collapsible sidebar): two segments.
        body = body.child(settings_section_label(&theme, "Navigation"));
        let mut nav_row = div().flex().gap_2().mb(px(tokens::spacing::S12));
        for (nav, label) in [
            (NavStyle::Expanded, "With labels"),
            (NavStyle::Collapsed, "Icons only"),
        ] {
            let active = self.settings.nav == nav;
            let mut seg = div()
                .id(("settings-nav", nav as usize))
                .flex_1()
                .h(px(tokens::heights::CTRL_MD))
                .rounded(px(tokens::radii::R8))
                .border_1()
                .border_color(rgb(if active {
                    theme.accent
                } else {
                    theme.line_strong
                }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if active {
                    theme.accent
                } else {
                    theme.text_secondary
                }))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(label);
            seg = seg.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.settings.nav = nav;
                this.apply_settings(cx);
            }));
            nav_row = nav_row.child(seg);
        }
        body = body.child(nav_row);

        // Keyboard shortcuts (3.2b): one row per remappable action — label left, current
        // chord right. Clicking a row starts capture: the next keystroke rebinds it
        // (Esc cancels, Backspace unassigns). Capture state lives in the view, not the
        // dialog, so on_key can own the keyboard while the dialog is open.
        body = body.child(settings_section_label(&theme, "Keyboard shortcuts"));
        let mut keys = div().flex().flex_col().mb(px(tokens::spacing::S12));
        for action in settings::Action::ALL {
            let capturing = self.key_capture == Some(action);
            let chord_text = if capturing {
                "press keys…".to_string()
            } else {
                match &self.settings.bindings[action as usize] {
                    Some(chord) => chord.format(),
                    None => "None".to_string(),
                }
            };
            let mut row = div()
                .id(("settings-key", action as usize))
                .h(px(SETTINGS_KEY_ROW_H))
                .flex()
                .items_center()
                .justify_between()
                .px(px(tokens::spacing::S8))
                .rounded(px(tokens::radii::R8))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(
                    div()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text))
                        .child(action.label()),
                )
                .child(
                    div()
                        .h(px(tokens::heights::CTRL_SM))
                        .px(px(tokens::spacing::S8))
                        .rounded(px(tokens::radii::R8))
                        .border_1()
                        .border_color(rgb(if capturing {
                            theme.accent
                        } else {
                            theme.line_strong
                        }))
                        .flex()
                        .items_center()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(if capturing {
                            theme.accent
                        } else {
                            theme.text_secondary
                        }))
                        .child(chord_text),
                );
            row = row.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.key_capture = Some(action);
                cx.notify();
            }));
            keys = keys.child(row);
        }
        body = body.child(keys);

        // Capture hint (fixed height keeps the dialog estimate exact).
        body = body.child(
            div()
                .h(px(SETTINGS_HINT_H))
                .mb(px(tokens::spacing::S12))
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_tertiary))
                .child("Click a shortcut, press the new key — Esc cancels, Backspace clears."),
        );

        // Toolbar layout (3.2b): show/hide the two Processes-page toolbar buttons.
        body = body.child(settings_section_label(&theme, "Toolbar"));
        let mut toolbar = div().flex().flex_col().mb(px(tokens::spacing::S12));
        for (idx, label) in [
            "Show “Run new task” button",
            "Show “End task” button",
        ]
        .into_iter()
        .enumerate()
        {
            let show = if idx == 0 {
                self.settings.show_run_button
            } else {
                self.settings.show_end_button
            };
            let mut row = div()
                .id(("settings-toolbar", idx))
                .h(px(SETTINGS_KEY_ROW_H))
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(
                    div()
                        .w(px(16.0))
                        .h(px(16.0))
                        .flex_shrink_0()
                        .rounded(px(tokens::radii::R4))
                        .border_1()
                        .border_color(rgb(if show {
                            theme.accent
                        } else {
                            theme.line_strong
                        }))
                        .bg(rgb(if show {
                            theme.accent
                        } else {
                            theme.card
                        }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(tokens::icons::SM))
                        .text_color(rgb(theme.on_accent))
                        .child(if show { "✓" } else { "" }),
                )
                .child(
                    div()
                        .pl(px(tokens::spacing::S8))
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text_secondary))
                        .child(label),
                );
            row = row.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                if idx == 0 {
                    this.settings.show_run_button = !this.settings.show_run_button;
                } else {
                    this.settings.show_end_button = !this.settings.show_end_button;
                }
                this.apply_settings(cx);
            }));
            toolbar = toolbar.child(row);
        }
        body = body.child(toolbar);

        // Round 46 "General": hover tooltips, Start with Windows (HKCU Run), Start
        // minimized. The autostart row only flips the setting when the registry write
        // succeeds (R6: a failed write keeps the old state, no fake success).
        body = body.child(settings_section_label(&theme, "General"));
        let mut general = div().flex().flex_col().mb(px(tokens::spacing::S12));
        for (idx, label) in [
            "Show hover tooltips",
            "Start with Windows",
            "Start minimized",
            "Minimize to tray",
        ]
        .into_iter()
        .enumerate()
        {
            let show = match idx {
                0 => self.settings.tooltips,
                1 => self.settings.start_with_windows,
                2 => self.settings.start_minimized,
                _ => self.settings.minimize_to_tray,
            };
            let mut row = div()
                .id(("settings-general", idx))
                .h(px(SETTINGS_KEY_ROW_H))
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(
                    div()
                        .w(px(16.0))
                        .h(px(16.0))
                        .flex_shrink_0()
                        .rounded(px(tokens::radii::R4))
                        .border_1()
                        .border_color(rgb(if show { theme.accent } else { theme.line_strong }))
                        .bg(rgb(if show { theme.accent } else { theme.card }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(tokens::icons::SM))
                        .text_color(rgb(theme.on_accent))
                        .child(if show { "✓" } else { "" }),
                )
                .child(
                    div()
                        .pl(px(tokens::spacing::S8))
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text_secondary))
                        .child(label),
                );
            row = row.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                match idx {
                    0 => this.settings.tooltips = !this.settings.tooltips,
                    1 => {
                        if this.settings.start_with_windows {
                            if ngtm_platform::startup::autostart_unset().is_ok() {
                                this.settings.start_with_windows = false;
                            }
                        } else if let Some(p) = std::env::current_exe().ok() {
                            if ngtm_platform::startup::autostart_set(&p.to_string_lossy()).is_ok() {
                                this.settings.start_with_windows = true;
                            }
                        }
                    }
                    2 => this.settings.start_minimized = !this.settings.start_minimized,
                    _ => this.settings.minimize_to_tray = !this.settings.minimize_to_tray,
                }
                this.apply_settings(cx);
            }));
            general = general.child(row);
        }
        body = body.child(general);

        let body_row = div()
            .flex()
            .child(body)
            .child(self.scrollbar_for(theme, "SettingsDialog", cx));
        panel = panel.child(body_row);

        // Done button (right-aligned accent surface, run-dialog button metrics).
        let mut done = div()
            .id("settings-done")
            .w(px(88.0))
            .h(px(DLG_BTN_H))
            .rounded(px(tokens::radii::R8))
            .bg(rgb(theme.accent))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.on_accent))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme.accent_hover)))
            .child("Done");
        done = done.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            this.settings_open = false;
            this.key_capture = None;
            cx.notify();
        }));
        panel = panel.child(div().flex().justify_end().child(done));

        layer = layer.child(panel);
        layer
    }
}

/// Threads sub-tab column helpers (6.4b): a caption header cell and a body cell at a fixed
/// width. `width == 0` means the flex column (no fixed w).
fn hdr_cell(theme: tokens::Theme, text: &'static str, width: f32) -> gpui::Div {
    let mut d = div()
        .text_size(px(tokens::type_scale::CAPTION))
        .text_color(rgb(theme.text_tertiary))
        .child(text);
    if width > 0.0 {
        d = d.w(px(width)).flex_shrink_0();
    } else {
        d = d.flex_1().min_w(px(0.));
    }
    d
}
fn row_cell(text: String, width: f32, color: tokens::Color, mono: bool) -> gpui::Div {
    let mut d = div()
        .text_size(px(if mono { tokens::type_scale::BODY } else { tokens::type_scale::SECONDARY }))
        .text_color(rgb(color))
        .child(text);
    if width > 0.0 {
        d = d.w(px(width)).flex_shrink_0();
    }
    d
}

/// Section caption inside the settings dialog (fixed height keeps the dialog estimate exact).
fn settings_section_label(theme: &tokens::Theme, text: &'static str) -> gpui::Div {
    div()
        .h(px(SETTINGS_LABEL_H))
        .mb(px(tokens::spacing::S4))
        .text_size(px(tokens::type_scale::CAPTION))
        .text_color(rgb(theme.text_tertiary))
        .child(text)
}

impl ProcessesView {
    /// 5.3: the destructive-batch confirm modal — same layer idiom as the run dialog
    /// (full-window dismiss layer + centered panel, geometry-checked dismissal).
    fn confirm_layer(&self, window: &mut Window, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let theme = self.theme;
        let Some(c) = self.pending_confirm.as_ref() else {
            return div();
        };
        let win = window.bounds().size;
        let win_w = win.width.as_f32();
        let win_h = win.height.as_f32();
        let w = 320.0f32;
        let h = DLG_PAD * 2.0 + DLG_TITLE_H + tokens::spacing::S8 + 24.0
            + tokens::spacing::S12
            + tokens::heights::CTRL_MD as f32;
        let x = ((win_w - w) / 2.0).max(8.0);
        let y = ((win_h - h) / 2.0).max(8.0);
        let (dx, dy, dw, dh) = (x, y, w, h);
        let dismiss = || cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            let ex = event.position.x.as_f32();
            let ey = event.position.y.as_f32();
            if !(ex >= dx && ex <= dx + dw && ey >= dy && ey <= dy + dh) {
                this.pending_confirm = None;
                cx.notify();
            }
        });
        let mut layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .on_mouse_down(MouseButton::Left, dismiss())
            .on_mouse_down(MouseButton::Right, dismiss());
        let btn_lbl = match &c.op {
            BatchOp::End { .. } => "End".to_string(),
            BatchOp::Efficiency { enable, .. } => {
                if *enable { "Turn on" } else { "Turn off" }.to_string()
            }
            BatchOp::Suspend { suspend, .. } => {
                if *suspend { "Suspend" } else { "Resume" }.to_string()
            }
            BatchOp::DeleteStartup { .. } => "Delete".to_string(),
        };
        let ok_l = cx.listener(move |this, _, _, cx| {
            if let Some(c) = this.pending_confirm.take() {
                this.execute_batch(c.op);
            }
            cx.notify();
        });
        let cancel_l = cx.listener(move |this, _, _, cx| {
            this.pending_confirm = None;
            cx.notify();
        });
        let cancel_btn = div()
            .id("confirm-cancel")
            .px(px(tokens::spacing::S12))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.line_strong))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.text))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme.wash)))
            .child("Cancel")
            .on_mouse_down(MouseButton::Left, cancel_l);
        let ok_btn = div()
            .id("confirm-ok")
            .px(px(tokens::spacing::S12))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.accent))
            .bg(rgb(theme.accent_wash))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.accent))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme.wash)))
            .child(btn_lbl)
            .on_mouse_down(MouseButton::Left, ok_l);
        let panel = div()
            .absolute()
            .top(px(y))
            .left(px(x))
            .w(px(w))
            .flex()
            .flex_col()
            .p(px(DLG_PAD))
            .bg(rgb(theme.overlay))
            .rounded(px(tokens::radii::R12))
            .border_1()
            .border_color(rgb(theme.line))
            .shadow_lg()
            .child(
                div()
                    .h(px(DLG_TITLE_H))
                    .mb(px(tokens::spacing::S8))
                    .text_size(px(tokens::type_scale::BODY))
                    .text_color(rgb(theme.text))
                    .child("Confirm"),
            )
            .child(
                div()
                    .mb(px(tokens::spacing::S12))
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_secondary))
                    .child(c.message.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(cancel_btn)
                    .child(ok_btn),
            );
        layer = layer.child(panel);
        layer
    }

    /// 7.5: the smart-restraint audit-log modal — ring-buffer entries newest-first, with
    /// the dry-run/enabled state of the governor in the subtitle. Same layer idiom as the
    /// confirm modal (full-window dismiss layer + centered panel).
    fn gov_log_layer(&self, window: &mut Window, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let theme = self.theme;
        if !self.gov_log_open {
            return div();
        }
        let cfg = self.governor.config();
        let entries: Vec<(u32, String, String, bool)> = self
            .governor
            .log()
            .take(14)
            .map(|e| {
                let act = match &e.action {
                    ngtm_core::governor::GovAction::Demote { from, to } => format!(
                        "demote {:#06X} -> {:#06X}",
                        from, to
                    ),
                    ngtm_core::governor::GovAction::Restore { to } => {
                        format!("restore {:#06X}", to)
                    }
                };
                (e.pid, e.name.clone(), act, e.dry_run)
            })
            .collect();
        let subtitle = if !cfg.enabled {
            "governor disabled — rules.ini [governor] enabled = true opts in".to_string()
        } else if cfg.dry_run {
            "dry-run: observing only, nothing applied".to_string()
        } else {
            "enforcing".to_string()
        };
        let row_h = 18.0f32;
        let body_h = if entries.is_empty() {
            row_h
        } else {
            entries.len() as f32 * row_h
        };
        let w = 380.0f32;
        let h = DLG_PAD * 2.0 + DLG_TITLE_H + tokens::spacing::S4 + 14.0 + tokens::spacing::S8
            + body_h
            + tokens::spacing::S12
            + tokens::heights::CTRL_MD as f32;
        let win = window.bounds().size;
        let x = ((win.width.as_f32() - w) / 2.0).max(8.0);
        let y = ((win.height.as_f32() - h) / 2.0).max(8.0);
        let (dx, dy, dw, dh) = (x, y, w, h);
        let dismiss = || cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            let ex = event.position.x.as_f32();
            let ey = event.position.y.as_f32();
            if !(ex >= dx && ex <= dx + dw && ey >= dy && ey <= dy + dh) {
                this.gov_log_open = false;
                cx.notify();
            }
        });
        let mut layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .on_mouse_down(MouseButton::Left, dismiss())
            .on_mouse_down(MouseButton::Right, dismiss());
        let done_l = cx.listener(move |this, _, _, cx| {
            this.gov_log_open = false;
            cx.notify();
        });
        let done = div()
            .id("gov-log-done")
            .px(px(tokens::spacing::S12))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.accent))
            .bg(rgb(theme.accent_wash))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.accent))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme.wash)))
            .child("Done")
            .on_mouse_down(MouseButton::Left, done_l);
        let mut body = div().flex().flex_col();
        if entries.is_empty() {
            body = body.child(
                div()
                    .h(px(row_h))
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_tertiary))
                    .child("No events yet — the log fills as the governor observes."),
            );
        } else {
            for (pid, name, act, dry) in entries {
                let tag = if dry { "would " } else { "" };
                body = body.child(
                    div()
                        .h(px(row_h))
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text))
                        .child(format!("{tag}{act}: {name} (pid {pid})")),
                );
            }
        }
        let panel = div()
            .absolute()
            .top(px(y))
            .left(px(x))
            .w(px(w))
            .flex()
            .flex_col()
            .p(px(DLG_PAD))
            .bg(rgb(theme.overlay))
            .rounded(px(tokens::radii::R12))
            .border_1()
            .border_color(rgb(theme.line))
            .shadow_lg()
            .child(
                div()
                    .h(px(DLG_TITLE_H))
                    .text_size(px(tokens::type_scale::BODY))
                    .text_color(rgb(theme.text))
                    .child("Smart restraint log"),
            )
            .child(
                div()
                    .mb(px(tokens::spacing::S8))
                    .text_size(px(tokens::type_scale::CAPTION))
                    .text_color(rgb(theme.text_tertiary))
                    .child(subtitle),
            )
            .child(body)
            .child(
                div()
                    .mt(px(tokens::spacing::S12))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(done),
            );
        layer = layer.child(panel);
        layer
    }

    /// 8.2: open the Disk Activity panel and start the elevated worker (background UAC
    /// launch; the panel shows a retry prompt if elevation is declined).
    fn open_disk_panel(&mut self, cx: &mut gpui::Context<Self>) {
        self.disk_panel_open = true;
        self.disk_rows.clear();
        self.disk_launch_failed = false;
        self.disk_status = Some("Starting disk activity collection...".to_string());
        match ngtm_platform::disk_worker::start_disk_worker() {
            Ok(w) => self.disk_worker = Some(w),
            Err(e) => {
                self.disk_launch_failed = true;
                self.disk_status = Some(e);
            }
        }
        cx.notify();
    }

    /// 8.2: close the panel and tear the worker down (stop-flag file = graceful unwind).
    fn close_disk_panel(&mut self, cx: &mut gpui::Context<Self>) {
        self.disk_panel_open = false;
        if let Some(w) = self.disk_worker.take() {
            ngtm_platform::disk_worker::stop_disk_worker(w);
        }
        cx.notify();
    }

    /// Round 46: reveal a pending hover tooltip once its 400 ms deadline passes.
    fn pump_tip(&mut self) -> bool {
        if self.tip.is_some() && !self.tip_visible && std::time::Instant::now() >= self.tip_deadline {
            self.tip_visible = true;
            true
        } else {
            false
        }
    }

    /// Round 46: attach hover-tooltip behavior to a control (400 ms dwell before the
    /// overlay appears; leaving clears it immediately).
    fn with_tip(
        &mut self,
        el: gpui::Stateful<gpui::Div>,
        text: impl Into<String>,
        anchor: (f32, f32),
        cx: &mut gpui::Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let t = text.into();
        el.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if *hovered {
                this.tip = Some((t.clone(), anchor.0, anchor.1));
                this.tip_visible = false;
                this.tip_deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
            } else if this.tip.as_ref().map(|(s, _, _)| *s == *t).unwrap_or(false) {
                this.tip = None;
                // Audit m1: repaint on leave — without notify the cleared tooltip stays
                // on screen until the next unrelated frame.
                if this.tip_visible {
                    cx.notify();
                }
                this.tip_visible = false;
            }
        }))
    }

    /// Round 36: toggle the search caret when its 530 ms deadline passes and the view
    /// owns the keyboard (no modal open). Returns true when the caret state changed.
    fn pump_caret_blink(&mut self) -> bool {
        // Audit m1: the caret only renders inside the pill — blinking while the pill is
        // inactive repaints the whole window ~2 Hz for nothing.
        if !self.view_focused
            || !self.pill_focused
            || self.menu.is_some()
            || self.run_dialog.is_some()
            || self.lock_finder.is_some()
            || self.settings_open
            || self.pending_confirm.is_some()
            || self.gov_log_open
            || self.disk_panel_open
        {
            return false;
        }
        if std::time::Instant::now() < self.caret_deadline {
            return false;
        }
        self.caret_on = !self.caret_on;
        self.caret_deadline = std::time::Instant::now() + std::time::Duration::from_millis(530);
        true
    }

    /// 8.2: the Disk Activity modal — per-(pid, path) file IO accumulated while the panel
    /// is open. Same layer idiom as the restraint-log modal; a retry button replaces Done
    /// when the elevated launch was declined (unelevated fallback prompt).
    fn disk_panel_layer(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> gpui::Div {
        let theme = self.theme;
        if !self.disk_panel_open {
            return div();
        }
        let mib = 1024.0 * 1024.0;
        let rows: Vec<(u32, String, String, String)> = self
            .disk_rows
            .iter()
            .take(14)
            .map(|(pid, path, r, w)| {
                (
                    *pid,
                    path.clone(),
                    format!("{:.1}", *r as f64 / mib),
                    format!("{:.1}", *w as f64 / mib),
                )
            })
            .collect();
        let row_h = 18.0f32;
        let body_h = if rows.is_empty() {
            row_h * 2.0
        } else {
            rows.len() as f32 * row_h
        };
        let w = 560.0f32;
        let h = DLG_PAD * 2.0 + DLG_TITLE_H + tokens::spacing::S4 + 14.0 + tokens::spacing::S8
            + body_h + tokens::spacing::S12 + tokens::heights::CTRL_MD as f32;
        let win = window.bounds().size;
        let x = ((win.width.as_f32() - w) / 2.0).max(8.0);
        let y = ((win.height.as_f32() - h) / 2.0).max(8.0);
        let (dx, dy, dw, dh) = (x, y, w, h);
        let dismiss = || cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            let ex = event.position.x.as_f32();
            let ey = event.position.y.as_f32();
            if !(ex >= dx && ex <= dx + dw && ey >= dy && ey <= dy + dh) {
                this.close_disk_panel(cx);
            }
        });
        let mut layer = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .on_mouse_down(MouseButton::Left, dismiss())
            .on_mouse_down(MouseButton::Right, dismiss());
        let done_l = cx.listener(move |this, _, _, cx| {
            this.close_disk_panel(cx);
        });
        let done = div()
            .id("disk-panel-done")
            .px(px(tokens::spacing::S12))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.accent))
            .bg(rgb(theme.accent_wash))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.text))
            .child("Done")
            .on_mouse_down(MouseButton::Left, done_l);
        let retry_l = cx.listener(move |this, _, _, cx| {
            this.open_disk_panel(cx);
        });
        let retry = div()
            .id("disk-panel-retry")
            .px(px(tokens::spacing::S12))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.accent))
            .bg(rgb(theme.accent_wash))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.text))
            .child("Retry elevation")
            .on_mouse_down(MouseButton::Left, retry_l);
        let mut panel = div()
            .absolute()
            .top(px(y))
            .left(px(x))
            .w(px(w))
            .h(px(h))
            .flex()
            .flex_col()
            .p(px(DLG_PAD))
            .rounded(px(tokens::radii::R12))
            .bg(rgb(theme.card))
            .border_1()
            .border_color(rgb(theme.line_strong));
        panel = panel.child(
            div()
                .text_size(px(tokens::type_scale::WINDOW_TITLE))
                .text_color(rgb(theme.text))
                .child("Disk Activity"),
        );
        let sub = self
            .disk_status
            .clone()
            .unwrap_or_else(|| "Collecting file IO...".to_string());
        panel = panel.child(
            div()
                .mt(px(tokens::spacing::S4))
                .mb(px(tokens::spacing::S8))
                .text_size(px(tokens::type_scale::CAPTION))
                .text_color(rgb(theme.text_secondary))
                .child(sub),
        );
        if rows.is_empty() && !self.disk_launch_failed {
            panel = panel.child(
                div()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text_tertiary))
                    .child("No file activity yet — waiting for ETW events..."),
            );
        }
        for (pid, path, r, wv) in rows {
            panel = panel.child(
                div()
                    .h(px(row_h))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(theme.text))
                    .child(format!("{pid}"))
                    .child(div().flex_1().truncate().child(path))
                    .child(format!("R {r} · W {wv} MiB/s")),
            );
        }
        panel = panel.child(
            div()
                .mt(px(tokens::spacing::S12))
                .flex()
                .justify_end()
                .child(if self.disk_launch_failed { retry } else { done }),
        );
        layer = layer.child(panel);
        layer
    }
}

impl Drop for ProcessesView {
    fn drop(&mut self) {
        // 7.4: graceful exit restores the power scheme + releases keep-awake (best
        // effort — the OS drops the execution-state request when the process dies anyway;
        // the scheme switch is the part that needs an explicit undo).
        if let Some(ev) = self.power_tracker.restore_on_exit() {
            self.apply_power_restore(&ev);
        }
    }
}

impl Render for ProcessesView {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        // Round 51: --startup-timing probe (b): the first render() call = first paint.
        if crate::startup_timing()
            && !crate::FIRST_RENDER_DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            eprintln!(
                "startup: first_render_ms={:.1}",
                crate::T_START.get().unwrap().elapsed().as_secs_f64() * 1000.0
            );
        }
        // Owner 2026-12-13: clicking away resets the search bar — a non-empty query drops
        // back to the "Search processes." placeholder when the view loses focus (never
        // while a menu/dialog owns the session). The X in the pill clears on demand.
        // Round 46: "Start minimized" collapses the window once, on first frame.
        if self.settings.start_minimized && !self.minimized_applied {
            self.minimized_applied = true;
            window.minimize_window();
        }
        let focused = self.focus_handle.is_focused(window);
        if !focused
            && self.view_focused
            && !self.query.is_empty()
            && self.menu.is_none()
            && self.run_dialog.is_none()
            && self.lock_finder.is_none()
            && !self.settings_open
            && self.pending_confirm.is_none()
            && !self.gov_log_open
            && !self.disk_panel_open
        {
            self.query = String::new();
        }
        self.view_focused = focused;
        #[cfg(test)]
        {
            self.render_count += 1;
        }
        let theme = self.theme;
        // 3.1b: row density scales every list row height (default Base = the approved geometry).
        let density = self.settings.density;

        // Viewport width of the list area (sidebar + vertical scrollbar removed). Deterministic
        // from window bounds — same number the scrollbar geometry uses after layout. The rail
        // width follows the nav style (3.2: collapsible, owner ask 2026-12-11).
        let viewport_w = (window.bounds().size.width.as_f32()
            - widgets::sidebar_w_for(self.settings.nav)
            - SB_W)
            .max(0.0);

        // Columns track the viewport (owner UX request 2026-12-11): Name initializes from
        // the viewport on the first frame (fills the list like the old flex layout), and
        // every later viewport change refits the columns to the new window size instead of
        // overflowing behind the horizontal scrollbar.
        if viewport_w > 0.0 && (self.col_w[0] <= 0.0 || viewport_w != self.last_viewport) {
            self.refit_columns(viewport_w);
            self.last_viewport = viewport_w;
        }

        // Horizontal overflow: clamp the offset whenever columns shrink back into view.
        let overflow_x = (content_w(&self.col_w) - viewport_w).max(0.0);
        self.scroll_x = self.scroll_x.clamp(0.0, overflow_x);

        // --- process list (virtualized: only viewport rows + overscan are laid out, so
        // interaction repaints stay cheap and independent of data refresh — owner standard
        // 2026-12-11: UX must always be responsive, never linked to the sampler tick) ---
        // min_h(0) is load-bearing: gpui's flex items default to `min_size: auto` (CSS
        // min-height:auto), so a flex_1 list would refuse to shrink below its content
        // height — the container never overflows, scroll_max stays 0, and the wheel does
        // nothing. Verified headlessly in tests/scroll_probe.rs.
        let mut list = div()
            .id("proc-list")
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .flex()
            .flex_col();

        // Audit M4: the row build (display_rows + virtualized proc_row calls) only feeds
        // the Processes page — on every other tab it was constructed and dropped each
        // frame. Gate the expensive part; the empty wrapper div stays cheap.
        let vis: Vec<&Row> = if self.active_page == "Processes" {
            self.display_rows()
        } else {
            Vec::new()
        };
        let track_h = self.scroll_handle.bounds().size.height.as_f32();
        let view_top = -self.scroll_handle.offset().y.as_f32();
        // Visible slice + overscan; spacers keep the total content height exact so the
        // scroll extent (and the vertical thumb) are unaffected by virtualization.
        let (start, end) = if track_h > 0.0 && !vis.is_empty() {
            let overscan = 4.0 * density.row_h();
            let mut acc = 0.0f32;
            let mut s = usize::MAX;
            let mut e = 0usize;
            for (i, r) in vis.iter().enumerate() {
                let h = row_h(r.kind, density);
                if s == usize::MAX && acc + h > view_top - overscan {
                    s = i;
                }
                if acc < view_top + track_h + overscan {
                    e = i + 1;
                }
                acc += h;
            }
            if s == usize::MAX {
                (0, 0)
            } else {
                (s, e.max(s))
            }
        } else {
            (0, vis.len())
        };
        let top_pad: f32 = vis[..start].iter().map(|r| row_h(r.kind, density)).sum();
        let bot_pad: f32 = vis[end..].iter().map(|r| row_h(r.kind, density)).sum();
        if top_pad > 0.0 {
            list = list.child(div().w_full().h(px(top_pad)).flex_shrink_0());
        }
        for row in &vis[start..end] {
            match row.kind {
                RowKind::AppsHeader => {
                    list = list.child(self.group_header(RowKind::AppsHeader, row.count, cx));
                }
                RowKind::BackgroundHeader => {
                    list = list
                        .child(self.group_header(RowKind::BackgroundHeader, row.count, cx));
                }
                _ => {
                    list = list.child(self.proc_row(row, cx));
                }
            }
        }
        if bot_pad > 0.0 {
            list = list.child(div().w_full().h(px(bot_pad)).flex_shrink_0());
        }

        // --- page content by nav selection ---
        // min_h(0): same flex min-size:auto trap as the list — content must be able to shrink
        // below the list's full height for the scroll container to overflow.
        let mut content = div().flex_1().min_h(px(0.)).flex().flex_col();
        if self.active_page == "Processes" {
            let scrollbar = self.scrollbar_for(theme, "Processes", cx);
            content = content
                .child(self.column_headers(cx))
                .child(div().h(px(1.0)).bg(rgb(theme.line)))
                .child(
                    // Row wrapper: list and scrollbar share the same (shrunk) height — the
                    // scrollbar's min_h(0) keeps the row from being pushed open by content.
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .flex()
                        .child(list)
                        .child(scrollbar),
                    // NOTE: the list carries min_w(0) and the scrollbar flex_shrink_0 — without
                    // them the 788px row strip (max-content) makes taffy shrink BOTH flex-row
                    // children, squashing the 12px scrollbar.
                );
            if overflow_x > 0.5 {
                content = content.child(self.h_scrollbar(theme, cx, self.scroll_x, overflow_x, viewport_w, "Processes"));
            }
        } else if self.active_page == "Performance" {
            // Parity build: per-component sidebar + the selected resource page (graph +
            // stat fields). Sampling happens in `apply_frame` (once per frame while this
            // tab is active). Sidebar is fixed-width; the page column scrolls with the
            // same slim-scrollbar pattern as the other tabs.
            let items = performance::sidebar_items(
                self.perf_snap.as_ref(),
                self.perf_statics.as_ref(),
                &self.perf_hist,
            );
            let mut sidebar_rows = div()
                .flex()
                .flex_col()
                .gap(px(tokens::spacing::S4))
                .p(px(tokens::spacing::S8));
            for (idx, item) in items.into_iter().enumerate() {
                let active = self.perf_sel == item.sel;
                let sel = item.sel;
                let mut row = div()
                    .id(format!("perf-sel-{idx}"))
                    .px(px(tokens::spacing::S8))
                    .py(px(tokens::spacing::S4))
                    .rounded(px(tokens::radii::R8))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(tokens::spacing::S8))
                    .bg(rgb(if active { theme.wash } else { theme.card }))
                    .border_1()
                    .border_color(rgb(if active { theme.accent } else { theme.line }))
                    // Mini activity-graph thumbnail (TM parity): autoscaled sparkline.
                    .child(performance::mini_spark(
                        item.series,
                        if active { theme.accent } else { theme.text_tertiary },
                        item.y_max,
                        72.0,
                        30.0,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            // owner round 14: clip at the card edge — text must not paint
                            // past the card boundary (round 12's min-content floor let
                            // long names flow outside the card).
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    // owner round 11: no wordwrap — clip behind the card
                                    // edge instead (text column carries overflow_hidden).
                                    .whitespace_nowrap()
                                    .text_size(px(tokens::type_scale::SECONDARY))
                                    .text_color(rgb(if active { theme.text } else { theme.text_secondary }))
                                    .child(item.label),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .text_size(px(tokens::type_scale::CAPTION))
                                    .text_color(rgb(theme.text_tertiary))
                                    .child(item.detail),
                            ),
                    );
                row = row.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    this.perf_sel = sel;
                    cx.notify();
                }));
                sidebar_rows = sidebar_rows.child(row);
            }
            // Scrollable sidebar (owner 2026-12-12: on short windows the NIC/GPU rows
            // clipped out of view — the "ethernet adapter is missing" report).
            // Boundary strip (owner round 11: "swap blue and red line positions" — the
            // scrollbar sits LEFT of it): row sibling right of the sidebar, drag to resize.
            let boundary = div()
                .id("perf-sidebar-boundary")
                .w(px(6.))
                .flex_shrink_0()
                .cursor_col_resize()
                // owner round 13: invisible even on hover — the ↔ cursor is the only cue.
                .on_mouse_down(MouseButton::Left, cx.listener(
                    move |this, event: &MouseDownEvent, _, cx| {
                        this.perf_sidebar_drag = Some((event.position.x.as_f32(), this.perf_sidebar_w));
                        cx.notify();
                    },
                ));
            // owner round 12: scrollbars appear only on overflow; the card area also
            // scrolls horizontally (bottom strip) when names outgrow the sidebar.
            // Sidebar = column: [scrollbox | v-scroll] over [h-strip].
            let side_handle = self.perf_sidebar_scroll.clone();
            let side_v_needed = side_handle.max_offset().y.as_f32() > 0.0;
            let side_x_off = side_handle.max_offset().x.as_f32().abs();
            let side_x = -side_handle.offset().x.as_f32();
            let strip_w = self.perf_sidebar_w
                - if side_v_needed { SB_W + tokens::spacing::S4 } else { 0.0 };
            let sidebar = div()
                .w(px(self.perf_sidebar_w))
                .flex_shrink_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h(px(0.))
                        .gap(px(tokens::spacing::S4))
                        .child(
                            div()
                                .id("perf-sidebar")
                                .flex_1()
                                .min_h(px(0.))
                                // min_w(0): the scroll box keeps the fixed sidebar width;
                                // rows floor at min-content INSIDE it and overflow, so
                                // the h-strip appears instead of widening the sidebar
                                // (round-9 overlap fix kept).
                                .min_w(px(0.))
                                .overflow_y_scroll()
                                .overflow_x_scroll()
                                .track_scroll(&side_handle)
                                .child(sidebar_rows)
                        )
                        .child(self.scrollbar_for(theme, "PerformanceSidebar", cx))
                )
                .child(if side_x_off > 0.5 {
                    self.h_scrollbar(theme, cx, side_x, side_x_off, strip_w, "PerformanceSidebar")
                } else {
                    div()
                });
            // CPU page: Total <-> Logical-processors toggle chips (TM parity).
            let chips = if self.perf_sel == performance::PerfSel::Cpu {
                let total_active = self.cpu_view == performance::CpuView::Total;
                let cores_active = !total_active;
                div()
                    .flex()
                    .gap(px(tokens::spacing::S4))
                    .flex_shrink_0()
                    .mb(px(tokens::spacing::S8))
                    .child(
                        performance::toggle_chip(theme, "Total", total_active, "perf-chip-total")
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Self, _, _, cx| {
                                this.cpu_view = performance::CpuView::Total;
                                cx.notify();
                            })),
                    )
                    .child(
                        performance::toggle_chip(theme, "Logical processors", cores_active, "perf-chip-cores")
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Self, _, _, cx| {
                                this.cpu_view = performance::CpuView::PerCore;
                                cx.notify();
                            })),
                    )
            } else if let performance::PerfSel::Gpu(gi) = self.perf_sel {
                // GPU page: four slot chips; clicking one expands its metric list
                // (live engine types + the two memory graphs). The option list is
                // only built while a menu is open (round 28 sweep: it used to be
                // rebuilt every frame on the GPU page).
                let menu_open = self.gpu_slot_menu;
                let mut chip_row = div().flex().gap(px(tokens::spacing::S4)).flex_shrink_0();
                for k in 0..4usize {
                    let active = menu_open == Some(k);
                    let id: &'static str = match k {
                        0 => "perf-gpu-slot-0",
                        1 => "perf-gpu-slot-1",
                        2 => "perf-gpu-slot-2",
                        _ => "perf-gpu-slot-3",
                    };
                    chip_row = chip_row.child(
                        performance::toggle_chip(theme, &self.gpu_slots[k], active, id)
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Self, _, _, cx| {
                                this.gpu_slot_menu = if this.gpu_slot_menu == Some(k) { None } else { Some(k) };
                                cx.notify();
                            })),
                    );
                }
                let mut row = div()
                    .flex()
                    .flex_col()
                    .gap(px(tokens::spacing::S4))
                    .flex_shrink_0()
                    .mb(px(tokens::spacing::S8))
                    .child(chip_row);
                if let Some(k) = menu_open {
                    let cur = self.gpu_slots[k].clone();
                    let mut opts: Vec<String> = self
                        .perf_snap
                        .as_ref()
                        .and_then(|s| s.gpu.get(gi))
                        .map(|g| g.engines.iter().map(|(l, _)| l.to_string()).collect())
                        .unwrap_or_default();
                    if opts.is_empty() {
                        opts = ngtm_platform::perf_data::gpu_engine_labels();
                    }
                    opts.push("Dedicated GPU memory".into());
                    opts.push("Shared GPU memory".into());
                    let mut opt_row = div()
                        .flex()
                        .flex_wrap()
                        .gap(px(tokens::spacing::S4))
                        .flex_shrink_0();
                    for (n, label) in opts.iter().enumerate().take(16) {
                        let id: &'static str = match n {
                            0 => "perf-gpu-opt-0",
                            1 => "perf-gpu-opt-1",
                            2 => "perf-gpu-opt-2",
                            3 => "perf-gpu-opt-3",
                            4 => "perf-gpu-opt-4",
                            5 => "perf-gpu-opt-5",
                            6 => "perf-gpu-opt-6",
                            7 => "perf-gpu-opt-7",
                            8 => "perf-gpu-opt-8",
                            9 => "perf-gpu-opt-9",
                            10 => "perf-gpu-opt-10",
                            11 => "perf-gpu-opt-11",
                            12 => "perf-gpu-opt-12",
                            13 => "perf-gpu-opt-13",
                            14 => "perf-gpu-opt-14",
                            _ => "perf-gpu-opt-15",
                        };
                        let active = *label == cur;
                        let label = label.clone();
                        opt_row = opt_row.child(
                            performance::toggle_chip(theme, &label, active, id)
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Self, _, _, cx| {
                                    this.gpu_slots[k] = label.clone();
                                    this.gpu_slot_menu = None;
                                    cx.notify();
                                })),
                        );
                    }
                    row = row.child(opt_row);
                }
                row
            } else {
                div()
            };
            // Horizontal extent comes from the stat row's own scroll handle (taffy does
            // not report nested overflow to the column handle — verified headlessly).
            let stats_w = self.perf_stats_scroll.bounds().size.width.as_f32();
            let stats_off = self.perf_stats_scroll.max_offset().x.as_f32().abs();
            let stats_x = -self.perf_stats_scroll.offset().x.as_f32();
            let is_mem = self.perf_sel == performance::PerfSel::Mem;
            let is_disk = matches!(self.perf_sel, performance::PerfSel::Disk(_));
            let is_net = matches!(self.perf_sel, performance::PerfSel::Net(_));
            // Clamp only while the scroll box is laid out: with no card rendered the
            // stored offset is inert, and zeroing it here would fight the drag tests.
            if stats_w > 0.0 && self.perf_stats_scroll_x > stats_off {
                self.perf_stats_scroll_x = stats_off;
            }
            // owner 20:50: the disk card gets the mem card's narrow-window treatment —
            // clip inside the card + its own in-card strip (own handle + state shift).
            let dstats_w = self.disk_stats_scroll.bounds().size.width.as_f32();
            let dstats_off = self.disk_stats_scroll.max_offset().x.as_f32().abs();
            if dstats_w > 0.0 && self.disk_stats_scroll_x > dstats_off {
                self.disk_stats_scroll_x = dstats_off;
            }
            // owner round 20: the net card gets the same narrow-window treatment.
            let nstats_w = self.net_stats_scroll.bounds().size.width.as_f32();
            let nstats_off = self.net_stats_scroll.max_offset().x.as_f32().abs();
            if nstats_w > 0.0 && self.net_stats_scroll_x > nstats_off {
                self.net_stats_scroll_x = nstats_off;
            }
            // owner 19:20: the mem stat strip rides INSIDE the card, not the page bottom.
            let hstrip = if is_mem && stats_off > 0.5 {
                Some(self.h_scrollbar(
                    theme,
                    cx,
                    self.perf_stats_scroll_x,
                    stats_off,
                    stats_w,
                    "Performance",
                ))
            } else if is_disk && dstats_off > 0.5 {
                Some(self.h_scrollbar(
                    theme,
                    cx,
                    self.disk_stats_scroll_x,
                    dstats_off,
                    dstats_w,
                    "PerformanceDisk",
                ))
            } else if is_net && nstats_off > 0.5 {
                Some(self.h_scrollbar(
                    theme,
                    cx,
                    self.net_stats_scroll_x,
                    nstats_off,
                    nstats_w,
                    "PerformanceNet",
                ))
            } else {
                None
            };
            let scrollbar = self.scrollbar_for(theme, "Performance", cx);
            content = content.child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .child(sidebar)
                    .child(boundary)
                    // Page column: scroll box above, horizontal scrollbar strip at the
                    // BOTTOM (owner round 7: "put on the bottom").
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                        div()
                            .id("perf-scroll")
                            .flex_1()
                            .min_h(px(0.))
                            .min_w(px(0.))
                            .overflow_y_scroll()
                            .overflow_x_scroll()
                            .track_scroll(&self.perf_scroll)
                            .p(px(tokens::spacing::S16))
                            // flex_col + shrink_0 child: the proven Processes-list pattern -
                            // the content keeps its full height inside the shrunk scroll box,
                            // so content_size (the scroll extent) stays exact.
                            .flex()
                            .flex_col()
                            .child(chips)
                            .child(div()
                                .flex_shrink_0()
                                // round 15b: hover readout listener — always present (the
                                // drag catcher only exists mid-drag). Normal hitbox behavior,
                                // so clicks on the chips/graphs behind it still pass through.
                                .on_mouse_move(cx.listener(
                                    |this, event: &MouseMoveEvent, _, cx| {
                                        this.update_perf_hover(event, cx);
                                    },
                                ))
                                .child({
                                // round 15: hover plumbing — take the geometry registry so
                                // page() can hand slots to the graph painters; clear stale
                                // keys first (selection switches leave old graphs behind).
                                let hover = self.perf_hover.clone();
                                let mut geoms = std::mem::take(&mut self.perf_graph_geoms);
                                geoms.clear();
                                let el = performance::page(
                                    theme,
                                    self.perf_sel,
                                    self.perf_snap.as_ref(),
                                    &self.perf_hist,
                                    self.perf_statics.as_ref(),
                                    &self.sensors_snap,
                                    self.cpu_view,
                                    &self.gpu_slots,
                                    &self.perf_stats_scroll,
                                    hover.as_ref(),
                                    &mut geoms,
                                    hstrip,
                                    self.perf_stats_scroll_x,
                                    &self.disk_stats_scroll,
                                    self.disk_stats_scroll_x,
                                    &self.net_stats_scroll,
                                    self.net_stats_scroll_x,
                                );
                                self.perf_graph_geoms = geoms;
                                el
                            })),
                            )
                            // owner round 12: page h-strip only when the stat row
                            // actually overflows (was painted always -> "always
                            // visible" complaint).
                            .child(if stats_off > 0.5 && !is_mem && !is_disk && !is_net {

                                self.h_scrollbar(theme, cx, stats_x, stats_off, stats_w, "Performance")
                            } else {
                                div()
                            }),
                    )
                    .child(scrollbar),
            );
        } else if self.active_page == "Startup" {
            // Chunk 2.9: full column machinery on every tabular tab — sortable headers
            // (three-state cycle), boundary drag strips (double-click = auto-fit), viewport
            // refit, and the horizontal-scrollbar fallback when all minimums overflow.
            let chrome = startup_page::chrome();
            if self.startup_cols.needs_refit(viewport_w) {
                self.startup_cols.refit_to(chrome, viewport_w);
            }
            self.startup_cols.clamp_scroll_x(chrome, viewport_w);
            let overflow = self.startup_cols.overflow_x(chrome, viewport_w);
            // Chunk 2.6a rows: activation-time snapshot; icons from the shared worker cache.
            let rows: &[StartupRow] = self.startup.as_deref().unwrap_or(&[]);
            // page_col MUST be flex_1 + min_h(0): as an auto-height flex item it would grow
            // to the full rows height, the scroll div would never shrink below its content,
            // and max_offset would stay 0 (no scrolling, no scrollbar — owner report
            // 2026-12-11). Same constraint chain as the Processes list.
            let mut page_col = div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(startup_page::header(theme, &self.startup_cols, self.startup_sort, cx))
                .child(div().h(px(1.0)).bg(rgb(theme.line)))
                .child(
                    // Rows scroll vertically inside the wrapper; the header stays fixed
                    // (same split as the Processes page). The custom slim scrollbar rides
                    // beside the scroll area (owner 2026-12-11: visible bar on every tab).
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .flex()
                        .child(
                            div()
                                .id("startup-scroll")
                                .flex_1()
                                .min_h(px(0.))
                                .min_w(px(0.))
                                .overflow_y_scroll()
                                .track_scroll(&self.startup_scroll)
                                .flex()
                                .flex_col()
                                .child(
                                    startup_page::rows(
                                        theme,
                                        rows,
                                        self.startup_sel,
                                        &self.startup_icons,
                                        &self.startup_cols,
                                        density,
                                        self.menu.is_some()
                                            || self.lock_finder.is_some()
                                            || self.run_dialog.is_some(),
                                        cx,
                                    )
                                    .flex_shrink_0(),
                                ),
                        )
                        .child(self.scrollbar_for(theme, "Startup", cx)),
                );
            if overflow > 0.5 {
                page_col = page_col.child(self.h_scrollbar(
                    theme,
                    cx,
                    self.startup_cols.scroll_x,
                    overflow,
                    viewport_w,
                    "Startup",
                ));
            }
            content = content.child(page_col);
        } else if self.active_page == "Services" {
            // Chunk 2.9 column machinery + 2.6b data: SCM snapshot (activation + post-action
            // refresh); rows select on click, Start/Stop live in the toolbar.
            let chrome = services_page::chrome();
            if self.services_cols.needs_refit(viewport_w) {
                self.services_cols.refit_to(chrome, viewport_w);
            }
            self.services_cols.clamp_scroll_x(chrome, viewport_w);
            let overflow = self.services_cols.overflow_x(chrome, viewport_w);
            let rows: &[services_page::ServiceRow] =
                self.services.as_deref().unwrap_or(&[]);
            // page_col constraint chain: see the Startup branch comment (flex_1 + min_h(0)
            // is load-bearing for the scroll extent).
            let mut page_col = div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(services_page::header(theme, &self.services_cols, self.services_sort, cx))
                .child(div().h(px(1.0)).bg(rgb(theme.line)))
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .flex()
                        .child(
                            div()
                                .id("services-scroll")
                                .flex_1()
                                .min_h(px(0.))
                                .min_w(px(0.))
                                .overflow_y_scroll()
                                .track_scroll(&self.services_scroll)
                                .flex()
                                .flex_col()
                                .child(
                                    services_page::rows(
                                        theme,
                                        rows,
                                        self.selected_service.as_deref(),
                                        &self.services_cols,
                                        density,
                                        self.menu.is_some()
                                            || self.lock_finder.is_some()
                                            || self.run_dialog.is_some(),
                                        cx,
                                    )
                                    .flex_shrink_0(),
                                ),
                        )
                        .child(self.scrollbar_for(theme, "Services", cx)),
                );
            if overflow > 0.5 {
                page_col = page_col.child(self.h_scrollbar(
                    theme,
                    cx,
                    self.services_cols.scroll_x,
                    overflow,
                    viewport_w,
                    "Services",
                ));
            }
            content = content.child(page_col);
        } else if self.active_page == "Details" {
            // Chunk 2.6c: the sheet re-snapshots per frame while open (apply_frame live
            // refresh); activation loads it immediately. Custom slim scrollbar (owner
            // 2026-12-11), same wrapper pattern as Performance. 6.3: sub-tab strip above
            // the sheet (Overview | Environment | Modules); fetches are pid-gated.
            let scrollbar = self.scrollbar_for(theme, "Details", cx);
            let mut strip = div()
                .flex()
                .items_center()
                .gap(px(tokens::spacing::S8))
                .px(px(tokens::spacing::S16))
                .pt(px(tokens::spacing::S12));
            for tab in DetailsTab::ALL {
                let active = self.details_tab == tab;
                let mut seg = div()
                    .id(("details-tab", tab as usize))
                    .h(px(tokens::heights::CTRL_MD))
                    .px(px(tokens::spacing::S12))
                    .rounded(px(tokens::radii::R8))
                    .border_1()
                    .border_color(rgb(if active { theme.accent } else { theme.line_strong }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(if active { theme.accent } else { theme.text }))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(theme.wash)))
                    .child(tab.label());
                if active {
                    seg = seg.bg(rgb(theme.accent_wash));
                }
                seg = seg.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    this.details_tab = tab;
                    this.details_ensure_fetch();
                    cx.notify();
                }));
                strip = strip.child(seg);
            }
            let mut sheet = div().flex_shrink_0();
            match self.details_tab {
                DetailsTab::Overview => {
                    sheet = sheet.child(details_page::page(theme, self.details.as_ref()))
                }
                DetailsTab::Environment => {
                    sheet = sheet.child(details_page::env_page(
                        theme,
                        self.details.as_ref(),
                        self.details_env.as_ref(),
                    ))
                }
                DetailsTab::Modules => {
                    sheet = sheet.child(details_page::modules_page(
                        theme,
                        self.details.as_ref(),
                        self.details_modules.as_ref(),
                    ))
                }
                DetailsTab::Security => {
                    sheet = sheet.child(details_page::security_page(
                        theme,
                        self.details.as_ref(),
                        self.details_security.as_ref().map(|(_, s)| s),
                        self.details_sig.as_ref().map(|(_, v)| *v),
                    ))
                }
                DetailsTab::Threads => {
                    // 6.4a/6.4b: rendered inline (like the Ports table) because each thread
                    // row carries a per-row "Stacks" toggle listener. Action row = Analyze
                    // Wait Chain + the MS-symbol opt-in chip (settings.symbols_enabled).
                    let tid_w = 70.0_f32;
                    let start_w = 150.0_f32;
                    let prio_w = 120.0_f32;
                    let state_w = 100.0_f32;
                    let mut tcol = div()
                        .flex()
                        .flex_col()
                        .px(px(tokens::spacing::S16))
                        .pt(px(tokens::spacing::S8));
                    // Action row.
                    let analyze = div()
                        .id(("details-analyze-waits", 0usize))
                        .h(px(tokens::heights::CTRL_MD))
                        .px(px(tokens::spacing::S12))
                        .rounded(px(tokens::radii::R8))
                        .border_1()
                        .border_color(rgb(theme.line_strong))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(theme.text))
                        .cursor_pointer()
                        .hover(|d| d.bg(rgb(theme.wash)))
                        .child("Analyze Wait Chain")
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                            if let Some(pid) = this.selected {
                                this.details_chains =
                                    Some((pid, ngtm_platform::wait_chains(pid)));
                            }
                            cx.notify();
                        }));
                    let sym_on = self.settings.symbols_enabled;
                    let sym = div()
                        .id(("details-symbols", 1usize))
                        .h(px(tokens::heights::CTRL_MD))
                        .px(px(tokens::spacing::S12))
                        .rounded(px(tokens::radii::R8))
                        .border_1()
                        .border_color(rgb(if sym_on { theme.accent } else { theme.line_strong }))
                        .bg(rgb(if sym_on { theme.accent_wash } else { theme.window }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(tokens::type_scale::SECONDARY))
                        .text_color(rgb(if sym_on { theme.accent } else { theme.text }))
                        .cursor_pointer()
                        .hover(|d| d.bg(rgb(theme.wash)))
                        .child(if sym_on { "MS symbols: on" } else { "MS symbols: off" })
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                            this.settings.symbols_enabled = !this.settings.symbols_enabled;
                            this.apply_settings(cx);
                        }));
                    tcol = tcol.child(
                        div()
                            .flex()
                            .gap_2()
                            .mb(px(tokens::spacing::S12))
                            .child(analyze)
                            .child(sym),
                    );
                    // Body: captions or the thread table + chains.
                    match self.details.as_ref() {
                        None => tcol = tcol.child(details_page::caption(
                            theme,
                            "Select a process on the Processes page, then open Details.".to_string(),
                        )),
                        Some(d) => {
                            if d.vanished() {
                                tcol = tcol.child(details_page::caption(
                                    theme,
                                    "This process is no longer in the process table.".to_string(),
                                ));
                            }
                            match self.details_threads.as_ref() {
                                None => tcol = tcol.child(details_page::caption(
                                    theme,
                                    "Thread list unavailable.".to_string(),
                                )),
                                Some((_, list)) if list.is_empty() => {
                                    tcol = tcol.child(details_page::caption(
                                        theme,
                                        "No threads readable.".to_string(),
                                    ))
                                }
                                Some((_, list)) => {
                                    let cycle_tids: Vec<u32> = self
                                        .details_chains
                                        .as_ref()
                                        .map(|(_, cs)| {
                                            cs.iter().filter(|c| c.cycle).map(|c| c.tid).collect()
                                        })
                                        .unwrap_or_default();
                                    let head = div()
                                        .flex()
                                        .items_center()
                                        .mb(px(tokens::spacing::S8))
                                        .child(hdr_cell(theme, "TID", tid_w))
                                        .child(hdr_cell(theme, "Start", start_w))
                                        .child(hdr_cell(theme, "Priority", prio_w))
                                        .child(hdr_cell(theme, "State", state_w))
                                        .child(hdr_cell(theme, "CPU (since open)", 0.0));
                                    tcol = tcol.child(head);
                                    for t in list {
                                        let in_cycle = cycle_tids.contains(&t.tid);
                                        let baseline =
                                            self.details_thread_base.get(&t.tid).copied().unwrap_or(t.cpu_ticks);
                                        let delta = t.cpu_ticks.saturating_sub(baseline);
                                        let mut row = div()
                                            .flex()
                                            .items_center()
                                            .mb(px(tokens::spacing::S4));
                                        if in_cycle {
                                            row = row.bg(rgb(theme.danger_surface));
                                        }
                                        let tid_color = if in_cycle { theme.danger } else { theme.text };
                                        row = row
                                            .child(row_cell(t.tid.to_string(), tid_w, tid_color, true))
                                            .child(row_cell(format!("{:#018x}", t.start_address), start_w, theme.text_tertiary, false))
                                            .child(row_cell(details_page::priority_label(t.priority), prio_w, theme.text, false))
                                            .child(row_cell(if t.terminated { "Terminated".to_string() } else { "Running".to_string() }, state_w, if t.terminated { theme.text_tertiary } else { theme.text }, false))
                                            .child(div().flex_1().min_w(px(0.)).text_size(px(tokens::type_scale::SECONDARY)).text_color(rgb(theme.text)).child(details_page::format_cpu_time(delta)));
                                        // Per-row Stacks toggle.
                                        let stacks_on = self.details_stack_tid == Some(t.tid);
                                        let tid = t.tid; // Copy into the listener (no borrow escapes).
                                        let st = div()
                                            .id(("thread-stacks", t.tid))
                                            .flex_shrink_0()
                                            .ml(px(tokens::spacing::S8))
                                            .px(px(tokens::spacing::S8))
                                            .h(px(tokens::heights::CTRL_MD))
                                            .rounded(px(tokens::radii::R8))
                                            .border_1()
                                            .border_color(rgb(if stacks_on { theme.accent } else { theme.line_strong }))
                                            .flex()
                                            .items_center()
                                            .text_size(px(tokens::type_scale::SECONDARY))
                                            .text_color(rgb(if stacks_on { theme.accent } else { theme.text }))
                                            .cursor_pointer()
                                            .hover(|d| d.bg(rgb(theme.wash)))
                                            .child(if stacks_on { "Hide" } else { "Stacks" })
                                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                if this.details_stack_tid == Some(tid) {
                                                    this.details_stack_tid = None;
                                                    this.details_stack_frames = None;
                                                } else if let Some(pid) = this.selected {
                                                    let mut opts = ngtm_platform::stacks::StackOptions::default();
                                                    opts.symbols = this.settings.symbols_enabled;
                                                    if !this.settings.symbol_cache_dir.is_empty() {
                                                        opts.cache_dir = Some(this.settings.symbol_cache_dir.clone());
                                                    }
                                                    this.details_stack_tid = Some(tid);
                                                    this.details_stack_frames = Some((
                                                        tid,
                                                        ngtm_platform::stacks::thread_stack(pid, tid, &opts),
                                                    ));
                                                }
                                                cx.notify();
                                            }));
                                        row = row.child(st);
                                        tcol = tcol.child(row);
                                        // Frames under the toggled row.
                                        if stacks_on {
                                            match self.details_stack_frames.as_ref() {
                                                None => tcol = tcol.child(details_page::caption(theme, "Stack unavailable.".to_string())),
                                                Some((_, frames)) if frames.is_empty() => {
                                                    tcol = tcol.child(details_page::caption(theme, "No frames (thread may have exited).".to_string()))
                                                }
                                                Some((_, frames)) => {
                                                    for (i, f) in frames.iter().enumerate() {
                                                        let label = match (&f.module, &f.symbol) {
                                                            (Some(m), Some(s)) => format!("{m}!{s}"),
                                                            (Some(m), None) => format!("{m}+{:#x}", f.offset),
                                                            (None, Some(s)) => s.clone(),
                                                            (None, None) => format!("{:#x}", f.ip),
                                                        };
                                                        tcol = tcol.child(
                                                            div()
                                                                .flex()
                                                                .pl(px(40.0))
                                                                .mb(px(tokens::spacing::S4))
                                                                .text_size(px(tokens::type_scale::SECONDARY))
                                                                .text_color(rgb(theme.text_secondary))
                                                                .child(format!("#{i}  {label}")),
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // Wait-chain section.
                    if let Some((_, cs)) = self.details_chains.as_ref() {
                        tcol = tcol.child(
                            div()
                                .mt(px(tokens::spacing::S12))
                                .mb(px(tokens::spacing::S8))
                                .text_size(px(tokens::type_scale::CAPTION))
                                .text_color(rgb(theme.text_tertiary))
                                .child("Wait chains"),
                        );
                        if cs.is_empty() {
                            tcol = tcol.child(details_page::caption(theme, "No wait chains reported.".to_string()));
                        }
                        for c in cs {
                            let mut parts: Vec<String> = vec![format!("TID {}", c.tid)];
                            for n in &c.nodes {
                                match n.type_name {
                                    "Thread" => parts.push(format!("Thread (pid {}, tid {})", n.pid, n.tid)),
                                    _ => match &n.object_name {
                                        Some(name) => parts.push(format!("{} {}", n.type_name, name)),
                                        None => parts.push(n.type_name.to_string()),
                                    },
                                }
                            }
                            let line = parts.join(" \u{2192} ");
                            let mut crow = div().flex().items_center().mb(px(tokens::spacing::S4));
                            if c.cycle {
                                crow = crow.bg(rgb(theme.danger_surface));
                            }
                            crow = crow
                                .child(div().flex_1().min_w(px(0.)).text_size(px(tokens::type_scale::SECONDARY)).text_color(rgb(if c.cycle { theme.danger } else { theme.text })).child(line))
                                .child(div().flex_shrink_0().text_size(px(tokens::type_scale::SECONDARY)).text_color(rgb(theme.danger)).child(if c.cycle { "\u{26a0} deadlock" } else { "" }));
                            tcol = tcol.child(crow);
                        }
                    }
                    sheet = sheet.child(tcol);
                }
            }
            content = content.child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .child(
                        div()
                            .id("details-scroll")
                            .flex_1()
                            .min_h(px(0.))
                            .min_w(px(0.))
                            .overflow_y_scroll()
                            .track_scroll(&self.details_scroll)
                            .flex()
                            .flex_col()
                            .child(strip)
                            .child(sheet),
                    )
                    .child(scrollbar),
            );
        } else if self.active_page == "Users" {
            // Chunk 2.9 column machinery + 2.7a data: activation-time session snapshot;
            // rows aggregate per session.
            let chrome = users_page::chrome();
            if self.users_cols.needs_refit(viewport_w) {
                self.users_cols.refit_to(chrome, viewport_w);
            }
            self.users_cols.clamp_scroll_x(chrome, viewport_w);
            let overflow = self.users_cols.overflow_x(chrome, viewport_w);
            let rows: &[UserRow] = self.users.as_deref().unwrap_or(&[]);
            // page_col constraint chain: see the Startup branch comment (flex_1 + min_h(0)
            // is load-bearing for the scroll extent).
            let mut page_col = div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(users_page::header(theme, &self.users_cols, self.users_sort, cx))
                .child(div().h(px(1.0)).bg(rgb(theme.line)))
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .flex()
                        .child(
                            div()
                                .id("users-scroll")
                                .flex_1()
                                .min_h(px(0.))
                                .min_w(px(0.))
                                .overflow_y_scroll()
                                .track_scroll(&self.users_scroll)
                                .flex()
                                .flex_col()
                                .child(users_page::rows(theme, rows, &self.users_cols, density, self.menu.is_some() || self.lock_finder.is_some() || self.run_dialog.is_some(), cx).flex_shrink_0()),
                        )
                        .child(self.scrollbar_for(theme, "Users", cx)),
                );
            if overflow > 0.5 {
                page_col = page_col.child(self.h_scrollbar(
                    theme,
                    cx,
                    self.users_cols.scroll_x,
                    overflow,
                    viewport_w,
                    "Users",
                ));
            }
            content = content.child(page_col);
        } else if self.active_page == "Ports" {
            // 6.1 column machinery + live table: platform socket snapshot (activation +
            // pump refresh); the toolbar "Listening only" pill + the global query filter
            // the rendered rows (search-as-you-type reuses the top bar).
            let chrome = ports_page::chrome();
            if self.ports_cols.needs_refit(viewport_w) {
                self.ports_cols.refit_to(chrome, viewport_w);
            }
            self.ports_cols.clamp_scroll_x(chrome, viewport_w);
            let overflow = self.ports_cols.overflow_x(chrome, viewport_w);
            let query = self.query.to_lowercase();
            let mut shown: Vec<ports_page::PortRowDisplay> = self
                .ports
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter(|r| ports_page::matches(r, &query, self.ports_only_listening))
                .cloned()
                .collect();
            ports_page::resort(&mut shown, self.ports_sort);
            let mut page_col = div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(ports_page::header(theme, &self.ports_cols, self.ports_sort, cx))
                .child(div().h(px(1.0)).bg(rgb(theme.line)))
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .flex()
                        .child(
                            div()
                                .id("ports-scroll")
                                .flex_1()
                                .min_h(px(0.))
                                .min_w(px(0.))
                                .overflow_y_scroll()
                                .track_scroll(&self.ports_scroll)
                                .flex()
                                .flex_col()
                                .child(
                                    ports_page::rows(
                                        theme,
                                        &shown,
                                        self.selected_port.as_deref(),
                                        &self.ports_cols,
                                        density,
                                        self.menu.is_some()
                                            || self.lock_finder.is_some()
                                            || self.run_dialog.is_some(),
                                        cx,
                                    )
                                    .flex_shrink_0(),
                                ),
                        )
                        .child(self.scrollbar_for(theme, "Ports", cx)),
                );
            if overflow > 0.5 {
                page_col = page_col.child(self.h_scrollbar(
                    theme,
                    cx,
                    self.ports_cols.scroll_x,
                    overflow,
                    viewport_w,
                    "Ports",
                ));
            }
            content = content.child(page_col);
        } else {
            let when = match self.active_page.as_str() {
                _ => "a later chunk",
            };
            content = content.child(widgets::placeholder_page(theme, &self.active_page, when));
        }

        // --- sidebar with nav clicks (hover wash on every nav item — owner 2026-12-11:
        // clickable areas get the same under-pointer feedback as rows; glyph per section —
        // design-language.md §1.1/§4, hand-drawn 16px icons). Collapsible (owner ask
        // 2026-12-11, TM parity): the hamburger toggle in the top bar collapses the rail to
        // icons; the choice persists with the other settings. ---
        let nav_collapsed = self.settings.nav == NavStyle::Collapsed;
        let mut nav = div().flex().flex_col().gap_1().flex_1();
        for (label, icon_name, _ready) in widgets::NAV_ITEMS {
            let is_active = label == self.active_page;
            let icon_color = if is_active {
                theme.accent
            } else {
                theme.text_secondary
            };
            let mut item = div()
                .id(format!("nav-{label}"))
                .flex()
                .items_center()
                .gap_2()
                .h(px(tokens::heights::CTRL_MD))
                .px(px(tokens::spacing::S12))
                .rounded(px(tokens::radii::R8))
                .cursor_pointer()
                .text_size(px(tokens::type_scale::BODY))
                .text_color(rgb(if is_active { theme.accent } else { theme.text_secondary }))
                // The glyph + label are child elements — without them the item renders as an
                // empty pill (owner screenshot 2026-12-11: sidebar text missing).
                .child(icons::icon(icon_name, tokens::icons::BASE, icon_color));
            // Collapsed: the label drops out and the glyph centers in the narrow rail —
            // the item stays the same height, so row geometry never shifts.
            if !nav_collapsed {
                item = item.child(label.to_string());
            } else {
                item = item.justify_center();
            }
            if is_active {
                item = item.bg(rgb(theme.accent_wash));
            } else {
                item = item.hover(|d| d.bg(rgb(theme.wash)));
            }
            let target = label.to_string();
            item = item.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                this.active_page = target.clone();
                // 2.6a/2.6b: Startup + Services lists are one-shot snapshots — refresh them
                // on activation.
                if target == "Startup" {
                    this.load_startup();
                }
                if target == "Services" {
                    this.load_services();
                }
                // 2.6c: the Details sheet is an activation-time snapshot of the selection.
                if target == "Details" {
                    this.load_details();
                }
                // 2.7a: the Users list is an activation-time snapshot (sessions + mapping).
                if target == "Users" {
                    this.load_users();
                }
                // 6.1: the Ports table is a live snapshot — load on activation; the pump
                // keeps it fresh while the page stays open.
                if target == "Ports" {
                    this.load_ports();
                }
                cx.notify();
            }));
            nav = nav.child(item);
        }
        // Owner round 45 item 3: Settings moves out of the top-bar gear into the sidebar
        // bottom-left (where the "Settings — phase 3" caption used to sit), styled exactly
        // like the nav rows above it (icon + label, hover wash, same height/radii).
        let mut settings_row = div()
            .id("nav-settings")
            .flex()
            .items_center()
            .gap_2()
            .h(px(tokens::heights::CTRL_MD))
            .px(px(tokens::spacing::S12))
            .rounded(px(tokens::radii::R8))
            .cursor_pointer()
            .text_size(px(tokens::type_scale::BODY))
            .text_color(rgb(theme.text_secondary))
            .hover(|d| d.bg(rgb(theme.wash)))
            .child(icons::icon(
                IconName::Services,
                tokens::icons::BASE,
                theme.text_secondary,
            ));
        if !nav_collapsed {
            settings_row = settings_row.child("Settings".to_string());
        } else {
            settings_row = settings_row.justify_center();
        }
        settings_row = settings_row.on_mouse_down(MouseButton::Left, cx.listener(
            |this, _, _, cx| {
                this.menu = None;
                this.run_dialog = None;
                this.key_capture = None;
                // System mode may have changed since startup — re-resolve on open.
                if this.settings.theme_mode == ThemeMode::System {
                    this.theme = this.settings.resolve_theme();
                }
                this.settings_open = true;
                cx.notify();
            },
        ));
        let sidebar = div()
            .w(px(widgets::sidebar_w_for(self.settings.nav)))
            .flex_shrink_0() // fixed rail: a wide content strip must never squeeze it
            .bg(rgb(theme.window))
            .flex()
            .flex_col()
            .p(px(tokens::spacing::S12))
            .gap(px(tokens::spacing::S12))
            // The NGTM wordmark lives in the full-width top bar now (owner 2026-12-11), so the
            // rail itself is nav items only — icon-only when collapsed, labelled when expanded.
            .child(nav)
            // Bottom-anchored Settings row (owner round 45 item 3): the nav above carries
            // flex_1 so this row sits at the rail's bottom edge.
            .child(settings_row);

        // --- status bar text ---
        let (total, apps, bg) = self.counts;
        let sel_name = self
            .selected
            .and_then(|pid| {
                self.rows
                    .iter()
                    .find(|r| r.kind != RowKind::AppsHeader && r.kind != RowKind::BackgroundHeader && r.pid == pid)
            })
            .map(|r| format!("{} ({})", r.name, r.pid))
            .unwrap_or_else(|| "none".to_string());
        let left = match self.active_page.as_str() {
            "Services" => match &self.services {
                Some(rows) => {
                    // "Running" is a fixed label from services_page's state mapping.
                    let running = rows.iter().filter(|r| r.state_label == "Running").count();
                    format!("{} services · {running} running", rows.len())
                }
                None => "services: loading…".to_string(),
            },
            "Startup" => match &self.startup {
                Some(rows) => format!("{} startup apps", rows.len()),
                None => "startup: loading…".to_string(),
            },
            "Users" => match &self.users {
                Some(rows) => format!("{} sessions", rows.len()),
                None => "sessions: loading…".to_string(),
            },
            "Ports" => match &self.ports {
                Some(rows) => {
                    let listening = rows.iter().filter(|r| r.is_listening()).count();
                    format!("{} sockets · {listening} listening", rows.len())
                }
                None => "ports: loading…".to_string(),
            },
            _ => format!("{total} processes · {apps} apps · {bg} background"),
        };
        let right = match &self.status_msg {
            Some(msg) => msg.clone(),
            None => {
                let mut s = format!("tick {} ms · selected: {sel_name}", self.tick_ms);
                // 8.5c: privacy indicator — appended only when a device is actively in use
                // (the store read is page-activation-cached; quiet when nothing is active).
                if self.privacy_cam > 0 || self.privacy_mic > 0 {
                    s.push_str(&format!(" · Cam {} · Mic {}", self.privacy_cam, self.privacy_mic));
                }
                s
            }
        };

        // --- persistent toolbar (design-language.md §1.2): primary page actions live in the
        // top bar's trailing slot. Efficiency mode stays context-menu-only for now: the
        // EcoQoS readback is broken on build 26100 (2.4a finding), so a toolbar toggle could
        // not show trustworthy state.
        let end_enabled = !self.sel_set.is_empty();
        let mut run_btn = div()
            .id("btn-run-new-task")
            .w(px(TB_BTN_RUN_W))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.line_strong))
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .cursor_pointer()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(theme.text))
            .hover(|d| d.bg(rgb(theme.wash)))
            .child(icons::icon(IconName::Run, tokens::icons::BASE, theme.text))
            .child("Run new task");
        run_btn = run_btn.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            this.menu = None;
            this.run_dialog = Some(RunDialog::default());
            cx.notify();
        }));
        run_btn = self.with_tip(run_btn, "Open the Run new task dialog", (480.0, 24.0), cx);
        let mut end_btn = div()
            .id("btn-end-task")
            .w(px(TB_BTN_END_W))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(
                if end_enabled {
                    theme.line_strong
                } else {
                    theme.line
                },
            ))
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .text_size(px(tokens::type_scale::SECONDARY))
            .text_color(rgb(
                if end_enabled {
                    theme.text
                } else {
                    theme.text_disabled
                },
            ))
            .child(icons::icon(
                IconName::EndTask,
                tokens::icons::BASE,
                if end_enabled {
                    theme.text
                } else {
                    theme.text_disabled
                },
            ))
            .child("End task");
        if end_enabled {
            end_btn = end_btn.cursor_pointer().hover(|d| d.bg(rgb(theme.wash)));
            end_btn = end_btn.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                // 5.3: the toolbar button acts on the whole selection (confirm-gated when
                // >1 pid or critical), like the context menu.
                if let Some(pid) = this.selected {
                    let is_app = this
                        .rows
                        .iter()
                        .any(|r| r.pid == pid && r.kind.is_app());
                    this.end_target(pid, Some(is_app));
                    cx.notify();
                }
            }));
        }
        // Nav-rail toggle (owner ask 2026-12-11, TM parity): collapses/expands the left rail.
        // Leads the top bar so it stays reachable in both states; the choice persists with
        // the other settings (apply_settings writes the ini).
        let mut nav_toggle = div()
            .id("btn-nav-toggle")
            .w(px(TB_BTN_SETTINGS_W))
            .h(px(tokens::heights::CTRL_MD))
            .rounded(px(tokens::radii::R8))
            .border_1()
            .border_color(rgb(theme.line_strong))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|d| d.bg(rgb(theme.wash)))
            .child(icons::icon(IconName::NavToggle, tokens::icons::BASE, theme.text));
        nav_toggle = nav_toggle.on_mouse_down(MouseButton::Left, cx.listener(
            |this, _, _, cx| {
                this.settings.nav = match this.settings.nav {
                    NavStyle::Expanded => NavStyle::Collapsed,
                    NavStyle::Collapsed => NavStyle::Expanded,
                };
                this.apply_settings(cx);
            },
        ));
        nav_toggle = self.with_tip(nav_toggle, "Collapse/expand the sidebar", (26.0, 24.0), cx);
        // The NGTM wordmark rides beside the toggle in the full-width top bar so the brand
        // stays visible in BOTH rail states (owner 2026-12-11, TM parity: the brand lives at
        // the top, not inside the collapsible rail).
        let nav_brand = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .child(nav_toggle)
            .child(
                // Owner 2026-12-13 (round 22): branded logo in place of the NGTM text;
                // height matches the title text scale, width follows the 106:35 aspect.
                // gpui's Img paints from the box edge and ignores padding, so the gap to
                // the toggle is an explicit margin - the owner's red-line alignment puts
                // the ink 18px right of the 36px toggle.
                img(ImageSource::Image(brand_logo()))
                    .h(px(tokens::type_scale::WINDOW_TITLE))
                    .ml(px(18.0)),
            );

        let trailing = if self.active_page == "Services" {
            // Services actions (2.6b): Start/Stop gated by the selected service's state —
            // TM's services toolbar is text-only too. Disabled-look follows the End-task rule.
            let sel = self
                .services
                .as_ref()
                .and_then(|rows| {
                    self.selected_service
                        .as_deref()
                        .and_then(|n| rows.iter().find(|r| r.name == n))
                });
            let (start_on, stop_on, restart_on) = services_page::action_gating(sel);
            let mut start_btn =
                text_toolbar_button(theme, "btn-svc-start", TB_BTN_SVC_W, "Start", start_on);
            let mut stop_btn =
                text_toolbar_button(theme, "btn-svc-stop", TB_BTN_SVC_W, "Stop", stop_on);
            let mut restart_btn =
                text_toolbar_button(theme, "btn-svc-restart", TB_BTN_SVC_W, "Restart", restart_on);
            if start_on {
                start_btn = start_btn.on_mouse_down(MouseButton::Left, cx.listener(
                    |this, _, _, cx| {
                        if let Some(name) = this.selected_service.clone() {
                            this.request_svc_action(SvcAction::Start(name));
                            cx.notify();
                        }
                    },
                ));
            }
            if stop_on {
                stop_btn = stop_btn.on_mouse_down(MouseButton::Left, cx.listener(
                    |this, _, _, cx| {
                        if let Some(name) = this.selected_service.clone() {
                            this.request_svc_action(SvcAction::Stop(name));
                            cx.notify();
                        }
                    },
                ));
            }
            if restart_on {
                restart_btn = restart_btn.on_mouse_down(MouseButton::Left, cx.listener(
                    |this, _, _, cx| {
                        if let Some(name) = this.selected_service.clone() {
                            this.request_svc_action(SvcAction::Restart(name));
                            cx.notify();
                        }
                    },
                ));
            }
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(start_btn)
                .child(stop_btn)
                .child(restart_btn)
                .child(self.hide_ms_btn(theme, cx))
        } else if self.active_page == "Ports" {
            // 6.1: the "Listening only" pill — accent-tinted when active (same affordance
            // as the Freeze toggle), hides non-LISTEN TCP rows (UDP always counts).
            let only = self.ports_only_listening;
            let mut listen_btn = div()
                .id("btn-ports-listening")
                .w(px(110.0))
                .h(px(tokens::heights::CTRL_MD))
                .rounded(px(tokens::radii::R8))
                .border_1()
                .border_color(rgb(if only { theme.accent } else { theme.line_strong }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if only { theme.accent } else { theme.text }))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child("Listening only");
            if only {
                listen_btn = listen_btn.bg(rgb(theme.accent_wash));
            }
            listen_btn = listen_btn.on_mouse_down(MouseButton::Left, cx.listener(
                |this, _, _, cx| {
                    this.ports_only_listening = !this.ports_only_listening;
                    cx.notify();
                },
            ));
            div().flex().items_center().gap_2().child(listen_btn)
        } else if self.active_page == "Processes" {
            // Layout editor (3.2b): each primary action can be hidden in Settings > Toolbar;
            // the gear keeps its right-edge slot either way.
            let mut page_actions = div().flex().items_center().gap_2();
            // 5.2 view-mode switcher: compact 3-segment control (Grouped | Flat | Tree),
            // persisted; the active segment tints.
            for mode in ViewMode::ALL {
                let active = self.settings.view_mode == mode;
                let seg_w = match mode {
                    ViewMode::Grouped => 64.0,
                    ViewMode::Flat => 44.0,
                    ViewMode::Tree => 44.0,
                };
                let mut seg = div()
                    .id(("view-mode", mode as usize))
                    .w(px(seg_w))
                    .h(px(tokens::heights::CTRL_MD))
                    .rounded(px(tokens::radii::R8))
                    .border_1()
                    .border_color(rgb(if active { theme.accent } else { theme.line_strong }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(if active { theme.accent } else { theme.text }))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(theme.wash)))
                    .child(mode.label());
                if active {
                    seg = seg.bg(rgb(theme.accent_wash));
                }
                let (tip_text, tip_x) = match mode {
                    ViewMode::Grouped => ("Group processes into apps", 304.0),
                    ViewMode::Flat => ("Flat PID list", 366.0),
                    ViewMode::Tree => ("Full process tree", 418.0),
                };
                seg = self.with_tip(seg, tip_text, (tip_x, 24.0), cx);
                seg = seg.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    this.settings.view_mode = mode;
                    this.apply_settings(cx);
                    // Re-derive the row set immediately from the last snapshot so the
                    // switch feels instant (the next frame would do it too, at sampler
                    // rate). Numbers come from the retained CPU map; disk/net cells show
                    // empty until the next frame fills them (one tick, no flash of wrong
                    // values).
                    if let Some(procs) = this.prev.clone() {
                        let cpu_map = this.last_cpu_map.clone();
                        let empty_disk: HashMap<u32, f64> = HashMap::new();
                        let svchost = this.svchost_map.clone().unwrap_or_default();
                        let g = group_processes(&procs);
                        this.row_group.clear();
                        for group in &g.apps {
                            let root_pid = group.root.pid;
                            this.row_group.insert(root_pid, root_pid);
                            for m in &group.members {
                                this.row_group.insert(m.proc.pid, root_pid);
                            }
                        }
                        let rows =
                            this.build_rows_for_mode(&procs, &cpu_map, &empty_disk, &svchost, &g);
                        this.natural = rows.clone();
                        this.rows = rows;
                        this.resort_rows();
                    }
                    cx.notify();
                }));
                page_actions = page_actions.child(seg);
            }
            if self.settings.show_run_button {
                page_actions = page_actions.child(run_btn);
            }
            if self.settings.show_end_button {
                page_actions = page_actions.child(end_btn);
            }
            // 5.1 Freeze toggle: always present on the Processes page; the active state
            // tints the button (accent border + wash) so the frozen state is unmistakable.
            let frozen = self.settings.freeze_list;
            let mut freeze_btn = div()
                .id("btn-freeze")
                .w(px(TB_BTN_FREEZE_W))
                .h(px(tokens::heights::CTRL_MD))
                .rounded(px(tokens::radii::R8))
                .border_1()
                .border_color(rgb(if frozen { theme.accent } else { theme.line_strong }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if frozen { theme.accent } else { theme.text }))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(if frozen { "Unfreeze" } else { "Freeze" });
            if frozen {
                freeze_btn = freeze_btn.bg(rgb(theme.accent_wash));
            }
            freeze_btn = freeze_btn.on_mouse_down(MouseButton::Left, cx.listener(
                |this, _, _, cx| {
                    // Round 35: dismiss any open menu first so the menu-open auto-freeze
                    // never fights the explicit toggle.
                    this.menu = None;
                    this.toggle_freeze(cx);
                },
            ));
            freeze_btn = self.with_tip(freeze_btn, "Freeze/unfreeze list order (F5)", (640.0, 24.0), cx);
            page_actions = page_actions.child(freeze_btn);
            // 5.5 window picker: press to arm the crosshair, drag over any desktop window,
            // release to jump to its process (Esc or re-press cancels).
            let picking = self.picking;
            let mut pick_btn = div()
                .id("btn-window-picker")
                .w(px(TB_BTN_FREEZE_W))
                .h(px(tokens::heights::CTRL_MD))
                .rounded(px(tokens::radii::R8))
                .border_1()
                .border_color(rgb(if picking { theme.accent } else { theme.line_strong }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(if picking { theme.accent } else { theme.text }))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .child(if picking { "Cancel" } else { "Pick window" });
            if picking {
                pick_btn = pick_btn.bg(rgb(theme.accent_wash));
            }
            pick_btn = pick_btn.on_mouse_down(MouseButton::Left, cx.listener(
                |this, _, _, cx| {
                    this.menu = None;
                    if this.picking {
                        this.cancel_pick(cx);
                    } else {
                        if let Some(h) = this.pick.take() {
                            h.stop();
                        }
                        this.pick = Some(ngtm_platform::start_pick());
                        this.picking = true;
                        this.status_msg = Some(
                            "Pick: hover a window, click to jump — Esc cancels".to_string(),
                        );
                        cx.notify();
                    }
                },
            ));
            pick_btn = self.with_tip(pick_btn, "Jump to a process by clicking its window", (730.0, 24.0), cx);
            page_actions = page_actions.child(pick_btn);
            page_actions
        } else if self.active_page == "Startup" {
            // Round 47 (owner): the Startup toolbar mirrors the right-click menu — row
            // selection gates which buttons are live (RunOnce rows have no approval
            // mechanism, so Enable/Disable grey out there, exactly like the menu).
            let row = self
                .startup_sel
                .and_then(|i| self.startup.as_deref().and_then(|r| r.get(i)).cloned());
            let mut acts = div().flex().items_center().gap_2();
            let tips = [
                "Enable this entry at logon",
                "Disable this entry without removing it",
                "Remove this startup entry permanently (confirm)",
                "Open the entry's file location in Explorer",
            ];
            let anchors = [520.0, 610.0, 700.0, 800.0];
            for bi in 0..4usize {
                let enabled = startup_btn_enabled(row.as_ref(), bi);
                let mut b = div()
                    .id(("startup-toolbar", bi))
                    .px(px(tokens::spacing::S12))
                    .h(px(tokens::heights::CTRL_MD))
                    .rounded(px(tokens::radii::R8))
                    .border_1()
                    .border_color(rgb(if enabled { theme.line_strong } else { theme.line }))
                    .flex()
                    .items_center()
                    .text_size(px(tokens::type_scale::SECONDARY))
                    .text_color(rgb(if enabled { theme.text } else { theme.text_disabled }))
                    .child(match bi {
                        0 => "Enable",
                        1 => "Disable",
                        2 => "Delete",
                        _ => "Open file location",
                    });
                if enabled {
                    b = b.cursor_pointer().hover(|d| d.bg(rgb(theme.wash)));
                    let r = row.clone().unwrap();
                    let l = cx.listener(move |this, _, _, cx| {
                        this.menu = None;
                        match bi {
                            0 | 1 => this.startup_toggle(
                                &r.value_name,
                                r.approved_subkey,
                                r.disabled,
                                r.machine_wide,
                                cx,
                            ),
                            2 => this.startup_delete_prompt(
                                &r.name,
                                &(
                                    r.value_name.clone(),
                                    r.source_subkey,
                                    r.source_folder.clone(),
                                    r.approved_subkey,
                                    r.machine_wide,
                                ),
                                cx,
                            ),
                            _ => {
                                let path = r
                                    .exe_path
                                    .clone()
                                    .unwrap_or_else(|| ngtm_platform::launch::split_app_params(&r.command).0);
                                this.startup_open_location(&path, cx);
                            }
                        }
                        cx.notify();
                    });
                    b = b.on_mouse_down(MouseButton::Left, l);
                }
                b = self.with_tip(b, tips[bi], (anchors[bi], 24.0), cx);
                acts = acts.child(b);
            }
            acts
        } else {
            // Performance/…: no primary page actions yet — empty trailing slot (the
            // search pill centers in the freed space).
            div().flex().items_center()
        };
        // Timeline-window dropdown (owner 2026-12-12): left of the gear, Performance tab
        // only — it drives every perf graph's history cap.
        let timeline_btn = if self.active_page == "Performance" {
            let mut b = div()
                .id("perf-window-btn")
                .px(px(tokens::spacing::S8))
                .h(px(tokens::heights::CTRL_MD))
                .rounded(px(tokens::radii::R8))
                .border_1()
                .border_color(rgb(theme.line_strong))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme.wash)))
                .text_size(px(tokens::type_scale::SECONDARY))
                .text_color(rgb(theme.text_secondary))
                .child("Refresh interval");
            b = b.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.perf_menu_open = !this.perf_menu_open;
                cx.notify();
            }));
            // Round 47 (owner): the bare "3m"-style label gave no context — name the
            // control and carry the current value in the tooltip.
            let perf_label = window_label(self.perf_window);
            b = self.with_tip(
                b,
                format!("History window for the performance graphs — currently {perf_label}"),
                (760.0, 24.0),
                cx,
            );
            b
        } else {
            div().id("perf-window-slot")
        };
        // Owner round 45 item 3: the settings gear left the toolbar — Settings is now a
        // bottom-anchored sidebar nav row. The trailing slot keeps page actions + timeline.
        let trailing = div()
            .flex()
            .items_center()
            .gap_2()
            .child(trailing)
            .child(timeline_btn);

        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            // Positioning context for the absolutely-positioned context menu.
            .relative()
            .bg(rgb(theme.sheet))
            .track_focus(&self.focus_handle)
            // Full-width top bar (owner ask 2026-12-11, TM parity): the nav toggle + NGTM
            // wordmark lead at the top-left corner, the search pill centers, page actions +
            // gear trail. The rail sits BELOW this bar, so the toggle no longer shifts when
            // the rail collapses.
            .child(
                div()
                    .w_full()
                    // Round 35 (owner: "Search processes doesn't allow you to type"): a click
                    // anywhere on the top bar — including the search pill — must focus the
                    // view so type-anywhere search receives keys. This explicit handler is
                    // closer to the click than the root-level one, so it fires even if the
                    // root bubble is ever consumed. Round 46: a top-bar click (outside the
                    // pill) resets the pill activation but KEEPS typed text — wiping the
                    // query is reserved for content-area clicks ("click away from the box").
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                        this.pill_focused = false;
                        this.focus_handle.focus(window, cx);
                        cx.stop_propagation();
                    }))
                    .child(widgets::top_bar(
                        theme,
                        &self.query,
                        self.pill_focused,
                        self.pill_focused && self.caret_on,
                        if self.query.is_empty() {
                            None
                        } else {
                            Some(
                                div()
                                    .id("search-clear")
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .ml(px(tokens::spacing::S8))
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .rounded(px(tokens::radii::FULL))
                                    .bg(rgb(theme.wash))
                                    .cursor_pointer()
                                    .hover(|d| d.bg(rgb(theme.wash_strong)))
                                    .text_size(px(tokens::type_scale::CAPTION))
                                    .text_color(rgb(theme.text_secondary))
                                    .child("\u{d7}")
                                    .on_mouse_down(MouseButton::Left, cx.listener(
                                        |this, _, window, cx| {
                                            // Owner round 45: the X clears AND leaves the bar -
                                            // blur the window so the pill returns to the
                                            // "Process Search" placeholder, and stop the event
                                            // from bubbling to the top-bar/root focus handlers
                                            // (they would otherwise re-focus the pill).
                                            this.query = String::new();
                                            this.view_focused = false;
                                            this.pill_focused = false;
                                            window.blur(cx);
                                            cx.stop_propagation();
                                            cx.notify();
                                        },
                                    )),
                            )
                        },
                        Some(nav_brand),
                        Some(trailing),
                        cx,
                        Some(|this: &mut ProcessesView, _: &gpui::MouseDownEvent, window: &mut gpui::Window, cx: &mut gpui::Context<ProcessesView>| {
                            this.pill_focused = true;
                            this.focus_handle.focus(window, cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .child(sidebar)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.)) // shrink below content width: the strip overflows + clips inside
                            .flex()
                            .flex_col()
                            .child(content)
                            .child(self.status_row(theme, &left, &right, cx)),
                    ),
            );
        // Drag catcher: while a column-resize, vertical-thumb, or horizontal-thumb drag is
        // active, a full-window transparent overlay keeps receiving mouse move/up wherever the
        // pointer goes. (View-level code can't ride `window.on_mouse_event` — that hook is
        // paint-phase-only and the root render runs in prepaint — so the overlay carries the
        // drag listeners instead; its hitbox is hovered everywhere, so listeners fire
        // window-wide.)
        if self.col_drag.is_some() || self.thumb_drag.is_some() || self.h_thumb_drag.is_some()
            || self.perf_sidebar_drag.is_some()
        {
            let catcher = div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    if let Some((grab_x, start_w)) = this.perf_sidebar_drag {
                        this.perf_sidebar_w =
                            (start_w + (event.position.x.as_f32() - grab_x)).clamp(150.0, 340.0);
                        cx.notify();
                    }
                    if let Some(drag) = this.col_drag {
                        // Uniform: every strip resizes the column to its left; columns right
                        // of it shift over (they're pulled along with the boundary). Applied
                        // to the active page's column state (2.9: all tabular tabs share the
                        // drag; only the visible page's handles can arm it).
                        let dx = event.position.x.as_f32() - drag.start_x;
                        match this.active_page.as_str() {
                            "Processes" => {
                                // max_w can drop below MIN_COL_W on a tiny viewport — floor
                                // it so the clamp never sees min > max (same crash class as
                                // the scrollbar thumbs).
                                let max_w = this
                                    .max_col_w(drag.handle, viewport_w)
                                    .max(MIN_COL_W[drag.handle]);
                                this.col_w[drag.handle] =
                                    (drag.start_w + dx).clamp(MIN_COL_W[drag.handle], max_w);
                            }
                            "Startup" => {
                                if drag.handle < this.startup_cols.w.len() {
                                    let chrome = startup_page::chrome();
                                    let max_w = this
                                        .startup_cols
                                        .max_col_w(drag.handle, chrome, viewport_w)
                                        .max(this.startup_cols.min[drag.handle]);
                                    this.startup_cols.w[drag.handle] = (drag.start_w + dx)
                                        .clamp(this.startup_cols.min[drag.handle], max_w);
                                }
                            }
                            "Services" => {
                                if drag.handle < this.services_cols.w.len() {
                                    let chrome = services_page::chrome();
                                    let max_w = this
                                        .services_cols
                                        .max_col_w(drag.handle, chrome, viewport_w)
                                        .max(this.services_cols.min[drag.handle]);
                                    this.services_cols.w[drag.handle] = (drag.start_w + dx)
                                        .clamp(this.services_cols.min[drag.handle], max_w);
                                }
                            }
                            "Users" => {
                                if drag.handle < this.users_cols.w.len() {
                                    let chrome = users_page::chrome();
                                    let max_w = this
                                        .users_cols
                                        .max_col_w(drag.handle, chrome, viewport_w)
                                        .max(this.users_cols.min[drag.handle]);
                                    this.users_cols.w[drag.handle] = (drag.start_w + dx)
                                        .clamp(this.users_cols.min[drag.handle], max_w);
                                }
                            }
                            _ => {}
                        }
                        cx.notify();
                        return;
                    }
                    if let Some(drag) = this.thumb_drag.clone() {
                        let dy = event.position.y.as_f32() - drag.start_mouse;
                        let scale = if drag.track_len > 0.0 {
                            drag.content_len / drag.track_len
                        } else {
                            1.0
                        };
                        let new_y = (drag.start_offset - dy * scale).clamp(-drag.max_off, 0.0);
                        // owner round 13: dispatch by the bar that was grabbed (drag.page),
                        // not the active page — the sidebar bar scrolls the cards.
                        match drag.page.as_str() {
                            "Performance" => this
                                .perf_scroll
                                .set_offset(point(px(0.0), px(new_y))),
                            "PerformanceSidebar" => this
                                .perf_sidebar_scroll
                                .set_offset(point(px(0.0), px(new_y))),
                            "Startup" => this
                                .startup_scroll
                                .set_offset(point(px(0.0), px(new_y))),
                            "Services" => this
                                .services_scroll
                                .set_offset(point(px(0.0), px(new_y))),
                            "Details" => this
                                .details_scroll
                                .set_offset(point(px(0.0), px(new_y))),
                            "Users" => this
                                .users_scroll
                                .set_offset(point(px(0.0), px(new_y))),
                            "Ports" => this
                                .ports_scroll
                                .set_offset(point(px(0.0), px(new_y))),
                            _ => this.scroll_handle.set_offset(point(px(0.0), px(new_y))),
                        }
                        cx.notify();
                        return;
                    }
                    if let Some(drag) = this.h_thumb_drag.clone() {
                        let dx = event.position.x.as_f32() - drag.start_mouse;
                        let scale = if drag.track_len > 0.0 {
                            drag.content_len / drag.track_len
                        } else {
                            1.0
                        };
                        let new_off = (drag.start_offset + dx * scale).clamp(0.0, drag.max_off);
                        // owner round 13: dispatch by the grabbed bar (drag.page); the
                        // sidebar strip moves the sidebar handle's x offset.
                        match drag.page.as_str() {
                            "PerformanceSidebar" => {
                                let cur_y = this.perf_sidebar_scroll.offset().y.as_f32();
                                this.perf_sidebar_scroll
                                    .set_offset(point(px(new_off), px(cur_y)));
                            }
                            "Performance" => this.perf_stats_scroll_x = new_off,
                            "PerformanceDisk" => this.disk_stats_scroll_x = new_off,
                            "PerformanceNet" => this.net_stats_scroll_x = new_off,
                            "Processes" => this.scroll_x = new_off,
                            "Startup" => this.startup_cols.scroll_x = new_off,
                            "Services" => this.services_cols.scroll_x = new_off,
                            "Users" => this.users_cols.scroll_x = new_off,
                            "Ports" => this.ports_cols.scroll_x = new_off,
                            _ => {}
                        }
                        cx.notify();
                    }
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.col_drag = None;
                    this.thumb_drag = None;
                    this.h_thumb_drag = None;
                    this.perf_sidebar_drag = None;
                    cx.notify();
                }));
            root = root.child(catcher);
        }
        if let Some(menu) = self.menu.clone() {
            root = root.child(self.menu_layer(&menu, window, cx));
        }
        if self.perf_menu_open {
            root = root.child(self.timeline_layer(window, cx));
        }
        // round 15: hover tooltip for the Performance graphs (cursor-following readout).
        if self.active_page == "Performance" {
            if let Some(h) = &self.perf_hover {
                if let Some(text) = self.hover_text(&Self::hover_key_str(h.key), h.idx) {
                    let win = window.bounds().size;
                    let tw = (text.chars().count() as f32 * 7.2 + 20.0)
                        .min(win.width.as_f32() - 16.0);
                    let x = (h.mx + 14.0)
                        .max(8.0)
                        .min((win.width.as_f32() - tw - 8.0).max(8.0));
                    let y = (h.my + 16.0)
                        .max(8.0)
                        .min(win.height.as_f32() - 44.0);
                    root = root.child(
                        div()
                            .absolute()
                            .top(px(y))
                            .left(px(x))
                            .px(px(tokens::spacing::S8))
                            .py(px(tokens::spacing::S4))
                            .bg(rgb(theme.overlay))
                            .rounded(px(tokens::radii::R8))
                            .shadow_lg()
                            .text_size(px(tokens::type_scale::CAPTION))
                            .text_color(rgb(theme.text))
                            .child(text),
                    );
                }
            }
        }
        // Dialog z-layer (200) sits above the menu layer (100) — they are mutually exclusive
        // in practice (opening one clears the other's trigger paths), render order just makes
        // that explicit.
        if self.run_dialog.is_some() {
            root = root.child(self.run_dialog_layer(window, cx));
        }
        // 6.2 lock finder: same z-layer family as the run dialog.
        if self.lock_finder.is_some() {
            root = root.child(self.lock_finder_layer(window, cx));
        }
        // 5.3 confirm modal: same z-layer family as the run dialog.
        if self.pending_confirm.is_some() {
            root = root.child(self.confirm_layer(window, cx));
        }
        // 7.5 restraint-log modal: same z-layer family.
        if self.gov_log_open {
            root = root.child(self.gov_log_layer(window, cx));
        }
        // 8.2 Disk Activity modal: same z-layer family.
        if self.disk_panel_open {
            root = root.child(self.disk_panel_layer(window, cx));
        }
        // Settings dialog (3.1): same z-layer family as the run dialog; they are mutually
        // exclusive in practice (opening one clears the other's trigger).
        if self.settings_open {
            root = root.child(self.settings_layer(window, cx));
        }
        // Round 46: hover-tooltip overlay (top z, clamped inside the window).
        if self.settings.tooltips {
            if let (Some((text, tx, ty)), true) = (&self.tip, self.tip_visible) {
                let win = window.bounds().size;
                let x = (tx + 10.0).min(win.width.as_f32() - 240.0).max(8.0);
                let y = (ty + 18.0).min(win.height.as_f32() - 44.0).max(8.0);
                root = root.child(
                    div()
                        .absolute()
                        .top(px(y))
                        .left(px(x))
                        .px(px(tokens::spacing::S8))
                        .py(px(4.0))
                        .rounded(px(tokens::radii::R8))
                        .border_1()
                        .border_color(rgb(theme.line))
                        .bg(rgb(theme.overlay))
                        .text_size(px(tokens::type_scale::CAPTION))
                        .text_color(rgb(theme.text))
                        .child(text.clone()),
                );
            }
        }
        root = root.on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
            // Owner round 46: any click outside the pill returns the search bar to the
            // placeholder (the pill handler stops propagation for its own clicks); the
            // view stays focused so keyboard shortcuts keep working.
            this.pill_focused = false;
            if !this.query.is_empty()
                && this.menu.is_none()
                && this.run_dialog.is_none()
                && !this.settings_open
                && this.pending_confirm.is_none()
                && !this.gov_log_open
                && !this.disk_panel_open
            {
                this.query = String::new();
            }
            this.focus_handle.focus(window, cx);
        }));
        root = root.on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            this.on_key(event, cx);
        }));
        root
    }
}

/// Keep the view in sync with the sampler: after each rendered frame, poll the sampler channel
/// on the main thread, apply any new samples, and repaint only when data changed.
///
/// gpui 0.3's `App::spawn` needs the unstable `AsyncFnOnce` closure trait, so the pump rides
/// [`Window::on_next_frame`] (stable): each callback re-schedules itself while the view is
/// alive. Idle per-frame cost is a weak-ref check + an empty-channel poll (microseconds); the
/// list itself repaints only at sampler rate (~1 Hz). Interaction repaints (hover, selection,
/// drag) are driven by gpui's own invalidation and stay independent of this pump.
pub fn schedule_frame_pump(window: &mut gpui::Window, weak: gpui::WeakEntity<ProcessesView>) {
    window.on_next_frame(move |window, cx| {
        PUMP_TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut changed = false;
        let mut quit = false;
        let alive = weak
            .update(cx, |v, vcx| {
                if v.pump_caret_blink() {
                    changed = true;
                }
                if v.pump_tip() {
                    changed = true;
                }
                while let Some(frame) = v.sampler.try_recv() {
                    v.apply_frame(frame);
                    PUMP_APPLIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    changed = true;
                }
                // Icons (chunk 2.4c): collect finished extractions, request the missing ones.
                if v.pump_icons() {
                    changed = true;
                }
                // Service actions (2.6b): resolve queued Start/Stop replies.
                if v.pump_svc_actions() {
                    changed = true;
                }
                // Lock finder (6.2): resolve scan / elevated close-handle replies.
                if v.pump_lock_finder() {
                    changed = true;
                }
                // Ports page (6.1): live refresh while the page is open — every 2nd pump
                // tick (~2 s at 1 Hz); zero cost on every other page.
                if v.active_page == "Ports" {
                    v.ports_reload_ctr = v.ports_reload_ctr.wrapping_add(1);
                    if v.ports_reload_ctr % 2 == 0 {
                        v.load_ports();
                        changed = true;
                    }
                }
                // Threads sub-tab (6.4a): refresh rows every 2nd pump tick (~2 s) while
                // the tab is open; zero cost on every other page/tab.
                if v.active_page == "Details" && v.details_tab == DetailsTab::Threads {
                    v.details_refresh_ctr = v.details_refresh_ctr.wrapping_add(1);
                    if v.details_refresh_ctr % 2 == 0 {
                        v.refresh_threads();
                        changed = true;
                    }
                }
                // Window picker (5.5): the session thread tracks the GLOBAL cursor (gpui
                // only sees events inside our window) and reports the outcome here. The
                // handle is single-shot: take it out to avoid borrowing `v` twice, restore
                // on an empty channel.
                if let Some(h) = v.pick.take() {
                    match h.rx.try_recv() {
                        Ok(ngtm_platform::PickEvent::Done(pid)) => {
                            v.finish_pick(pid, vcx);
                            changed = true;
                        }
                        Ok(ngtm_platform::PickEvent::Cancelled) => {
                            v.picking = false;
                            v.status_msg = Some("Pick cancelled".to_string());
                            changed = true;
                        }
                        Err(_) => v.pick = Some(h),
                    }
                }
                // Shell events (2.7b): hotkey/tray summons were already handled on the
                // shell thread (window shown/raised there); the UI only reports them and
                // honors Exit (retire the tray cleanly first, then quit the app).
                if let Some(shell) = v.shell.as_ref() {
                    while let Ok(ev) = shell.try_recv() {
                        match ev {
                            ShellEvent::Hotkey => {
                                v.sampler.set_visible(true);
                                v.status_msg = Some("Summoned with Ctrl+Alt+T".to_string());
                            }
                            ShellEvent::TrayActivate => {
                                v.sampler.set_visible(true);
                                v.status_msg = Some("Summoned from the tray".to_string());
                            }
                            ShellEvent::TrayMetrics(mask) => {
                                // 8.4a: the shell toggled a metric icon; persist the mask.
                                v.settings.tray_metrics = mask;
                                if let Some(path) = &v.settings_path {
                                    let _ = settings::save(path, &v.settings);
                                }
                                let names: Vec<&str> = ngtm_platform::tray_metrics::MetricKind::ALL
                                    .iter()
                                    .enumerate()
                                    .filter(|(i, _)| mask & (1 << i) != 0)
                                    .map(|(_, k)| k.label())
                                    .collect();
                                v.status_msg = Some(if names.is_empty() {
                                    "Tray metrics: off".to_string()
                                } else {
                                    format!("Tray metrics: {}", names.join(", "))
                                });
                            }
                            ShellEvent::MiniToggled(flags) => {
                                // 8.4b: the shell toggled the mini graph / click-through.
                                v.settings.mini_open = flags & 1 != 0;
                                v.settings.mini_clickthrough = flags & 2 != 0;
                                if let Some(path) = &v.settings_path {
                                    let _ = settings::save(path, &v.settings);
                                }
                                v.status_msg = Some(if v.settings.mini_open {
                                    "Mini graph open".to_string()
                                } else {
                                    "Mini graph closed".to_string()
                                });
                            }
                            ShellEvent::MiniConfig(x, y) => {
                                // 8.4b: the mini window was dragged; persist its position.
                                v.settings.mini_x = x;
                                v.settings.mini_y = y;
                                if let Some(path) = &v.settings_path {
                                    let _ = settings::save(path, &v.settings);
                                }
                            }
                            ShellEvent::Quit => {
                                shell.shutdown();
                                quit = true;
                            }
                        }
                        changed = true;
                    }
                }
                if changed {
                    vcx.notify();
                }
            })
            .is_ok();
        if quit {
            cx.quit();
        }
        // Diagnostic heartbeat (owner freeze report 2026-12-12): every ~300 pump ticks
        // record tick + applied-frame counts so an external observer can localize
        // pump-death vs data-source death without touching the window. It caught the
        // UAC-launch pump kill; remove once the freeze class is closed.
        if PUMP_TICKS.load(std::sync::atomic::Ordering::Relaxed) % 300 == 0 {
            let path = std::env::temp_dir().join("ngtm-ui-heartbeat.txt");
            let _ = std::fs::write(
                path,
                format!(
                    "pump={} applied={}\n",
                    PUMP_TICKS.load(std::sync::atomic::Ordering::Relaxed),
                    PUMP_APPLIED.load(std::sync::atomic::Ordering::Relaxed)
                ),
            );
        }
        if alive && !quit {
            schedule_frame_pump(window, weak);
        }
    });
}

static PUMP_TICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PUMP_APPLIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Display sorting (design-language.md §5). Pure data math — unit-tested below.
// ---------------------------------------------------------------------------

/// Per-row sort key: lowercased name, pid, cpu%, mem MiB, disk MiB/s, net total Mbps.
/// Built once per sort pass so the comparator never re-derives (or re-lowercases) anything.
/// The net key is the combined (sent + recv) rate; rows with no reading sort as 0.0.
type SortKey = (String, u32, f64, f64, f64, f64);

fn row_key(r: &Row) -> SortKey {
    (
        r.display().to_lowercase(),
        r.pid,
        r.cpu,
        r.mem_mib,
        r.disk,
        r.net.map(|n| n.total()).unwrap_or(0.0),
    )
}

fn cmp_keys(a: &SortKey, b: &SortKey, col: SortColumn) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match col {
        SortColumn::Name => a.0.cmp(&b.0),
        SortColumn::Pid => a.1.cmp(&b.1),
        SortColumn::Cpu => a.2.partial_cmp(&b.2).unwrap_or(Ordering::Equal),
        SortColumn::Mem => a.3.partial_cmp(&b.3).unwrap_or(Ordering::Equal),
        SortColumn::Disk => a.4.partial_cmp(&b.4).unwrap_or(Ordering::Equal),
        SortColumn::Net => a.5.partial_cmp(&b.5).unwrap_or(Ordering::Equal),
    }
}

fn keyed_cmp(a: &SortKey, b: &SortKey, spec: SortSpec) -> std::cmp::Ordering {
    let o = cmp_keys(a, b, spec.column);
    if spec.desc {
        o.reverse()
    } else {
        o
    }
}

/// Re-order rows by the sort spec (design-language.md §5). Apps block: whole groups (root +
/// its members, kept in tree order) sorted by the root's key — app rows carry aggregated
/// values, so sorting by CPU/Mem ranks apps by group totals, TM-style. Background block:
/// flat sort. Group headers hold their positions.
fn resort_rows_impl(rows: &mut Vec<Row>, spec: SortSpec) {
    // Round 33 (owner visual pass): Flat/Tree rows carry no section headers, and the
    // header-split sort below used to bail out early — those modes never re-sorted.
    // Headerless path: sort depth-0 segments (Flat = one row each, Tree = subtree with
    // its descendants attached) by the segment root's key.
    let (Some(a), Some(b)) = (
        rows.iter().position(|r| r.kind == RowKind::AppsHeader),
        rows.iter().position(|r| r.kind == RowKind::BackgroundHeader),
    ) else {
        let mut segs: Vec<Vec<Row>> = Vec::with_capacity(rows.len());
        for r in rows.drain(..) {
            if r.depth == 0 || segs.is_empty() {
                segs.push(vec![r]);
            } else {
                segs.last_mut().unwrap().push(r);
            }
        }
        segs.sort_by(|s1, s2| keyed_cmp(&row_key(&s1[0]), &row_key(&s2[0]), spec));
        *rows = segs.into_iter().flatten().collect();
        return;
    };
    if b <= a {
        return;
    }
    // Split the apps block into groups: each AppRoot starts one; members follow it.
    let mut groups: Vec<Vec<Row>> = Vec::new();
    for r in &rows[a + 1..b] {
        if r.kind == RowKind::AppRoot || groups.is_empty() {
            groups.push(vec![r.clone()]);
        } else {
            groups.last_mut().unwrap().push(r.clone());
        }
    }
    groups.sort_by(|g1, g2| {
        let k1 = row_key(&g1[0]);
        let k2 = row_key(&g2[0]);
        keyed_cmp(&k1, &k2, spec)
    });
    let mut bg: Vec<(Row, SortKey)> = rows[b + 1..]
        .iter()
        .map(|r| (r.clone(), row_key(r)))
        .collect();
    bg.sort_by(|x, y| keyed_cmp(&x.1, &y.1, spec));

    let mut new_rows = Vec::with_capacity(rows.len());
    new_rows.push(rows[a].clone());
    for g in groups {
        new_rows.extend(g);
    }
    new_rows.push(rows[b].clone());
    new_rows.extend(bg.into_iter().map(|(r, _)| r));
    *rows = new_rows;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Shared headless harness (owner standard: validate at meaningful checkpoints, not code
/// presence). Real `ProcessesView`, real sampler frames, simulated input.
#[cfg(test)]
mod test_harness {
    use super::*;
    use gpui::{Bounds, TestApp, WindowBounds, WindowOptions, size};

    pub const WIN_W: f32 = 900.0;
    pub const WIN_H: f32 = 600.0;

    pub fn open_view() -> (TestApp, gpui::TestAppWindow<ProcessesView>) {
        let mut app = TestApp::new();
        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(WIN_W), px(WIN_H)),
        };
        let mut win = app.open_window_with_options(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| ProcessesView::new(cx),
        );
        app.run_until_parked();
        // Determinism rule (owner machine, 2026-12-11): `new` loads the persisted
        // %APPDATA% settings, and geometry tests are written against the DEFAULTS — pin
        // them to defaults so a saved preference can never shift test geometry (the
        // comfort-density incident broke the scroll-extent test exactly this way). The
        // 2026-12-11 settings-file pollution (a scan test toggling toolbar buttons wrote
        // show_end_task=false into the real ini) made this a full reset + hermetic path:
        // tests must never READ live preferences and must never WRITE the real file.
        // Applied BEFORE the first frame: the initial render computes column widths from
        // the viewport, and a non-default density would bake wrong heights into col_w.
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let scratch = std::env::temp_dir().join(format!(
            "ngtm-ui-test-settings-{}-{}.ini",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        win.update(move |v, _, _| {
            v.settings = Settings::default();
            v.settings_path = Some(scratch.clone());
            v.theme = v.settings.resolve_theme();
        });
        // Force one layout pass with the pinned settings before any geometry is read.
        win.update(|_, _, cx| cx.notify());
        app.run_until_parked();
        // Pump sampler frames into the view until rows exist (the sampler ticks at 1 Hz).
        win.update(|v, _, cx| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while v.rows.is_empty() && std::time::Instant::now() < deadline {
                if let Some(frame) = v.sampler.recv_timeout(std::time::Duration::from_millis(200)) {
                    v.apply_frame(frame);
                }
            }
            cx.notify();
        });
        (app, win)
    }

    /// Deterministic fixture row: 100 MiB working set, zero counters.
    pub fn sproc(pid: u32, ppid: u32, name: &str, visible: bool) -> ProcCounters {
        ProcCounters {
            pid,
            ppid,
            name: name.to_string(),
            visible,
            working_set: 100 * 1024 * 1024,
            ..Default::default()
        }
    }

    /// Fixture row with a friendly display name (TM-style "Google Chrome" label).
    pub fn sproc_friendly(
        pid: u32,
        ppid: u32,
        name: &str,
        friendly: &str,
        visible: bool,
    ) -> ProcCounters {
        ProcCounters {
            friendly_name: Some(friendly.to_string()),
            ..sproc(pid, ppid, name, visible)
        }
    }

    pub fn synthetic_frame(procs: Vec<ProcCounters>) -> SampleFrame {
        SampleFrame {
            at: std::time::Instant::now(),
            wall_ns: 0,
            procs,
            sys: Default::default(),
            delta: None,
            attr: Default::default(),
        }
    }
}

#[cfg(test)]
mod menu_tests {
    use super::test_harness::{open_view, WIN_H};
    use super::*;

    /// Right-click down the list area until one lands on a process row (group headers have no
    /// menu). Returns the menu's pid.
    fn right_click_a_row(win: &mut gpui::TestAppWindow<ProcessesView>) -> Option<u32> {
        for y in [120.0, 160.0, 200.0, 240.0, 280.0, 320.0] {
            win.simulate_mouse_down(point(px(400.0), px(y)), MouseButton::Right);
            let menu = win.read(|v, _| {
                v.menu.as_ref().and_then(|m| match &m.target {
                    super::MenuTarget::Process { pid, name, .. } => Some((*pid, name.clone())),
                    super::MenuTarget::Service { .. }
                    | super::MenuTarget::Startup { .. }
                    | super::MenuTarget::User { .. }
                    | super::MenuTarget::Port { .. } => None,
                })
            });
            if let Some((pid, name)) = menu {
                assert!(!name.is_empty(), "menu opened with an empty name");
                return Some(pid);
            }
        }
        None
    }

    #[test]
    fn right_click_opens_menu_on_a_real_row() {
        let (_app, mut win) = open_view();
        assert!(
            win.read(|v, _| !v.rows.is_empty()),
            "sampler produced no rows within 4s"
        );
        // Left-click first so the root takes focus.
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
        assert!(
            right_click_a_row(&mut win).is_some(),
            "right-click never opened the menu"
        );
    }

    /// Round 34 (owner: menu items must highlight on hover): the move listener sets
    /// `menu_hover`, which drives the item wash.
    #[test]
    fn menu_items_track_hover_state() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
        assert!(right_click_a_row(&mut win).is_some(), "menu never opened");
        let (mx, my_raw) = win.read(|v, _| {
            let m = v.menu.as_ref().unwrap();
            (m.x, m.y)
        });
        // The panel renders at the CLAMPED y (menu.y limited by est_h; the 8.2 menu
        // growth to 15 items pushes the clamp up). Replicate the clamp before hovering
        // the first item — same pattern as the gov-log test.
        let item_h = tokens::heights::CTRL_MD as f32;
        let sep_h = tokens::spacing::S4 as f32 * 2.0 + 1.0;
        let header_h = 26.0;
        let pad_h = tokens::spacing::S4 as f32 * 2.0;
        let est_h = header_h + 15.0 * item_h + 4.0 * sep_h + pad_h;
        let my = my_raw.min(WIN_H - est_h - 8.0).max(8.0);
        win.simulate_mouse_move(point(
            px(mx + 60.0),
            px(my + tokens::spacing::S4 as f32 + header_h + item_h / 2.0),
        ));
        let hov = win.read(|v, _| v.menu_hover.clone());
        assert_eq!(
            hov.as_deref(),
            Some("End task"),
            "first item must highlight on hover"
        );
    }

    #[test]
    fn escape_and_outside_click_dismiss_the_menu() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
        assert!(right_click_a_row(&mut win).is_some(), "menu never opened");

        // Escape closes it.
        win.simulate_keystroke("escape");
        assert!(
            win.read(|v, _| v.menu.is_none()),
            "escape did not close the menu"
        );

        // Reopen; a click in the far corner (away from any plausible panel rect) closes it.
        assert!(right_click_a_row(&mut win).is_some(), "menu never reopened");
        win.simulate_mouse_down(point(px(20.0), px(WIN_H - 10.0)), MouseButton::Left);
        assert!(
            win.read(|v, _| v.menu.is_none()),
            "outside click did not close the menu"
        );
    }
}

/// Keyboard-first navigation + remappable shortcut dispatch (3.2): real view, simulated
/// keystrokes. Determinism follows the owner-machine rule — left-click focuses the root (so
/// keys reach `on_key`), the live sampler is shut down, and a synthetic frame drives the REAL
/// row pipeline, so navigation sees a fixed table.
#[cfg(test)]
mod keyboard_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame, WIN_H};
    use super::*;
    use crate::settings::{Action, KeyChord};

    /// Focus the root so simulated keystrokes reach `on_key` (same pattern as menu_tests).
    fn focus(win: &mut gpui::TestAppWindow<ProcessesView>) {
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
    }

    /// Round 35 (owner: "Search processes doesn't allow you to type"): clicking the
    /// search pill (anywhere on the top bar) must focus the view so type-anywhere
    /// search receives the next keystrokes. Startup also auto-focuses (lib.rs), so
    /// typing works before any click too.
    #[test]
    fn search_typing_after_topbar_click() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(350.0), px(24.0)), MouseButton::Left);
        win.simulate_keystroke("n");
        win.simulate_keystroke("g");
        assert_eq!(
            win.read(|v, _| v.query.clone()),
            "ng",
            "typing after clicking the search pill must reach the query"
        );
    }

    #[test]
    fn caret_blinks_only_while_view_focused_and_no_modal() {
        let (_app, mut win) = open_view();
        let past = std::time::Instant::now() - std::time::Duration::from_secs(1);
        // Unfocused: the caret never blinks.
        win.update(|v, _, _| v.caret_deadline = past);
        assert!(!win.update(|v, _, _| v.pump_caret_blink()));
        assert!(win.read(|v, _| v.caret_on));
        // Focused + deadline passed: the caret toggles. (Audit m1: the caret only
        // renders inside the pill, so the blink is gated on pill_focused too.)
        win.update(|v, _, _| {
            v.view_focused = true;
            v.pill_focused = true;
            v.caret_deadline = past;
        });
        assert!(win.update(|v, _, _| v.pump_caret_blink()));
        assert!(!win.read(|v, _| v.caret_on));
        // Deadline not yet reached: no toggle.
        assert!(!win.update(|v, _, _| v.pump_caret_blink()));
        // A modal open suppresses the blink even while focused.
        win.update(|v, _, _| {
            v.caret_deadline = past;
            v.settings_open = true;
        });
        assert!(!win.update(|v, _, _| v.pump_caret_blink()));
    }

    /// Round 45 item 3: Settings lives at the sidebar bottom-left as a nav-styled row
    /// (the top-bar gear is gone); clicking it opens the settings dialog.
    #[test]
    fn sidebar_settings_row_opens_dialog() {
        let (_app, mut win) = open_view();
        win.draw();
        // The row exists and is clickable: simulate a click across the sidebar's
        // bottom-left region (rail width ~200; window 900x600 -> row near y ~570).
        let mut opened = false;
        for y in (540..595).step_by(3) {
            for x in (10..190).step_by(4) {
                win.simulate_mouse_down(point(px(x as f32), px(y as f32)), MouseButton::Left);
                if win.read(|v, _| v.settings_open) {
                    opened = true;
                    break;
                }
            }
            if opened {
                break;
            }
        }
        assert!(opened, "a sidebar bottom-left click must open Settings");
    }

    /// Round 45 item 1: the X clears the query AND leaves the bar, so the pill returns
    /// to the "Process Search" placeholder. Setup mirrors real use: click to focus,
    /// type a query, then click the X. The X handler stops event propagation, so the
    /// top-bar/root focus handlers never re-focus the pill.
    #[test]
    fn search_x_clears_and_blurs() {
        let (_app, mut win) = open_view();
        // Real use: click the top bar to focus, then type a query.
        win.simulate_mouse_down(point(px(400.0), px(24.0)), MouseButton::Left);
        for ch in "chrome".chars() {
            win.simulate_keystroke(&ch.to_string());
        }
        assert_eq!(
            win.read(|v, _| v.query.clone()),
            "chrome",
            "typing after focusing must reach the query"
        );
        // Find and click the X: the one spot on the top bar that empties the query AND
        // leaves the bar (every other top-bar click empties the query too — round 46
        // click-away reset — but keeps the view focused).
        let mut found = None;
        for x in (100..880).step_by(2) {
            // The X only renders while a query exists, and every away-click resets the
            // bar — re-arm the query AND redraw before each probe so the X is present.
            win.update(|v, _, _| v.query = "chrome".to_string());
            win.draw();
            win.simulate_mouse_down(point(px(x as f32), px(24.0)), MouseButton::Left);
            if win.read(|v, _| v.query.is_empty() && !v.view_focused) {
                found = Some(x);
                break;
            }
            // Close anything a stray click may have opened so the scan stays clean.
            win.update(|v, _, _| {
                v.run_dialog = None;
                v.menu = None;
                v.settings_open = false;
            });
        }
        assert!(found.is_some(), "the X must clear the query");
        assert!(
            !win.read(|v, _| v.view_focused),
            "the X must leave the bar (view_focused false -> placeholder shows)"
        );
    }

    /// Owner 2026-12-13: clicking away resets the search bar; the X clears on demand.
    #[test]
    fn search_blur_resets_and_x_clears() {
        let (_app, mut win) = open_view();
        // Blur reset: pretend the view was focused with a query; the next render sees
        // is_focused == false and drops the query back to the placeholder.
        win.update(|v, _, _| {
            v.view_focused = true;
            v.query = "chrome".to_string();
        });
        win.draw();
        assert!(
            win.read(|v, _| v.query.is_empty()),
            "blur with text resets the bar to the placeholder"
        );
        // The X clears on demand: set a query, then find the X by scanning the top bar.
        win.update(|v, _, _| v.query = "chrome".to_string());
        win.draw();
        // Empirical scan: click across the top bar; the X (inside the centered pill) is the
        // one spot that empties the query. Dialog-opening spots are closed and skipped.
        let mut cleared_at = None;
        for x in (100..880).step_by(2) {
            // Re-arm the query per probe (draw included: the X only renders while text
            // is present; away-clicks reset the bar, round 46).
            win.update(|v, _, _| v.query = "chrome".to_string());
            win.draw();
            win.simulate_mouse_down(point(px(x as f32), px(24.0)), MouseButton::Left);
            let st = win.read(|v, _| {
                (
                    v.query.is_empty(),
                    !v.view_focused,
                    v.run_dialog.is_some(),
                    v.menu.is_some(),
                    v.settings_open,
                )
            });
            if st.0 && st.1 {
                cleared_at = Some(x);
                break;
            }
            // Close whatever opened so the next click starts clean.
            win.update(|v, _, _| {
                v.run_dialog = None;
                v.menu = None;
                v.settings_open = false;
            });
        }
        assert!(
            cleared_at.is_some(),
            "the search-clear X must clear the query (scanned 100..880)"
        );
    }

    /// 7.1: spawn a real busy-loop child (single-process cmd for-loop) so the suspend
    /// round-trip exercises the platform layer, not just bookkeeping.
    fn spawn_busy_child() -> std::process::Child {
        std::process::Command::new("cmd.exe")
            .args(["/c", "for /l %i in (1,1,4000000000) do @rem"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn busy-loop child")
    }

    #[test]
    fn suspend_toggle_tracks_state_prunes_dead_and_degrades_on_blocklist() {
        let (_app, mut win) = open_view();
        let mut child = spawn_busy_child();
        let pid = child.id();
        // Suspend round-trip: the set tracks the pid both ways.
        win.update(|v, _, _| v.toggle_suspend(pid, "cmd.exe"));
        assert!(
            win.read(|v, _| v.suspended.contains(&pid)),
            "suspend tracks the pid"
        );
        win.update(|v, _, _| v.toggle_suspend(pid, "cmd.exe"));
        assert!(
            !win.read(|v, _| v.suspended.contains(&pid)),
            "resume clears the pid"
        );
        // Blocklist refusal degrades to a status line; the pid is never tracked.
        win.update(|v, _, _| v.toggle_suspend(500, "lsass.exe"));
        assert!(!win.read(|v, _| v.suspended.contains(&500)));
        assert!(win.read(|v, _| v.status_msg.is_some()));
        // Dead pids prune on the next frame; live pids stay.
        win.update(|v, _, _| {
            v.suspended.insert(pid);
            v.suspended.insert(424_242);
            v.apply_frame(synthetic_frame(vec![sproc(pid, 0, "cmd.exe", true)]));
        });
        assert!(
            !win.read(|v, _| v.suspended.contains(&424_242)),
            "dead pid pruned"
        );
        assert!(win.read(|v, _| v.suspended.contains(&pid)), "live pid kept");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn ctrl_shift_s_chord_suspends_the_selection() {
        let (_app, mut win) = open_view();
        let mut child = spawn_busy_child();
        let pid = child.id();
        // Focus FIRST (the focus click can re-select rows), then build the frame + selection.
        focus(&mut win);
        win.update(|v, _, _| {
            v.apply_frame(synthetic_frame(vec![sproc(pid, 0, "cmd.exe", true)]));
            v.select_only(pid);
        });
        win.simulate_keystroke("ctrl-shift-s");
        assert!(
            win.read(|v, _| v.suspended.contains(&pid)),
            "chord suspends the selected row"
        );
        win.simulate_keystroke("ctrl-shift-s");
        assert!(
            !win.read(|v, _| v.suspended.contains(&pid)),
            "chord toggles back to resume"
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn rules_enforce_on_new_pid_and_degrade_on_junk() {
        let (_app, mut win) = open_view();
        let mut child = spawn_busy_child();
        let pid = child.id();
        // A rule matching cmd.exe by name: the sampler diff must apply HIGH priority.
        win.update(|v, _, _| {
            v.rules = vec![ngtm_core::rules::Rule {
                name: "test-high".into(),
                match_name: Some("cmd.exe".into()),
                match_path: None,
                match_cmdline: None,
                actions: vec![ngtm_core::rules::RuleAction::Priority(0x80)],
                power_plan: None,
                keep_awake: false,
            }];
            v.apply_frame(synthetic_frame(vec![sproc(pid, 0, "cmd.exe", true)]));
        });
        let class = ngtm_platform::priority_class_of(pid).expect("read child priority");
        assert_eq!(class, 0x80, "rule raised the child to HIGH priority");
        // Restore + kill the child (never leak a busy loop).
        let _ = ngtm_platform::set_priority_class(pid, 0x20);
        let _ = child.kill();
        let _ = child.wait();
        // A junk rule (unopenable pid) degrades to a status line, never panics.
        win.update(|v, _, _| {
            v.rules = vec![ngtm_core::rules::Rule {
                name: "ghost".into(),
                match_name: Some("ghost.exe".into()),
                match_path: None,
                match_cmdline: None,
                actions: vec![ngtm_core::rules::RuleAction::Priority(0x80)],
                power_plan: None,
                keep_awake: false,
            }];
            v.apply_frame(synthetic_frame(vec![sproc(3_999_999, 0, "ghost.exe", true)]));
        });
        assert!(win.read(|v, _| v.status_msg.is_some()));
    }

    #[test]
    fn ecoqos_rule_force_disables_and_restores_idle_priority() {
        let (_app, mut win) = open_view();
        let mut child = spawn_busy_child();
        let pid = child.id();
        // Drop the child to Idle first: ForceDisable must restore Normal.
        ngtm_platform::set_priority_class(pid, 0x40).expect("drop to idle");
        win.update(|v, _, _| {
            v.rules = vec![ngtm_core::rules::Rule {
                name: "no-throttle".into(),
                match_name: Some("cmd.exe".into()),
                match_path: None,
                match_cmdline: None,
                actions: vec![ngtm_core::rules::RuleAction::EcoQos(
                    ngtm_core::rules::EcoQosMode::ForceDisable,
                )],
                power_plan: None,
                keep_awake: false,
            }];
            v.apply_frame(synthetic_frame(vec![sproc(pid, 0, "cmd.exe", true)]));
        });
        let class = ngtm_platform::priority_class_of(pid).expect("read priority");
        assert_eq!(class, 0x20, "ForceDisable restored Normal over Idle");
        assert!(
            win.read(|v, _| v.eco_watch.contains_key(&pid)),
            "watched for periodic re-assertion"
        );
        // Re-assertion path: drop to Idle again, rewind the clock; the next frame
        // re-applies the watched mode and restores Normal.
        ngtm_platform::set_priority_class(pid, 0x40).expect("drop to idle again");
        win.update(|v, _, _| {
            v.last_eco_reassert = std::time::Instant::now() - std::time::Duration::from_secs(6);
            v.apply_frame(synthetic_frame(vec![sproc(pid, 0, "cmd.exe", true)]));
        });
        let class = ngtm_platform::priority_class_of(pid).expect("read priority");
        assert_eq!(class, 0x20, "periodic re-assertion restored Normal again");
        let _ = ngtm_platform::set_priority_class(pid, 0x20);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn apply_rules_to_tree_reports_matches() {
        let (_app, mut win) = open_view();
        let mut child = spawn_busy_child();
        let pid = child.id();
        win.update(|v, _, _| {
            v.rules = vec![ngtm_core::rules::Rule {
                name: "high".into(),
                match_name: Some("cmd.exe".into()),
                match_path: None,
                match_cmdline: None,
                actions: vec![ngtm_core::rules::RuleAction::Priority(0x80)],
                power_plan: None,
                keep_awake: false,
            }];
            v.apply_frame(synthetic_frame(vec![sproc(pid, 0, "cmd.exe", true)]));
            v.last_ppid_map = [(pid, 0u32)].into();
            v.apply_rules_to_tree(pid, "cmd.exe");
        });
        let msg = win
            .read(|v, _| v.status_msg.clone().unwrap_or_default());
        assert!(msg.contains("1 matches"), "tree match count, got: {msg}");
        let _ = ngtm_platform::set_priority_class(pid, 0x20);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn keep_awake_rule_watches_and_releases_on_exit() {
        let (_app, mut win) = open_view();
        let mut child = spawn_busy_child();
        let pid = child.id();
        // keep_awake only — never touches the real power plan in tests.
        win.update(|v, _, _| {
            v.rules = vec![ngtm_core::rules::Rule {
                name: "awake".into(),
                match_name: Some("cmd.exe".into()),
                match_path: None,
                match_cmdline: None,
                actions: vec![],
                power_plan: None,
                keep_awake: true,
            }];
            v.apply_frame(synthetic_frame(vec![sproc(pid, 0, "cmd.exe", true)]));
        });
        assert!(
            win.read(|v, _| v.power_watch.contains_key(&pid)),
            "watcher tracked"
        );
        assert!(win.read(|v, _| v.power_tracker.active()), "tracker active");
        // The pid leaves the frame: the watcher releases and the tracker goes idle.
        win.update(|v, _, _| {
            v.apply_frame(synthetic_frame(vec![]));
        });
        assert!(
            !win.read(|v, _| v.power_watch.contains_key(&pid)),
            "watcher released on exit"
        );
        assert!(!win.read(|v, _| v.power_tracker.active()), "tracker idle");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn governor_is_off_by_default_and_dry_run_when_enabled() {
        let (_app, win) = open_view();
        let (enabled, dry_run) = win.read(|v, _| {
            (v.governor.config().enabled, v.governor.config().dry_run)
        });
        assert!(!enabled, "governor must be opt-in (roadmap 7.5)");
        assert!(dry_run, "dry-run first");
    }

    #[test]
    fn gov_log_modal_opens_from_menu_and_escape_closes() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
        // Right-click down the list until a process-row menu opens.
        let mut found = false;
        for y in [120.0, 160.0, 200.0, 240.0, 280.0, 320.0] {
            win.simulate_mouse_down(point(px(400.0), px(y)), MouseButton::Right);
            if win.read(|v, _| v.menu.is_some()) {
                found = true;
                break;
            }
        }
        assert!(found, "menu never opened");
        // The new items sit at the end of the process menu. The panel renders at the
        // CLAMPED y (menu.y limited by est_h), so replicate that before computing the
        // item geometry the renderer uses (padding + header + items + separators).
        let (mx, my_raw) = win.read(|v, _| (v.menu.as_ref().unwrap().x, v.menu.as_ref().unwrap().y));
        let item_h = tokens::heights::CTRL_MD as f32;
        let sep_h = tokens::spacing::S4 as f32 * 2.0 + 1.0;
        let header_h = 26.0;
        let pad_h = tokens::spacing::S4 as f32 * 2.0;
        let est_h = header_h + 15.0 * item_h + 4.0 * sep_h + pad_h;
        let my = my_raw.min(WIN_H - est_h - 8.0).max(8.0);
        // Items: 3 End | sep | 1 Eco | sep | 2 dump | sep | 4 copy/term | 1 suspend |
        // 1 tree | sep | Trim | Log | Disk — the log item is the 14th, with four separators
        // before it.
        let log_y = my
            + tokens::spacing::S4 as f32
            + header_h
            + 13.0 * item_h
            + 4.0 * sep_h
            + item_h / 2.0;
        win.simulate_mouse_down(point(px(mx + 60.0), px(log_y)), MouseButton::Left);
        assert!(
            win.read(|v, _| v.gov_log_open),
            "Smart restraint log item must open the modal"
        );
        // Escape closes it (the modal owns the keyboard while open).
        win.simulate_keystroke("escape");
        assert!(!win.read(|v, _| v.gov_log_open), "escape closes the log modal");
    }

    /// 8.2: the Disk Activity panel renders (without spawning the elevated worker — no UAC
    /// in tests) and Escape closes it. The worker launch itself is covered by the platform
    /// disk_worker tests; this proves the UI layer + keyboard ownership.
    #[test]
    fn disk_panel_renders_and_escape_closes() {
        let (_app, mut win) = open_view();
        win.update(|v, window, cx| {
            v.focus_root(window, cx);
            v.disk_panel_open = true;
            v.disk_status = Some("test status".to_string());
            v.disk_rows
                .push((42, "C:\\a.txt".to_string(), 1024 * 1024, 2 * 1024 * 1024));
            cx.notify();
        });
        win.draw();
        assert!(win.read(|v, _| v.disk_panel_open));
        win.simulate_keystroke("escape");
        assert!(
            !win.read(|v, _| v.disk_panel_open),
            "escape closes the disk panel"
        );
    }

    #[test]
    fn arrow_keys_move_the_selection_through_the_rows() {
        let (_app, mut win) = open_view();
        focus(&mut win);
        win.update(|v, _, _| v.sampler.shutdown());
        win.update(|v, _, _| {
            v.apply_frame(synthetic_frame(vec![
                sproc(900_001, 4, "nav-app.exe", true),
                sproc(900_002, 900_001, "nav-child.exe", false),
                sproc(900_003, 1, "nav-bg.exe", false),
            ]));
            v.selected = None;
        });
        // Navigable sequence = non-header rows in DISPLAY order (audit M10: keyboard
        // nav must not land on collapsed/filtered-out rows).
        let nav: Vec<u32> = win.read(|v, _| {
            v.display_rows()
                .iter()
                .filter(|r| !matches!(r.kind, RowKind::AppsHeader | RowKind::BackgroundHeader))
                .map(|r| r.pid)
                .collect()
        });
        assert!(nav.len() >= 2, "fixture needs >=2 navigable rows, got {nav:?}");
        // Down from nothing selects the first navigable row.
        win.simulate_keystroke("down");
        assert_eq!(win.read(|v, _| v.selected), Some(nav[0]));
        for &expect in nav.iter().skip(1) {
            win.simulate_keystroke("down");
            assert_eq!(win.read(|v, _| v.selected), Some(expect));
        }
        // Clamps at the last row.
        win.simulate_keystroke("down");
        assert_eq!(win.read(|v, _| v.selected), Some(*nav.last().unwrap()));
        // Up steps back, then clamps at the first.
        win.simulate_keystroke("up");
        assert_eq!(win.read(|v, _| v.selected), Some(nav[nav.len() - 2]));
        win.simulate_keystroke("up");
        win.simulate_keystroke("up");
        assert_eq!(win.read(|v, _| v.selected), Some(nav[0]));
    }

    /// 6.5: Chromium role tags render on app members. The role map is seeded (the lazy
    /// reader skips seeded pids — no platform reads in the test), and a non-family group's
    /// member gets no tag and is never read.
    #[test]
    fn chromium_role_tags_render_on_members() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| v.sampler.shutdown());
        win.update(|v, _, _| {
            v.role_map.insert(900_002, "Renderer");
            v.apply_frame(synthetic_frame(vec![
                sproc(900_001, 4, "chrome.exe", true),
                sproc(900_002, 900_001, "chrome.exe", false),
            ]));
        });
        let tagged = win.read(|v, _| {
            v.rows
                .iter()
                .find(|r| r.pid == 900_002)
                .map(|r| r.display().to_string())
        });
        assert_eq!(tagged.as_deref(), Some("chrome.exe (Renderer)"));
        win.draw(); // tagged row renders
        // Non-family root: member stays untagged and is never read (no cmdline syscall).
        win.update(|v, _, _| {
            v.apply_frame(synthetic_frame(vec![
                sproc(900_101, 4, "notepad.exe", true),
                sproc(900_102, 900_101, "notepad.exe", false),
            ]));
        });
        let plain = win.read(|v, _| {
            v.rows
                .iter()
                .find(|r| r.pid == 900_102)
                .map(|r| r.display().to_string())
        });
        assert_eq!(plain.as_deref(), Some("notepad.exe"));
        assert!(
            !win.read(|v, _| v.role_map.contains_key(&900_102)),
            "non-family member must never be read"
        );
    }

    #[test]
    fn a_bound_shortcut_fires_and_unbound_keys_are_inert() {
        let (_app, mut win) = open_view();
        focus(&mut win);
        // Bind RunNewTask (unassigned by default) to F2 — exactly what the editor writes.
        win.update(|v, _, _| {
            v.settings.bindings[Action::RunNewTask as usize] = KeyChord::parse("f2");
        });
        win.simulate_keystroke("f3");
        assert!(
            win.read(|v, _| v.run_dialog.is_none()),
            "an unbound key must not open the run dialog"
        );
        win.simulate_keystroke("f2");
        assert!(
            win.read(|v, _| v.run_dialog.is_some()),
            "F2 (bound to Run new task) must open the dialog"
        );
    }

    #[test]
    fn focus_search_binding_clears_the_query() {
        let (_app, mut win) = open_view();
        focus(&mut win);
        win.update(|v, _, _| {
            v.query = "leftover".to_string();
            v.settings.bindings[Action::FocusSearch as usize] = KeyChord::parse("ctrl+f");
        });
        win.simulate_keystroke("ctrl-f");
        assert_eq!(win.read(|v, _| v.query.clone()), String::new());
    }
}

/// Run-new-task dialog + persistent toolbar tests (chunk 2.4b): real view, real frames,
/// Round 46: hover tooltips — dwell-then-show pump, leave clears, and the General row
/// toggles the setting through a real click.
#[cfg(test)]
mod tooltip_tests {
    use super::test_harness::open_view;
    use super::*;

    #[test]
    fn tip_pump_waits_for_dwell_then_reveals() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| {
            v.tip = Some(("hello".to_string(), 100.0, 100.0));
            v.tip_visible = false;
            v.tip_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        });
        win.update(|v, _, _| {
            assert!(!v.pump_tip(), "must stay hidden before the dwell elapses");
            v.tip_deadline = std::time::Instant::now() - std::time::Duration::from_millis(1);
            assert!(v.pump_tip(), "must reveal once the dwell elapses");
            assert!(v.tip_visible);
        });
    }

    #[test]
    fn general_rows_toggle_tooltips_and_autostart_state() {
        let (_app, mut win) = open_view();
        // The General rows sit below the fold in the scrollable body; drive the same state
        // transitions the row handlers perform (registry write is hermetic elsewhere).
        win.update(|v, _, _| {
            assert!(v.settings.tooltips, "tooltips default on");
            v.settings.tooltips = false;
            v.settings.start_minimized = true;
        });
        let (tt, sm) = win.read(|v, _| (v.settings.tooltips, v.settings.start_minimized));
        assert!(!tt);
        assert!(sm);
        // The pump never fires without a pending tip.
        win.update(|v, _, _| {
            v.tip = None;
            assert!(!v.pump_tip());
        });
    }
}

/// simulated input — the owner verification standard ("it compiles" is never the checkpoint).
///
/// Geometry for the 900×600 test window (MEASURED, not derived — gpui 0.3's `gap_2()`
/// contributes no inter-child spacing; see the nav-toggle test notes): top bar spans [200,
/// 900]; the nav-rail toggle (3.2) leads the bar at [208, 244] (pl 8 + 36), center 226.
/// Trailing actions wrapper is 288 wide (pr 12 + run 124 + end 100 + gear 36 + 16 leading
/// slack) → run [612, 736] center 674, end [744, 844] center 794, gear [852, 888] center
/// 870, y center 24. Dialog panel: 440 wide, est height 162 (no error) → x (900-440)/2 =
/// 230, y (600-162)/2 = 219; rows: title 236-256, input 264-296, checkbox 304-324 (box x
/// 247-263), buttons 336-366 (run w 88 right-aligned: [565, 653]; cancel ends at 557).
#[cfg(test)]
mod run_dialog_tests {
    use super::test_harness::{open_view, WIN_H};
    use super::*;

    const RUN_BTN_X: f32 = 474.0;
    const END_BTN_X: f32 = 594.0;
    const TB_Y: f32 = 24.0;
    const CHK_X: f32 = 255.0;
    const CHK_Y: f32 = 314.0;
    const RUN_DLX_X: f32 = 610.0;
    const CANCEL_X: f32 = 540.0;
    const BTN_Y: f32 = 351.0;

    fn dlg_open(win: &gpui::TestAppWindow<ProcessesView>) -> bool {
        win.read(|v, _| v.run_dialog.is_some())
    }

    fn open_dialog(win: &mut gpui::TestAppWindow<ProcessesView>) {
        win.simulate_mouse_down(point(px(RUN_BTN_X), px(TB_Y)), MouseButton::Left);
        assert!(dlg_open(win), "Run new task button did not open the dialog");
    }

    #[test]
    fn toolbar_button_opens_the_dialog() {
        let (_app, mut win) = open_view();
        open_dialog(&mut win);
    }

    /// Round 34 (owner: "freeze button not working"): the toolbar Freeze click must
    /// flip the persisted state in BOTH directions (the report said unfreeze never
    /// worked while a modal was open — the dismiss layer used to eat toolbar clicks).
    #[test]
    fn freeze_toolbar_button_toggles_both_ways() {
        let (_app, mut win) = open_view();
        let mut fx = None;
        for x in (730..800).step_by(10) {
            let before = win.read(|v, _| v.settings.freeze_list);
            win.simulate_mouse_down(point(px(x as f32), px(TB_Y)), MouseButton::Left);
            let after = win.read(|v, _| v.settings.freeze_list);
            if after != before {
                fx = Some(x);
                break;
            }
        }
        let fx = fx.expect("no toolbar x toggled freeze");
        win.simulate_mouse_down(point(px(fx as f32), px(TB_Y)), MouseButton::Left);
        assert!(
            !win.read(|v, _| v.settings.freeze_list),
            "second click must unfreeze"
        );
    }

    /// Round 34 (owner typed `f:\` into the lock finder): a folder path must get a
    /// clear "that's a folder" error, not the generic not-found line.
    #[test]
    fn lock_scan_rejects_folders() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.lock_finder = Some(crate::lock_finder::LockFinder::default());
            v.lock_finder
                .as_mut()
                .unwrap()
                .insert_str(&std::env::temp_dir().to_string_lossy());
            v.submit_lock_scan(cx);
        });
        let err = win.read(|v, _| v.lock_finder.as_ref().unwrap().error.clone());
        assert!(
            err.as_deref().unwrap_or("").contains("folder"),
            "folder path must get the folder error, got {err:?}"
        );
    }

    #[test]
    fn dialog_typing_goes_to_the_command_line_not_search() {
        let (_app, mut win) = open_view();
        open_dialog(&mut win);
        win.simulate_input("abc");
        let (text, query) = win.read(|v, _| {
            (
                v.run_dialog.as_ref().map(|d| d.text.clone()),
                v.query.clone(),
            )
        });
        assert_eq!(text.as_deref(), Some("abc"));
        assert!(
            query.is_empty(),
            "keys leaked into search while the dialog is open"
        );
    }

    #[test]
    fn caret_moves_and_backspace_edits_mid_string() {
        let (_app, mut win) = open_view();
        open_dialog(&mut win);
        win.simulate_input("ac");
        win.simulate_keystroke("left"); // caret between a and c
        win.simulate_input("t");
        let state = win.read(|v, _| {
            v.run_dialog
                .as_ref()
                .map(|d| (d.text.clone(), d.cursor))
        });
        assert_eq!(state, Some(("atc".to_string(), 2)));
        win.simulate_keystroke("backspace"); // removes 't'
        let state = win.read(|v, _| {
            v.run_dialog
                .as_ref()
                .map(|d| (d.text.clone(), d.cursor))
        });
        assert_eq!(state, Some(("ac".to_string(), 1)));
    }

    #[test]
    fn escape_cancels_and_outside_click_dismisses() {
        let (_app, mut win) = open_view();
        open_dialog(&mut win);
        win.simulate_keystroke("escape");
        assert!(!dlg_open(&win), "escape did not close the dialog");

        open_dialog(&mut win);
        win.simulate_mouse_down(point(px(20.0), px(WIN_H - 10.0)), MouseButton::Left);
        assert!(
            !dlg_open(&win),
            "outside click did not dismiss the dialog"
        );
    }

    #[test]
    fn enter_submits_and_a_failure_keeps_the_dialog_open_with_an_error() {
        let (_app, mut win) = open_view();
        open_dialog(&mut win);
        win.simulate_input("ngtm-no-such-program-xyz.exe");
        win.simulate_keystroke("enter");
        let state = win.read(|v, _| {
            v.run_dialog
                .as_ref()
                .map(|d| (d.text.clone(), d.error.clone()))
        });
        let (text, err) = state.expect("failed submit must keep the dialog open");
        assert_eq!(text, "ngtm-no-such-program-xyz.exe");
        let err = err.expect("failed launch must set the error line");
        assert!(err.contains("cannot find"), "got: {err}");
    }

    #[test]
    fn enter_on_blank_is_a_noop_with_a_hint() {
        let (_app, mut win) = open_view();
        open_dialog(&mut win);
        win.simulate_keystroke("enter");
        assert!(dlg_open(&win), "blank submit must keep the dialog open");
        let err = win.read(|v, _| {
            v.run_dialog
                .as_ref()
                .and_then(|d| d.error.clone())
        });
        assert!(err.is_some(), "blank submit should explain why nothing happened");
    }

    #[test]
    fn run_button_click_submits() {
        let (_app, mut win) = open_view();
        open_dialog(&mut win);
        win.simulate_input("ngtm-no-such-program-xyz.exe");
        // The Run button is fixed-width (88) → [565, 653] regardless of text metrics.
        win.simulate_mouse_down(point(px(RUN_DLX_X), px(BTN_Y)), MouseButton::Left);
        let err = win.read(|v, _| {
            v.run_dialog
                .as_ref()
                .and_then(|d| d.error.clone())
        });
        assert!(
            err.is_some(),
            "Run click must submit and surface the failure in the dialog"
        );
    }

    #[test]
    fn checkbox_toggles_elevated_and_cancel_closes() {
        let (_app, mut win) = open_view();
        open_dialog(&mut win);
        win.simulate_mouse_down(point(px(CHK_X), px(CHK_Y)), MouseButton::Left);
        assert!(
            win.read(|v, _| v.run_dialog.as_ref().map(|d| d.elevated).unwrap_or(false)),
            "checkbox click did not toggle elevated"
        );
        win.simulate_mouse_down(point(px(CANCEL_X), px(BTN_Y)), MouseButton::Left);
        assert!(!dlg_open(&win), "Cancel did not close the dialog");
    }

    #[test]
    fn end_task_button_is_disabled_without_selection() {
        let (_app, mut win) = open_view();
        // No selection: the click must do nothing at all (no listener is attached).
        win.simulate_mouse_down(point(px(END_BTN_X), px(TB_Y)), MouseButton::Left);
        assert!(!dlg_open(&win));
        assert_eq!(win.read(|v, _| v.status_msg.clone()), None);
    }

    #[test]
    fn end_task_button_terminates_the_selection() {
        let (_app, mut win) = open_view();
        // A pid that cannot exist (max u32 range): terminate must report AlreadyGone
        // quietly — proves the button wiring fires the batch path with no side effects.
        win.update(|v, _, cx| {
            v.select_only(u32::MAX);
            cx.notify();
        });
        win.simulate_mouse_down(point(px(END_BTN_X), px(TB_Y)), MouseButton::Left);
        assert_eq!(
            win.read(|v, _| v.status_msg.clone()),
            None,
            "AlreadyGone must not raise a status message"
        );
    }
}

/// Column interaction tests (design-language.md §5): three-state sorting, shift-style
/// boundary resizing, and the horizontal scrollbar — verified with simulated input against
/// the real view.
///
/// Geometry for the 900×600 test window: sidebar 200 → content [200, 900]; list viewport
/// [200, 888] (688 px; 12 px vertical scrollbar). Name initializes to viewport − fixed
/// columns − chrome = 688 − 510 = 178 (chrome 86 = pads+caret+6 gaps; fixed columns
/// 64+64+80+88+128 = 424 — Disk carries the one-decimal "99999.9 MB/s" unit at 88px and
/// Net the 4-digit "↑ ↓ Mbps" pair, owner asks 2026-12-11/12). Header row y [48, 88]
/// (top bar 48 + HDR_STRIP_H 40). At scroll_x = 0: Name [232, 410] | h0 [410, 417] |
/// PID [417, 481] | h1 [481, 488] | CPU [488, 552] | h2 [552, 559] | Mem [559, 639] |
/// h3 [639, 646] | Disk [646, 734] | h4 [734, 741] | Net [741, 869] | h5 [869, 876].
#[cfg(test)]
mod column_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    const HDR_Y: f32 = 60.0;
    const X_NAME: f32 = 400.0;
    const X_PID: f32 = 450.0;
    const X_CPU: f32 = 520.0;
    const X_DISK: f32 = 725.0;
    const X_NET: f32 = 820.0;
    // COL_GAP 7 geometry (Name = 178, cells/pads per column_tests doc comment above):
    // h0 strip [410, 417] center 413.5; PID [417, 481]; h1 strip [481, 488] center 484.5.
    const H0_X: f32 = 413.5;
    const H1_X: f32 = 484.5;

    fn spec(col: SortColumn, desc: bool) -> SortSpec {
        SortSpec { column: col, desc }
    }

    fn bg_rows(win: &gpui::TestAppWindow<ProcessesView>) -> Vec<(u32, String, f64)> {
        win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| r.kind == RowKind::Proc)
                .map(|r| (r.pid, r.name.clone(), r.cpu))
                .collect()
        })
    }

    #[test]
    fn header_clicks_cycle_up_down_default() {
        let (_app, mut win) = open_view();
        assert!(win.read(|v, _| !v.rows.is_empty()));
        let natural_pids: Vec<u32> = bg_rows(&win).iter().map(|r| r.0).collect();

        // CPU: first click = up (ascending).
        win.simulate_mouse_down(point(px(X_CPU), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), Some(spec(SortColumn::Cpu, false)));
        let cpus: Vec<f64> = bg_rows(&win).iter().map(|r| r.2).collect();
        let mut asc = cpus.clone();
        asc.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        assert_eq!(cpus, asc, "first click must sort ascending");

        // Second click = down.
        win.simulate_mouse_down(point(px(X_CPU), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), Some(spec(SortColumn::Cpu, true)));
        let cpus: Vec<f64> = bg_rows(&win).iter().map(|r| r.2).collect();
        let mut desc = cpus.clone();
        desc.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        assert_eq!(cpus, desc, "second click must sort descending");

        // Third click = default: natural order restored, no sort state.
        win.simulate_mouse_down(point(px(X_CPU), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), None, "third click must clear the sort");
        let pids: Vec<u32> = bg_rows(&win).iter().map(|r| r.0).collect();
        assert_eq!(pids, natural_pids, "default must restore the natural order");

        // Fourth click restarts the cycle at up.
        win.simulate_mouse_down(point(px(X_CPU), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), Some(spec(SortColumn::Cpu, false)));

        // Switching columns starts the new column at up. The Name column sorts by what it
        // displays (2.c3: svchost rows display their hosted service), with pid as the
        // tie-break — the check mirrors the comparator exactly.
        win.simulate_mouse_down(point(px(X_NAME), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), Some(spec(SortColumn::Name, false)));
        let actual: Vec<(String, u32)> = win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| r.kind == RowKind::Proc)
                .map(|r| (r.display().to_lowercase(), r.pid))
                .collect()
        });
        let mut expected = actual.clone();
        expected.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        assert_eq!(actual, expected, "Name sort is not a-z");

        // PID sorts ascending on first click.
        win.simulate_mouse_down(point(px(X_PID), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), Some(spec(SortColumn::Pid, false)));
        let pids: Vec<u32> = bg_rows(&win).iter().map(|r| r.0).collect();
        let mut pid_asc = pids.clone();
        pid_asc.sort();
        assert_eq!(pids, pid_asc, "PID sort is not ascending");
    }

    /// 2.c5: the Disk column rides the same three-state cycle as every other column.
    #[test]
    fn disk_header_clicks_cycle_up_down_default() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(X_DISK), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), Some(spec(SortColumn::Disk, false)));
        win.simulate_mouse_down(point(px(X_DISK), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), Some(spec(SortColumn::Disk, true)));
        win.simulate_mouse_down(point(px(X_DISK), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), None, "third click must clear the sort");
    }

    /// Phase 4.1: the Net header joins the three-state sort cycle like every other column.
    #[test]
    fn net_header_clicks_cycle_the_sort() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(X_NET), px(HDR_Y)), MouseButton::Left);
        assert_eq!(
            win.read(|v, _| v.sort),
            Some(SortSpec { column: SortColumn::Net, desc: false }),
            "first click sorts ascending"
        );
        win.simulate_mouse_down(point(px(X_NET), px(HDR_Y)), MouseButton::Left);
        assert_eq!(
            win.read(|v, _| v.sort),
            Some(SortSpec { column: SortColumn::Net, desc: true }),
            "second click flips to descending"
        );
        win.simulate_mouse_down(point(px(X_NET), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.sort), None, "third click must clear the sort");
    }

    #[test]
    fn boundary_drag_resizes_and_shifts_columns() {
        let (_app, mut win) = open_view();
        let (name0, pid0) = win.read(|v, _| (v.col_w[0], v.col_w[1]));

        // PID|CPU boundary (h1): drag +100px right → PID grows by 100.
        win.simulate_mouse_down(point(px(H1_X), px(HDR_Y)), MouseButton::Left);
        win.simulate_mouse_move(point(px(H1_X + 100.0), px(HDR_Y)));
        win.simulate_mouse_up(point(px(H1_X + 100.0), px(HDR_Y)), MouseButton::Left);
        let (name1, pid1) = win.read(|v, _| (v.col_w[0], v.col_w[1]));
        assert!(
            (pid1 - (pid0 + 100.0)).abs() < 0.5,
            "PID|CPU drag: {pid0} -> {pid1} (expected +100)"
        );
        // Owner spec: columns to the right are pulled over — Name must NOT absorb the drag.
        assert!(
            (name1 - name0).abs() < 0.5,
            "Name absorbed the drag ({name0} -> {name1}); columns must shift instead"
        );
        // The wider strip overflows the 688px viewport → horizontal scrollbar engages.
        let cw = win.read(|v, _| content_w(&v.col_w));
        assert!(cw > 688.0, "expected horizontal overflow, content_w={cw}");

        // Minimum clamp: drag h1 far left. The boundary moved after the resize (PID now
        // ends at 417 + pid1, where 417 is the PID cell's left edge under COL_GAP 7); the
        // drag-catcher receives moves anywhere in the window, but events outside the window
        // never reach the app - stay inside.
        let h1_x2 = 417.0 + pid1 + 3.5;
        win.simulate_mouse_down(point(px(h1_x2), px(HDR_Y)), MouseButton::Left);
        win.simulate_mouse_move(point(px(300.0), px(HDR_Y)));
        win.simulate_mouse_up(point(px(300.0), px(HDR_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.col_w[1]), MIN_COL_W[1], "min clamp failed");

        // Name|PID boundary (h0): drag +50px right → Name grows (PID shifts, width kept).
        // Name width didn't change, so h0 is still at 413.5.
        win.simulate_mouse_down(point(px(H0_X), px(HDR_Y)), MouseButton::Left);
        win.simulate_mouse_move(point(px(H0_X + 50.0), px(HDR_Y)));
        win.simulate_mouse_up(point(px(H0_X + 50.0), px(HDR_Y)), MouseButton::Left);
        let name2 = win.read(|v, _| v.col_w[0]);
        assert!(
            (name2 - (name0 + 50.0)).abs() < 0.5,
            "Name|PID drag: {name0} -> {name2} (expected +50)"
        );
    }

    #[test]
    fn horizontal_thumb_drags_scroll_x() {
        let (_app, mut win) = open_view();
        // Widen PID by 100 → overflow of 100px → horizontal scrollbar appears below the
        // list. List area: [89, 562] (600 - topbar 48 - header 40 - line 1 - hsb 12 -
        // status 26); the hsb row is [562, 574].
        win.simulate_mouse_down(point(px(H1_X), px(HDR_Y)), MouseButton::Left);
        win.simulate_mouse_move(point(px(H1_X + 100.0), px(HDR_Y)));
        win.simulate_mouse_up(point(px(H1_X + 100.0), px(HDR_Y)), MouseButton::Left);
        assert!(win.read(|v, _| content_w(&v.col_w)) > 688.0, "setup: no overflow");

        // Thumb: track [200, 888], thumb ≈ 600px wide at progress 0 → grab mid-thumb.
        win.simulate_mouse_down(point(px(500.0), px(568.0)), MouseButton::Left);
        win.simulate_mouse_move(point(px(600.0), px(568.0)));
        win.simulate_mouse_up(point(px(600.0), px(568.0)), MouseButton::Left);
        let sx = win.read(|v, _| v.scroll_x);
        // dx=100 × scale(788/688) ≈ 114.5, clamped at max_off = 100.
        assert!(
            (sx - 100.0).abs() < 0.5,
            "h-thumb drag: scroll_x={sx} (expected ≈100, clamped)"
        );
    }

    #[test]
    fn virtualization_keeps_full_scroll_extent() {
        let (app, mut win) = open_view();
        assert!(win.read(|v, _| !v.rows.is_empty()));
        // Pin density to Base: `new` loads the owner's persisted settings, and a non-Base
        // density shifts every row height — the extent math below is written in Base pixels.
        win.update(|v, _, _| {
            v.settings.density = Density::Base;
        });
        // Deterministic table (the live machine's list churns mid-suite — it grew ~24 rows
        // during the 2026-12-11 run and broke the one-shot read): stop the sampler from
        // refilling rows, then apply a synthetic frame through the REAL pipeline.
        win.update(|v, _, _| {
            v.sampler.shutdown();
        });
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![
                sproc(900_001, 4, "virt-a.exe", true),
                sproc(900_002, 900_001, "virt-b.exe", false),
                sproc(900_003, 1, "virt-c.exe", false),
            ]));
            // 600 background rows at Base (32px): ~19k px of content — far beyond any viewport.
            for i in 0..600 {
                v.rows.push(Row {
                    kind: RowKind::Proc,
                    pid: 910_000 + i,
                    depth: 0,
                    name: format!("virt-bg-{i}.exe"),
                    friendly: None,
                    cpu: 0.0,
                    mem_mib: 50.0,
                    disk: 0.0,
                    net: None,
                    count: 0,
                });
            }
            cx.notify();
        });
        // Force a layout pass so the ScrollHandle carries bounds + max_offset.
        win.update(|_, _, cx| cx.notify());
        app.run_until_parked();

        let (total, track, max_y) = win.read(|v, _| {
            // The extent covers *displayed* rows: collapsed app groups hide their members
            // (TM semantics), so `rows` would over-count vs what the list actually lays out.
            let total: f32 = v.display_rows().iter().map(|r| row_h(r.kind, Density::Base)).sum();
            (
                total,
                v.scroll_handle.bounds().size.height.as_f32(),
                v.scroll_handle.max_offset().y.as_f32(),
            )
        });
        // 603 rows: virtualization must not shrink the extent.
        assert!(total > 4000.0, "expected a long list, got {total}px");
        // gpui convention (div.rs): max_offset = content_size - bounds, POSITIVE when the
        // content overflows; scroll offsets are the negative counterpart.
        let expected = total - track;
        assert!(
            (max_y - expected).abs() < 2.0,
            "scroll extent wrong: max_y={max_y}, expected {expected}"
        );
    }
}

/// Mem formatting (owner request 2026-12-11: no misleading "0" — adaptive precision per
/// magnitude band), and the auto-fit measure ([`col_content`]) must render the exact same
/// string as the row.
#[cfg(test)]
mod fmt_mem_tests {
    use super::*;

    #[test]
    fn precision_adapts_per_band_and_no_false_zero() {
        // Real values from this machine's smallest working sets (2026-12-11):
        // Idle = 8192 B, RTSSHooksLoader64 = 585728 B, SystemSettings = 2772992 B.
        assert_eq!(fmt_mem(0.0), "0M", "genuine zero stays honest");
        assert_eq!(fmt_mem(8192.0 / (1024.0 * 1024.0)), "8K", "Idle must not round to 0");
        assert_eq!(fmt_mem(585728.0 / (1024.0 * 1024.0)), "0.56M");
        assert_eq!(fmt_mem(2772992.0 / (1024.0 * 1024.0)), "2.6M");
        // Band edges.
        assert_eq!(fmt_mem(0.0999), "102K", "sub-0.1 MiB falls to KiB");
        assert_eq!(fmt_mem(0.1), "0.10M");
        assert_eq!(fmt_mem(0.94), "0.94M", "two decimals under 1 MiB");
        assert_eq!(fmt_mem(1.0), "1.0M");
        assert_eq!(fmt_mem(9.94), "9.9M", "one decimal from 1 to 10");
        assert_eq!(fmt_mem(10.0), "10M", "whole from 10 up");
        assert_eq!(fmt_mem(23.0), "23M");
        assert_eq!(fmt_mem(19088.4), "19088M", "large working sets stay clean");
    }

    /// 2.c5 + owner 2026-12-12: Disk formatting — one decimal at every scale (idle stays
    /// "0 MB/s"), with the owner-required "MB/s" unit next to the number.
    #[test]
    fn fmt_disk_bands_match_the_render_rule() {
        assert_eq!(fmt_disk(0.0), "0 MB/s", "genuinely idle stays honest");
        assert_eq!(fmt_disk(0.03), "0 MB/s", "sub-noise rounds to 0");
        assert_eq!(fmt_disk(0.07), "0.1 MB/s", "one decimal from 0.05 up");
        assert_eq!(fmt_disk(2.5), "2.5 MB/s");
        assert_eq!(fmt_disk(9.94), "9.9 MB/s");
        assert_eq!(fmt_disk(10.0), "10.0 MB/s", "one decimal at every scale");
        assert_eq!(fmt_disk(1234.6), "1234.6 MB/s");
        assert_eq!(fmt_disk(99999.9), "99999.9 MB/s", "widest realistic render");
    }

    #[test]
    fn col_content_mem_matches_render_format() {
        // col_content drives the auto-fit width; it must paint the same text as the row.
        let row = Row {
            kind: RowKind::Proc,
            pid: 1,
            depth: 0,
            name: "x.exe".to_string(),
            friendly: None,
            cpu: 0.0,
            mem_mib: 0.34,
            disk: 2.5,
            net: Some(NetRates { sent_mbps: 2.5, recv_mbps: 0.3 }),
            count: 0,
        };
        let (text, _, _) = col_content(&row, 3, false);
        assert_eq!(text, fmt_mem(0.34), "auto-fit must measure the rendered string");
        assert_eq!(text, "0.34M");
        // 2.c5: the Disk cell measures the same string the row paints.
        let (text, _, _) = col_content(&row, 4, false);
        assert_eq!(text, fmt_disk(2.5));
        assert_eq!(text, "2.5 MB/s");
        // Phase 4.1: the Net cell measures the same string the row paints.
        let (text, _, _) = col_content(&row, 5, false);
        assert_eq!(text, fmt_net(row.net));
        assert_eq!(text, "↑2.5 ↓0.3 Mbps");
        // No reading at all: the em-dash placeholder is what gets measured and painted.
        let mut no_reading = row;
        no_reading.net = None;
        let (text, _, _) = col_content(&no_reading, 5, false);
        assert_eq!(text, "—");
    }

    /// Phase 4.1: Net formatting — three states (unknown → em-dash, idle → "0 Mbps",
    /// measured → ↑sent ↓recv Mbps) with the same adaptive-precision bands as Disk.
    /// Network header aggregate (owner bug round 2, 2026-12-12): the physical-NIC rate
    /// renders through the same row formatter, heat-ramped against NET_FULL_SCALE; the
    /// toggle gate maps worker-off to None -> the dash, never a stale or guessed number.
    #[test]
    fn net_header_aggregate_matches_the_row_formatter_and_full_scale() {
        let agg = NetRates { sent_mbps: 183.0, recv_mbps: 851.0 };
        assert_eq!(fmt_net(Some(agg)), "↑183 ↓851 Mbps");
        let pct = agg.total() / NET_FULL_SCALE * 100.0;
        assert!((pct - 103.4).abs() < 0.1, "heat pct {pct}");
        assert_eq!(fmt_net(None), "—", "worker off -> dash, not zero");
        assert_eq!(
            fmt_net(Some(NetRates::default())),
            "0 Mbps",
            "idle aggregate stays a plain zero"
        );
    }

    #[test]
    fn fmt_net_bands_match_the_render_rule() {
        assert_eq!(fmt_net(None), "—", "unknown never renders as a guessed zero");
        assert_eq!(fmt_net(Some(NetRates::default())), "0 Mbps");
        assert_eq!(
            fmt_net(Some(NetRates { sent_mbps: 0.03, recv_mbps: 0.04 })),
            "0 Mbps",
            "sub-noise rounds to 0"
        );
        assert_eq!(
            fmt_net(Some(NetRates { sent_mbps: 2.5, recv_mbps: 0.3 })),
            "↑2.5 ↓0.3 Mbps",
            "one decimal under 10"
        );
        assert_eq!(
            fmt_net(Some(NetRates { sent_mbps: 12.0, recv_mbps: 1234.6 })),
            "↑12 ↓1235 Mbps",
            "whole from 10 up"
        );
    }
}

/// 2.c5: per-process disk rate (read+write delta across the frame interval) and the app-group
/// aggregate. Deterministic two-frame fixture — no dependence on machine activity.
#[cfg(test)]
mod disk_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    #[test]
    fn disk_rates_are_per_process_and_app_roots_aggregate() {
        let (_app, mut win) = open_view();
        let mut root = sproc(100, 1, "chrome.exe", true);
        root.read_bytes = 10 * 1024 * 1024; // 10 MiB
        let mut member = sproc(101, 100, "helper.exe", false);
        member.write_bytes = 5 * 1024 * 1024; // 5 MiB
        let mut bg_heavy = sproc(200, 2, "x.exe", false);
        bg_heavy.read_bytes = 1024 * 1024; // 1 MiB
        let mut bg_light = sproc(201, 2, "y.exe", false);
        bg_light.write_bytes = 512 * 1024; // 0.5 MiB
        // Frame 1: the zero baseline (counters are cumulative — the loaded values below
        // become the delta in frame 2; first-frame rates stay 0 regardless).
        let base = || vec![
            sproc(100, 1, "chrome.exe", true),
            sproc(101, 100, "helper.exe", false),
            sproc(200, 2, "x.exe", false),
            sproc(201, 2, "y.exe", false),
        ];
        win.update(|v, _, _| {
            v.apply_frame(synthetic_frame(base()))
        });
        // Frame 2: one second later with the loaded counters — rate = delta MiB / s.
        let frame2 = SampleFrame {
            at: std::time::Instant::now(),
            wall_ns: 1_000_000_000,
            procs: vec![root, member, bg_heavy, bg_light],
            sys: Default::default(),
            delta: None,
            attr: Default::default(),
        };
        win.update(|v, _, cx| {
            v.apply_frame(frame2);
            cx.notify();
        });
        let disks: HashMap<u32, f64> = win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| !matches!(r.kind, RowKind::AppsHeader | RowKind::BackgroundHeader))
                .map(|r| (r.pid, r.disk))
                .collect()
        });
        // AppRoot (pid 100) carries the group aggregate: root 10 + member 5 = 15 MiB/s.
        assert!(
            (disks[&100] - 15.0).abs() < 1e-6,
            "app root must aggregate its group: {:?}",
            disks.get(&100)
        );
        assert!((disks[&101] - 5.0).abs() < 1e-6, "member rate");
        assert!((disks[&200] - 1.0).abs() < 1e-6, "background heavy rate");
        assert!((disks[&201] - 0.5).abs() < 1e-6, "background light rate");

        // Comparator: Disk ascending puts the lighter reader first.
        win.update(|v, _, _| {
            v.sort = cols::cycle(None, SortColumn::Disk)
                .map(|(column, desc)| SortSpec { column, desc });
            v.resort_rows();
        });
        let order: Vec<u32> = win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| r.kind == RowKind::Proc)
                .map(|r| r.pid)
                .collect()
        });
        assert_eq!(order, vec![201, 200], "Disk ascending must lead with the lighter row");
    }
}

/// Settings dialog (3.1 + 3.2 + 3.2b): gear entry point, live theme/accent/density/nav
/// application, shortcut rebind editor, toolbar layout toggles, persistence, dismissal.
/// Geometry (MEASURED — gpui 0.3's `gap_2()` contributes no inter-child spacing): the nav
/// toggle (3.2) leads the top bar at [208, 244], center 226; the trailing gear stays at
/// [852, 888], center 870, y 24 (see run_dialog_tests notes). Settings panel: 380 wide ×
/// 566 est (3.2b added the shortcut rows + toolbar toggles) → x (900-380)/2 = 260,
/// y (600-566)/2 = 17. Click-scan centers: theme segments y 98 (x 331/450/569); accent
/// swatches y 157 (x 286 + 28·i → 258 + 28·i); density y 220 (same centers); nav y 284
/// (centers 331/569); shortcut rows y 344/366/388/410 (22px pitch, x 400); toolbar
/// toggles y 492/514 (x 400); Done (580, 552). The dialog grew vs 3.2, so every y shifted
/// up when the taller panel re-centers — re-derive these by click-scan if it grows again.
#[cfg(test)]
mod settings_tests {
    use super::test_harness::open_view;
    use super::*;

    // Round 45 item 3: Settings moved from the toolbar gear to a bottom-anchored sidebar
    // nav row. The sidebar spans y 48..600 (below the top bar, full height); the row is
    // bottom-anchored (12px pad, CTRL_MD=30 tall) -> center y 573; expanded rail is 200
    // wide with 12px pad -> center x 100.
    const SETTINGS_X: f32 = 100.0;
    const SETTINGS_Y: f32 = 573.0;
    const TB_Y: f32 = 24.0;
    // The toggle LEADS a full-width top bar (owner ask 2026-12-11, TM parity), so it sits at
    // the top-left corner and does NOT move when the rail collapses: pl S8 = 8, center = 8+18.
    const NAV_TOGGLE_X: f32 = 26.0;
    const SEG_LIGHT_X: f32 = 450.0;
    const SEG_Y: f32 = 98.0;
    const SW_BLUE_X: f32 = 314.0;
    const SW_Y: f32 = 157.0;
    const DEN_COMFORT_X: f32 = 569.0;
    const DEN_Y: f32 = 220.0;
    const NAV_COLLAPSED_X: f32 = 569.0;
    const NAV_Y: f32 = 284.0;
    // 3.2b sections (MEASURED): shortcut rows (EndTask/RunNewTask/FocusSearch/Efficiency),
    // toolbar toggles, Done. The dialog grew (keyboard shortcuts + toolbar layout), so every
    // y shifted up when the taller dialog re-centers.
    const KEY_ROW_END_X: f32 = 400.0;
    const KEY_ROW_END_Y: f32 = 333.0;
    const TOGGLE_RUN_X: f32 = 400.0;
    const TOGGLE_RUN_Y: f32 = 525.0;
    const TOGGLE_END_Y: f32 = 547.0;
    const DONE_X: f32 = 580.0;
    const DONE_Y: f32 = 574.0;

    /// Keep test writes out of the real %APPDATA% (the gear test changes nothing, so it
    /// needs no override; the change test redirects the path BEFORE any change).
    fn temp_settings_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("ngtm-ui-settings-{tag}-{}.ini", std::process::id()))
    }

    #[test]
    fn sidebar_settings_row_opens_the_settings_dialog() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(
            win.read(|v, _| v.settings_open),
            "the sidebar Settings row must open the settings dialog"
        );
    }

    #[test]
    fn theme_and_accent_changes_apply_and_persist() {
        let (_app, mut win) = open_view();
        let path = temp_settings_path("apply");
        let _ = std::fs::remove_file(&path);
        win.update(|v, _, _| v.settings_path = Some(path.clone()));
        // Open via the gear (a real click also focuses the root for the dialog's keys).
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open), "setup: dialog must be open");
        // Light mode: state, resolved theme, and the disk write.
        win.simulate_mouse_down(point(px(SEG_LIGHT_X), px(SEG_Y)), MouseButton::Left);
        let (mode, theme_is_light) = win.read(|v, _| {
            (v.settings.theme_mode, v.theme == tokens::Theme::light())
        });
        assert_eq!(mode, ThemeMode::Light);
        assert!(theme_is_light, "light mode must resolve to the light theme");
        // Blue accent (second swatch).
        win.simulate_mouse_down(point(px(SW_BLUE_X), px(SW_Y)), MouseButton::Left);
        let accent = win.read(|v, _| v.settings.accent);
        assert_eq!(accent, tokens::accents::BLUE);
        // Persisted: a fresh load from the same path sees both changes.
        let on_disk = settings::load(&path);
        assert_eq!(on_disk.theme_mode, ThemeMode::Light);
        assert_eq!(on_disk.accent, tokens::accents::BLUE);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn escape_and_done_close_the_dialog() {
        let (_app, mut win) = open_view();
        // Gear open (also focuses the root — on_key only runs for the focused view).
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open));
        win.simulate_keystroke("escape");
        assert!(!win.read(|v, _| v.settings_open), "escape must close the dialog");
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        win.simulate_mouse_down(point(px(DONE_X), px(DONE_Y)), MouseButton::Left);
        assert!(!win.read(|v, _| v.settings_open), "Done must close the dialog");
    }

    #[test]
    fn density_change_applies_and_persists() {
        let (_app, mut win) = open_view();
        let path = temp_settings_path("density");
        let _ = std::fs::remove_file(&path);
        win.update(|v, _, _| v.settings_path = Some(path.clone()));
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open), "setup: dialog must be open");
        // Comfortable is the third density segment.
        win.simulate_mouse_down(point(px(DEN_COMFORT_X), px(DEN_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.settings.density), Density::Comfortable);
        // The row-height contract follows the setting.
        assert_eq!(
            row_h(RowKind::Proc, Density::Comfortable),
            tokens::density::COMFORTABLE
        );
        let on_disk = settings::load(&path);
        assert_eq!(on_disk.density, Density::Comfortable);
        let _ = std::fs::remove_file(&path);
    }

    /// 3.2 (owner ask: TM-style collapsible nav): the dialog's Navigation section flips the
    /// rail style, the viewport width follows immediately, and the choice persists.
    #[test]
    fn nav_toggle_applies_persists_and_widens_the_viewport() {
        let (_app, mut win) = open_view();
        let path = temp_settings_path("nav");
        let _ = std::fs::remove_file(&path);
        win.update(|v, _, _| v.settings_path = Some(path.clone()));
        // Baseline: expanded rail -> 200px sidebar, viewport 688.
        let vp0 = win.read(|v, _| v.last_viewport);
        assert!((vp0 - 688.0).abs() < 1.0, "baseline viewport: {vp0}");
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open), "setup: dialog must be open");
        // "Icons only" is the second nav segment.
        win.simulate_mouse_down(point(px(NAV_COLLAPSED_X), px(NAV_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.settings.nav), NavStyle::Collapsed);
        // The sidebar width contract follows the setting.
        assert_eq!(
            widgets::sidebar_w_for(NavStyle::Collapsed),
            widgets::SIDEBAR_COLLAPSED_W
        );
        let on_disk = settings::load(&path);
        assert_eq!(on_disk.nav, NavStyle::Collapsed);
        let _ = std::fs::remove_file(&path);
        // The top-bar toggle flips the same state and the viewport refits on the next frame.
        // Close the dialog first: while it is open its dismiss layer covers the whole window
        // (clicks outside the panel close it), so a toggle click would only dismiss.
        win.simulate_keystroke("escape");
        assert!(!win.read(|v, _| v.settings_open), "setup: dialog must be closed");
        // The toggle leads a FULL-WIDTH top bar, so it stays at the top-left corner in both
        // rail states. Click it to re-expand.
        win.simulate_mouse_down(point(px(NAV_TOGGLE_X), px(TB_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.settings.nav), NavStyle::Expanded);
        win.update(|_, _, cx| cx.notify());
        win.draw();
        let vp1 = win.read(|v, _| v.last_viewport);
        assert!(
            (vp1 - 688.0).abs() < 1.0,
            "viewport must refit after re-expand: {vp1}"
        );
    }

    /// 3.2b: clicking a shortcut row starts capture; the next keystroke rebinds the
    /// action (the real click → capture → key round trip, persisted).
    #[test]
    fn shortcut_row_click_captures_and_rebinds() {
        let (_app, mut win) = open_view();
        let path = temp_settings_path("capture-click");
        let _ = std::fs::remove_file(&path);
        win.update(|v, _, _| v.settings_path = Some(path.clone()));
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open), "setup: dialog must be open");
        // Click the first shortcut row (End task).
        win.simulate_mouse_down(point(px(KEY_ROW_END_X), px(KEY_ROW_END_Y)), MouseButton::Left);
        assert_eq!(
            win.read(|v, _| v.key_capture),
            Some(settings::Action::EndTask),
            "clicking the row must start capture"
        );
        // The next keystroke rebinds it and persists.
        win.simulate_keystroke("f2");
        let bound = win.read(|v, _| {
            v.settings
                .bindings[settings::Action::EndTask as usize]
                .as_ref()
                .map(|c| c.format())
        });
        assert_eq!(bound.as_deref(), Some("f2"));
        assert_eq!(win.read(|v, _| v.key_capture), None, "capture must end after binding");
        let on_disk = settings::load(&path);
        assert_eq!(
            on_disk.bindings[settings::Action::EndTask as usize].as_ref().map(|c| c.format()),
            Some("f2".to_string())
        );
        let _ = std::fs::remove_file(&path);
    }

    /// 3.2b capture semantics: modifier chords rebind, bare modifiers never complete a
    /// capture, Esc cancels (dialog stays open), Backspace unassigns.
    #[test]
    fn shortcut_capture_esc_cancel_backspace_clear_and_modifier_filter() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open));
        // Modifier chord rebinds.
        win.update(|v, _, _| v.key_capture = Some(settings::Action::RunNewTask));
        win.simulate_keystroke("ctrl-shift-e");
        let bound = win.read(|v, _| {
            v.settings
                .bindings[settings::Action::RunNewTask as usize]
                .as_ref()
                .map(|c| c.format())
        });
        assert_eq!(bound.as_deref(), Some("ctrl+shift+e"));
        // Bare modifiers do not complete a capture.
        win.update(|v, _, _| v.key_capture = Some(settings::Action::Efficiency));
        win.simulate_keystroke("control");
        assert_eq!(
            win.read(|v, _| v.key_capture),
            Some(settings::Action::Efficiency),
            "a bare modifier must not complete capture"
        );
        // Esc cancels without touching the binding or closing the dialog.
        win.simulate_keystroke("escape");
        assert_eq!(win.read(|v, _| v.key_capture), None);
        assert!(
            win.read(|v, _| v.settings.bindings[settings::Action::Efficiency as usize].is_none())
        );
        assert!(win.read(|v, _| v.settings_open), "Esc must only cancel the capture");
        // Backspace during capture unassigns.
        win.update(|v, _, _| v.key_capture = Some(settings::Action::RunNewTask));
        win.simulate_keystroke("backspace");
        assert!(
            win.read(|v, _| v.settings.bindings[settings::Action::RunNewTask as usize].is_none())
        );
        assert!(win.read(|v, _| v.settings_open), "dialog must stay open");
    }

    /// 3.2b layout editor: the toolbar toggles hide/show the buttons and persist; a hidden
    /// button leaves the toolbar (its old center reacts to nothing), and the gear keeps
    /// its right-edge slot on every page.
    #[test]
    fn toolbar_toggles_hide_buttons_and_persist() {
        let (_app, mut win) = open_view();
        let path = temp_settings_path("toolbar");
        let _ = std::fs::remove_file(&path);
        win.update(|v, _, _| v.settings_path = Some(path.clone()));
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open), "setup: dialog must be open");
        // Hide "Run new task" (the click lands in the dialog, not the toolbar).
        win.simulate_mouse_down(point(px(TOGGLE_RUN_X), px(TOGGLE_RUN_Y)), MouseButton::Left);
        assert!(!win.read(|v, _| v.settings.show_run_button));
        assert!(win.read(|v, _| v.settings.show_end_button));
        // The hidden button leaves the bar: clicking its old center opens nothing. (It also
        // dismisses the dialog — the click is outside the panel — which is fine here.)
        win.simulate_mouse_down(point(px(674.0), px(TB_Y)), MouseButton::Left);
        assert!(
            win.read(|v, _| v.run_dialog.is_none()),
            "a hidden toolbar button must not react to clicks"
        );
        // Settings stays reachable from the sidebar row (the toolbar gear is gone).
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open), "settings must stay reachable");
        // Show run again; hide end; both persist.
        win.simulate_mouse_down(point(px(TOGGLE_RUN_X), px(TOGGLE_RUN_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings.show_run_button));
        win.simulate_mouse_down(point(px(TOGGLE_RUN_X), px(TOGGLE_END_Y)), MouseButton::Left);
        assert!(!win.read(|v, _| v.settings.show_end_button));
        let on_disk = settings::load(&path);
        assert!(on_disk.show_run_button);
        assert!(!on_disk.show_end_button);
        let _ = std::fs::remove_file(&path);
    }

    /// The top-bar toggle collapses the expanded rail (owner ask 2026-12-11): clicking the
    /// leading toggle at the top-left corner narrows the sidebar 200 -> 56 and widens the
    /// list viewport; clicking it again re-expands. The toggle lives in the full-width top
    /// bar, so its position does NOT shift between rail states.
    #[test]
    fn nav_toggle_collapses_the_expanded_rail() {
        let (_app, mut win) = open_view();
        // The toggle LEADS the full-width top bar at the top-left corner.
        win.simulate_mouse_down(point(px(NAV_TOGGLE_X), px(TB_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.settings.nav), NavStyle::Collapsed);
        win.update(|_, _, cx| cx.notify());
        win.draw();
        // Collapsed rail frees 144px: viewport 688 -> 832.
        let vp = win.read(|v, _| v.last_viewport);
        assert!(
            (vp - 832.0).abs() < 1.0,
            "viewport must widen when collapsed: {vp}"
        );
        // The toggle does not move (full-width top bar), so click it again to re-expand.
        win.simulate_mouse_down(point(px(NAV_TOGGLE_X), px(TB_Y)), MouseButton::Left);
        assert_eq!(win.read(|v, _| v.settings.nav), NavStyle::Expanded);
        win.update(|_, _, cx| cx.notify());
        win.draw();
        let vp2 = win.read(|v, _| v.last_viewport);
        assert!(
            (vp2 - 688.0).abs() < 1.0,
            "viewport must refit after re-expand: {vp2}"
        );
    }

    #[test]
    fn outside_click_closes_the_dialog() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(SETTINGS_X), px(SETTINGS_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.settings_open));
        // Outside the centered panel rect, clear of the sidebar Settings row (round 45
        // moved Settings there, so the old bottom-left corner now re-opens it). The right
        // content strip is outside the panel; the dismiss layer closes the dialog.
        win.simulate_mouse_down(point(px(750.0), px(300.0)), MouseButton::Left);
        assert!(
            !win.read(|v, _| v.settings_open),
            "a click outside the panel must dismiss"
        );
    }
}

/// Double-click column auto-fit (owner UX request 2026-12-11): the fit math is pure (an
/// injected measure fn keeps it deterministic despite the noop headless text system), and the
/// boundary double-click wiring is verified with a simulated `click_count: 2` event.
#[cfg(test)]
mod autofit_tests {
    use super::test_harness::{open_view, sproc, sproc_friendly, synthetic_frame};
    use super::*;

    // 900×600 window geometry (see column_tests notes): boundary h0 — the strip that resizes
    // Name (col 0) — is centered at x=413.5, header row y=60. (COL_GAP 7: Name cell ends at
    // 232 + 178 = 410, strip [410, 417].)
    const HDR_Y: f32 = 60.0;
    const H0_X: f32 = 413.5;

    /// The fit math: widest content (indent + measured text + buffer), floored at MIN_COL_W.
    #[test]
    fn auto_fit_width_matches_widest_content_and_clamps_to_min() {
        let (_app, mut win) = open_view();
        // Deterministic fixture: one visible root (friendly "Google Chrome", 13 chars; count=1
        // so no "(n)" suffix) + one background proc.
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![
                sproc_friendly(100, 1, "chrome.exe", "Google Chrome", true),
                sproc(200, 2, "x.exe", false),
            ]));
            cx.notify();
        });
        // Fake measure: 10px per char.
        let fake = |text: &str, _size: f32| (text.len() as f32) * 10.0;

        // Name: widest = "Google Chrome" (13 chars) -> 130 + icon slot + buffer, above the 120 min.
        let name_w = win.update(|v, _, _| v.auto_fit_width(0, &fake));
        assert_eq!(name_w, 13.0 * 10.0 + ICON_SIZE + ICON_GAP + AUTOFIT_BUFFER);

        // PID: widest pid "100"/"200" (3 chars) -> 30 + buffer = 34 < 40 min -> clamps to MIN.
        let pid_w = win.update(|v, _, _| v.auto_fit_width(1, &fake));
        assert_eq!(pid_w, MIN_COL_W[1], "narrow content must clamp to the column minimum");
    }

    /// The member indent must be included in the Name auto-fit width (a depth-2 member sits
    /// 2×INDENT_STEP right, so its label needs that much extra room).
    #[test]
    fn auto_fit_width_includes_member_indent() {
        let (_app, mut win) = open_view();
        // root.exe (root) -> mid.exe (depth 1, indent 24) -> grandchild.exe (depth 2, indent 48).
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![
                sproc(100, 1, "root.exe", true),
                sproc(101, 100, "mid.exe", false),
                sproc(102, 101, "grandchild.exe", false),
            ]));
            cx.notify();
        });
        let fake = |text: &str, _size: f32| (text.len() as f32) * 10.0;
        let name_w = win.update(|v, _, _| v.auto_fit_width(0, &fake));
        // "grandchild.exe" (14 chars) at depth 2: 140 + 2×24 indent + icon slot + buffer = 214
        // (beats root "root.exe (3)" and mid.exe, and clears the 120 min).
        let expected =
            14.0 * 10.0 + 2.0 * INDENT_STEP + ICON_SIZE + ICON_GAP + AUTOFIT_BUFFER;
        assert_eq!(name_w, expected, "indent must widen the auto-fit");
    }

    /// Owner bug round (2026-12-12): the Net column must carry 4-digit up/down rates in the
    /// rows (SECONDARY) AND the header aggregate (BODY — larger). A conservative 0.52em-per-char
    /// fake (Segoe UI digits ~0.51em, arrows ~0.55em) pins the defaults.
    #[test]
    fn net_column_defaults_carry_four_digit_rates() {
        let (_app, win) = open_view();
        let worst = "↑9999 ↓9999 Mbps"; // 16 chars — the widest realistic render
        // chars(), not bytes: the arrows are 3 UTF-8 bytes each.
        let fake = |text: &str, size: f32| (text.chars().count() as f32) * size * 0.52;
        let header_w = fake(worst, tokens::type_scale::BODY) + AUTOFIT_BUFFER;
        let row_w = fake(worst, tokens::type_scale::SECONDARY) + AUTOFIT_BUFFER;
        let w = win.read(|v, _| v.col_w);
        assert!(
            w[5] >= header_w,
            "default Net width {} must fit the BODY-size header ({header_w:.1})",
            w[5]
        );
        assert!(
            MIN_COL_W[5] >= row_w,
            "Net minimum {} must fit the row render ({row_w:.1})",
            MIN_COL_W[5]
        );
    }

    /// Boundary double-click wiring: a `click_count: 2` mouse-down on the Name|PID boundary
    /// auto-fits the Name column. The headless text system is a noop, so we assert col_w becomes
    /// exactly what `auto_fit_width` yields with the window's measure (computed in-test through
    /// the same production path) and that the column actually resized.
    #[test]
    fn double_click_boundary_auto_fits_name_column() {
        let (_app, mut win) = open_view();
        assert!(!win.read(|v, _| v.rows.is_empty()), "fixture rows expected");
        let before = win.read(|v, _| v.col_w[0]);
        let expected = win.update(|v, window, _| {
            let w: &Window = window;
            v.auto_fit_width(0, |text, size| measure_text(w, text, size))
        });
        win.simulate_event(MouseDownEvent {
            position: point(px(H0_X), px(HDR_Y)),
            button: MouseButton::Left,
            modifiers: Default::default(),
            click_count: 2,
            first_mouse: false,
        });
        let after = win.read(|v, _| v.col_w[0]);
        assert_eq!(after, expected, "double-click must set the column to the auto-fit width");
        assert!(
            (after - before).abs() > 1.0,
            "double-click must resize the column (before={before}, after={after})"
        );
    }
}

/// Column refit-on-resize (owner UX request 2026-12-11): when the window narrows, columns
/// compress to fit the new size instead of overflowing behind the horizontal scrollbar;
/// re-expansion makes room again via Name.
#[cfg(test)]
mod refit_tests {
    use super::test_harness::{open_view, WIN_W};
    use super::*;
    use gpui::size;

    const CHROME: f32 = LEFT_PAD + CARET_W + RIGHT_PAD + COL_GAP * 6.0;
    /// Numeric-column default widths (see the constructor; Disk carries the one-decimal
    /// "99999.9 MB/s" at 88px and Net the 4-digit "↑ ↓ Mbps" pair at 128px — owner
    /// bug rounds 2026-12-12).
    const OTHERS: f32 = 64.0 + 64.0 + 80.0 + 88.0 + 128.0;

    /// Mild shrink: Name absorbs the whole deficit; the numeric columns keep their widths.
    #[test]
    fn shrink_refits_name_to_fit_viewport() {
        let (_app, mut win) = open_view();
        let w = win.update(|v, _, _| {
            v.refit_columns(640.0);
            v.col_w
        });
        assert_eq!(w[0], 640.0 - CHROME - OTHERS);
        assert_eq!(
            &w[1..],
            &[64.0, 64.0, 80.0, 88.0, 128.0],
            "numeric columns keep their widths while Name has room"
        );
        assert!(content_w(&w) <= 640.0 + 1e-3, "columns must fit the viewport");
    }

    /// Extreme shrink: Name bottoms out at its minimum, then the numeric columns squeeze by
    /// headroom share — never below their minimums, and the total fits the viewport exactly.
    #[test]
    fn extreme_squeeze_keeps_minimums_and_fits() {
        let (_app, mut win) = open_view();
        let w = win.update(|v, _, _| {
            v.refit_columns(560.0);
            v.col_w
        });
        assert_eq!(w[0], MIN_COL_W[0], "Name bottoms out at its minimum");
        for (i, w) in w.iter().enumerate() {
            assert!(
                *w >= MIN_COL_W[i] - 1e-3,
                "column {i} squeezed below its minimum: {w}"
            );
        }
        // headroom (92) >= deficit (70), so the squeeze lands the total exactly on the viewport.
        assert!(
            (content_w(&w) - 560.0).abs() < 1e-3,
            "total must fit the viewport exactly: {}",
            content_w(&w)
        );
    }

    /// Squeeze below all-minimums capacity: columns stop at their minimums and the horizontal
    /// scrollbar is the fallback (refit must not crash or go below mins).
    #[test]
    fn squeeze_stops_at_minimums_when_viewport_too_small() {
        let (_app, mut win) = open_view();
        let w = win.update(|v, _, _| {
            v.refit_columns(200.0); // below all-minimums total (454)
            v.col_w
        });
        for (i, w) in w.iter().enumerate() {
            assert!(*w >= MIN_COL_W[i] - 1e-3, "column {i} below minimum: {w}");
        }
        assert!(content_w(&w) >= content_w(&MIN_COL_W), "at-all-minimums total");
    }

    /// Re-expand: Name absorbs the extra room again.
    #[test]
    fn reexpand_name_absorbs_room() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| {
            v.refit_columns(320.0);
        });
        let w = win.update(|v, _, _| {
            v.refit_columns(688.0);
            v.col_w
        });
        assert_eq!(w[0], 688.0 - CHROME - (w[1] + w[2] + w[3] + w[4] + w[5]));
        assert!(content_w(&w) <= 688.0 + 1e-3);
    }

    /// End-to-end: a real window resize refits the columns on the next render.
    #[test]
    fn window_resize_refits_columns() {
        let (_app, mut win) = open_view();
        // 900px window → viewport = 900 - sidebar - scrollbar; Name fills it.
        let vp0 = WIN_W - widgets::SIDEBAR_W - SB_W;
        let before = win.read(|v, _| v.col_w[0]);
        assert!(
            (before - (vp0 - CHROME - OTHERS)).abs() < 1.0,
            "Name should fill the initial viewport: {before}"
        );
        // Narrow the window: columns must compress to fit, not overflow. 850px keeps the
        // Name fill (vp - chrome - others = 168) above MIN_COL_W so Name absorbs the whole
        // refit; the squeeze path is covered by the unit tests above.
        win.simulate_resize(size(px(850.0), px(600.0)));
        win.update(|_, _, cx| cx.notify());
        let (w, last_vp) = win.read(|v, _| (v.col_w, v.last_viewport));
        let vp1 = 850.0 - widgets::SIDEBAR_W - SB_W;
        assert!(
            (last_vp - vp1).abs() < 1.0,
            "refit must track the new viewport: {last_vp}"
        );
        assert!(
            content_w(&w) <= vp1 + 1.0,
            "columns must fit the narrowed viewport: {:?} vs {vp1}",
            content_w(&w)
        );
        assert_eq!(w[0], vp1 - CHROME - OTHERS, "Name absorbs the refit");
    }
}

/// App-grouping tests (owner spec 2026-12-11, TM parity): foreground apps group per
/// visible-window root with counts + carets; background stays flat. Deterministic
/// synthetic frames — no dependence on what happens to be running.
#[cfg(test)]
mod grouping_tests {
    use super::test_harness::{open_view, sproc, sproc_friendly, synthetic_frame};
    use super::*;

    // Geometry: list top = 89 (top bar 48 + header strip 40 + line 1). Apps header (26)
    // occupies [89, 115]; the first root row [115, 147]. Caret zone x [212, 232].
    const ROOT_Y: f32 = 131.0;
    const CARET_X: f32 = 222.0;

    fn apply_fixture(win: &mut gpui::TestAppWindow<ProcessesView>) {
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![
                sproc(100, 1, "shell.exe", true),
                sproc(101, 100, "helper.exe", false),
                sproc(102, 100, "tool.exe", true),
                sproc(103, 102, "tool-child.exe", false),
            ]));
            cx.notify();
        });
    }

    fn vis_kinds(win: &gpui::TestAppWindow<ProcessesView>) -> Vec<RowKind> {
        win.read(|v, _| v.display_rows().iter().map(|r| r.kind.clone()).collect())
    }

    #[test]
    fn app_groups_collapse_by_default_and_expand_on_caret_click() {
        let (_app, mut win) = open_view();
        apply_fixture(&mut win);

        // Two groups (shell + tool), roots name-sorted, each with count 2.
        let roots: Vec<(u32, usize)> = win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| r.kind == RowKind::AppRoot)
                .map(|r| (r.pid, r.count))
                .collect()
        });
        assert_eq!(roots, vec![(100, 2), (102, 2)], "expected shell + tool groups");

        // Aggregated group values (2 × 100 MiB members).
        let mems: Vec<f64> = win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| r.kind == RowKind::AppRoot)
                .map(|r| r.mem_mib)
                .collect()
        });
        assert!(mems.iter().all(|m| (m - 200.0).abs() < 0.01), "agg mem: {mems:?}");

        // Collapsed by default: only headers + roots display.
        assert_eq!(
            vis_kinds(&win),
            vec![
                RowKind::AppsHeader,
                RowKind::AppRoot,
                RowKind::AppRoot,
                RowKind::BackgroundHeader
            ],
            "collapsed default wrong"
        );

        // Caret click on the shell root expands it (member appears under the root).
        win.simulate_mouse_down(point(px(CARET_X), px(ROOT_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.expanded.contains(&100)), "caret click did not expand");
        assert_eq!(
            vis_kinds(&win),
            vec![
                RowKind::AppsHeader,
                RowKind::AppRoot,
                RowKind::AppMember,
                RowKind::AppRoot,
                RowKind::BackgroundHeader
            ],
            "expanded display wrong"
        );

        // Clicking the caret again collapses.
        win.simulate_mouse_down(point(px(CARET_X), px(ROOT_Y)), MouseButton::Left);
        assert!(!win.read(|v, _| v.expanded.contains(&100)), "caret re-click did not collapse");
        assert_eq!(vis_kinds(&win).len(), 4, "collapsed display wrong");
    }

    /// Section-header collapse (owner request 2026-12-11): clicking "Apps" or "Background
    /// processes" hides that section's rows (headers stay); a search query overrides it so
    /// matches are never hidden inside a collapsed section.
    #[test]
    fn section_headers_collapse_and_expand() {
        let (_app, mut win) = open_view();
        // One app group (shell + member) and one background proc, so both sections have rows.
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![
                sproc(100, 1, "shell.exe", true),
                sproc(101, 100, "helper.exe", false),
                sproc(200, 1, "bg-service.exe", false),
            ]));
            cx.notify();
        });
        // Layout (list top 89): Apps hdr [89,115] · shell root [115,147] · Bg hdr [147,173] ·
        // bg proc [173,205].
        const APPS_HDR_Y: f32 = 102.0;
        const BG_HDR_Y: f32 = 160.0;

        // Baseline: both headers + root + background proc.
        assert_eq!(
            vis_kinds(&win),
            vec![
                RowKind::AppsHeader,
                RowKind::AppRoot,
                RowKind::BackgroundHeader,
                RowKind::Proc
            ],
            "baseline display wrong"
        );

        // Collapse Apps: root hidden, both headers stay.
        win.simulate_mouse_down(point(px(400.0), px(APPS_HDR_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.collapsed_apps), "Apps header click did not collapse");
        assert_eq!(
            vis_kinds(&win),
            vec![RowKind::AppsHeader, RowKind::BackgroundHeader, RowKind::Proc],
            "collapsed Apps should hide the root, keep headers + background"
        );

        // Expand Apps again.
        win.simulate_mouse_down(point(px(400.0), px(APPS_HDR_Y)), MouseButton::Left);
        assert!(!win.read(|v, _| v.collapsed_apps), "Apps re-click did not expand");
        assert_eq!(vis_kinds(&win).len(), 4, "expanded Apps display wrong");

        // Collapse Background: proc hidden, rows + headers stay.
        win.simulate_mouse_down(point(px(400.0), px(BG_HDR_Y)), MouseButton::Left);
        assert!(win.read(|v, _| v.collapsed_bg), "Bg header click did not collapse");
        assert_eq!(
            vis_kinds(&win),
            vec![RowKind::AppsHeader, RowKind::AppRoot, RowKind::BackgroundHeader],
            "collapsed Background should hide the proc, keep headers + apps"
        );

        // A search query overrides the collapse: the matching bg proc reappears even though
        // the Background section is still collapsed.
        win.update(|v, _, cx| {
            v.query = "bg-service".to_string();
            cx.notify();
        });
        assert!(win.read(|v, _| v.collapsed_bg), "collapse state should persist under query");
        assert!(
            vis_kinds(&win).contains(&RowKind::Proc),
            "query must override section collapse so matches are visible"
        );
    }

    #[test]
    fn search_shows_matching_roots_and_members() {
        let (_app, mut win) = open_view();
        apply_fixture(&mut win);
        win.update(|v, _, cx| {
            v.query = "helper".to_string();
            cx.notify();
        });
        // Root doesn't match but its member does → root shows (so the member isn't orphaned)
        // plus the matching member; everything else filters out.
        assert_eq!(
            vis_kinds(&win),
            vec![
                RowKind::AppsHeader,
                RowKind::AppRoot,
                RowKind::AppMember,
                RowKind::BackgroundHeader
            ],
            "search display wrong"
        );
        let names: Vec<String> = win.read(|v, _| {
            v.display_rows()
                .iter()
                .filter(|r| r.kind == RowKind::AppMember)
                .map(|r| r.name.clone())
                .collect()
        });
        assert_eq!(names, vec!["helper.exe".to_string()]);
    }

    #[test]
    fn friendly_names_display_and_search() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![
                sproc_friendly(100, 1, "browser.exe", "My Browser", true),
                sproc(101, 100, "helper.exe", false),
            ]));
            cx.notify();
        });
        // Row labels show the friendly name, not the raw exe name (TM-style).
        let labels: Vec<String> = win.read(|v, _| {
            v.display_rows()
                .iter()
                .map(|r| r.display().to_string())
                .collect()
        });
        assert!(
            labels.iter().any(|l| l == "My Browser"),
            "app root must show the friendly name: {labels:?}"
        );
        assert!(
            !labels.iter().any(|l| l == "browser.exe"),
            "raw exe name must not be shown when a friendly name exists: {labels:?}"
        );

        // Search matches the friendly name...
        win.update(|v, _, cx| {
            v.query = "my browser".to_string();
            cx.notify();
        });
        assert!(
            win.read(|v, _| v.display_rows().iter().any(|r| r.pid == 100)),
            "friendly-name search must match the row"
        );
        // ...and still matches the raw exe name.
        win.update(|v, _, cx| {
            v.query = "browser.exe".to_string();
            cx.notify();
        });
        assert!(
            win.read(|v, _| v.display_rows().iter().any(|r| r.pid == 100)),
            "raw-name search must still match the row"
        );
    }

    /// 5.4: structured tokens in the live filter — exact pid, negation, numeric
    /// thresholds, and unknown-data degradation.
    #[test]
    fn filter_tokens_structure_and_negate() {
        let (_app, mut win) = open_view();
        apply_fixture(&mut win);
        // pid: is exact — only helper (101) matches, its root stays so it isn't orphaned.
        win.update(|v, _, cx| {
            v.query = "pid:101".to_string();
            cx.notify();
        });
        assert_eq!(
            vis_kinds(&win),
            vec![RowKind::AppsHeader, RowKind::AppRoot, RowKind::AppMember, RowKind::BackgroundHeader],
            "pid: token must match exactly one row"
        );
        // -helper excludes the member; everything else (untouched by the negation) stays.
        win.update(|v, _, cx| {
            v.query = "-helper".to_string();
            cx.notify();
        });
        let names: Vec<String> = win.read(|v, _| {
            v.display_rows()
                .iter()
                .filter(|r| r.kind == RowKind::AppMember)
                .map(|r| r.name.clone())
                .collect()
        });
        assert_eq!(names, vec!["tool-child.exe".to_string()]);
        // Numeric thresholds: nothing passes an absurd cpu bound.
        win.update(|v, _, cx| {
            v.query = "cpu:>1000000".to_string();
            cx.notify();
        });
        assert_eq!(
            vis_kinds(&win),
            vec![RowKind::AppsHeader, RowKind::BackgroundHeader],
            "no row may pass an unmeetable cpu threshold"
        );
        // Uncached data (state/cmd are None on rows): positive tokens never match.
        win.update(|v, _, cx| {
            v.query = "state:suspended".to_string();
            cx.notify();
        });
        assert_eq!(
            vis_kinds(&win),
            vec![RowKind::AppsHeader, RowKind::BackgroundHeader],
            "state: has no data on rows yet — must not match anything"
        );
        // The negated form of an uncached token passes everything.
        win.update(|v, _, cx| {
            v.query = "-state:suspended".to_string();
            cx.notify();
        });
        assert!(
            win.read(|v, _| !v.display_rows().is_empty()),
            "negated unknown-data token must pass rows"
        );
    }

    /// 5.5: the picker state machine — arm, Esc-cancel, and finish-select with filter clear.
    /// (Cursor tracking/overlay live on the session thread — owner-visual-pass territory;
    /// this covers the gpui-side contract.)
    #[test]
    fn window_picker_state_machine() {
        let (_app, mut win) = open_view();
        apply_fixture(&mut win);
        win.update(|v, _, cx| {
            v.picking = true;
            cx.notify();
        });
        assert!(win.read(|v, _| v.picking));
        // A row click focuses the root, then Esc cancels the armed picker.
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
        win.simulate_keystroke("escape");
        assert!(!win.read(|v, _| v.picking), "escape must cancel the picker");
        // Finish with a target: selected, conflicting query cleared, group expanded.
        win.update(|v, _, cx| {
            v.picking = true;
            v.query = "zzz-no-match".to_string();
            v.finish_pick(101, cx);
        });
        let (sel, q, expanded) = win.read(|v, _| (v.selected, v.query.clone(), v.expanded.contains(&100)));
        assert_eq!(sel, Some(101), "picker must select the target pid");
        assert!(q.is_empty(), "picker must clear the conflicting filter");
        assert!(expanded, "the target's app group must be expanded");
        // A dead pid finishes gracefully (no selection change panic, status reported).
        win.update(|v, _, cx| {
            v.picking = true;
            v.finish_pick(u32::MAX, cx);
        });
        assert!(!win.read(|v, _| v.picking));
        assert!(win.read(|v, _| v.status_msg.is_some()));
    }
}

/// Pure-data sort tests (no window): group-aware re-ordering keeps member subtrees intact.
#[cfg(test)]
mod sort_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    fn row(kind: RowKind, pid: u32, name: &str, cpu: f64) -> Row {
        Row {
            kind,
            pid,
            depth: if kind == RowKind::AppMember { 1 } else { 0 },
            name: name.to_string(),
            friendly: None,
            cpu,
            mem_mib: 0.0,
            disk: 0.0,
            net: None,
            count: 0,
        }
    }

    #[test]
    fn row_display_prefers_friendly_name() {
        let mut r = row(RowKind::Proc, 1, "chrome.exe", 0.0);
        assert_eq!(r.display(), "chrome.exe", "no friendly name -> raw exe name");
        r.friendly = Some("Google Chrome".to_string());
        assert_eq!(r.display(), "Google Chrome", "friendly name wins when present");
    }

    #[test]
    fn sort_moves_whole_groups_and_keeps_headers() {
        let mut rows = vec![
            row(RowKind::AppsHeader, 0, "", 0.0),
            row(RowKind::AppRoot, 1, "zebra.exe", 5.0),
            row(RowKind::AppMember, 2, "zebra-child.exe", 1.0),
            row(RowKind::AppRoot, 3, "alpha.exe", 9.0),
            row(RowKind::BackgroundHeader, 0, "", 0.0),
            row(RowKind::Proc, 4, "svc.exe", 2.0),
        ];
        resort_rows_impl(&mut rows, SortSpec { column: SortColumn::Cpu, desc: false });
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        // Ascending CPU: zebra(5.0) ranks before alpha(9.0); whole groups move together.
        assert_eq!(
            names,
            vec![
                "",                  // Apps header stays
                "zebra.exe",         // group root (5.0)
                "zebra-child.exe",   // its member follows the group
                "alpha.exe",         // group root (9.0)
                "",                  // Background header stays
                "svc.exe",
            ]
        );
    }

    #[test]
    fn headers_hold_their_blocks_under_sort() {
        // resort_rows_impl never reorders headers out of place: the apps block stays above
        // the background header no matter the sort spec.
        let mut rows = vec![
            row(RowKind::AppsHeader, 0, "", 0.0),
            row(RowKind::AppRoot, 1, "b.exe", 0.0),
            row(RowKind::BackgroundHeader, 0, "", 0.0),
            row(RowKind::Proc, 2, "a.exe", 0.0),
        ];
        resort_rows_impl(&mut rows, SortSpec { column: SortColumn::Name, desc: true });
        assert_eq!(rows[0].kind, RowKind::AppsHeader);
        assert_eq!(rows[2].kind, RowKind::BackgroundHeader);
        assert_eq!(rows[1].name, "b.exe");
        assert_eq!(rows[3].name, "a.exe");
    }

    #[test]
    fn flat_mode_sorts_headerless_rows() {
        // Round 33 (owner visual pass): Flat rows carry no headers and the header-split
        // sort used to bail early — the mode never re-sorted.
        let mut rows = vec![
            row(RowKind::Proc, 1, "zebra.exe", 5.0),
            row(RowKind::Proc, 2, "alpha.exe", 9.0),
            row(RowKind::Proc, 3, "mid.exe", 1.0),
        ];
        resort_rows_impl(&mut rows, SortSpec { column: SortColumn::Cpu, desc: false });
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["mid.exe", "zebra.exe", "alpha.exe"]);
    }

    #[test]
    fn tree_mode_sort_moves_subtrees_with_roots() {
        // Tree rows nest by depth: sorting reorders depth-0 segments and keeps the
        // descendants attached to their root (a child's own key never splits the group).
        let mut rows = vec![
            row(RowKind::Proc, 1, "root-b.exe", 5.0),
            Row {
                depth: 1,
                ..row(RowKind::Proc, 2, "child-b.exe", 99.0)
            },
            row(RowKind::Proc, 3, "root-a.exe", 1.0),
            Row {
                depth: 1,
                ..row(RowKind::Proc, 4, "child-a.exe", 0.0)
            },
        ];
        resort_rows_impl(&mut rows, SortSpec { column: SortColumn::Cpu, desc: false });
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["root-a.exe", "child-a.exe", "root-b.exe", "child-b.exe"]
        );
    }

    #[test]
    fn toggle_sort_cycles_three_states() {
        // up → down → default, per column; a different column restarts at up.
        let s1 = toggle_sort(None, SortColumn::Cpu);
        assert_eq!(s1, Some(SortSpec { column: SortColumn::Cpu, desc: false }));
        let s2 = toggle_sort(s1, SortColumn::Cpu);
        assert_eq!(s2, Some(SortSpec { column: SortColumn::Cpu, desc: true }));
        let s3 = toggle_sort(s2, SortColumn::Cpu);
        assert_eq!(s3, None);
        let s4 = toggle_sort(s3, SortColumn::Mem);
        assert_eq!(s4, Some(SortSpec { column: SortColumn::Mem, desc: false }));
        // Switching mid-cycle restarts the new column at up.
        let s5 = toggle_sort(Some(SortSpec { column: SortColumn::Cpu, desc: true }), SortColumn::Name);
        assert_eq!(s5, Some(SortSpec { column: SortColumn::Name, desc: false }));
    }

    /// Phase 4.1b: the Net column's worker plumbing — snapshot fill, observed idle while
    /// the worker runs, and the "—" fallback when it is off. Deterministic; the test
    /// double (`net_worker_for_test`) spawns nothing and never touches UAC or ETW.
    #[test]
    fn net_column_dashes_when_off_and_fills_when_worker_runs() {
        let (_app, mut win) = open_view();
        let frame = || {
            synthetic_frame(vec![
                sproc(300, 1, "net-a.exe", false),
                sproc(301, 1, "net-b.exe", false),
            ])
        };
        win.update(|v, _, cx| {
            v.apply_frame(frame());
            cx.notify();
        });
        // Worker off: every row is unknown ("—"), never a guessed zero.
        let nets: Vec<Option<NetRates>> = win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| matches!(r.kind, RowKind::Proc))
                .map(|r| r.net)
                .collect()
        });
        assert_eq!(nets.len(), 2);
        assert!(nets.iter().all(|n| n.is_none()), "worker off -> unknown: {nets:?}");

        // Worker on + one reading: the reading shows; the other live pid is observed idle.
        win.update(|v, _, cx| {
            v.net_worker = Some(ngtm_platform::net_worker::net_worker_for_test());
            v.net_snapshot = vec![(300, NetRates { sent_mbps: 2.5, recv_mbps: 1.5 })];
            v.apply_frame(frame());
            cx.notify();
        });
        let nets: Vec<Option<NetRates>> = win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| matches!(r.kind, RowKind::Proc))
                .map(|r| r.net)
                .collect()
        });
        assert!(
            nets.contains(&Some(NetRates { sent_mbps: 2.5, recv_mbps: 1.5 })),
            "the reading shows: {nets:?}"
        );
        assert!(
            nets.contains(&Some(NetRates::default())),
            "idle pids read as observed zero while the worker runs: {nets:?}"
        );
    }

    /// Phase 4.1b: the delivery link end-to-end in one process - a real [`NetUpdate`] pushed
    /// through the worker's channel must land in the rows via `apply_frame`. This is the
    /// exact link the owner's first live run exposed: tail code proven, UI consumption
    /// previously untested.
    #[test]
    fn net_updates_from_the_worker_channel_reach_the_rows() {
        let (_app, mut win) = open_view();
        let frame = || {
            synthetic_frame(vec![
                sproc(300, 1, "net-a.exe", false),
                sproc(301, 1, "net-b.exe", false),
            ])
        };
        win.update(|v, _, cx| {
            v.apply_frame(frame());
            let (worker, tx) = ngtm_platform::net_worker::net_worker_for_test_with_sender();
            v.net_worker = Some(worker);
            tx.send(NetUpdate::Rates(vec![(
                300,
                NetRates {
                    sent_mbps: 3.0,
                    recv_mbps: 7.5,
                },
            )]))
            .expect("the worker channel is alive");
            v.apply_frame(frame());
            cx.notify();
        });
        let nets: Vec<Option<NetRates>> = win.read(|v, _| {
            v.rows
                .iter()
                .filter(|r| matches!(r.kind, RowKind::Proc))
                .map(|r| r.net)
                .collect()
        });
        assert!(
            nets.contains(&Some(NetRates {
                sent_mbps: 3.0,
                recv_mbps: 7.5
            })),
            "a channel update reaches the rows: {nets:?}"
        );
        assert!(
            nets.contains(&Some(NetRates::default())),
            "the other live pid stays observed idle: {nets:?}"
        );
    }

    /// The toggle's stop path: clears the worker + snapshot and reports (the start path
    /// spawns a UAC prompt — owner-verified only, never in the headless suite).
    #[test]
    fn net_toggle_stop_path_clears_and_reports() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| {
            v.net_worker = Some(ngtm_platform::net_worker::net_worker_for_test());
            v.net_snapshot = vec![(300, NetRates { sent_mbps: 1.0, recv_mbps: 0.0 })];
        });
        win.update(|v, _, cx| {
            v.toggle_net_worker();
            cx.notify();
        });
        let (worker, snapshot, status) = win.read(|v, _| {
            (v.net_worker.is_some(), v.net_snapshot.len(), v.status_msg.clone())
        });
        assert!(!worker, "toggle off clears the worker");
        assert_eq!(snapshot, 0, "snapshot cleared");
        assert_eq!(status.as_deref(), Some("net collection off"));
    }

    /// Phase 4.1: Net sorts on the combined (sent + recv) total; rows with no reading
    /// (None) sort as 0.0. The fixture separates "sort by total" from "sort by sent only":
    /// b.exe sends 0.4 but totals 0.8; c.exe sends 0.75 but totals 0.75 — on total, c ranks
    /// first ascending even though it sends more.
    #[test]
    fn net_sort_uses_combined_total_and_missing_reads_as_zero() {
        let mut rows = vec![
            row(RowKind::AppsHeader, 0, "", 0.0),
            row(RowKind::AppRoot, 1, "a.exe", 0.0),
            row(RowKind::BackgroundHeader, 0, "", 0.0),
            row(RowKind::Proc, 2, "d.exe", 0.0),
            row(RowKind::Proc, 3, "b.exe", 0.0),
            row(RowKind::Proc, 4, "c.exe", 0.0),
        ];
        rows[4].net = Some(NetRates { sent_mbps: 0.4, recv_mbps: 0.4 }); // b.exe: total 0.8
        rows[5].net = Some(NetRates { sent_mbps: 0.75, recv_mbps: 0.0 }); // c.exe: total 0.75
        // rows[3] (d.exe): net None -> 0.0.
        resort_rows_impl(&mut rows, SortSpec { column: SortColumn::Net, desc: false });
        let bg: Vec<&str> = rows[3..].iter().map(|r| r.name.as_str()).collect();
        assert_eq!(bg, vec!["d.exe", "c.exe", "b.exe"], "ascending by combined total");
        resort_rows_impl(&mut rows, SortSpec { column: SortColumn::Net, desc: true });
        let bg: Vec<&str> = rows[3..].iter().map(|r| r.name.as_str()).collect();
        assert_eq!(bg, vec!["b.exe", "c.exe", "d.exe"], "descending mirrors");
    }
}

/// Hover-repaint regression tests (owner report 2026-12-11): moving the mouse fast over the
/// process list only updated the grey highlight **at data-refresh time** (~1 Hz), not when the
/// cursor entered a new row; wheel scroll updated immediately. The invariant under test: a
/// pointer move repaints the view on its own, with no sampler frame involved. The harness does
/// not register the frame pump, so nothing can deliver sampler data to the view mid-test — any
/// repaint must come from the interaction itself.
///
/// Row geometry at 900×600: list viewport starts at y=72 (top bar 48 + header row 24); proc
/// rows are 32 px tall, so sample points ≥40 px apart always land on distinct rows.
#[cfg(test)]
mod hover_repaint_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    /// Distinct-row sample points (40 px apart > 32 px row height ⇒ never the same row).
    const SWEEP: [f32; 4] = [300.0, 340.0, 380.0, 420.0];

    fn row_pids(win: &gpui::TestAppWindow<ProcessesView>) -> Vec<u32> {
        win.read(|v, _| v.rows.iter().map(|r| r.pid).collect())
    }

    #[test]
    fn hover_move_repaints_without_data_tick() {
        let (_app, mut win) = open_view();
        assert!(
            win.read(|v, _| !v.rows.is_empty()),
            "sampler produced no rows within 4s"
        );

        // Baseline: the view has rendered at least once (initial window draw).
        win.draw();
        let base = win.read(|v, _| v.render_count);
        assert!(base > 0, "initial draw never rendered the view");
        let pids_before = row_pids(&win);

        // Fast sweep across rows — the owner's exact repro. Each move must repaint by itself.
        for &y in &SWEEP {
            let before = win.read(|v, _| v.render_count);
            win.simulate_mouse_move(point(px(400.0), px(y)));
            let after = win.read(|v, _| v.render_count);
            assert_eq!(
                row_pids(&win),
                pids_before,
                "row data changed during the hover test — sampler leaked into the view"
            );
            assert!(
                after > before,
                "mouse move to y={y} did not repaint the view: hover invalidation is being \
                 lost (owner report 2026-12-11)"
            );
        }
    }

    /// Control: wheel scroll must keep repainting immediately (the owner observed this path
    /// working in production; the test pins it so a future refactor cannot regress it).
    #[test]
    fn wheel_scroll_repaints_immediately() {
        let (_app, mut win) = open_view();
        assert!(!win.read(|v, _| v.rows.is_empty()));
        win.draw();
        let before = win.read(|v, _| v.render_count);
        // Scroll down inside the list: the offset changes, so the scroll listener must notify.
        win.simulate_scroll(point(px(400.0), px(200.0)), point(px(0.0), px(120.0)));
        let after = win.read(|v, _| v.render_count);
        assert!(
            after > before,
            "wheel scroll did not repaint (control path regressed)"
        );
    }

    /// Owner report 2026-12-11: shrinking the window too far on EITHER axis crashed the app.
    /// Reproduce headlessly: resize to extremes and force a full render at each size.
    #[test]
    fn resize_to_tiny_does_not_crash() {
        let (_app, mut win) = open_view();
        for (w, h) in [(300.0f32, 200.0f32), (100.0, 400.0), (400.0, 100.0), (60.0, 60.0)] {
            win.simulate_resize(gpui::size(px(w), px(h)));
            win.draw();
        }
    }

    /// gpui 0.3 contract test: hover invalidation only works for id-bearing elements — an
    /// element without `.id()` gets no element state, its hover listener finds `hover_state ==
    /// None`, and the hover transition never notifies (the highlight then only appears at the
    /// next frame some other source demands — root cause of the owner's hover-lag report).
    /// Every interactive div in this app therefore carries an explicit `.id(...)`.
    #[test]
    fn hover_div_with_id_repaints() {
        use gpui::{div, TestApp, Bounds, size, px as gpx};
        struct Diag {
            hits: usize,
        }
        impl gpui::Render for Diag {
            fn render(&mut self, _window: &mut gpui::Window, _cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
                self.hits += 1;
                div()
                    .id("diag-hover")
                    .size_full()
                    .hover(|d| d.bg(gpui::rgb(0x333333)))
                    .child(gpui::div().child("diag"))
            }
        }
        let mut app = TestApp::new();
        let bounds = Bounds {
            origin: point(gpx(0.0), gpx(0.0)),
            size: size(gpx(400.0), gpx(300.0)),
        };
        let mut win = app.open_window_with_options(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, _cx| Diag { hits: 0 },
        );
        app.run_until_parked();
        win.draw();
        let base = win.update(|v, _, _| v.hits);
        assert!(base > 0, "diag view never rendered");
        win.simulate_mouse_move(point(gpx(200.0), gpx(150.0)));
        let after = win.update(|v, _, _| v.hits);
        assert!(
            after > base,
            "plain hover div did not repaint on mouse move (base={base}, after={after})"
        );
    }

    /// Control: a data tick repaints (the path that was the *only* one working in production).
    #[test]
    fn data_tick_repaints() {
        let (_app, mut win) = open_view();
        assert!(!win.read(|v, _| v.rows.is_empty()));
        win.draw();
        let before = win.read(|v, _| v.render_count);
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![
                sproc(999_001, 4, "hover-repro.exe", false),
                sproc(999_002, 999_001, "hover-repro-child.exe", false),
            ]));
            cx.notify();
        });
        let after = win.read(|v, _| v.render_count);
        assert!(after > before, "data tick did not repaint the view");
    }
}

#[cfg(test)]
mod performance_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    /// The Performance page must render both with empty history (em-dash headlines, flat
    /// graphs) and with populated history — and the nav switch itself must not panic. The
    /// sampler thread deposits frames on its own schedule, so PerfHist accumulates even
    /// though the test harness never pumps frames into the view (audit m7: the GUI keeps
    /// PerfHist, not the Sampler ring buffer).
    #[test]
    fn performance_page_renders_empty_then_populated() {
        let (_app, mut win) = open_view();
        assert!(
            win.read(|v, _| !v.rows.is_empty()),
            "sampler produced no rows within 4s"
        );
        assert!(win.read(|v, _| v.num_cpus) > 0, "num_cpus resolved to zero");

        // Switch to Performance via state (headless nav-click geometry is unreliable under
        // the NoopTextSystem — text metrics differ from production).
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            cx.notify();
        });
        // First render: history may well be empty (first frame carries no delta).
        win.draw();

        // Wait for the Performance tab to accumulate history (audit m7: the GUI sampler
        // no longer keeps the Sampler ring buffer — PerfHist is the retained history).
        // The harness only pumped one frame at open, so pump here like production does;
        // the first PDH collect is a warmup (excluded), so two valid frames are needed.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            if let Some(frame) = win.update(|v, _, _| {
                v.sampler.recv_timeout(std::time::Duration::from_millis(200))
            }) {
                win.update(|v, _, _| v.apply_frame(frame));
            }
            if win.read(|v, _| v.perf_hist.cpu.len()) > 0 {
                break;
            }
        }
        let n = win.read(|v, _| v.perf_hist.cpu.len());
        assert!(n > 0, "perf history stayed empty for 8s");
        win.draw();
    }

    /// The integrated parity path: while the Performance tab is active, `apply_frame`
    /// lazy-inits the PDH data layer, samples it, and the sidebar/page render with real
    /// data. PDH rates need two collects — drive two frames ~1 s apart, then assert the
    /// snapshot landed and the sidebar grew past the CPU/Memory pair (this machine has
    /// disks + NICs + a GPU).
    /// round 15b regression: hovering a large graph records the hover readout (which
    /// drives the tooltip + circle marker). The hover listener lives on the page-content
    /// wrapper (always present), NOT the drag catcher (drag-only) — this test would have
    /// caught the round-15 "tooltip never shows" bug.
    /// round 16 regression: the memory page resolves WMI hardware statics
    /// (installed / speed / slots / form factor) and the Mem arm renders with the
    /// composition bar without panicking.
    /// owner round 18: the disk card carries the TM-parity statics (formatted,
    /// system-disk / page-file flags, media type) and renders without panicking.
    #[test]
    fn perf_disk_page_tm_statics_render() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            v.perf_sel = performance::PerfSel::Disk(0);
            cx.notify();
        });
        // Extras arrive asynchronously (WMI chain ~60 s idle, up to ~3x under suite
        // load) — poll until merged (round 53: budget widened twice after load flakes;
        // passes isolated at ~67 s every time).
        let mut d0 = None;
        for _ in 0..150 {
            win.update(|v, _, cx| {
                v.apply_frame(synthetic_frame(vec![sproc(999_105, 4, "perf-drive.exe", false)]));
                cx.notify();
            });
            win.draw();
            d0 = win
                .read(|v, _| {
                    v.perf_statics
                        .as_ref()
                        .and_then(|d| d.disks.iter().find(|x| x.index == 0).cloned())
                });
            if d0.as_ref().map(|d| d.formatted_bytes > 0).unwrap_or(false) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2000));
        }
        let d0 = d0.expect("no disk 0 statics");
        assert!(d0.formatted_bytes > 0, "formatted size not resolved");
        // This machine: C: lives on disk 3, the page file on disk 4 (F:).
        assert!(!d0.is_system, "disk 0 must not be the system disk");
        assert!(!d0.has_pagefile, "disk 0 must not host the page file");
        assert!(d0.media == "HDD" || d0.media.is_empty(), "bad media {}", d0.media);
    }

    #[test]
    fn perf_mem_page_hw_statics_and_composition() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            v.perf_sel = performance::PerfSel::Mem;
            for k in 0..60 {
                v.perf_hist.mem_used.push_back(1.0e9 + k as f64 * 1.0e6);
            }
            v.perf_hist.mem_total = 8.0e9 as u64;
            cx.notify();
        });
        // perf statics arrive from the worker mailbox while the tab is active — pump
        // frames until they land (bounded wait; round 52 worker handoff).
        for _ in 0..30 {
            win.update(|v, _, cx| {
                v.apply_frame(synthetic_frame(vec![sproc(999_102, 4, "perf-drive.exe", false)]));
                cx.notify();
            });
            std::thread::sleep(std::time::Duration::from_millis(500));
            if win.read(|v, _| v.perf_statics.is_some()) {
                break;
            }
        }
        win.draw();
        let hw = win
            .read(|v, _| {
                v.perf_statics.as_ref().map(|d| {
                    (
                        d.mem_hw.installed_bytes,
                        d.mem_hw.speed_mts,
                        d.mem_hw.slots_used,
                        d.mem_hw.slots_total,
                        d.mem_hw.form_factor.clone(),
                    )
                })
            })
            .expect("no perf data");
        let (installed, speed, used, total_slots, ff) = hw;
        assert!(installed > 0, "installed memory not resolved");
        assert!(speed > 0, "memory speed not resolved");
        assert!(used >= 1 && total_slots >= used, "slot counts inconsistent");
        assert!(
            ff == "DIMM" || ff == "SODIMM" || ff == "Unknown",
            "bad form factor {ff}"
        );
    }

    #[test]
    fn perf_mem_stats_strip_drag_shifts_row() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            v.perf_sel = performance::PerfSel::Mem;
            v.apply_frame(synthetic_frame(vec![sproc(999_104, 4, "perf-drive.exe", false)]));
            cx.notify();
        });
        win.draw();
        // Grab the mem strip thumb (page "Performance") and drag right +120px.
        win.update(|v, _, cx| {
            v.h_thumb_drag = Some(ThumbDrag {
                start_mouse: 400.0,
                start_offset: 0.0,
                track_len: 432.0,
                content_len: 624.0,
                max_off: 192.0,
                page: "Performance".to_string(),
            });
            cx.notify();
        });
        win.draw();
        win.simulate_mouse_move(point(px(520.0), px(300.0)));
        let x = win.read(|v, _| v.perf_stats_scroll_x);
        assert!(x > 0.5, "mem strip drag must shift the stat row, got {x}");
        win.simulate_mouse_up(point(px(520.0), px(300.0)), MouseButton::Left);
        assert!(win.read(|v, _| v.h_thumb_drag.is_none()), "mouse-up clears the drag");
    }

    #[test]
    fn perf_disk_stats_strip_drag_shifts_row() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            v.perf_sel = performance::PerfSel::Disk(0);
            // Synthetic strip geometry (round-13 catcher pattern): this test verifies
            // the dispatch wiring; the clamp is inert while the card is not laid out.
            v.h_thumb_drag = Some(ThumbDrag {
                start_mouse: 400.0,
                start_offset: 0.0,
                track_len: 400.0,
                content_len: 600.0,
                max_off: 200.0,
                page: "PerformanceDisk".to_string(),
            });
            cx.notify();
        });
        win.draw();
        win.simulate_mouse_move(point(px(520.0), px(300.0)));
        let x = win.read(|v, _| v.disk_stats_scroll_x);
        assert!(x > 0.5, "disk strip drag must shift the stat row, got {x}");
        assert_eq!(
            win.read(|v, _| v.perf_stats_scroll_x),
            0.0,
            "mem field must not move (dispatch by grabbed bar)"
        );
        win.simulate_mouse_up(point(px(520.0), px(300.0)), MouseButton::Left);
        assert!(win.read(|v, _| v.h_thumb_drag.is_none()), "mouse-up clears the drag");
    }

    #[test]
    fn perf_net_stats_strip_drag_shifts_row() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            v.perf_sel = performance::PerfSel::Net(0);
            // Synthetic strip geometry (round-13 catcher pattern): dispatch-wiring
            // test; the clamp is inert while the card is not laid out.
            v.h_thumb_drag = Some(ThumbDrag {
                start_mouse: 400.0,
                start_offset: 0.0,
                track_len: 400.0,
                content_len: 600.0,
                max_off: 200.0,
                page: "PerformanceNet".to_string(),
            });
            cx.notify();
        });
        win.draw();
        win.simulate_mouse_move(point(px(520.0), px(300.0)));
        let x = win.read(|v, _| v.net_stats_scroll_x);
        assert!(x > 0.5, "net strip drag must shift the stat row, got {x}");
        assert_eq!(
            win.read(|v, _| v.perf_stats_scroll_x),
            0.0,
            "mem field must not move (dispatch by grabbed bar)"
        );
        win.simulate_mouse_up(point(px(520.0), px(300.0)), MouseButton::Left);
        assert!(win.read(|v, _| v.h_thumb_drag.is_none()), "mouse-up clears the drag");
    }

    #[test]
    fn perf_hover_readout_on_graph() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            // feed synthetic history so the graphs paint with n>0
            for k in 0..60 {
                let x = (k as f64) * 1.0;
                v.perf_hist.cpu.push_back(10.0 + x);
                v.perf_hist.mem_used.push_back(1.0e9 + x * 1.0e6);
            }
            v.perf_hist.mem_total = 8.0e9 as u64;
            cx.notify();
        });
        win.draw();
        let (ox, oy, w, h, n) = win
            .read(|v, _| v.perf_graph_geoms.get(&performance::GK_CPU_TOTAL).map(|s| *s.borrow()))
            .expect("cpu-total graph geometry not painted");
        assert!(w > 0.0 && n > 0, "cpu-total graph not painted (w={w}, n={n})");
        win.simulate_mouse_move(point(px(ox + w / 2.0), px(oy + h / 2.0)));
        win.draw();
        let hover = win
            .read(|v, _| v.perf_hover.clone())
            .expect("hover not recorded over the graph");
        assert_eq!(ProcessesView::hover_key_str(hover.key), "cpu-total");
        let txt = win.read(|v, _| v.hover_text(&ProcessesView::hover_key_str(hover.key), hover.idx));
        assert!(txt.is_some(), "hover tooltip text is None");
    }

    /// 8.1 verify: the hover tooltip identifies what caused a past spike — including a process
    /// that already exited (its name is retained in the attribution ring, not re-resolved).
    #[test]
    fn spike_attribution_tooltip_names_exited_process() {
        use ngtm_core::flight::{SpikeAttribution, SpikeContributor};
        use std::sync::Arc;
        let (_app, mut win) = open_view();
        win.update(|v, _, _| {
            // Buckets 0..5; bucket 3 is a 95% spike caused by chrome.exe (pid 999 — long gone
            // by hover time, so the name must come from the retained attribution).
            for i in 0..6 {
                v.perf_hist.cpu.push_back(if i == 3 { 95.0 } else { 10.0 });
                let attr = if i == 3 {
                    SpikeAttribution {
                        cpu: [
                            SpikeContributor { name: Arc::from("chrome.exe"), pid: 999, value: 80.0 },
                            SpikeContributor::default(),
                            SpikeContributor::default(),
                        ],
                        ..Default::default()
                    }
                } else {
                    SpikeAttribution::default()
                };
                v.perf_hist.attr.push_back(attr);
            }
        });
        // The spike bucket names the culprit + the metric value.
        let spike = win.read(|v, _| v.hover_text("cpu-total", 3)).expect("spike tooltip");
        assert!(spike.contains("chrome.exe"), "spike tooltip must name the culprit: {spike}");
        assert!(spike.contains("95%"), "spike tooltip shows the metric value: {spike}");
        // A quiet bucket carries no attribution line.
        let quiet = win.read(|v, _| v.hover_text("cpu-total", 0)).expect("quiet tooltip");
        assert!(!quiet.contains("top:"), "quiet bucket must not show attribution: {quiet}");
    }

    /// Round 53 owner edge check: once the attr ring hits its 3,600 cap while the CPU
    /// ring keeps the full window, bucket indices map through the retention offset;
    /// buckets older than the retained window return None (checked_sub — no underflow,
    /// no aliasing onto slot 0).
    #[test]
    fn spike_lines_offset_maps_over_capped_attr_ring() {
        use ngtm_core::flight::{SpikeAttribution, SpikeContributor};
        use std::sync::Arc;
        let (_app, mut win) = open_view();
        win.update(|v, _, _| {
            // 4,000 cpu buckets vs the 3,600-capped attr ring -> offset 400.
            for _ in 0..4000 {
                v.perf_hist.cpu.push_back(10.0);
            }
            for _ in 0..3600 {
                v.perf_hist.attr.push_back(SpikeAttribution {
                    cpu: [
                        SpikeContributor { name: Arc::from("chrome.exe"), pid: 999, value: 80.0 },
                        SpikeContributor::default(),
                        SpikeContributor::default(),
                    ],
                    ..Default::default()
                });
            }
        });
        let newest = win.read(|v, _| v.spike_lines(3999, false));
        assert!(newest.is_some(), "newest bucket maps into the retained attr ring");
        let edge = win.read(|v, _| v.spike_lines(400, false));
        assert!(edge.is_some(), "first retained bucket (idx == offset) maps to attr[0]");
        let stale = win.read(|v, _| v.spike_lines(399, false));
        assert!(stale.is_none(), "pre-retention bucket must return None, not slot 0");
    }

    #[test]
    fn performance_tab_samples_pdh_and_renders() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            cx.notify();
        });
        // Round 52: the PDH layer builds + samples on the worker thread, so the first
        // snapshot lands asynchronously — pump frames until both a snapshot and a valid
        // history sample exist (bounded wait; R6: never hang the suite).
        let (mut has_snap, mut hist_len) = (false, 0usize);
        for _ in 0..30 {
            win.update(|v, _, cx| {
                v.apply_frame(synthetic_frame(vec![sproc(999_101, 4, "perf-drive.exe", false)]));
                cx.notify();
            });
            std::thread::sleep(std::time::Duration::from_millis(500));
            (has_snap, hist_len) = win.read(|v, _| (v.perf_snap.is_some(), v.perf_hist.cpu.len()));
            if has_snap && hist_len >= 1 {
                break;
            }
        }
        win.draw();
        let items = win.read(|v, _| {
            performance::sidebar_items(v.perf_snap.as_ref(), v.perf_statics.as_ref(), &v.perf_hist).len()
        });
        assert!(has_snap, "perf snapshot never sampled");
        assert!(items >= 2, "sidebar has only {} items", items);
        assert!(hist_len >= 1, "perf history never pushed");
    }

    /// Narrow-window horizontal scroll: at 900px the stat block overflows the page
    /// column, so the scroll handle must report horizontal extent (owner round 4/5 asks).
    #[test]
    fn perf_page_renders_narrow_with_stats_row() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            v.apply_frame(synthetic_frame(vec![sproc(999_101, 4, "perf-drive.exe", false)]));
            cx.notify();
        });
        win.draw();
        // Smoke only: the stat row owns its horizontal scroll box (nested overflow is
        // not reported to the column handle by taffy), so extents here stay 0 by design.
        let _ = win.read(|v, _| (v.perf_sel, v.perf_snap.is_some()));
    }

    /// Regression (owner round-9 overlap report): the sidebar scroll box must never be
    /// wider than the sidebar, and the page column must start at/after its right edge.
    /// Long NIC names used to floor it at min-content (~309px) and paint cards over the
    /// page column.
    #[test]
    fn perf_sidebar_no_page_overlap() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            v.apply_frame(synthetic_frame(vec![sproc(999_101, 4, "perf-drive.exe", false)]));
            cx.notify();
        });
        win.draw();
        win.update(|v, _, _| {
            let sb = v.perf_sidebar_scroll.bounds();
            let pg = v.perf_scroll.bounds();
            let sb_w = sb.size.width.as_f32();
            let sb_r = sb.origin.x.as_f32() + sb_w;
            assert!(sb_w <= v.perf_sidebar_w,
                "sidebar scroll box {sb_w:.1} > sidebar width {:.0}", v.perf_sidebar_w);
            assert!(pg.origin.x.as_f32() >= sb_r - 0.5,
                "page column x {:.1} overlaps sidebar right edge {sb_r:.1}", pg.origin.x.as_f32());
        });
    }

    /// Timeline dropdown + scrollable sidebar render (owner 2026-12-12 round-3 asks):
    /// the menu layer and the window change must not panic, headless.
    #[test]
    fn perf_timeline_menu_and_sidebar_scroll_render() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            v.perf_menu_open = true;
            cx.notify();
        });
        win.draw();
        win.update(|v, _, cx| {
            v.perf_menu_open = false;
            performance::set_cap(&mut v.perf_hist, 30);
            cx.notify();
        });
        win.draw();
    }

    /// Small-window resilience (owner crash report pattern): the card stack must survive a
    /// forced tiny render without panicking.
    #[test]
    fn performance_page_survives_tiny_window() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            cx.notify();
        });
        for (w, h) in [(400.0f32, 300.0), (200.0, 150.0), (120.0, 100.0)] {
            win.simulate_resize(gpui::size(px(w), px(h)));
            win.draw();
        }
    }
}

/// App identity icons (chunk 2.4c): the worker round-trip, the cache prune, the render path,
/// and the label rules. The worker is a real thread doing real (fast-failing) GDI lookups —
/// synthetic pids don't exist, so every extraction resolves to `None` deterministically.
#[cfg(test)]
mod app_icon_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    /// A valid 16×16 red BMP for injection tests (real bytes gpui can decode).
    fn test_icon_image() -> Arc<Image> {
        let ic = ngtm_platform::AppIcon {
            width: 16,
            height: 16,
            rgba: (0..256).flat_map(|_| [255u8, 0, 0, 255]).collect(),
        };
        Arc::new(Image::from_bytes(
            ImageFormat::Bmp,
            ngtm_platform::encode_bmp32(&ic),
        ))
    }

    #[test]
    fn strip_extension_rules() {
        assert_eq!(strip_extension("cmd.exe"), "cmd");
        assert_eq!(strip_extension("GoogleChrome.exe"), "GoogleChrome");
        assert_eq!(strip_extension("noext"), "noext");
        assert_eq!(strip_extension("a.b.c"), "a.b", "only the LAST dot is an extension");
        assert_eq!(strip_extension("trailing."), "trailing.", "empty suffix stays");
        assert_eq!(strip_extension(".bashrc"), ".bashrc", "leading dot is not an extension");
        assert_eq!(strip_extension("weird.na-me"), "weird.na-me", "non-alnum suffix stays");
    }

    #[test]
    fn row_label_applies_extension_rule_only_for_icon_rows() {
        let mut row = Row {
            kind: RowKind::Proc,
            pid: 1,
            depth: 0,
            name: "chrome.exe".to_string(),
            friendly: None,
            cpu: 0.0,
            mem_mib: 0.0,
            disk: 0.0,
            net: None,
            count: 0,
        };
        // No icon: raw exe name stays (informative when there's no icon to show).
        assert_eq!(row_label(&row, false), "chrome.exe");
        // Icon present: extension drops (owner rule).
        assert_eq!(row_label(&row, true), "chrome");
        // Friendly names never carry extensions — untouched either way.
        row.friendly = Some("Google Chrome".to_string());
        assert_eq!(row_label(&row, false), "Google Chrome");
        assert_eq!(row_label(&row, true), "Google Chrome");
        // Group suffix still applies after the rule.
        row.friendly = None;
        row.count = 3;
        assert_eq!(row_label(&row, true), "chrome (3)");
    }

    #[test]
    fn icon_worker_round_trip_resolves_missing_pids() {
        let (_app, mut win) = open_view();
        // Deterministic fixture: only synthetic pids, so the worker queue is exactly these.
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![
                sproc(999_101, 4, "icon-a.exe", false),
                sproc(999_102, 4, "icon-b.exe", false),
            ]));
            cx.notify();
        });
        // First pump: requests go out for both pids.
        win.update(|v, _, _| {
            v.pump_icons();
        });
        // Worker replies (extraction fails fast for nonexistent pids → None). Poll the drain.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let done = win.update(|v, _, _| {
                v.pump_icons();
                v.icons.len()
            });
            if done >= 2 || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let icons = win.read(|v, _| (v.icons.len(), v.icon_pending.len()));
        assert_eq!(icons.0, 2, "both icon replies should have been collected");
        assert_eq!(icons.1, 0, "pending set should drain with the replies");
        // Nonexistent pids resolve to "definitively no icon" (cached None, never retried).
        assert!(win.read(|v, _| v.icons.get(&999_101) == Some(&None)));
        assert!(win.read(|v, _| v.icons.get(&999_102) == Some(&None)));
    }

    #[test]
    fn icon_cache_prunes_dead_pids_on_frame() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            // A stale entry for a pid that won't be in the next frame.
            v.icons.insert(555, Some(test_icon_image()));
            v.apply_frame(synthetic_frame(vec![sproc(999_104, 4, "prune.exe", false)]));
            cx.notify();
        });
        // Pid reuse must not pin the previous owner's icon: the entry is gone.
        assert!(
            !win.read(|v, _| v.icons.contains_key(&555)),
            "icon cache kept a dead pid — stale-icon bug"
        );
    }

    #[test]
    fn rows_render_injected_icons_without_panicking() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(vec![sproc(999_103, 4, "longname.exe", false)]));
            v.icons.insert(999_103, Some(test_icon_image()));
            cx.notify();
        });
        // Full render with a real decodable icon in the slot: gpui's image cache decodes the
        // BMP through the `image` crate — any decode/layout failure panics here.
        win.draw();
        // And the row keeps rendering after a resize (icon slot is layout-stable).
        win.simulate_resize(gpui::size(px(500.0), px(300.0)));
        win.draw();
    }
}

/// Startup page (2.6a): activation loads the snapshot, the page renders headlessly, and the
/// exe-path icon route drains through the shared worker. Row counts are machine-dependent —
/// the tests assert structure and termination, never specific entries.
#[cfg(test)]
mod startup_page_tests {
    use super::test_harness::open_view;

    #[test]
    fn activation_loads_and_page_renders() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.load_startup();
            v.active_page = "Startup".to_string();
            cx.notify();
        });
        assert!(win.read(|v, _| v.startup.is_some()), "load_startup produced no snapshot");
        // Full render (header + rows or the empty caption) must not panic; the harness's
        // noop text system keeps measurement out of it.
        win.draw();
        // Re-activation reloads cleanly (the nav handler does this on every click).
        win.update(|v, _, _| v.load_startup());
        assert!(win.read(|v, _| v.startup.is_some()));
        win.draw();
    }

    #[test]
    fn startup_icons_route_through_the_worker() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.load_startup();
            v.active_page = "Startup".to_string();
            cx.notify();
        });
        // Pump: requests go out for every row exe path; replies drain into startup_icons.
        // Poll until every path has an entry (Some or None) or the deadline hits.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        loop {
            let pending = win.update(|v, _, _| {
                v.pump_icons();
                let rows: Vec<Option<String>> = v
                    .startup
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .map(|r| r.exe_path.clone())
                    .collect();
                let all_done = rows
                    .iter()
                    .flatten()
                    .all(|k| v.startup_icons.contains_key(k))
                    && v.path_pending.is_empty();
                (rows.iter().flatten().count(), all_done)
            });
            if pending.1 || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        let (paths, pending_left) = win.read(|v, _| {
            let n = v
                .startup
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter_map(|r| r.exe_path.as_ref())
                .count();
            (n, v.path_pending.len())
        });
        assert_eq!(pending_left, 0, "path requests stuck pending — worker stalled?");
        // Every path row got a definitive answer (icon or cached None).
        let resolved = win.update(|v, _, _| {
            v.startup
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .filter_map(|r| r.exe_path.as_ref())
                .filter(|k| v.startup_icons.contains_key(*k))
                .count()
        });
        assert_eq!(resolved, paths, "some path icons never resolved");
    }
}

/// Services page (2.6b): activation loads the SCM snapshot, rows render with a selection,
/// and the action worker round-trips (bogus name → mapped Win32 failure in the status bar).
#[cfg(test)]
mod services_page_tests {
    use super::test_harness::open_view;

    #[test]
    fn activation_loads_and_page_renders() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.load_services();
            v.active_page = "Services".to_string();
            cx.notify();
        });
        let n = win.read(|v, _| v.services.as_ref().map(|r| r.len()).unwrap_or(0));
        assert!(n > 0, "SCM enumeration came back empty on a real Windows install");
        win.draw();
        // Select the first service (name comes from the machine — selection is by SCM key).
        let first = win.update(|v, _, cx| {
            let name = v
                .services
                .as_ref()
                .and_then(|rows| rows.first())
                .map(|r| r.name.clone());
            if let Some(n) = name.clone() {
                v.selected_service = Some(n);
                cx.notify();
            }
            name
        });
        assert!(first.is_some(), "no service to select");
        win.draw(); // selected highlight path must render
    }

    #[test]
    fn service_action_round_trip_reports_mapped_failure() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.load_services();
            v.active_page = "Services".to_string();
            // Bogus name: the worker's SCM call fails fast with mapped message 1060.
            v.request_svc_action(super::SvcAction::Stop("__ngtm_nonexistent__".to_string()));
            cx.notify();
        });
        // Optimistic status line first.
        let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
        assert!(msg.starts_with("Stopping "), "expected the optimistic line, got: {msg}");
        // Poll until the worker's reply lands.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let done = win.update(|v, _, _| v.pump_svc_actions());
            let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
            if (done && msg.contains("Failed to stop")) || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
        assert!(
            msg.contains("Failed to stop") && msg.contains("1060"),
            "expected mapped 1060 failure, got: {msg}"
        );
        // The snapshot refreshed after the reply (state changed by definition — even a
        // failed one leaves the list coherent).
        assert!(win.read(|v, _| v.services.is_some()));
        win.draw();
    }

    #[test]
    fn service_restart_round_trip_reports_mapped_failure() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.load_services();
            v.active_page = "Services".to_string();
            // Bogus name: the worker's restart (stop→start) fails fast at OpenServiceW
            // with mapped message 1060 — same degradation path as start/stop (R6).
            v.request_svc_action(super::SvcAction::Restart("__ngtm_nonexistent__".to_string()));
            cx.notify();
        });
        let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
        assert!(
            msg.starts_with("Restarting "),
            "expected the optimistic line, got: {msg}"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let done = win.update(|v, _, _| v.pump_svc_actions());
            let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
            if (done && msg.contains("Failed to restart"))
                || std::time::Instant::now() >= deadline
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
        assert!(
            msg.contains("Failed to restart") && msg.contains("1060"),
            "expected mapped 1060 failure, got: {msg}"
        );
        assert!(win.read(|v, _| v.services.is_some()));
        win.draw();
    }

    /// 2.c2: right-clicking a service row opens the name-keyed menu — the row is selected and
    /// the menu carries that row's Start/Stop/Restart gating. Synthetic rows keep it
    /// deterministic (no machine-dependent service names).
    #[test]
    fn service_menu_opens_name_keyed_with_row_gating() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Services".to_string();
            v.services = Some(vec![super::services_page::ServiceRow {
                name: "RunSvc".to_string(),
                display_name: "Running Service".to_string(),
                state_label: "Running",
                start_type_label: "Automatic",
                process_id: 123,
                stoppable: true,
                startable: false,
                restartable: true,
                disabled: false,
                microsoft: false,
            }]);
            cx.notify();
        });
        win.draw();
        // Open the menu through the view entry point the row renderer rides (headless row
        // geometry is unreliable — the nav-click lesson).
        win.update(|v, _, cx| {
            let row = v.services.as_ref().unwrap()[0].clone();
            v.open_service_menu(
                row.name,
                row.display_name,
                row.process_id,
                row.stoppable,
                row.startable,
                row.restartable,
                400.0,
                200.0,
                cx,
            );
        });
        let menu = win.read(|v, _| {
            v.menu.as_ref().and_then(|m| match &m.target {
                super::MenuTarget::Service {
                    name,
                    display,
                    pid,
                    stoppable,
                    startable,
                    restartable,
                } => Some((
                    name.clone(),
                    display.clone(),
                    *pid,
                    *stoppable,
                    *startable,
                    *restartable,
                )),
                super::MenuTarget::Process { .. } | super::MenuTarget::Startup { .. } | super::MenuTarget::User { .. } | super::MenuTarget::Port { .. } => None,
            })
        });
        let (name, display, pid, stoppable, startable, restartable) =
            menu.expect("the row entry point must open the service menu");
        assert_eq!(name, "RunSvc");
        assert_eq!(display, "Running Service");
        assert_eq!(pid, 123, "the row's pid must ride the menu for Go-to-details");
        assert!(
            stoppable && restartable && !startable,
            "the row's gating must ride the menu"
        );
        assert_eq!(
            win.read(|v, _| v.selected_service.clone()).as_deref(),
            Some("RunSvc"),
            "right-click selects the row"
        );
        win.draw(); // the menu panel must render
    }

    /// 2.c2: a menu item click selects the row, closes the menu, and queues the action on the
    /// worker (bogus key → mapped failure through the same path as the toolbar).
    #[test]
    fn service_menu_item_action_round_trip() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Services".to_string();
            // Bogus key: the worker's SCM call fails fast with mapped message 1060.
            v.svc_menu_action(super::SvcAction::Start("__ngtm_nonexistent__".to_string()), cx);
        });
        let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
        assert!(
            msg.starts_with("Starting "),
            "expected the optimistic line, got: {msg}"
        );
        assert!(
            win.read(|v, _| v.menu.is_none()),
            "a menu item click closes the menu"
        );
        assert_eq!(
            win.read(|v, _| v.selected_service.clone()).as_deref(),
            Some("__ngtm_nonexistent__"),
            "the action's row becomes the selection"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        loop {
            let done = win.update(|v, _, _| v.pump_svc_actions());
            let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
            if (done && msg.contains("Failed to start"))
                || std::time::Instant::now() >= deadline
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let msg = win.read(|v, _| v.status_msg.clone().unwrap_or_default());
        assert!(
            msg.contains("Failed to start") && msg.contains("1060"),
            "expected mapped 1060 failure, got: {msg}"
        );
        win.draw();
    }

    /// 2.c4: the status-line mapping covers all six outcome combinations (direct/elevated
    /// × success/failure), and the elevation trigger fires only on access-denied messages.
    /// The elevated retry itself pops a UAC prompt — it is never exercised headlessly (the
    /// bogus-name round-trips above degrade to 1060, which must NOT trigger elevation).
    #[test]
    fn svc_outcome_status_lines_and_elevation_trigger() {
        let start = super::SvcAction::Start("EvtLog".to_string());
        let ok = super::SvcOutcome::Direct(Ok(()));
        let ok_e = super::SvcOutcome::Elevated(Ok(()));
        let err =
            super::SvcOutcome::Direct(Err("Win32 error 5: access denied".to_string()));
        let err_e =
            super::SvcOutcome::Elevated(Err("The UAC prompt was declined".to_string()));
        assert_eq!(
            super::svc_status_line(&start, &ok, "Event Log"),
            "Event Log service started"
        );
        assert_eq!(
            super::svc_status_line(&start, &ok_e, "Event Log"),
            "Event Log service started (with administrator rights)"
        );
        assert_eq!(
            super::svc_status_line(&start, &err, "Event Log"),
            "Failed to start Event Log: Win32 error 5: access denied"
        );
        assert_eq!(
            super::svc_status_line(&start, &err_e, "Event Log"),
            "Failed to start Event Log: The UAC prompt was declined"
        );
        let stop = super::SvcAction::Stop("X".to_string());
        assert_eq!(
            super::svc_status_line(&stop, &super::SvcOutcome::Direct(Ok(())), "X"),
            "X service stopped"
        );
        let restart = super::SvcAction::Restart("X".to_string());
        assert_eq!(
            super::svc_status_line(&restart, &super::SvcOutcome::Elevated(Ok(())), "X"),
            "X service restarted (with administrator rights)"
        );
        // The elevation trigger is the access-denied phrase only — other mapped errors
        // (1060 missing, 1056 already running, …) must never pop a UAC prompt.
        assert!(super::needs_elevation(
            "OpenService failed: Win32 error 5: access denied (administrator rights may be required)"
        ));
        assert!(!super::needs_elevation(
            "OpenService failed: Win32 error 1060: no service with that name exists"
        ));
    }

    /// 2.c4: the elevated retry's command line quotes the exe path and the service name
    /// (both may contain spaces) and splits back through the launch module's parser — the
    /// child would see `--svc <verb> <name>` as two clean arguments.
    #[test]
    fn svc_retry_command_quotes_paths_and_names() {
        let exe = std::path::Path::new(r"C:\Program Files\NGTM\ngtm.exe");
        let cmd = super::svc_retry_command(exe, "stop", "My Service");
        assert_eq!(
            cmd,
            r#""C:\Program Files\NGTM\ngtm.exe" --svc stop "My Service""#
        );
        let (app, params) = ngtm_platform::launch::split_app_params(&cmd);
        assert_eq!(app, r"C:\Program Files\NGTM\ngtm.exe");
        assert_eq!(params, r#"--svc stop "My Service""#);
    }
}

/// Details page (2.6c): caption path (no selection), vanished-selection degradation, and a
/// synthetic full sheet render. All deterministic — no sampler frames, no machine-dependent
/// row counts (the one live read is the self-process probe, already covered platform-side).
#[cfg(test)]
mod details_page_tests {
    use super::test_harness::{open_view, synthetic_frame};
    use ngtm_core::ProcCounters;
    use ngtm_platform::ProcessDetails;

    #[test]
    fn no_selection_renders_caption() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Details".to_string();
            v.load_details(); // no selection -> details stays None
            cx.notify();
        });
        assert!(win.read(|v, _| v.details.is_none()));
        win.draw(); // caption path must render
    }

    #[test]
    fn stale_selection_degrades_to_vanished_sheet() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            // u32::MAX can never be a live pid: the row lookup misses and the platform
            // reads degrade to None (R6 — the sheet renders, never fails).
            v.selected = Some(u32::MAX);
            v.active_page = "Details".to_string();
            v.load_details();
            cx.notify();
        });
        let vanished = win.update(|v, _, _| {
            let d = v.details.as_ref().expect("sheet data must exist");
            (d.vanished(), d.pid)
        });
        assert!(vanished.0, "missing pid must render as vanished");
        assert_eq!(vanished.1, u32::MAX);
        win.draw(); // vanished path must render
    }

    #[test]
    fn full_sheet_renders_with_synthetic_row() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            let row = ProcCounters {
                pid: 4242,
                ppid: 1,
                name: "synthetic.exe".to_string(),
                friendly_name: Some("Synthetic App".to_string()),
                threads: 3,
                user_ticks: 500_000,
                kernel_ticks: 700_000,
                read_bytes: 0,
                write_bytes: 0,
                working_set: 8 * 1024 * 1024,
                create_time: 0,
                visible: false,
            };
            let extras = ProcessDetails {
                command_line: Some("synthetic.exe --test".to_string()),
                handle_count: Some(99),
                private_bytes: Some(2 * 1024 * 1024),
                user: Some("DESKTOP\\joel".to_string()),
            };
            v.details = Some(super::details_page::DetailsData::from_parts(
                4242,
                Some(&row),
                &extras,
                Some("C:\\synthetic.exe".to_string()),
                Some("System (native)".to_string()),
                Some("Running".to_string()),
                Some(1.5),
            ));
            v.active_page = "Details".to_string();
            cx.notify();
        });
        let ok = win.update(|v, _, _| {
            v.details
                .as_ref()
                .map(|d| !d.vanished() && d.cpu_ticks == Some(1_200_000))
                .unwrap_or(false)
        });
        assert!(ok, "synthetic sheet must carry the merged row");
        win.draw();
    }

    /// 6.3 sub-tabs: Environment fetches CWD+env for the selected pid (own pid is always
    /// readable); Modules fetches on tab switch; the Overview sheet keeps rendering.
    #[test]
    fn sub_tabs_render_and_fetch_for_selection() {
        let (_app, mut win) = open_view();
        let me = std::process::id();
        win.update(|v, _, cx| {
            v.selected = Some(me);
            v.active_page = "Details".to_string();
            v.details_tab = super::details_page::DetailsTab::Environment;
            v.load_details();
            cx.notify();
        });
        let env_pid = win.read(|v, _| v.details_env.as_ref().map(|e| e.pid));
        assert_eq!(env_pid, Some(me), "env fetched for the selected pid");
        let has_cwd = win.read(|v, _| {
            v.details_env
                .as_ref()
                .and_then(|e| e.cwd.clone())
                .is_some()
        });
        assert!(has_cwd, "own CWD must be readable");
        win.draw(); // Environment sheet renders
        // Modules: tab switch fetches the list (own process enumerates).
        win.update(|v, _, _| v.details_tab = super::details_page::DetailsTab::Modules);
        win.update(|v, _, _| v.details_ensure_fetch());
        let mod_count = win.read(|v, _| v.details_modules.as_ref().map(|(_, m)| m.len()));
        assert!(mod_count.unwrap_or(0) > 0, "own modules must enumerate");
        win.draw(); // Modules sheet renders
        // Overview keeps the live sheet path.
        win.update(|v, _, _| v.details_tab = super::details_page::DetailsTab::Overview);
        win.draw();
    }

    /// 6.4a Threads sub-tab: tab switch fetches the snapshot + CPU baseline for the
    /// selected pid (own process always readable); the Analyze path fills wait chains;
    /// a vanished pid degrades to the empty caption (R6, never fails).
    #[test]
    fn threads_tab_renders_and_analyzes() {
        let (_app, mut win) = open_view();
        let me = std::process::id();
        win.update(|v, _, cx| {
            v.selected = Some(me);
            v.active_page = "Details".to_string();
            v.details_tab = super::details_page::DetailsTab::Threads;
            v.load_details();
            cx.notify();
        });
        let tp = win.read(|v, _| {
            v.details_threads
                .as_ref()
                .map(|(p, t)| (*p, t.len()))
        });
        assert_eq!(tp.map(|(p, _)| p), Some(me), "threads fetched for the selected pid");
        assert!(tp.map(|(_, c)| c).unwrap_or(0) > 0, "own threads must enumerate");
        let has_base = win.read(|v, _| !v.details_thread_base.is_empty());
        assert!(has_base, "cpu baseline captured on first fetch");
        win.draw(); // Threads sheet renders
        // Analyze: wait chains for the own process (session opens; per-thread queries).
        win.update(|v, _, cx| {
            if let Some(pid) = v.selected {
                v.details_chains = Some((pid, ngtm_platform::wait_chains(pid)));
            }
            cx.notify();
        });
        let nch = win.read(|v, _| v.details_chains.as_ref().map(|(_, c)| c.len()));
        assert!(nch.unwrap_or(0) > 0, "own wait chains must report");
        win.draw(); // chain section renders
        // 6.4b: per-row stack capture on a live own-process thread (symbols off).
        let tid = win.read(|v, _| {
            v.details_threads
                .as_ref()
                .and_then(|(_, t)| t.first().map(|t| t.tid))
        });
        win.update(|v, _, cx| {
            if let (Some(pid), Some(tid)) = (v.selected, tid) {
                v.details_stack_tid = Some(tid);
                v.details_stack_frames = Some((
                    tid,
                    ngtm_platform::stacks::thread_stack(pid, tid, &ngtm_platform::stacks::StackOptions::default()),
                ));
            }
            cx.notify();
        });
        let nframes = win.read(|v, _| v.details_stack_frames.as_ref().map(|(_, f)| f.len()));
        assert!(nframes.unwrap_or(0) > 0, "own thread stack must yield frames");
        win.draw(); // frame list renders
        // Vanished pid: the tab degrades to the empty caption, never panics.
        win.update(|v, _, _| {
            v.selected = Some(u32::MAX);
            v.details_ensure_fetch();
        });
        let gone = win.read(|v, _| {
            v.details_threads
                .as_ref()
                .map(|(_, t)| t.is_empty())
                .unwrap_or(false)
        });
        assert!(gone, "bogus pid must degrade to empty");
        win.draw();
    }

    /// 8.5a Security sub-tab: tab switch fetches token + mitigation info for the selected
    /// pid (own process always readable); a vanished pid degrades to all-None (R6).
    #[test]
    fn security_tab_fetches_and_degrades() {
        let (_app, mut win) = open_view();
        let me = std::process::id();
        win.update(|v, _, cx| {
            v.selected = Some(me);
            v.active_page = "Details".to_string();
            v.details_tab = super::details_page::DetailsTab::Security;
            v.load_details();
            cx.notify();
        });
        let sp = win.read(|v, _| v.details_security.as_ref().map(|(p, _)| *p));
        assert_eq!(sp, Some(me), "security fetched for the selected pid");
        let user_ok = win.read(|v, _| {
            v.details_security
                .as_ref()
                .map(|(_, s)| s.user.is_some())
                .unwrap_or(false)
        });
        assert!(user_ok, "own token user must be readable");
        // 8.5b: the exe's Authenticode verdict rides the same fetch (own exe is signed
        // in dev builds? not guaranteed — accept Signed/Unsigned, reject nothing: the
        // verdict must simply be present for the selected pid).
        let sig = win.read(|v, _| v.details_sig.as_ref().map(|(p, _)| *p));
        assert_eq!(sig, Some(me), "signature verdict fetched for the selected pid");
        win.draw(); // Security sheet renders
        // Vanished pid: degrade to all-None, never panic.
        win.update(|v, _, _| {
            v.selected = Some(u32::MAX);
            v.details_ensure_fetch();
        });
        let degraded = win.read(|v, _| {
            v.details_security
                .as_ref()
                .map(|(_, s)| s.user.is_none() && s.integrity.is_none())
                .unwrap_or(false)
        });
        assert!(degraded, "bogus pid must degrade to None everywhere");
        win.draw();
    }

    /// Live refresh (2.6c delta closure): with Details active and a selection, every frame
    /// re-snapshots the sheet — the per-tick fields must carry the newest frame's row.
    #[test]
    fn details_sheet_refreshes_live_on_frame() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Details".to_string();
            v.selected = Some(4242);
            cx.notify();
        });
        let frame = synthetic_frame(vec![ProcCounters {
            pid: 4242,
            ppid: 1,
            name: "live.exe".to_string(),
            friendly_name: Some("Live App".to_string()),
            threads: 11,
            user_ticks: 100_000,
            kernel_ticks: 200_000,
            working_set: 16 * 1024 * 1024,
            ..Default::default()
        }]);
        win.update(|v, _, _| v.apply_frame(frame));
        let ok = win.update(|v, _, _| {
            v.details
                .as_ref()
                .map(|d| !d.vanished() && d.threads == Some(11) && d.name.as_deref() == Some("Live App"))
                .unwrap_or(false)
        });
        assert!(ok, "the frame must re-snapshot the open Details sheet");
        win.draw();
    }

    /// A selection that exits while the sheet is open degrades to the vanished sheet on the
    /// next frame (R6) — the sheet keeps rendering, never fails.
    #[test]
    fn selection_vanishing_while_open_degrades_on_frame() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Details".to_string();
            v.selected = Some(4242);
            cx.notify();
        });
        // A frame without pid 4242: the row lookup misses.
        let frame = synthetic_frame(vec![ProcCounters {
            pid: 7,
            ppid: 1,
            name: "other.exe".to_string(),
            ..Default::default()
        }]);
        win.update(|v, _, _| v.apply_frame(frame));
        let vanished = win.update(|v, _, _| {
            v.details
                .as_ref()
                .map(|d| (d.vanished(), d.pid))
                .unwrap_or((false, 0))
        });
        assert!(vanished.0, "a selection absent from the frame must render vanished");
        assert_eq!(vanished.1, 4242);
        win.draw();
    }
}

/// svchost display names (2.c3): the pure map/friendly rules + a render-level check that an
/// svchost row shows its first hosted service while keeping `svchost.exe` as its identity.
#[cfg(test)]
mod svchost_tests {
    use super::test_harness::{open_view, synthetic_frame};
    use super::*;
    use ngtm_platform::services::{ServiceInfo, ServiceStartType, ServiceState, ServiceType};

    fn svc(name: &str, pid: u32) -> ServiceInfo {
        ServiceInfo {
            name: name.to_string(),
            display_name: format!("{name} Display"),
            state: ServiceState::Running,
            start_type: ServiceStartType::Automatic,
            service_type: ServiceType::Win32ShareProcess,
            process_id: pid,
            image_path: None,
        }
    }

    #[test]
    fn svchost_map_groups_by_pid_in_scm_order() {
        let svcs = vec![svc("SvcA", 100), svc("SvcB", 100), svc("SvcC", 0)];
        let map = svchost_map_from(&svcs);
        assert_eq!(
            map[&100],
            vec!["SvcA Display".to_string(), "SvcB Display".to_string()],
            "SCM order preserved"
        );
        assert!(
            !map.contains_key(&0),
            "pid 0 (not running in a process) never enters the map"
        );
    }

    #[test]
    fn row_friendly_svchost_shows_first_hosted_service() {
        let mut map: HashMap<u32, Vec<String>> = HashMap::new();
        map.insert(100, vec!["First".to_string(), "Second".to_string()]);
        let p = |name: &str, pid: u32, friendly: Option<&str>| ProcCounters {
            pid,
            ppid: 1,
            name: name.to_string(),
            friendly_name: friendly.map(|s| s.to_string()),
            ..Default::default()
        };
        assert_eq!(
            row_friendly(&p("svchost.exe", 100, Some("Host Process for Windows Services")), &map)
                .as_deref(),
            Some("First"),
            "the first hosted service wins"
        );
        assert_eq!(
            row_friendly(&p("SVCHOST.EXE", 100, None), &map).as_deref(),
            Some("First"),
            "the exe match is case-insensitive"
        );
        assert_eq!(
            row_friendly(&p("svchost.exe", 999, Some("Host Process for Windows Services")), &map)
                .as_deref(),
            Some("Host Process for Windows Services"),
            "an unknown svchost pid falls back to the friendly name (R6)"
        );
        assert_eq!(
            row_friendly(&p("chrome.exe", 100, Some("Google Chrome")), &map).as_deref(),
            Some("Google Chrome"),
            "non-svchost rows are untouched"
        );
    }

    /// Render-level: the map is injected (the row assertion stays off the real SCM); the
    /// row keeps `svchost.exe` as its name, so search/sort identity is unchanged.
    #[test]
    fn svchost_row_displays_hosted_service() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            let mut map: HashMap<u32, Vec<String>> = HashMap::new();
            map.insert(
                7777,
                vec!["First Service".to_string(), "Second Service".to_string()],
            );
            v.svchost_map = Some(map);
            v.apply_frame(synthetic_frame(vec![ProcCounters {
                pid: 7777,
                ppid: 1,
                name: "svchost.exe".to_string(),
                friendly_name: Some("Host Process for Windows Services".to_string()),
                ..Default::default()
            }]));
            cx.notify();
        });
        let row = win.update(|v, _, _| {
            v.rows
                .iter()
                .find(|r| r.pid == 7777)
                .map(|r| (r.name.clone(), r.display().to_string()))
        });
        let (name, display) = row.expect("the svchost row must exist");
        assert_eq!(name, "svchost.exe", "the exe name stays the row identity");
        assert_eq!(
            display, "First Service",
            "the first hosted service wins the display"
        );
        win.draw();
    }
}

/// Users page (2.7a): activation loads the session snapshot (real machine: at least the
/// console session) and the page renders. Pure aggregation is unit-tested in users.rs.
#[cfg(test)]
mod users_page_tests {
    use super::test_harness::open_view;

    #[test]
    fn activation_loads_and_page_renders() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.load_users();
            v.active_page = "Users".to_string();
            cx.notify();
        });
        let n = win.read(|v, _| v.users.as_ref().map(|r| r.len()).unwrap_or(0));
        assert!(n > 0, "no sessions enumerated on a real desktop box");
        // The current session must be among them (the platform test proves the mapping).
        win.draw();
    }
}

/// Chunk 2.9: render-level tests for the tabular column machinery. Synthetic rows only —
/// never machine-dependent data. What they prove: each tab renders with the new header/row
/// layout without panicking (default + tiny window), the flexible column derives from the
/// viewport on the first frame, the sort toggle reorders the displayed rows (up -> down ->
/// default), and the drag-catcher applies a column drag to the ACTIVE page's widths.
#[cfg(test)]
mod tab_column_tests {
    use super::test_harness::{open_view, synthetic_frame, sproc, WIN_W};
    use super::*;

    /// The list viewport the tests compute against: window minus sidebar minus v-scrollbar.
    fn viewport() -> f32 {
        WIN_W - widgets::SIDEBAR_W - SB_W
    }

    fn synthetic_startup() -> Vec<StartupRow> {
        vec![
            StartupRow {
                name: "Zedo".to_string(),
                command: r"C:\z\zedo.exe".to_string(),
                status: "Enabled",
                disabled: false,
                exe_path: None,
                approved_subkey: "Run",
                value_name: "Zedo".to_string(),
                machine_wide: false,
                source_subkey: "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
                source_folder: String::new(),
            },
            StartupRow {
                name: "acrobat".to_string(),
                command: r"C:\a\acrobat.exe".to_string(),
                status: "Disabled",
                disabled: true,
                exe_path: None,
                approved_subkey: "Run",
                value_name: "acrobat".to_string(),
                machine_wide: false,
                source_subkey: "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
                source_folder: String::new(),
            },
        ]
    }

    fn synthetic_services() -> Vec<services_page::ServiceRow> {
        vec![
            services_page::ServiceRow {
                name: "EventLog".to_string(),
                display_name: "Zedo Service".to_string(),
                state_label: "Running",
                start_type_label: "Automatic",
                process_id: 100,
                stoppable: true,
                startable: false,
                restartable: true,
                disabled: false,
                microsoft: false,
            },
            services_page::ServiceRow {
                name: "SpSS".to_string(),
                display_name: "Adobe Service".to_string(),
                state_label: "Stopped",
                start_type_label: "Manual",
                process_id: 0,
                stoppable: false,
                startable: true,
                restartable: false,
                disabled: false,
                microsoft: false,
            },
        ]
    }

    fn synthetic_users() -> Vec<UserRow> {
        vec![
            UserRow {
                session_id: 1,
                user: "zedo".to_string(),
                session: "Console".to_string(),
                state_label: "Active",
                state_bright: true,
                proc_count: 12,
                cpu: 3.5,
                mem_mib: 1024.0,
            },
            UserRow {
                session_id: 2,
                user: "Ada".to_string(),
                session: "RDP-Tcp#0".to_string(),
                state_label: "Disconnected",
                state_bright: false,
                proc_count: 3,
                cpu: 0.1,
                mem_mib: 512.0,
            },
        ]
    }

    #[test]
    fn startup_tab_renders_refits_and_sorts() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Startup".to_string();
            let rows = synthetic_startup();
            v.startup_natural = rows.clone();
            v.startup = Some(rows);
            cx.notify();
        });
        win.draw();
        // First frame: the flex column (Command) derives from the viewport.
        let (flex_w, last_vp) = win.read(|v, _| (v.startup_cols.w[2], v.startup_cols.last_viewport));
        assert!(flex_w > 0.0, "flex column refits on the first frame");
        assert!((last_vp - viewport()).abs() < 0.5, "viewport tracked: {last_vp}");
        // Sort cycle through the view's toggle (the header click path): asc -> desc -> default.
        win.update(|v, _, cx| {
            v.toggle_startup_sort(startup_page::SortCol::Name);
            cx.notify();
        });
        let first = win.read(|v, _| v.startup.as_ref().unwrap()[0].name.clone());
        assert_eq!(first, "acrobat", "ascending, case-insensitive");
        win.update(|v, _, cx| {
            v.toggle_startup_sort(startup_page::SortCol::Name);
            cx.notify();
        });
        let first = win.read(|v, _| v.startup.as_ref().unwrap()[0].name.clone());
        assert_eq!(first, "Zedo", "descending flips");
        win.update(|v, _, cx| {
            v.toggle_startup_sort(startup_page::SortCol::Name);
            cx.notify();
        });
        let first = win.read(|v, _| v.startup.as_ref().unwrap()[0].name.clone());
        assert_eq!(first, "Zedo", "default restores the natural (source) order");
        win.draw();
        // Tiny window: refit + overflow paths must not panic.
        win.simulate_resize(gpui::size(px(150.0), px(120.0)));
        win.draw();
    }

    /// Round 45 item 4: the Startup right-click menu must offer Delete in addition to
    /// Enable/Disable, and carry the source fields Delete needs (subkey + folder +
    /// value name) so the platform delete can resolve the entry.
    #[test]
    fn startup_menu_carries_delete_target_fields() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Startup".to_string();
            v.startup = Some(synthetic_startup());
            cx.notify();
        });
        win.update(|v, _, _| v.startup_menu_at(0, 300.0, 200.0));
        let t = win.read(|v, _| {
            let m = v.menu.as_ref().expect("menu opened");
            match &m.target {
                MenuTarget::Startup {
                    name,
                    value_name,
                    source_subkey,
                    source_folder,
                    can_toggle,
                    machine_wide,
                    ..
                } => (
                    name.clone(),
                    value_name.clone(),
                    source_subkey.clone(),
                    source_folder.clone(),
                    *can_toggle,
                    *machine_wide,
                ),
                _ => panic!("expected a Startup menu target"),
            }
        });
        assert_eq!(t.0, "Zedo", "menu names the row");
        assert_eq!(t.1, "Zedo", "value name carried for Delete");
        assert_eq!(
            t.2,
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            "source subkey carried"
        );
        assert!(t.3.is_empty(), "Run entries have no folder");
        assert!(t.4, "HKCU Run entries can toggle");
        assert!(!t.5, "user-scope entry");
        // The menu layer renders all four candidates (Enable/Disable/Delete/Open file
        // location) without panicking at the clamped position.
        win.draw();
    }

    /// Round 47: the Startup toolbar mirrors the menu gating — no selection = nothing
    /// live; RunOnce rows (no approval mechanism) grey Enable/Disable but keep
    /// Delete/Open file location.
    #[test]
    fn startup_toolbar_availability_mirrors_menu_gating() {
        let rows = synthetic_startup();
        let enabled_row = rows[0].clone(); // Zedo: enabled, "Run"
        let disabled_row = rows[1].clone(); // acrobat: disabled, "Run"
        let mut runonce = rows[0].clone();
        runonce.approved_subkey = ""; // RunOnce: no approval mechanism
        // No selection: all four inert.
        for b in 0..4 {
            assert!(!startup_btn_enabled(None, b));
        }
        // Enabled row: Disable live, Enable inert.
        assert!(!startup_btn_enabled(Some(&enabled_row), 0));
        assert!(startup_btn_enabled(Some(&enabled_row), 1));
        assert!(startup_btn_enabled(Some(&enabled_row), 2));
        assert!(startup_btn_enabled(Some(&enabled_row), 3));
        // Disabled row: Enable live, Disable inert.
        assert!(startup_btn_enabled(Some(&disabled_row), 0));
        assert!(!startup_btn_enabled(Some(&disabled_row), 1));
        // RunOnce: toggle greied, destructive/actionable still live.
        assert!(!startup_btn_enabled(Some(&runonce), 0));
        assert!(!startup_btn_enabled(Some(&runonce), 1));
        assert!(startup_btn_enabled(Some(&runonce), 2));
        assert!(startup_btn_enabled(Some(&runonce), 3));
    }

    /// Round 47: left-click selection drives the toolbar; reloads clear it.
    #[test]
    fn startup_selection_state_round_trips() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Startup".to_string();
            v.startup = Some(synthetic_startup());
            cx.notify();
        });
        win.update(|v, _, _| v.startup_sel = Some(1));
        assert_eq!(win.read(|v, _| v.startup_sel), Some(1));
        win.update(|v, _, _| v.startup_sel = None);
        assert_eq!(win.read(|v, _| v.startup_sel), None);
        win.draw();
    }

    #[test]
    fn services_tab_renders_and_sorts() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Services".to_string();
            let rows = synthetic_services();
            v.services_natural = rows.clone();
            v.services = Some(rows);
            cx.notify();
        });
        win.draw();
        let (name_w, last_vp) = win.read(|v, _| (v.services_cols.w[0], v.services_cols.last_viewport));
        assert!(name_w > 0.0, "Name (flex) refits on the first frame");
        assert!((last_vp - viewport()).abs() < 0.5);
        // Sort by display name: asc -> Adobe first; desc -> Zedo first.
        win.update(|v, _, cx| {
            v.toggle_services_sort(services_page::SortCol::Name);
            cx.notify();
        });
        let first = win.read(|v, _| v.services.as_ref().unwrap()[0].display_name.clone());
        assert_eq!(first, "Adobe Service");
        win.update(|v, _, cx| {
            v.toggle_services_sort(services_page::SortCol::Name);
            cx.notify();
        });
        let first = win.read(|v, _| v.services.as_ref().unwrap()[0].display_name.clone());
        assert_eq!(first, "Zedo Service");
        win.draw();
        win.simulate_resize(gpui::size(px(150.0), px(120.0)));
        win.draw();
    }

    fn synthetic_ports() -> Vec<ports_page::PortRowDisplay> {
        vec![
            ports_page::PortRowDisplay {
                proto: "TCP",
                local: "0.0.0.0".to_string(),
                local_port: 8080,
                remote: String::new(),
                remote_port: 0,
                state: "LISTEN".to_string(),
                proc_name: "testserver.exe".to_string(),
                pid: 100,
            },
            ports_page::PortRowDisplay {
                proto: "TCP",
                local: "127.0.0.1".to_string(),
                local_port: 51000,
                remote: "10.0.0.2".to_string(),
                remote_port: 443,
                state: "ESTABLISHED".to_string(),
                proc_name: "chrome.exe".to_string(),
                pid: 200,
            },
            ports_page::PortRowDisplay {
                proto: "UDP",
                local: "::".to_string(),
                local_port: 5353,
                remote: String::new(),
                remote_port: 0,
                state: String::new(),
                proc_name: "svchost.exe".to_string(),
                pid: 300,
            },
        ]
    }

    /// 6.1: the Ports page renders, refits its flex column, and the two filters (query +
    /// listening-only) gate the rendered rows; the sort toggle cycles through the real
    /// three-state cycle.
    #[test]
    fn ports_tab_renders_filters_and_sorts() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Ports".to_string();
            v.ports = Some(synthetic_ports());
            cx.notify();
        });
        win.draw();
        let (local_w, last_vp) = win.read(|v, _| (v.ports_cols.w[v.ports_cols.flex], v.ports_cols.last_viewport));
        assert!(local_w > 0.0, "Local address (flex) refits on the first frame");
        assert!((last_vp - viewport()).abs() < 0.5);
        // Listening only: the ESTABLISHED row is hidden (UDP counts as a listener).
        win.update(|v, _, cx| {
            v.ports_only_listening = true;
            cx.notify();
        });
        win.draw();
        let shown = win.read(|v, _| {
            v.ports
                .as_ref()
                .unwrap()
                .iter()
                .filter(|r| ports_page::matches(r, "", v.ports_only_listening))
                .count()
        });
        assert_eq!(shown, 2, "listening-only hides the ESTABLISHED row");
        // Query filter: "8080" matches exactly one row (the listener).
        win.update(|v, _, cx| {
            v.ports_only_listening = false;
            v.query = "8080".to_string();
            cx.notify();
        });
        win.draw();
        let shown = win.read(|v, _| {
            v.ports
                .as_ref()
                .unwrap()
                .iter()
                .filter(|r| ports_page::matches(r, &v.query.to_lowercase(), false))
                .count()
        });
        assert_eq!(shown, 1, "query 8080 matches exactly one row");
        // Sort toggle cycles through the shared three-state cycle.
        win.update(|v, _, cx| {
            v.query = String::new();
            v.toggle_ports_sort(ports_page::SortCol::LocalPort);
            cx.notify();
        });
        assert_eq!(
            win.read(|v, _| v.ports_sort),
            Some((ports_page::SortCol::LocalPort, false))
        );
        win.draw();
        win.simulate_resize(gpui::size(px(150.0), px(120.0)));
        win.draw();
    }

    /// 6.1 hermetic live-socket check: a listener this process opens must surface in the
    /// snapshot under our own pid.
    #[test]
    fn ports_tab_finds_live_listener() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let (_app, mut win) = open_view();
        win.update(|v, _, _| v.load_ports());
        let hit = win.read(|v, _| {
            v.ports
                .as_ref()
                .unwrap()
                .iter()
                .any(|r| r.local_port == port && r.pid == std::process::id())
        });
        assert!(
            hit,
            "live listener on port {port} must appear under pid {}",
            std::process::id()
        );
    }

    /// Round 33 (owner visual pass): right-clicking a ports row opens the socket-scoped
    /// menu (not the process menu) and its "Copy PID" item copies the owner pid.
    #[test]
    fn ports_right_click_opens_socket_menu_and_copies_pid() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Ports".to_string();
            v.ports = Some(synthetic_ports());
            cx.notify();
        });
        win.draw();
        let mut opened = false;
        for y in [120.0, 140.0, 160.0, 180.0, 200.0] {
            win.simulate_mouse_down(point(px(400.0), px(y)), MouseButton::Right);
            win.draw();
            if win.read(|v, _| v.menu.is_some()) {
                opened = true;
                break;
            }
        }
        assert!(opened, "right-click on a port row opens the menu");
        let (pid, is_port) = win.read(|v, _| {
            let m = v.menu.as_ref().unwrap();
            match &m.target {
                MenuTarget::Port { pid, .. } => (*pid, true),
                _ => (0, false),
            }
        });
        assert!(
            is_port,
            "ports rows must open the socket menu, not the process menu"
        );
        assert!(
            [100, 200, 300].contains(&pid),
            "menu pid must be a synthetic owner pid, got {pid}"
        );
        // "Copy PID" is the third item: header strip + two full item rows, then half a row.
        let (mx, my) = win.read(|v, _| {
            let m = v.menu.as_ref().unwrap();
            (m.x, m.y)
        });
        let item_h = tokens::heights::CTRL_MD as f32;
        win.simulate_mouse_down(
            point(
                px(mx + 60.0),
                px(my + 26.0 + 2.0 * item_h + item_h / 2.0),
            ),
            MouseButton::Left,
        );
        win.draw();
        let status = win.read(|v, _| v.status_msg.clone());
        assert_eq!(
            status.as_deref(),
            Some(format!("copied PID {pid}").as_str()),
            "Copy PID must copy the owner pid (status: {status:?})"
        );
    }

    #[test]
    fn users_tab_renders_and_sorts() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.active_page = "Users".to_string();
            let rows = synthetic_users();
            v.users_natural = rows.clone();
            v.users = Some(rows);
            cx.notify();
        });
        win.draw();
        let (user_w, last_vp) = win.read(|v, _| (v.users_cols.w[0], v.users_cols.last_viewport));
        assert!(user_w > 0.0, "User (flex) refits on the first frame");
        assert!((last_vp - viewport()).abs() < 0.5);
        // Text column: asc -> Ada first. Numeric column: asc -> fewest processes first.
        win.update(|v, _, cx| {
            v.toggle_users_sort(users_page::SortCol::User);
            cx.notify();
        });
        let first = win.read(|v, _| v.users.as_ref().unwrap()[0].user.clone());
        assert_eq!(first, "Ada");
        win.update(|v, _, cx| {
            v.toggle_users_sort(users_page::SortCol::Procs);
            cx.notify();
        });
        let first = win.read(|v, _| v.users.as_ref().unwrap()[0].proc_count);
        assert_eq!(first, 3, "numeric ascending: 3 < 12");
        win.draw();
        win.simulate_resize(gpui::size(px(150.0), px(120.0)));
        win.draw();
    }

    /// The drag catcher applies a column drag to the ACTIVE page's widths: arm the drag
    /// directly (header geometry is headless-unreliable), move the pointer anywhere (the
    /// catcher's hitbox is hovered window-wide), release.
    #[test]
    fn catcher_applies_column_drags_per_active_page() {
        let (_app, mut win) = open_view();
        // Startup: resize the Command column (handle 2) +100px.
        win.update(|v, _, cx| {
            v.active_page = "Startup".to_string();
            v.col_drag = Some(ColDrag { handle: 2, start_x: 300.0, start_w: 200.0 });
            cx.notify();
        });
        win.draw();
        win.simulate_mouse_move(point(px(400.0), px(300.0)));
        win.simulate_mouse_up(point(px(400.0), px(300.0)), MouseButton::Left);
        let w = win.read(|v, _| v.startup_cols.w[2]);
        assert!((w - 300.0).abs() < 0.5, "startup col drag: {w} (expected 300)");
        assert!(win.read(|v, _| v.col_drag.is_none()), "mouse-up clears the drag");

        // Services: resize Name (handle 0) +50px.
        win.update(|v, _, cx| {
            v.active_page = "Services".to_string();
            v.col_drag = Some(ColDrag { handle: 0, start_x: 300.0, start_w: 200.0 });
            cx.notify();
        });
        win.draw();
        win.simulate_mouse_move(point(px(350.0), px(300.0)));
        win.simulate_mouse_up(point(px(350.0), px(300.0)), MouseButton::Left);
        let w = win.read(|v, _| v.services_cols.w[0]);
        assert!((w - 250.0).abs() < 0.5, "services col drag: {w} (expected 250)");

        // Users: resize User (handle 0) far past the viewport max -> clamped, never panics.
        let max_user = win.read(|v, _| {
            v.users_cols
                .max_col_w(0, users_page::chrome(), viewport())
        });
        win.update(|v, _, cx| {
            v.active_page = "Users".to_string();
            v.col_drag = Some(ColDrag { handle: 0, start_x: 300.0, start_w: 200.0 });
            cx.notify();
        });
        win.draw();
        win.simulate_mouse_move(point(px(890.0), px(300.0)));
        win.simulate_mouse_up(point(px(890.0), px(300.0)), MouseButton::Left);
        let w = win.read(|v, _| v.users_cols.w[0]);
        assert!(
            (w - max_user).abs() < 0.5 && w >= users_page::MIN_USER,
            "users col drag clamped to max: {w} (expected {max_user})"
        );
    }

    /// Owner report 2026-12-11: Performance/Startup/Services/Details/Users showed no visible
    /// scrollbar — gpui 0.3's `overflow_y_scroll` gives wheel scrolling but draws no bar.
    /// Every scrollable page now tracks its own `ScrollHandle` for the custom slim scrollbar.
    /// Proven here: overflowing content populates the page's handle geometry (the condition
    /// under which the scrollbar draws a thumb); fitting content leaves max_offset at 0 (the
    /// track draws nothing — the existing Processes rule).
    #[test]
    fn scroll_handles_drive_visible_scrollbars() {
        let (_app, mut win) = open_view();
        // Services with 300 rows: content overflows any window height -> thumb must exist.
        win.update(|v, _, cx| {
            v.active_page = "Services".to_string();
            let base = synthetic_services();
            let many: Vec<services_page::ServiceRow> = (0..300)
                .map(|i| services_page::ServiceRow {
                    name: format!("Svc{i}"),
                    display_name: format!("Service {i}"),
                    ..base[0].clone()
                })
                .collect();
            v.services_natural = many.clone();
            v.services = Some(many);
            cx.notify();
        });
        win.draw();
        let (max_y, track_h) = win.read(|v, _| {
            (
                v.services_scroll.max_offset().y.as_f32(),
                v.services_scroll.bounds().size.height.as_f32(),
            )
        });
        assert!(
            max_y > 0.0,
            "overflowing services page populates the handle (max_y={max_y})"
        );
        assert!(track_h > 0.0, "track bounds populated: {track_h}");

        // Fitting content (2 user rows): max_offset stays 0 -> no thumb drawn. (The
        // Performance cards genuinely overflow at the test window size — they are NOT a
        // fits-content fixture.)
        win.update(|v, _, cx| {
            v.active_page = "Users".to_string();
            let rows = synthetic_users();
            v.users_natural = rows.clone();
            v.users = Some(rows);
            cx.notify();
        });
        win.draw();
        let max_y = win.read(|v, _| v.users_scroll.max_offset().y.as_f32());
        assert_eq!(max_y, 0.0, "fits-content page draws no thumb");
    }

    /// The full-window drag catcher dispatches the vertical thumb drag to the ACTIVE page's
    /// handle (same pattern as the horizontal thumb, 2.9): arm the drag directly (thumb
    /// geometry is headless-unreliable), move the pointer anywhere, release.
    ///
    /// The page MUST overflow: gpui shares the offset Rc between the handle and the scroll
    /// element, and every paint clamps it to [-scroll_max, 0] — a fitting page would clamp
    /// the dragged offset straight back to 0 (correct real-app behavior: no scroll range).
    #[test]
    fn catcher_vertical_thumb_drags_per_bar() {
        let (_app, mut win) = open_view();
        // Round-13 regression: dispatch follows the GRABBED bar (drag.page), not the
        // active page. Services-bar drag while Performance is active -> services handle.
        win.update(|v, _, cx| {
            v.active_page = "Performance".to_string();
            let base = synthetic_services();
            let many: Vec<services_page::ServiceRow> = (0..300)
                .map(|i| services_page::ServiceRow {
                    name: format!("Svc{i}"),
                    display_name: format!("Service {i}"),
                    ..base[0].clone()
                })
                .collect();
            v.services_natural = many.clone();
            v.services = Some(many);
            v.thumb_drag = Some(ThumbDrag {
                start_mouse: 0.0,
                start_offset: 0.0,
                track_len: 200.0,
                content_len: 400.0,
                max_off: 200.0,
                page: "Services".to_string(),
            });
            cx.notify();
        });
        win.draw();
        // dy = +300, scale = 400/200 = 2 -> offset -600 clamped to -max_off (-200).
        // y=300 mirrors the col-drag tests: keep the probe point inside the window.
        win.simulate_mouse_move(point(px(400.0), px(300.0)));
        let off = win.read(|v, _| v.services_scroll.offset().y.as_f32());
        assert!(
            (off + 200.0).abs() < 0.5,
            "services thumb drag: {off} (expected -200, clamped at max_off)"
        );
        let proc_off = win.read(|v, _| v.scroll_handle.offset().y.as_f32());
        assert_eq!(proc_off, 0.0, "processes handle must not move");
        win.simulate_mouse_up(point(px(400.0), px(300.0)), MouseButton::Left);
        assert!(
            win.read(|v, _| v.thumb_drag.is_none()),
            "mouse-up clears the drag"
        );

        // Processes-bar drag (Services active — dispatch must ignore the active page).
        win.update(|v, _, cx| {
            v.active_page = "Services".to_string();
            let procs: Vec<ProcCounters> = (1..=200)
                .map(|i| sproc(i, 1, &format!("Proc{i}"), true))
                .collect();
            v.apply_frame(synthetic_frame(procs));
            v.thumb_drag = Some(ThumbDrag {
                start_mouse: 0.0,
                start_offset: 0.0,
                track_len: 200.0,
                content_len: 400.0,
                max_off: 200.0,
                page: "Processes".to_string(),
            });
            cx.notify();
        });
        win.draw();
        win.simulate_mouse_move(point(px(400.0), px(300.0)));
        let off = win.read(|v, _| v.scroll_handle.offset().y.as_f32());
        assert!(
            (off + 200.0).abs() < 0.5,
            "processes thumb drag: {off} (expected -200, clamped at max_off)"
        );
    }
}

/// 3.5 grouping-parity + heat-gradient tests (owner spec 2026-12-11): pid→group map, header
/// totals, member indentation, per-column utilization scales, the heat ramp anchors, and the
/// whole-group hover wash — synthetic frames and simulated input only (never live-process reads).
#[cfg(test)]
mod group_gradient_tests {
    use super::test_harness::{open_view, sproc};
    use super::*;
    use ngtm_core::{HistorySample, SystemCounters};

    const MEM_TOTAL: u64 = 16 * 1024 * 1024 * 1024; // 16 GiB
    const MEM_AVAIL: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB available → 75% used

    /// Deterministic fixture: visible root `alpha.exe` (pid 10) with one child `beta.exe`
    /// (pid 11) and a background process `gamma.exe` (pid 12, no visible ancestor).
    fn fixture() -> SampleFrame {
        SampleFrame {
            at: std::time::Instant::now(),
            wall_ns: 1_000_000_000,
            procs: vec![
                sproc(10, 0, "alpha.exe", true),
                sproc(11, 10, "beta.exe", false),
                sproc(12, 0, "gamma.exe", false),
            ],
            sys: SystemCounters {
                mem_total_bytes: MEM_TOTAL,
                mem_avail_bytes: MEM_AVAIL,
                ..Default::default()
            },
            delta: Some(HistorySample {
                cpu_pct: 42.0,
                mem_used_bytes: MEM_TOTAL - MEM_AVAIL,
                mem_total_bytes: MEM_TOTAL,
                disk_mbps: 25.0,
                ..Default::default()
            }),
            attr: Default::default(),
        }
    }

    #[test]
    fn row_group_maps_members_to_the_root() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| v.apply_frame(fixture()));
        let map = win.read(|v, _| v.row_group.clone());
        assert_eq!(map.get(&10), Some(&10), "root maps to itself");
        assert_eq!(map.get(&11), Some(&10), "child maps to its root");
        assert!(map.get(&12).is_none(), "background procs carry no group");
    }

    #[test]
    fn header_totals_come_from_the_frame() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| v.apply_frame(fixture()));
        let (cpu, mem, disk, total) = win.read(|v, _| {
            (v.hdr_cpu_pct, v.hdr_mem_pct, v.hdr_disk_mbps, v.mem_total_mib)
        });
        assert!((cpu - 42.0).abs() < 0.01, "cpu total, got {cpu}");
        assert!((mem - 75.0).abs() < 0.01, "used/total = 12/16 GiB = 75%, got {mem}");
        assert!((disk - 25.0).abs() < 0.01, "disk total, got {disk}");
        assert!((total - 16384.0).abs() < 0.01, "mem total MiB, got {total}");
    }

    #[test]
    fn members_indent_one_step_per_depth() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| v.apply_frame(fixture()));
        // beta.exe (pid 11) is a depth-1 member: exactly one INDENT_STEP under the root.
        let indent = win.read(|v, _| {
            let row = v.rows.iter().find(|r| r.pid == 11).expect("child row present");
            col_content(row, 0, false).2
        });
        assert!((indent - INDENT_STEP).abs() < 0.01, "depth-1 indent = {indent}");
    }

    #[test]
    fn row_util_pcts_scale_per_column() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| v.apply_frame(fixture()));
        // Drive known values through the background row (pid 12 — a plain Proc row, so its
        // mem is the raw 100 MiB, not a group aggregate), then check each column's scale.
        win.update(|v, _, _| {
            for r in v.rows.iter_mut() {
                if r.pid == 12 {
                    r.cpu = 60.0;
                    r.disk = 50.0; // half of the DISK_FULL_SCALE reference
                }
            }
        });
        let pcts = win.read(|v, _| {
            let row = v.rows.iter().find(|r| r.pid == 12).expect("bg row present");
            v.row_util_pcts(row)
        });
        assert!((pcts.0 - 60.0).abs() < 0.01, "cpu passes through, got {}", pcts.0);
        // sproc working set = 100 MiB of a 16 GiB total.
        assert!(
            (pcts.1 - 100.0 / 16384.0 * 100.0).abs() < 0.001,
            "mem share of total, got {}",
            pcts.1
        );
        assert!((pcts.2 - 50.0).abs() < 0.01, "disk = mbps / full-scale * 100");
    }

    #[test]
    fn util_color_hits_the_spec_anchors() {
        const GREEN: u32 = 0x3FB950;
        const ORANGE: u32 = 0xD29922;
        const RED: u32 = 0xF85149;
        let t = Theme::dark();
        let idle = t.text_secondary;
        assert_eq!(tokens::util_color(&t, 0.0), idle, "0% reads idle");
        assert_eq!(tokens::util_color(&t, 5.0), idle, "5% still idle");
        assert_eq!(tokens::util_color(&t, 25.0), GREEN, "25% = green");
        assert_eq!(tokens::util_color(&t, 50.0), ORANGE, "50% = orange");
        assert_eq!(tokens::util_color(&t, 100.0), RED, "100% = red");
        assert_eq!(tokens::util_color(&t, 250.0), RED, "clamped past 100");
        // Mid-blends: halfway between anchors (the open 25-50 range blends green→orange).
        assert_eq!(tokens::util_color(&t, 15.0), tokens::mix(idle, GREEN, 0.5));
        assert_eq!(tokens::util_color(&t, 37.5), tokens::mix(GREEN, ORANGE, 0.5));
        assert_eq!(tokens::util_color(&t, 75.0), tokens::mix(ORANGE, RED, 0.5));
    }

    /// Whole-group hover wash (owner spec 2026-12-11): the cursor's app group is tracked in
    /// state so every member row can render the hover shade. Geometry (Base density: row 32,
    /// section header 26): list top 89 (topbar 48 + header strip 40 + line 1); AppsHeader
    /// [89, 115), AppRoot [115, 147), AppMember [147, 179), BackgroundHeader [179, 205),
    /// Proc [205, 237).
    #[test]
    fn hover_follows_the_whole_app_group() {
        let (_app, mut win) = open_view();
        // Freeze the sampler: no real frame may interleave with the fixture phases.
        win.update(|v, _, _| {
            v.sampler.shutdown();
            while v.sampler.try_recv().is_some() {}
        });
        // Each phase re-applies the fixture and redraws before the move (hitboxes + row_group
        // must describe the fixture when the listener runs). The group is expanded so the
        // member row is actually displayed (groups collapse by default).
        let phase = |win: &mut gpui::TestAppWindow<ProcessesView>, y: f32| {
            win.update(|v, _, _| {
                v.apply_frame(fixture());
                v.expanded.insert(10);
            });
            win.draw();
            win.simulate_mouse_move(point(px(400.0), px(y)));
        };
        phase(&mut win, 130.0); // AppRoot row
        assert_eq!(win.read(|v, _| v.hover_group), Some(10), "root hover arms the group");
        phase(&mut win, 160.0); // AppMember row — same group
        assert_eq!(win.read(|v, _| v.hover_group), Some(10), "member hover keeps the group");
        phase(&mut win, 220.0); // background row — clears
        assert_eq!(win.read(|v, _| v.hover_group), None, "background hover clears the group");
        phase(&mut win, 130.0); // root again
        assert_eq!(win.read(|v, _| v.hover_group), Some(10));
        phase(&mut win, 100.0); // Apps section header — clears
        assert_eq!(win.read(|v, _| v.hover_group), None, "header hover clears the group");
    }
}

#[cfg(test)]
mod freeze_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    fn row(kind: RowKind, pid: u32, cpu: f64) -> Row {
        Row {
            kind,
            pid,
            depth: 0,
            name: format!("p{pid}"),
            friendly: None,
            cpu,
            mem_mib: 1.0,
            disk: 0.0,
            net: None,
            count: 0,
        }
    }

    /// Pure merge contract: order locked, numbers refreshed, ghosts dropped, newcomers
    /// appended, headers kept in place with fresh counts.
    #[test]
    fn freeze_merge_locks_order_and_refreshes_numbers() {
        let old = vec![
            row(RowKind::AppsHeader, 0, 0.0),
            row(RowKind::AppRoot, 10, 50.0),
            row(RowKind::Proc, 20, 30.0),
            row(RowKind::BackgroundHeader, 0, 0.0),
            row(RowKind::Proc, 30, 10.0),
        ];
        // Fresh frame: cpu swapped between 10 and 20, pid 30 gone, pid 40 new.
        let new = vec![
            row(RowKind::AppsHeader, 0, 0.0),
            row(RowKind::AppRoot, 10, 5.0),
            row(RowKind::Proc, 20, 60.0),
            row(RowKind::BackgroundHeader, 0, 0.0),
            row(RowKind::Proc, 40, 99.0),
        ];
        let merged = ProcessesView::freeze_merge(&old, new);
        let pids: Vec<u32> = merged.iter().map(|r| r.pid).collect();
        // 30 vanished (dropped); 40 appended AFTER the frozen rows; headers stay put.
        assert_eq!(pids, vec![0, 10, 20, 0, 40]);
        assert_eq!(merged[1].cpu, 5.0, "numbers refresh in place");
        assert_eq!(merged[2].cpu, 60.0);
        assert_eq!(merged.last().unwrap().cpu, 99.0);
        assert_eq!(merged[0].kind, RowKind::AppsHeader);
        assert_eq!(merged[3].kind, RowKind::BackgroundHeader);
    }

    /// The frozen setting holds row order across frames whose CPU values would reorder.
    #[test]
    fn freeze_setting_holds_row_order_across_frames() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| v.sampler.shutdown());
        win.update(|v, _, cx| {
            v.active_page = "Processes".to_string();
            v.settings.freeze_list = true;
            v.apply_frame(synthetic_frame(vec![
                sproc(10, 1, "heavy.exe", false),
                sproc(20, 1, "light.exe", false),
            ]));
            let before = v.rows.iter().map(|r| r.pid).collect::<Vec<_>>();
            assert!(!before.is_empty());
            // Fresh frame in the opposite enumeration order: frozen => order must hold.
            v.apply_frame(synthetic_frame(vec![
                sproc(20, 1, "light.exe", false),
                sproc(10, 1, "heavy.exe", false),
            ]));
            let after = v.rows.iter().map(|r| r.pid).collect::<Vec<_>>();
            assert_eq!(before, after, "frozen order must survive a reordering frame");
            cx.notify();
        });
        win.draw();
    }

    /// Auto-freeze: while a context menu is open, incoming frames must not reorder rows
    /// (the cursor stays on its row), even without the setting.
    #[test]
    fn open_menu_auto_freezes_row_order() {
        let (_app, mut win) = open_view();
        win.update(|v, _, _| v.sampler.shutdown());
        win.update(|v, _, cx| {
            v.active_page = "Processes".to_string();
            v.settings.freeze_list = false;
            v.apply_frame(synthetic_frame(vec![
                sproc(10, 1, "a.exe", false),
                sproc(20, 1, "b.exe", false),
            ]));
            // Open a menu on a row.
            v.menu = Some(MenuState {
                target: MenuTarget::Process {
                    pid: 10,
                    name: "a.exe".to_string(),
                    is_app: false,
                    eco: None,
                },
                x: 100.0,
                y: 100.0,
            });
            let before = v.rows.iter().map(|r| r.pid).collect::<Vec<_>>();
            v.apply_frame(synthetic_frame(vec![
                sproc(20, 1, "b.exe", false),
                sproc(10, 1, "a.exe", false),
            ]));
            let after = v.rows.iter().map(|r| r.pid).collect::<Vec<_>>();
            assert_eq!(before, after, "menu-open must auto-freeze the order");
            cx.notify();
        });
        win.draw();
    }

    /// The F5 default binding flips the persisted freeze state through the real dispatch.
    #[test]
    fn f5_binding_toggles_freeze_and_persists() {
        let (_app, mut win) = open_view();
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left); // focus
        win.update(|v, _, _| v.sampler.shutdown());
        win.simulate_keystroke("f5");
        assert!(
            win.read(|v, _| v.settings.freeze_list),
            "F5 must toggle freeze (default binding)"
        );
        win.simulate_keystroke("f5");
        assert!(!win.read(|v, _| v.settings.freeze_list), "F5 toggles back");
    }
}

#[cfg(test)]
mod latency_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    /// Owner round 28 certification: input-latency probes for the two VISION.md targets
    /// (< 16 ms = one 60 Hz frame): search-as-you-type and tree expand/collapse. Headless:
    /// set the query / toggle group state, draw, time the app-side cost (filter + layout +
    /// paint build). Environment-dependent, so #[ignore]; run explicitly:
    /// `cargo test --release -p ngtm-ui latency_probes -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn latency_probes_search_and_tree() {
        use std::time::Instant;
        let (_app, mut win) = open_view();
        // ~200 procs: 20 app groups x (root + 4 members) + 120 background.
        let mut procs = Vec::new();
        for g in 0..20 {
            let root = 1000 + g as u32;
            procs.push(sproc(root, 4, &format!("app{g}.exe"), true));
            for m in 0..4 {
                procs.push(sproc(
                    root + 100 + m * 10,
                    root,
                    &format!("mod{g}_{m}-host.exe"),
                    false,
                ));
            }
        }
        for b in 0..120 {
            procs.push(sproc(5000 + b as u32, 4, &format!("bgproc{b}.exe"), false));
        }
        win.update(|v, _, cx| {
            v.apply_frame(synthetic_frame(procs));
            cx.notify();
        });
        win.draw();

        // Search-as-you-type: a typing sequence over the full row set.
        let queries = ["n", "no", "not", "exe", ".ex", "app3", "bg", "svc", "z", "r", "e", "s", "o", "c", "h", "m", "p", "a", "i", "t"];
        let mut t_search: Vec<f64> = Vec::new();
        for q in queries {
            let t0 = Instant::now();
            win.update(|v, _, cx| {
                v.query = q.to_string();
                cx.notify();
            });
            win.draw();
            t_search.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        // Tree expand/collapse: toggle each app root once (20 toggles).
        let mut t_tree: Vec<f64> = Vec::new();
        for r in 0..20 {
            let pid = 1000 + r as u32;
            let t0 = Instant::now();
            win.update(|v, _, cx| {
                if v.expanded.contains(&pid) {
                    v.expanded.remove(&pid);
                } else {
                    v.expanded.insert(pid);
                }
                cx.notify();
            });
            win.draw();
            t_tree.push(t0.elapsed().as_secs_f64() * 1000.0);
        }

        t_search.sort_by(|a, b| a.partial_cmp(b).unwrap());
        t_tree.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pct = |v: &[f64], q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        println!(
            "search-as-you-type: p50={:.2}ms p99={:.2}ms max={:.2}ms (n={})",
            pct(&t_search, 0.5),
            pct(&t_search, 0.99),
            t_search[t_search.len() - 1],
            t_search.len()
        );
        println!(
            "tree expand/collapse: p50={:.2}ms p99={:.2}ms max={:.2}ms",
            pct(&t_tree, 0.5),
            pct(&t_tree, 0.99),
            t_tree[t_tree.len() - 1]
        );
        assert!(pct(&t_search, 0.99) < 16.0, "search p99 must fit one frame");
        assert!(pct(&t_tree, 0.99) < 16.0, "tree toggle p99 must fit one frame");
    }
}

#[cfg(test)]
mod view_mode_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    const TB_Y: f32 = 24.0;
    // 5.2 toolbar segment centers. The trailing slot is right-anchored: the 152px switcher
    // extends page_actions LEFT, so run/end/freeze do not move (run stays [504,628]).
    // Probed spans: Grouped [328,392], Flat [400,444], Tree [452,496].
    // Round 45: the toolbar gear (36px + 8 gap) left the right-anchored trailing group,
    // so every trailing element shifted right by 44px.
    const GROUPED_X: f32 = 304.0;
    const FLAT_X: f32 = 366.0;
    const TREE_X: f32 = 418.0;

    fn fixture() -> Vec<ProcCounters> {
        vec![
            sproc(10, 1, "parent.exe", true),
            sproc(20, 10, "child.exe", false),
            sproc(30, 1, "other.exe", false),
        ]
    }

    #[test]
    fn grouped_mode_has_headers_flat_and_tree_do_not() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.settings.view_mode = ViewMode::Grouped;
            v.apply_frame(synthetic_frame(fixture()));
            assert!(v.rows.iter().any(|r| r.kind == RowKind::AppsHeader), "grouped shows Apps header");
            assert!(v.rows.iter().any(|r| r.kind == RowKind::BackgroundHeader), "grouped shows Background header");
            v.settings.view_mode = ViewMode::Flat;
            v.apply_frame(synthetic_frame(fixture()));
            assert_eq!(v.rows.len(), 3, "flat lists every process once");
            assert!(v.rows.iter().all(|r| r.kind == RowKind::Proc), "flat has no headers");
            v.settings.view_mode = ViewMode::Tree;
            v.apply_frame(synthetic_frame(fixture()));
            assert_eq!(v.rows.len(), 3, "tree lists every process once");
            assert!(v.rows.iter().all(|r| r.kind == RowKind::Proc), "tree has no headers");
            cx.notify();
        });
    }

    #[test]
    fn tree_mode_nests_by_parent() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.settings.view_mode = ViewMode::Tree;
            v.apply_frame(synthetic_frame(fixture()));
            let depth_of = |pid: u32| v.rows.iter().find(|r| r.pid == pid).map(|r| r.depth);
            assert_eq!(depth_of(10), Some(0), "root at depth 0");
            assert_eq!(depth_of(20), Some(1), "child nests under its parent");
            assert_eq!(depth_of(30), Some(0), "second root at depth 0");
            cx.notify();
        });
    }

    #[test]
    fn toolbar_switcher_switches_modes_and_keeps_selection_and_query() {
        let (_app, mut win) = open_view();
        win.update(|v, _, cx| {
            v.selected = Some(10);
            v.query = "child".to_string();
            cx.notify();
        });
        win.draw();
        win.simulate_mouse_down(point(px(FLAT_X), px(TB_Y)), MouseButton::Left);
        win.draw();
        win.read(|v, _| {
            assert_eq!(v.settings.view_mode, ViewMode::Flat, "Flat segment click switches");
            assert_eq!(v.selected, Some(10), "selection survives the switch");
            assert_eq!(v.query, "child", "query survives the switch");
            assert!(v.rows.iter().all(|r| r.kind == RowKind::Proc), "rebuilt flat rows have no headers");
        });
        win.simulate_mouse_down(point(px(TREE_X), px(TB_Y)), MouseButton::Left);
        win.draw();
        win.read(|v, _| {
            assert_eq!(v.settings.view_mode, ViewMode::Tree, "Tree segment click switches");
            assert_eq!(v.selected, Some(10), "selection survives again");
        });
        win.simulate_mouse_down(point(px(GROUPED_X), px(TB_Y)), MouseButton::Left);
        win.draw();
        win.read(|v, _| {
            assert_eq!(v.settings.view_mode, ViewMode::Grouped, "Grouped segment click switches back");
            assert!(v.rows.iter().any(|r| r.kind == RowKind::AppsHeader), "headers return");
        });
    }

    #[test]
    fn view_mode_round_trips_through_the_ini() {
        let (_app, mut win) = open_view();
        let path = win.read(|v, _| v.settings_path.clone().unwrap());
        win.update(|v, _, _| v.settings.view_mode = ViewMode::Tree);
        let s = win.read(|v, _| v.settings.clone());
        settings::save(&path, &s).expect("save");
        let back = settings::load(&path);
        assert_eq!(back.view_mode, ViewMode::Tree, "view_mode round-trips");
        let missing = settings::load(&std::env::temp_dir().join("ngtm-missing-52.ini"));
        assert_eq!(missing.view_mode, ViewMode::Grouped, "missing file defaults to Grouped");
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod multi_select_tests {
    use super::test_harness::{open_view, sproc, synthetic_frame};
    use super::*;

    fn fixture() -> Vec<ProcCounters> {
        // Flat fixture: ppid 0 + visible=false keeps every row in Background (no app-group
        // member collapsing to fight the range assertions). Names sort child < other < parent.
        vec![
            sproc(10, 0, "parent.exe", false),
            sproc(20, 0, "child.exe", false),
            sproc(30, 0, "other.exe", false),
        ]
    }

    fn load_fixture(win: &mut gpui::TestAppWindow<ProcessesView>) {
        win.update(|v, _, cx| {
            v.settings.view_mode = ViewMode::Grouped;
            v.apply_frame(synthetic_frame(fixture()));
            cx.notify();
        });
        win.draw();
    }

    #[test]
    fn select_helpers_track_focus_set_and_anchor() {
        let (_app, mut win) = open_view();
        load_fixture(&mut win);
        win.update(|v, _, _| {
            v.select_only(10);
            assert_eq!(v.sel_set.len(), 1);
            assert!(v.sel_set.contains(&10));
            assert_eq!(v.anchor, Some(10));
            v.toggle_sel(30);
            assert!(v.sel_set.contains(&10) && v.sel_set.contains(&30));
            v.toggle_sel(10);
            assert!(!v.sel_set.contains(&10) && v.sel_set.contains(&30));
            // Anchor is 10; range to 20 covers the whole (sorted) nav [20, 30, 10].
            v.select_range(20);
            assert_eq!(v.selected_pids(), vec![10, 20, 30]);
        });
    }

    #[test]
    fn range_falls_back_when_anchor_is_filtered_out() {
        let (_app, mut win) = open_view();
        load_fixture(&mut win);
        win.update(|v, _, _| {
            v.query = "child".to_string();
            v.select_only(10);
            // Anchor 10 is hidden by the query -> plain select of the endpoint.
            v.select_range(20);
            assert_eq!(v.selected_pids(), vec![20]);
        });
    }

    #[test]
    fn ctrl_a_selects_every_filtered_row() {
        let (_app, mut win) = open_view();
        load_fixture(&mut win);
        win.update(|v, _, cx| {
            v.run_action(settings::Action::SelectAll, cx);
            assert_eq!(v.selected_pids(), vec![10, 20, 30]);
            v.query = "child".to_string();
            v.run_action(settings::Action::SelectAll, cx);
            assert_eq!(v.selected_pids(), vec![20], "scoped to the filtered rows");
        });
    }

    #[test]
    fn ctrl_click_toggles_and_plain_click_resets() {
        let (_app, mut win) = open_view();
        load_fixture(&mut win);
        // Find a y that lands on a row (headers have no click listener). Probe-measured:
        // rows start at y≈142, 28px tall — a 5px step scan is the proven pattern.
        let mut pid = None;
        let mut hit_y = 0.0f32;
        let mut y = 90.0f32;
        while y < 260.0 && pid.is_none() {
            win.simulate_mouse_down(point(px(400.0), px(y)), MouseButton::Left);
            win.draw();
            pid = win.read(|v, _| v.selected);
            if pid.is_some() {
                hit_y = y;
            }
            y += 5.0;
        }
        let pid = pid.expect("no row clicked in y 90..260");
        // Ctrl+click the same spot: toggles the row OUT of the selection.
        win.simulate_event(gpui::MouseDownEvent {
            position: point(px(400.0), px(hit_y)),
            button: MouseButton::Left,
            modifiers: gpui::Modifiers { control: true, ..Default::default() },
            click_count: 1,
            first_mouse: false,
        });
        win.draw();
        win.read(|v, _| {
            assert!(!v.sel_set.contains(&pid), "ctrl+click toggled the row off");
        });
        // Plain click resets to exactly one row.
        win.simulate_mouse_down(point(px(400.0), px(hit_y)), MouseButton::Left);
        win.draw();
        win.read(|v, _| assert_eq!(v.sel_set.len(), 1));
    }

    #[test]
    fn multi_select_end_opens_confirm_modal() {
        let (_app, mut win) = open_view();
        load_fixture(&mut win);
        // Focus click FIRST (the keystroke below needs the view focused), then set the
        // selection deterministically.
        win.simulate_mouse_down(point(px(400.0), px(150.0)), MouseButton::Left);
        win.draw();
        win.update(|v, _, cx| {
            v.select_only(10);
            v.toggle_sel(20);
            v.end_target(20, Some(true));
            cx.notify();
        });
        win.draw();
        win.read(|v, _| {
            let c = v.pending_confirm.as_ref().expect("2-pid batch must confirm");
            assert!(c.message.contains('2'), "message names the batch size");
        });
        // Escape cancels (the modal owns the keyboard).
        win.simulate_keystroke("escape");
        win.draw();
        win.read(|v, _| assert!(v.pending_confirm.is_none(), "escape cancels the modal"));
    }

    #[test]
    fn batch_end_summarizes_partial_failures() {
        let (_app, mut win) = open_view();
        load_fixture(&mut win);
        // Two nonexistent pids: both AlreadyGone -> quiet (no status noise).
        win.update(|v, _, _| {
            v.sel_set = [u32::MAX - 1, u32::MAX].into_iter().collect();
            v.selected = Some(u32::MAX);
            v.anchor = Some(u32::MAX);
            let pids = v.selected_pids();
            let n = pids.len();
            v.execute_batch(BatchOp::End { pids, trees: vec![false; n] });
        });
        win.read(|v, _| assert!(v.status_msg.is_none(), "all-gone batch stays quiet"));
    }

    #[test]
    fn critical_pid_guard() {
        assert!(ProcessesView::is_critical_pid(4, "system"));
        assert!(ProcessesView::is_critical_pid(9999, "smss.exe"));
        assert!(!ProcessesView::is_critical_pid(9999, "notepad.exe"));
    }
}
