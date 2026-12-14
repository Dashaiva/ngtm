# NGTM User Manual

NGTM (Next Gen Task Manager) is a Windows task-manager replacement: full Task Manager
functionality plus extra quality-of-life tooling, built in Rust with a GPU-rendered UI that
samples the system through native NT/Win32 APIs. Target platforms are Windows 10 21H2+ and
Windows 11, x64.

---

## 1. First run

- Double-click `ngtm.exe` (or launch from the Start menu). No console window appears; the
  main window opens directly. A second launch exits quietly — NGTM is single-instance.
- A tray icon (brand icon) appears next to the clock. The global hotkey **Ctrl+Alt+T**
  shows/hides the main window.
- All user data lives under `%APPDATA%\NGTM`:
  - `settings.ini` — every preference (theme, shortcuts, toolbar toggles, tray metrics,
    mini-graph window). Plain `key=value` text; safe to hand-edit while NGTM is closed.
  - `rules.ini` — optional auto-apply rules (priority/affinity/eco-QoS/power plan). Absent
    until you create it; an empty/missing file means rules are off.
- Stack-snapshot symbols (opt-in, see the Threads tab) cache to
  `%LOCALAPPDATA%\NGTM\symbols`.
- NGTM does not write log files; the status bar and dialogs report outcomes directly.

## 2. Window tour

**Top bar** (full width, always visible):

- **Nav toggle** (left) — collapses/expands the sidebar rail; the choice persists.
- **Wordmark** — the NGTM logo rides beside the toggle so the brand stays visible in both
  rail states.
- **Search pill** (center) — placeholder "Process Search" when empty and unclicked. A
  blinking caret appears only after you click the pill or start typing; a small **×** trails
  the text to clear it. Clicking away from the box (anywhere outside the pill) resets the
  bar to the placeholder.
- **View-mode segments** (Processes page) — Grouped | Flat | Tree switcher.
- **Run new task** — opens the run dialog.
- **End task** — ends the selection (confirm-gated for multiple or critical processes).
- **Freeze / Unfreeze** — locks the row order; numbers keep updating in place.
- **Pick window** — arms a crosshair; drag over any desktop window and release to jump to
  its process.
- **Timeline chip** (Performance page only) — dropdown choosing the graph history window
  (30s … 24h).
- The Run/End buttons can be hidden in Settings → Toolbar.

**Sidebar** (left rail): Processes, Performance, Ports, Startup, Services, Details, Users —
icon-only when the rail is collapsed. A **Settings** row is anchored at the bottom of the
rail; clicking it opens the settings dialog.

**List area**: the active page's table. Rows support hover highlight, click to select,
Ctrl-click to toggle, Shift-click for ranges. Grouped-mode section headers (Apps /
Background processes) collapse on click; a collapsed section hides its rows while browsing.

**Status bar** (bottom): process counts (Processes page: `N processes · M apps · K
background`; other pages show their own counts), the sampling tick in ms, the selected row,
and — when a webcam/microphone is actively in use — `Cam n · Mic n`. On the Processes page a
**Net: on/off** chip is pinned to the right edge: turning it on launches an elevated helper
that streams per-process network rates into the list.

## 3. Pages

### Processes

- **View modes:** Grouped (Task-Manager-style app groups + Background processes; default),
  Flat (one row per process), Tree (full parent-child nesting). Chromium-family apps show
  child roles (renderer, gpu-process, …) in Grouped mode.
- **Columns/metrics:** live CPU%, memory, disk, and net per process (net requires the Net
  toggle above).
- **Selection & batch ops:** multi-select, then End, Suspend/Resume, or Efficiency mode via
  the context menu. Ending multiple processes, or anything critical (System, csrss, lsass,
  wininit, smss, services, winlogon, registry), asks for confirmation first.
- **Context menu (right-click a row):** End process (tree) / End process tree, Efficiency
  mode, Suspend/Resume, Open file location, Create dump file (full memory dump into
  `%TEMP%` as `ngtm_dump_<pid>_<epoch>.dmp`), Copy path, Copy command line, Copy PID,
  Open Folder in Terminal, Apply rules to tree, Trim working set, Smart restraint log…
  (when the governor is enabled), Disk Activity… (per-file disk rates via an elevated
  ETW helper).
