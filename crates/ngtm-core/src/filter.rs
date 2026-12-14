//! Structured omnibox filter tokens (5.4): plain substring search plus typed tokens
//! (`pid:`, `cpu:>10`, `mem:>500m`, `disk:>5`, `svc:`, `cmd:`, `state:`) and negation
//! (`-token`). Pure parsing + matching — zero deps, headless-testable.

/// Comparison operator for numeric tokens. `Eq` is also what `pid:` uses (exact).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Gt,
    Lt,
    Ge,
    Le,
    Eq,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// Plain substring against name / friendly name / pid text.
    Text,
    /// Exact pid match.
    Pid,
    /// CPU % threshold.
    Cpu,
    /// Working-set threshold in MiB.
    Mem,
    /// Disk throughput threshold in MiB/s.
    Disk,
    /// Substring against hosted-service labels.
    Svc,
    /// Substring against the command line (when cached).
    Cmd,
    /// Substring against the process state (when known).
    State,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub negated: bool,
    /// Lowercased operand for Text/Svc/Cmd/State.
    pub text: String,
    /// Parsed operand for Pid/Cpu/Mem/Disk.
    pub num: f64,
    /// Comparison for numeric kinds; `Eq` for Pid. Unused for text kinds.
    pub op: CmpOp,
}

/// Parse a query string into tokens. Whitespace-separated; a leading `-` negates;
/// `key:value` with a known key becomes a typed token. Anything that does not parse
/// (unknown key, bad number, empty value) degrades to a plain Text token — the filter
/// must never silently drop what the user typed.
pub fn parse_query(q: &str) -> Vec<Token> {
    let mut out = Vec::new();
    for part in q.split_whitespace() {
        let (negated, body) = match part.strip_prefix('-') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, part),
        };
        out.push(parse_token(body).with_negated(negated));
    }
    out
}

impl Token {
    fn with_negated(mut self, negated: bool) -> Token {
        self.negated = negated;
        self
    }

    fn text(s: &str) -> Token {
        Token {
            kind: TokenKind::Text,
            negated: false,
            text: s.to_lowercase(),
            num: 0.0,
            op: CmpOp::Eq,
        }
    }
}

fn parse_token(part: &str) -> Token {
    if let Some(ci) = part.find(':') {
        if ci > 0 {
            let key = part[..ci].to_ascii_lowercase();
            let value = &part[ci + 1..];
            if !value.is_empty() {
                match key.as_str() {
                    "pid" => {
                        if let Ok(n) = value.parse::<u32>() {
                            return Token {
                                kind: TokenKind::Pid,
                                negated: false,
                                text: String::new(),
                                num: n as f64,
                                op: CmpOp::Eq,
                            };
                        }
                    }
                    "cpu" | "mem" | "disk" => {
                        if let Some(t) = parse_numeric(&key, value) {
                            return t;
                        }
                    }
                    "svc" | "cmd" | "state" => {
                        let kind = match key.as_str() {
                            "svc" => TokenKind::Svc,
                            "cmd" => TokenKind::Cmd,
                            _ => TokenKind::State,
                        };
                        return Token {
                            kind,
                            negated: false,
                            text: value.to_lowercase(),
                            num: 0.0,
                            op: CmpOp::Eq,
                        };
                    }
                    _ => {}
                }
            }
        }
    }
    Token::text(part)
}

