# NGTM ↔ Windows 11 (24H2, build 26100) Task Manager — Feature Parity Inventory

Canonical gap list as of 2026-12-12 (post-4.1i). Legend:
- ✅ built in NGTM
- ❌ missing, buildable with public APIs
- ⚠️ missing, **no public API** — TM uses internal/undocumented telemetry; parity = approximation or documented deviation

Sequencing stays owner-driven (tab by tab, Phase 4). Items marked ⚠️ should be raised with the
owner before committing to an approach.

---

## Window & shell

- ✅ Tray icon + Show/Exit, global hotkey (Ctrl+Alt+T), title, hide-to-tray
- ❌ Compact ("Fewer details") ↔ expanded ("More details") view toggle — NGTM's nav-rail
  collapse is a different concept, not TM's compact mode
- ❌ **Always on top** — setting + tray-menu toggle (`SetWindowPos(HWND_TOPMOST)` via the gpui
  `HasWindowHandle` HWND)
- ❌ **Minimize on use** — hide the window after actions like "Switch to"
- ❌ **Hide when minimized** — wire minimize-to-tray behavior (tray exists; the minimize path
  isn't connected)
- (OS-owned, not replicable: Ctrl+Shift+Esc launch)

## Processes tab

Built: grouping (Apps/Background/Windows) + tree + caret + collapse, sort (3-state) / resize /
autofit / refit columns, Name (icon + friendly name), PID, CPU, Mem, Disk, Network (ETW net
worker, on-demand UAC), heat-tinted header totals, per-row util gradient, virtualization,
search (Ctrl+F), Run new task dialog (+ run-as), End task / End process tree, Delete key,
Efficiency mode (context menu), Net chip, status bar.

Missing:
- ❌ **Status column** (icon column: suspended/paused, efficiency leaf). Caveat: EcoQoS
  *readback* is broken on 24H2 (`GetProcessInformation(ProcessPowerThrottling)` → err 87,
  already documented) and suspended-state has no clean public API → partial/⚠️
- ❌ **GPU column** and ❌ **GPU engine column** (PDH `GPU Engine` / DXGI — heavy, see data layer)
- ❌ **Power usage** + ❌ **Power usage trend** columns (24H2) — ⚠️ TM energy-estimation is
  internal; no public API
- ❌ Header right-click **column menu** (show/hide the optional columns)
- ❌ Context-menu items: **Switch to** (foreground the app's window), **Go to details**,
  **Go to services**, **Search online**, **Properties**, **Create dump file**
- ❌ Flat (ungrouped) view toggle ("Group by type" off)
- ❌ Efficiency-mode **command-bar button** (TM shows it on the toolbar when an app is selected;
  NGTM has it only in the context menu)
- (NGTM additions beyond TM defaults, keep: PID column, heat totals/gradient)

## Performance tab - biggest gap (currently sparkline cards only)

> **Status 2026-12-12 — parity build landed (owner testing).** Sidebar (CPU / Memory /
> Disk 0..n / PDH real NICs / GPU, live value per item) + per-resource pages (graph +
> stat fields, device name top-right) DONE. CPU: current speed (PDH Processor Frequency),
> processes, threads, up time, model, base speed, sockets, cores, logical. Memory: in use /
> available / committed (x/y) / cached / paged / non-paged / total. Disk: model (storage
> descriptor), bus type, capacity (PDH volume letter + GetDiskFreeSpaceExW), active-time +
> transfer-rate graphs. Net: link speed (GetIfTable2) + rx/tx. GPU: utilization +
> dedicated/shared memory.
> Deviations: no Handles count (per-process syscall budget), no memory speed/slots/
> form-factor (SMBIOS unavailable in VM), no per-NIC cumulative totals, cache topology not
> shown (CPUID leaf 4 masked), GPU util = max over engine instances, GPU name pairing is
> rank-based (EnumDisplayDevices exposes no LUID).

- ❌ Per-resource **sidebar**: CPU / Memory / Disk 0..n / Ethernet·Wi-Fi per adapter / GPU 0..n
  (+ NPU on 24H2+ if an NPU exists; vGPU conditional)
- ❌ Page layout: large graph + stat fields beneath + device name top-right
- **CPU page:** ❌ fields — current Speed (GHz), Processes, Threads, Handles, Up time, model,
  Base speed, Sockets, Cores, Logical processors; ❌ "logical processors" per-core graph toggle
  (hover shows parked cores); ❌ Open Resource Monitor link; ❌ current clock GHz needs a small
  new data source
- **Memory page:** ❌ usage graph + ❌ "Memory composition" graph (In use / Modified / Standby /
  Free) + ❌ fields — In use, Available, Committed (x/y), Cached, Paged pool, Non-paged pool,
  Speed, Slots used, Form factor (SMBIOS; frequently missing — tolerate)
- **Disk pages (per physical disk):** ❌ Active-time graph + ❌ Transfer-rate graph + ❌ fields —
  model, media type (HDD/SSD/NVMe), capacity (data: volume→disk mapping + per-disk IO +
  storage-property queries)
- **Network pages (per adapter):** ❌ throughput graph + ❌ fields — adapter name, link speed
  (`GetIfTable2` already returns per-interface octets + speeds — cheapest item here)
- **GPU page:** ❌ engine graphs (3D / Copy / Video Decode / Video Processing, selectable),
  ❌ Dedicated + Shared GPU memory, ❌ GPU usage %, ❌ driver version/date + DirectX version,
  ❌ temperature (WDDM 2.4+, vendor-dependent ⚠️) — DXGI + PDH GPU counters, heavy
- ❌ NPU page (24H2+, conditional on hardware)
- ❌ Summary view (all-resource graphs in one page, double-click to zoom — newer builds)
- ❌ Graph right-click menus ("Change graph to", "Edit time")

## App history tab

- ❌ **Tab entirely missing**, plus its data layer: per-app CPU time + network usage accumulated
  over a date range; columns CPU time / Network (+ downloads, uploads, metered/non-metered via
  column selection); "Show history for all processes" setting
- ⚠️ TM's consumption tracking is internal — no public API. NGTM would need its own accumulation
  + persistence (settings-dir store). Heavy; Phase 5+ roadmap already lists it.

## Startup apps tab

Built: Name / Status / Command columns, Enable/Disable, column machinery, sort.

Missing:
- ❌ **Publisher** column
- ❌ **Startup impact** column (None / Not measured / Low / Medium / High) — ⚠️ TM boot telemetry
  is internal; no public API
- ❌ **Last BIOS time** (top-right of page) — ⚠️ firmware-internal
- ❌ Optional columns: **Startup type**, **Running now**, **Command** (have), **Disk I/O at
  startup**, **CPU at startup**, **Disabled time** — the last three are ⚠️ boot-telemetry-derived;
  Startup type / Running now are buildable
- ❌ Header right-click column menu
- ❌ Context menu: Open file location, Search online, Properties

## Users tab

Built: per-session rows with aggregated CPU/Mem, session-state labels, column machinery.

Missing:
- ❌ Per-user **process drill-down** (expand a user to see their processes)
- ❌ **Disconnect / Sign off** actions (wtsapi32 session APIs)
- ❌ "Show full account name" setting (lives in TM Settings)
- (Send message is a Win10-era item — verify against 24H2 before building)

## Details tab — NGTM has an inspector sheet, not the table

- ❌ TM-style **Details table**: all processes across all sessions; default columns Name, PID,
  Status, CPU, CPU time, Memory (active private) (± Active working set depending on build)
- ❌ **"Select columns"** dialog (~20 fields). Already available in NGTM's data layer: Command
  line, Image path name, User name, Session ID, Thread count, Handle count, I/O bytes (read/
  write), Working set, Commit size (private). Needs work: Base priority, Peak working set.
  Heavy: GPU, GPU engine, Dedicated GPU memory, Shared GPU memory.
- ❌ Right-click actions: End task / End process tree (have on Processes — wire here),
  **Set priority** (SetPriorityClass + UI), **Set affinity** (Get/SetProcessAffinityMask + UI),
  **Create dump file** (MiniDumpWriteDump), **Open file location** (trivial), **Properties**,
  **Go to services** (cross-tab), Search online
- ❌ Column **drag-reorder** on Details (resize/sort machinery exists)
- Keep NGTM's details sheet as an addition; parity requires the table.
- (Architecture column is ARM-only — N/A on this x64 machine)

## Services tab

Built: Name / PID / Status (+ start type), Start / Stop / Restart, context menu, svchost
hosted-service names, on-demand UAC, error mapping, column machinery.

Missing:
- ❌ **Open Services** — launch services.msc (bottom-left link + context item)
- ❌ **Go to details** (cross-tab navigation with the pid selected)
- ❌ **Search online**
- ❌ **Properties** (opens services.msc scoped to that service)

## Settings (gear)

Built (NGTM): Dark/Light/System theme, 7 accents, row density, nav style, shortcut rebind
editor, toolbar-button toggles, persisted settings.ini.

Missing vs TM:
- ❌ **Default start page**
- ❌ **Real-time update speed**: High / Normal / Low / **Paused** (sampler tick multiplier + pause)
- ❌ **Always on top**
- ❌ **Minimize on use**
- ❌ **Hide when minimized**
- ❌ **Show full account name** (Users)
- ❌ **Show history for all processes** (App history)
- ✅ Appearance (dark/light) — covered by theme settings

## Cross-cutting

- ❌ Header right-click **column menu** on list tabs (Processes / Details / Startup at minimum)
- ❌ Per-page search boxes — TM's search filters the current page; NGTM has it on Processes ✅
  (other pages: verify against 24H2 before building)
- ✅ Sort / resize / autofit / refit machinery on every list tab
- ✅ Run new task is Processes-only in TM — matches

---

## New data-layer prerequisites (platform work)

1. **GPU** (heavy): DXGI adapter enumeration + PDH `GPU Engine` / `GPU Adapter Memory` /
   `GPU Process Memory` counters — machine-wide page, engine graphs, per-process GPU columns
2. **Per-disk**: volume→physical-disk mapping + per-disk IO (IOCTL_DISK_PERFORMANCE / PDH
   PhysicalDisk) + media type / capacity / model (storage property, GetDiskFreeSpaceEx)
3. **Memory composition**: Standby / Modified / Free via PDH Memory counters or
   NtQuerySystemInformation
4. **CPU current clock**: GHz sampling (small new source)
5. **Priority / affinity**: Get/SetPriorityClass, Get/SetProcessAffinityMask (+ rights/UAC for
   foreign processes)
6. **Dump files**: MiniDumpWriteDump (dbghelp); protected processes will fail (TM too)
7. **Sessions**: wtsapi32 Disconnect / Sign off
8. Trivial: GetTickCount64 uptime; totals aggregation from existing per-pid data
9. ⚠️ **App history consumption**: self-accumulation + persistence (no public API)
10. ⚠️ **Startup boot telemetry** (impact / disk-CPU at startup) + **Last BIOS time**: no public
    API — approximate or document deviation
11. ⚠️ **Power usage / trend**: no public API
12. ⚠️ **Efficiency-mode readback on 24H2**: broken OS API (err 87) — set path works, icon state
    unavailable

## Documented deviations (decide with owner)

- Power usage & trend, startup impact / disk-CPU-at-startup, Last BIOS time, app-history
  consumption, GPU temperature reliability → TM-internal telemetry; either approximate, omit,
  or clearly mark as NGTM-extensions.
- Ctrl+Shift+Esc remains OS-owned.