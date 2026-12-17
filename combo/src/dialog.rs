//! Shared plumbing for the plugin's modal dialogs (EXIF viewer, settings).
//!
//! Layouts and font sizes are written for 96 DPI; [`create_frame`], [`control`] and [`font`] scale
//! them to the DPI of the window they go into.

use windows::core::{w, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWINDOWATTRIBUTE, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, COLOR_BTNFACE, HBRUSH, HFONT, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::WindowsProgramming::GetPrivateProfileIntW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow, DispatchMessageW,
    GetAncestor, GetDlgItem, GetMessageW, GetWindow, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, IsChild, IsDialogMessageW, IsWindow, PostQuitMessage, SendMessageW,
    SetForegroundWindow, ShowWindow, TrackPopupMenu, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    GA_ROOT, GW_OWNER, HMENU, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
    SW_SHOW, TRACK_POPUP_MENU_FLAGS, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_KEYDOWN,
    WM_SETFONT, WNDPROC, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE,
};

use crate::gdi::{self, Font};
use crate::module;

pub const SS_LEFT: u32 = 0x0000;
pub const ES_AUTOHSCROLL: u32 = 0x0080;

/// Sent by [`run_modal`] on Ctrl+Tab (`wparam` 0) and Ctrl+Shift+Tab (1); a dialog with pages
/// turns the page and returns nonzero, any other dialog leaves it to `DefWindowProc` (0).
pub const WM_TURN_PAGE: u32 = WM_APP + 0x30;

/// `v` (at 96 DPI) in pixels of `hwnd`'s monitor.
pub fn px(hwnd: HWND, v: i32) -> i32 {
    (v as f32 * gdi::dpi_scale(hwnd)).round() as i32
}

/// A font for the controls of `dlg`; `height` at 96 DPI, as `CreateFontW` takes it.
pub unsafe fn font(dlg: HWND, face: &str, height: i32) -> Font {
    gdi::create_font(face, px(dlg, height), false)
}

/// The text of an already-resolved control window.
pub unsafe fn window_text(hwnd: HWND) -> String {
    let mut buf = vec![0u16; usize::try_from(GetWindowTextLengthW(hwnd)).unwrap_or(0) + 1];
    let len = usize::try_from(GetWindowTextW(hwnd, &mut buf)).unwrap_or(0);
    String::from_utf16_lossy(&buf[..len])
}

/// The text of the control `id`.
pub unsafe fn item_text(dlg: HWND, id: i32) -> String {
    window_text(GetDlgItem(Some(dlg), id).unwrap_or_default())
}

/// Registers a dialog window class on this DLL. Repeated calls fail harmlessly.
pub unsafe fn register_class(name: PCWSTR, proc: WNDPROC) {
    // System color index + 1: never deleted, unlike a brush we create ourselves.
    let background = HBRUSH((COLOR_BTNFACE.0 + 1) as usize as *mut _);
    crate::gdi::register_class(name, proc, CS_HREDRAW | CS_VREDRAW, background);
}

/// The top-level window a dialog opened from `hwnd` should be modal to.
pub unsafe fn modal_owner(hwnd: HWND) -> HWND {
    GetAncestor(hwnd, GA_ROOT)
}

/// Creates a dialog frame centered over `owner` with exact outer size.
pub unsafe fn create_frame(
    owner: HWND,
    class: PCWSTR,
    title: &str,
    width: i32,
    height: i32,
) -> Option<HWND> {
    create_frame_px(owner, class, title, px(owner, width), px(owner, height))
}

/// Creates a dialog frame centered over `owner` whose client area is `client_w × client_h` at 96 DPI.
pub unsafe fn create_frame_client(
    owner: HWND,
    class: PCWSTR,
    title: &str,
    client_w: i32,
    client_h: i32,
) -> Option<HWND> {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
    let ex_style = WS_EX_DLGMODALFRAME;
    let dpi = match GetDpiForWindow(owner) {
        0 => 96,
        d => d,
    };
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: px(owner, client_w),
        bottom: px(owner, client_h),
    };
    let (width, height) = if AdjustWindowRectExForDpi(&mut rc, style, false, ex_style, dpi).is_ok()
    {
        (rc.right - rc.left, rc.bottom - rc.top)
    } else {
        (rc.right, rc.bottom)
    };
    create_frame_px(owner, class, title, width, height)
}

