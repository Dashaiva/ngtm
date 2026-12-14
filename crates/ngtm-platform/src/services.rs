//! Windows service enumeration and control via the Service Control Manager (advapi32).
//!
//! Chunk 1.5a. Enumeration uses `OpenSCManagerW` + `EnumServicesStatusExW`
//! (`SC_ENUM_PROCESS_INFO`), which pages through every win32 service and driver and returns
//! name, display name, state, PID and service type in one buffer. Start type is not part of
//! that buffer, so each service is additionally opened with `SERVICE_QUERY_CONFIG` and read
//! via `QueryServiceConfigW`; a service that refuses the query degrades to
//! `ServiceStartType::Unknown` instead of failing the whole list.
//!
//! Control uses `OpenServiceW` + `StartServiceW` / `ControlService(SERVICE_CONTROL_STOP)`,
//! then polls `QueryServiceStatusEx` briefly so callers learn the outcome, not just that the
//! request was accepted. Starting/stopping real services usually needs administrator rights;
//! access-denied comes back as `Err` with the mapped Win32 message (docs/risks.md R7).

use std::mem;
use std::ptr;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ACCESS_DENIED, ERROR_MORE_DATA, ERROR_SERVICE_ALREADY_RUNNING,
    ERROR_SERVICE_DISABLED, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_MARKED_FOR_DELETE,
    ERROR_SERVICE_NOT_ACTIVE, ERROR_SERVICE_REQUEST_TIMEOUT, ERROR_SERVICE_SPECIFIC_ERROR,
    ERROR_SHUTDOWN_IN_PROGRESS,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW,
    QueryServiceConfigW, QueryServiceStatusEx, StartServiceW, SC_ENUM_PROCESS_INFO,
    SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE, SC_STATUS_PROCESS_INFO,
    ENUM_SERVICE_STATUS_PROCESSW, QUERY_SERVICE_CONFIGW, SC_HANDLE, SERVICE_ACTIVE,
    SERVICE_AUTO_START, SERVICE_BOOT_START, SERVICE_CONTINUE_PENDING, SERVICE_CONTROL_STOP,
    SERVICE_DEMAND_START, SERVICE_DISABLED, SERVICE_FILE_SYSTEM_DRIVER, SERVICE_INACTIVE,
    SERVICE_KERNEL_DRIVER, SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_QUERY_CONFIG,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    SERVICE_SYSTEM_START, SERVICE_WIN32_OWN_PROCESS, SERVICE_WIN32_SHARE_PROCESS,
};

/// Legacy `SERVICE_INTERACTIVE_PROCESS` modifier flag (0x100). Not exported by
/// windows-sys 0.61; combined with `SERVICE_WIN32_*` on interactive win32 services.
const SERVICE_INTERACTIVE_PROCESS: u32 = 0x100;

/// How long start/stop polling waits for a state change before giving up.
const CONTROL_WAIT_MS: u64 = 3_000;
/// Poll interval while waiting for a service state change.
const POLL_INTERVAL_MS: u64 = 100;

/// Current state of a service (mirrors `SERVICE_STATUS.dwCurrentState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    Running,
    Stopped,
    Paused,
    StartPending,
    ContinuePending,
    PausePending,
    StopPending,
    Unknown,
}

/// Start type from the service configuration (mirrors `QUERY_SERVICE_CONFIGW.dwStartType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStartType {
    Automatic,
    Manual,
    Disabled,
    Boot,
    System,
    Unknown,
}

/// Process model of a service (mirrors the `SERVICE_*` type flags of
/// `SERVICE_STATUS.dwServiceType`). [`ServiceType::InteractiveProcess`] is the legacy
/// `SERVICE_INTERACTIVE_PROCESS` modifier flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceType {
    Win32OwnProcess,
    Win32ShareProcess,
    InteractiveProcess,
    KernelDriver,
    FileSystemDriver,
    Unknown,
}

