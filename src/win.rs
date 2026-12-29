//! Windows shell bits. Everything here is a no-op off Windows so the
//! logic builds and tests anywhere.
use std::path::Path;

/// Is this process running elevated (admin token)? None when
/// the probe itself fails — the startup line says "unknown"
/// rather than guessing.
pub fn is_elevated() -> Option<bool> {
    #[cfg(windows)]
    unsafe {
        #[link(name = "shell32")]
        extern "system" { fn IsUserAnAdmin() -> i32; }
        return Some(IsUserAnAdmin() != 0);
    }
    #[allow(unreachable_code)]
    None
}

pub fn open_path(p: &Path, trigger: &str) {
    crate::spawnlog::log_spawn(None, &p.to_string_lossy(), &[],
        "ShellExecuteW verb=open SW_SHOWNORMAL", trigger, false);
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

/// Explorer argument that opens the containing folder with the
/// item selected ("Open file location").
pub fn select_arg(p: &Path) -> String {
    format!("/select,\"{}\"", p.to_string_lossy())
}

/// Open Explorer at the item's location, item selected. For a
/// shortcut, its target's location (what Explorer's own "Open
/// file location" does); shell-folder shortcuts and plain
/// files/folders select themselves.
pub fn open_file_location(p: &Path, trigger: &str) {
    crate::spawnlog::log_spawn(None, "explorer.exe",
        &["/select,<path>"], "ShellExecuteW verb=open SW_SHOWNORMAL",
        trigger, false);
    let is_lnk = p.extension()
        .map(|e| e.eq_ignore_ascii_case("lnk")).unwrap_or(false);
    let target = if is_lnk {
        lnk_info(p).map(|i| i.target)
            .filter(|t| !t.is_empty()
                && !is_shell_folder_target(t, ""))
            .map(std::path::PathBuf::from)
            .filter(|t| t.exists())
    } else { None };
    let show = target.as_deref().unwrap_or(p);
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |s: &str| -> Vec<u16> {
            s.encode_utf16().chain([0]).collect()
        };
        let verb = wide("open");
        let exe = wide("explorer.exe");
        let arg = wide(&select_arg(show));
        let _ = ShellExecuteW(None, PCWSTR(verb.as_ptr()),
            PCWSTR(exe.as_ptr()), PCWSTR(arg.as_ptr()), None,
            SW_SHOWNORMAL);
    }
    #[cfg(not(windows))]
    let _ = show;
}

/// Windows Properties dialog for the item.
pub fn properties_path(p: &Path, trigger: &str) {
    crate::spawnlog::log_spawn(None, &p.to_string_lossy(), &[],
        "ShellExecuteW verb=properties SW_SHOWNORMAL", trigger, false);
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |s: &str| -> Vec<u16> {
            s.encode_utf16().chain([0]).collect()
        };
        let verb = wide("properties");
        let file = wide(&p.to_string_lossy());
        let _ = ShellExecuteW(None, PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()), None, None, SW_SHOWNORMAL);
    }
    #[cfg(not(windows))]
    let _ = p;
}

/// Move the item to the Recycle Bin (undoable, like Explorer
/// Delete). Caller confirms first; no shell prompt.
pub fn recycle_path(p: &Path) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::{
            SHFileOperationW, FO_DELETE, FOF_ALLOWUNDO,
            FOF_NOCONFIRMATION, SHFILEOPSTRUCTW,
        };
        // pFrom is a double-null-terminated list.
        let from: Vec<u16> = p.to_string_lossy().encode_utf16()
            .chain([0, 0]).collect();
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(from.as_ptr()),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION).0 as u16,
            ..Default::default()
        };
        SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool()
    }
    #[cfg(not(windows))]
    { let _ = p; false }
}

/// Per-monitor DPI awareness, matching the Flutter runner's
/// manifest. Without this the host is DPI-unaware: Windows
/// virtualizes its work areas/screen size at display scaling
/// above 100% (Parsec/N100 sessions, the 175% portrait monitor)
/// while picket windows report physical pixels, so overlap
/// resolution seated snapped pickets in scaled coordinates --
/// right-corner snaps landed behind the left picket.
pub fn init_dpi() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let _ = SetProcessDpiAwarenessContext(
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Taskbar jump list (right-click the taskbar button): Settings,
/// Show/hide pickets, Quit. Tasks relaunch the host with a flag;
/// the single-instance path forwards it to the running host.
pub fn register_jump_list() {
    #[cfg(windows)]
    unsafe { imp::register_jump_list() }
}

pub fn open_recycle_bin(trigger: &str) {
    crate::spawnlog::log_spawn(None, "explorer.exe",
        &["shell:RecycleBinFolder"],
        "ShellExecuteW verb=open SW_SHOWNORMAL", trigger, false);
    // ShellExecute on "shell:RecycleBinFolder" silently does
    // nothing; Explorer is what resolves shell: locations.
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |s: &str| -> Vec<u16> {
            s.encode_utf16().chain([0]).collect()
        };
        let verb = wide("open");
        let exe = wide("explorer.exe");
        let arg = wide("shell:RecycleBinFolder");
        let _ = ShellExecuteW(None, PCWSTR(verb.as_ptr()),
            PCWSTR(exe.as_ptr()), PCWSTR(arg.as_ptr()), None,
            SW_SHOWNORMAL);
    }
}

/// (item count, total bytes) across all drives, via
/// SHQueryRecycleBinW. Cheap shell query; the host caches it
/// for a few seconds so idle cost stays negligible.
pub fn recycle_bin_info() -> Option<(u64, u64)> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
        let mut info = SHQUERYRBINFO {
            cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
            ..Default::default()
        };
        SHQueryRecycleBinW(windows::core::PCWSTR::null(), &mut info).ok()?;
        Some((info.i64NumItems.max(0) as u64,
              info.i64Size.max(0) as u64))
    }
    #[cfg(not(windows))]
    None
}

pub fn empty_recycle_bin() {
    #[cfg(windows)]
    unsafe {
        // No flags: Explorer's own confirmation prompt, like
        // right-clicking the real Recycle Bin.
        let _ = windows::Win32::UI::Shell::SHEmptyRecycleBinW(
            None, windows::core::PCWSTR::null(), 0);
    }
}

/// True when a shortcut's target/arguments name a shell-namespace
/// folder (This PC, Control Panel, ...) rather than a file: a
/// `::{CLSID}` parsing name, a `shell:` location, or Explorer
/// invoked on one of those.
pub fn is_shell_folder_target(target: &str, args: &str) -> bool {
    let t = target.trim().to_lowercase();
    let a = args.trim().to_lowercase();
    if t.starts_with("::{") || t.starts_with("shell:") { return true; }
    let explorer = t.ends_with("explorer.exe") || t == "explorer";
    explorer && (a.contains("::{") || a.contains("shell:")
        || a.starts_with("/root") || a.contains(" /root"))
}

struct LnkInfo {
    target: String,
    args: String,
    pidl_is_folder: bool,
    /// Explicit IconLocation (file, index); empty file = none.
    icon_file: String,
    icon_index: i32,
}

fn lnk_info(p: &Path) -> Option<LnkInfo> {
    // Rule routing asks about every desktop .lnk on every state
    // build; cache by path + mtime + size so COM loads happen
    // once per version of the shortcut.
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Cached = Option<(String, String, bool, String, i32)>;
    static CACHE: OnceLock<Mutex<HashMap<std::path::PathBuf,
        (Option<(std::time::SystemTime, u64)>, Cached)>>> =
        OnceLock::new();
    let stamp = std::fs::metadata(p)
        .and_then(|m| m.modified().map(|t| (t, m.len()))).ok();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let unpack = |v: Cached| v.map(|(target, args, f, icon_file, icon_index)|
        LnkInfo { target, args, pidl_is_folder: f, icon_file, icon_index });
    if let Ok(map) = cache.lock() {
        if let Some((t, v)) = map.get(p) {
            if *t == stamp {
                return unpack(v.clone());
            }
        }
    }
    #[cfg(windows)]
    let fresh = unsafe { imp::lnk_info(p) }
        .map(|i| (i.target, i.args, i.pidl_is_folder,
                  i.icon_file, i.icon_index));
    #[cfg(not(windows))]
    let fresh: Cached = None;
    if let Ok(mut map) = cache.lock() {
        map.insert(p.to_path_buf(), (stamp, fresh.clone()));
    }
    unpack(fresh)
}

