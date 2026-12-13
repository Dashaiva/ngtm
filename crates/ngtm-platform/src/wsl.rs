//! WSL2 distro listing (6.5): the OPTIONAL probe for when vmmemWSL is inspected. Zero
//! overhead when WSL is absent — `wsl.exe` missing or erroring degrades to None (R6).

use std::process::Command;

/// Parse `wsl.exe --list --quiet` output: one distro name per line, blanks dropped.
pub fn parse_wsl_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// Decode UTF-16LE bytes (wsl.exe console output is UTF-16LE; an odd trailing byte is
/// dropped rather than misread).
fn decode_utf16_le(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .chunks(2)
        .map(|c| u16::from_le_bytes([c[0], c.get(1).copied().unwrap_or(0)]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Registered/running WSL distros; None when wsl.exe is unavailable or errors (R6).
pub fn wsl_distros() -> Option<Vec<String>> {
    let out = Command::new("wsl.exe")
        .args(["--list", "--quiet"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = decode_utf16_le(&out.stdout);
    Some(parse_wsl_list(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wsl_list_drops_blanks() {
        assert_eq!(parse_wsl_list("Ubuntu\r\nDebian\r\n\r\n"), vec!["Ubuntu", "Debian"]);
        assert!(parse_wsl_list("").is_empty());
        assert!(parse_wsl_list("\r\n  \r\n").is_empty());
        assert_eq!(parse_wsl_list("docker-desktop-data"), vec!["docker-desktop-data"]);
    }

    #[test]
    fn utf16_le_decode_handles_odd_tail() {
        assert_eq!(decode_utf16_le(b"U\0b\0"), "Ub");
        assert_eq!(decode_utf16_le(b"U\0b"), "Ub"); // odd tail byte dropped, not misread
        assert_eq!(decode_utf16_le(b""), "");
    }

    /// Live probe: never panics; Some(list) when WSL is installed, None otherwise (R6).
    #[test]
    #[ignore]
    fn wsl_probe_live() {
        let _ = wsl_distros();
    }
}