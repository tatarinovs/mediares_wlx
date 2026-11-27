//! Owner-drawn popup menu in TC's light or dark theme.
//!
//! Native menus take their colors from uxtheme's process-wide state, which libmpv changes when it
//! creates its window, so the same menu came out light or dark depending on what ran before.
//! Drawing the items ourselves (`MFT_OWNERDRAW`) makes the look depend only on the theme TC
//! reports (`LCP_DARKMODE`). Items still carry their text, so screen readers can read them.
//! The owner window forwards `WM_MEASUREITEM` / `WM_DRAWITEM` to [`measure_item`] / [`draw_item`].

use std::collections::HashMap;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, ExcludeClipRect, GetDC,
    GetTextExtentPoint32W, ReleaseDC, SelectObject,
};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_CHECKED, ODS_SELECTED, ODT_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetMenuStringW, HMENU, InsertMenuItemW, MENU_ITEM_STATE,
    MENUINFO, MENUITEMINFOW, MF_BYCOMMAND, MFS_CHECKED, MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_DATA,
    MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, MIM_BACKGROUND, SetMenuInfo,
    TRACK_POPUP_MENU_FLAGS, TrackPopupMenu,
};
use windows::core::PWSTR;

use crate::gdi::{self, Brush, Font};

struct Palette {
    background: u32,
    text: u32,
    highlight: u32,
    separator: u32,
}

// Close to the Windows 11 menus. Grays only, so the COLORREF byte order doesn't matter.
const LIGHT: Palette = Palette {
    background: 0xF9F9F9,
    text: 0x000000,
    highlight: 0xE5E5E5,
    separator: 0xD7D7D7,
};
const DARK: Palette = Palette {
    background: 0x2B2B2B,
    text: 0xFFFFFF,
    highlight: 0x414141,
    separator: 0x4D4D4D,
};

/// Room for the check mark, the right margin, the gap before a shortcut (at 96 DPI).
const CHECK_WIDTH: f32 = 28.0;
const MARGIN_RIGHT: f32 = 20.0;
const SHORTCUT_GAP: f32 = 32.0;
/// Space above and below an item's text, together (at 96 DPI): about 22 px items, like the
/// classic menus TC itself shows.
const ITEM_PADDING: f32 = 6.0;
/// Submenu item IDs start here so every submenu entry has its own unique ID for measurement/drawing.
const SUBMENU_ID_BASE: u32 = 10_000;

struct Entry {
    text: String,
    submenu: bool,
}

/// Shared by all items: every item's `itemData` points here.
struct Style {
    menu: HMENU,
    font: Font,
    background: Brush,
    palette: &'static Palette,
    scale: f32,
    items: HashMap<u32, Entry>,
    next_submenu_id: u32,
}

impl Style {
    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    /// Label and shortcut (after `\t`) of a command item.
    unsafe fn text(&self, id: u32) -> String {
        let mut buf = [0u16; 256];
        let len = GetMenuStringW(self.menu, id, Some(&mut buf), MF_BYCOMMAND) as usize;
        String::from_utf16_lossy(&buf[..len])
    }
}

thread_local! {
    static ACTIVE_STYLE: std::cell::Cell<*const Style> = const { std::cell::Cell::new(std::ptr::null()) };
}

/// Popup menu destroyed on drop. Command ids must be nonzero: id 0 marks a separator.
pub struct ThemedMenu(Box<Style>);

