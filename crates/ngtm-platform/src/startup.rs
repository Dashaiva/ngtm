//! Startup-app enumeration: what Windows launches at sign-in.
//!
//! Chunk 1.5b. Read-only and best-effort — one bad key/folder is skipped, never fatal
//! (docs/risks.md R6 rule). Sources, in Task Manager "Startup tab" order:
//!
//! 1. `HKCU`/`HKLM \Software\Microsoft\Windows\CurrentVersion\Run` and `RunOnce`
//!    (+ the `HKLM \Software\Wow6432Node` variants — that is where 32-bit installers on
//!    64-bit Windows actually write; `HKCU\Software` is not WOW64-redirected, so no
//!    user-hive Wow6432Node variant exists).
//! 2. `...\Explorer\StartupApproved\Run` / `Run32` blobs (HKCU + HKLM) map to `enabled`:
//!    byte 0 of the blob is 0x02 (enabled) or 0x03 (disabled); anything else is ignored.
//!    User-hive approvals take precedence over machine-hive for the same name.
//!    `RunOnce` entries have no approved-state mechanism, so they stay `None`.
//! 3. The user Startup folder (`CSIDL_STARTUP`) and the common Start Menu Startup folder
//!    (`CSIDL_COMMON_STARTUP`), resolved via `SHGetFolderPathW` and listed with `std::fs`.
//!    `enabled` comes from `...\Explorer\StartupApproved\StartupFolder` blobs where the
//!    value name matches the file (exact, or the `<file>-<suffix>` form seen in the wild).
//!
//! `StartupLocation::ApprovedTask` is reserved for Task Manager startup-task parity
//! (e.g. future UWP/logon-task coverage); nothing populates it in this chunk.

use std::collections::HashMap;
use std::mem;
use std::ptr;
use windows_sys::Win32::Foundation::{HANDLE, HWND};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WRITE, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows_sys::Win32::UI::Shell::{CSIDL_COMMON_STARTUP, CSIDL_STARTUP, SHGetFolderPathW};

/// Value-name buffer size, in wide chars.
const NAME_BUF: usize = 512;
/// Value-data buffer size, in bytes. Values larger than this are skipped (pathological
/// for Run entries; 8 KiB covers every command line seen in practice).
const DATA_BUF: usize = 8192;
/// Folder-path buffer size, in wide chars (>= MAX_PATH = 260).
const PATH_BUF: usize = 512;

/// Registry value types for string-ish Run commands (`REG_EXPAND_SZ` may contain
/// `%var%` references; kept raw here — expansion is a UI concern).
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;

/// Base subkey of the Task Manager startup-approval mechanism.
const APPROVED_BASE: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved";

/// Where a startup entry is defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupLocation {
    RegistryRun,
    RegistryRunOnce,
    StartupFolder,
    CommonStartupFolder,
    /// Reserved for Task Manager startup-task parity (nothing populates it yet).
    ApprovedTask,
    /// 8.5c: HKLM-only machine-wide Run key (all-users autostart; needs elevation to edit).
    RegistryRunMachine,
}

/// One startup entry.
#[derive(Debug, Clone)]
pub struct StartupApp {
    /// Registry value name, or the file name (stem) for folder entries.
    pub name: String,
    /// Full command line (registry) or file path (folder entries). Empty when the value
    /// type is not `REG_SZ`/`REG_EXPAND_SZ` or the command could not be read. `REG_EXPAND_SZ`
    /// is kept raw (unexpanded).
    pub command: String,
    pub location: StartupLocation,
    /// `None` = unknown/enabled-by-default (no `StartupApproved` blob);
    /// `Some(false)` = disabled via `StartupApproved`.
    pub enabled: Option<bool>,
    /// Which `StartupApproved` subkey governs this entry ("Run", "Run32",
    /// "StartupFolder"); empty for RunOnce (no approval mechanism exists).
    pub approved_subkey: &'static str,
    /// The `StartupApproved` value name to write for this entry: the registry value
    /// name, or the file name (WITH extension) for folder entries.
    pub value_name: String,
    /// 8.5c: true for the HKLM machine-wide Run key (all-users autostart). Editing it
    /// needs elevation — the UI gates the toggle on this flag.
    pub machine_wide: bool,
    /// Round 45: the registry subkey path this entry's Run/RunOnce value lives in (empty
    /// for folder entries). The Delete menu action removes the value from here.
    pub source_subkey: &'static str,
    /// Round 45: for folder entries, the resolved folder path the file lives in (empty
    /// for registry entries). Delete removes `<path>\<value_name>` here.
    pub source_folder: String,
}