pub fn shortcut_target(p: &Path) -> Option<String> {
    if p.extension().map(|e| e.eq_ignore_ascii_case("url")).unwrap_or(false) {
        let text = std::fs::read_to_string(p).ok()?;
        for line in text.lines() {
            if let Some(u) = line.trim().strip_prefix("URL=") {
                return Some(u.to_string());
            }
        }
        return None;
    }
    if p.extension().map(|e| e.eq_ignore_ascii_case("lnk")).unwrap_or(false) {
        let info = lnk_info(p)?;
        return Some(if info.args.is_empty() { info.target }
                    else { format!("{} {}", info.target, info.args) });
    }
    None
}

/// Does this .lnk point at a folder? Covers a plain folder target
/// (Startup), a shell-namespace target with no filesystem path
/// (This PC — GetPath comes back empty, the PIDL carries
/// SFGAO_FOLDER), and Explorer-on-a-CLSID shortcuts. The Folders
/// rule used to test only `p.is_dir()`, so every folder shortcut
/// fell through to ProgramShortcuts and landed in Programs.
pub fn shortcut_is_folder(p: &Path) -> bool {
    if !p.extension().map(|e| e.eq_ignore_ascii_case("lnk")).unwrap_or(false) {
        return false;
    }
    let Some(info) = lnk_info(p) else { return false };
    info.pidl_is_folder
        || is_shell_folder_target(&info.target, &info.args)
        || Path::new(&info.target).is_dir()
}

/// RGBA icon for a file, 48x48-ish. None off Windows / on failure.
pub fn file_icon_rgba(p: &Path) -> Option<(usize, usize, Vec<u8>)> {
    #[cfg(windows)]
    unsafe { imp::file_icon_rgba(p) }
    #[cfg(not(windows))]
    { let _ = p; None }
}

/// IconFile=/IconIndex= out of a .url file's text.
pub fn parse_url_icon(text: &str) -> Option<(String, i32)> {
    let (mut file, mut index) = (String::new(), 0i32);
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("IconFile=") {
            file = v.trim().into();
        }
        if let Some(v) = line.strip_prefix("IconIndex=") {
            index = v.trim().parse().unwrap_or(0);
        }
    }
    if file.is_empty() { None } else { Some((file, index)) }
}

/// Files an item's icon artwork actually comes from, as
/// (file, icon index) — the icon cache stamps these (mtime +
/// size) so a replaced target or icon file re-extracts while
/// an untouched shortcut keeps serving its cached icon.
/// Plain files/folders return empty: their own stamp is the
/// whole story. Shortcut resolution is cached by shortcut
/// stamp (see lnk_info), so this is a stat, not a COM load,
/// on repeat calls.
pub fn icon_sources(p: &Path) -> Vec<(std::path::PathBuf, i32)> {
    let mut out: Vec<(std::path::PathBuf, i32)> = Vec::new();
    let push = |file: &str, index: i32, out: &mut Vec<_>| {
        let file = file.trim();
        if file.is_empty()
            || file.starts_with("::{") || file.starts_with("shell:") {
            return;
        }
        let entry = (std::path::PathBuf::from(file), index);
        if !out.contains(&entry) { out.push(entry); }
    };
    if p.to_string_lossy().starts_with("shell:RecycleBinFolder") {
        #[cfg(windows)]
        {
            let full = p.to_string_lossy().contains("#full");
            for (file, index) in unsafe { imp::recycle_icon_sources(full) } {
                push(&file.to_string_lossy(), index, &mut out);
            }
        }
        return out;
    }
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "lnk" => {
            if let Some(info) = lnk_info(p) {
                // Extraction tries the explicit icon location
                // first, then the target; stamp both so either
                // changing re-extracts.
                push(&info.icon_file, info.icon_index, &mut out);
                push(&info.target, 0, &mut out);
            }
        }
        "url" => {
            if let Some((file, index)) = std::fs::read_to_string(p).ok()
                .and_then(|t| parse_url_icon(&t)) {
                #[cfg(windows)]
                let file = unsafe { imp::expand_env(&file) };
                push(&file, index, &mut out);
            }
        }
        _ => {}
    }
    out
}

pub enum DesktopEvent {
    DoubleClick,
    /// Single left-click on empty desktop space.
    Click,
    /// Right-click on empty desktop space (physical px).
    ContextMenu(f32, f32),
    /// Left+right mouse drag on the desktop: draw a fence.
    CreateRect(f32, f32, f32, f32),
}

/// Watch the desktop: double-clicks, and left+right drag to draw
/// a new fence rectangle (Fences' create gesture).
pub fn desktop_events() -> std::sync::mpsc::Receiver<DesktopEvent> {
    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(windows)]
    std::thread::spawn(move || unsafe { imp::mouse_hook(tx) });
    #[cfg(not(windows))]
    drop(tx);
    rx
}