unsafe fn create_frame_px(
    owner: HWND,
    class: PCWSTR,
    title: &str,
    width: i32,
    height: i32,
) -> Option<HWND> {
    let mut rc = RECT::default();
    let (x, y) = if GetWindowRect(owner, &mut rc).is_ok() {
        (
            (rc.left + rc.right - width) / 2,
            (rc.top + rc.bottom - height) / 2,
        )
    } else {
        (200, 200)
    };
    let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (x, y) = if GetMonitorInfoW(monitor, &mut info).as_bool() {
        let work = info.rcWork;
        (
            x.clamp(work.left, (work.right - width).max(work.left)),
            y.clamp(work.top, (work.bottom - height).max(work.top)),
        )
    } else {
        (x, y)
    };
    CreateWindowExW(
        WS_EX_DLGMODALFRAME,
        class,
        &HSTRING::from(title),
        WS_POPUP | WS_CAPTION | WS_SYSMENU,
        x,
        y,
        width,
        height,
        Some(owner),
        None,
        Some(module()),
        None,
    )
    .ok()
}

/// Resolves Total Commander's `[Configuration] DarkMode` value:
/// `1` = always on, `2` = follow Windows app mode, `0` (or anything else) = off.
pub fn resolve_tc_dark_mode(mode: i32, system_dark: impl FnOnce() -> bool) -> bool {
    match mode {
        1 => true,
        2 => system_dark(),
        _ => false,
    }
}

fn windows_apps_dark_mode() -> bool {
    let mut val: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && val == 0
}

/// Returns whether Total Commander's own settings enable dark mode (`DarkMode=1` or `2` with dark Windows apps).
pub fn tc_dark_mode() -> bool {
    let Some(wincmd) = crate::tc_register::wincmd_ini() else {
        return false;
    };
    let ini = HSTRING::from(wincmd.as_os_str());
    let mode = unsafe { GetPrivateProfileIntW(w!("Configuration"), w!("DarkMode"), 0, &ini) };
    resolve_tc_dark_mode(mode, windows_apps_dark_mode)
}

/// Enables or disables the dark titlebar on Windows 10/11.
pub unsafe fn apply_dark_titlebar(hwnd: HWND, dark: bool) {
    let value = BOOL::from(dark);
    if DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&value as *const BOOL).cast(),
        size_of::<BOOL>() as u32,
    )
    .is_err()
    {
        // Windows 10 builds 18985..20348 used attribute 19.
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(19),
            (&value as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
    }
}

/// Creates a child control with the given font. `style` is added to `WS_CHILD | WS_VISIBLE`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn control(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    (x, y, w, h): (i32, i32, i32, i32),
    id: usize,
    font: HFONT,
) -> HWND {
    control_ex(parent, class, text, style, WINDOW_EX_STYLE(0), (x, y, w, h), id, font)
}

/// Creates a child control with extended window style and the given font.
#[allow(clippy::too_many_arguments)]
pub unsafe fn control_ex(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    ex_style: WINDOW_EX_STYLE,
    (x, y, w, h): (i32, i32, i32, i32),
    id: usize,
    font: HFONT,
) -> HWND {
    control_ex_px(
        parent,
        class,
        text,
        style,
        ex_style,
        (px(parent, x), px(parent, y), px(parent, w), px(parent, h)),
        id,
        font,
    )
}

/// Like [`control`], for a rectangle already in pixels of `parent`'s monitor.
#[allow(clippy::too_many_arguments)]
pub unsafe fn control_px(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    (x, y, w, h): (i32, i32, i32, i32),
    id: usize,
    font: HFONT,
) -> HWND {
    control_ex_px(parent, class, text, style, WINDOW_EX_STYLE(0), (x, y, w, h), id, font)
}

/// Like [`control_ex`], for a rectangle already in pixels of `parent`'s monitor.
#[allow(clippy::too_many_arguments)]
pub unsafe fn control_ex_px(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    ex_style: WINDOW_EX_STYLE,
    (x, y, w, h): (i32, i32, i32, i32),
    id: usize,
    font: HFONT,
) -> HWND {
    let hwnd = CreateWindowExW(
        ex_style,
        class,
        &HSTRING::from(text),
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
        x,
        y,
        w,
        h,
        Some(parent),
        Some(HMENU(id as *mut _)),
        Some(module()),
        None,
    )
    .unwrap_or_default();
    SendMessageW(
        hwnd,
        WM_SETFONT,
        Some(WPARAM(font.0 as usize)),
        Some(LPARAM(1)),
    );
    hwnd
}

