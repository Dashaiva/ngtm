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
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, GetProcessId, WaitForSingleObject, PROCESS_INFORMATION,
    STARTUPINFOW,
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

/// Audit C3: quote ONE argument for a Windows command line the way `CommandLineToArgvW`
/// expects it to be parsed back — the argument is wrapped in quotes; every `"` becomes
/// `\"`; runs of backslashes are doubled when they immediately precede a `"` or end the
/// argument (otherwise a trailing `\` would escape the closing quote and merge tokens).
/// Used for every elevated child argument (registry names, folder paths, temp files).
pub fn arg_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 3);
    out.push('"');
    let mut bs = 0usize;
    for ch in s.chars() {
        match ch {
            '\\' => bs += 1,
            '"' => {
                for _ in 0..bs * 2 {
                    out.push('\\');
                }
                bs = 0;
                out.push('\\');
                out.push('"');
            }
            _ => {
                for _ in 0..bs {
                    out.push('\\');
                }
                bs = 0;
                out.push(ch);
            }
        }
    }
    // Trailing backslashes precede the closing quote -> double them.
    for _ in 0..bs * 2 {
        out.push('\\');
    }
    out.push('"');
    out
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

/// Elevated launch: `ShellExecuteW("runas")` on the split command (fire-and-forget: the
/// pid is reported when the shell hands one back).
fn run_elevated(command: &str) -> Result<LaunchResult, String> {
    let (app, params) = split_app_params(command);
    if app.is_empty() {
        return Err("Enter a program name or command.".to_string());
    }
    let h = shell_execute_runas(&app, &params)?;
    let pid = if h.is_null() {
        None
    } else {
        // SAFETY: the shell handed back a live process handle (SEE_MASK_NOCLOSEPROCESS).
        let pid = unsafe { GetProcessId(h) };
        // SAFETY: `h` was returned by the shell call above and is closed exactly once here.
        unsafe { CloseHandle(h) };
        if pid != 0 { Some(pid) } else { None }
    };
    Ok(LaunchResult {
        pid,
        elevated: true,
    })
}

/// Launch `command` elevated (UAC prompt) and wait for the child to exit, resolving the
/// outcome from its exit code (2.c4 on-demand UAC). The child is expected to be a headless
/// NGTM CLI mode (`--svc …`): no window, no console — the exit code is the only channel
/// back, which is exactly what this waits for.
///
/// # Errors
/// - The UAC prompt was declined / the launch failed (mapped shell message).
/// - The shell accepted the launch but handed no process handle back (nothing to observe).
/// - The child did not exit within `timeout` (the action may still land later).
/// - The child exited non-zero (the action failed inside the elevated child).
pub fn run_elevated_wait(command: &str, timeout: Duration) -> Result<(), String> {
    let (app, params) = split_app_params(command);
    if app.is_empty() {
        return Err("Enter a program name or command.".to_string());
    }
    let h = shell_execute_runas(&app, &params)?;
    if h.is_null() {
        return Err(
            "The elevated launch completed without a process handle to observe."
                .to_string(),
        );
    }
    let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
    // SAFETY: `h` came from the successful shell call above (SEE_MASK_NOCLOSEPROCESS) and
    // stays valid until closed below.
    let wait = unsafe { WaitForSingleObject(h, ms) };
    let outcome = match wait {
        WAIT_OBJECT_0 => {
            let mut code: u32 = 1;
            // SAFETY: `h` is still valid (the process exited; the handle is open).
            let ok = unsafe { GetExitCodeProcess(h, &mut code) };
            if ok == 0 {
                Err("The elevated action finished but its exit code could not be read.".to_string())
            } else if code == 0 {
                Ok(())
            } else {
                Err(format!(
                    "The elevated action failed (exit code {code}); the service may deny even \
                     administrator rights."
                ))
            }
        }
        WAIT_TIMEOUT => Err(format!(
            "The elevated action did not finish within {} s (it may still land).",
            timeout.as_secs()
        )),
        _ => Err("The elevated action could not be observed.".to_string()),
    };
    // SAFETY: `h` was returned by the shell call above and is closed exactly once here.
    unsafe { CloseHandle(h) };
    outcome
}

/// Fire-and-forget `runas` launch that hands the caller the child process handle without
/// waiting (4.1b net worker: the parent must keep observing the child, so it needs the
/// handle itself rather than [`run_elevated_wait`]'s bounded wait). The caller owns the
/// handle and must `CloseHandle` it.
pub fn launch_runas(app: &str, params: &str) -> Result<HANDLE, String> {
    shell_execute_runas(app, params)
}