/// Show/hide Explorer's desktop icon layer (SysListView32 under
/// SHELLDLL_DefView). Icons then live in fences only, like Fences.
/// Restored on exit.
pub fn set_desktop_icons_visible(visible: bool) {
    #[cfg(windows)]
    unsafe { imp::set_desktop_icons_visible(visible) }
    #[cfg(not(windows))]
    let _ = visible;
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

    pub fn ensure_com() {
        // Shell-link icon resolution (IShellLink / IExtractIcon behind
        // SHGetFileInfo) needs COM on this thread. Without it many
        // .lnk files come back as the generic white document icon
        // while plain .exe icons still work.
        thread_local! { static INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
        INIT.with(|done| {
            if !done.get() {
                done.set(true);
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(
                        None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
                }
            }
        });
    }

    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

    pub unsafe fn expand_env(s: &str) -> String {
        use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
        let src = wide(s);
        let mut buf = vec![0u16; 1024];
        let n = ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf));
        if n == 0 || n as usize > buf.len() { return s.to_string(); }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// Icon stored at (file, index) — a .lnk IconLocation or a .url
    /// IconFile. ExtractIconEx handles .exe/.dll/.ico uniformly.
    unsafe fn icon_from_location(file: &str, index: i32) -> Option<(usize, usize, Vec<u8>)> {
        if file.is_empty() { return None; }
        let path = expand_env(file);
        let w = wide(&path);
        let mut large = HICON::default();
        let n = ExtractIconExW(PCWSTR(w.as_ptr()), index,
            Some(&mut large), None, 1);
        if n == 0 || large.is_invalid() { return None; }
        hicon_rgba(large)
    }

    /// Resolve a .lnk through IShellLink: explicit IconLocation first,
    /// then the target's own icon.
    unsafe fn lnk_icon(p: &Path) -> Option<(usize, usize, Vec<u8>)> {
        use windows::core::Interface;
        use windows::Win32::System::Com::{CoCreateInstance, IPersistFile,
            CLSCTX_INPROC_SERVER, STGM};
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None,
            CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let w = wide(&p.to_string_lossy());
        persist.Load(PCWSTR(w.as_ptr()), STGM(0)).ok()?; // STGM_READ
        let mut buf = vec![0u16; 1024];
        let mut index: i32 = 0;
        if link.GetIconLocation(&mut buf, &mut index).is_ok() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
            if end > 0 {
                let loc = String::from_utf16_lossy(&buf[..end]);
                if let Some(icon) = icon_from_location(&loc, index) {
                    return Some(icon);
                }
            }
        }
        let mut buf = vec![0u16; 1024];
        if link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).is_ok() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
            if end > 0 {
                let target = expand_env(&String::from_utf16_lossy(&buf[..end]));
                if let Some(icon) = shell_icon(Path::new(&target)) {
                    return Some(icon);
                }
            }
        }
        None
    }

    /// Resolve a .lnk through IShellLink: target path (empty for
    /// shell-namespace targets like This PC), arguments, and
    /// whether the target PIDL is a folder (SFGAO_FOLDER).
    pub unsafe fn lnk_info(p: &Path) -> Option<super::LnkInfo> {
        use windows::core::Interface;
        use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree,
            IPersistFile, CLSCTX_INPROC_SERVER, STGM};
        ensure_com();
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None,
            CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let w = wide(&p.to_string_lossy());
        persist.Load(PCWSTR(w.as_ptr()), STGM(0)).ok()?;
        let read = |get: &dyn Fn(&mut [u16]) -> windows::core::Result<()>|
            -> String {
            let mut buf = vec![0u16; 1024];
            if get(&mut buf).is_err() { return String::new(); }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
            expand_env(&String::from_utf16_lossy(&buf[..end]))
        };
        let target = read(&|buf| link.GetPath(buf,
            std::ptr::null_mut(), SLGP_RAWPATH.0 as u32));
        let args = read(&|buf| link.GetArguments(buf));
        let mut icon_index: i32 = 0;
        let icon_file = {
            let mut buf = vec![0u16; 1024];
            if link.GetIconLocation(&mut buf, &mut icon_index).is_err() {
                String::new()
            } else {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
                expand_env(&String::from_utf16_lossy(&buf[..end]))
            }
        };
        let mut pidl_is_folder = false;
        if let Ok(pidl) = link.GetIDList() {
            if !pidl.is_null() {
                let mut info = SHFILEINFOW::default();
                // SFGAO_FOLDER; ask only for that attribute.
                info.dwAttributes = 0x2000_0000;
                let r = SHGetFileInfoW(PCWSTR(pidl as *const u16),
                    windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                    Some(&mut info),
                    std::mem::size_of::<SHFILEINFOW>() as u32,
                    SHGFI_PIDL | SHGFI_ATTRIBUTES);
                pidl_is_folder = r != 0 && info.dwAttributes & 0x2000_0000 != 0;
                CoTaskMemFree(Some(pidl as *const _));
            }
        }
        Some(super::LnkInfo { target, args, pidl_is_folder,
                              icon_file, icon_index })
    }

    /// .url files carry IconFile=/IconIndex= as plain text.
    unsafe fn url_icon(p: &Path) -> Option<(usize, usize, Vec<u8>)> {
        let text = std::fs::read_to_string(p).ok()?;
        let (file, index) = super::parse_url_icon(&text)?;
        icon_from_location(&file, index)
    }

    /// Files recycle_bin_icon may draw from, for cache
    /// stamping: the registered DefaultIcon locations (either
    /// root — extraction tries per-user first) plus the
    /// imageres fallback. Re-read per check so switching the
    /// bin icon in settings invalidates like a file change.
    pub unsafe fn recycle_icon_sources(
        full: bool,
    ) -> Vec<(std::path::PathBuf, i32)> {
        let value = if full { "full" } else { "empty" };
        let mut out = Vec::new();
        for (root, sub) in [
            (windows::Win32::System::Registry::HKEY_CURRENT_USER,
             r"Software\Microsoft\Windows\CurrentVersion\Explorer\CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\DefaultIcon"),
            (windows::Win32::System::Registry::HKEY_CLASSES_ROOT,
             r"CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\DefaultIcon"),
        ] {
            if let Some(loc) = reg_string(root, sub, value) {
                let (file, index) = super::parse_icon_location(&loc);
                out.push((std::path::PathBuf::from(expand_env(&file)),
                          index));
            }
        }
        out.push((std::path::PathBuf::from(
            expand_env(r"%SystemRoot%\System32\imageres.dll")),
            if full { -54 } else { -55 }));
        out
    }

    /// The Recycle Bin's native full/empty artwork. Explorer
    /// reads the per-user DefaultIcon "full"/"empty" values
    /// (Desktop icon settings writes them), falling back to the
    /// CLSID registration; mirror that so a customized bin icon
    /// shows here too. Then the shell stock icon
    /// (SIID_RECYCLERFULL / SIID_RECYCLER), then the imageres
    /// resources those defaults point at (-54 full, -55 empty).
    unsafe fn recycle_bin_icon(full: bool) -> Option<(usize, usize, Vec<u8>)> {
        let value = if full { "full" } else { "empty" };
        for (root, sub) in [
            (windows::Win32::System::Registry::HKEY_CURRENT_USER,
             r"Software\Microsoft\Windows\CurrentVersion\Explorer\CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\DefaultIcon"),
            (windows::Win32::System::Registry::HKEY_CLASSES_ROOT,
             r"CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\DefaultIcon"),
        ] {
            if let Some(loc) = reg_string(root, sub, value) {
                let (file, index) = super::parse_icon_location(&loc);
                if let Some(icon) = icon_from_location(&file, index) {
                    return Some(icon);
                }
            }
        }
        let mut info = SHSTOCKICONINFO {
            cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        let id = if full { SIID_RECYCLERFULL } else { SIID_RECYCLER };
        if SHGetStockIconInfo(id, SHGSI_ICON | SHGSI_LARGEICON,
                              &mut info).is_ok()
            && !info.hIcon.is_invalid() {
            if let Some(icon) = hicon_rgba(info.hIcon) {
                return Some(icon);
            }
        }
        icon_from_location(r"C:\Windows\System32\imageres.dll",
                           if full { -54 } else { -55 })
    }

    unsafe fn reg_string(
        root: windows::Win32::System::Registry::HKEY,
        sub: &str, value: &str,
    ) -> Option<String> {
        use windows::Win32::System::Registry::{
            RegGetValueW, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
        };
        let sub_w = wide(sub);
        let val_w = wide(value);
        let mut buf = vec![0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let rc = RegGetValueW(root, PCWSTR(sub_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None,
            Some(buf.as_mut_ptr() as *mut _), Some(&mut bytes));
        if rc.is_err() { return None; }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]);
        let s = s.trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    unsafe fn shell_icon(p: &Path) -> Option<(usize, usize, Vec<u8>)> {
        let w = wide(&p.to_string_lossy());
        let mut info = SHFILEINFOW::default();
        let r = SHGetFileInfoW(PCWSTR(w.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
            Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON);
        if r == 0 || info.hIcon.is_invalid() { return None; }
        hicon_rgba(info.hIcon)
    }

    pub unsafe fn file_icon_rgba(p: &Path) -> Option<(usize, usize, Vec<u8>)> {
        ensure_com();
        let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if p.to_string_lossy().starts_with("shell:RecycleBinFolder") {
            // The #full/#empty suffix is our own cache key, not a
            // shell path: SHGetFileInfoW on it cannot return the
            // matching variant (it failed and fell back to the
            // empty-bin icon either way, so a full bin never
            // showed the paper inside). Resolve the variant the
            // way Explorer does instead.
            let full = p.to_string_lossy().contains("#full");
            return recycle_bin_icon(full);
        }
        match ext.as_str() {
            "lnk" => lnk_icon(p).or_else(|| shell_icon(p)),
            "url" => url_icon(p).or_else(|| shell_icon(p)),
            _ => shell_icon(p),
        }
    }

    unsafe fn hicon_rgba(icon: HICON) -> Option<(usize, usize, Vec<u8>)> {
        let mut ii = ICONINFO::default();
        if GetIconInfo(icon, &mut ii).is_err() {
            let _ = DestroyIcon(icon);
            return None;
        }
        let mut bmp = BITMAP::default();
        GetObjectW(ii.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32,
                   Some(&mut bmp as *mut _ as *mut _));
        let (w, h) = (bmp.bmWidth as usize, bmp.bmHeight as usize);
        if w == 0 || h == 0 || w > 256 || h > 256 {
            cleanup(icon, &ii);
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
        cleanup(icon, &ii);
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

    pub unsafe fn register_jump_list() {
        use windows::core::{Interface, PCWSTR};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
        use windows::Win32::UI::Shell::{
            DestinationList, EnumerableObjectCollection, ICustomDestinationList,
            IShellLinkW, SetCurrentProcessExplicitAppUserModelID, ShellLink,
        };
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let app_id: Vec<u16> = "ShawnRodis.Picket".encode_utf16().chain([0]).collect();
        let _ = SetCurrentProcessExplicitAppUserModelID(PCWSTR(app_id.as_ptr()));
        let Ok(list) = CoCreateInstance::<_, ICustomDestinationList>(
            &DestinationList, None, CLSCTX_INPROC_SERVER) else { return };
        if list.SetAppID(PCWSTR(app_id.as_ptr())).is_err() { return; }
        let mut slots: u32 = 0;
        let Ok(_removed) = list.BeginList::<IObjectArray>(&mut slots) else {
            return;
        };
        let Ok(tasks) = CoCreateInstance::<_, IObjectCollection>(
            &EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)
        else { return };
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "Picket.exe".into());
        for (title, args) in [
            ("Settings", "--settings"),
            ("Show / hide pickets", "--toggle"),
            ("Quit Picket", "--quit"),
        ] {
            let Ok(link) = CoCreateInstance::<_, IShellLinkW>(
                &ShellLink, None, CLSCTX_INPROC_SERVER) else { continue };
            let w = |t: &str| -> Vec<u16> {
                t.encode_utf16().chain([0]).collect()
            };
            let (we, wa, wt) = (w(&exe), w(args), w(title));
            let _ = link.SetPath(PCWSTR(we.as_ptr()));
            let _ = link.SetArguments(PCWSTR(wa.as_ptr()));
            let _ = link.SetDescription(PCWSTR(wt.as_ptr()));
            if let Ok(unk) = link.cast::<windows::core::IUnknown>() {
                let _ = tasks.AddObject(&unk);
            }
        }
        if let Ok(array) = tasks.cast::<IObjectArray>() {
            let _ = list.AddUserTasks(&array);
        }
        let _ = list.CommitList();
    }

    pub unsafe fn set_desktop_icons_visible(visible: bool) {
        let show = if visible { SW_SHOW } else { SW_HIDE };
        // Progman, plus every WorkerW (wallpaper slideshow spawns them).
        let mut parents: Vec<HWND> = Vec::new();
        let progman: Vec<u16> = "Progman".encode_utf16().chain([0]).collect();
        if let Ok(h) = FindWindowW(PCWSTR(progman.as_ptr()), None) {
            if !h.is_invalid() { parents.push(h); }
        }
        let workerw: Vec<u16> = "WorkerW".encode_utf16().chain([0]).collect();
        let mut after: Option<HWND> = None;
        loop {
            match FindWindowExW(None, after, PCWSTR(workerw.as_ptr()), None) {
                Ok(h) if !h.is_invalid() => { parents.push(h); after = Some(h); }
                _ => break,
            }
        }
        let defview: Vec<u16> = "SHELLDLL_DefView".encode_utf16().chain([0]).collect();
        let listview: Vec<u16> = "SysListView32".encode_utf16().chain([0]).collect();
        for parent in parents {
            if let Ok(dv) = FindWindowExW(Some(parent), None, PCWSTR(defview.as_ptr()), None) {
                if dv.is_invalid() { continue; }
                if let Ok(lv) = FindWindowExW(Some(dv), None, PCWSTR(listview.as_ptr()), None) {
                    if !lv.is_invalid() {
                        let _ = ShowWindow(lv, show);
                    }
                }
            }
        }
    }

    pub unsafe fn work_areas() -> Vec<(f32, f32, f32, f32)> {
        unsafe extern "system" fn cb(
            hmon: HMONITOR, _hdc: HDC, _r: *mut RECT, data: LPARAM,
        ) -> windows::core::BOOL {
            let out = &mut *(data.0 as *mut Vec<(f32, f32, f32, f32)>);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                let r = info.rcWork;
                out.push((r.left as f32, r.top as f32,
                          (r.right - r.left) as f32,
                          (r.bottom - r.top) as f32));
            }
            windows::core::BOOL(1)
        }
        let mut out: Vec<(f32, f32, f32, f32)> = Vec::new();
        let _ = EnumDisplayMonitors(None, None, Some(cb),
            LPARAM(&mut out as *mut _ as isize));
        out
    }

    static mut TX: Option<std::sync::mpsc::Sender<super::DesktopEvent>> = None;
    static mut LAST_CLICK: (u32, i32, i32) = (0, 0, 0);
    static mut BTNS: (bool, bool) = (false, false);
    static mut DRAW_START: Option<(i32, i32)> = None;
    /// Right button went down on empty desktop and we swallowed
    /// the press, so the matching release is ours to swallow too
    /// (and to turn into the desktop menu).
    static mut R_DESKTOP_PENDING: bool = false;
    /// A draw-a-fence gesture used the right button: swallow its
    /// release and never pop the desktop menu for it.
    static mut R_SUPPRESS_MENU: bool = false;

    pub unsafe fn mouse_hook(tx: std::sync::mpsc::Sender<super::DesktopEvent>) {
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
        if code >= 0 {
            let m = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let msg = wparam.0 as u32;
            let (mut l, mut r) = BTNS;
            match msg {
                WM_LBUTTONDOWN => l = true,
                WM_LBUTTONUP => l = false,
                WM_RBUTTONDOWN => r = true,
                WM_RBUTTONUP => r = false,
                _ => {}
            }
            // Draw-a-fence: both buttons down on the desktop, drag,
            // release either button.
            if l && r && DRAW_START.is_none() && is_desktop(WindowFromPoint(m.pt)) {
                DRAW_START = Some((m.pt.x, m.pt.y));
                // The right button is spoken for by the gesture:
                // no desktop menu when it comes back up.
                R_DESKTOP_PENDING = false;
                R_SUPPRESS_MENU = true;
            }
            if !(l && r) {
                if let Some((sx, sy)) = DRAW_START.take() {
                    let (x, y) = (sx.min(m.pt.x), sy.min(m.pt.y));
                    let (w, h) = ((m.pt.x - sx).abs(), (m.pt.y - sy).abs());
                    if w > 80 && h > 60 {
                        if let Some(tx) = &TX {
                            let _ = tx.send(super::DesktopEvent::CreateRect(
                                x as f32, y as f32, w as f32, h as f32));
                        }
                    }
                }
            }
            BTNS = (l, r);
            if msg == WM_RBUTTONDOWN && is_desktop(WindowFromPoint(m.pt)) {
                // Swallow the PRESS, not just the release. Letting
                // Explorer see the right-button-down (it takes
                // mouse capture for a possible right-drag) and
                // then swallowing the release left Explorer
                // holding capture it never gave up, while our
                // modal TrackPopupMenu loop tried to take input
                // too -- the whole desktop froze until
                // Ctrl+Alt+Del broke the standoff. Explorer must
                // see neither half of a right-click we replace.
                if !l {
                    R_DESKTOP_PENDING = true;
                } else {
                    R_SUPPRESS_MENU = true;
                }
                return LRESULT(1);
            }
            if msg == WM_RBUTTONUP && (R_DESKTOP_PENDING || R_SUPPRESS_MENU) {
                let menu = R_DESKTOP_PENDING && !l && !R_SUPPRESS_MENU
                    && is_desktop(WindowFromPoint(m.pt));
                R_DESKTOP_PENDING = false;
                if !l { R_SUPPRESS_MENU = false; }
                if menu {
                    if let Some(tx) = &TX {
                        let _ = tx.send(super::DesktopEvent::ContextMenu(
                            m.pt.x as f32, m.pt.y as f32));
                    }
                }
                return LRESULT(1);
            }
            if msg == WM_LBUTTONUP && !r {
                R_SUPPRESS_MENU = false;
            }
            if msg == WM_LBUTTONDOWN && !r {
                // What is under the cursor? Desktop = Progman / WorkerW /
                // SHELLDLL_DefView / SysListView32 under those.
                let hwnd = WindowFromPoint(m.pt);
                if is_desktop(hwnd) {
                    if let Some(tx) = &TX {
                        let _ = tx.send(super::DesktopEvent::Click);
                    }
                    let now = m.time;
                    let (lt, lx, ly) = LAST_CLICK;
                    if now.wrapping_sub(lt) < 500
                        && (m.pt.x - lx).abs() < 8 && (m.pt.y - ly).abs() < 8 {
                        LAST_CLICK = (0, 0, 0);
                        if let Some(tx) = &TX {
                            let _ = tx.send(super::DesktopEvent::DoubleClick);
                        }
                    } else {
                        LAST_CLICK = (now, m.pt.x, m.pt.y);
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    unsafe fn is_desktop(mut hwnd: HWND) -> bool {
        // Walk the whole parent chain to the root window.
        // SHELLDLL_DefView alone is NOT the desktop: every
        // File Explorer folder window contains one, and
        // matching it hijacked Explorer's right-click menu
        // (and empty clicks) with Picket's desktop menu.
        let mut chain: Vec<String> = Vec::new();
        for _ in 0..16 {
            if hwnd.is_invalid() { break; }
            let mut buf = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut buf);
            chain.push(
                String::from_utf16_lossy(&buf[..n.max(0) as usize]));
            match GetParent(hwnd) {
                Ok(p) if !p.is_invalid() => hwnd = p,
                _ => break,
            }
        }
        let refs: Vec<&str> =
            chain.iter().map(|c| c.as_str()).collect();
        super::class_chain_is_desktop(&refs)
    }
}

/// Drain this thread's Win32 message queue. The tray icon's hidden
/// window lives on the host thread; without a pump its right-click
/// callback (and the context menu) never fires — the icon shows,
/// clicks do nothing. Called every host tick.
pub fn pump_messages() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
        };
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// True when the session is locked or disconnected (input
/// desktop is not "Default", or it cannot be opened at all).
/// Server mode polls this and goes near-idle while nobody is
/// looking at the desktop.
pub fn session_locked() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::StationsAndDesktops::{
            CloseDesktop, GetUserObjectInformationW, OpenInputDesktop,
            UOI_NAME, DESKTOP_CONTROL_FLAGS,
        };
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, windows::Win32::System::StationsAndDesktops::DESKTOP_ACCESS_FLAGS(0x0001)) else {
            return true;
        };
        let mut buf = [0u16; 64];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            windows::Win32::Foundation::HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        );
        let _ = CloseDesktop(desk);
        if ok.is_err() { return true; }
        let name: String = buf.iter().take_while(|&&c| c != 0)
            .map(|&c| char::from_u32(c as u32).unwrap_or('?')).collect();
        name != "Default"
    }
    #[cfg(not(windows))]
    { false }
}

pub fn key_down(vk: i32) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        GetAsyncKeyState(vk) as u16 & 0x8000 != 0
    }
    #[cfg(not(windows))]
    { let _ = vk; false }
}
pub const VK_SPACE: i32 = 0x20;
pub const VK_LWIN: i32 = 0x5B;
pub const VK_RWIN: i32 = 0x5C;
pub const VK_CONTROL: i32 = 0x11;