/// NUL-terminated wide string from a u16 buffer.
fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Registry value name: trust the API-reported length, then trim a trailing NUL if the
/// API included one (its convention differs between documentation readings; this handles
/// both and never reads stale buffer content past `written`).
fn name_from_buffer(buf: &[u16], written: usize) -> String {
    let end = written.min(buf.len());
    let end = buf[..end].iter().position(|&c| c == 0).unwrap_or(end);
    String::from_utf16_lossy(&buf[..end])
}

/// Decode `REG_SZ` bytes as a wide string, stopping at a NUL unit or the end.
fn wide_bytes_to_string(bytes: &[u8]) -> String {
    let units = &bytes[..bytes.len() / 2 * 2];
    let mut end = units.len();
    let mut i = 0;
    while i + 1 < units.len() {
        if u16::from_le_bytes([units[i], units[i + 1]]) == 0 {
            end = i;
            break;
        }
        i += 2;
    }
    let chars: Vec<u16> = units[..end]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&chars)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `StartupApproved` blob format (reverse-engineered, what Task Manager reads): byte 0 is
/// 0x02 (enabled) or 0x03 (disabled); the rest is a FILETIME plus padding. Anything else
/// (empty blob, unknown flag) maps to "unknown".
fn approved_state(data: &[u8]) -> Option<bool> {
    match data.first() {
        Some(0x02) => Some(true),
        Some(0x03) => Some(false),
        _ => None,
    }
}

/// Open a key read-only; `None` when it does not exist or is inaccessible (skip, never fail).
///
/// # Safety
/// `root` must be a valid registry root handle.
unsafe fn open_key(root: HKEY, path: &str) -> Option<HKEY> {
    let wide = to_wide(path);
    let mut hkey: HKEY = mem::zeroed();
    // SAFETY: `root` valid per caller; `wide` outlives the call; `hkey` is a valid out
    // parameter; options = 0 (default open), access = KEY_READ.
    let status = RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut hkey);
    if status == 0 && !hkey.is_null() {
        Some(hkey)
    } else {
        None
    }
}

/// Read every value of an open key as `(name, value_type, raw_data_bytes)`. An error stops
/// the loop and keeps what was read so far (R6 rule); oversized values are skipped.
///
/// # Safety
/// `hkey` must be a valid, open key handle.
unsafe fn read_values(hkey: HKEY) -> Vec<(String, u32, Vec<u8>)> {
    let mut out = Vec::new();
    let mut name_buf = vec![0u16; NAME_BUF];
    let mut data_buf = vec![0u8; DATA_BUF];
    let mut index = 0u32;
    loop {
        let mut name_len = name_buf.len() as u32;
        let mut data_len = data_buf.len() as u32;
        let mut vtype = 0u32;
        // SAFETY: `hkey` valid per caller; buffers are the stated sizes; `lpcchvaluename`
        // and `lpcbdata` are in/out char/byte counts; `lpreserved` must be null; `lptype`
        // and the data buffer are valid out parameters.
        let status = RegEnumValueW(
            hkey,
            index,
            name_buf.as_mut_ptr(),
            &mut name_len,
            ptr::null(),
            &mut vtype,
            data_buf.as_mut_ptr(),
            &mut data_len,
        );
        if status != 0 {
            // ERROR_FILE_NOT_FOUND (2) = past the end; anything else (incl.
            // ERROR_MORE_DATA for oversized values) = stop, keep what we have.
            break;
        }
        if (data_len as usize) <= data_buf.len() {
            out.push((
                name_from_buffer(&name_buf, name_len as usize),
                vtype,
                data_buf[..data_len as usize].to_vec(),
            ));
        }
        index += 1;
    }
    out
}

/// One StartupApproved-style key folded into a case-insensitive name -> enabled map.
/// Missing/inaccessible key -> empty map (skip, never fail).
///
/// # Safety
/// `root` must be a valid registry root handle.
unsafe fn read_approved_key(root: HKEY, subpath: &str) -> HashMap<String, bool> {
    let mut map = HashMap::new();
    if let Some(hkey) = open_key(root, subpath) {
        for (name, _vtype, data) in read_values(hkey) {
            if let Some(state) = approved_state(&data) {
                map.insert(name.to_lowercase(), state);
            }
        }
        // SAFETY: `hkey` was opened by `open_key` and is valid.
        RegCloseKey(hkey);
    }
    map
}

