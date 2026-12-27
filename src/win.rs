//! The Windows versions of the few things EO Mini does through the OS: process
//! information, job objects (a job's whole process tree stops together),
//! owner-only permissions, the console's Ctrl-C and hiding a typed secret.
//!
//! Only built on Windows; `crate::proc`, `crate::paths`, `crate::wait` and
//! `main.rs` call into it where Unix uses `/proc`, `ps`, process groups,
//! signals, file modes and termios.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree,
    STILL_ACTIVE, SetHandleInformation,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, ENABLE_ECHO_INPUT,
    GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    SetConsoleCtrlHandler, SetConsoleMode,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, OpenJobObjectW, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, GetCurrentProcess,
    GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
};

use crate::proc::Info;

/// The right to end a job object (winnt.h's `JOB_OBJECT_TERMINATE`).
const JOB_OBJECT_TERMINATE: u32 = 0x0008;

/// Leaving the caller's job, when that job allows it.
pub const BREAKAWAY_FROM_JOB: u32 = CREATE_BREAKAWAY_FROM_JOB;

/// How a job's runner starts: a console process group of its own (so a Ctrl-C
/// in the person's terminal doesn't reach it), no console window, and out of
/// the caller's job object, which might end it with the session.
pub const DETACHED_GROUP_FLAGS: u32 =
    CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB;

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// Closes a handle when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: the handle is ours and still open.
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn open_process(pid: u32, access: u32) -> Option<Owned> {
    // SAFETY: OpenProcess takes plain values and returns a handle or null.
    let h = unsafe { OpenProcess(access, 0, pid) };
    (!h.is_null()).then_some(Owned(h))
}

/// A program's short name: its file name without `.exe`.
fn short_name(exe: &[u16]) -> String {
    let len = exe.iter().position(|c| *c == 0).unwrap_or(exe.len());
    let name = String::from_utf16_lossy(&exe[..len]);
    match name.len().checked_sub(4) {
        Some(cut) if name[cut..].eq_ignore_ascii_case(".exe") => name[..cut].to_string(),
        _ => name,
    }
}

/// Every process in a snapshot: id, parent id and short name.
fn snapshot() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    // SAFETY: a process snapshot; the handle is closed by `Owned`.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return out;
    }
    let snap = Owned(snap);
    // SAFETY: PROCESSENTRY32W is plain data; dwSize must be set before the first call.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: the snapshot handle is open and the entry is sized.
    let mut more = unsafe { Process32FirstW(snap.0, &mut entry) } != 0;
    while more {
        out.push((
            entry.th32ProcessID,
            entry.th32ParentProcessID,
            short_name(&entry.szExeFile),
        ));
        // SAFETY: as above.
        more = unsafe { Process32NextW(snap.0, &mut entry) } != 0;
    }
    out
}

/// The id, parent, start time and name of `pid`, or `None` when there's no such process.
pub fn process_info(pid: u32) -> Option<Info> {
    let listed = snapshot().into_iter().find(|(p, _, _)| *p == pid);
    let handle = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION);
    let (start, exited) = match &handle {
        Some(h) => {
            let mut created = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut other = created;
            let (mut a, mut b) = (other, other);
            // SAFETY: the handle has query rights; the FILETIMEs are ours.
            let ok = unsafe { GetProcessTimes(h.0, &mut created, &mut other, &mut a, &mut b) };
            let start = if ok != 0 {
                (((created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64) >> 1) as i64
            } else {
                0
            };
            let mut code = 0u32;
            // SAFETY: as above.
            let ok = unsafe { GetExitCodeProcess(h.0, &mut code) };
            (start, ok != 0 && code != STILL_ACTIVE as u32)
        }
        None => (0, false),
    };
    match listed {
        Some((_, ppid, name)) => Some(Info {
            pid,
            ppid,
            start,
            name,
            zombie: exited,
        }),
        // A process that has ended but that someone still holds a handle to.
        None if handle.is_some() => Some(Info {
            pid,
            ppid: 0,
            start,
            name: String::new(),
            zombie: true,
        }),
        None => None,
    }
}

