# NGTM — Risk Register

Severity: 🔴 high · 🟡 medium · 🟢 low. Each risk has a mitigation and an owner.

| # | Risk | Sev | Mitigation | Owner |
|---|------|-----|------------|-------|
| R1 | **GPUI version churn** — API moves fast between Zed snapshots; `gpui` 0.3.0 just landed; Arke pins a weekly snapshot + patches Windows crates. | 🔴 | Pin exact version; vendor patches under `third_party/` only if a Windows gap forces it; keep an egui fallback branch in mind. Budget time for breakage. | lead |
| R2 | **Win10 support vs GPUI** — GPUI's Windows path is developed mostly on Win11 (Mica etc.). | 🟡 | Arke claims Win10\|11 — follow its approach; test on a real Win10 box; solid-background fallback when Mica unavailable. | lead |
| R3 | **`NtQuerySystemInformation` is undocumented** — struct layouts can shift between Windows builds. | 🟡 | Grow-buffer probing (query with smaller size, enlarge on `INFO_LENGTH`), a compat shim per build, and tests across builds. It's used by every process tool — very stable in practice. | lead |
| R4 | **Per-process network needs ETW** — real-time ETW consumer adds complexity/overhead. | 🟡 | Phase it: Phase 1 ships system-wide graphs + per-PID TCP/UDP connection counts; per-process MB/s via ETW in Phase 4. | lead |
| R5 | **Command-line extraction** — needs PEB read or an undocumented `NtQueryInformationProcess` class; can fail on protected processes. | 🟡 | Spike in 2.6; degrade gracefully (blank + tooltip) when access denied; prefer documented paths. | lead |
| R6 | **Protected processes / anti-cheat** — can't open some processes (CSRSS, anti-cheat games). | 🟡 | Show name from bulk enumeration; gray out actions; never let one bad PID fail a tick. | lead |
| R7 | **Admin rights gaps** — on-demand UAC means standard-user mode lacks some data. | 🟡 | Design UI for partial data; prompt UAC only when an action truly needs it. | lead |
| R8 | **Hotkey collisions** — Ctrl+Shift+Esc is reserved by the system. | 🟢 | Pick our own (propose Ctrl+Alt+T, confirm); `RegisterHotKey` + handle failure by offering an alternative. | lead |
| R9 | **GPUI memory footprint** — font caches + GPU resources could push idle RAM up. | 🟡 | Measure at chunk 2.1 (footprint gate); profile early; if it blows the budget, fall back to egui. | lead |
| R10 | **License hygiene** — clean-room must be real; Arke is AGPL-3.0. | 🟡 | No Arke source in repo; tokens re-derived from observation; keep THIRD_PARTY_LICENSES.md accurate; our license MIT (confirm with owner). | lead |
| R11 | **Fat-LTO build time** — `lto="fat"` + `codegen-units=1` is slow to iterate. | 🟢 | Use a `release-fast` profile (no LTO, incremental) for iteration; full `release` for size/perf numbers (Arke does this). | lead |
| R12 | **Single-instance + tray lifecycle** — multiple launches, tray exit vs window close. | 🟢 | Named mutex / single-instance pipe; define close-vs-minimize-to-tray behavior explicitly. | lead |

## Open confirmations for owner

- Our license = **MIT**? (clean-room assumed; Arke itself is AGPL-3.0.)
- Global hotkey choice (proposed **Ctrl+Alt+T**).
- App icon / branding direction.
