//! Process launching — "Run new task" (chunk 2.4b).
//!
//! Two launch paths, matching Task Manager semantics:
//! - **Direct** (default): `CreateProcessW` with the full command line; the new pid comes
//!   straight back from `PROCESS_INFORMATION`.
//! - **Elevated**: `ShellExecuteExW` with the `runas` verb — the OS shows the UAC prompt;
//!   `SEE_MASK_NOCLOSEPROCESS` hands back the process handle so the pid is still reportable.
//!   A declined UAC prompt surfaces as `ERROR_ACCESS_DENIED` → friendly message.
//!
//! House rules apply (docs/risks.md R6): never panic on bad input; every failure mode returns
//! a human-readable `Err(String)` suitable for the status bar or the dialog's error line.
//! Nothing here is on the sampling tick path — launches are on-demand, user-initiated.

use std::mem;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetProcessId, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// What a successful [`run_new_task`] produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchResult {
    /// The new process id when the OS handed one back (always for direct launches; for
    /// elevated launches it arrives with `SEE_MASK_NOCLOSEPROCESS` and could in principle be
    /// absent — callers must tolerate `None`).
    pub pid: Option<u32>,
    /// True when the launch went through the `runas` verb (UAC).
    pub elevated: bool,
}

/// Split a command line into `(application, parameters)`.
///
/// Handles a quoted first token (`"C:\Program Files\x\x.exe" -a`) and bare tokens
/// (`notepad file.txt`). An unterminated quote degrades gracefully: the whole remainder
/// becomes the application with no parameters (the OS will report "cannot find" if it is
/// not a real path). Leading/trailing whitespace is trimmed.
pub fn split_app_params(command: &str) -> (String, String) {
    let t = command.trim();
    if t.is_empty() {
        return (String::new(), String::new());
    }
    if let Some(rest) = t.strip_prefix('"') {
        match rest.find('"') {
            Some(end) => {
                // `end` is relative to `rest`, which starts at byte 1 of `t`.
                let app = &t[1..1 + end];
                let params = rest[end + 1..].trim().to_string();
                (app.to_string(), params)
            }
            None => (t.trim_matches('"').to_string(), String::new()),
        }
    } else {
        match t.find(char::is_whitespace) {
            Some(i) => (t[..i].to_string(), t[i..].trim().to_string()),
            None => (t.to_string(), String::new()),
        }
    }
}

/// UTF-16 + NUL terminator for the Win32 wide-string APIs.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Human-readable message for a failed launch (Win32 error code → what the user can act on).
fn launch_error_message(code: u32) -> String {
    match code {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => {
            "Windows cannot find that program. Check the spelling and try again.".to_string()
        }
        ERROR_ACCESS_DENIED => {
            "Access denied. Try 'Run with administrative privileges', or check the program's \
             security settings."
                .to_string()
        }
        _ => format!("Launch failed (Win32 error {code})."),
    }
}

/// Launch `command` (a full command line: program name plus optional arguments).
///
/// `elevated = false` → `CreateProcessW` (no UAC; rights = the caller's).
/// `elevated = true` → `ShellExecuteW("runas")` (UAC prompt; declining returns
/// `ERROR_ACCESS_DENIED`-flavored [`Err`]).
///
/// # Errors
/// Blank input, a program the OS cannot find, or a declined/failed UAC launch. The message
/// is user-facing text — safe to show verbatim in the status bar or dialog.
pub fn run_new_task(command: &str, elevated: bool) -> Result<LaunchResult, String> {
    if command.trim().is_empty() {
        return Err("Enter a program name or command.".to_string());
    }
    if elevated {
        run_elevated(command)
    } else {
        run_direct(command)
    }
}

/// Direct launch: `CreateProcessW` with the whole command line (the OS resolves the first
/// token as the module — search order: app dir, current dir, System32, Windows dir, PATH).
fn run_direct(command: &str) -> Result<LaunchResult, String> {
    let mut cmdline = wide(command.trim());
    let mut startup: STARTUPINFOW = unsafe { mem::zeroed() };
    startup.cb = mem::size_of::<STARTUPINFOW>() as u32;
    let mut info: PROCESS_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: all pointers are valid for the call; the command-line buffer outlives it;
    // startup/info are zeroed PODs with cbSize set. CreateProcessW does not retain them.
    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmdline.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            &mut startup,
            &mut info,
        )
    };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(launch_error_message(code));
    }
    // SAFETY: handles came back from the successful CreateProcessW above.
    let pid = unsafe {
        let pid = GetProcessId(info.hProcess);
        CloseHandle(info.hProcess);
        CloseHandle(info.hThread);
        pid
    };
    Ok(LaunchResult {
        pid: if pid != 0 { Some(pid) } else { None },
        elevated: false,
    })
}

