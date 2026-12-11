//! Windows appearance detection (3.1): the user-level app mode behind the
//! Settings > Personalize > Colors "Choose your mode" setting.
//!
//! The value lives at `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
//! under `AppsUseLightMode`. Historically it was written as a REG_SZ ("1"/"0"); current
//! builds use REG_DWORD. Both are read; anything unexpected degrades to `None` (callers
//! fall back to dark — R6: appearance detection never fails the app).

use windows_sys::core::w;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, HKEY, KEY_READ, REG_DWORD,
    REG_SZ,
};

const PERSONALIZE_KEY: *const u16 =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
const APPS_USE_LIGHT_MODE: *const u16 = w!("AppsUseLightMode");

/// `true` when Windows app mode is Light, `false` for Dark, `None` when the setting or the
/// registry itself is unavailable (treat as Dark).
pub fn apps_use_light_mode() -> Option<bool> {
    // SAFETY: plain registry reads against a fixed key path; the handle is closed on every
    // path and no buffers outlive the call.
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PERSONALIZE_KEY, 0, KEY_READ, &mut key) != 0 {
            return None;
        }
        let mut buf = [0u8; 16];
        let mut len = buf.len() as u32;
        let mut kind = 0u32;
        let err = RegQueryValueExW(
            key,
            APPS_USE_LIGHT_MODE,
            std::ptr::null_mut(),
            &mut kind,
            buf.as_mut_ptr(),
            &mut len,
        );
        RegCloseKey(key);
        if err != 0 {
            return None;
        }
        match kind {
            REG_DWORD if len >= 4 => Some(u32::from_ne_bytes(buf[..4].try_into().ok()?) != 0),
            REG_SZ => {
                let n = (len as usize).min(buf.len());
                let text = std::str::from_utf8(&buf[..n]).ok()?;
                Some(text.trim() == "1")
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live probe: the key exists on every supported Windows build, and the read is
    /// deterministic (two calls agree). The VALUE itself is machine-dependent, so only
    /// the call contract is asserted — never a specific mode.
    #[test]
    fn apps_use_light_mode_is_stable_and_total() {
        let a = apps_use_light_mode();
        let b = apps_use_light_mode();
        assert_eq!(a, b, "registry reads must be deterministic");
    }
}