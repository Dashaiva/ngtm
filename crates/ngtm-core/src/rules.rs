//! Persistent process rules (Phase 7.2): declarative match → action rules, stored in
//! `%APPDATA%\NGTM\rules.ini`. Pure logic — the platform layer applies the actions, the UI
//! decides when to match (new-PID sampler diff). Zero dependencies, hand-written INI.
//!
//! A rule matches when EVERY specified key matches (AND); a rule with no match keys never
//! matches (degenerate rules are inert, never blanket). Malformed lines degrade to skipped
//! actions (R6) — the rest of the file still parses.

use std::path::Path;

/// One action a matched rule applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleAction {
    /// Win32 priority class value (see [`priority_class`] for the name aliases).
    Priority(u32),
    /// I/O priority hint: 0 very low, 1 low, 2 normal, 3 high (see [`io_priority`]).
    IoPriority(u8),
    /// Scheduler CPU-set ids (SetProcessDefaultCpuSets — soft, scheduler-friendly).
    SoftCpuSets(Vec<u32>),
    /// Hard affinity mask (SetProcessAffinityMask).
    HardAffinity(u64),
    /// EcoQoS (power throttling) override — 7.3.
    EcoQos(EcoQosMode),
}

/// EcoQoS override mode (rules.ini `ecoqos = …`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EcoQosMode {
    /// Leave throttling to the OS (no platform call — the OS decides).
    SystemDefault,
    /// Block power throttling (StateMask bit clear) — anti-stutter for background apps.
    ForceDisable,
    /// Force throttling on (Energy-Saver style).
    ForceEnable,
}

impl EcoQosMode {
    /// Parse `system_default` / `force_enable` / `force_disable` (case-insensitive).
    pub fn parse(s: &str) -> Option<EcoQosMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "system_default" | "default" => Some(EcoQosMode::SystemDefault),
            "force_enable" | "enable" => Some(EcoQosMode::ForceEnable),
            "force_disable" | "disable" => Some(EcoQosMode::ForceDisable),
            _ => None,
        }
    }
}

/// A declarative rule: match keys (AND) + ordered actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Section name in rules.ini (also the status-line label).
    pub name: String,
    /// Case-insensitive exact process-name match ("code.exe").
    pub match_name: Option<String>,
    /// Case-insensitive glob over the exe path (`*` any run, `?` one char).
    pub match_path: Option<String>,
    /// Case-insensitive substring of the command line.
    pub match_cmdline: Option<String>,
    pub actions: Vec<RuleAction>,
    /// 7.4: switch the active power scheme to this GUID while any matched pid is alive
    /// (ref-counted; the last exit restores the original).
    pub power_plan: Option<String>,
    /// 7.4: inhibit sleep while any matched pid is alive (ref-counted).
    pub keep_awake: bool,
}

// ---------------------------------------------------------------------------
// Value parsers (names + numbers; all degrade to None on junk).
// ---------------------------------------------------------------------------

/// Win32 priority-class names → values (idle/below/above-normal/normal/high/realtime).
pub fn priority_class(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "idle" => Some(0x0040),
        "below_normal" | "belownormal" => Some(0x4000),
        "above_normal" | "abovenormal" => Some(0x8000),
        "normal" => Some(0x0020),
        "high" => Some(0x0080),
        "realtime" | "real_time" => Some(0x0100),
        _ => None,
    }
}

/// I/O priority hint names → NtSetInformationProcess(ProcessIoPriority) values.
pub fn io_priority(name: &str) -> Option<u8> {
    match name.trim().to_ascii_lowercase().as_str() {
        "very_low" | "verylow" => Some(0),
        "low" => Some(1),
        "normal" => Some(2),
        "high" => Some(3),
        _ => None,
    }
}

