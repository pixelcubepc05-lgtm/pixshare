//! The few Windows calls Rust's libraries don't wrap. All of this crate's `unsafe` lives here.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW, SW_HIDE};

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// A plain error box: the app has no console, so this is how a start-up failure is seen.
pub fn error_box(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call; no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// Runs `exe args` as administrator (Windows shows its UAC prompt) and waits for it.
/// `Some(exit code)`, or `None` when the person said No or it didn't finish in time.
pub fn run_as_admin(exe: &Path, args: &str, wait: Duration) -> Option<u32> {
    let (verb, file, params) = (wide("runas"), wide(exe), wide(args));
    // SAFETY: zero is a valid SHELLEXECUTEINFOW; every pointer set below is NUL-terminated and outlives the call.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS; // keep the process handle so we can wait for it
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = SW_HIDE;
    // SAFETY: info is fully initialised; on success hProcess is ours to wait on and close.
    unsafe {
        if ShellExecuteExW(&mut info) == 0 || info.hProcess.is_null() {
            return None; // UAC declined or cancelled
        }
        let finished = WaitForSingleObject(info.hProcess, wait.as_millis().min(u32::MAX as u128) as u32) == 0;
        let mut code = 1u32;
        let got = GetExitCodeProcess(info.hProcess, &mut code) != 0;
        CloseHandle(info.hProcess);
        (finished && got).then_some(code)
    }
}
