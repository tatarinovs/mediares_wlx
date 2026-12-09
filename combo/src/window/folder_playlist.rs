use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Once};

use mediares_core::probe::MediaGroup;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, FillRect, InvalidateRect, SetBkColor, SetTextColor, DT_END_ELLIPSIS,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, PAINTSTRUCT,
};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetParent, GetWindow,
    PostMessageW, SendMessageW, SetWindowPos, ShowWindow, GWLP_USERDATA, GW_CHILD, LBN_DBLCLK,
    LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT, LBS_NOTIFY, LBS_OWNERDRAWFIXED, LB_ADDSTRING,
    LB_GETCURSEL, LB_GETTOPINDEX, LB_INITSTORAGE, LB_RESETCONTENT, LB_SETCURSEL, LB_SETITEMHEIGHT,
    LB_SETTOPINDEX, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNA, WINDOW_STYLE,
    WM_APP, WM_CAPTURECHANGED, WM_COMMAND, WM_CONTEXTMENU, WM_CTLCOLORLISTBOX, WM_DRAWITEM,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCDESTROY, WM_PAINT, WM_SETREDRAW, WS_CHILD, WS_CLIPCHILDREN,
};

use crate::gdi;
use crate::image_cache::{self, DecodeOptions, DecodedImage};
use crate::shortcut::MediaEntry;
use crate::state::ViewerState;

pub(super) const WM_FOLDER_PREVIEWS: u32 = WM_APP + 0x1B;
pub(super) const WM_FOLDER_MOUSEMOVE: u32 = WM_APP + 0x1C;
const CLASS: PCWSTR = w!("MediaresFolderPlaylist");
const VISIBLE_ROWS_LIMIT: usize = 96;

#[derive(Default)]
pub(crate) struct Panel {
    // Both HWNDs belong to the viewer. The host HWND owns its drawing data.
    host: HWND,
    list: HWND,
    width: i32,
    bounds: RECT,
    layout: Option<Layout>,
    rows: Vec<usize>,
    current: Option<usize>,
    batch: Option<Batch>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    revision: usize,
    group: MediaGroup,
    dpi: i32,
    background: u32,
    rotate: bool,
}

impl Layout {
    fn px(self, value: i32) -> i32 {
        (value * self.dpi + 48) / 96
    }

    fn photos(self) -> bool {
        self.group == MediaGroup::Photo
    }

    fn row_height(self) -> i32 {
        self.px(if self.photos() { 56 } else { 28 })
    }

    fn preview_size(self) -> (u32, u32) {
        (self.px(62) as u32, self.px(42) as u32)
    }

    fn scroll_width(self) -> i32 {
        self.px(14)
    }
}

struct Appearance {
    names: Vec<String>,
    previews: BTreeMap<usize, Option<DecodedImage>>,
    layout: Layout,
    background: gdi::Brush,
    foreground: u32,
    selected: u32,
    current: u32,
    divider: gdi::Brush,
    thumb: gdi::Brush,
    font: gdi::Font,
    current_row: Option<usize>,
    scroll_anchor: Option<i32>,
    wheel_rest: i32,
}

impl Appearance {
    unsafe fn new(layout: Layout) -> Self {
        let bg = layout.background;
        let luminance = 299 * (bg & 255) + 587 * ((bg >> 8) & 255) + 114 * (bg >> 16);
        let foreground = if luminance >= 115_000 {
            0x0018_1818
        } else {
            0x00F4_F4F4
        };
        let blend = |amount| mix(bg, foreground, amount);
        Self {
            names: Vec::new(),
            previews: BTreeMap::new(),
            layout,
            background: gdi::solid_brush(bg),
            foreground,
            selected: blend(21),
            current: blend(16),
            divider: gdi::solid_brush(blend(18)),
            thumb: gdi::solid_brush(blend(38)),
            font: gdi::create_font("Segoe UI", -layout.px(14), false),
            current_row: None,
            scroll_anchor: None,
            wheel_rest: 0,
        }
    }