/// Elevated launch: `ShellExecuteExW` with the `runas` verb. The app token and parameters
/// are split first (the shell API takes them separately, unlike CreateProcessW).
fn run_elevated(command: &str) -> Result<LaunchResult, String> {
    let (app, params) = split_app_params(command);
    if app.is_empty() {
        return Err("Enter a program name or command.".to_string());
    }
    let verb = wide("runas");
    let file = wide(&app);
    let params_w = if params.is_empty() { Vec::new() } else { wide(&params) };
    let mut sei: SHELLEXECUTEINFOW = unsafe { mem::zeroed() };
    sei.cbSize = mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.fMask = SEE_MASK_NOCLOSEPROCESS;
    sei.hwnd = std::ptr::null_mut();
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = file.as_ptr();
    sei.lpParameters = if params_w.is_empty() {
        std::ptr::null()
    } else {
        params_w.as_ptr()
    };
    sei.lpDirectory = std::ptr::null();
    sei.nShow = SW_SHOWNORMAL;
    sei.hInstApp = std::ptr::null_mut();
    sei.lpIDList = std::ptr::null_mut();
    sei.lpClass = std::ptr::null();
    sei.hkeyClass = std::ptr::null_mut();
    sei.dwHotKey = 0;
    sei.hProcess = std::ptr::null_mut();
    // SAFETY: every pointer field points into buffers that outlive the call (verb/file/
    // params_w are local and stay alive until ShellExecuteExW returns); sei is a zeroed POD
    // with cbSize set. The shell copies what it needs synchronously.
    let ok = unsafe { ShellExecuteExW(&mut sei) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        let msg = if code == ERROR_ACCESS_DENIED {
            "The UAC prompt was declined, or administrator rights are required.".to_string()
        } else {
            launch_error_message(code)
        };
        return Err(msg);
    }
    let pid = if sei.hProcess.is_null() {
        None
    } else {
        // SAFETY: the shell handed back a live process handle (SEE_MASK_NOCLOSEPROCESS).
        let pid = unsafe { GetProcessId(sei.hProcess) };
        unsafe { CloseHandle(sei.hProcess) };
        if pid != 0 { Some(pid) } else { None }
    };
    Ok(LaunchResult {
        pid,
        elevated: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_app_params_bare_token() {
        assert_eq!(split_app_params("notepad"), ("notepad".into(), "".into()));
        assert_eq!(
            split_app_params("notepad file.txt"),
            ("notepad".into(), "file.txt".into())
        );
        assert_eq!(
            split_app_params("  cmd   /c exit 0  "),
            ("cmd".into(), "/c exit 0".into())
        );
    }

    #[test]
    fn split_app_params_quoted_token() {
        assert_eq!(
            split_app_params(r#""C:\Program Files\App\x.exe" --flag arg"#),
            (r#"C:\Program Files\App\x.exe"#.into(), "--flag arg".into())
        );
        // Quoted app, no params.
        assert_eq!(
            split_app_params(r#""C:\x.exe""#),
            (r#"C:\x.exe"#.into(), "".into())
        );
    }

    #[test]
    fn split_app_params_degrades_gracefully() {
        // Blank.
        assert_eq!(split_app_params("   "), ("".to_string(), "".to_string()));
        // Unterminated quote: whole remainder is the app (OS will report "cannot find").
        assert_eq!(split_app_params(r#""abc def"#), ("abc def".into(), "".into()));
    }

    #[test]
    fn blank_command_is_rejected() {
        let e = run_new_task("   ", false).unwrap_err();
        assert!(e.contains("Enter a program"), "got: {e}");
        let e = run_new_task("", true).unwrap_err();
        assert!(e.contains("Enter a program"), "got: {e}");
    }

    #[test]
    fn nonexistent_program_fails_with_friendly_message() {
        // Hermetic: no process is created; CreateProcessW fails with FILE_NOT_FOUND.
        let e = run_new_task("ngtm-no-such-program-xyz.exe", false).unwrap_err();
        assert!(e.contains("cannot find"), "got: {e}");
    }

    /// Real-launch smoke: spawns a transient `cmd /c exit 0` (exits instantly). Run with
    /// `cargo test --workspace -- --ignored launch_smoke` when a live-desktop check is
    /// wanted; kept out of the normal suite so it never flashes a console during CI-style
    /// runs. The elevated path is NOT smoke-tested (it would pop a UAC prompt).
    #[test]
    #[ignore]
    fn launch_smoke_direct_creates_process() {
        let r = run_new_task("cmd.exe /c exit 0", false).expect("cmd.exe should launch");
        assert!(r.pid.is_some(), "direct launch must report a pid");
        assert!(!r.elevated);
    }
}
