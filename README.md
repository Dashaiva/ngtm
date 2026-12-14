# NGTM — Next Gen Task Manager

A Windows Task Manager replacement: smaller, faster, more responsive — full Task Manager
functionality plus Arke-style quality of life. Built in Rust with a GPU-rendered UI, sampling the
system through native NT/Win32 APIs (no WMI/PDH).

- **License:** MIT (clean-room; see `VISION.md`).
- **Target:** Windows 10 21H2+ / Windows 11, x64.
- **Docs:** `VISION.md` (goals/decisions) · `PLAN.md` (chunk board) · `HANDOFF.md` (current state) ·
  `docs/` (risks, benchmarks, design tokens).

## What you get

- **Processes** — live CPU%/memory/disk/net per process, app grouping, tree view, search,
  end/suspend/efficiency-mode, dump files, lock finder, wait-chain + stack inspection.
- **Performance** — CPU/RAM/disk/GPU graphs, per-core view, sensor rows (NVML + HWiNFO
  shared memory when present), detached click-through mini-graph.
- **Services / Startup / Users / Ports** — start/stop/restart, StartupApproved toggles
  (incl. machine-wide HKLM entries via an on-demand UAC child), scheduled-task visibility,
  session management, socket table with owner names.
- **Details** — command line, environment, modules, threads, wait chains, and a Security
  tab (token integrity, elevation, DEP/ASLR/CFG, Authenticode signature with a
  path/mtime/size cache).
- **Tray** — brand icon + up to 5 customizable metric icons (CPU/RAM/GPU temp/CPU temp/net),
  global hotkey, detached mini-graph.

## Build

```powershell
cargo build            # debug
cargo test             # headless tests (no window needed)
cargo run -- --list    # dump the process table once
cargo run -- --bench 50# benchmark sampling tick cost
cargo run -- --watch   # live CPU%/disk per process, 1s interval
```

## Run

Double-click `target\release\ngtm.exe` (or build with `cargo build --release`). The exe
carries the NGTM desktop + tray icons and version info. Settings persist to
`%APPDATA%\NGTM\settings.ini` (lenient key=value; safe to hand-edit while the app is closed).

Headless CLI modes (used by the elevated UAC child and for scripting): `--list`, `--tree`,
`--ports`, `--locks`, `--inspect`, `--svc`, `--set-run`, `--close-handle`, `--hist`,
`--bench`, `--watch`, `--sys`. Add `--json` where supported.

## Crate layout (mirrors Arke's layering)

- `ngtm-core` — sampling engine + process model + pure delta math. No UI, no OS deps.
- `ngtm-platform` — every OS call behind neutral functions (Windows: Toolhelp/NT/ETW/Win32).
- `ngtm-ui` — design tokens + GPUI widgets; headless test harness.
- `ngtm-app` — windows, pages, settings, glue; `ngtm.exe` is the binary.

Dependencies point down this list only. Only `ngtm-app`/`ngtm-ui` touch GPUI.