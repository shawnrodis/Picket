//! Windows shell bits. Everything here is a no-op off Windows so the
//! logic builds and tests anywhere.
use std::path::Path;

pub fn open_path(p: &Path) {
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide: Vec<u16> = p.to_string_lossy().encode_utf16().chain([0]).collect();
        let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
        let _ = ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(wide.as_ptr()),
                              None, None, SW_SHOWNORMAL);
    }
    #[cfg(not(windows))]
    let _ = p;
}

pub fn shortcut_target(p: &Path) -> Option<String> {
    // .url files are plain text; .lnk parsing is left to the shell
    // (target rules match .url + filename for now).
    if p.extension().map(|e| e.eq_ignore_ascii_case("url")).unwrap_or(false) {
        let text = std::fs::read_to_string(p).ok()?;
        for line in text.lines() {
            if let Some(u) = line.trim().strip_prefix("URL=") {
                return Some(u.to_string());
            }
        }
    }
    None
}

/// RGBA icon for a file, 48x48-ish. None off Windows / on failure.
pub fn file_icon_rgba(p: &Path) -> Option<(usize, usize, Vec<u8>)> {
    #[cfg(windows)]
    unsafe { imp::file_icon_rgba(p) }
    #[cfg(not(windows))]
    { let _ = p; None }
}

/// Pin a window to the desktop: bottom of z-order, no taskbar button.
pub fn pin_to_desktop(title: &str) {
    #[cfg(windows)]
    unsafe { imp::pin_to_desktop(title) }
    #[cfg(not(windows))]
    let _ = title;
}

/// Start watching for double-clicks on the desktop itself.
/// Returns a receiver that fires on each desktop double-click.
pub fn desktop_double_clicks() -> std::sync::mpsc::Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(windows)]
    std::thread::spawn(move || unsafe { imp::mouse_hook(tx) });
    #[cfg(not(windows))]
    drop(tx);
    rx
}

pub fn downloads_dir() -> std::path::PathBuf {
    dirs::download_dir().unwrap_or_else(|| std::path::PathBuf::from("."))
}

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    pub unsafe fn file_icon_rgba(p: &Path) -> Option<(usize, usize, Vec<u8>)> {
        let wide: Vec<u16> = p.to_string_lossy().encode_utf16().chain([0]).collect();
        let mut info = SHFILEINFOW::default();
        let r = SHGetFileInfoW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_NORMAL,
            Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON);
        if r == 0 || info.hIcon.is_invalid() { return None; }
        let mut ii = ICONINFO::default();
        if GetIconInfo(info.hIcon, &mut ii).is_err() {
            let _ = DestroyIcon(info.hIcon);
            return None;
        }
        let mut bmp = BITMAP::default();
        GetObjectW(ii.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32,
                   Some(&mut bmp as *mut _ as *mut _));
        let (w, h) = (bmp.bmWidth as usize, bmp.bmHeight as usize);
        if w == 0 || h == 0 || w > 256 || h > 256 {
            cleanup(info.hIcon, &ii);
            return None;
        }
        let hdc = GetDC(None);
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32, biHeight: -(h as i32), biPlanes: 1,
                biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; w * h * 4];
        let lines = GetDIBits(hdc, ii.hbmColor, 0, h as u32,
            Some(px.as_mut_ptr() as *mut _), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, hdc);
        cleanup(info.hIcon, &ii);
        if lines == 0 { return None; }
        // BGRA -> RGBA; some icons come back with zero alpha.
        let mut any_alpha = false;
        for c in px.chunks_exact_mut(4) {
            c.swap(0, 2);
            if c[3] != 0 { any_alpha = true; }
        }
        if !any_alpha {
            for c in px.chunks_exact_mut(4) { c[3] = 255; }
        }
        Some((w, h, px))
    }
    unsafe fn cleanup(icon: HICON, ii: &ICONINFO) {
        if !ii.hbmColor.is_invalid() { let _ = DeleteObject(ii.hbmColor.into()); }
        if !ii.hbmMask.is_invalid() { let _ = DeleteObject(ii.hbmMask.into()); }
        let _ = DestroyIcon(icon);
    }

    pub unsafe fn pin_to_desktop(title: &str) {
        let wide: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let hwnd = match FindWindowW(None, PCWSTR(wide.as_ptr())) {
            Ok(h) if !h.is_invalid() => h,
            _ => return,
        };
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE,
            (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize));
        let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }

    static mut TX: Option<std::sync::mpsc::Sender<()>> = None;
    static mut LAST_CLICK: (u32, i32, i32) = (0, 0, 0);

    pub unsafe fn mouse_hook(tx: std::sync::mpsc::Sender<()>) {
        TX = Some(tx);
        let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0);
        if hook.is_err() { return; }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 && wparam.0 as u32 == WM_LBUTTONDOWN {
            let m = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            // What is under the cursor? Desktop = Progman / WorkerW /
            // SHELLDLL_DefView / SysListView32 under those.
            let hwnd = WindowFromPoint(m.pt);
            if is_desktop(hwnd) {
                let now = m.time;
                let (lt, lx, ly) = LAST_CLICK;
                if now.wrapping_sub(lt) < GetDoubleClickTime()
                    && (m.pt.x - lx).abs() < 8 && (m.pt.y - ly).abs() < 8 {
                    LAST_CLICK = (0, 0, 0);
                    if let Some(tx) = &TX { let _ = tx.send(()); }
                } else {
                    LAST_CLICK = (now, m.pt.x, m.pt.y);
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    unsafe fn is_desktop(mut hwnd: HWND) -> bool {
        for _ in 0..4 {
            if hwnd.is_invalid() { return false; }
            let mut buf = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut buf);
            let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
            if class == "Progman" || class == "WorkerW" || class == "SHELLDLL_DefView" {
                return true;
            }
            match GetParent(hwnd) {
                Ok(p) => hwnd = p,
                Err(_) => return false,
            }
        }
        false
    }
}

pub fn key_down(vk: i32) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VIRTUAL_KEY};
        GetAsyncKeyState(VIRTUAL_KEY(vk as u16)) as u16 & 0x8000 != 0
    }
    #[cfg(not(windows))]
    { let _ = vk; false }
}
pub const VK_SPACE: i32 = 0x20;
pub const VK_LWIN: i32 = 0x5B;
pub const VK_RWIN: i32 = 0x5C;
pub const VK_CONTROL: i32 = 0x11;
