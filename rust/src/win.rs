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

/// The see-through, click-through layer over the main monitor that shows viewers' marks. Windows keeps it out of
/// screen capture, so the shared video never shows the marks twice. Lives on a thread of its own.
pub mod overlay {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_TOPMOST, MSG, PostMessageW,
        RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowDisplayAffinity,
        SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WM_APP,
        WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    use crate::marks::Layer;

    static WINDOW: AtomicIsize = AtomicIsize::new(0);
    /// `Some(layer)`: show it; `Some(None)`: hide. Taken by the layer's own thread.
    static PENDING: Mutex<Option<Option<Layer>>> = Mutex::new(None);
    /// whether Windows keeps the layer out of capture (Windows 10 2004 and later)
    static EXCLUDED: OnceLock<bool> = OnceLock::new();

    /// Show these marks (or hide the layer). Returns whether the layer stays out of the shared video;
    /// when it doesn't (old Windows), the viewer keeps its own drawing visible instead.
    pub fn show(layer: Option<Layer>) -> bool {
        let excluded = *EXCLUDED.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("pixshare-marks".into())
                .spawn(move || run(tx))
                .ok();
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(false)
        });
        *PENDING.lock().unwrap() = Some(layer);
        let hwnd = WINDOW.load(Ordering::Acquire);
        if hwnd != 0 {
            // window calls belong on the window's own thread
            // SAFETY: posting a message to our own window handle; harmless if it has gone.
            unsafe { PostMessageW(hwnd as HWND, WM_APP, 0, 0) };
        }
        excluded
    }

    fn run(ready: std::sync::mpsc::Sender<bool>) {
        let class = super::wide("PixShareMarks");
        let title = super::wide("PixShare marks");
        // SAFETY: plain Win32 window creation and message loop on this thread; every pointer outlives its call.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(proc_);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                let _ = ready.send(false);
                return;
            }
            let excluded = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) != 0;
            WINDOW.store(hwnd as isize, Ordering::Release);
            let _ = ready.send(excluded);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_APP {
            if let Some(layer) = PENDING.lock().unwrap().take() {
                // SAFETY: on the window's own thread, with its own handle.
                unsafe { apply(hwnd, layer) };
            }
            return 0;
        }
        // SAFETY: the default handling for every other message.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// SAFETY: call on the layer window's thread with its handle.
    unsafe fn apply(hwnd: HWND, layer: Option<Layer>) {
        let Some(l) = layer else {
            // SAFETY: our window.
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            return;
        };
        let (w, h) = (l.width as i32, l.height as i32);
        // SAFETY: a top-down 32-bit DIB of exactly the layer's size; the copy writes w*h*4 bytes into it; every
        // GDI object made here is released before returning.
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let mem = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(mem, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if !bitmap.is_null() && !bits.is_null() {
                std::ptr::copy_nonoverlapping(l.bgra.as_ptr(), bits as *mut u8, l.bgra.len());
                let old = SelectObject(mem, bitmap);
                let blend = BLENDFUNCTION {
                    BlendOp: 0,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let (origin, size) = (POINT { x: 0, y: 0 }, SIZE { cx: w, cy: h });
                UpdateLayeredWindow(hwnd, screen, &origin, &size, mem, &origin, 0, &blend, ULW_ALPHA);
                SelectObject(mem, old);
                DeleteObject(bitmap);
            }
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// Real input on this PC: the only place a controller's mouse and keys take effect.
pub fn send_input(inputs: &[crate::control::Input]) {
    use crate::control::Input;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
        KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    };
    let mouse = |dx, dy, data: i32, flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let list: Vec<INPUT> = inputs
        .iter()
        .map(|i| match *i {
            // without VIRTUALDESK, 0..65535 spans the main monitor: the one PixShare shares
            Input::Move(x, y) => mouse(x, y, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE),
            Input::Button(flags) => mouse(0, 0, 0, flags),
            Input::Wheel(d) => mouse(0, 0, d, MOUSEEVENTF_WHEEL),
            Input::Key(scan, up) => INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0,
                        wScan: scan & 0xFF,
                        dwFlags: KEYEVENTF_SCANCODE
                            | if scan > 0xFF { KEYEVENTF_EXTENDEDKEY } else { 0 }
                            | if up { KEYEVENTF_KEYUP } else { 0 },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        })
        .collect();
    if !list.is_empty() {
        // SAFETY: a slice of fully built INPUTs and its exact length and element size.
        unsafe { SendInput(list.len() as u32, list.as_ptr(), size_of::<INPUT>() as i32) };
    }
}

/// Ctrl+Alt+Shift+H, even when PixShare is out of sight (not Ctrl+Shift+H: Figma, Photoshop and VS Code use it).
/// Calls `press` on each press. Returns false when another app already owns the shortcut.
pub fn listen_hotkey(press: impl Fn() + Send + 'static) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};
    let (tx, rx) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new()
        .name("pixshare-hotkey".into())
        .spawn(move || {
            // SAFETY: a thread-owned hotkey and this thread's own message loop.
            unsafe {
                let ok = RegisterHotKey(
                    std::ptr::null_mut(),
                    1,
                    MOD_ALT | MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                    'H' as u32,
                ) != 0;
                let _ = tx.send(ok);
                if !ok {
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_HOTKEY {
                        press();
                    }
                }
            }
        });
    started.is_ok() && rx.recv().unwrap_or(false)
}

/// A short sound, since the window may be out of sight.
pub fn beep(on: bool) {
    // SAFETY: no pointers.
    unsafe { windows_sys::Win32::System::Diagnostics::Debug::MessageBeep(if on { 0x40 } else { 0 }) };
}

/// The red "<name> is controlling your PC" strip at the top of the screen. Click-through and kept out of the
/// shared video like the marks layer. Lives on a thread of its own.
pub mod banner {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreateSolidBrush, DT_CALCRECT, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject,
        DrawTextW, EndPaint, FillRect, GetDC, InvalidateRect, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkMode,
        SetTextColor, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetSystemMetrics, HWND_TOPMOST, LWA_ALPHA, MSG,
        PostMessageW, RegisterClassExW, SM_CXSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
        SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage,
        WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_PAINT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    static WINDOW: AtomicIsize = AtomicIsize::new(0);
    static TEXT: Mutex<Vec<u16>> = Mutex::new(Vec::new());
    static STARTED: std::sync::Once = std::sync::Once::new();

    /// Show this text in the strip, or hide it (`None`).
    pub fn show(text: Option<&str>) {
        *TEXT.lock().unwrap() = text.map(|t| t.encode_utf16().collect()).unwrap_or_default();
        STARTED.call_once(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("pixshare-banner".into())
                .spawn(move || run(tx))
                .ok();
            let _ = rx.recv_timeout(std::time::Duration::from_secs(5));
        });
        let hwnd = WINDOW.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: posting to our own window handle; harmless if it has gone.
            unsafe { PostMessageW(hwnd as HWND, WM_APP, 0, 0) };
        }
    }

    fn font_px() -> i32 {
        // SAFETY: no pointers.
        (unsafe { GetSystemMetrics(SM_CXSCREEN) } / 110).max(14)
    }

    fn run(ready: std::sync::mpsc::Sender<()>) {
        let class = super::wide("PixShareBanner");
        // SAFETY: plain Win32 window creation and message loop on this thread; every pointer outlives its call.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(proc_);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if !hwnd.is_null() {
                SetLayeredWindowAttributes(hwnd, 0, 235, LWA_ALPHA);
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                WINDOW.store(hwnd as isize, Ordering::Release);
            }
            let _ = ready.send(());
            if hwnd.is_null() {
                return;
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    /// SAFETY: call on the strip's thread with a DC of it.
    unsafe fn with_font<T>(dc: windows_sys::Win32::Graphics::Gdi::HDC, f: impl FnOnce() -> T) -> T {
        let face = super::wide("Segoe UI");
        // SAFETY: a font made, selected, and released here.
        unsafe {
            let font = CreateFontW(-font_px(), 0, 0, 0, 700, 0, 0, 0, 0, 0, 0, 5, 0, face.as_ptr());
            let old = SelectObject(dc, font);
            let out = f();
            SelectObject(dc, old);
            DeleteObject(font);
            out
        }
    }

    unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: every call below is on the strip's own thread with its own handle and DCs.
        unsafe {
            match msg {
                WM_APP => {
                    let text = TEXT.lock().unwrap().clone();
                    if text.is_empty() {
                        ShowWindow(hwnd, SW_HIDE);
                        return 0;
                    }
                    let dc = GetDC(hwnd);
                    let mut r = RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    with_font(dc, || {
                        DrawTextW(
                            dc,
                            text.as_ptr(),
                            text.len() as i32,
                            &mut r,
                            DT_CALCRECT | DT_SINGLELINE,
                        )
                    });
                    ReleaseDC(hwnd, dc);
                    let pad = font_px();
                    let (w, h) = (r.right + 2 * pad, r.bottom + pad);
                    let x = (GetSystemMetrics(SM_CXSCREEN) - w) / 2;
                    SetWindowPos(hwnd, HWND_TOPMOST, x, 6, w, h, SWP_NOACTIVATE);
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    InvalidateRect(hwnd, std::ptr::null(), 1);
                    0
                }
                WM_PAINT => {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let dc = BeginPaint(hwnd, &mut ps);
                    let mut r = RECT {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut r);
                    let red = CreateSolidBrush(0x0026_26DC); // RGB(220, 38, 38) as 0x00BBGGRR
                    FillRect(dc, &r, red);
                    DeleteObject(red);
                    let text = TEXT.lock().unwrap().clone();
                    SetBkMode(dc, TRANSPARENT as i32);
                    SetTextColor(dc, 0x00FF_FFFF);
                    with_font(dc, || {
                        DrawTextW(
                            dc,
                            text.as_ptr(),
                            text.len() as i32,
                            &mut r,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                        )
                    });
                    EndPaint(hwnd, &ps);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_marks_layer_stays_out_of_the_video() {
        // an invisible layer (nothing drawn), so the test never shows anything on the screen
        let clear = crate::marks::Layer {
            width: 4,
            height: 4,
            bgra: vec![0; 64],
        };
        assert!(
            super::overlay::show(Some(clear)),
            "Windows keeps the layer out of screen capture"
        );
        super::overlay::show(None);
    }
}