/// "0-3,8" / "5" / "0-7,12-15" → sorted-unique id list. Junk tokens are skipped; an
/// all-junk input yields None.
pub fn parse_cpu_sets(spec: &str) -> Option<Vec<u32>> {
    let mut out: Vec<u32> = Vec::new();
    for token in spec.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((a, b)) = token.split_once('-') {
            let (Ok(a), Ok(b)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) else {
                continue;
            };
            // Audit M5: cap the range — `0-999999999` from a malformed line must not
            // OOM the process. 1024 is far above any real CPU id.
            if a <= b && b <= 1024 {
                out.extend(a..=b);
            }
        } else if let Ok(v) = token.parse::<u32>() {
            out.push(v);
        }
    }
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Affinity mask: `0x…` hex or plain decimal. Zero degrades to None (audit M5: a zero
/// mask always fails SetProcessAffinityMask — better to drop the action than to apply it).
pub fn parse_mask(spec: &str) -> Option<u64> {
    let spec = spec.trim();
    let m = if let Some(hex) = spec.strip_prefix("0x").or_else(|| spec.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        spec.parse::<u64>().ok()
    };
    m.filter(|&m| m != 0)
}

// ---------------------------------------------------------------------------
// Matching.
// ---------------------------------------------------------------------------

/// Case-insensitive glob (`*` any run, `?` one char).
pub fn glob_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().map(|c| c.to_ascii_lowercase()).collect();
    let t: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let mut ti = 0usize;
    let mut pi = 0usize;
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Case-insensitive substring (ASCII fast path: no heap allocation per match; audit M5).
fn ci_contains(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.bytes().all(|b| b.is_ascii()) {
        hay.as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    } else {
        hay.to_ascii_lowercase().contains(&needle.to_ascii_lowercase())
    }
}

/// Does one rule match this process? All present keys must match (AND); no keys = no match.
pub fn rule_matches(rule: &Rule, name: &str, path: Option<&str>, cmdline: Option<&str>) -> bool {
    let mut any = false;
    if let Some(m) = &rule.match_name {
        any = true;
        // Audit M5: eq_ignore_ascii_case skips the per-match to_ascii_lowercase clones.
        if !m.trim().eq_ignore_ascii_case(name.trim()) {
            return false;
        }
    }
    if let Some(m) = &rule.match_path {
        any = true;
        match path {
            Some(p) if glob_match(m, p) => {}
            _ => return false,
        }
    }
    if let Some(m) = &rule.match_cmdline {
        any = true;
        match cmdline {
            Some(c) if ci_contains(c, m.trim()) => {}
            _ => return false,
        }
    }
    any
}

/// Indices of matching rules, in file order. (`enumerate()` indices are already unique —
/// the old `!out.contains(&i)` re-scan was dead weight; audit m2.)
pub fn matching_rules(rules: &[Rule], name: &str, path: Option<&str>, cmdline: Option<&str>) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, r) in rules.iter().enumerate() {
        if rule_matches(r, name, path, cmdline) {
            out.push(i);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// rules.ini parse / render.
// ---------------------------------------------------------------------------

/// Parse rules.ini text. Sections are `[rule-name]`; unknown keys and malformed values
/// degrade to skipped actions. A section with no usable actions is dropped.
pub fn parse_rules(text: &str) -> Vec<Rule> {
    let mut rules: Vec<Rule> = Vec::new();
    let mut cur: Option<Rule> = None;
    // Audit C4: the `[governor]` section is governor config, never a rule — skip it
    // explicitly so its keys can never leak into the rule list.
    let mut skip_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            if let Some(r) = cur.take() {
                // Audit C4: power-only rules (power_plan / keep_awake, no actions) are
                // real rules — the old `!actions.is_empty()` flush silently dropped them.
                if !r.actions.is_empty() || r.power_plan.is_some() || r.keep_awake {
                    rules.push(r);
                }
            }
            skip_section = rest.trim().eq_ignore_ascii_case("governor");
            if skip_section {
                continue;
            }
            cur = Some(Rule {
                name: rest.trim().to_string(),
                match_name: None,
                match_path: None,
                match_cmdline: None,
                actions: Vec::new(),
                power_plan: None,
                keep_awake: false,
            });
            continue;
        }
        if skip_section {
            continue;
        }
        if let Some(r) = cur.as_mut() {
            if let Some((key, val)) = line.split_once('=') {
                let key = key.trim().to_ascii_lowercase();
                let val = val.trim();
                if val.is_empty() {
                    continue;
                }
                match key.as_str() {
                    "match_name" => r.match_name = Some(val.to_string()),
                    "match_path" => r.match_path = Some(val.to_string()),
                    "match_cmdline" => r.match_cmdline = Some(val.to_string()),
                    "priority" => {
                        if let Some(v) = priority_class(val) {
                            r.actions.push(RuleAction::Priority(v));
                        }
                    }
                    "io_priority" => {
                        if let Some(v) = io_priority(val) {
                            r.actions.push(RuleAction::IoPriority(v));
                        }
                    }
                    "cpu_sets" => {
                        if let Some(v) = parse_cpu_sets(val) {
                            r.actions.push(RuleAction::SoftCpuSets(v));
                        }
                    }
                    "affinity" => {
                        if let Some(v) = parse_mask(val) {
                            r.actions.push(RuleAction::HardAffinity(v));
                        }
                    }
                    "ecoqos" => {
                        if let Some(v) = EcoQosMode::parse(val) {
                            r.actions.push(RuleAction::EcoQos(v));
                        }
                    }
                    "power_plan" => r.power_plan = Some(val.to_string()),
                    "keep_awake" => {
                        // Audit nit: "on" accepted here too (governor.rs parity).
                        r.keep_awake = matches!(
                            val.trim().to_ascii_lowercase().as_str(),
                            "true" | "1" | "yes" | "on"
                        )
                    }
                    _ => {} // unknown key: degrade silently
                }
            }
        }
    }
    if let Some(r) = cur {
        if !r.actions.is_empty() || r.power_plan.is_some() || r.keep_awake {
            rules.push(r);
        }
    }
    rules
}