/// Fold `src` into `dst`, keeping existing (higher-precedence) entries.
fn merge_approved(dst: &mut HashMap<String, bool>, src: HashMap<String, bool>) {
    for (k, v) in src {
        dst.entry(k).or_insert(v);
    }
}

/// All merged StartupApproved maps: Run, Run32, StartupFolder. User hive takes precedence
/// over machine hive.
///
/// # Safety
/// All keys are opened and closed internally; no external state is required.
unsafe fn approved_maps() -> (HashMap<String, bool>, HashMap<String, bool>, HashMap<String, bool>) {
    // SAFETY: self-contained read-only registry access (see `read_approved_key`).
    let run = {
        let mut m = read_approved_key(HKEY_CURRENT_USER, &format!("{APPROVED_BASE}\\Run"));
        merge_approved(
            &mut m,
            read_approved_key(HKEY_LOCAL_MACHINE, &format!("{APPROVED_BASE}\\Run")),
        );
        m
    };
    let run32 = {
        let mut m = read_approved_key(HKEY_CURRENT_USER, &format!("{APPROVED_BASE}\\Run32"));
        merge_approved(
            &mut m,
            read_approved_key(HKEY_LOCAL_MACHINE, &format!("{APPROVED_BASE}\\Run32")),
        );
        m
    };
    let folder = {
        let mut m = read_approved_key(
            HKEY_CURRENT_USER,
            &format!("{APPROVED_BASE}\\StartupFolder"),
        );
        merge_approved(
            &mut m,
            read_approved_key(
                HKEY_LOCAL_MACHINE,
                &format!("{APPROVED_BASE}\\StartupFolder"),
            ),
        );
        m
    };
    (run, run32, folder)
}

/// Registry Run/RunOnce sources: (root, subkey path, location). Wow6432Node entries are
/// `HKLM`-only in practice (see module doc). 8.5c: the plain HKLM Run key is reported as
/// `RegistryRunMachine` (all-users autostart; the UI gates its toggle on elevation).
fn run_sources() -> Vec<(HKEY, &'static str, StartupLocation, &'static str)> {
    const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const RUN_ONCE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce";
    const WOW_RUN: &str = "Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\Run";
    const WOW_RUN_ONCE: &str = "Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\RunOnce";
    // 4th element: the source subkey the entry's value lives in (Delete targets it).
    vec![
        (HKEY_CURRENT_USER, RUN, StartupLocation::RegistryRun, RUN),
        (HKEY_CURRENT_USER, RUN_ONCE, StartupLocation::RegistryRunOnce, RUN_ONCE),
        (HKEY_LOCAL_MACHINE, RUN, StartupLocation::RegistryRunMachine, RUN),
        (HKEY_LOCAL_MACHINE, RUN_ONCE, StartupLocation::RegistryRunOnce, RUN_ONCE),
        (HKEY_LOCAL_MACHINE, WOW_RUN, StartupLocation::RegistryRun, WOW_RUN),
        (HKEY_LOCAL_MACHINE, WOW_RUN_ONCE, StartupLocation::RegistryRunOnce, WOW_RUN_ONCE),
    ]
}

/// All registry Run/RunOnce entries, with `enabled` from the merged StartupApproved maps.
/// Approval lookup applies to `Run` entries only (there is no approved-state mechanism for
/// `RunOnce`).
///
/// # Safety
/// All handles are opened and closed internally; no external state is required.
unsafe fn collect_registry_apps(
    approved_run: &HashMap<String, bool>,
    approved_run32: &HashMap<String, bool>,
) -> Vec<StartupApp> {
    let mut out = Vec::new();
    for (root, path, location, source_subkey) in run_sources() {
        // SAFETY: `root` is a documented root handle; a missing key yields None (skip).
        let Some(hkey) = open_key(root, path) else {
            continue;
        };
        // SAFETY: `hkey` valid, just opened.
        let values = read_values(hkey);
        // SAFETY: `hkey` was opened here and is valid.
        RegCloseKey(hkey);

        for (name, vtype, data) in values {
            let command = if vtype == REG_SZ || vtype == REG_EXPAND_SZ {
                wide_bytes_to_string(&data)
            } else {
                String::new()
            };
            let enabled = if location == StartupLocation::RegistryRun {
                let key = name.to_lowercase();
                approved_run
                    .get(&key)
                    .or_else(|| approved_run32.get(&key))
                    .copied()
            } else {
                None
            };
            out.push(StartupApp {
                name: name.clone(),
                command,
                location,
                enabled,
                approved_subkey: if location == StartupLocation::RegistryRun {
                    if path.contains("Wow6432Node") {
                        "Run32"
                    } else {
                        "Run"
                    }
                } else {
                    ""
                },
                value_name: name,
                machine_wide: location == StartupLocation::RegistryRunMachine,
                source_subkey,
                source_folder: String::new(),
            });
        }
    }
    out
}