    unsafe fn draw(&self, item: &DRAWITEMSTRUCT) {
        let row = item.itemID as usize;
        let rect = item.rcItem;
        let dc = item.hDC;
        let playing = self.current_row == Some(row);
        let focused_selection = ODS_SELECTED.0 | ODS_FOCUS.0;
        if item.itemState.0 & focused_selection == focused_selection {
            gdi::fill(dc, rect, self.selected);
        } else if playing {
            gdi::fill(dc, rect, self.current);
        } else {
            FillRect(dc, &rect, self.background.0);
        }
        let Some(name) = self.names.get(row) else {
            return;
        };
        let margin = self.layout.px(10);
        if playing {
            gdi::fill(
                dc,
                RECT {
                    right: rect.left + self.layout.px(3),
                    ..rect
                },
                self.foreground,
            );
        }
        let mut text = RECT {
            left: rect.left + margin,
            right: rect.right - margin,
            ..rect
        };
        if self.layout.photos() {
            let (w, h) = self.layout.preview_size();
            let top = rect.top + ((rect.bottom - rect.top) - h as i32) / 2;
            let preview = RECT {
                left: text.left,
                right: text.left + w as i32,
                top,
                bottom: top + h as i32,
            };
            if let Some(Some(image)) = self.previews.get(&row) {
                crate::image_view::draw_fitted(dc, image, preview, true);
            } else {
                gdi::fill(dc, preview, self.current);
            }
            text.left = preview.right + margin;
        }
        if text.left < text.right {
            gdi::text(
                dc,
                text,
                name,
                Some(self.font.0),
                self.foreground,
                DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }
}

fn mix(bg: u32, fg: u32, amount: u32) -> u32 {
    [0, 8, 16]
        .into_iter()
        .map(|shift| {
            let b = (bg >> shift) & 255;
            let f = (fg >> shift) & 255;
            ((b * (100 - amount) + f * amount) / 100) << shift
        })
        .sum()
}

struct Batch {
    layout: Layout,
    visible: Range<usize>,
    results: mpsc::Receiver<(usize, Option<DecodedImage>)>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        self.cancelled.store(true, Relaxed);
    }
}

impl Panel {
    pub(crate) fn width(&self) -> i32 {
        self.width
    }

    pub(super) unsafe fn sync(state: &mut ViewerState) {
        let group = state.enabled_folder_playlist_group();
        let mut area = RECT::default();
        let _ = GetClientRect(state.hwnd, &mut area);
        let dpi = (gdi::dpi_scale(state.hwnd) * 96.0).round() as i32;
        let panel = &mut state.folder_playlist;
        if let Some(media) = &state.media {
            area.bottom = media.playlist_bottom(area.bottom);
        }
        let before = panel.width;
        if let Some(group) = group.filter(|_| area.right >= 280 * dpi / 96 && area.bottom > 0) {
            let layout = Layout {
                revision: state.dir_revision,
                group,
                dpi,
                background: match group {
                    MediaGroup::Photo => state.config.photo_background,
                    MediaGroup::Audio => image_cache::BACKGROUND,
                    MediaGroup::Video => 0,
                },
                rotate: state.config.auto_rotate_exif,
            };
            panel.show(
                state.hwnd,
                area,
                layout,
                &state.dir_files,
                state.current_idx,
            );
        } else {
            panel.hide(state.hwnd);
        }
        if let Some(media) = &mut state.media {
            media.set_playlist_width(panel.width);
        } else if before != panel.width {
            if let (Some(img), Some(view)) =
                (state.image.clone(), crate::image_view::view_size(state))
            {
                crate::image_view::clamp_offset(state, &img, view);
            }
        }
    }