impl ThemedMenu {
    pub unsafe fn new(owner: HWND, dark: bool) -> Option<Self> {
        let menu = CreatePopupMenu().ok()?;
        let palette = if dark { &DARK } else { &LIGHT };
        let scale = gdi::dpi_scale(owner);
        let style = Box::new(Style {
            menu,
            font: gdi::create_font("Segoe UI", -(12.0 * scale).round() as i32, false),
            background: gdi::solid_brush(palette.background),
            palette,
            scale,
            items: HashMap::new(),
            next_submenu_id: SUBMENU_ID_BASE,
        });
        // Paints the margins around the items.
        let info = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: style.background.0,
            ..Default::default()
        };
        let _ = SetMenuInfo(menu, &info);
        Some(Self(style))
    }

    /// `label` may carry a shortcut after `\t`, drawn right-aligned.
    pub unsafe fn item(&mut self, id: u32, label: &str, checked: bool) {
        self.0.items.insert(
            id,
            Entry {
                text: label.to_string(),
                submenu: false,
            },
        );
        let mut text: Vec<u16> = label.encode_utf16().chain([0]).collect();
        self.insert_into(
            self.0.menu,
            MENUITEMINFOW {
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_STRING | MIIM_DATA,
                wID: id,
                fState: if checked {
                    MFS_CHECKED
                } else {
                    MENU_ITEM_STATE(0)
                },
                dwTypeData: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            },
        );
    }

    /// Adds a themed submenu whose child items share this menu's style and command ID space.
    pub unsafe fn submenu(&mut self, label: &str, items: &[Option<(u32, String, bool)>]) {
        let Ok(sub) = CreatePopupMenu() else {
            return;
        };
        let bg = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: self.0.background.0,
            ..Default::default()
        };
        let _ = SetMenuInfo(sub, &bg);
        for entry in items {
            match entry {
                Some((id, item_label, checked)) => {
                    self.0.items.insert(
                        *id,
                        Entry {
                            text: item_label.clone(),
                            submenu: false,
                        },
                    );
                    let mut wide: Vec<u16> = item_label.encode_utf16().chain([0]).collect();
                    let _ = self.insert_into(
                        sub,
                        MENUITEMINFOW {
                            fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_STRING | MIIM_DATA,
                            wID: *id,
                            fState: if *checked {
                                MFS_CHECKED
                            } else {
                                MENU_ITEM_STATE(0)
                            },
                            dwTypeData: PWSTR(wide.as_mut_ptr()),
                            ..Default::default()
                        },
                    );
                }
                None => {
                    let _ = self.insert_into(
                        sub,
                        MENUITEMINFOW {
                            fMask: MIIM_FTYPE | MIIM_DATA,
                            fType: MFT_SEPARATOR,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        let sub_id = self.0.next_submenu_id;
        self.0.next_submenu_id += 1;
        self.0.items.insert(
            sub_id,
            Entry {
                text: label.to_string(),
                submenu: true,
            },
        );
        let mut wide: Vec<u16> = label.encode_utf16().chain([0]).collect();
        if !self.insert_into(
            self.0.menu,
            MENUITEMINFOW {
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_DATA,
                wID: sub_id,
                hSubMenu: sub,
                dwTypeData: PWSTR(wide.as_mut_ptr()),
                ..Default::default()
            },
        ) {
            let _ = DestroyMenu(sub);
        }
    }

    pub unsafe fn separator(&mut self) {
        self.insert_into(
            self.0.menu,
            MENUITEMINFOW {
                fMask: MIIM_FTYPE | MIIM_DATA,
                fType: MFT_SEPARATOR,
                ..Default::default()
            },
        );
    }

    unsafe fn insert_into(&mut self, target: HMENU, mut info: MENUITEMINFOW) -> bool {
        info.cbSize = size_of::<MENUITEMINFOW>() as u32;
        info.fType |= MFT_OWNERDRAW;
        info.dwItemData = &*self.0 as *const Style as usize;
        InsertMenuItemW(target, u32::MAX, true, &info).is_ok()
    }

    /// Shows the menu (modal); returns the chosen id, 0 if none.
    pub unsafe fn track(&self, owner: HWND, x: i32, y: i32, flags: TRACK_POPUP_MENU_FLAGS) -> u32 {
        struct Restore(*const Style);
        impl Drop for Restore {
            fn drop(&mut self) {
                ACTIVE_STYLE.set(self.0);
            }
        }
        let _restore = Restore(ACTIVE_STYLE.replace(&*self.0));
        TrackPopupMenu(self.0.menu, flags, x, y, Some(0), owner, None).0 as u32
    }
}

impl Drop for ThemedMenu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.0.menu);
        }
    }
}