/// Resolve a shell folder path via `SHGetFolderPathW`; `None` on failure (skip, never fail).
fn folder_path(csidl: u32) -> Option<String> {
    let mut buf = [0u16; PATH_BUF];
    // SAFETY: no window/impersonation context (null hwnd/token); `buf` is at least
    // MAX_PATH wide chars and zero-initialized; csidl is a documented constant cast to
    // the i32 the API takes; flags = 0 (SHGFP_TYPE_CURRENT). HRESULT S_OK is 0.
    let hr = unsafe {
        SHGetFolderPathW(
            ptr::null_mut::<std::ffi::c_void>() as HWND,
            csidl as i32,
            ptr::null_mut::<std::ffi::c_void>() as HANDLE,
            0,
            buf.as_mut_ptr(),
        )
    };
    if hr != 0 {
        return None;
    }
    Some(wide_to_string(&buf))
}

/// `enabled` for a Startup-folder file: exact case-insensitive match on the file name, or
/// the `<file>-<suffix>` value-name form seen in `StartupApproved\StartupFolder`.
fn approved_folder_state(map: &HashMap<String, bool>, file_name: &str) -> Option<bool> {
    let lower = file_name.to_lowercase();
    if let Some(v) = map.get(&lower) {
        return Some(*v);
    }
    let prefix = format!("{lower}-");
    map.iter()
        .find(|(k, _)| k.starts_with(&prefix))
        .map(|(_, v)| *v)
}

/// List one Startup folder's files. Folder-missing/unreadable -> empty vec (skip, never fail).
fn collect_folder_apps(
    location: StartupLocation,
    csidl: u32,
    approved: &HashMap<String, bool>,
) -> Vec<StartupApp> {
    let Some(path) = folder_path(csidl) else {
        return Vec::new();
    };
    let Ok(rd) = std::fs::read_dir(&path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        // std::fs only; directories in a Startup folder do nothing — skip.
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let command = entry.path().to_string_lossy().into_owned();
        let name = std::path::Path::new(&file_name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| file_name.clone());
        out.push(StartupApp {
            name,
            command: command.clone(),
            location,
            enabled: approved_folder_state(approved, &file_name),
            approved_subkey: "StartupFolder",
            value_name: file_name,
            machine_wide: false,
            source_subkey: "",
            source_folder: path.clone(),
        });
    }
    out
}

/// Every startup entry this machine defines: registry Run/RunOnce keys (both hives, plus
/// the Wow6432Node variants), with `StartupApproved` state, plus the user and common
/// Startup folders. Read-only; every source degrades to "skipped" on failure.
pub fn list_startup_apps() -> Vec<StartupApp> {
    let mut out = Vec::new();

    // SAFETY: all registry calls are documented read-only APIs; keys are opened and
    // closed internally; no external state involved.
    let (approved_run, approved_run32, approved_folder) = unsafe { approved_maps() };
    out.extend(unsafe { collect_registry_apps(&approved_run, &approved_run32) });

    out.extend(collect_folder_apps(
        StartupLocation::StartupFolder,
        CSIDL_STARTUP,
        &approved_folder,
    ));
    out.extend(collect_folder_apps(
        StartupLocation::CommonStartupFolder,
        CSIDL_COMMON_STARTUP,
        &approved_folder,
    ));

    out
}

/// StartupApproved blob: 12 bytes, byte 0 = state (0x02 enabled / 0x03 disabled),
/// the rest zero (matches the read-side contract in `approved_state`).
fn approval_blob(enable: bool) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0] = if enable { 0x02 } else { 0x03 };
    b
}