/// The ids of running processes whose program is `name` (without `.exe`).
pub fn processes_named(name: &str) -> Vec<u32> {
    snapshot()
        .into_iter()
        .filter(|(_, _, n)| n.eq_ignore_ascii_case(name))
        .map(|(p, _, _)| p)
        .collect()
}

/// Keeps this process's own input and output from the programs it starts from
/// here on, other than those told to share them. Windows otherwise hands them
/// on whatever a program's own input and output are set to, and one that
/// lives on then holds them open for a caller that reads to the end.
pub fn keep_std_handles() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: plain values; a handle that is missing or that can't be
        // changed is left as it is.
        unsafe {
            let h = GetStdHandle(which);
            if !h.is_null() && h != INVALID_HANDLE_VALUE {
                SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

fn job_name(pid: u32) -> Vec<u16> {
    wide(OsStr::new(&format!("Local\\eom-job-{pid}")))
}

static JOB: OnceLock<usize> = OnceLock::new();

/// Makes this process the head of a named job object (`Local\eom-job-<pid>`)
/// that ends every process in it when this process ends. The handle stays
/// open for the life of the process. Best effort: a process that can't join
/// one still runs, and `end_job_group` then ends it alone.
pub fn enter_job_group() {
    JOB.get_or_init(|| {
        let name = job_name(std::process::id());
        // SAFETY: a new named job object with default security.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), name.as_ptr()) };
        if job.is_null() {
            return 0;
        }
        // SAFETY: plain data, filled in below.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        // Ending the runner ends what it started. Breakaway is allowed so the
        // next job's runner, which this one starts after its own result
        // (`spawn_detached`, with the breakaway flag), isn't ended with it;
        // a script and its children start without that flag and stay in.
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: the job handle is open; the struct is the size we pass.
        unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            AssignProcessToJobObject(job, GetCurrentProcess());
        }
        // Kept open on purpose: closing it would end the group.
        job as usize
    });
}

/// Ends the group a job runner leads: its job object if it has one, else the
/// runner alone when it is an eom process. Returns whether anything was ended.
pub fn end_job_group(pid: u32) -> bool {
    let name = job_name(pid);
    // SAFETY: opens an existing named job for termination, or returns null.
    let job = unsafe { OpenJobObjectW(JOB_OBJECT_TERMINATE, 0, name.as_ptr()) };
    if !job.is_null() {
        let job = Owned(job);
        // SAFETY: the handle has terminate rights.
        return unsafe { TerminateJobObject(job.0, 1) } != 0;
    }
    let is_eom = process_info(pid).is_some_and(|i| i.name.eq_ignore_ascii_case("eom"));
    if !is_eom {
        return false;
    }
    match open_process(pid, PROCESS_TERMINATE) {
        // SAFETY: the handle has terminate rights.
        Some(h) => unsafe { TerminateProcess(h.0, 1) != 0 },
        None => false,
    }
}

/// This account's security id, like `S-1-5-21-…`.
pub(crate) fn user_sid() -> io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: our own process's token, for reading.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Owned(token);
    let mut len = 0u32;
    // SAFETY: asks for the size first.
    unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer holds `len` bytes, aligned for TOKEN_USER.
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            len,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call above filled a TOKEN_USER at the start of the buffer.
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut s: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: the SID points into `buf`, alive here; the string is freed below.
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut s) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a NUL-terminated string the system allocated.
    let text = unsafe {
        let mut n = 0;
        while *s.add(n) != 0 {
            n += 1;
        }
        let t = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s as _);
        t
    };
    Ok(text)
}

