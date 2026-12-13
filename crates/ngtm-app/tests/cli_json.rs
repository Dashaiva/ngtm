//! 6.6 verify: the CLI `--json` modes emit valid RFC 8259 JSON and run headless (no
//! window). The validator below is a minimal structural parser — the CLI emits objects,
//! arrays, strings, numbers, booleans, and null only.

use std::process::Command;

fn run(args: &[&str]) -> String {
    let exe = env!("CARGO_BIN_EXE_ngtm");
    let out = Command::new(exe).args(args).output().expect("run ngtm CLI");
    assert!(out.status.success(), "CLI exit: {:?}", out.status);
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn validate_json(text: &str) -> Result<(), String> {
    let b: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    ws(&b, &mut i);
    value(&b, &mut i)?;
    ws(&b, &mut i);
    if i != b.len() {
        return Err(format!("trailing data at {i}"));
    }
    Ok(())
}

fn ws(b: &[char], i: &mut usize) {
    while *i < b.len() && matches!(b[*i], ' ' | '\t' | '\n' | '\r') {
        *i += 1;
    }
}

fn value(b: &[char], i: &mut usize) -> Result<(), String> {
    ws(b, i);
    let Some(&c) = b.get(*i) else {
        return Err("unexpected end".into());
    };
    match c {
        '{' => {
            *i += 1;
            ws(b, i);
            if b.get(*i) == Some(&'}') {
                *i += 1;
                return Ok(());
            }
            loop {
                ws(b, i);
                string(b, i)?;
                ws(b, i);
                if b.get(*i) != Some(&':') {
                    return Err("expected ':'".into());
                }
                *i += 1;
                value(b, i)?;
                ws(b, i);
                match b.get(*i) {
                    Some(',') => *i += 1,
                    Some('}') => {
                        *i += 1;
                        return Ok(());
                    }
                    _ => return Err("expected ',' or '}'".into()),
                }
            }
        }
        '[' => {
            *i += 1;
            ws(b, i);
            if b.get(*i) == Some(&']') {
                *i += 1;
                return Ok(());
            }
            loop {
                value(b, i)?;
                ws(b, i);
                match b.get(*i) {
                    Some(',') => *i += 1,
                    Some(']') => {
                        *i += 1;
                        return Ok(());
                    }
                    _ => return Err("expected ',' or ']'".into()),
                }
            }
        }
        '"' => string(b, i),
        't' => lit(b, i, "true"),
        'f' => lit(b, i, "false"),
        'n' => lit(b, i, "null"),
        '-' | '0'..='9' => number(b, i),
        _ => Err(format!("unexpected char '{c}' at {i}")),
    }
}

fn lit(b: &[char], i: &mut usize, word: &str) -> Result<(), String> {
    let w: String = b[*i..(*i + word.len()).min(b.len())].iter().collect();
    if w != word {
        return Err(format!("expected {word} at {i}"));
    }
    *i += word.len();
    Ok(())
}

fn number(b: &[char], i: &mut usize) -> Result<(), String> {
    let start = *i;
    if b.get(*i) == Some(&'-') {
        *i += 1;
    }
    let mut digits = 0;
    while *i < b.len() && b[*i].is_ascii_digit() {
        *i += 1;
        digits += 1;
    }
    if digits == 0 {
        return Err("number: no digits".into());
    }
    if b.get(*i) == Some(&'.') {
        *i += 1;
        let mut frac = 0;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
            frac += 1;
        }
        if frac == 0 {
            return Err("number: no fraction digits".into());
        }
    }
    if matches!(b.get(*i), Some('e') | Some('E')) {
        *i += 1;
        if matches!(b.get(*i), Some('+') | Some('-')) {
            *i += 1;
        }
        let mut exp = 0;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
            exp += 1;
        }
        if exp == 0 {
            return Err("number: no exponent digits".into());
        }
    }
    let _ = start;
    Ok(())
}

fn string(b: &[char], i: &mut usize) -> Result<(), String> {
    *i += 1; // opening quote
    loop {
        let Some(&c) = b.get(*i) else {
            return Err("unterminated string".into());
        };
        match c {
            '"' => {
                *i += 1;
                return Ok(());
            }
            '\\' => {
                *i += 1;
                let Some(&e) = b.get(*i) else {
                    return Err("unterminated escape".into());
                };
                match e {
                    '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => *i += 1,
                    'u' => {
                        *i += 1;
                        for _ in 0..4 {
                            if !b
                                .get(*i)
                                .map(|c| c.is_ascii_hexdigit())
                                .unwrap_or(false)
                            {
                                return Err("bad \\u escape".into());
                            }
                            *i += 1;
                        }
                    }
                    _ => return Err(format!("bad escape '\\{e}'")),
                }
            }
            c if (c as u32) < 0x20 => return Err("control char in string".into()),
            _ => *i += 1,
        }
    }
}

#[test]
fn list_json_is_valid_rfc8259() {
    let text = run(&["--list", "--json"]);
    validate_json(&text).expect("valid JSON");
    assert!(text.contains("\"processes\""), "shape: {text}");
}

#[test]
fn tree_json_is_valid_rfc8259() {
    let text = run(&["--tree", "--json"]);
    validate_json(&text).expect("valid JSON");
    assert!(text.contains("\"apps\""), "shape: {text}");
}

#[test]
fn ports_json_is_valid_rfc8259() {
    let text = run(&["--ports", "--json"]);
    validate_json(&text).expect("valid JSON");
    assert!(text.contains("\"ports\""), "shape: {text}");
}

#[test]
fn validator_rejects_malformed() {
    // The validator itself must fail on garbage, or the tests above prove nothing.
    assert!(validate_json("{\"a\":}").is_err());
    assert!(validate_json("{\"a\":1,}").is_err());
    assert!(validate_json("[1 2]").is_err());
    assert!(validate_json("\"unterminated").is_err());
    assert!(validate_json("{} trailing").is_err());
    assert!(validate_json("{\"a\":1}").is_ok());
    assert!(validate_json("[1, -2.5, true, null, \"x\\u0041\"]").is_ok());
}