/// Enable/disable a startup entry by writing the `StartupApproved` blob into the given
/// hive. The user hive takes precedence over the machine hive, so HKCU writes toggle
/// HKLM-defined entries without elevation; a direct HKLM write needs the elevated child
/// (8.5c `--set-run hklm`). RunOnce has no approval mechanism (the UI gates on
/// `approved_subkey`).
pub fn set_startup_enabled(
    hive: &str,
    subkey: &str,
    value_name: &str,
    enable: bool,
) -> Result<(), String> {
    if subkey.is_empty() {
        return Err("RunOnce entries have no approval mechanism".to_string());
    }
    if value_name.is_empty() {
        return Err("no approval value name".to_string());
    }
    let root = match hive {
        "hkcu" | "HKCU" => HKEY_CURRENT_USER,
        "hklm" | "HKLM" => HKEY_LOCAL_MACHINE,
        other => return Err(format!("unknown hive: {other}")),
    };
    let sub: Vec<u16> = format!("{APPROVED_BASE}\\{subkey}")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: documented registry API; the key is opened/created here and closed below.
    let rc = unsafe {
        RegCreateKeyExW(
            root,
            sub.as_ptr(),
            0,
            ptr::null(),
            0,
            KEY_SET_VALUE,
            ptr::null_mut(),
            &mut hkey,
            ptr::null_mut(),
        )
    };
    if rc != 0 || hkey.is_null() {
        return Err(format!("could not open StartupApproved\\{subkey} in {hive} ({rc})"));
    }
    let blob = approval_blob(enable);
    let name: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: hkey was just opened; the name/blob buffers outlive the call.
    let rc2 = unsafe {
        RegSetValueExW(
            hkey,
            name.as_ptr(),
            0,
            3, // REG_BINARY
            blob.as_ptr(),
            blob.len() as u32,
        )
    };
    // SAFETY: hkey was opened here.
    unsafe {
        RegCloseKey(hkey);
    }
    if rc2 != 0 {
        Err(format!("registry write failed ({rc2})"))
    } else {
        Ok(())
    }
}

/// Round 45 (owner: Startup right-click Delete): remove a startup entry for good —
/// the Run/RunOnce registry value (via `source_subkey`; HKLM needs the elevated child,
/// same gate as the toggle) or the Startup-folder file (`source_folder\value_name`).
/// Also clears the entry's `StartupApproved` blob when one exists, so no orphan state
/// lingers. HKCU-side deletes never need elevation.
pub fn delete_startup_entry(
    hive: &str,
    source_subkey: &str,
    source_folder: &str,
    value_name: &str,
    approved_subkey: &str,
) -> Result<(), String> {
    if value_name.is_empty() {
        return Err("no entry name".to_string());
    }
    if source_subkey.is_empty() && source_folder.is_empty() {
        return Err("entry has no delete target".to_string());
    }
    // Registry value: delete from the source subkey.
    if !source_subkey.is_empty() {
        delete_registry_value(hive, source_subkey, value_name)?;
    }
    // Folder file: delete `<folder>\<value_name>` (folder entries are always HKCU-side:
    // the common Startup folder writes need elevation too, routed by the caller via hive).
    if !source_folder.is_empty() {
        let path = std::path::Path::new(source_folder).join(value_name);
        std::fs::remove_file(&path)
            .map_err(|e| format!("could not delete {}: {e}", path.display()))?;
    }
    // Best-effort cleanup of the approval blob (absence is fine: nothing to clear).
    if !approved_subkey.is_empty() {
        let _ = delete_registry_value(hive, &format!("{APPROVED_BASE}\\{approved_subkey}"), value_name);
    }
    Ok(())
}

/// Delete one value from a registry subkey under `hive`. R6-style errors as strings.
fn delete_registry_value(hive: &str, subkey: &str, value_name: &str) -> Result<(), String> {
    let root = match hive {
        "hkcu" | "HKCU" => HKEY_CURRENT_USER,
        "hklm" | "HKLM" => HKEY_LOCAL_MACHINE,
        other => return Err(format!("unknown hive: {other}")),
    };
    let sub = to_wide(subkey);
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: documented registry API; the key is opened here and closed below.
    let rc = unsafe {
        RegOpenKeyExW(
            root,
            sub.as_ptr(),
            0,
            KEY_WRITE,
            &mut hkey,
        )
    };
    if rc != 0 || hkey.is_null() {
        return Err(format!("could not open {subkey} in {hive} ({rc})"));
    }
    let name = to_wide(value_name);
    // SAFETY: hkey was just opened; the name buffer outlives the call.
    let rc2 = unsafe { RegDeleteValueW(hkey, name.as_ptr()) };
    // SAFETY: hkey was opened here.
    unsafe {
        RegCloseKey(hkey);
    }
    if rc2 != 0 {
        Err(format!("registry delete failed ({rc2})"))
    } else {
        Ok(())
    }
}