/// True when a fullscreen app (game, presentation) owns the
/// screen, so an automatic-update restart must wait. Two
/// signals: SHQueryUserNotificationState reporting a D3D
/// fullscreen / presentation session, or the foreground window
/// covering its whole monitor (borderless fullscreen). The
/// desktop shell and our own windows never count; a merely
/// maximized window leaves the taskbar uncovered and does not
/// count either. Locked/disconnected does not count — a
/// headless server must still update behind the lock.
pub fn fullscreen_app_active() -> bool {
    #[cfg(windows)]
    unsafe {
        #[link(name = "shell32")]
        extern "system" {
            fn SHQueryUserNotificationState(state: *mut i32) -> i32;
        }
        let mut state = 0i32;
        if SHQueryUserNotificationState(&mut state) >= 0
            && matches!(state, 3 | 4) {
            // 3 = QUNS_RUNNING_D3D_FULL_SCREEN,
            // 4 = QUNS_PRESENTATION_MODE.
            return true;
        }
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO,
            MONITOR_DEFAULTTONEAREST,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GetClassNameW, GetForegroundWindow, GetWindowRect,
            GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        };
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool()
            || IsIconic(fg).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == std::process::id() { return false; }
        let mut class = [0u16; 64];
        let n = GetClassNameW(fg, &mut class);
        let class = String::from_utf16_lossy(
            &class[..n.max(0) as usize]);
        if matches!(class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd") {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() { return false; }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return false;
        }
        let m = info.rcMonitor;
        r.left <= m.left && r.top <= m.top
            && r.right >= m.right && r.bottom >= m.bottom
    }
    #[cfg(not(windows))]
    { false }
}