- **Search:** the top-bar pill filters the list. Plain text matches name/friendly/PID;
  structured tokens work too: `pid:1234`, `cpu:>10`, `mem:>500m` (k/m/g/t), `disk:>5`,
  `svc:`, `cmd:`, `state:`, and `-token` negation. Unparseable input degrades to plain text.
- **Lock finder:** **Ctrl+Shift+F** opens a modal — type or Browse for a file path, Scan,
  and jump to / end / close the handles of locking processes (closing a remote handle
  relaunches NGTM elevated when needed).
- **Run new task dialog:** a single-line command editor with caret, a "Run with
  administrative privileges" checkbox (UAC relaunch), and an error line for failed
  launches. Enter submits; Escape closes.
- **Freeze (F5):** locks row order while a menu is open automatically; the toolbar button
  tints while frozen.
- **Keyboard navigation:** arrow keys move the selection through the list (section headers
  are skipped), clamped at the ends.
- **Suspend/Resume:** Ctrl+Shift+S toggles suspension of the selection (protected system
  processes and NGTM itself are refused).

### Performance

- Sidebar items: CPU, Memory, each physical disk, each NIC, each GPU — each with a mini
  graph. The selected item shows a caption, history graph(s), and stat tiles (device name
  top-right).
- CPU page: total graph plus a **Total / Logical-processors** toggle for the per-core grid;
  sensor rows (temperature, package power) appear when NVML or HWiNFO is present.
- GPU pages show engine utilization plus power/fan rows via NVML on NVIDIA GPUs.
- The timeline chip in the top bar sets every graph's history window (30s to 24h).
- Hovering a graph shows a readout; CPU and disk graphs additionally name the top-3
  contributors for the hovered spike.

### Ports

- Live socket table (TCP v4/v6 + UDP) with owner process names; refreshes every 2s while
  the page is open. Columns: Proto, Local address, Port, Remote address, Remote port, State,
  Process, PID — all sortable.
- The search pill filters by proto/state/address/process name/PID; the **Listening only**
  pill hides non-LISTEN TCP rows (UDP always counts).
- Right-click a row: Copy local address / Copy remote address / Copy PID / **Go to process**
  (jumps to the owning process row).

### Startup

- Columns: Name, Status, Command — sortable. Entries come from the user and machine Run
  keys, Startup folders, RunOnce, and read-only scheduled-task visibility.
- Right-click: **Enable / Disable** (writes the StartupApproved state; user entries override
  machine ones), **Delete** (removes the entry for good, with confirmation), **Open file
  location**. RunOnce entries have no enable/disable mechanism, so those toggles are greyed;
  machine-wide (HKLM) rows also grey the toggle until acted on — editing them relaunches
  NGTM elevated via a UAC prompt.
- Left-click selects a row (highlighted); the toolbar buttons right of the search pill —
  **Enable / Disable / Delete / Open file location** — mirror the right-click menu and only
  the ones relevant to the selected row light up (RunOnce greys Enable/Disable; no
  selection greys everything).
- There is deliberately no "startup impact" column: Task Manager's rating comes from
  proprietary Microsoft telemetry with no local data source, so NGTM does not fake one.

### Services

