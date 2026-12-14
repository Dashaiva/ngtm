//! Phase 7.5 — the opt-in smart-restraint governor: a PURE state machine deciding when a
//! background CPU hog gets demoted one priority step (never below Below Normal) and when it
//! is restored. Zero OS calls, zero dependencies — the platform layer applies the decisions
//! (see `ngtm_platform::restraint`), and the UI feeds it one frame per sampler tick.
//!
//! Semantics (roadmap §6 chunk 7.5):
//! - Disabled by default; `[governor]` section of rules.ini opts in.
//! - Trigger: a non-foreground, non-whitelisted pid at/over `threshold_pct` CPU for
//!   `consecutive` consecutive ticks is demoted ONE step down the priority ladder.
//! - Restore: immediately when the pid's CPU drops back under the threshold, when it
//!   gains focus (foreground), or when it is whitelisted.
//! - `dry_run` observes and logs only — it never emits a mutation op.
//! - A bounded ring buffer keeps the last `LOG_CAP` events for the audit view.

use std::collections::{HashMap, VecDeque};

/// One step down the priority ladder; `None` = already at/below the floor (Below Normal /
/// Idle are never demoted further).
pub fn step_down(class: u32) -> Option<u32> {
    match class {
        0x0100 => Some(0x0080), // Realtime -> High
        0x0080 => Some(0x0020), // High -> Normal
        0x8000 => Some(0x0020), // Above Normal -> Normal (audit M4: was silently exempt)
        0x0020 => Some(0x4000), // Normal -> Below Normal
        _ => None,              // Below Normal / Idle / unknown: floor reached
    }
}

/// What the governor would do (or did) to one pid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GovAction {
    /// Demote one step (from -> to).
    Demote { from: u32, to: u32 },
    /// Restore the original priority class captured at demotion time.
    Restore { to: u32 },
}

/// One ring-buffered audit entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GovEntry {
    pub pid: u32,
    pub name: String,
    pub action: GovAction,
    /// True when the governor was in dry-run (nothing was actually applied).
    pub dry_run: bool,
}

/// Governor configuration (`[governor]` keys in rules.ini; all optional, defaults below).
#[derive(Debug, Clone, PartialEq)]
pub struct GovernorConfig {
    /// Master switch — OFF unless the user opts in (roadmap: "Disabled by default").
    pub enabled: bool,
    /// Observe-and-log only: no mutation ops are emitted while true.
    pub dry_run: bool,
    /// CPU% at/over which a pid counts as a hog.
    pub threshold_pct: f64,
    /// Consecutive over-threshold ticks required before acting.
    pub consecutive: u32,
    /// Process names (case-insensitive) that are never demoted.
    pub whitelist: Vec<String>,
}

impl Default for GovernorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dry_run: true,
            threshold_pct: 70.0,
            consecutive: 5,
            whitelist: Vec::new(),
        }
    }
}