pub fn cursor_pos() -> (f32, f32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        (pt.x as f32, pt.y as f32)
    }
    #[cfg(not(windows))]
    (0.0, 0.0)
}
pub const VK_LBUTTON: i32 = 0x01;

pub const VK_SHIFT: i32 = 0x10;
pub const VK_MENU: i32 = 0x12;
pub const VK_LEFT: i32 = 0x25;
pub const VK_RIGHT: i32 = 0x27;

/// Hide/show shortcut arrows via the shell overlay registry value.
/// Takes effect after Explorer restarts.
pub fn set_shortcut_arrows_hidden(hidden: bool) {
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::*;
        let sub: Vec<u16> = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Shell Icons"
            .encode_utf16().chain([0]).collect();
        let mut key = HKEY::default();
        if RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()), None, None,
            REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None).is_ok() {
            let name: Vec<u16> = "29".encode_utf16().chain([0]).collect();
            if hidden {
                // Blank icon resource in imageres.dll.
                let val: Vec<u16> = "%windir%\\System32\\imageres.dll,-17"
                    .encode_utf16().chain([0]).collect();
                let bytes = std::slice::from_raw_parts(
                    val.as_ptr() as *const u8, val.len() * 2);
                let _ = RegSetValueExW(key, PCWSTR(name.as_ptr()), None,
                    REG_EXPAND_SZ, Some(bytes));
            } else {
                let _ = RegDeleteValueW(key, PCWSTR(name.as_ptr()));
            }
            let _ = RegCloseKey(key);
        }
    }
    #[cfg(not(windows))]
    let _ = hidden;
}

/// Per-user Startup folder (the visible autostart store).
/// Roaming known folder via `dirs`, so a redirected profile
/// is honoured the same way Explorer resolves it.
pub fn startup_shortcut_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|d| d.join("Microsoft").join("Windows")
        .join("Start Menu").join("Programs").join("Startup")
        .join("Picket.lnk"))
}