/// Extract the executable path from a registry Run command line (leading quoted
/// token, else the first whitespace token). `None` when empty. Folder entries
/// carry their path directly (the caller branches on location).
pub fn exe_from_command(cmd: &str) -> Option<String> {
    let t = cmd.trim();
    if t.is_empty() {
        return None;
    }
    let path = if let Some(rest) = t.strip_prefix('"') {
        rest.split('"').next()?.to_string()
    } else {
        t.split_whitespace().next()?.to_string()
    };
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

/// Round 46 (owner: Settings > "Start with Windows"): the HKCU Run value carrying the
/// exe path. Quoted per Run convention.
pub fn autostart_value(exe: &str) -> String {
    format!("\"{exe}\"")
}

/// Read a Run-style string value; `Ok(None)` when absent, `Err` on registry failure.
/// Injectable root/subkey so tests stay off the production key.
pub fn get_autostart(root: HKEY, subkey: &str, value_name: &str) -> Result<Option<String>, String> {
    let sub: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: documented registry API; key opened here, closed below.
    let rc = unsafe {
        RegOpenKeyExW(
            root,
            sub.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if rc != 0 || hkey.is_null() {
        return Ok(None); // absent key = not autostarted (R6: never fail the UI)
    }
    let name: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
    let mut buf = [0u16; PATH_BUF];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: hkey opened above; buffers valid.
    let rc2 = unsafe {
        RegQueryValueExW(hkey, name.as_ptr(), ptr::null_mut(), ptr::null_mut(), buf.as_mut_ptr() as *mut u8, &mut len)
    };
    // SAFETY: hkey opened here.
    unsafe {
        RegCloseKey(hkey);
    }
    if rc2 != 0 {
        return Ok(None);
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(Some(String::from_utf16_lossy(&buf[..end])))
}

/// Register/unregister the exe in a Run-style key. `exe` Some = register, None = remove.
pub fn set_autostart(root: HKEY, subkey: &str, value_name: &str, exe: Option<&str>) -> Result<(), String> {
    let sub: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: documented registry API; key opened here, closed below.
    let rc = unsafe {
        RegCreateKeyExW(
            root,
            sub.as_ptr(),
            0,
            ptr::null(),
            0,
            KEY_WRITE,
            ptr::null_mut(),
            &mut hkey,
            ptr::null_mut(),
        )
    };
    if rc != 0 || hkey.is_null() {
        return Err(format!("could not open {subkey} ({rc})"));
    }
    let name: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
    let rc2 = match exe {
        Some(path) => {
            let wide: Vec<u16> = autostart_value(path).encode_utf16().chain(Some(0)).collect();
            // SAFETY: hkey opened above; buffers outlive the call.
            unsafe {
                RegSetValueExW(
                    hkey,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    wide.as_ptr() as *const u8,
                    (wide.len() as u32 - 1) * 2,
                )
            }
        }
        None => {
            // SAFETY: hkey opened above; name buffer outlives the call.
            unsafe { RegDeleteValueW(hkey, name.as_ptr()) }
        }
    };
    // SAFETY: hkey opened here.
    unsafe {
        RegCloseKey(hkey);
    }
    if rc2 != 0 {
        Err(format!("registry write failed ({rc2})"))
    } else {
        Ok(())
    }
}

/// Production wrappers: HKCU Run, value "NGTM".
const AUTOSTART_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

pub fn autostart_is_enabled() -> bool {
    get_autostart(HKEY_CURRENT_USER, AUTOSTART_KEY, "NGTM").unwrap_or(None).is_some()
}

pub fn autostart_set(exe: &str) -> Result<(), String> {
    set_autostart(HKEY_CURRENT_USER, AUTOSTART_KEY, "NGTM", Some(exe))
}

pub fn autostart_unset() -> Result<(), String> {
    set_autostart(HKEY_CURRENT_USER, AUTOSTART_KEY, "NGTM", None)
}

#[cfg(test)]
mod tests {
    /// Round 46: autostart register/read/unregister round-trips. The test writes a
    /// dedicated SOFTWARE\NGTM subkey (never Run), so a leaked test key can never
    /// autostart anything; the key is left behind harmless on failure.
    #[test]
    fn autostart_round_trips_in_a_test_subkey() {
        let sub = format!("Software\\NGTM\\autostart-test-{}", std::process::id());
        let root = HKEY_CURRENT_USER;
        assert_eq!(get_autostart(root, &sub, "v").unwrap(), None, "absent = not autostarted");
        set_autostart(root, &sub, "v", Some(r"C:\x\ngtm.exe")).expect("set");
        assert_eq!(
            get_autostart(root, &sub, "v").unwrap().as_deref(),
            Some("\"C:\\x\\ngtm.exe\""),
            "quoted path round-trips"
        );
        set_autostart(root, &sub, "v", None).expect("unset");
        assert_eq!(get_autostart(root, &sub, "v").unwrap(), None, "removed");
    }
    use super::*;

    /// Round 45: delete a Startup-folder file via `delete_startup_entry` (hermetic:
    /// a temp dir stands in for the Startup folder; the approval-blob cleanup is
    /// best-effort and a missing key is fine).
    #[test]
    fn delete_removes_folder_file() {
        let dir = std::env::temp_dir().join("ngtm_test_del_startup");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("zedo.lnk");
        std::fs::write(&file, b"fake shortcut").unwrap();
        let dir_s = dir.to_string_lossy().to_string();
        // Registry value target empty; folder target set -> file delete path.
        assert!(delete_startup_entry("hkcu", "", &dir_s, "zedo.lnk", "").is_ok());
        assert!(!file.exists(), "folder file removed");
        // Missing file -> error, never panic.
        assert!(delete_startup_entry("hkcu", "", &dir_s, "zedo.lnk", "").is_err());
        // No target at all -> usage error.
        assert!(delete_startup_entry("hkcu", "", "", "x", "").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn approval_blob_and_command_parse() {
        let on = approval_blob(true);
        assert_eq!(on[0], 0x02);
        assert!(on[1..].iter().all(|&b| b == 0));
        let off = approval_blob(false);
        assert_eq!(off[0], 0x03);
        assert!(off[1..].iter().all(|&b| b == 0));

        assert_eq!(exe_from_command(r#""C:\Program Files\App\app.exe" --flag"#).as_deref(), Some("C:\\Program Files\\App\\app.exe"));
        assert_eq!(exe_from_command("C:\\Tools\\tool.exe /q").as_deref(), Some("C:\\Tools\\tool.exe"));
        assert_eq!(exe_from_command("  "), None);
        // RunOnce has no approval mechanism: the empty subkey is the gate.
        assert!(set_startup_enabled("hkcu", "", "x", true).is_err());
        assert!(set_startup_enabled("bogus", "Run", "x", true).is_err(), "unknown hive rejected");
    }

    /// Independent minimal reader with the canonical key paths hardcoded, so a typo in the
    /// production paths fails these tests. Registry reads only — no side effects.
    unsafe fn value_names(root: HKEY, path: &str) -> Vec<String> {
        let wide = to_wide(path);
        let mut hkey: HKEY = mem::zeroed();
        // SAFETY: test-local; `root` is a documented root handle; buffers are valid and
        // sized; `lpreserved` is null; out parameters are valid.
        if RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut hkey) != 0 || hkey.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut name_buf = vec![0u16; NAME_BUF];
        let mut data_buf = vec![0u8; DATA_BUF];
        let mut index = 0u32;
        loop {
            let mut name_len = name_buf.len() as u32;
            let mut data_len = data_buf.len() as u32;
            let mut vtype = 0u32;
            // SAFETY: same contracts as `read_values`.
            let status = RegEnumValueW(
                hkey,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                ptr::null(),
                &mut vtype,
                data_buf.as_mut_ptr(),
                &mut data_len,
            );
            if status != 0 {
                break;
            }
            out.push(name_from_buffer(&name_buf, name_len as usize));
            index += 1;
        }
        // SAFETY: `hkey` was opened here and is valid.
        RegCloseKey(hkey);
        out
    }

    /// Independent blob reader: (value name, first data byte) for a StartupApproved-style key.
    unsafe fn approved_first_bytes(root: HKEY, path: &str) -> Vec<(String, u8)> {
        let wide = to_wide(path);
        let mut hkey: HKEY = mem::zeroed();
        // SAFETY: test-local; same contracts as `value_names`.
        if RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut hkey) != 0 || hkey.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut name_buf = vec![0u16; NAME_BUF];
        let mut data_buf = vec![0u8; 64];
        let mut index = 0u32;
        loop {
            let mut name_len = name_buf.len() as u32;
            let mut data_len = data_buf.len() as u32;
            let mut vtype = 0u32;
            // SAFETY: same contracts as `value_names`.
            let status = RegEnumValueW(
                hkey,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                ptr::null(),
                &mut vtype,
                data_buf.as_mut_ptr(),
                &mut data_len,
            );
            if status != 0 {
                break;
            }
            if let Some(&b) = data_buf.first() {
                out.push((name_from_buffer(&name_buf, name_len as usize), b));
            }
            index += 1;
        }
        // SAFETY: `hkey` was opened here and is valid.
        RegCloseKey(hkey);
        out
    }

    #[test]
    fn lists_without_panicking_and_rows_are_well_formed() {
        let apps = list_startup_apps();
        assert!(apps.iter().all(|a| !a.name.is_empty()), "empty startup-app name");
        // Tri-state sanity: Some(false) rows are exactly the "disabled via StartupApproved"
        // ones; nothing else about the machine is asserted (it varies per box).
        assert!(apps
            .iter()
            .filter(|a| a.enabled == Some(false))
            .all(|a| !a.name.is_empty()));
    }

    #[test]
    fn every_run_key_value_appears_in_the_list() {
        let apps = list_startup_apps();
        // SAFETY: test-local registry reads (independent reader, hardcoded canonical paths).
        unsafe {
            // 8.5c: HKLM plain Run is now `RegistryRunMachine`; the Wow64 variants stay
            // `RegistryRun`.
            let paths = [
                (
                    "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
                    StartupLocation::RegistryRun,
                    StartupLocation::RegistryRunMachine,
                ),
                (
                    "Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce",
                    StartupLocation::RegistryRunOnce,
                    StartupLocation::RegistryRunOnce,
                ),
                (
                    "Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\Run",
                    StartupLocation::RegistryRun,
                    StartupLocation::RegistryRun,
                ),
                (
                    "Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\RunOnce",
                    StartupLocation::RegistryRunOnce,
                    StartupLocation::RegistryRunOnce,
                ),
            ];
            for (path, loc_hkcu, loc_hklm) in paths {
                let hkcu_names = value_names(HKEY_CURRENT_USER, path);
                let hklm_names = value_names(HKEY_LOCAL_MACHINE, path);
                for name in hkcu_names {
                    assert!(
                        apps.iter().any(|a| a.name.eq_ignore_ascii_case(&name)
                            && a.location == loc_hkcu),
                        "{loc_hkcu:?} value {name:?} ({path}) missing from list_startup_apps()"
                    );
                }
                for name in hklm_names {
                    assert!(
                        apps.iter().any(|a| a.name.eq_ignore_ascii_case(&name)
                            && a.location == loc_hklm),
                        "{loc_hklm:?} value {name:?} ({path}) missing from list_startup_apps()"
                    );
                }
            }
        }
    }

    #[test]
    fn disabled_startup_approved_entries_map_to_some_false() {
        let apps = list_startup_apps();
        // SAFETY: test-local registry reads (independent blob reader).
        unsafe {
            for (root, sub) in [
                (HKEY_CURRENT_USER, format!("{APPROVED_BASE}\\Run")),
                (HKEY_CURRENT_USER, format!("{APPROVED_BASE}\\Run32")),
                (HKEY_LOCAL_MACHINE, format!("{APPROVED_BASE}\\Run")),
                (HKEY_LOCAL_MACHINE, format!("{APPROVED_BASE}\\Run32")),
            ] {
                for (name, first_byte) in approved_first_bytes(root, &sub) {
                    // 0x03 = disabled per the StartupApproved blob format.
                    if first_byte != 0x03 {
                        continue;
                    }
                    // If the approved name backs a live Run entry, the output must mark it
                    // disabled. Orphan approvals (no matching entry) are skipped.
                    let matching: Vec<&StartupApp> = apps
                        .iter()
                        .filter(|a| {
                            a.name.eq_ignore_ascii_case(&name)
                                && a.location == StartupLocation::RegistryRun
                        })
                        .collect();
                    for app in matching {
                        assert_eq!(
                            app.enabled,
                            Some(false),
                            "StartupApproved blob for {name:?} says disabled but the entry is {:?}",
                            app.enabled
                        );
                    }
                }
            }
        }
    }
}