- Columns: Name, PID, Status, Startup type — sortable. Toolbar: **Start / Stop / Restart**
  (gated by the selected service's state) and a **Hide Microsoft** filter pill.
- Right-click: Start/Stop/Restart, separator, Open services (services.msc), Go to details
  (selects the host process on the Processes page).
- Actions that hit access-denied are retried through an elevated child (one UAC prompt).

### Details

- Sub-tabs: **Overview** (live sheet: Status incl. Not-responding probe, User name, command
  line, Path, Parent, CPU%, CPU time, working-set and private memory, handles, threads),
  **Environment** (PEB environment block + current directory), **Modules** (loaded DLLs),
  **Threads** (TID, start address, priority, state, CPU delta; **Analyze wait chain** button
  flags deadlock cycles; per-row Stacks button takes a stack snapshot — the "MS symbols"
  chip opts in to Microsoft symbol-server resolution, off by default), **Security** (token
  user, integrity level, elevation, DEP/ASLR/CFG mitigation policies, and the Authenticode
  digital-signature verdict with a path/mtime/size cache).

### Users

- Columns: User, Session, Status, Processes, CPU, Memory. Right-click: **Disconnect** and
  **Sign off** via the Windows session API; items are gated by session state and disabled
  for your own session.

## 4. Search behavior

The pill reads "Process Search" when empty and not activated. Clicking the pill (or simply
starting to type) activates it: the caret blinks and the border accents. The × clears the
text and returns the bar to the placeholder. Clicking anywhere else in the window while no
menu or dialog is open also resets the bar — the window keeps keyboard focus, so shortcuts
still work. Top-bar clicks reset the pill activation but keep typed text.

## 5. Tooltips

Toolbar controls show hover hints. Tooltips can be turned off entirely with the
**Show hover tooltips** toggle in Settings → General (on by default).

## 6. Settings dialog

Open it from the **Settings** row at the bottom of the sidebar. Click outside the panel to
close. Everything persists to `settings.ini` immediately.

- **Theme** — Dark (default) / Light / System. System follows the Windows app-mode setting
  (Settings > Personalize > Colors).
- **Accent color** — seven swatches; default is orange.
- **Density** — Compact (28px rows) / Base (32px, default) / Comfortable (38px).
- **Navigation** — Expanded (labeled rail, default) / Collapsed (icon-only).
- **Keyboard shortcuts** — one row per action with a rebind control: End task (default
  `Delete`), Run new task (unassigned), Focus search (`Ctrl+F`), Efficiency mode
  (unassigned), Freeze list (`F5`), Select all (`Ctrl+A`). Dialog/menu editing keys are
  fixed and never remapped.
- **Toolbar** — toggles for the Run new task and End task buttons (both on by default).
- **General:**
  - **Show hover tooltips** — on/off for toolbar hover hints (default on).
  - **Start with Windows** — registers the exe in the HKCU Run key so Windows launches it
    at logon (default off).
  - **Start minimized** — collapse the window to the tray once on launch instead of
    showing it (default off).
  - **Minimize to tray** — after this is on, pressing minimize sends the window to the
    tray instead of the taskbar; click the tray icon (or use the hotkey) to bring it back
    (default off).

Hand-editing `settings.ini` is fine: unknown keys are ignored, bad values fall back to
defaults, and a missing/corrupt file never prevents startup.

## 7. Keyboard shortcuts

| Key | Action |
| --- | --- |
| `Delete` | End task (selection; confirm-gated for multi/critical) |
| `Ctrl+F` | Focus search |
| `F5` | Freeze / unfreeze list order |
| `Ctrl+A` | Select all filtered rows |
| `Ctrl+Shift+S` | Suspend / resume selection (fixed) |
| `Ctrl+Shift+F` | Find file locks (fixed) |
| `↑` / `↓` | Move selection through the list (fixed) |
| `Esc` | Dismiss menus/dialogs; cancel window pick (fixed) |
| `Ctrl+Alt+T` | Global hotkey: show/hide the main window |

Shortcuts marked fixed are not remappable. The remappable ones (End task, Run new task,
Focus search, Efficiency mode, Freeze list, Select all) can be rebound in Settings.

## 8. Tray, mini window, and metrics

- The tray shows the NGTM brand icon. Double-click (or the hotkey) summons the window.
- Right-click menu: **Show NGTM**, **Tray metrics** submenu (five checkable icons — CPU%,
  RAM%, GPU temp, CPU temp, Net — drawn as small fill bars beside the brand icon; tooltips
  carry the exact values), **Mini graph** and **Mini click-through** toggles, **Exit**.
- The mini graph is a small borderless always-on-top CPU sparkline. Drag it anywhere (its
  position persists) or enable click-through to let mouse events pass to whatever is
  underneath. It is off by default and its state persists to `settings.ini`.
- Metric icons survive an Explorer restart (they are re-added automatically).

## 9. CLI reference

Headless modes print to stdout (works from a terminal; no window, no tray, no
single-instance contention). Add `--json` anywhere for RFC 8259 output where supported.

| Command | Description |
| --- | --- |
| `ngtm` / `ngtm --ui` | Open the main window (default). |
| `ngtm --list [--json]` | One-shot process table (name, PID, PPID, threads, mem). |
| `ngtm --tree [--json]` | Apps/background grouping dump. |
| `ngtm --ports [--json]` | Live socket table (same source as the Ports page). |
| `ngtm --locks <path> [--json]` | Who holds a file (fast path + 2s deep handle scan). |
| `ngtm --inspect <pid> [--json]` | On-demand details: command line, CWD, user, threads, wait-chain cycle. |
| `ngtm --svc <start\|stop\|restart> <name>` | Service control; exit 0 ok / 1 failure / 2 usage. |
| `ngtm --set-run <hkcu\|hklm> <subkey> <name> <on\|off>` | StartupApproved toggle (elevated child). |
| `ngtm --del-run <subkey> <folder> <name> <approved-subkey>` | Delete a startup entry (elevated child). |
| `ngtm --close-handle <pid> <handle>` | Close one remote handle (elevated child). |
| `ngtm --net-worker <outfile> <parent-pid> [stopflag]` | Per-pid network ETW child (internal). |
| `ngtm --disk-worker <outfile> <parent-pid> [stopflag]` | Per-file disk ETW child (internal). |
| `ngtm --watch [ms]` | Live per-process CPU/disk, refresh every `ms` (default 1000). |
| `ngtm --sys [ms]` | System CPU/mem/net counters loop. |
| `ngtm --hist [ticks]` | Run the sampler `ticks` frames and dump ring history. |
| `ngtm --bench [n]` | Benchmark snapshot cost over `n` ticks (default 50). |

Examples:

```powershell
ngtm --list --json
ngtm --inspect 1234
ngtm --locks C:\Users\me\report.docx
ngtm --svc stop Spooler
```

## 10. Graceful degradation

NGTM never shows fake data. If a probe fails (unavailable sensor, permission denied,
missing registry value), the field shows empty or an em-dash (—) and the row/section simply
has no value. A failed tray-icon creation degrades to no tray icon; a taken hotkey degrades
to tray-only; a corrupt settings file degrades to defaults.

Actions that need more privilege (machine-wide startup edits, closing remote handles,
service control past access-denied, the net/disk ETW workers) relaunch NGTM as a short-lived
**elevated child** through a UAC prompt. The child performs the single operation and exits;
declining the prompt leaves everything unchanged and reports the failure in the status bar
or dialog.

## 11. Troubleshooting

- **Desktop icon looks stale after an update:** Windows caches shortcuts' icons. Rebuild
  the icon cache (Disk Cleanup → "Thumbnail" is unrelated; use `ie4uinit.exe -show` or
  delete `%LocalAppData%\IconCache.db` and restart Explorer) or pin the exe again.
- **Settings act weird or won't save:** close NGTM and delete
  `%APPDATA%\NGTM\settings.ini` — the next launch regenerates clean defaults.
- **Tick time:** the status bar shows the sampling tick in ms; the snapshot benchmark target
  is ≤3 ms (typical ~1 ms). A momentarily high tick right after launch is the one-time
  pre-warm of the disk-statics collectors.
- **Net column empty:** per-process network rates require the Net toggle (UAC consent for
  the helper). The status chip shows Net: on/off.
- **No temperature rows on Performance:** those come from NVML (NVIDIA GPU) and HWiNFO
  shared memory; absent tools mean absent rows — NGTM never invents a 0°C reading.
- **Startup toggle greyed:** RunOnce entries have no enable/disable mechanism, and
  machine-wide (HKLM) rows require the elevated relaunch.