/// Start with Windows: a Startup-folder shortcut (patched
/// 2026-12-28; was an HKCU Run-key value rewritten every
/// launch — Run-key persistence is a classic malware marker
/// for Defender heuristics, a visible shortcut is not).
/// Reconciles only on change: an existing shortcut whose
/// target/args already match is left untouched. The legacy
/// Run value is deleted once so upgrades migrate. Returns a
/// short outcome for the diagnostics log.
pub fn set_start_with_windows(enabled: bool) -> String {
    #[cfg(windows)]
    unsafe {
        // Legacy Run-key value: remove if present (migration).
        let legacy_removed = {
            use windows::core::PCWSTR;
            use windows::Win32::System::Registry::*;
            let sub: Vec<u16> =
                "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Run"
                .encode_utf16().chain([0]).collect();
            let mut key = HKEY::default();
            let mut removed = false;
            if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()),
                None, KEY_SET_VALUE, &mut key).is_ok() {
                let name: Vec<u16> = "Picket".encode_utf16()
                    .chain([0]).collect();
                removed = RegDeleteValueW(key,
                    PCWSTR(name.as_ptr())).is_ok();
                let _ = RegCloseKey(key);
            }
            removed
        };
        let Some(link_path) = startup_shortcut_path() else {
            return "autostart: no Startup folder resolved".into();
        };
        if !enabled {
            let existed = link_path.exists();
            let ok = !existed
                || std::fs::remove_file(&link_path).is_ok();
            return format!(
                "autostart off shortcut_existed={existed} \
                 removed={ok} legacy_run_removed={legacy_removed}");
        }
        let Ok(exe) = std::env::current_exe() else {
            return "autostart: current_exe unresolved".into();
        };
        // Already correct? Leave the file (and its mtime)
        // alone — no persistence rewrite on every launch.
        if let Some(info) = imp::lnk_info(&link_path) {
            if info.target.eq_ignore_ascii_case(
                    &exe.to_string_lossy())
                && info.args.trim() == "--tray" {
                return format!(
                    "autostart on shortcut=current \
                     legacy_run_removed={legacy_removed}");
            }
        }
        use windows::core::{Interface, PCWSTR};
        use windows::Win32::System::Com::{CoCreateInstance,
            IPersistFile, CLSCTX_INPROC_SERVER};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        imp::ensure_com();
        let made = (|| -> Option<()> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink,
                None, CLSCTX_INPROC_SERVER).ok()?;
            let w = |s: &str| -> Vec<u16> {
                s.encode_utf16().chain([0]).collect()
            };
            let (we, wa, wd) = (w(&exe.to_string_lossy()),
                w("--tray"), w("Picket"));
            link.SetPath(PCWSTR(we.as_ptr())).ok()?;
            link.SetArguments(PCWSTR(wa.as_ptr())).ok()?;
            link.SetDescription(PCWSTR(wd.as_ptr())).ok()?;
            link.SetIconLocation(PCWSTR(we.as_ptr()), 0).ok()?;
            if let Some(dir) = link_path.parent() {
                std::fs::create_dir_all(dir).ok()?;
            }
            let persist: IPersistFile = link.cast().ok()?;
            let wl = w(&link_path.to_string_lossy());
            persist.Save(PCWSTR(wl.as_ptr()), true).ok()?;
            Some(())
        })().is_some();
        return format!(
            "autostart on shortcut_written={made} \
             legacy_run_removed={legacy_removed}");
    }
    #[allow(unreachable_code)]
    {
        let _ = enabled;
        "autostart: not Windows".into()
    }
}

pub const VK_D: i32 = 0x44;

/// Work area (monitor minus taskbar) of every monitor, as
/// (x, y, w, h) in virtual-screen coordinates. Empty off Windows.
pub fn work_areas() -> Vec<(f32, f32, f32, f32)> {
    #[cfg(windows)]
    unsafe { imp::work_areas() }
    #[cfg(not(windows))]
    Vec::new()
}
/// Primary monitor work area (x, y, w, h), physical pixels.
/// SPI_GETWORKAREA is primary-only; screen_size() is the whole
/// virtual desktop, which put the Recycle Bin at the bottom of
/// the tall portrait monitor instead of the main screen.
pub fn primary_work_area() -> (f32, f32, f32, f32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETWORKAREA,
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        };
        let mut r = RECT::default();
        let ok = SystemParametersInfoW(
            SPI_GETWORKAREA, 0,
            Some(&mut r as *mut RECT as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        if ok.is_ok() && r.right > r.left {
            return (r.left as f32, r.top as f32,
                    (r.right - r.left) as f32,
                    (r.bottom - r.top) as f32);
        }
        (0.0, 0.0, 1920.0, 1080.0)
    }
    #[cfg(not(windows))]
    (0.0, 0.0, 1920.0, 1080.0)
}

/// Primary monitor size (physical px), stable across taskbar
/// show/hide unlike the work area — used as the layout-memory
/// key so near-identical keys don't compound scaling.
pub fn primary_monitor_size() -> (f32, f32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        (GetSystemMetrics(SM_CXSCREEN) as f32,
         GetSystemMetrics(SM_CYSCREEN) as f32)
    }
    #[cfg(not(windows))]
    (1920.0, 1080.0)
}

/// Display scale (1.0 = 96 dpi) of the monitor containing a
/// physical-pixel point. Titlebar height is 34 logical px, so a
/// rolled picket is 34 * scale physical px tall (68 at 200%).
pub fn dpi_scale_at(x: f32, y: f32) -> f32 {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
        use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let mon = MonitorFromPoint(
            POINT { x: x as i32, y: y as i32 }, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok()
            && dx > 0 {
            return dx as f32 / 96.0;
        }
        1.0
    }
    #[cfg(not(windows))]
    { let _ = (x, y); 1.0 }
}

/// Minimize every visible top-level window that is not ours (or
/// the shell's), returning their HWNDs so `restore_windows` can
/// bring them back. Capture-all desktop shots use this so an
/// open Explorer/app window does not land in the picture.
/// Already-minimized windows are left alone (and not returned,
/// so restore never un-minimizes something the user had down).
pub fn minimize_other_windows(keep_pids: &[u32]) -> Vec<isize> {
    #[cfg(windows)]
    unsafe {
        use windows::core::BOOL;
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::*;
        struct Ctx<'a> {
            keep: &'a [u32],
            minimized: Vec<isize>,
        }
        unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = &mut *(lparam.0 as *mut Ctx);
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }
            // Shell surfaces (desktop, taskbar, tray overflow)
            // are part of the desktop shot, never minimized.
            let mut class = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut class);
            let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
            if matches!(class.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow"
                | "Windows.UI.Core.CoreWindow") {
                return BOOL(1);
            }
            // No title + tool window = helper/popup, not an app
            // window worth minimizing (our own pickets are
            // tool windows too, but their pids are kept anyway).
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if ex & WS_EX_TOOLWINDOW.0 != 0
                && GetWindowTextLengthW(hwnd) == 0 {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if ctx.keep.contains(&pid) {
                return BOOL(1);
            }
            // Only windows with a real on-screen rect.
            let mut r = windows::Win32::Foundation::RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err()
                || r.right - r.left < 40 || r.bottom - r.top < 40 {
                return BOOL(1);
            }
            if ShowWindow(hwnd, SW_MINIMIZE).as_bool() || IsIconic(hwnd).as_bool() {
                ctx.minimized.push(hwnd.0 as isize);
            }
            BOOL(1)
        }
        let mut ctx = Ctx { keep: keep_pids, minimized: Vec::new() };
        let _ = EnumWindows(Some(visit),
            LPARAM(&mut ctx as *mut Ctx as isize));
        ctx.minimized
    }
    #[cfg(not(windows))]
    { let _ = keep_pids; Vec::new() }
}

/// Undo `minimize_other_windows`: restore each window that is
/// still minimized (skip any the user already brought back).
pub fn restore_windows(hwnds: &[isize]) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            IsIconic, IsWindow, ShowWindow, SW_RESTORE,
        };
        for &h in hwnds {
            let hwnd = HWND(h as *mut _);
            if IsWindow(Some(hwnd)).as_bool()
                && IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = hwnds;
}

/// PNG of the primary monitor exactly as composited (wallpaper,
/// pickets, taskbar), for the Capture-all desktop shots.
pub fn capture_primary_png() -> Option<Vec<u8>> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::*;
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 },
                                   MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut info).as_bool() { return None; }
        let r = info.rcMonitor;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 { return None; }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        // CAPTUREBLT so layered/acrylic windows are included.
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top,
                        ROP_CODE(0x00CC0020 | 0x40000000)).is_ok();
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let mut got = 0;
        if ok {
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize =
                std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h; // top-down
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;
            got = GetDIBits(mem, bmp, 0, h as u32,
                            Some(rgba.as_mut_ptr() as *mut _),
                            &mut bmi, DIB_RGB_COLORS);
        }
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if got == 0 { return None; }
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2); // BGRA -> RGBA
            px[3] = 255;
        }
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().ok()?;
            writer.write_image_data(&rgba).ok()?;
        }
        Some(out)
    }
    #[cfg(not(windows))]
    None
}