    unsafe fn show(
        &mut self,
        viewer: HWND,
        area: RECT,
        layout: Layout,
        entries: &[MediaEntry],
        current: usize,
    ) {
        if self.host.is_invalid() && !self.create(viewer, layout) {
            return;
        }

        let visible = self.width != 0;
        let restyled = self.layout != Some(layout);
        if restyled {
            if let Some(batch) = &self.batch {
                batch.cancelled.store(true, Relaxed);
            }
            if visible {
                SendMessageW(self.list, WM_SETREDRAW, Some(WPARAM(0)), None);
            }
            let rebuild = self
                .layout
                .is_none_or(|old| old.revision != layout.revision || old.group != layout.group);
            let mut style = Appearance::new(layout);
            if rebuild {
                SendMessageW(self.list, LB_RESETCONTENT, None, None);
                self.rows.clear();
                let count = entries
                    .iter()
                    .filter(|entry| entry.group() == Some(layout.group))
                    .count();
                SendMessageW(
                    self.list,
                    LB_INITSTORAGE,
                    Some(WPARAM(count)),
                    Some(LPARAM(0)),
                );
                for (idx, entry) in entries.iter().enumerate() {
                    if entry.group() != Some(layout.group) {
                        continue;
                    }
                    let name = entry.source().file_name().unwrap_or_default();
                    let wide = HSTRING::from(name);
                    if SendMessageW(
                        self.list,
                        LB_ADDSTRING,
                        None,
                        Some(LPARAM(wide.as_ptr() as isize)),
                    )
                    .0 >= 0
                    {
                        self.rows.push(idx);
                        style.names.push(name.to_string_lossy().into_owned());
                    }
                }
            }
            if let Some(target) = appearance(self.host) {
                if !rebuild {
                    style.names = std::mem::take(&mut target.names);
                }
                *target = style;
            }
            self.layout = Some(layout);
            self.current = None;
            SendMessageW(
                self.list,
                LB_SETITEMHEIGHT,
                Some(WPARAM(0)),
                Some(LPARAM(layout.row_height() as isize)),
            );
            if visible {
                SendMessageW(self.list, WM_SETREDRAW, Some(WPARAM(1)), None);
            }
        }
        let width = (area.right / 3).clamp(layout.px(135), layout.px(340));
        let bounds = RECT {
            left: area.right - width,
            right: area.right,
            top: 0,
            bottom: area.bottom,
        };
        if self.bounds != bounds || !visible || restyled {
            let _ = SetWindowPos(
                self.list,
                None,
                1,
                0,
                width - 1 - layout.scroll_width(),
                area.bottom,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            let _ = SetWindowPos(
                self.host,
                None,
                bounds.left,
                0,
                width,
                area.bottom,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            );
            self.bounds = bounds;
            self.width = width;
        }
        if self.current != Some(current) || !visible {
            let row = self.rows.binary_search(&current).ok();
            if let Some(style) = appearance(self.host) {
                style.current_row = row;
            }
            SendMessageW(
                self.list,
                LB_SETCURSEL,
                Some(WPARAM(row.unwrap_or(usize::MAX))),
                None,
            );
            self.current = Some(current);
            let _ = InvalidateRect(Some(self.host), None, false);
            let _ = InvalidateRect(Some(self.list), None, true);
        }
        self.previews(viewer, entries);
    }

    unsafe fn hide(&mut self, viewer: HWND) {
        if self.width == 0 {
            return;
        }
        self.width = 0;
        if GetFocus() == self.list {
            let _ = SetFocus(Some(viewer));
        }
        let _ = ShowWindow(self.host, SW_HIDE);
        if let Some(batch) = &self.batch {
            batch.cancelled.store(true, Relaxed);
        }
    }

    unsafe fn create(&mut self, viewer: HWND, layout: Layout) -> bool {
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| unsafe {
            gdi::register_class(
                CLASS,
                Some(host_proc),
                Default::default(),
                Default::default(),
            );
        });
        let Ok(host) = CreateWindowExW(
            Default::default(),
            CLASS,
            None,
            WS_CHILD | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            Some(viewer),
            None,
            Some(super::module()),
            None,
        ) else {
            return false;
        };
        let style = Box::new(Appearance::new(layout));
        crate::set_window_long_ptr(host, GWLP_USERDATA, Box::into_raw(style) as isize);
        let Ok(list) = CreateWindowExW(
            Default::default(),
            w!("LISTBOX"),
            None,
            WS_CHILD
                | WINDOW_STYLE(
                    (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS)
                        as u32,
                ),
            0,
            0,
            0,
            0,
            Some(host),
            None,
            Some(super::module()),
            None,
        ) else {
            let _ = DestroyWindow(host);
            return false;
        };
        if !SetWindowSubclass(list, Some(list_proc), 0, viewer.0 as usize).as_bool() {
            let _ = DestroyWindow(host);
            return false;
        }
        let _ = ShowWindow(list, SW_SHOWNA);
        self.host = host;
        self.list = list;
        true
    }

    pub(super) fn owns(&self, hwnd: HWND) -> bool {
        self.width != 0 && (self.list == hwnd || self.host == hwnd)
    }

    pub(super) unsafe fn toggle_focus(&self, viewer: HWND, repeat: bool) -> bool {
        if self.width == 0 {
            return false;
        }
        if !repeat {
            let target = if GetFocus() == self.list {
                viewer
            } else {
                self.list
            };
            let _ = SetFocus(Some(target));
        }
        true
    }

    pub(super) unsafe fn scroll_at(&self, x: i32, y: i32, wp: WPARAM, lp: LPARAM) -> bool {
        if self.width == 0 || !gdi::contains(&self.bounds, x, y) {
            return false;
        }
        SendMessageW(self.list, WM_MOUSEWHEEL, Some(wp), Some(lp));
        true
    }

