# NGTM — Next Gen Task Manager

A Windows Task Manager replacement: smaller, faster, more responsive — full Task Manager
functionality plus Arke-style quality of life. Built in Rust with a GPU-rendered UI, sampling the
system through native NT/Win32 APIs (no WMI/PDH).

- **License:** MIT (clean-room; see `VISION.md`).
- **Target:** Windows 10 21H2+ / Windows 11, x64 + ARM64.
- **Docs:** `VISION.md` (goals/decisions) · `PLAN.md` (chunk board) · `HANDOFF.md` (current state) ·
  `docs/` (risks, benchmarks, design tokens).

## Build

```powershell
cargo build            # debug
cargo test             # headless tests (no window needed)
cargo run -- --list    # dump the process table once
cargo run -- --bench 50# benchmark sampling tick cost
cargo run -- --watch   # live CPU%/disk per process, 1s interval
```

## Crate layout (mirrors Arke's layering)

- `ngtm-core` — sampling engine + process model + pure delta math. No UI, no OS deps.
- `ngtm-platform` — every OS call behind neutral functions (Windows: Toolhelp/NT).
- `ngtm-ui` — design tokens + GPUI widgets (Phase 2).
- `ngtm-app` — windows, pages, settings, glue; `ngtm.exe` is the binary.

Dependencies point down this list only. Only `ngtm-app`/`ngtm-ui` will touch GPUI.