pub fn screen_size() -> (i32, i32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN};
        (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    }
    #[cfg(not(windows))]
    (0, 0)
}

/// Native file picker for a backup XML. `save` for export.
pub fn pick_backup_file(save: bool, initial_dir: &Path) -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    unsafe {
        use windows::core::PWSTR;
        use windows::Win32::UI::Controls::Dialogs::*;
        let mut buf = vec![0u16; 1024];
        if save {
            let name: Vec<u16> = "picket-backup.xml".encode_utf16().collect();
            buf[..name.len()].copy_from_slice(&name);
        }
        let filter: Vec<u16> = "Backup files (*.xml)\0*.xml\0All files (*.*)\0*.*\0\0"
            .encode_utf16().collect();
        let dir: Vec<u16> = initial_dir.to_string_lossy()
            .encode_utf16().chain([0]).collect();
        let defext: Vec<u16> = "xml".encode_utf16().chain([0]).collect();
        let title: Vec<u16> = if save { "Export backup" } else { "Import from a backup file" }
            .encode_utf16().chain([0]).collect();
        let mut ofn = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
            lpstrFile: PWSTR(buf.as_mut_ptr()),
            nMaxFile: buf.len() as u32,
            lpstrInitialDir: windows::core::PCWSTR(dir.as_ptr()),
            lpstrTitle: windows::core::PCWSTR(title.as_ptr()),
            lpstrDefExt: windows::core::PCWSTR(defext.as_ptr()),
            Flags: OFN_PATHMUSTEXIST | OFN_FILEMUSTEXIST | OFN_OVERWRITEPROMPT,
            ..Default::default()
        };
        let ok = if save { GetSaveFileNameW(&mut ofn) } else { GetOpenFileNameW(&mut ofn) };
        if ok.as_bool() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Some(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..end])));
        }
        None
    }
    #[cfg(not(windows))]
    { let _ = (save, initial_dir); None }
}

/// Single instance: named mutex held for process lifetime.
/// False if another Picket host is already running.
pub fn acquire_single_instance() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = "Local\\PicketSingleInstance"
            .encode_utf16().chain([0]).collect();
        match CreateMutexW(None, false, PCWSTR(name.as_ptr())) {
            Ok(handle) => {
                // Leak the handle: it must live as long as we do.
                std::mem::forget(handle);
                GetLastError() != ERROR_ALREADY_EXISTS
            }
            Err(_) => true,
        }
    }
    #[cfg(not(windows))]
    true
}

/// Bring the settings window to front if it exists.
pub fn focus_settings_window() {
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{
            FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
        };
        let class: Vec<u16> = "PicketSettingsWindow"
            .encode_utf16().chain([0]).collect();
        if let Ok(hwnd) = FindWindowW(PCWSTR(class.as_ptr()), None) {
            if !hwnd.is_invalid() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

/// Native popup menu owned by a window of OUR process, shown on
/// a dedicated thread so the host loop never blocks behind it
/// (a stuck menu used to freeze picket/bin event handling too).
/// The chosen id (None if dismissed) goes to `done`.
///
/// Dismissal is the hard part: TrackPopupMenu only closes on an
/// outside click / Esc when its owner is the FOREGROUND window.
/// The host is a background process, so a plain
/// SetForegroundWindow is refused by the foreground lock and
/// the menu stayed open forever. The owner is therefore a real
/// (1x1, tool-window) visible window, brought foreground via
/// AttachThreadInput to the current foreground thread, with the
/// Alt-key nudge as fallback; if another app activates anyway,
/// WM_ACTIVATEAPP cancels the menu outright.
pub fn popup_menu_async(
    items: Vec<(i32, String)>, x: f32, y: f32,
    done: impl FnOnce(MenuOutcome) + Send + 'static,
) {
    std::thread::spawn(move || {
        let refs: Vec<(i32, &str)> = items.iter()
            .map(|(id, label)| (*id, label.as_str())).collect();
        done(popup_menu(&refs, x, y));
    });
}

/// What happened to a menu, for the diagnostics log.
pub struct MenuOutcome {
    pub cmd: Option<i32>,
    /// Owner actually became the foreground window (required
    /// for outside-click/Esc dismissal).
    pub foreground: bool,
    /// Another app activating cancelled the menu.
    pub deactivated: bool,
    /// AttachThreadInput to the old foreground thread worked.
    pub attached: bool,
    /// The synthetic-Alt foreground fallback was needed.
    pub alt_fallback: bool,
    /// Watchdog cancelled a menu that never took foreground
    /// (it could not have dismissed on outside click, and its
    /// modal loop would have wedged desktop input).
    pub watchdog_cancelled: bool,
}

static MENU_DEACTIVATED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static MENU_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static MENU_WATCHDOG_CANCELLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn popup_menu(items: &[(i32, &str)], x: f32, y: f32) -> MenuOutcome {
    #[cfg(windows)]
    unsafe {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::System::Threading::{
            AttachThreadInput, GetCurrentThreadId,
        };
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            keybd_event, SetFocus, KEYEVENTF_KEYUP, VK_MENU,
        };
        use windows::Win32::UI::WindowsAndMessaging::*;
        unsafe extern "system" fn wndproc(
            hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if msg == WM_ACTIVATEAPP && w.0 == 0 {
                // Another app took activation: cancel the menu
                // instead of leaving it stranded on screen.
                MENU_DEACTIVATED.store(true,
                    std::sync::atomic::Ordering::Relaxed);
                let _ = EndMenu();
            }
            DefWindowProcW(hwnd, msg, w, l)
        }
        let class_name: Vec<u16> =
            "PicketMenuOwner".encode_utf16().chain([0]).collect();
        let hinst = match GetModuleHandleW(None) {
            Ok(h) => h,
            Err(_) => return MenuOutcome {
                cmd: None, foreground: false, deactivated: false,
                attached: false, alt_fallback: false,
                watchdog_cancelled: false },
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc); // already-registered is fine
        let owner = CreateWindowExW(
            WS_EX_TOOLWINDOW, PCWSTR(class_name.as_ptr()),
            PCWSTR::null(), WS_POPUP,
            x as i32, y as i32, 1, 1, None, None, Some(hinst.into()),
            None);
        let owner = match owner {
            Ok(o) => o,
            Err(_) => return MenuOutcome {
                cmd: None, foreground: false, deactivated: false,
                attached: false, alt_fallback: false,
                watchdog_cancelled: false },
        };
        let menu = match CreatePopupMenu() {
            Ok(m) => m,
            Err(_) => return MenuOutcome {
                cmd: None, foreground: false, deactivated: false,
                attached: false, alt_fallback: false,
                watchdog_cancelled: false },
        };
        for (id, label) in items {
            if *id == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                let wide: Vec<u16> =
                    label.encode_utf16().chain([0]).collect();
                let _ = AppendMenuW(menu, MF_STRING, *id as usize,
                                    PCWSTR(wide.as_ptr()));
            }
        }
        let _ = ShowWindow(owner, SW_SHOWNA);
        // Take foreground from whoever has it (Explorer, after a
        // desktop right-click): attach input queues so the
        // foreground lock lets us through.
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me
            && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(owner);
        let _ = SetForegroundWindow(owner);
        let _ = SetFocus(Some(owner));
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        let mut alt_fallback = false;
        if GetForegroundWindow() != owner {
            alt_fallback = true;
            // Fallback: a synthetic Alt press grants foreground
            // rights to the calling process.
            keybd_event(VK_MENU.0 as u8, 0, Default::default(), 0);
            keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_KEYUP, 0);
            let _ = SetForegroundWindow(owner);
            let _ = SetFocus(Some(owner));
        }
        let foreground = GetForegroundWindow() == owner;
        MENU_DEACTIVATED.store(false,
            std::sync::atomic::Ordering::Relaxed);
        MENU_WATCHDOG_CANCELLED.store(false,
            std::sync::atomic::Ordering::Relaxed);
        // Watchdog: a menu whose owner never became foreground
        // cannot dismiss on outside click/Esc, yet its modal
        // loop still captures input -- that is a frozen desktop
        // until Ctrl+Alt+Del. If shortly after opening neither
        // the owner, the menu window (#32768), nor any window of
        // ours is foreground, cancel the menu instead of
        // wedging the desktop. A healthy menu is foreground
        // immediately, so this never fires on one.
        {
            let owner_raw = owner.0 as isize;
            std::thread::spawn(move || unsafe {
                std::thread::sleep(
                    std::time::Duration::from_millis(750));
                if !MENU_ACTIVE.load(
                    std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let fg = GetForegroundWindow();
                let mut fg_pid = 0u32;
                GetWindowThreadProcessId(fg, Some(&mut fg_pid));
                let mut class = [0u16; 16];
                let n = GetClassNameW(fg, &mut class);
                let class = String::from_utf16_lossy(
                    &class[..n.max(0) as usize]);
                if fg.0 as isize != owner_raw
                    && fg_pid != std::process::id()
                    && class != "#32768" {
                    MENU_WATCHDOG_CANCELLED.store(true,
                        std::sync::atomic::Ordering::Relaxed);
                    let _ = PostMessageW(
                        Some(HWND(owner_raw as *mut _)),
                        WM_CANCELMODE, WPARAM(0), LPARAM(0));
                }
            });
        }
        MENU_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
        let cmd = TrackPopupMenu(menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            x as i32, y as i32, None, owner, None);
        MENU_ACTIVE.store(false, std::sync::atomic::Ordering::Relaxed);
        // Required so the menu fully dismisses (MS docs).
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let _ = DestroyWindow(owner);
        MenuOutcome {
            cmd: if cmd.0 > 0 { Some(cmd.0) } else { None },
            foreground,
            deactivated: MENU_DEACTIVATED.load(
                std::sync::atomic::Ordering::Relaxed),
            attached,
            alt_fallback,
            watchdog_cancelled: MENU_WATCHDOG_CANCELLED.load(
                std::sync::atomic::Ordering::Relaxed),
        }
    }
    #[cfg(not(windows))]
    { let _ = (items, x, y);
      MenuOutcome { cmd: None, foreground: false, deactivated: false,
                attached: false, alt_fallback: false,
                watchdog_cancelled: false } }
}