    pub(super) unsafe fn activated(&self, wparam: WPARAM, lparam: LPARAM) -> Option<usize> {
        if self.width == 0
            || self.list.0 as isize != lparam.0
            || (wparam.0 >> 16) != LBN_DBLCLK as usize
        {
            return None;
        }
        self.selected_entry()
    }

    pub(super) unsafe fn selected_entry(&self) -> Option<usize> {
        if self.width == 0 {
            return None;
        }
        let row = SendMessageW(self.list, LB_GETCURSEL, None, None).0;
        self.rows.get(row as usize).copied()
    }

    pub(super) unsafe fn select_entry(&self, index: usize) {
        if self.width > 0 {
            if let Ok(row) = self.rows.binary_search(&index) {
                SendMessageW(self.list, LB_SETCURSEL, Some(WPARAM(row)), None);
                let _ = InvalidateRect(Some(self.list), None, false);
            }
        }
    }

    pub(super) unsafe fn preview_ready(state: &mut ViewerState, list: HWND) {
        let panel = &mut state.folder_playlist;
        if list == panel.list {
            panel.previews(state.hwnd, &state.dir_files);
        }
    }

    unsafe fn previews(&mut self, viewer: HWND, entries: &[MediaEntry]) {
        let layout = self
            .layout
            .filter(|layout| layout.photos() && self.width > 0);
        let visible = if let Some(layout) = layout {
            let top = SendMessageW(self.list, LB_GETTOPINDEX, None, None).0.max(0) as usize;
            let count = (self.bounds.bottom / layout.row_height() + 1) as usize;
            top..(top + count.min(VISIBLE_ROWS_LIMIT)).min(self.rows.len())
        } else {
            0..0
        };

        // Take finished images even while another part of the batch is still decoding.
        if let Some(batch) = &self.batch {
            let keep = layout == Some(batch.layout) && !batch.cancelled.load(Relaxed);
            let mut changed = false;
            let finished = loop {
                match batch.results.try_recv() {
                    Ok((row, preview)) if keep => {
                        if let Some(style) = appearance(self.host) {
                            style.previews.insert(row, preview);
                            changed |= visible.contains(&row);
                        }
                    }
                    Ok(_) => {}
                    Err(err) => break err == mpsc::TryRecvError::Disconnected,
                }
            };
            if changed {
                let _ = InvalidateRect(Some(self.list), None, false);
            }
            if finished {
                self.batch = None;
            } else {
                if visible.is_empty()
                    || visible.end <= batch.visible.start
                    || visible.start >= batch.visible.end
                {
                    batch.cancelled.store(true, Relaxed);
                }
                return;
            }
        }

        let Some(layout) = layout else { return };
        let Some(style) = appearance(self.host) else {
            return;
        };
        let nearby =
            visible.start.saturating_sub(VISIBLE_ROWS_LIMIT)..visible.end + VISIBLE_ROWS_LIMIT;
        style.previews.retain(|row, _| nearby.contains(row));
        let wanted = visible
            .clone()
            .filter(|row| !style.previews.contains_key(row))
            .map(|row| {
                let entry = &entries[self.rows[row]];
                (row, entry.kind, entry.target.clone())
            })
            .collect::<Vec<_>>();
        if wanted.is_empty() {
            return;
        }
        let (sender, results) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let viewer = viewer.0 as usize;
        let list = self.list.0 as usize;
        let options = DecodeOptions {
            fit: Some(layout.preview_size()),
            background: layout.background,
            auto_rotate: layout.rotate,
            checkerboard: false,
            page: 0,
        };
        let worker = std::thread::Builder::new()
            .name("mediares-folder-previews".into())
            .spawn(move || {
                let notify = || unsafe {
                    let _ = PostMessageW(
                        Some(HWND(viewer as *mut _)),
                        WM_FOLDER_PREVIEWS,
                        WPARAM(list),
                        LPARAM(0),
                    );
                };
                for (row, kind, path) in wanted {
                    if stop.load(Relaxed) {
                        break;
                    }
                    let preview = std::panic::catch_unwind(|| {
                        image_cache::decode(&path, kind, options, &|| stop.load(Relaxed))
                    })
                    .ok()
                    .flatten();
                    if stop.load(Relaxed) || sender.send((row, preview)).is_err() {
                        break;
                    }
                    notify();
                }
                drop(sender);
                notify();
            });
        if worker.is_ok() {
            self.batch = Some(Batch {
                layout,
                visible,
                results,
                cancelled,
            });
        }
    }
}

// Access only while handling a message on the UI thread, without calls that could destroy the HWND.
unsafe fn appearance<'a>(host: HWND) -> Option<&'a mut Appearance> {
    (crate::get_window_long_ptr(host, GWLP_USERDATA) as *mut Appearance).as_mut()
}

// Keep the listbox's keyboard navigation and selection. Paint its scroll strip in the same
// palette as the rows, independently of the theme of the host application's native controls.
struct Scroll {
    track: RECT,
    thumb: RECT,
    list: HWND,
    max_top: i32,
}

impl Scroll {
    unsafe fn for_host(host: HWND) -> Option<Self> {
        let style = appearance(host)?;
        let (layout, count) = (style.layout, style.names.len() as i32);
        let list = GetWindow(host, GW_CHILD).ok()?;
        let mut area = RECT::default();
        GetClientRect(host, &mut area).ok()?;
        let page = (area.bottom / layout.row_height()).max(1);
        if count <= page || area.bottom <= layout.px(12) {
            return None;
        }
        let max_top = count - page;
        let track = RECT {
            left: area.right - layout.scroll_width() + layout.px(4),
            right: area.right - layout.px(4),
            top: layout.px(5),
            bottom: area.bottom - layout.px(5),
        };
        let height = track.bottom - track.top;
        let thumb_height = ((i64::from(height) * i64::from(page) / i64::from(count)) as i32)
            .clamp(layout.px(20).min(height), height);
        let index = SendMessageW(list, LB_GETTOPINDEX, None, None).0 as i64;
        let travel = i64::from(height - thumb_height);
        let top = track.top + (travel * index / i64::from(max_top)) as i32;
        let thumb = RECT {
            top,
            bottom: top + thumb_height,
            ..track
        };
        Some(Self {
            track,
            thumb,
            list,
            max_top,
        })
    }