/// The `runas` shell launch behind [`run_elevated`] / [`run_elevated_wait`]: returns the
/// child process handle (`SEE_MASK_NOCLOSEPROCESS`; possibly null on shells that decline to
/// hand one back). The caller owns the handle and must `CloseHandle` it.
fn shell_execute_runas(app: &str, params: &str) -> Result<HANDLE, String> {
    let verb = wide("runas");
    let file = wide(app);
    let params_w = if params.is_empty() { Vec::new() } else { wide(params) };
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
    Ok(sei.hProcess)
}

/// "Create dump file" (owner round 29, TM parity): a full user-mode minidump of `pid`
/// into %TEMP%, named `ngtm_dump_<pid>_<epoch-secs>.dmp`. Returns the written path.
///
/// Synchronous by design (TM blocks with a progress UI too): on-demand, user-initiated,
/// never on the sampling path. Protected/other-user processes the caller can't open
/// degrade to `Err` (R6 — the status bar carries the message).
pub fn create_dump_file(pid: u32) -> Result<String, String> {
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        MiniDumpWriteDump, MiniDumpWithFullMemory,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_ALL_ACCESS};

    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("ngtm_dump_{pid}_{secs}.dmp"));
    let path_w = wide(&path.to_string_lossy());
    // SAFETY: CreateFileW with NUL-terminated wide path; buffers outlive the call.
    let h_file = unsafe {
        CreateFileW(
            path_w.as_ptr(),
            0x40000000, // GENERIC_WRITE
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if h_file.is_null() || h_file == INVALID_HANDLE_VALUE {
        return Err(dump_error("cannot open dump file"));
    }
    // SAFETY: PROCESS_ALL_ACCESS open of the target; failure degrades (protected process).
    let h_proc = unsafe { OpenProcess(PROCESS_ALL_ACCESS, 0, pid) };
    if h_proc.is_null() || h_proc == INVALID_HANDLE_VALUE {
        unsafe { CloseHandle(h_file) };
        return Err(dump_error("cannot open target process"));
    }
    // SAFETY: both handles valid; the four trailing pointers are null (no exception/user
    // stream/callback); dbghelp writes synchronously and returns.
    let ok = unsafe {
        MiniDumpWriteDump(
            h_proc,
            pid,
            h_file,
            MiniDumpWithFullMemory,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    unsafe {
        CloseHandle(h_proc);
        CloseHandle(h_file);
    }
    if ok == 0 {
        return Err(dump_error("MiniDumpWriteDump failed"));
    }
    Ok(path.to_string_lossy().to_string())
}

/// `GetLastError` mapped for the dump path (code + short text).
fn dump_error(what: &str) -> String {
    let code = unsafe { GetLastError() };
    format!("{what} (winerror {code})")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit C3: the escaper must round-trip through CommandLineToArgvW rules — trailing
    /// backslashes doubled before the closing quote, embedded quotes escaped.
    #[test]
    fn arg_quote_escapes_backslashes_and_quotes() {
        assert_eq!(arg_quote("plain"), "\"plain\"");
        assert_eq!(arg_quote(r"C:\app\x.exe"), r#""C:\app\x.exe""#);
        // Trailing backslash must be doubled or it would escape the closing quote.
        assert_eq!(arg_quote(r"C:\folder\"), r#""C:\folder\\""#);
        // Embedded quote becomes \" (with backslash run doubled before it).
        assert_eq!(arg_quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(arg_quote(r#"a\"b"#), r#""a\\\"b""#);
    }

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

    /// 2.c4 hermetic check: the blank-command guard fires before any shell call (no UAC
    /// prompt). The wait path itself cannot be smoke-tested headlessly (it would pop a
    /// prompt) — the owner verifies it during natural-instance service control.
    #[test]
    fn elevated_wait_rejects_blank_command() {
        let e = run_elevated_wait("", Duration::from_secs(1)).unwrap_err();
        assert!(e.contains("Enter a program"), "got: {e}");
    }

    /// 2.c4: the on-demand UAC retry's command line quotes the exe path and the service
    /// name (both may contain spaces) and splits back cleanly through the launch parser.
    #[test]
    fn svc_retry_command_splits_cleanly() {
        let cmd = r#""C:\Program Files\NGTM\ngtm.exe" --svc stop "My Service""#;
        let (app, params) = split_app_params(cmd);
        assert_eq!(app, r#"C:\Program Files\NGTM\ngtm.exe"#);
        assert_eq!(params, r#"--svc stop "My Service""#);
    }
}