/// Render rules back to rules.ini text (round-trips with [`parse_rules`]).
pub fn render_rules(rules: &[Rule]) -> String {
    let mut out = String::new();
    out.push_str("; NGTM process rules — applied to new processes by the resident engine.\n");
    out.push_str("; Keys: match_name, match_path (glob), match_cmdline (substring),\n");
    out.push_str(";       priority (idle/below_normal/normal/high/realtime), io_priority,\n");
    out.push_str(";       cpu_sets (e.g. 0-3,8), affinity (0x hex or decimal),\n");
    out.push_str(";       ecoqos (system_default/force_enable/force_disable).\n");
    for r in rules {
        out.push_str(&format!("\n[{}]\n", r.name));
        if let Some(m) = &r.match_name {
            out.push_str(&format!("match_name = {m}\n"));
        }
        if let Some(m) = &r.match_path {
            out.push_str(&format!("match_path = {m}\n"));
        }
        if let Some(m) = &r.match_cmdline {
            out.push_str(&format!("match_cmdline = {m}\n"));
        }
        for a in &r.actions {
            match a {
                RuleAction::Priority(v) => {
                    let name = match *v {
                        0x0040 => "idle",
                        0x4000 => "below_normal",
                        0x8000 => "above_normal",
                        0x0020 => "normal",
                        0x0080 => "high",
                        0x0100 => "realtime",
                        _ => "normal",
                    };
                    out.push_str(&format!("priority = {name}\n"));
                }
                RuleAction::IoPriority(v) => {
                    let name = match v {
                        0 => "very_low",
                        1 => "low",
                        2 => "normal",
                        _ => "high",
                    };
                    out.push_str(&format!("io_priority = {name}\n"));
                }
                RuleAction::SoftCpuSets(ids) => {
                    out.push_str(&format!(
                        "cpu_sets = {}\n",
                        ids.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
                    ));
                }
                RuleAction::HardAffinity(mask) => {
                    out.push_str(&format!("affinity = {mask:#X}\n"));
                }
                RuleAction::EcoQos(mode) => {
                    let name = match mode {
                        EcoQosMode::SystemDefault => "system_default",
                        EcoQosMode::ForceEnable => "force_enable",
                        EcoQosMode::ForceDisable => "force_disable",
                    };
                    out.push_str(&format!("ecoqos = {name}\n"));
                }
            }
        }
        if let Some(p) = &r.power_plan {
            out.push_str(&format!("power_plan = {p}\n"));
        }
        if r.keep_awake {
            out.push_str("keep_awake = true\n");
        }
    }
    out
}