    fn thumb_height(&self) -> i32 {
        self.thumb.bottom - self.thumb.top
    }

    unsafe fn drag(&self, y: i32, anchor: i32) {
        let travel = self.track.bottom - self.track.top - self.thumb_height();
        if travel > 0 {
            let top = (y - anchor - self.track.top).clamp(0, travel);
            let index = i64::from(top) * i64::from(self.max_top) / i64::from(travel);
            SendMessageW(
                self.list,
                LB_SETTOPINDEX,
                Some(WPARAM(index as usize)),
                None,
            );
        }
    }
}

unsafe fn scroll_wheel(list: HWND, wp: WPARAM) {
    let Some(host) = GetParent(list).ok() else {
        return;
    };
    let Some(scroll) = Scroll::for_host(host) else {
        return;
    };
    let Some(style) = appearance(host) else {
        return;
    };
    let delta = (wp.0 >> 16) as i16;
    let steps = super::wheel_notches(&mut style.wheel_rest, delta);
    if steps != 0 {
        let top = SendMessageW(list, LB_GETTOPINDEX, None, None).0 as i32;
        let next = (top - steps * 3).clamp(0, scroll.max_top);
        SendMessageW(list, LB_SETTOPINDEX, Some(WPARAM(next as usize)), None);
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    mediares_core::ffi::guard(LRESULT(0), || unsafe {
        match msg {
            WM_DRAWITEM => {
                if let (Some(item), Some(style)) =
                    ((lp.0 as *const DRAWITEMSTRUCT).as_ref(), appearance(hwnd))
                {
                    style.draw(item);
                    return LRESULT(1);
                }
            }
            WM_CTLCOLORLISTBOX => {
                if let Some(style) = appearance(hwnd) {
                    let dc = windows::Win32::Graphics::Gdi::HDC(wp.0 as *mut _);
                    SetBkColor(dc, COLORREF(style.layout.background));
                    SetTextColor(dc, COLORREF(style.foreground));
                    return LRESULT(style.background.0 .0 as isize);
                }
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let scroll = Scroll::for_host(hwnd);
                if let Some(style) = appearance(hwnd) {
                    FillRect(dc, &ps.rcPaint, style.background.0);
                    FillRect(
                        dc,
                        &RECT {
                            left: 0,
                            right: 1,
                            ..ps.rcPaint
                        },
                        style.divider.0,
                    );
                    if let Some(scroll) = scroll {
                        FillRect(dc, &scroll.thumb, style.thumb.0);
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                if let Some(scroll) = Scroll::for_host(hwnd) {
                    let pt = crate::image_view::point_from_lparam(lp.0);
                    if pt.x > 0 {
                        let anchor = if (scroll.thumb.top..scroll.thumb.bottom).contains(&pt.y) {
                            pt.y - scroll.thumb.top
                        } else {
                            scroll.thumb_height() / 2
                        };
                        if let Some(style) = appearance(hwnd) {
                            style.scroll_anchor = Some(anchor);
                        }
                        SetCapture(hwnd);
                        scroll.drag(pt.y, anchor);
                    }
                }
            }
            WM_MOUSEMOVE => {
                let anchor = appearance(hwnd).and_then(|style| style.scroll_anchor);
                if let (Some(anchor), Some(scroll)) = (anchor, Scroll::for_host(hwnd)) {
                    scroll.drag(crate::image_view::point_from_lparam(lp.0).y, anchor);
                }
            }
            WM_LBUTTONUP if appearance(hwnd).is_some_and(|style| style.scroll_anchor.is_some()) => {
                let _ = ReleaseCapture();
            }
            WM_CAPTURECHANGED => {
                if let Some(style) = appearance(hwnd) {
                    style.scroll_anchor = None;
                }
            }
            WM_MOUSEWHEEL => {
                if let Ok(list) = GetWindow(hwnd, GW_CHILD) {
                    scroll_wheel(list, wp);
                }
                return LRESULT(0);
            }
            WM_COMMAND if (wp.0 >> 16) != LBN_DBLCLK as usize => return LRESULT(0),
            WM_COMMAND | WM_CONTEXTMENU => {
                if let Ok(viewer) = GetParent(hwnd) {
                    let _ = PostMessageW(Some(viewer), msg, wp, lp);
                }
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let data = crate::set_window_long_ptr(hwnd, GWLP_USERDATA, 0) as *mut Appearance;
                if !data.is_null() {
                    drop(Box::from_raw(data));
                }
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    })
}

unsafe extern "system" fn list_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    viewer: usize,
) -> LRESULT {
    let viewer = HWND(viewer as *mut _);
    match (msg, wp.0) {
        (WM_KEYDOWN, key @ (0x2E | 0x26 | 0x28)) if key == 0x2E || super::ctrl_down() => {
            use super::Command::*;
            let cmd = match key {
                0x26 => MoveAudioQueueUp,
                0x28 => MoveAudioQueueDown,
                _ => RemoveFromAudioQueue,
            };
            let _ = PostMessageW(
                Some(viewer),
                super::WM_OVERLAY_COMMAND,
                WPARAM(cmd as usize),
                LPARAM(0),
            );
            return LRESULT(0);
        }
        (WM_KEYDOWN, 0x0D) => {
            if lp.0 & (1 << 30) == 0 {
                let _ = PostMessageW(
                    Some(viewer),
                    WM_COMMAND,
                    WPARAM((LBN_DBLCLK as usize) << 16),
                    LPARAM(hwnd.0 as isize),
                );
            }
            return LRESULT(0);
        }
        (WM_KEYDOWN, 0x1B) => {
            let _ = SetFocus(Some(viewer));
            let _ = PostMessageW(Some(viewer), msg, wp, lp);
            return LRESULT(0);
        }
        (WM_KEYDOWN, key @ (0x09 | 0x4C))
            if (key == 0x09 && !super::ctrl_down())
                || (key == 0x4C && super::ctrl_down() && !super::shift_down()) =>
        {
            let _ = PostMessageW(
                Some(viewer),
                super::navigation_keys::WM_PLAYLIST_KEY,
                wp,
                lp,
            );
            return LRESULT(0);
        }
        (WM_PAINT, _) => {
            let result = DefSubclassProc(hwnd, msg, wp, lp);
            if let Ok(host) = GetParent(hwnd) {
                let _ = InvalidateRect(Some(host), None, false);
            }
            let _ = PostMessageW(
                Some(viewer),
                WM_FOLDER_PREVIEWS,
                WPARAM(hwnd.0 as usize),
                LPARAM(0),
            );
            return result;
        }
        (WM_MOUSEWHEEL, _) => {
            scroll_wheel(hwnd, wp);
            return LRESULT(0);
        }
        (WM_MOUSEMOVE, _) => {
            let _ = PostMessageW(
                Some(viewer),
                WM_FOLDER_MOUSEMOVE,
                WPARAM(hwnd.0 as usize),
                LPARAM(0),
            );
        }
        (WM_NCDESTROY, _) => {
            let _ = RemoveWindowSubclass(hwnd, Some(list_proc), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}
