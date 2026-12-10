# NGTM — Handoff

## Current state (2026-12-10)

- **Phase:** 0 — Foundations. Record structure created; git initialized.
- **Last commit:** see `git log -1` (initial docs commit).
- **Toolchain:** Rust MSVC verified (hello-world links + runs). cargo/rustc/git/cmake/node present;
  no .NET, no `cl` on PATH (rustc finds the MSVC linker itself).
- **Nothing compiled yet.** No GPUI dependency pulled.

## Next task (exact)

**Chunk 0.2 — cargo workspace scaffold.** Create `ngtm-core`, `ngtm-platform`, `ngtm-ui`,
`ngtm-app` as workspace members with `main.rs`/`lib.rs` stubs, `.gitignore`, MIT `LICENSE`,
`README.md`, and build/test scripts. Keep Phase-0 deps at **zero external crates** so the build is
fast and offline-safe; add `windows-sys` in chunk 1.1 and GPUI in chunk 2.1. Verify with
`cargo build` + `cargo test`, then record the result in PLAN.md and commit.

## Gotchas

- **Clean-room is a hard rule.** Never paste Arke source into this repo. Design tokens are
  re-derived from observation (docs/design-tokens.md). Keep THIRD_PARTY_LICENSES.md accurate.
- **GPUI version churn.** `gpui` just hit 0.3.0 on crates.io; Arke pins a weekly Zed snapshot
  (`gpui-pre` 0.3.14) with patched Windows crates. Pin an exact version; vendor patches only if a
  Windows gap forces it. Budget time for API breakage.
- **`NtQuerySystemInformation` is undocumented.** Stable for decades but struct layouts can shift
  between Windows builds — use the grow-buffer probing technique and a compat shim.
- **PowerShell turns cargo stderr into NativeCommandError** (bogus exit=1). Under exec, wrap cargo
  in `cmd /c "... 2>&1"` or check `test result: ok` in the output, not just `$LASTEXITCODE`.
- **On-demand UAC** means standard-user mode may lack some data (command line, some IO). Design the
  UI to degrade gracefully, not error.
- Keep this file, VISION.md, PLAN.md, and docs/ current at the end of every task (AGENTS.md
  end-of-task protocol). Commit before reporting back.