/// Load rules from `path`. A missing file degrades to an empty list (first run); read
/// errors surface to the caller (the UI logs them, never panics).
pub fn load_rules(path: &Path) -> std::io::Result<Vec<Rule>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse_rules(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Save rules to `path` (parent dirs are the caller's responsibility).
pub fn save_rules(rules: &[Rule], path: &Path) -> std::io::Result<()> {
    std::fs::write(path, render_rules(rules))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_parsers() {
        assert_eq!(priority_class("high"), Some(0x80));
        assert_eq!(priority_class("HIGH"), Some(0x80));
        assert_eq!(priority_class("below_normal"), Some(0x4000));
        assert_eq!(priority_class("junk"), None);
        assert_eq!(io_priority("very_low"), Some(0));
        assert_eq!(io_priority("high"), Some(3));
        assert_eq!(io_priority("junk"), None);
        assert_eq!(parse_cpu_sets("0-3,8"), Some(vec![0, 1, 2, 3, 8]));
        assert_eq!(parse_cpu_sets("5,5,5"), Some(vec![5]));
        assert_eq!(parse_cpu_sets("junk"), None);
        // Audit M5: malformed huge ranges degrade, never OOM.
        assert_eq!(parse_cpu_sets("0-999999999"), None);
        assert_eq!(parse_mask("0xFFFF"), Some(0xFFFF));
        assert_eq!(parse_mask("255"), Some(255));
        assert_eq!(parse_mask("0"), None, "zero mask degrades (always fails SetProcessAffinityMask)");
        assert_eq!(parse_mask("junk"), None);
        // Audit M5: above_normal parses.
        assert_eq!(priority_class("above_normal"), Some(0x8000));
        assert_eq!(priority_class("AboveNormal"), Some(0x8000));
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("C:\\tools\\*build.exe", "C:\\tools\\a\\b\\build.exe"));
        // `*` matches the empty run too (no stray backslash in the pattern).
        assert!(glob_match("C:\\tools\\*build.exe", "C:\\tools\\build.exe"));
        assert!(!glob_match("C:\\tools\\*\\build.exe", "D:\\tools\\a\\build.exe"));
        assert!(glob_match("chrome?.exe", "chrome9.exe"));
        assert!(!glob_match("chrome?.exe", "chrome.exe"));
        // Case-insensitive both sides.
        assert!(glob_match("C:\\*\\NOTEPAD.EXE", "c:\\win\\notepad.exe"));
    }

    #[test]
    fn rule_matching_is_and_of_present_keys() {
        let r = Rule {
            name: "t".into(),
            match_name: Some("code.exe".into()),
            match_path: None,
            match_cmdline: Some("--watch".into()),
            actions: vec![],
            power_plan: None,
            keep_awake: false,
        };
        assert!(rule_matches(&r, "CODE.EXE", None, Some("code.exe --watch x")));
        assert!(!rule_matches(&r, "code.exe", None, Some("code.exe")));
        assert!(!rule_matches(&r, "other.exe", None, Some("--watch")));
        // No keys = inert.
        let inert = Rule { name: "i".into(), match_name: None, match_path: None, match_cmdline: None, actions: vec![], power_plan: None, keep_awake: false };
        assert!(!rule_matches(&inert, "anything.exe", Some("p"), Some("c")));
        // Path glob key works alone.
        let rp = Rule { name: "p".into(), match_name: None, match_path: Some("*\\git.exe".into()), match_cmdline: None, actions: vec![], power_plan: None, keep_awake: false };
        assert!(rule_matches(&rp, "git.exe", Some("C:\\Program Files\\Git\\git.exe"), None));
        assert!(!rule_matches(&rp, "git.exe", None, None));
    }

    #[test]
    fn ini_round_trip_and_degradation() {
        let text = "\
; comment
[builder]
match_name = code.exe
match_path = C:\\tools\\*\\code.exe
priority = high
io_priority = low
cpu_sets = 0-3,8
affinity = 0xFFFF
ecoqos = force_disable
power_plan = {FECF727C-5E3F-4F1E-9B46-1E3F5A2B8F6C}
keep_awake = true

[broken]
match_name = x.exe
priority = nonsense
cpu_sets = ???

[empty]
";
        let rules = parse_rules(text);
        assert_eq!(rules.len(), 1, "only the section with usable actions survives");
        assert_eq!(rules[0].name, "builder");
        assert_eq!(rules[0].actions.len(), 5);
        assert_eq!(rules[0].actions[0], RuleAction::Priority(0x80));
        assert_eq!(rules[0].actions[1], RuleAction::IoPriority(1));
        assert_eq!(rules[0].actions[2], RuleAction::SoftCpuSets(vec![0, 1, 2, 3, 8]));
        assert_eq!(rules[0].actions[3], RuleAction::HardAffinity(0xFFFF));
        assert_eq!(rules[0].actions[4], RuleAction::EcoQos(EcoQosMode::ForceDisable));
        assert_eq!(
            rules[0].power_plan.as_deref(),
            Some("{FECF727C-5E3F-4F1E-9B46-1E3F5A2B8F6C}")
        );
        assert!(rules[0].keep_awake);
        // "broken" has match_name but zero usable actions -> dropped.
        assert!(rules.iter().all(|r| r.name != "broken"));
        // Round-trip: render -> parse yields the same rules.
        let rendered = render_rules(&rules);
        assert_eq!(parse_rules(&rendered), rules);
    }

    /// Audit C4: power-only rules survive the flush; the [governor] section is never
    /// parsed as a rule; keep_awake accepts "on" (governor parity).
    #[test]
    fn power_only_rules_survive_and_governor_section_skipped() {
        let text = "\
[governor]
enabled = true
threshold_pct = 50

[plan-switch]
match_name = game.exe
power_plan = {FECF727C-5E3F-4F1E-9B46-1E3F5A2B8F6C}

[awake]
match_name = backup.exe
keep_awake = on
";
        let rules = parse_rules(text);
        assert_eq!(rules.len(), 2, "governor section skipped, power-only rules kept");
        assert_eq!(rules[0].name, "plan-switch");
        assert!(rules[0].actions.is_empty());
        assert!(rules[0].power_plan.is_some());
        assert_eq!(rules[1].name, "awake");
        assert!(rules[1].keep_awake);
        // Round-trips.
        assert_eq!(parse_rules(&render_rules(&rules)), rules);
    }

    #[test]
    fn load_missing_file_degrades_empty() {
        let dir = std::env::temp_dir().join("ngtm-rules-test-missing");
        let _ = std::fs::remove_dir_all(&dir);
        let rules = load_rules(&dir.join("nope").join("rules.ini")).unwrap();
        assert!(rules.is_empty());
    }
}