/// Desktop right-click menu items: 1 new picket, 2 add Homestead
/// widget, 3 peek, 4 enable/disable, 5 configure, 6 quit.
pub fn desktop_menu_items(enabled: bool) -> Vec<(i32, String)> {
    [
        (1, "New picket"),
        (2, "Add Homestead widget"),
        (0, ""),
        (3, "Peek"),
        (4, if enabled { "Disable Picket" } else { "Enable Picket" }),
        (5, "Configure Picket..."),
        (0, ""),
        (6, "Quit Picket"),
    ].iter().map(|(id, label)| (*id, label.to_string())).collect()
}

/// Split a registry icon location ("path,index") into file and
/// index. The index may be a negative resource id
/// (imageres.dll,-54 is the full Recycle Bin). A bare .ico path
/// with no index means index 0. Only a trailing comma segment
/// that parses as an integer counts, so commas inside a path
/// survive.
pub fn parse_icon_location(s: &str) -> (String, i32) {
    let s = s.trim().trim_matches('"').trim();
    if let Some((file, index)) = s.rsplit_once(',') {
        if let Ok(index) = index.trim().parse::<i32>() {
            return (file.trim().trim_matches('"').trim().to_string(), index);
        }
    }
    (s.to_string(), 0)
}

/// Is this window class chain (child -> root) the desktop?
/// Only when the ROOT window is Progman/WorkerW. A File
/// Explorer folder (CabinetWClass root) contains a
/// SHELLDLL_DefView just like the desktop does, so matching
/// DefView anywhere in the chain hijacks Explorer clicks.
pub fn class_chain_is_desktop(chain: &[&str]) -> bool {
    if chain.iter().any(|c| matches!(*c,
        "CabinetWClass" | "ExploreWClass")) {
        return false;
    }
    matches!(chain.last(), Some(&"Progman") | Some(&"WorkerW"))
}

#[cfg(test)]
mod tests {
    use super::{class_chain_is_desktop, is_shell_folder_target,
                parse_icon_location, parse_url_icon, select_arg};

    #[test]
    fn select_arg_quotes_path() {
        assert_eq!(
            select_arg(std::path::Path::new(r"C:\Program Files\Thing\thing.exe")),
            r#"/select,"C:\Program Files\Thing\thing.exe""#);
    }
    #[test]
    fn shell_folder_targets() {
        // This PC and friends: CLSID parsing names, shell: paths,
        // Explorer invoked on either.
        assert!(is_shell_folder_target(
            r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", ""));
        assert!(is_shell_folder_target("shell:Startup", ""));
        assert!(is_shell_folder_target(
            r"C:\Windows\explorer.exe",
            r"/root,::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
        assert!(is_shell_folder_target(
            r"C:\Windows\explorer.exe", "shell:Downloads"));
        // Plain programs and folder paths are not shell targets
        // (folder paths are caught by is_dir on the target).
        assert!(!is_shell_folder_target(
            r"C:\Program Files\App\app.exe", ""));
        assert!(!is_shell_folder_target(
            r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup",
            ""));
        assert!(!is_shell_folder_target(r"C:\Windows\explorer.exe", ""));
    }
    #[test]
    fn icon_locations_parse() {
        // The native full/empty Recycle Bin resources.
        assert_eq!(
            parse_icon_location(r"%SystemRoot%\System32\imageres.dll,-54"),
            (r"%SystemRoot%\System32\imageres.dll".to_string(), -54));
        assert_eq!(
            parse_icon_location(r"C:\Windows\System32\imageres.dll,-55"),
            (r"C:\Windows\System32\imageres.dll".to_string(), -55));
        // Custom .ico, with and without an explicit index.
        assert_eq!(parse_icon_location(r"C:\Icons\bin-full.ico,0"),
                   (r"C:\Icons\bin-full.ico".to_string(), 0));
        assert_eq!(parse_icon_location(r"C:\Icons\bin-full.ico"),
                   (r"C:\Icons\bin-full.ico".to_string(), 0));
        // A comma inside the path is not an index separator.
        assert_eq!(parse_icon_location(r"C:\My, Icons\bin.ico,2"),
                   (r"C:\My, Icons\bin.ico".to_string(), 2));
    }
    #[test]
    fn url_icons_parse() {
        let text = "[InternetShortcut]\nURL=https://example.com\n\
                    IconFile=C:\\Icons\\site.ico\nIconIndex=2\n";
        assert_eq!(parse_url_icon(text),
                   Some((r"C:\Icons\site.ico".to_string(), 2)));
        // No IconFile: the shell default, nothing to stamp.
        assert_eq!(parse_url_icon("[InternetShortcut]\nURL=x\n"), None);
        assert_eq!(parse_url_icon("IconFile=\nIconIndex=1\n"), None);
    }
    #[test]
    fn desktop_chains_match() {
        assert!(class_chain_is_desktop(
            &["SysListView32", "SHELLDLL_DefView", "Progman"]));
        assert!(class_chain_is_desktop(
            &["SysListView32", "SHELLDLL_DefView", "WorkerW"]));
        assert!(class_chain_is_desktop(&["WorkerW"]));
        assert!(class_chain_is_desktop(&["Progman"]));
    }
    #[test]
    fn explorer_chains_do_not_match() {
        // File Explorer folder window: same DefView, different root.
        assert!(!class_chain_is_desktop(&[
            "SysListView32", "SHELLDLL_DefView", "DUIViewWndClassName",
            "DirectUIHWND", "ShellTabWindowClass", "CabinetWClass"]));
        assert!(!class_chain_is_desktop(
            &["SHELLDLL_DefView", "ExploreWClass"]));
        assert!(!class_chain_is_desktop(&["Chrome_WidgetWin_1"]));
        assert!(!class_chain_is_desktop(&[]));
    }
}