/// `WM_MEASUREITEM` handler; false if the message isn't about a [`ThemedMenu`] item.
pub unsafe fn measure_item(lparam: LPARAM) -> bool {
    let Some(mis) = (lparam.0 as *mut MEASUREITEMSTRUCT).as_mut() else {
        return false;
    };
    let ptr = ACTIVE_STYLE.get();
    if mis.CtlType != ODT_MENU || ptr.is_null() || mis.itemData != ptr as usize {
        return false;
    }
    let style = &*ptr;
    if mis.itemID == 0 {
        mis.itemHeight = style.px(7.0) as u32;
        return true;
    }
    let text = style
        .items
        .get(&mis.itemID)
        .map(|e| e.text.clone())
        .unwrap_or_else(|| style.text(mis.itemID));
    let (label, shortcut) = text.split_once('\t').unwrap_or((&text, ""));
    let dc = GetDC(None);
    let old = SelectObject(dc, style.font.0.into());
    let extent = |s: &str| {
        let wide: Vec<u16> = s.encode_utf16().collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
        size
    };
    let size = extent(label);
    let mut width = style.px(CHECK_WIDTH + MARGIN_RIGHT) + size.cx;
    if !shortcut.is_empty() {
        width += style.px(SHORTCUT_GAP) + extent(shortcut).cx;
    }
    SelectObject(dc, old);
    ReleaseDC(None, dc);
    mis.itemWidth = width as u32;
    mis.itemHeight = (size.cy + style.px(ITEM_PADDING)) as u32;
    true
}

/// `WM_DRAWITEM` handler; false if the message isn't about a [`ThemedMenu`] item.
pub unsafe fn draw_item(lparam: LPARAM) -> bool {
    let Some(dis) = (lparam.0 as *const DRAWITEMSTRUCT).as_ref() else {
        return false;
    };
    let ptr = ACTIVE_STYLE.get();
    if dis.CtlType != ODT_MENU || ptr.is_null() || dis.itemData != ptr as usize {
        return false;
    }
    let style = &*ptr;
    let (p, dc, rc) = (style.palette, dis.hDC, dis.rcItem);
    gdi::fill(dc, rc, p.background);

    if dis.itemID == 0 {
        let top = (rc.top + rc.bottom) / 2;
        let line = RECT {
            left: rc.left + style.px(4.0),
            top,
            right: rc.right - style.px(4.0),
            bottom: top + style.px(1.0).max(1),
        };
        gdi::fill(dc, line, p.separator);
        return true;
    }

    if dis.itemState.0 & ODS_SELECTED.0 != 0 {
        let highlight = RECT {
            left: rc.left + style.px(4.0),
            top: rc.top + style.px(1.0),
            right: rc.right - style.px(4.0),
            bottom: rc.bottom - style.px(1.0),
        };
        gdi::fill(dc, highlight, p.highlight);
    }
    let font = Some(style.font.0);
    let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
    let check_right = rc.left + style.px(CHECK_WIDTH);
    if dis.itemState.0 & ODS_CHECKED.0 != 0 {
        let check = RECT {
            right: check_right,
            ..rc
        };
        gdi::text(dc, check, "\u{2713}", font, p.text, flags | DT_CENTER);
    }
    let body = RECT {
        left: check_right,
        right: rc.right - style.px(MARGIN_RIGHT),
        ..rc
    };
    let entry = style.items.get(&dis.itemID);
    let text = entry
        .map(|e| e.text.clone())
        .unwrap_or_else(|| style.text(dis.itemID));
    let is_submenu = entry.is_some_and(|e| e.submenu);
    let (label, shortcut) = text.split_once('\t').unwrap_or((&text, ""));
    gdi::text(dc, body, label, font, p.text, flags | DT_LEFT);
    gdi::text(dc, body, shortcut, font, p.text, flags | DT_RIGHT);
    if is_submenu {
        let margin = style.px(MARGIN_RIGHT);
        let arrow_x = rc.right - margin / 2;
        let cy = (rc.top + rc.bottom) / 2;
        let half_h = style.px(3.5).max(3);
        let arrow_w = style.px(4.0).max(3);
        let points = [
            POINT {
                x: arrow_x - arrow_w / 2,
                y: cy - half_h,
            },
            POINT {
                x: arrow_x + arrow_w - arrow_w / 2,
                y: cy,
            },
            POINT {
                x: arrow_x - arrow_w / 2,
                y: cy + half_h,
            },
        ];
        gdi::polygon(dc, &points, p.text);
        // Prevent Windows from drawing its system-colored arrow over ours in dark mode.
        ExcludeClipRect(dc, rc.right - margin, rc.top, rc.right, rc.bottom);
    }
    true
}