/// Parse the `[governor]` section of rules.ini text. Junk values degrade to the default
/// (R6) — the rest of the file still parses.
pub fn parse_governor_config(text: &str) -> GovernorConfig {
    let mut cfg = GovernorConfig::default();
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            in_section = rest.trim().eq_ignore_ascii_case("governor");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        match key.as_str() {
            "enabled" => cfg.enabled = matches!(val.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"),
            "dry_run" => cfg.dry_run = matches!(val.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"),
            "threshold_pct" => {
                // Audit M4: junk degrades to the default — non-finite / out-of-range
                // values would make every pid hot (or none) forever.
                if let Ok(v) = val.parse::<f64>() {
                    if v.is_finite() && (1.0..=100.0).contains(&v) {
                        cfg.threshold_pct = v;
                    }
                }
            }
            "consecutive" => {
                if let Ok(v) = val.parse::<u32>() {
                    if v >= 1 {
                        cfg.consecutive = v;
                    }
                }
            }
            "whitelist" => {
                cfg.whitelist = val
                    .split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            _ => {} // unknown key: degrade silently
        }
    }
    cfg
}

/// Per-pid input for one tick (the UI gathers these from the frame + the lazy class cache).
/// `name` borrows the frame's string (audit M4: no per-tick clones).
#[derive(Debug, Clone)]
pub struct GovSample<'a> {
    pub pid: u32,
    pub name: &'a str,
    pub cpu_pct: f64,
    /// Current priority class from the UI's lazy cache; `None` = not yet read (the
    /// governor then defers the decision instead of guessing).
    pub class: Option<u32>,
}

/// The governor state machine.
#[derive(Debug, Default)]
pub struct Governor {
    cfg: GovernorConfig,
    /// pid -> consecutive over-threshold tick count.
    hot: HashMap<u32, u32>,
    /// pid -> the priority class to restore (captured at demotion time).
    demoted: HashMap<u32, u32>,
    log: VecDeque<GovEntry>,
}

/// Bounded audit log (ring buffer).
const LOG_CAP: usize = 64;

impl Governor {
    pub fn new(cfg: GovernorConfig) -> Self {
        Self {
            cfg,
            hot: HashMap::new(),
            demoted: HashMap::new(),
            log: VecDeque::new(),
        }
    }

    pub fn config(&self) -> &GovernorConfig {
        &self.cfg
    }

    pub fn set_config(&mut self, cfg: GovernorConfig) {
        // Audit m3: flipping dry_run (or enabled) invalidates any demotion bookkeeping —
        // dry-run pids were never actually demoted, so a later real Restore for them
        // would raise a priority nobody lowered.
        if cfg.dry_run != self.cfg.dry_run || cfg.enabled != self.cfg.enabled {
            self.hot.clear();
            self.demoted.clear();
        }
        self.cfg = cfg;
    }

    /// Feed one frame's samples; returns the mutation ops the UI must apply. Dry-run
    /// never emits ops — it only logs. Foreground and whitelisted pids are never demoted
    /// (and get restored if they were demoted before gaining focus/being whitelisted).
    pub fn tick(
        &mut self,
        foreground_pid: Option<u32>,
        samples: &[GovSample],
    ) -> Vec<(u32, GovAction)> {
        let mut ops = Vec::new();
        for s in samples {
            // Audit M4: eq_ignore_ascii_case is already case-insensitive — the old
            // to_ascii_lowercase clone allocated ~300 Strings per tick for nothing.
            let whitelisted = self.cfg.whitelist.iter().any(|w| w.eq_ignore_ascii_case(s.name));
            let is_fg = foreground_pid == Some(s.pid);
            let over = s.cpu_pct >= self.cfg.threshold_pct;

            // Restore paths: CPU dropped, gained focus, or whitelisted.
            if (!over || is_fg || whitelisted) && self.demoted.contains_key(&s.pid) {
                let to = self.demoted.remove(&s.pid).expect("just checked");
                self.hot.remove(&s.pid);
                self.push_log(GovEntry {
                    pid: s.pid,
                    name: s.name.to_string(),
                    action: GovAction::Restore { to },
                    dry_run: self.cfg.dry_run,
                });
                if !self.cfg.dry_run {
                    ops.push((s.pid, GovAction::Restore { to }));
                }
                continue;
            }

            // Hot-counter bookkeeping: only non-foreground, non-whitelisted hogs count.
            if !over || is_fg || whitelisted {
                self.hot.remove(&s.pid);
                continue;
            }
            *self.hot.entry(s.pid).or_insert(0) += 1;
            if *self.hot.get(&s.pid).expect("just incremented") < self.cfg.consecutive
                || self.demoted.contains_key(&s.pid)
            {
                continue;
            }
            let Some(class) = s.class else {
                continue; // class not read yet: defer, never guess
            };
            let Some(to) = step_down(class) else {
                continue; // floor reached
            };
            let from = class;
            self.demoted.insert(s.pid, from);
            let action = GovAction::Demote { from, to };
            self.push_log(GovEntry {
                pid: s.pid,
                name: s.name.to_string(),
                action: action.clone(),
                dry_run: self.cfg.dry_run,
            });
            if !self.cfg.dry_run {
                ops.push((s.pid, action));
            }
        }
        // Pids that vanished from the frame lose their counters (a restore is moot for a
        // dead process: the demoted entry goes too). Audit M4: skipped entirely when
        // there is nothing to retain — the idle governor allocates nothing per tick.
        if !self.hot.is_empty() || !self.demoted.is_empty() {
            let live: std::collections::HashSet<u32> = samples.iter().map(|s| s.pid).collect();
            self.hot.retain(|pid, _| live.contains(pid));
            self.demoted.retain(|pid, _| live.contains(pid));
        }
        ops
    }

    fn push_log(&mut self, entry: GovEntry) {
        if self.log.len() == LOG_CAP {
            self.log.pop_front();
        }
        self.log.push_back(entry);
    }

    /// Newest-first view of the audit log (for the UI).
    pub fn log(&self) -> impl DoubleEndedIterator<Item = &GovEntry> {
        self.log.iter().rev()
    }

    /// Demoted pids currently being restrained (for tests/status).
    pub fn restrained(&self) -> impl Iterator<Item = &u32> {
        self.demoted.keys()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pid: u32, name: &str, cpu: f64, class: Option<u32>) -> GovSample<'_> {
        GovSample {
            pid,
            name,
            cpu_pct: cpu,
            class,
        }
    }

    fn cfg(enabled: bool, dry_run: bool) -> GovernorConfig {
        GovernorConfig {
            enabled,
            dry_run,
            threshold_pct: 70.0,
            consecutive: 2,
            whitelist: Vec::new(),
        }
    }

    #[test]
    fn default_config_is_off_and_dry_run() {
        let c = GovernorConfig::default();
        assert!(!c.enabled, "governor is opt-in");
        assert!(c.dry_run, "dry-run first");
        assert_eq!(step_down(0x0100), Some(0x0080));
        assert_eq!(step_down(0x0080), Some(0x0020));
        assert_eq!(step_down(0x8000), Some(0x0020), "Above Normal demotes to Normal");
        assert_eq!(step_down(0x0020), Some(0x4000));
        assert_eq!(step_down(0x4000), None, "Below Normal is the floor");
        assert_eq!(step_down(0x0040), None, "Idle is below the floor");
    }

    #[test]
    fn consecutive_ticks_then_demote_one_step() {
        let mut g = Governor::new(cfg(true, false));
        let s = |cpu| sample(100, "miner.exe", cpu, Some(0x0080));
        assert!(g.tick(None, &[s(90.0)]).is_empty(), "tick 1: below consecutive");
        let ops = g.tick(None, &[s(90.0)]);
        assert_eq!(
            ops,
            vec![(100, GovAction::Demote { from: 0x0080, to: 0x0020 })],
            "tick 2 at/over threshold: demote one step"
        );
        assert!(g.restrained().any(|p| *p == 100));
    }

    #[test]
    fn foreground_and_whitelist_are_never_demoted() {
        let mut c = cfg(true, false);
        c.whitelist = vec!["protect.exe".into()];
        let mut g = Governor::new(c);
        // Foreground hog: never demoted.
        let ops = g.tick(Some(100), &vec![sample(100, "game.exe", 95.0, Some(0x0080)); 3]);
        assert!(ops.is_empty(), "foreground pid is never demoted");
        // Whitelisted hog: never demoted.
        let ops = g.tick(None, &vec![sample(200, "protect.exe", 95.0, Some(0x0080)); 3]);
        assert!(ops.is_empty(), "whitelisted pid is never demoted");
    }

    #[test]
    fn restore_on_cpu_drop_and_on_focus() {
        let mut g = Governor::new(cfg(true, false));
        g.tick(None, &[sample(100, "miner.exe", 90.0, Some(0x0020))]);
        let ops = g.tick(None, &[sample(100, "miner.exe", 90.0, Some(0x0020))]);
        assert_eq!(ops.len(), 1);
        // CPU drops: restore to the captured class.
        let ops = g.tick(None, &[sample(100, "miner.exe", 10.0, Some(0x4000))]);
        assert_eq!(
            ops,
            vec![(100, GovAction::Restore { to: 0x0020 })],
            "restore on CPU drop"
        );
        // Demote again, then gain focus: restore immediately.
        g.tick(None, &[sample(100, "miner.exe", 90.0, Some(0x0020))]);
        let ops = g.tick(None, &[sample(100, "miner.exe", 90.0, Some(0x0020))]);
        assert_eq!(ops.len(), 1);
        let ops = g.tick(Some(100), &[sample(100, "miner.exe", 90.0, Some(0x4000))]);
        assert_eq!(
            ops,
            vec![(100, GovAction::Restore { to: 0x0020 })],
            "restore on focus gain"
        );
    }

    #[test]
    fn dry_run_logs_but_never_mutates() {
        let mut g = Governor::new(cfg(true, true));
        let s = |cpu| sample(100, "miner.exe", cpu, Some(0x0080));
        assert!(g.tick(None, &[s(90.0), s(90.0)]).is_empty(), "dry-run emits no ops");
        let entries: Vec<&GovEntry> = g.log().collect();
        assert_eq!(entries.len(), 1, "dry-run still logs");
        assert!(entries[0].dry_run);
        assert_eq!(entries[0].action, GovAction::Demote { from: 0x0080, to: 0x0020 });
    }

    #[test]
    fn floor_and_unknown_class_are_respected() {
        let mut g = Governor::new(cfg(true, false));
        // Below Normal: already at the floor, no demote even when hot.
        let ops = g.tick(None, &vec![sample(100, "x.exe", 90.0, Some(0x4000)); 3]);
        assert!(ops.is_empty(), "floor reached: no demote");
        // Unknown class (not read yet): deferred, never guessed.
        let ops = g.tick(None, &vec![sample(200, "y.exe", 90.0, None); 3]);
        assert!(ops.is_empty(), "unknown class: defer");
    }

    #[test]
    fn config_parses_from_rules_ini_text() {
        let text = "[governor]\nenabled = true\ndry_run = false\nthreshold_pct = 50\nconsecutive = 3\nwhitelist = a.exe, B.exe\n[rule]\nmatch_name = x\npriority = high\n";
        let c = parse_governor_config(text);
        assert!(c.enabled && !c.dry_run);
        assert_eq!(c.threshold_pct, 50.0);
        assert_eq!(c.consecutive, 3);
        assert_eq!(c.whitelist, vec!["a.exe".to_string(), "b.exe".to_string()]);
        // Junk degrades to defaults.
        let c2 = parse_governor_config("[governor]\nenabled = yes\nthreshold_pct = junk\n");
        assert!(c2.enabled);
        assert_eq!(c2.threshold_pct, 70.0);
        // Audit M4: non-finite / out-of-range / zero values also degrade.
        let c3 = parse_governor_config("[governor]\nthreshold_pct = nan\nconsecutive = 0\n");
        assert_eq!(c3.threshold_pct, 70.0);
        assert_eq!(c3.consecutive, 5);
        let c4 = parse_governor_config("[governor]\nthreshold_pct = 0\n");
        assert_eq!(c4.threshold_pct, 70.0);
        // No section: defaults.
        assert_eq!(parse_governor_config("[rule]\nenabled = true\n"), GovernorConfig::default());
    }

    /// Audit m3: flipping dry_run (or enabled) clears demotion bookkeeping — a dry-run
    /// pid must never later receive a real Restore.
    #[test]
    fn set_config_flip_clears_bookkeeping() {
        let mut g = Governor::new(cfg(true, true));
        let s = |cpu| sample(100, "miner.exe", cpu, Some(0x0080));
        g.tick(None, &[s(90.0), s(90.0)]); // logged in dry-run, demoted map filled
        assert!(g.restrained().any(|p| *p == 100));
        let live = cfg(true, false);
        g.set_config(live);
        assert!(!g.restrained().any(|p| *p == 100), "dry-run pid cleared on flip");
        // A subsequent drop must NOT emit a Restore for the never-demoted pid.
        let ops = g.tick(None, &[sample(100, "miner.exe", 10.0, Some(0x0020))]);
        assert!(ops.is_empty(), "no phantom restore after dry-run flip");
    }

    #[test]
    fn log_is_bounded() {
        let mut g = Governor::new(cfg(true, false));
        // Two hot ticks per pid: the 2nd demotes (consecutive = 2) -> one log entry each.
        for i in 0..(LOG_CAP as u32 + 10) {
            g.tick(None, &[sample(i, "x.exe", 90.0, Some(0x0080))]);
            g.tick(None, &[sample(i, "x.exe", 90.0, Some(0x0080))]);
        }
        assert_eq!(g.log().count(), LOG_CAP, "ring buffer stays bounded");
    }
}