/// `>10`, `<5`, `>=10`, `<=10`, `=8`, or a bare number (treated as `>`). `mem:` accepts
/// k/m/g/t suffixes (scaled to MiB); `cpu:`/`disk:` are plain numbers.
fn parse_numeric(key: &str, value: &str) -> Option<Token> {
    let (op, rest) = if let Some(r) = value.strip_prefix(">=") {
        (CmpOp::Ge, r)
    } else if let Some(r) = value.strip_prefix("<=") {
        (CmpOp::Le, r)
    } else if let Some(r) = value.strip_prefix('>') {
        (CmpOp::Gt, r)
    } else if let Some(r) = value.strip_prefix('<') {
        (CmpOp::Lt, r)
    } else if let Some(r) = value.strip_prefix('=') {
        (CmpOp::Eq, r)
    } else {
        (CmpOp::Gt, value)
    };
    let lower = rest.to_ascii_lowercase();
    let (num_str, scale) = match key {
        "mem" => match lower.strip_suffix(['k', 'm', 'g', 't']) {
            Some(trimmed) if !trimmed.is_empty() => {
                let scale = match lower.chars().last().unwrap_or('m') {
                    'k' => 1.0 / 1024.0,
                    'm' => 1.0,
                    'g' => 1024.0,
                    _ => 1024.0 * 1024.0,
                };
                (trimmed, scale)
            }
            _ => (rest, 1.0),
        },
        _ => (rest, 1.0),
    };
    let base: f64 = num_str.trim().parse().ok()?;
    // Audit M2: "nan"/"inf" parse fine as f64 — reject them so they degrade to a Text
    // token instead of becoming a threshold nothing can ever satisfy.
    if !base.is_finite() {
        return None;
    }
    Some(Token {
        kind: match key {
            "cpu" => TokenKind::Cpu,
            "mem" => TokenKind::Mem,
            _ => TokenKind::Disk,
        },
        negated: false,
        text: String::new(),
        num: base * scale,
        op,
    })
}

/// Everything the matcher may look at. `None` means "not cached/loaded": a positive typed
/// token then never matches (the row cannot satisfy it), while a negated one passes.
pub struct MatchCtx<'a> {
    pub name: &'a str,
    pub friendly: Option<&'a str>,
    pub pid: u32,
    pub svc: Option<&'a str>,
    pub cmd: Option<&'a str>,
    pub state: Option<&'a str>,
    pub cpu: f64,
    pub mem_mib: f64,
    pub disk: f64,
}

/// All positive tokens must hit; every negated token must miss. An empty token list
/// matches everything (the UI treats that as "no filter").
pub fn matches(tokens: &[Token], ctx: &MatchCtx) -> bool {
    for t in tokens {
        let hit = token_hit(t, ctx);
        if t.negated {
            if hit {
                return false;
            }
        } else if !hit {
            return false;
        }
    }
    true
}

/// Zero-allocation ASCII case-insensitive substring test (audit M2: the old
/// `to_lowercase().contains()` allocated two Strings per row per token, ~1,800 allocs
/// per frame while searching). Non-ASCII needles fall back to the lowercased path.
fn ci_contains(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.bytes().all(|b| b.is_ascii()) {
        // Byte-window comparison: an ASCII needle can never match inside a multi-byte
        // UTF-8 sequence (continuation bytes are >= 0x80), so this is exact.
        hay.as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    } else {
        hay.to_lowercase().contains(needle)
    }
}

fn token_hit(t: &Token, ctx: &MatchCtx) -> bool {
    match t.kind {
        TokenKind::Text => {
            if ci_contains(ctx.name, &t.text) {
                return true;
            }
            if ctx.friendly.map_or(false, |f| ci_contains(f, &t.text)) {
                return true;
            }
            // Audit M2: only all-digit tokens can be a pid substring (a token with any
            // non-digit can never appear inside the decimal pid); format on the stack.
            if t.text.bytes().all(|b| b.is_ascii_digit()) {
                let mut pid_buf = [0u8; 10];
                let s = pid_digits(ctx.pid, &mut pid_buf);
                return s.contains(t.text.as_str());
            }
            false
        }
        TokenKind::Pid => (ctx.pid as f64) == t.num,
        TokenKind::Cpu => cmp(t.op, ctx.cpu, t.num),
        TokenKind::Mem => cmp(t.op, ctx.mem_mib, t.num),
        TokenKind::Disk => cmp(t.op, ctx.disk, t.num),
        TokenKind::Svc => ctx.svc.map_or(false, |s| ci_contains(s, &t.text)),
        TokenKind::Cmd => ctx.cmd.map_or(false, |c| ci_contains(c, &t.text)),
        TokenKind::State => ctx.state.map_or(false, |s| ci_contains(s, &t.text)),
    }
}

