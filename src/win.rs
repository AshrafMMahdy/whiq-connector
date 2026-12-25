//! The few Win32 calls the connector needs (Windows only): one connector per signed-in user, a message box when the window cannot
//! open (a window app has no console to print to), and the window brought forward without taking the focus from the person's app.

use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, SetWindowPos, ShowWindow, HWND_NOTOPMOST, HWND_TOPMOST, MB_ICONERROR, MB_OK,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Whether another connector already runs for this signed-in user (a named mutex in the user's session, held until this process ends).
pub fn already_running() -> bool {
    let name = wide("Local\\WhiteHatIQConnector");
    // SAFETY: a null security descriptor and a NUL-terminated name; the handle is kept for the life of the process on purpose.
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    !h.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS
}

/// A message the person sees (the app has no console).
pub fn message(title: &str, text: &str) {
    let (t, m) = (wide(title), wide(text));
    // SAFETY: NUL-terminated wide strings, no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            m.as_ptr(),
            t.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// While an agent works: shown (restored if minimised) and kept above other windows, WITHOUT being activated — the person's app keeps
/// the keyboard. When the work ends it goes back to an ordinary window.
pub fn bring_forward(hwnd: HWND, on: bool) {
    // SAFETY: the window handle eframe gave for its own live window.
    unsafe {
        if on {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        SetWindowPos(
            hwnd,
            if on { HWND_TOPMOST } else { HWND_NOTOPMOST },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}