/// One enumerated Windows service.
#[derive(Debug, Clone)]
pub struct ServiceInfo {
    /// Service key name (e.g. `EventLog`) — the name `start_service`/`stop_service` take.
    pub name: String,
    /// Localized display name (e.g. `Windows Event Log`).
    pub display_name: String,
    pub state: ServiceState,
    pub start_type: ServiceStartType,
    pub service_type: ServiceType,
    /// PID of the service host process; 0 when the service is not running or is a driver.
    pub process_id: u32,
    /// 8.5c: binary path from the service config (`lpBinaryPathName`), first token only
    /// (args stripped); `None` when the config could not be read. Drives the
    /// "Hide Microsoft" filter.
    pub image_path: Option<String>,
}

/// 8.5c: pure vendor heuristic — a service whose binary lives under the Windows directory
/// is treated as Microsoft (TM/Autoruns use publisher verification; a path check is the
/// zero-dependency approximation, and misclassifying a third-party service that happens
/// to sit in `C:\Windows` only hides it from the filtered view).
pub fn is_microsoft_path(path: Option<&str>) -> bool {
    let Some(p) = path else { return false };
    let lower = p.to_lowercase();
    lower.starts_with(r"c:\windows\") || lower.starts_with(r"\systemroot\")
}

fn map_state(raw: u32) -> ServiceState {
    match raw {
        SERVICE_RUNNING => ServiceState::Running,
        SERVICE_STOPPED => ServiceState::Stopped,
        SERVICE_PAUSED => ServiceState::Paused,
        SERVICE_START_PENDING => ServiceState::StartPending,
        SERVICE_CONTINUE_PENDING => ServiceState::ContinuePending,
        SERVICE_PAUSE_PENDING => ServiceState::PausePending,
        SERVICE_STOP_PENDING => ServiceState::StopPending,
        _ => ServiceState::Unknown,
    }
}

fn map_start_type(raw: u32) -> ServiceStartType {
    match raw {
        SERVICE_AUTO_START => ServiceStartType::Automatic,
        SERVICE_DEMAND_START => ServiceStartType::Manual,
        SERVICE_DISABLED => ServiceStartType::Disabled,
        SERVICE_BOOT_START => ServiceStartType::Boot,
        SERVICE_SYSTEM_START => ServiceStartType::System,
        _ => ServiceStartType::Unknown,
    }
}

fn map_service_type(raw: u32) -> ServiceType {
    match raw {
        SERVICE_KERNEL_DRIVER => ServiceType::KernelDriver,
        SERVICE_FILE_SYSTEM_DRIVER => ServiceType::FileSystemDriver,
        // Checked before the win32 variants: interactive services carry the 0x100 modifier
        // on top of `SERVICE_WIN32_*`, so the combined value matches neither exactly.
        _ if raw & SERVICE_INTERACTIVE_PROCESS != 0 => ServiceType::InteractiveProcess,
        SERVICE_WIN32_OWN_PROCESS => ServiceType::Win32OwnProcess,
        SERVICE_WIN32_SHARE_PROCESS => ServiceType::Win32ShareProcess,
        _ => ServiceType::Unknown,
    }
}

fn state_name(state: ServiceState) -> &'static str {
    match state {
        ServiceState::Running => "running",
        ServiceState::Stopped => "stopped",
        ServiceState::Paused => "paused",
        ServiceState::StartPending => "start pending",
        ServiceState::ContinuePending => "continue pending",
        ServiceState::PausePending => "pause pending",
        ServiceState::StopPending => "stop pending",
        ServiceState::Unknown => "unknown",
    }
}

