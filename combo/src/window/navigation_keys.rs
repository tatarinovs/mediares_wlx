use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_LWIN, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, IsChild, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, MSG,
    PM_REMOVE, WH_GETMESSAGE, WM_APP, WM_KEYDOWN,
};

pub(super) const WM_NAVIGATION_KEY: u32 = WM_APP + 0x1A;
pub(super) const WM_PLAYLIST_KEY: u32 = WM_APP + 0x1D;

#[derive(Default)]
struct ThreadHook {
    hook: Option<HHOOK>,
    viewers: Vec<HWND>,
}

thread_local! {
    static HOOK: RefCell<ThreadHook> = RefCell::default();
}

pub(super) unsafe fn attach(hwnd: HWND) {
    HOOK.with_borrow_mut(|state| {
        if state.hook.is_none() {
            state.hook =
                SetWindowsHookExW(WH_GETMESSAGE, Some(get_message), None, GetCurrentThreadId())
                    .ok();
        }
        state.viewers.push(hwnd);
    });
}

pub(super) unsafe fn detach(hwnd: HWND) {
    HOOK.with_borrow_mut(|state| {
        state.viewers.retain(|&viewer| viewer != hwnd);
        if state.viewers.is_empty() {
            if let Some(hook) = state.hook {
                if UnhookWindowsHookEx(hook).is_ok() {
                    state.hook = None;
                }
            }
        }
    });
}

unsafe extern "system" fn get_message(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    mediares_core::ffi::guard(LRESULT(0), || unsafe {
        if code == HC_ACTION as i32 && wparam.0 == PM_REMOVE.0 as usize {
            if let Some(msg) = (lparam.0 as *mut MSG).as_mut() {
                // Route viewer shortcuts before Lister has a chance to translate its accelerators.
                if msg.message == WM_KEYDOWN
                    && matches!(msg.wParam.0, 0x09 | 0x4C | 0x4E | 0x50)
                    && GetKeyState(VK_LWIN.0 as i32) >= 0
                    && GetKeyState(VK_RWIN.0 as i32) >= 0
                {
                    let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                    if !ctrl
                        && matches!(msg.wParam.0, 0x4E | 0x50)
                        && HOOK.with_borrow(|state| state.viewers.contains(&msg.hwnd))
                    {
                        msg.message = WM_NAVIGATION_KEY;
                    } else if (!ctrl && msg.wParam.0 == 0x09)
                        || (ctrl && msg.wParam.0 == 0x4C && GetKeyState(VK_SHIFT.0 as i32) >= 0)
                    {
                        let viewer = HOOK.with_borrow(|state| {
                            state.viewers.iter().copied().find(|&viewer| {
                                msg.hwnd == viewer || IsChild(viewer, msg.hwnd).as_bool()
                            })
                        });
                        if let Some(viewer) = viewer {
                            msg.hwnd = viewer;
                            msg.message = WM_PLAYLIST_KEY;
                        }
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, PeekMessageW, PostMessageW, WS_CHILD, WS_POPUP,
    };

    #[test]
    fn ctrl_l_from_playlist_is_routed_to_viewer() {
        unsafe {
            let viewer = CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                200,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let list = CreateWindowExW(
                Default::default(),
                w!("LISTBOX"),
                None,
                WS_CHILD,
                0,
                0,
                100,
                100,
                Some(viewer),
                None,
                None,
                None,
            )
            .unwrap();
            attach(viewer);

            let mut original = [0; 256];
            GetKeyboardState(&mut original).unwrap();
            let mut keys = [0; 256];
            keys[VK_CONTROL.0 as usize] = 0x80;
            SetKeyboardState(&keys).unwrap();
            let key = WPARAM(0x4C);
            let repeat = LPARAM(1 << 30);
            PostMessageW(Some(list), WM_KEYDOWN, key, repeat).unwrap();
            let mut msg = MSG::default();
            let delivered = PeekMessageW(&mut msg, Some(list), WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);

            SetKeyboardState(&original).unwrap();
            detach(viewer);
            DestroyWindow(viewer).unwrap();

            assert!(delivered.as_bool());
            assert_eq!(msg.message, WM_PLAYLIST_KEY);
            assert_eq!(msg.hwnd, viewer);
            assert_eq!(msg.lParam, repeat);
        }
    }
}
