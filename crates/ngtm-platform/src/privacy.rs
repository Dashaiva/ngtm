//! 8.5c: camera/microphone privacy indicator.
//!
//! Windows records per-capability device usage in the Capability Access Manager store:
//! `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\
//! {webcam,microphone}\NonPackageDevices\<device>` carries a `LastUsedTimeStop` FILETIME —
//! **0 means the device is in use right now** (a non-zero value is the last-stop time).
//! Reading those keys is plain registry access: no COM, no elevation, no per-process
//! syscalls on the hot path.
//!
//! Limitation (logged): the store maps *devices* to usage, not device→process, so this
//! surfaces an app-level "cam/mic active" indicator rather than a per-process badge.
//! R6: unreadable keys degrade to 0 active devices (the indicator stays quiet).

use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};

const CAP_BASE: &str =
    "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore";

/// Open a key read-only; `None` when missing/inaccessible (skip, never fail).
///
/// # Safety
/// `root` must be a valid registry root handle.
unsafe fn open_key(root: HKEY, path: &str) -> Option<HKEY> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = std::mem::zeroed();
    // SAFETY: `root` valid per caller; `wide` outlives the call; `hkey` a valid out param;
    // default options, KEY_READ access.
    let status = unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status == 0 && !hkey.is_null() {
        Some(hkey)
    } else {
        None
    }
}

/// Count `LastUsedTimeStop == 0` device records under one capability's
/// `NonPackageDevices` subkey.
///
/// # Safety
/// All handles are opened and closed internally.
unsafe fn count_active(root: HKEY, capability: &str) -> usize {
    let mut active = 0usize;
    let cap_path = format!("{CAP_BASE}\\{capability}");
    let Some(cap) = open_key(root, &cap_path) else {
        return 0;
    };
    let Some(devs) = open_key(root, &format!("{cap_path}\\NonPackageDevices")) else {
        // SAFETY: `cap` was opened here.
        unsafe { RegCloseKey(cap) };
        return 0;
    };
    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 260];
        let mut name_len = name_buf.len() as u32;
        let mut class_buf = [0u16; 64];
        let mut class_len = class_buf.len() as u32;
        let mut last_write = std::mem::zeroed();
        // SAFETY: `devs` valid; buffers sized and zero-initialized; `lpreserved` null;
        // out params valid.
        let status = unsafe {
            RegEnumKeyExW(
                devs,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                std::ptr::null(),
                class_buf.as_mut_ptr(),
                &mut class_len,
                &mut last_write,
            )
        };
        if status != 0 {
            break;
        }
        let end = name_buf[..name_len as usize]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(name_len as usize);
        let dev_name = String::from_utf16_lossy(&name_buf[..end]);
        if let Some(dk) = open_key(root, &format!("{cap_path}\\NonPackageDevices\\{dev_name}")) {
            let mut value_buf = [0u8; 16];
            let mut value_len = 16u32;
            let mut value_type = 0u32;
            let value_name: Vec<u16> = "LastUsedTimeStop".encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `dk` valid; `value_name` NUL-terminated and outlives the call;
            // buffers sized; out params valid; RRF_VALUE_RETRIEVE (0) default.
            let status = unsafe {
                RegGetValueW(
                    dk,
                    std::ptr::null(),
                    value_name.as_ptr(),
                    0,
                    &mut value_type,
                    value_buf.as_mut_ptr() as *mut std::ffi::c_void,
                    &mut value_len,
                )
            };
            // REG_QWORD = 1; the FILETIME is 8 bytes. 0 = in use right now.
            if status == 0 && value_type == 1 && value_len >= 8 {
                let ft = u64::from_le_bytes(value_buf[..8].try_into().unwrap());
                if ft == 0 {
                    active += 1;
                }
            }
            // SAFETY: `dk` was opened here.
            unsafe { RegCloseKey(dk) };
        }
        index += 1;
    }
    // SAFETY: `devs` and `cap` were opened here.
    unsafe {
        RegCloseKey(devs);
        RegCloseKey(cap);
    }
    active
}

/// `(cam_active, mic_active)` device counts. Unreadable store → `(0, 0)` (quiet indicator).
pub fn privacy_counts() -> (usize, usize) {
    // SAFETY: read-only registry access; every handle opened here is closed here.
    unsafe {
        let cam = count_active(HKEY_LOCAL_MACHINE, "webcam");
        let mic = count_active(HKEY_LOCAL_MACHINE, "microphone");
        (cam, mic)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hermetic: the read must never panic and must return sane counts (0 when the store
    /// is unreadable, small positive numbers when devices are active).
    #[test]
    fn privacy_counts_never_panics() {
        let (cam, mic) = privacy_counts();
        assert!(cam < 100 && mic < 100, "counts stay sane: cam={cam} mic={mic}");
    }
}