/// Minimal decimal formatter into a caller's stack buffer (no heap). Returns the digit
/// slice as a &str borrowed from the buffer.
fn pid_digits(n: u32, buf: &mut [u8; 10]) -> &str {
    let mut i = 10usize;
    if n == 0 {
        buf[9] = b'0';
    } else {
        let mut v = n;
        while v > 0 && i > 0 {
            i -= 1;
            buf[i] = b'0' + (v % 10) as u8;
            v /= 10;
        }
    }
    // SAFETY-free: the bytes written above are all ASCII digits (or the single '0').
    std::str::from_utf8(&buf[i..10]).unwrap_or("")
}

#[inline]
fn cmp(op: CmpOp, value: f64, threshold: f64) -> bool {
    match op {
        CmpOp::Gt => value > threshold,
        CmpOp::Lt => value < threshold,
        CmpOp::Ge => value >= threshold,
        CmpOp::Le => value <= threshold,
        CmpOp::Eq => value == threshold,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(name: &str, pid: u32) -> MatchCtx<'_> {
        MatchCtx {
            name,
            friendly: None,
            pid,
            svc: None,
            cmd: None,
            state: None,
            cpu: 12.0,
            mem_mib: 500.0,
            disk: 3.0,
        }
    }

    #[test]
    fn plain_text_tokens() {
        let t = parse_query("chrome helper");
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].kind, TokenKind::Text);
        assert_eq!(t[0].text, "chrome");
        assert!(!t[0].negated);
        assert_eq!(t[1].text, "helper");
        assert!(parse_query("   ").is_empty());
        assert!(parse_query("").is_empty());
    }

    #[test]
    fn negation_prefix() {
        let t = parse_query("-svchost -cpu:>50");
        assert_eq!(t.len(), 2);
        assert!(t[0].negated && t[0].kind == TokenKind::Text);
        assert!(t[1].negated && t[1].kind == TokenKind::Cpu);
        // A lone "-" is literal text, not negation.
        let t = parse_query("-");
        assert_eq!(t.len(), 1);
        assert!(!t[0].negated);
        assert_eq!(t[0].text, "-");
    }

    #[test]
    fn pid_token() {
        let t = parse_query("pid:1234");
        assert_eq!(t[0].kind, TokenKind::Pid);
        assert_eq!(t[0].num, 1234.0);
        assert_eq!(t[0].op, CmpOp::Eq);
        // Bad pid degrades to text.
        let t = parse_query("pid:abc");
        assert_eq!(t[0].kind, TokenKind::Text);
        assert_eq!(t[0].text, "pid:abc");
    }

    #[test]
    fn numeric_ops_and_defaults() {
        let t = parse_query("cpu:>10 cpu:<5 cpu:>=8 cpu:<=2 cpu:=4 cpu:7");
        let ops: Vec<CmpOp> = t.iter().map(|x| x.op).collect();
        assert_eq!(ops, vec![CmpOp::Gt, CmpOp::Lt, CmpOp::Ge, CmpOp::Le, CmpOp::Eq, CmpOp::Gt]);
        assert_eq!(t[5].num, 7.0);
        // Bad number degrades to text.
        let t = parse_query("cpu:>abc");
        assert_eq!(t[0].kind, TokenKind::Text);
        // Audit M2: nan/inf parse as f64 — they must degrade to Text, not become
        // thresholds nothing satisfies.
        assert_eq!(parse_query("cpu:nan")[0].kind, TokenKind::Text);
        assert_eq!(parse_query("mem:>inf")[0].kind, TokenKind::Text);
        assert_eq!(parse_query("disk:-nan")[0].kind, TokenKind::Text);
    }

    /// Audit M2: pid-substring matching stays exact with the digit-gated stack path.
    #[test]
    fn text_pid_substring_and_ascii_ci() {
        let c = ctx("ChRoMe.exe", 4242);
        assert!(matches(&parse_query("424"), &c), "pid substring");
        assert!(!matches(&parse_query("42424"), &c));
        // Mixed-case name via the ASCII fast path.
        assert!(matches(&parse_query("chrome"), &c));
        assert!(matches(&parse_query("CHROME"), &c));
        // A token with non-digits never matches the pid digits alone.
        assert!(!matches(&parse_query("4a2"), &c));
    }

    #[test]
    fn mem_units() {
        assert_eq!(parse_query("mem:>500m")[0].num, 500.0);
        assert_eq!(parse_query("mem:2g")[0].num, 2048.0);
        assert_eq!(parse_query("mem:512k")[0].num, 0.5);
        assert_eq!(parse_query("mem:1024")[0].num, 1024.0);
        assert_eq!(parse_query("disk:>5")[0].num, 5.0);
    }

    #[test]
    fn svc_cmd_state_tokens() {
        let t = parse_query("svc:spooler cmd:node state:suspended");
        assert_eq!(t[0].kind, TokenKind::Svc);
        assert_eq!(t[0].text, "spooler");
        assert_eq!(t[1].kind, TokenKind::Cmd);
        assert_eq!(t[2].kind, TokenKind::State);
        // Unknown key and empty value degrade to text.
        assert_eq!(parse_query("svc2:x")[0].kind, TokenKind::Text);
        assert_eq!(parse_query("svc:")[0].kind, TokenKind::Text);
        assert_eq!(parse_query("svc:")[0].text, "svc:");
    }

    #[test]
    fn match_semantics() {
        let c = ctx("chrome.exe", 4242);
        // Text hits name, friendly, and pid-substring.
        assert!(matches(&parse_query("chrome"), &c));
        assert!(matches(&parse_query("424"), &c));
        assert!(!matches(&parse_query("firefox"), &c));
        // Exact pid.
        assert!(matches(&parse_query("pid:4242"), &c));
        assert!(!matches(&parse_query("pid:424"), &c));
        // Numeric thresholds against the fixture values (cpu 12, mem 500, disk 3).
        assert!(matches(&parse_query("cpu:>10"), &c));
        assert!(!matches(&parse_query("cpu:>12"), &c));
        assert!(matches(&parse_query("mem:>=500"), &c));
        // Missing data: positive fails, negated passes.
        assert!(!matches(&parse_query("svc:spooler"), &c));
        assert!(matches(&parse_query("-svc:spooler"), &c));
        // Negation excludes.
        assert!(!matches(&parse_query("-chrome"), &c));
        assert!(matches(&parse_query("chrome -firefox"), &c));
        // Empty token list matches everything.
        assert!(matches(&[], &c));
    }

    #[test]
    fn friendly_name_matches() {
        let c = MatchCtx {
            friendly: Some("Google Chrome"),
            ..ctx("chrome.exe", 1)
        };
        assert!(matches(&parse_query("google"), &c));
        assert!(matches(&parse_query("-firefox"), &c));
    }

    /// Benchmark (roadmap 5.4): filtering 500 synthetic rows with a mixed token query
    /// must stay well under 1 ms (median of 100 passes). Run with `--ignored`.
    #[test]
    #[ignore]
    fn bench_filter_500_rows() {
        let rows: Vec<(String, u32)> = (0..500)
            .map(|i| (format!("proc{i:03}.exe"), 1000 + i))
            .collect();
        let tokens = parse_query("proc1 cpu:>5 mem:>100m -proc007");
        let mut times: Vec<f64> = Vec::with_capacity(100);
        for _ in 0..100 {
            let start = std::time::Instant::now();
            let mut hits = 0usize;
            for (name, pid) in &rows {
                let c = MatchCtx {
                    name,
                    friendly: None,
                    pid: *pid,
                    svc: None,
                    cmd: None,
                    state: None,
                    cpu: 20.0,
                    mem_mib: 300.0,
                    disk: 1.0,
                };
                if matches(&tokens, &c) {
                    hits += 1;
                }
            }
            times.push(start.elapsed().as_secs_f64() * 1000.0);
            assert!(hits > 0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p50 = times[50];
        println!("filter 500 rows: p50 {p50:.3} ms");
        assert!(p50 < 1.0, "median pass must stay under 1 ms, got {p50:.3}");
    }
}