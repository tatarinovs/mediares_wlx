use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_LWIN, VK_RWIN};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, MSG, PM_REMOVE,
    WH_GETMESSAGE, WM_APP, WM_KEYDOWN,
};

pub(super) const WM_NAVIGATION_KEY: u32 = WM_APP + 0x1A;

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
    if code == HC_ACTION as i32 && wparam.0 == PM_REMOVE.0 as usize {
        let msg = &mut *(lparam.0 as *mut MSG);
        // Lister handles N/P as accelerators before dispatching keyboard messages.
        // Route only messages addressed to our viewer through its normal window procedure.
        if msg.message == WM_KEYDOWN
            && matches!(msg.wParam.0, 0x4E | 0x50)
            && GetKeyState(VK_CONTROL.0 as i32) >= 0
            && GetKeyState(VK_LWIN.0 as i32) >= 0
            && GetKeyState(VK_RWIN.0 as i32) >= 0
            && HOOK.with_borrow(|state| state.viewers.contains(&msg.hwnd))
        {
            msg.message = WM_NAVIGATION_KEY;
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}