/// NUL-terminated UTF-16 string owned by the SCM buffer.
///
/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated wide string.
unsafe fn from_wide(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: caller guarantees a NUL-terminated wide string; the scan stops at the first
    // NUL, which always exists.
    while *ptr.add(len) != 0 {
        len += 1;
    }
    // SAFETY: `len` elements starting at `ptr` are valid wide chars up to (excluding) the NUL.
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Human-readable message for a Win32 error code, with the common SCM failures mapped.
fn win32_message(op: &str, code: u32) -> String {
    let detail = match code {
        ERROR_ACCESS_DENIED => "access denied (administrator rights may be required)",
        ERROR_SERVICE_DOES_NOT_EXIST => "no service with that name exists",
        ERROR_SERVICE_ALREADY_RUNNING => "the service is already running",
        ERROR_SERVICE_DISABLED => "the service is disabled",
        ERROR_SERVICE_MARKED_FOR_DELETE => "the service is marked for deletion",
        ERROR_SERVICE_NOT_ACTIVE => "the service has not been started",
        ERROR_SERVICE_REQUEST_TIMEOUT => {
            "the service did not respond to the start or control request in a timely fashion"
        }
        ERROR_SERVICE_SPECIFIC_ERROR => "the service returned a service-specific error code",
        ERROR_SHUTDOWN_IN_PROGRESS => "the system is shutting down",
        _ => "unrecognized error code",
    };
    format!("{op} failed: Win32 error {code}: {detail}")
}

/// Start type + binary path via `QueryServiceConfigW`; start type degrades to
/// [`ServiceStartType::Unknown`] and the path to `None` when the config cannot be read
/// (protected service, access denied). Needs no elevation beyond the SCM connect we
/// already hold.
///
/// # Safety
/// `scm` must be a valid service-control-manager handle.
unsafe fn query_start_type(scm: SC_HANDLE, name: &str) -> (ServiceStartType, Option<String>) {
    let name_wide = to_wide(name);
    // SAFETY: `scm` is a valid SCM handle (checked by caller); `name_wide` is a NUL-terminated
    // wide string that outlives the call.
    let svc = OpenServiceW(scm, name_wide.as_ptr(), SERVICE_QUERY_CONFIG);
    if svc.is_null() {
        return (ServiceStartType::Unknown, None);
    }
    let mut cfg: QUERY_SERVICE_CONFIGW = mem::zeroed();
    let mut needed: u32 = 0;
    // SAFETY: `svc` is a valid service handle; `cfg` is zero-initialized with the size the
    // API expects; `needed` is a valid out parameter.
    let ok = QueryServiceConfigW(
        svc,
        &mut cfg,
        mem::size_of::<QUERY_SERVICE_CONFIGW>() as u32,
        &mut needed,
    );
    // SAFETY: `svc` was opened by us and is valid.
    CloseServiceHandle(svc);
    if ok == 0 {
        return (ServiceStartType::Unknown, None);
    }
    // 8.5c: first token of the binary path (service binaries may carry args after the
    // path, quoted or not). `lpBinaryPathName` is null-or-wide per the API contract.
    let image_path = if cfg.lpBinaryPathName.is_null() {
        None
    } else {
        let full = from_wide(cfg.lpBinaryPathName);
        let first = full
            .trim()
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches('"')
            .to_string();
        if first.is_empty() { None } else { Some(first) }
    };
    (map_start_type(cfg.dwStartType), image_path)
}

/// Every service visible to the current user — active and inactive, win32 services and
/// drivers — via `OpenSCManagerW` + `EnumServicesStatusExW`.
///
/// Returns an empty vec when the SCM cannot be opened. One unreadable service never fails
/// the list: its start type degrades to [`ServiceStartType::Unknown`] (docs/risks.md R6/R7).
/// Note: resolving start types costs one `OpenServiceW`/`QueryServiceConfigW` round-trip per
/// service; revisit if tick cost matters (the enumeration itself is a paged buffer fill).
pub fn list_services() -> Vec<ServiceInfo> {
    // SAFETY: all calls are plain Win32 SCM APIs with documented contracts. The enum buffer
    // is a `Vec<u8>` (the allocator aligns it to >= 8 bytes, which covers the 8-byte struct
    // alignment on x64) and is sized by the API itself; record pointers
    // (`lpServiceName`/`lpDisplayName`) point into that same buffer and are read as
    // NUL-terminated wide strings before the buffer is resized or dropped.
    unsafe {
        let scm = OpenSCManagerW(
            ptr::null(),
            ptr::null(),
            SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE,
        );
        if scm.is_null() {
            return Vec::new();
        }

        let mut out = Vec::new();
        let mut buf: Vec<u8> = vec![0u8; 64 * 1024];
        let mut resume: u32 = 0;

        loop {
            let mut bytes_needed: u32 = 0;
            let mut returned: u32 = 0;
            // SAFETY: `scm` valid; `buf` is aligned and at least `buf.len()` bytes; the
            // remaining arguments are valid out/in-out pointers; group name is null.
            let ok = EnumServicesStatusExW(
                scm,
                SC_ENUM_PROCESS_INFO,
                SERVICE_KERNEL_DRIVER
                    | SERVICE_FILE_SYSTEM_DRIVER
                    | SERVICE_WIN32_OWN_PROCESS
                    | SERVICE_WIN32_SHARE_PROCESS,
                SERVICE_ACTIVE | SERVICE_INACTIVE,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut bytes_needed,
                &mut returned,
                &mut resume,
                ptr::null(),
            );
            // Capture immediately: any intervening Win32 call may change the last-error
            // value, and we must not call anything between the API and this read.
            let err = GetLastError();

            if ok == 0 {
                if err == ERROR_MORE_DATA {
                    // A failed call's resume handle is not a valid continuation point (the
                    // SCM restarts from the beginning on retry), so reset it and grow the
                    // buffer. Grow past what the API reported (and at least double) so a
                    // bogus zero-size report can never spin forever.
                    resume = 0;
                    let new_len = (bytes_needed as usize).max(buf.len() * 2);
                    buf.resize(new_len, 0u8);
                    continue;
                }
                // SCM refused enumeration (or the page failed); keep what we collected.
                break;
            }

            // SAFETY: on success the API wrote `returned` well-formed
            // `ENUM_SERVICE_STATUS_PROCESSW` records into `buf`; each record's name pointers
            // point inside `buf` at NUL-terminated wide strings.
            let records = buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW;
            for i in 0..returned as usize {
                // SAFETY: record `i` of `returned` was just filled by the API.
                let rec = &*records.add(i);
                let stype_raw = rec.ServiceStatusProcess.dwServiceType;
                let state_raw = rec.ServiceStatusProcess.dwCurrentState;
                let pid = rec.ServiceStatusProcess.dwProcessId;
                // SAFETY: name/display pointers are null or point into `buf`.
                let name = from_wide(rec.lpServiceName);
                let display_name = from_wide(rec.lpDisplayName);
                let (start_type, image_path) = query_start_type(scm, &name);
                out.push(ServiceInfo {
                    name,
                    display_name,
                    state: map_state(state_raw),
                    start_type,
                    service_type: map_service_type(stype_raw),
                    process_id: pid,
                    image_path,
                });
            }

            // Termination: after a successful call, a zero resume handle means this page
            // contained everything remaining. Feeding 0 back in restarts the enumeration
            // from the beginning (the same first page forever, observed empirically), so
            // stop here instead of waiting for `returned == 0`.
            if returned == 0 || resume == 0 {
                break;
            }
        }

        // SAFETY: `scm` was opened by us and is valid.
        CloseServiceHandle(scm);
        out
    }
}

/// Current `SERVICE_STATUS_PROCESS` for an open service handle, or `None` on query failure.
///
/// # Safety
/// `svc` must be a valid service handle.
unsafe fn query_status(svc: SC_HANDLE) -> Option<SERVICE_STATUS_PROCESS> {
    let mut st: SERVICE_STATUS_PROCESS = mem::zeroed();
    // SAFETY: `svc` valid; `st` zero-initialized with the size the API expects; the
    // bytes-needed out parameter may be null per the API contract.
    let ok = QueryServiceStatusEx(
        svc,
        SC_STATUS_PROCESS_INFO,
        &mut st as *mut SERVICE_STATUS_PROCESS as *mut u8,
        mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
        ptr::null_mut(),
    );
    if ok != 0 {
        Some(st)
    } else {
        None
    }
}

/// Poll `QueryServiceStatusEx` until the state is one of `targets` or `timeout` elapses.
/// Returns the last observed status (zeroed if no poll ever succeeded).
///
/// # Safety
/// `svc` must be a valid service handle.
unsafe fn wait_for_status(
    svc: SC_HANDLE,
    targets: &[u32],
    timeout: Duration,
) -> SERVICE_STATUS_PROCESS {
    let mut last: SERVICE_STATUS_PROCESS = mem::zeroed();
    if let Some(st) = query_status(svc) {
        last = st;
        if targets.contains(&st.dwCurrentState) {
            return st;
        }
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
        if let Some(st) = query_status(svc) {
            last = st;
            if targets.contains(&st.dwCurrentState) {
                return st;
            }
        }
    }
    last
}

/// Outcome of a start: Running => Ok; stopped immediately => Err with the exit code;
/// still pending at timeout => Ok (the start is merely in flight).
///
/// # Safety
/// `svc` must be a valid service handle.
unsafe fn wait_for_start(svc: SC_HANDLE) -> Result<(), String> {
    let st = wait_for_status(
        svc,
        &[SERVICE_RUNNING, SERVICE_STOPPED],
        Duration::from_millis(CONTROL_WAIT_MS),
    );
    match st.dwCurrentState {
        SERVICE_RUNNING => Ok(()),
        SERVICE_STOPPED => Err(format!(
            "service started and immediately stopped (Win32 exit code {})",
            st.dwWin32ExitCode
        )),
        _ => Ok(()), // StartPending at timeout: still coming up.
    }
}

/// Outcome of a stop: Stopped => Ok; anything else at timeout => Err with the state.
///
/// # Safety
/// `svc` must be a valid service handle.
unsafe fn wait_for_stop(svc: SC_HANDLE) -> Result<(), String> {
    let st = wait_for_status(svc, &[SERVICE_STOPPED], Duration::from_millis(CONTROL_WAIT_MS));
    if st.dwCurrentState == SERVICE_STOPPED {
        Ok(())
    } else {
        Err(format!(
            "service did not stop within {CONTROL_WAIT_MS} ms (still {})",
            state_name(map_state(st.dwCurrentState))
        ))
    }
}

enum ServiceAction {
    Start,
    Stop,
    /// Stop (when stoppable) then start — TM's Restart.
    Restart,
}

fn control_service(name: &str, access: u32, action: ServiceAction) -> Result<(), String> {
    // SAFETY: all calls are plain Win32 SCM APIs with documented contracts. Handles are
    // opened here and always closed on every path; `name_wide` outlives every call that
    // uses it; the `SERVICE_STATUS` buffer is zero-initialized with the size the API writes.
    unsafe {
        let scm = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return Err(win32_message("OpenSCManager", GetLastError()));
        }
        let name_wide = to_wide(name);
        let svc = OpenServiceW(scm, name_wide.as_ptr(), access | SERVICE_QUERY_STATUS);
        if svc.is_null() {
            let err = GetLastError();
            // SAFETY: `scm` was opened by us and is valid.
            CloseServiceHandle(scm);
            return Err(win32_message("OpenService", err));
        }

        let result = match action {
            ServiceAction::Start => {
                // SAFETY: `svc` valid; no argument pointers (dwnumserviceargs = 0).
                if StartServiceW(svc, 0, ptr::null()) == 0 {
                    Err(win32_message("StartService", GetLastError()))
                } else {
                    wait_for_start(svc)
                }
            }
            ServiceAction::Stop => {
                let mut status: SERVICE_STATUS = mem::zeroed();
                // SAFETY: `svc` valid; `status` zero-initialized; control code is a documented
                // constant.
                if ControlService(svc, SERVICE_CONTROL_STOP, &mut status) == 0 {
                    Err(win32_message("ControlService", GetLastError()))
                } else {
                    wait_for_stop(svc)
                }
            }
            ServiceAction::Restart => {
                // Stop first when the service is in a stoppable state (Running/Paused/
                // Pause pending); a stopped service goes straight to start. Pending/unknown
                // states also go straight to start — SCM maps the conflict (e.g. 1056 already
                // running) to a mapped Err (R7). No retry/backoff in v1: a stop-then-start
                // race surfaces as the SCM's own mapped error, same as TM.
                let mut stop_outcome: Option<Result<(), String>> = None;
                if let Some(st) = query_status(svc) {
                    let stoppable = st.dwCurrentState == SERVICE_RUNNING
                        || st.dwCurrentState == SERVICE_PAUSED
                        || st.dwCurrentState == SERVICE_PAUSE_PENDING;
                    if stoppable {
                        let mut status: SERVICE_STATUS = mem::zeroed();
                        // SAFETY: `svc` valid; `status` zero-initialized; control code is a
                        // documented constant.
                        if ControlService(svc, SERVICE_CONTROL_STOP, &mut status) == 0 {
                            stop_outcome = Some(Err(win32_message(
                                "ControlService",
                                GetLastError(),
                            )));
                        } else {
                            stop_outcome = Some(wait_for_stop(svc));
                        }
                    }
                }
                match stop_outcome {
                    Some(Err(e)) => Err(e),
                    _ => {
                        // SAFETY: `svc` valid; no argument pointers (dwnumserviceargs = 0).
                        if StartServiceW(svc, 0, ptr::null()) == 0 {
                            Err(win32_message("StartService", GetLastError()))
                        } else {
                            wait_for_start(svc)
                        }
                    }
                }
            }
        };

        // SAFETY: `svc` and `scm` were opened by us and are valid.
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        result
    }
}