/// Gives this account, and nobody else, full control of `path`, dropping
/// what it inherited: the Windows `0700` (a folder, whose new files and
/// folders inherit it) or `0600` (a file).
pub fn make_private(path: &Path) -> io::Result<()> {
    let sid = user_sid()?;
    let inherit = if path.is_dir() { "OICI" } else { "" };
    let sddl = wide(OsStr::new(&format!("D:P(A;{inherit};FA;;;{sid})")));
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: parses our own string; the descriptor is freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `sd` is the descriptor parsed above.
    let ok = unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) };
    let result = if ok == 0 || present == 0 {
        Err(io::Error::last_os_error())
    } else {
        let name = wide(path.as_os_str());
        // SAFETY: the name is NUL-terminated and the DACL lives in `sd`.
        let err = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            )
        };
        if err == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(err as i32))
        }
    };
    // SAFETY: allocated by the parse above.
    unsafe { LocalFree(sd as _) };
    result
}

/// Calls `on_stop` (once per event) on Ctrl-C, Ctrl-Break or the console
/// closing, in place of ending the process.
pub fn catch_ctrl_c(on_stop: fn()) {
    static HANDLER: OnceLock<fn()> = OnceLock::new();
    unsafe extern "system" fn handle(kind: u32) -> windows_sys::core::BOOL {
        match kind {
            CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT => {
                if let Some(f) = HANDLER.get() {
                    f();
                }
                1
            }
            _ => 0,
        }
    }
    if HANDLER.set(on_stop).is_ok() {
        // SAFETY: registers a handler that only calls a plain function.
        unsafe { SetConsoleCtrlHandler(Some(handle), 1) };
    }
}

/// Turns off echo on the console's input. Returns the mode to restore, or
/// `None` when stdin isn't a Windows console (Git Bash's mintty, a pipe).
pub fn echo_off() -> Option<CONSOLE_MODE> {
    // SAFETY: the process's own stdin handle and a mode we own.
    unsafe {
        let h = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode: CONSOLE_MODE = 0;
        if h.is_null() || h == INVALID_HANDLE_VALUE || GetConsoleMode(h, &mut mode) == 0 {
            return None;
        }
        if SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT) == 0 {
            return None;
        }
        Some(mode)
    }
}

/// Puts back the console mode `echo_off` changed.
pub fn restore_console(mode: CONSOLE_MODE) {
    // SAFETY: as in `echo_off`.
    unsafe {
        SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), mode);
    }
}

/// Bridge to the built-in COM and WinRT automation APIs. Only constant
/// scripts are accepted. Values are passed as data, never as shell syntax.
pub(crate) fn powershell(script: &'static str, vars: &[(&str, &str)]) -> anyhow::Result<String> {
    use std::os::windows::process::CommandExt;
    let system_root =
        std::env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("SystemRoot is missing"))?;
    let exe = Path::new(&system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let out = std::process::Command::new(exe)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!("$ErrorActionPreference = 'Stop'\n{script}"))
        .envs(vars.iter().copied())
        .stdin(std::process::Stdio::null())
        .output()?;
    if !out.status.success() {
        anyhow::bail!(
            "Windows PowerShell failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Register our own per-user app identity and submit a native Windows toast.
pub(crate) fn toast(title: &str, message: &str) -> anyhow::Result<()> {
    powershell(
        r#"
$id = 'EO.Mini'
$key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Software\Classes\AppUserModelId\' + $id)
try { $key.SetValue('DisplayName', 'EO Mini') } finally { $key.Dispose() }
$null = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
$null = [Windows.UI.Notifications.ToastNotification, Windows.UI.Notifications, ContentType = WindowsRuntime]
$doc = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$text = $doc.GetElementsByTagName('text')
$null = $text.Item(0).AppendChild($doc.CreateTextNode($env:EOM_TOAST_TITLE))
$null = $text.Item(1).AppendChild($doc.CreateTextNode($env:EOM_TOAST_MESSAGE))
$toast = [Windows.UI.Notifications.ToastNotification]::new($doc)
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($id).Show($toast)
"#,
        &[("EOM_TOAST_TITLE", title), ("EOM_TOAST_MESSAGE", message)],
    )?;
    Ok(())
}
