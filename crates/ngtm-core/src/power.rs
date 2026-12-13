//! App-triggered power control (Phase 7.4): the pure ref-counted state machine behind
//! rules.ini `power_plan` / `keep_awake`. The platform layer performs the actual Win32
//! calls (powrprof scheme switch, SetThreadExecutionState); this module only decides WHEN.
//!
//! Semantics (roadmap 7.4): overlapping watched apps restore the original power scheme
//! only after the LAST watched pid exits; graceful NGTM exit restores too
//! ([`PowerTracker::restore_on_exit`]). Pure logic — fully unit-testable, no OS calls.

/// What the platform layer should do on a tracker transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PowerEvent {
    /// First watcher arrived: switch to the plan (None = keep the current scheme) and
    /// assert keep-awake when requested. `original_plan` is the scheme to restore later
    /// (the UI captures it from the platform on first activation).
    Activate {
        plan: Option<String>,
        keep_awake: bool,
        original_plan: Option<String>,
    },
    /// Last watcher left (or graceful exit): restore `original_plan` (None = leave the
    /// current scheme alone) and release keep-awake when it was asserted.
    Restore {
        original_plan: Option<String>,
        release_awake: bool,
    },
}

/// Ref-counted power triggers: one watcher per watched pid, per-rule plan/awake flags.
#[derive(Debug, Default)]
pub struct PowerTracker {
    watchers: Vec<(u32, Option<String>, bool)>,
    original_plan: Option<String>,
    awake_asserted: bool,
}

impl PowerTracker {
    /// Watch `pid` with the rule's plan/keep-awake. Returns the transition to apply:
    /// Some(Activate) on the first watcher, None when another watcher is already active
    /// (the plan/awake of later watchers never downgrades an active state).
    pub fn add(&mut self, pid: u32, plan: Option<&str>, keep_awake: bool) -> Option<PowerEvent> {
        if self.watchers.iter().any(|(p, _, _)| *p == pid) {
            return None;
        }
        self.watchers.push((pid, plan.map(|s| s.to_string()), keep_awake));
        if self.watchers.len() > 1 {
            return None;
        }
        Some(PowerEvent::Activate {
            plan: self.watchers[0].1.clone(),
            keep_awake: self.watchers[0].2,
            original_plan: self.original_plan.clone(),
        })
    }

    /// Stop watching `pid`. Returns Some(Restore) only when the LAST watcher left.
    pub fn remove(&mut self, pid: u32) -> Option<PowerEvent> {
        let before = self.watchers.len();
        self.watchers.retain(|(p, _, _)| *p != pid);
        if self.watchers.len() == before || !self.watchers.is_empty() {
            return None;
        }
        let release = self.awake_asserted;
        self.awake_asserted = false;
        Some(PowerEvent::Restore {
            original_plan: self.original_plan.clone(),
            release_awake: release,
        })
    }

    /// The UI records the machine's current scheme here (captured once on first
    /// activation) so the final restore can put it back.
    pub fn set_original_plan(&mut self, guid: &str) {
        if self.original_plan.is_none() {
            self.original_plan = Some(guid.to_string());
        }
    }

    /// Mark keep-awake as asserted (after the platform call succeeded).
    pub fn mark_awake(&mut self, on: bool) {
        self.awake_asserted = on;
    }

    /// Graceful exit: restore even when watchers remain (the process is going away).
    pub fn restore_on_exit(&mut self) -> Option<PowerEvent> {
        if self.watchers.is_empty() && !self.awake_asserted {
            return None;
        }
        let release = self.awake_asserted;
        self.watchers.clear();
        self.awake_asserted = false;
        Some(PowerEvent::Restore {
            original_plan: self.original_plan.clone(),
            release_awake: release,
        })
    }

    pub fn active(&self) -> bool {
        !self.watchers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_watcher_activates_later_ones_do_not() {
        let mut t = PowerTracker::default();
        match t.add(100, Some("guid-a"), true) {
            Some(PowerEvent::Activate { plan, keep_awake, .. }) => {
                assert_eq!(plan.as_deref(), Some("guid-a"));
                assert!(keep_awake);
            }
            other => panic!("expected Activate, got {other:?}"),
        }
        assert!(t.add(200, Some("guid-b"), false).is_none(), "second watcher: no event");
        assert!(t.active());
    }

    #[test]
    fn restore_only_after_the_last_watcher() {
        let mut t = PowerTracker::default();
        t.set_original_plan("guid-orig");
        t.add(100, Some("guid-a"), true);
        t.mark_awake(true); // UI marks after the platform SetThreadExecutionState succeeds
        t.add(200, None, false);
        assert!(t.remove(100).is_none(), "one watcher left: no restore");
        match t.remove(200) {
            Some(PowerEvent::Restore { original_plan, release_awake }) => {
                assert_eq!(original_plan.as_deref(), Some("guid-orig"));
                assert!(release_awake);
            }
            other => panic!("expected Restore, got {other:?}"),
        }
        assert!(!t.active());
        assert!(t.remove(200).is_none(), "removing an unknown pid: no event");
    }

    #[test]
    fn duplicate_add_is_inert_and_exit_restores_with_watchers() {
        let mut t = PowerTracker::default();
        t.add(100, None, false);
        assert!(t.add(100, None, false).is_none(), "duplicate watcher: inert");
        // Graceful exit with watchers still active must restore.
        match t.restore_on_exit() {
            Some(PowerEvent::Restore { .. }) => {}
            other => panic!("expected Restore on exit, got {other:?}"),
        }
        assert!(!t.active());
        assert!(t.restore_on_exit().is_none(), "second exit: nothing to restore");
    }

    #[test]
    fn keep_awake_releases_only_once() {
        let mut t = PowerTracker::default();
        t.add(100, None, true);
        t.mark_awake(true);
        let ev = t.remove(100).expect("restore");
        match ev {
            PowerEvent::Restore { release_awake, .. } => assert!(release_awake),
            other => panic!("{other:?}"),
        }
        // awake_asserted cleared: a later remove of a ghost pid stays silent.
        assert!(t.remove(100).is_none());
    }
}