/// Start a service by its key name (e.g. `EventLog`, not the display name).
/// Needs SERVICE_START access — usually administrator rights (docs/risks.md R7); access
/// denied is returned as `Err` with the Win32 message.
pub fn start_service(name: &str) -> Result<(), String> {
    control_service(name, SERVICE_START, ServiceAction::Start)
}

/// Stop a service by its key name (e.g. `EventLog`, not the display name).
/// Needs SERVICE_STOP access — usually administrator rights (docs/risks.md R7); access
/// denied is returned as `Err` with the Win32 message.
pub fn stop_service(name: &str) -> Result<(), String> {
    control_service(name, SERVICE_STOP, ServiceAction::Stop)
}

/// Restart a service by its key name: stop (when stoppable) then start, with the same
/// state-poll outcomes as start/stop. Needs SERVICE_STOP | SERVICE_START access — usually
/// administrator rights (R7); access denied is returned as `Err` with the Win32 message.
pub fn restart_service(name: &str) -> Result<(), String> {
    control_service(name, SERVICE_STOP | SERVICE_START, ServiceAction::Restart)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_services_including_a_known_one() {
        let services = list_services();
        assert!(!services.is_empty(), "SCM enumeration came back empty");

        // EventLog and RpcSs exist on every Windows install; the SCM name match is
        // case-insensitive (SCM keys are case-insensitive).
        assert!(
            services
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case("EventLog")
                    || s.name.eq_ignore_ascii_case("RpcSs")),
            "neither EventLog nor RpcSs found among {} services",
            services.len()
        );

        // Every row carries a name and a display name.
        assert!(services.iter().all(|s| !s.name.is_empty()), "empty service name");
        // Note: no pid assertion here on purpose — Running kernel drivers legitimately
        // report dwProcessId == 0 (no user-mode host), and SCM edge-state semantics are
        // not worth betting test stability on.
    }

    #[test]
    fn microsoft_path_heuristic() {
        assert!(is_microsoft_path(Some(r"C:\Windows\System32\services.exe")));
        assert!(is_microsoft_path(Some(r"c:\windows\system32\anything.exe")));
        assert!(!is_microsoft_path(Some(r"C:\Program Files\App\app.exe")));
        assert!(!is_microsoft_path(Some(r"C:\WindowsApps\Something\app.exe")), "WindowsApps is not the Windows dir");
        assert!(!is_microsoft_path(None), "unknown path is not Microsoft");
    }

    #[test]
    fn control_on_bogus_name_returns_err_gracefully() {
        // No real service is touched: the name cannot exist, so all calls must fail at
        // OpenServiceW with a mapped message instead of panicking or hanging.
        let started = start_service("__ngtm_nonexistent__");
        assert!(started.is_err(), "start_service on a bogus name should fail: {started:?}");
        let stopped = stop_service("__ngtm_nonexistent__");
        assert!(stopped.is_err(), "stop_service on a bogus name should fail: {stopped:?}");
        let restarted = restart_service("__ngtm_nonexistent__");
        assert!(
            restarted.is_err(),
            "restart_service on a bogus name should fail: {restarted:?}"
        );
        // The mapped message should identify the failure as a missing service.
        assert!(
            stopped.as_ref().unwrap_err().contains("1060"),
            "expected Win32 error 1060 (service does not exist) in message"
        );
        assert!(
            restarted.as_ref().unwrap_err().contains("1060"),
            "expected Win32 error 1060 (service does not exist) in restart message"
        );
    }
}