/// Shows `dlg` modally: disables its owner and pumps messages until the dialog is destroyed.
pub unsafe fn run_modal(dlg: HWND, focus: HWND) {
    run_modal_with(dlg, focus, |_| false);
}

pub unsafe fn run_modal_with(dlg: HWND, focus: HWND, mut handle: impl FnMut(&MSG) -> bool) {
    let previous_focus = GetFocus();
    let owner = GetWindow(dlg, GW_OWNER).unwrap_or_default();
    if !owner.is_invalid() {
        let _ = EnableWindow(owner, false);
    }
    let _ = ShowWindow(dlg, SW_SHOW);
    let _ = SetFocus(Some(focus));

    let mut msg = MSG::default();
    while IsWindow(Some(dlg)).as_bool() {
        match GetMessageW(&mut msg, None, 0, 0).0 {
            // WM_QUIT belongs to the host's main loop: hand it back.
            0 => {
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            -1 => break,
            _ => {}
        }
        if handle(&msg) {
            continue;
        }
        // IsDialogMessage would take Ctrl+Tab for plain Tab.
        if msg.message == WM_KEYDOWN
            && msg.wParam.0 == usize::from(VK_TAB.0)
            && GetKeyState(i32::from(VK_CONTROL.0)) < 0
        {
            let back = GetKeyState(i32::from(VK_SHIFT.0)) < 0;
            if SendMessageW(dlg, WM_TURN_PAGE, Some(WPARAM(usize::from(back))), None).0 != 0 {
                continue;
            }
        }
        if !IsDialogMessageW(dlg, &msg).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if IsWindow(Some(dlg)).as_bool() {
        close(dlg);
    }
    if IsWindow(Some(owner)).as_bool() {
        let _ = EnableWindow(owner, true);
        let _ = SetForegroundWindow(owner);
        if previous_focus == owner || IsChild(owner, previous_focus).as_bool() {
            let _ = SetFocus(Some(previous_focus));
        }
    }
}

/// Closes a modal dialog, re-enabling its owner first so activation returns to it.
pub unsafe fn close(dlg: HWND) {
    if let Ok(owner) = GetWindow(dlg, GW_OWNER) {
        let _ = EnableWindow(owner, true);
    }
    let _ = DestroyWindow(dlg);
}

/// Low word of `WPARAM` (control/command id).
pub fn loword(wparam: WPARAM) -> usize {
    wparam.0 & 0xFFFF
}

/// Append text to a standard ComboBox; the control copies it during SendMessage.
pub unsafe fn combo_add(window: HWND, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::CB_ADDSTRING;
    let text = HSTRING::from(text);
    SendMessageW(
        window,
        CB_ADDSTRING,
        None,
        Some(LPARAM(text.as_ptr() as isize)),
    );
}

pub struct PopupMenu(HMENU);

impl PopupMenu {
    pub unsafe fn new() -> Option<Self> {
        CreatePopupMenu().ok().map(Self)
    }

    pub unsafe fn item(&self, id: u32, label: &str, checked: bool) {
        let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(
            self.0,
            flags,
            id as usize,
            &HSTRING::from(label.replace('&', "&&")),
        );
    }

    pub unsafe fn submenu(&self, label: &str, sub: Self) {
        let label = HSTRING::from(label.replace('&', "&&"));
        let handle = sub.0;
        if AppendMenuW(self.0, MF_POPUP, handle.0 as usize, &label).is_ok() {
            // DestroyMenu on the parent also destroys attached submenus.
            std::mem::forget(sub);
        }
    }

    pub unsafe fn separator(&self) {
        let _ = AppendMenuW(self.0, MF_SEPARATOR, 0, PCWSTR::null());
    }

    pub unsafe fn track(self, owner: HWND, at: POINT, flags: TRACK_POPUP_MENU_FLAGS) -> u32 {
        TrackPopupMenu(self.0, flags, at.x, at.y, Some(0), owner, None).0 as u32
    }
}

impl Drop for PopupMenu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_tc_dark_mode;

    #[test]
    fn tc_dark_mode_follows_only_tc_setting() {
        assert!(!resolve_tc_dark_mode(0, || true));
        assert!(!resolve_tc_dark_mode(-1, || true));
        assert!(resolve_tc_dark_mode(1, || false));
        assert!(resolve_tc_dark_mode(2, || true));
        assert!(!resolve_tc_dark_mode(2, || false));
    }
}
