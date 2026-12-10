# NGTM â€” Risk Register

Severity: ðŸ”´ high Â· ðŸŸ¡ medium Â· ðŸŸ¢ low. Each risk has a mitigation and an owner.

| # | Risk | Sev | Mitigation | Owner |
|---|------|-----|------------|-------|
| R1 | **GPUI version churn** â€” API moves fast between Zed snapshots; `gpui` 0.3.0 just landed; Arke pins a weekly snapshot + patches Windows crates. | ðŸ”´ | Pin exact version; vendor patches under `third_party/` only if a Windows gap forces it; keep an egui fallback branch in mind. Budget time for breakage. | lead |
| R2 | **Win10 support vs GPUI** â€” GPUI's Windows path is developed mostly on Win11 (Mica etc.). | ðŸŸ¡ | Arke claims Win10\|11 â€” follow its approach; test on a real Win10 box; solid-background fallback when Mica unavailable. | lead |
| R3 | **`NtQuerySystemInformation` is undocumented** â€” struct layouts can shift between Windows builds. | ðŸŸ¡ | Grow-buffer probing (query with smaller size, enlarge on `INFO_LENGTH`), a compat shim per build, and tests across builds. It's used by every process tool â€” very stable in practice. | lead |
| R4 | **Per-process network needs ETW** â€” real-time ETW consumer adds complexity/overhead. | ðŸŸ¡ | Phase it: Phase 1 ships system-wide graphs + per-PID TCP/UDP connection counts; per-process MB/s via ETW in Phase 4. | lead |
| R5 | **Command-line extraction** â€” needs PEB read or an undocumented `NtQueryInformationProcess` class; can fail on protected processes. | ðŸŸ¡ | Spike in 2.6; degrade gracefully (blank + tooltip) when access denied; prefer documented paths. | lead |
| R6 | **Protected processes / anti-cheat** â€” can't open some processes (CSRSS, anti-cheat games). | ðŸŸ¡ | Show name from bulk enumeration; gray out actions; never let one bad PID fail a tick. | lead |
| R7 | **Admin rights gaps** â€” on-demand UAC means standard-user mode lacks some data. | ðŸŸ¡ | Design UI for partial data; prompt UAC only when an action truly needs it. | lead |
| R8 | **Hotkey collisions** â€” Ctrl+Shift+Esc is reserved by the system. | ðŸŸ¢ | Pick our own (propose Ctrl+Alt+T, confirm); `RegisterHotKey` + handle failure by offering an alternative. | lead |
| R9 | **GPUI memory footprint** â€” font caches + GPU resources could push idle RAM up. | ðŸŸ¡ | Measure at chunk 2.1 (footprint gate); profile early; if it blows the budget, fall back to egui. | lead |
| R10 | **License hygiene** â€” clean-room must be real; Arke is AGPL-3.0. | ðŸŸ¡ | No Arke source in repo; tokens re-derived from observation; keep THIRD_PARTY_LICENSES.md accurate; our license MIT (confirm with owner). | lead |
| R11 | **Fat-LTO build time** â€” `lto="fat"` + `codegen-units=1` is slow to iterate. | ðŸŸ¢ | Use a `release-fast` profile (no LTO, incremental) for iteration; full `release` for size/perf numbers (Arke does this). | lead |
| R12 | **Single-instance + tray lifecycle** â€” multiple launches, tray exit vs window close. | ðŸŸ¢ | Named mutex / single-instance pipe; define close-vs-minimize-to-tray behavior explicitly. | lead |

## Confirmations (resolved 2026-12-10)

- **License = MIT.** Owner: 'Do we need one? If so, sure.' -> yes (public distribution via GitHub Releases/Scoop); clean-room keeps Arke's AGPL from binding us.
- **Hotkey = Ctrl+Alt+T.** Owner: ok.
- **Icon = Arke-style:** telemetry/graph motif with 'NGTM' in smaller letters. Follow Arke branding.

