//! Modal settings dialog for the viewer configuration.

use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::Mutex;

mod controls;
use controls::build_controls;

use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, DeleteObject, DrawFocusRect, EndPaint, FrameRect, InvalidateRect,
    MapWindowPoints, Polyline, SelectObject, SetBkColor, SetBkMode, SetTextColor, DT_CENTER,
    DT_LEFT, DT_SINGLELINE, DT_VCENTER, HDC, HFONT, OPAQUE, PAINTSTRUCT, PS_SOLID,
};
use windows::Win32::UI::Controls::Dialogs::{
    ChooseColorW, CommDlgExtendedError, GetOpenFileNameW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW,
    FNERR_INVALIDFILENAME, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{
    EnableThemeDialogTexture, InitCommonControlsEx, CDDS_PREPAINT, CDIS_DISABLED, CDIS_FOCUS,
    CDRF_DODEFAULT, CDRF_SKIPDEFAULT, DRAWITEMSTRUCT, ICC_BAR_CLASSES, ICC_TAB_CLASSES,
    INITCOMMONCONTROLSEX, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW, ODS_DISABLED, ODS_FOCUS,
    ODS_SELECTED, TCIF_TEXT, TCITEMW, TCM_ADJUSTRECT, TCM_GETCURSEL, TCM_GETITEMCOUNT,
    TCM_GETITEMRECT, TCM_GETITEMW, TCM_INSERTITEMW, TCM_SETCURSEL, TCN_SELCHANGE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, IsWindowEnabled, SetFocus,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateDialogIndirectParamW, DefWindowProcW, GetClassNameW, GetClientRect,
    GetDlgCtrlID, GetDlgItem, GetParent, GetWindowLongW, GetWindowRect, IsWindowVisible,
    LoadCursorW, MessageBoxW, SendMessageW, SetCursor, SetWindowPos, SetWindowTextW, ShowWindow,
    BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_CHECKBOX, CBN_SELCHANGE, CB_GETCURSEL,
    CB_SETCURSEL, DLGTEMPLATE, DS_CONTROL, EN_CHANGE, GWLP_ID, GWLP_USERDATA, GWL_STYLE, IDCANCEL,
    IDC_HAND, IDOK, IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING,
    MB_OK, MB_YESNO, STN_CLICKED, SWP_NOACTIVATE, SW_HIDE, SW_SHOWNA, WINDOW_LONG_PTR_INDEX,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
    WM_DRAWITEM, WM_ERASEBKGND, WM_GETFONT, WM_NCDESTROY, WM_NOTIFY, WM_PAINT, WM_SETCURSOR, WM_SETFONT,
    WNDPROC, WS_CHILD,
};

use crate::config::{OsdMode, ViewerConfig};
use crate::dialog::{self, ES_AUTOHSCROLL, SS_LEFT};
use crate::file_actions::{show_error, split_command};
use crate::gdi::{self, Brush, Font};
use crate::i18n::{n, tr, LangSetting};
use crate::playlist::PlaybackMode;
use crate::snapshot::PictureFormat;
use crate::tc_register::{DetectSync, Registration};
use crate::{module, osd_template, osd_template_dialog};

const CLASS_NAME: PCWSTR = w!("MediaresSettingsDialogClass");

const IDC_START_FULLSCREEN: i32 = 101;
const IDC_AUTO_ROTATE_EXIF: i32 = 102;
const IDC_LOUPE_SCALE: i32 = 103;
const IDC_SHOW_OSD: i32 = 104;
const IDC_FONT_SIZE: i32 = 105;
const IDC_COLOR_PREVIEW: i32 = 107;
const IDC_PLAYBACK_MODE: i32 = 109;
const IDC_SHUFFLE: i32 = 110;
const IDC_OVERLAY_PHOTO: i32 = 111;
const IDC_OVERLAY_VIDEO: i32 = 112;
const IDC_OVERLAY_AUTOHIDE: i32 = 113;
const IDC_SLIDESHOW: i32 = 114;
const IDC_CHOOSE_BACKGROUND: i32 = 115;
const IDC_BACKGROUND_PREVIEW: i32 = 116;
const IDC_CONFIRM_DELETE: i32 = 117;
const IDC_RESUME_VIDEO: i32 = 118;
const IDC_PHOTO_EDITOR: i32 = 119;
const IDC_BROWSE_PHOTO_EDITOR: i32 = 120;
const IDC_VIDEO_EDITOR: i32 = 121;
const IDC_BROWSE_VIDEO_EDITOR: i32 = 122;
const IDC_AUDIO_EDITOR: i32 = 123;
const IDC_BROWSE_AUDIO_EDITOR: i32 = 124;
const IDC_REGISTER_WDX: i32 = 125;
const IDC_PHOTO_OSD: i32 = 126;
const IDC_VIDEO_OSD: i32 = 127;
const IDC_NO_UPSCALE: i32 = 128;
const IDC_LANGUAGE: i32 = 129;
const IDC_FRAME_FORMAT: i32 = 130;
const IDC_SMOOTH_ZOOM: i32 = 131;
const IDC_SEEK_STEP: i32 = 132;
const IDC_KEEP_ZOOM: i32 = 133;
const IDC_SKIP_RAW_TWINS: i32 = 134;
const IDC_REPLAY_GAIN: i32 = 135;
const IDC_TABS: i32 = 136;
const IDC_OSD_FONT_FAMILY: i32 = 137;
const IDC_WHEEL_ZOOM: i32 = 138;
const IDC_SEEK_PREVIEW: i32 = 139;
const IDC_RESUME_THRESHOLD: i32 = 141;
const IDC_CONTACT_COLUMNS: i32 = 142;
const IDC_CONTACT_ROWS: i32 = 143;
const IDC_SEPARATE_MEDIA_TYPES: i32 = 144;
const IDC_UPDATE_DETECT: i32 = 145;
const IDC_CHECKERBOARD: i32 = 146;
const IDC_AUDIO_COVER_PLACEHOLDER: i32 = 148;
const IDC_PLAYLIST_THUMBNAIL_HEIGHT: i32 = 149;
const IDC_APPLY: i32 = 151;
const IDC_DEFAULTS: i32 = 152;
const IDC_CLEAR_PHOTO_EDITOR: i32 = 153;
const IDC_CLEAR_VIDEO_EDITOR: i32 = 154;
const IDC_CLEAR_AUDIO_EDITOR: i32 = 155;
const IDC_RESUME_SUFFIX: i32 = 156;
const IDC_DIVIDER: i32 = 157;
const IDC_SECTION_TITLE: i32 = 158;
const IDC_MPV_CONFIG: i32 = 159;
const IDC_CLEAR_MPV_CONFIG: i32 = 160;
const IDC_BROWSE_MPV_CONFIG: i32 = 161;
const IDC_PHOTO_STATUS_BAR: i32 = 162;
const IDC_PHOTO_STATUS_BAR_TEMPLATE: i32 = 163;
const IDC_VIDEO_STATUS_BAR: i32 = 164;
const IDC_AUDIO_STATUS_BAR: i32 = 165;
const IDC_VIDEO_STATUS_BAR_TEMPLATE: i32 = 166;
const IDC_AUDIO_STATUS_BAR_TEMPLATE: i32 = 167;

const PAGE_COUNT: usize = 4;
const PAGE_TITLES: [&str; PAGE_COUNT] =
    [n("Photo"), n("Video and audio"), n("Display"), n("General")];
/// The page the dialog opens at: the one last looked at in this session.
static LAST_PAGE: AtomicUsize = AtomicUsize::new(0);
/// Original window procedure of `SysTabControl32` when subclassed for dark mode.
static ORIG_TAB_PROC: AtomicIsize = AtomicIsize::new(0);
/// Each page is a child dialog holding its controls, laid over the tab strip's pane.
type Pages = [HWND; PAGE_COUNT];
/// Control id of page `i` in the dialog: `PAGE_ID + i`.
const PAGE_ID: i32 = 200;

/// `ETDT_ENABLETAB`: the page draws the themed tab pane under its controls, as a property sheet.
const ETDT_ENABLETAB: u32 = 6;
const DWLP_MSGRESULT_IDX: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(0);

/// Layout grid at 96 DPI (client size `488 × 490`).
const CLIENT_W: i32 = 488;
const CLIENT_H: i32 = 490;
const SECTION_X: i32 = 24;
const SECTION_W: i32 = 440;
const GROUPED: i32 = 24;
const FIELD: i32 = 210;
const GROUPED_W: i32 = 440;
const ROW: i32 = 26;
const SECTION_HEADER: i32 = 26;
const SECTION_GAP: i32 = 14;
const PAGE_TOP: i32 = 42;
const ROW_HEIGHT: i32 = 22;
const COMBO_HEIGHT: i32 = 160;
const BUTTON_HEIGHT: i32 = 24;

/// Dark mode colors (Win32 COLORREF: 0x00BBGGRR), active only when TC's `DarkMode` enables it.
const DARK_DIALOG: u32 = 0x0020_2020;
const DARK_PAGE: u32 = 0x0026_2626;
const DARK_TAB_INACTIVE: u32 = 0x002C_2C2C;
const DARK_EDIT: u32 = 0x002D_2D2D;
const DARK_DIVIDER: u32 = 0x003D_3D3D;
const DARK_BORDER: u32 = 0x0046_4646;
const DARK_BORDER_MUTED: u32 = 0x0036_3636;
const DARK_ACCENT: u32 = 0x00FF_C24C; // #4CC2FF
const DARK_CHECK_FILL: u32 = 0x00D4_7800; // #0078D4
const DARK_TEXT: u32 = 0x00F0_F0F0;
const DARK_TEXT_MUTED: u32 = 0x00B8_B8B8;
const DARK_TEXT_DISABLED: u32 = 0x0080_8080;

/// `EM_SETCUEBANNER`: grey hint text in an empty edit box.
const EM_SETCUEBANNER: u32 = 0x1501;

const BST_UNCHECKED: usize = 0;
const BST_CHECKED: usize = 1;
const SS_CENTER: u32 = 0x0001;
const SS_ETCHEDHORZ: u32 = 0x0010;
const SS_NOTIFY: u32 = 0x0100;
const SS_SUNKEN: u32 = 0x1000;

const LOUPE_SCALES: &[f32] = &[1.0, 1.5, 2.0, 2.5, 3.0];
const FONT_SIZES: &[i32] = &[10, 12, 14, 16, 18, 20, 24, 28, 32];
const SLIDESHOW_SECONDS: &[u32] = &[2, 3, 4, 5, 7, 10, 15, 30, 60];
const SEEK_STEPS: &[u32] = &[2, 3, 5, 10, 15, 20, 30, 60];
/// Minutes, as seconds.
const RESUME_THRESHOLDS: &[u32] = &[60, 120, 180, 300, 600, 900, 1800];
const GRID_SIZES: &[u32] = &[2, 3, 4, 5, 6, 8];
const FALLBACK_FONT_FAMILIES: &[&str] = &[
    "Segoe UI",
    "Segoe UI Light",
    "Segoe UI Semibold",
    "Tahoma",
    "Verdana",
    "Arial",
    "Calibri",
    "Consolas",
    "Georgia",
    "Times New Roman",
];

/// Custom colors of the color picker, kept for the session; `None` until first used.
static CUSTOM_COLORS: Mutex<Option<[COLORREF; 16]>> = Mutex::new(None);

/// Offered in the picker's custom colors: black, the default dark, grays, white.
const PRESET_COLORS: [u32; 6] = [
    0x0000_0000,
    0x0018_1818,
    0x0040_4040,
    0x0080_8080,
    0x00C0_C0C0,
    0x00FF_FFFF,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectStatus {
    Available,
    UpToDate,
    IniNotFound,
}

impl DetectStatus {
    fn from_probe(sync: Option<&DetectSync>) -> Self {
        match sync {
            None => Self::IniNotFound,
            Some(s) if s.needs_update() => Self::Available,
            Some(_) => Self::UpToDate,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Available => tr("Update detect string"),
            Self::UpToDate => tr("Detect string is up to date"),
            Self::IniNotFound => tr("wincmd.ini not found"),
        }
    }
}

unsafe fn call_apply<F: FnMut(&ViewerConfig)>(ptr: *mut (), cfg: &ViewerConfig) {
    (&mut *(ptr as *mut F))(cfg);
}

struct Context {
    /// Currently applied settings (starts as `current`, updated on Apply).
    applied: std::cell::RefCell<ViewerConfig>,
    config: std::cell::RefCell<ViewerConfig>,
    color: Cell<u32>,
    background: Cell<u32>,
    loupe_scales: Vec<f32>,
    font_sizes: Vec<i32>,
    slideshow_seconds: Vec<u32>,
    playlist_thumbnail_heights: Vec<i32>,
    seek_steps: Vec<u32>,
    resume_thresholds: Vec<u32>,
    grid_columns: Vec<u32>,
    grid_rows: Vec<u32>,
    font_families: Vec<String>,
    /// Fills both previews: the background swatch and the OSD "Aa" (shown on that background).
    background_brush: std::cell::RefCell<Brush>,
    preview_font: std::cell::RefCell<Font>,
    /// Read from `wincmd.ini` on every opening: TC or the user may have changed the plugin list.
    registration: std::cell::RefCell<Option<Registration>>,
    detect_status: Cell<DetectStatus>,
    dark_mode: bool,
    dark_dialog_brush: Brush,
    dark_page_brush: Brush,
    dark_edit_brush: Brush,
    dark_divider_brush: Brush,
    dark_border_brush: Brush,
    dark_border_muted_brush: Brush,
    pages: Pages,
    apply_ptr: *mut (),
    apply_fn: unsafe fn(*mut (), &ViewerConfig),
    result: std::cell::RefCell<Option<ViewerConfig>>,
}

/// Shows the dialog; invokes `on_apply` whenever the user clicks Apply or OK with changes, and
/// returns the last applied configuration if any changes were applied.
pub unsafe fn show<F: FnMut(&ViewerConfig)>(
    owner: HWND,
    current: &ViewerConfig,
    mut on_apply: F,
) -> Option<ViewerConfig> {
    let controls = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_TAB_CLASSES | ICC_BAR_CLASSES,
    };
    let _ = InitCommonControlsEx(&controls);
    dialog::register_class(CLASS_NAME, Some(wnd_proc));
    let dlg = dialog::create_frame_client(
        owner,
        CLASS_NAME,
        tr("Mediares Settings"),
        CLIENT_W,
        CLIENT_H,
    )?;

    let dark_mode = dialog::tc_dark_mode();
    dialog::apply_dark_titlebar(dlg, dark_mode);

    let detect = DetectSync::find();
    let detect_status = DetectStatus::from_probe(detect.as_ref());
    let apply_ptr = (&mut on_apply as *mut _) as *mut ();

    let ctx = Box::into_raw(Box::new(Context {
        applied: std::cell::RefCell::new(current.clone()),
        config: std::cell::RefCell::new(current.clone()),
        color: Cell::new(current.osd_font_color),
        background: Cell::new(current.photo_background),
        loupe_scales: with_current(LOUPE_SCALES, current.loupe_scale, |a, b| {
            (a - b).abs() < 0.05
        }),
        font_sizes: with_current(FONT_SIZES, current.osd_font_size, |a, b| a == b),
        slideshow_seconds: with_current(SLIDESHOW_SECONDS, current.slideshow_seconds, |a, b| {
            a == b
        }),
        playlist_thumbnail_heights: with_current(
            crate::config::PLAYLIST_THUMBNAIL_HEIGHTS,
            current.playlist_thumbnail_height,
            |a, b| a == b,
        ),
        seek_steps: with_current(SEEK_STEPS, current.seek_step_sec, |a, b| a == b),
        resume_thresholds: with_current(RESUME_THRESHOLDS, current.resume_threshold_sec, |a, b| {
            a == b
        }),
        grid_columns: with_current(GRID_SIZES, current.contact_sheet_columns, |a, b| a == b),
        grid_rows: with_current(GRID_SIZES, current.contact_sheet_rows, |a, b| a == b),
        font_families: {
            let installed = gdi::installed_fonts();
            if installed.is_empty() {
                with_current_str(FALLBACK_FONT_FAMILIES, &current.osd_font_name)
            } else {
                with_current_str(&installed, &current.osd_font_name)
            }
        },
        background_brush: std::cell::RefCell::new(gdi::solid_brush(current.photo_background)),
        preview_font: std::cell::RefCell::new(dialog::font(dlg, &current.osd_font_name, -14)),
        registration: std::cell::RefCell::new(Registration::find()),
        detect_status: Cell::new(detect_status),
        dark_mode,
        dark_dialog_brush: gdi::solid_brush(DARK_DIALOG),
        dark_page_brush: gdi::solid_brush(DARK_PAGE),
        dark_edit_brush: gdi::solid_brush(DARK_EDIT),
        dark_divider_brush: gdi::solid_brush(DARK_DIVIDER),
        dark_border_brush: gdi::solid_brush(DARK_BORDER),
        dark_border_muted_brush: gdi::solid_brush(DARK_BORDER_MUTED),
        pages: Pages::default(),
        apply_ptr,
        apply_fn: call_apply::<F>,
        result: std::cell::RefCell::default(),
    }));
    let font = dialog::font(dlg, "Segoe UI", -12);
    let bold_font = gdi::create_font("Segoe UI Semibold", dialog::px(dlg, -12), false);
    let (tabs, pages) = build_controls(dlg, &*ctx, font.0, bold_font.0);
    (*ctx).pages = pages;
    crate::set_window_long_ptr(dlg, GWLP_USERDATA, ctx as isize);
    sync_control_states(dlg, &*ctx);
    show_page(
        dlg,
        &*ctx,
        LAST_PAGE.load(Ordering::Relaxed).min(PAGE_COUNT - 1),
    );
    dialog::run_modal(dlg, tabs);

    // `bold_font` and `font` stay alive until after `run_modal` returns and `dlg` is destroyed.
    drop(bold_font);
    drop(font);
    Box::from_raw(ctx).result.into_inner()
}

/// Standard options plus the configured value if it isn't one of them (e.g. edited in the INI).
fn with_current<T: Copy + PartialOrd>(
    standard: &[T],
    current: T,
    same: impl Fn(T, T) -> bool,
) -> Vec<T> {
    let mut options = standard.to_vec();
    if !options.iter().any(|&o| same(o, current)) {
        options.push(current);
        options.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    }
    options
}

/// Like [`with_current`], for the font family combo: a name not in `standard` (set in the INI by
/// hand) is kept, compared case-insensitively.
fn with_current_str<S: AsRef<str>>(standard: &[S], current: &str) -> Vec<String> {
    let mut options: Vec<String> = standard
        .iter()
        .map(|s| s.as_ref().to_string())
        .collect();
    if !current.trim().is_empty() && !options.iter().any(|o| o.eq_ignore_ascii_case(current)) {
        options.push(current.to_string());
    }
    options
}

/// Empty child dialogs over the pane of `tabs`. In light mode, `ETDT_ENABLETAB` paints the themed
/// tab background; in dark mode, `page_proc` paints [`DARK_PAGE`]. Returns the pages and their
/// top-left corner in 96 DPI dialog coordinates.
unsafe fn create_pages(dlg: HWND, tabs: HWND, dark_mode: bool) -> (Pages, (i32, i32)) {
    let mut pane = RECT::default();
    let _ = GetWindowRect(tabs, &mut pane);
    let corners = std::slice::from_raw_parts_mut(&mut pane as *mut RECT as *mut _, 2);
    MapWindowPoints(None, Some(dlg), corners);
    SendMessageW(
        tabs,
        TCM_ADJUSTRECT,
        Some(WPARAM(0)),
        Some(LPARAM(&mut pane as *mut _ as isize)),
    );

    // DLGTEMPLATE, then empty menu, class and title; the system wants it DWORD-aligned.
    #[repr(C, align(4))]
    struct Template(DLGTEMPLATE, [u16; 3]);
    let template = Template(
        DLGTEMPLATE {
            style: WS_CHILD.0 | DS_CONTROL as u32,
            ..Default::default()
        },
        [0; 3],
    );
    let mut pages = Pages::default();
    for (i, page) in pages.iter_mut().enumerate() {
        let Ok(hwnd) = CreateDialogIndirectParamW(
            Some(module()),
            &template.0,
            Some(dlg),
            Some(page_proc),
            LPARAM(0),
        ) else {
            continue;
        };
        crate::set_window_long_ptr(hwnd, GWLP_ID, (PAGE_ID + i as i32) as isize);
        if !dark_mode {
            let _ = EnableThemeDialogTexture(hwnd, ETDT_ENABLETAB);
        }
        let _ = SetWindowPos(
            hwnd,
            None,
            pane.left,
            pane.top,
            pane.right - pane.left,
            pane.bottom - pane.top,
            SWP_NOACTIVATE,
        );
        *page = hwnd;
    }
    let scale = gdi::dpi_scale(dlg);
    let unscale = |v: i32| (v as f32 / scale).round() as i32;
    (pages, (unscale(pane.left), unscale(pane.top)))
}

unsafe fn parent_context(page: HWND) -> Option<&'static Context> {
    let dlg = GetParent(page).ok()?;
    (crate::get_window_long_ptr(dlg, GWLP_USERDATA) as *const Context).as_ref()
}

/// Custom-draws a checkbox in dark mode so its label and box match the dark surface.
unsafe fn draw_dark_checkbox(page: HWND, ctx: &Context, nm: &NMCUSTOMDRAW) {
    let hwnd = nm.hdr.hwndFrom;
    gdi::fill(nm.hdc, nm.rc, DARK_PAGE);

    let box_size = dialog::px(page, 14).max(12);
    let top = (nm.rc.top + nm.rc.bottom - box_size) / 2;
    let box_rc = RECT {
        left: nm.rc.left + 1,
        top,
        right: nm.rc.left + 1 + box_size,
        bottom: top + box_size,
    };
    let checked = SendMessageW(hwnd, BM_GETCHECK, None, None).0 as usize == BST_CHECKED;
    let disabled = (nm.uItemState.0 & CDIS_DISABLED.0) != 0 || !IsWindowEnabled(hwnd).as_bool();
    let focused = (nm.uItemState.0 & CDIS_FOCUS.0) != 0;

    if checked {
        let fill = if disabled {
            0x004A_4A4A
        } else {
            DARK_CHECK_FILL
        };
        gdi::fill(nm.hdc, box_rc, fill);
        let pen_color = if disabled { 0x0090_9090 } else { 0x00FF_FFFF };
        let stroke = dialog::px(page, 2).clamp(1, 3);
        let pen = CreatePen(PS_SOLID, stroke, COLORREF(pen_color));
        let old_pen = SelectObject(nm.hdc, pen.into());
        let w = box_size;
        let pts = [
            POINT {
                x: box_rc.left + (w * 22) / 100,
                y: box_rc.top + (w * 52) / 100,
            },
            POINT {
                x: box_rc.left + (w * 42) / 100,
                y: box_rc.top + (w * 72) / 100,
            },
            POINT {
                x: box_rc.left + (w * 78) / 100,
                y: box_rc.top + (w * 28) / 100,
            },
        ];
        let _ = Polyline(nm.hdc, &pts);
        SelectObject(nm.hdc, old_pen);
        let _ = DeleteObject(pen.into());
    } else {
        gdi::fill(nm.hdc, box_rc, 0x001E_1E1E);
        let border = if disabled {
            ctx.dark_border_muted_brush.0
        } else {
            ctx.dark_border_brush.0
        };
        FrameRect(nm.hdc, &box_rc, border);
    }

    let font_res = SendMessageW(hwnd, WM_GETFONT, None, None).0;
    let font = if font_res != 0 {
        Some(HFONT(font_res as *mut _))
    } else {
        None
    };
    let text = dialog::window_text(hwnd);
    let text_rc = RECT {
        left: box_rc.right + dialog::px(page, 6),
        top: nm.rc.top,
        right: nm.rc.right,
        bottom: nm.rc.bottom,
    };
    let text_color = if disabled {
        DARK_TEXT_DISABLED
    } else {
        DARK_TEXT
    };
    gdi::text(
        nm.hdc,
        text_rc,
        &text,
        font,
        text_color,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    if focused {
        let _ = DrawFocusRect(nm.hdc, &text_rc);
    }
}

/// Owner-draws the `Aa` OSD color picker button so Tab focus, Space/Enter, and live preview work together.
unsafe fn draw_color_button(page: HWND, ctx: &Context, dis: &DRAWITEMSTRUCT) {
    let rc = dis.rcItem;
    let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
    let selected = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let focused = (dis.itemState.0 & ODS_FOCUS.0) != 0;

    let bg = ctx.background.get();
    gdi::fill(dis.hDC, rc, bg);

    let border_color = if focused || selected {
        if ctx.dark_mode {
            DARK_ACCENT
        } else {
            0x00D4_7800
        }
    } else if ctx.dark_mode {
        DARK_BORDER
    } else {
        0x00AD_ADAD
    };
    let border = gdi::solid_brush(border_color);
    FrameRect(dis.hDC, &rc, border.0);

    let text_color = if disabled {
        0x0080_8080
    } else {
        ctx.color.get()
    };
    let mut text_rc = rc;
    if selected {
        let shift = dialog::px(page, 1);
        text_rc.left += shift;
        text_rc.top += shift;
    }
    gdi::text(
        dis.hDC,
        text_rc,
        "Aa",
        Some(ctx.preview_font.borrow().0),
        text_color,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    if focused {
        let pad = dialog::px(page, 3);
        let focus_rc = RECT {
            left: rc.left + pad,
            top: rc.top + pad,
            right: rc.right - pad,
            bottom: rc.bottom - pad,
        };
        let _ = DrawFocusRect(dis.hDC, &focus_rc);
    }
}

/// A page hands its controls' commands and preview colors to the dialog, and handles dark painting
/// and hand cursors for clickable color swatches.
unsafe extern "system" fn page_proc(page: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    mediares_core::ffi::guard(0, || unsafe {
        match msg {
            WM_COMMAND => {
                if let Ok(dlg) = GetParent(page) {
                    SendMessageW(dlg, msg, Some(wparam), Some(lparam));
                }
                1
            }
            WM_SETCURSOR => {
                let target = HWND(wparam.0 as *mut _);
                if matches!(
                    GetDlgCtrlID(target),
                    IDC_COLOR_PREVIEW | IDC_BACKGROUND_PREVIEW
                ) && IsWindowEnabled(target).as_bool()
                {
                    if let Ok(cursor) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(Some(cursor));
                    }
                    crate::set_window_long_ptr(page, DWLP_MSGRESULT_IDX, 1);
                    return 1;
                }
                0
            }
            WM_ERASEBKGND => {
                let Some(ctx) = parent_context(page) else {
                    return 0;
                };
                if !ctx.dark_mode {
                    return 0;
                }
                let mut rc = RECT::default();
                if GetClientRect(page, &mut rc).is_ok() {
                    gdi::fill(HDC(wparam.0 as *mut _), rc, DARK_PAGE);
                    return 1;
                }
                0
            }
            WM_DRAWITEM if lparam.0 != 0 => {
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                if dis.CtlID == IDC_COLOR_PREVIEW as u32 {
                    if let Some(ctx) = parent_context(page) {
                        draw_color_button(page, ctx, dis);
                        return 1;
                    }
                }
                0
            }
            WM_CTLCOLORSTATIC => {
                let ctrl = HWND(lparam.0 as *mut _);
                let id = GetDlgCtrlID(ctrl);
                if id == IDC_BACKGROUND_PREVIEW {
                    return GetParent(page).map_or(0, |dlg| {
                        SendMessageW(dlg, msg, Some(wparam), Some(lparam)).0
                    });
                }
                let Some(ctx) = parent_context(page) else {
                    return 0;
                };
                if !ctx.dark_mode {
                    return 0;
                }
                let hdc = HDC(wparam.0 as *mut _);
                if id == IDC_DIVIDER {
                    SetBkColor(hdc, COLORREF(DARK_DIVIDER));
                    return ctx.dark_divider_brush.0 .0 as isize;
                }
                SetBkMode(hdc, OPAQUE);
                SetBkColor(hdc, COLORREF(DARK_PAGE));
                let enabled = IsWindowEnabled(ctrl).as_bool();
                let color = if !enabled {
                    DARK_TEXT_DISABLED
                } else {
                    DARK_TEXT
                };
                SetTextColor(hdc, COLORREF(color));
                ctx.dark_page_brush.0 .0 as isize
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let Some(ctx) = parent_context(page) else {
                    return 0;
                };
                if !ctx.dark_mode {
                    return 0;
                }
                let hdc = HDC(wparam.0 as *mut _);
                SetBkMode(hdc, OPAQUE);
                SetBkColor(hdc, COLORREF(DARK_EDIT));
                SetTextColor(hdc, COLORREF(DARK_TEXT));
                ctx.dark_edit_brush.0 .0 as isize
            }
            WM_CTLCOLORBTN => {
                let Some(ctx) = parent_context(page) else {
                    return 0;
                };
                if !ctx.dark_mode {
                    return 0;
                }
                let hdc = HDC(wparam.0 as *mut _);
                SetBkMode(hdc, OPAQUE);
                SetBkColor(hdc, COLORREF(DARK_PAGE));
                SetTextColor(hdc, COLORREF(DARK_TEXT));
                ctx.dark_page_brush.0 .0 as isize
            }
            WM_NOTIFY if lparam.0 != 0 => {
                let header = &*(lparam.0 as *const NMHDR);
                if header.code == NM_CUSTOMDRAW {
                    let Some(ctx) = parent_context(page) else {
                        return 0;
                    };
                    if !ctx.dark_mode {
                        return 0;
                    }
                    let nm = &*(lparam.0 as *const NMCUSTOMDRAW);
                    let mut cls = [0u16; 16];
                    let len = GetClassNameW(nm.hdr.hwndFrom, &mut cls);
                    let is_button = len > 0
                        && String::from_utf16_lossy(&cls[..len as usize])
                            .eq_ignore_ascii_case("Button");
                    let btn_type = GetWindowLongW(nm.hdr.hwndFrom, GWL_STYLE) as u32 & 0x0F;
                    if is_button && matches!(btn_type, t if t == BS_AUTOCHECKBOX as u32 || t == BS_CHECKBOX as u32)
                    {
                        let res = if nm.dwDrawStage == CDDS_PREPAINT {
                            draw_dark_checkbox(page, ctx, nm);
                            CDRF_SKIPDEFAULT
                        } else {
                            CDRF_DODEFAULT
                        };
                        crate::set_window_long_ptr(page, DWLP_MSGRESULT_IDX, res as isize);
                        return 1;
                    }
                }
                0
            }
            _ => 0,
        }
    })
}

/// Custom-paints the `SysTabControl32` strip and pane border in dark mode.
unsafe extern "system" fn dark_tab_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    mediares_core::ffi::guard(LRESULT(0), || unsafe {
        let orig: WNDPROC =
            std::mem::transmute(ORIG_TAB_PROC.load(Ordering::Relaxed) as usize);
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let w = client.right - client.left;
                let h = client.bottom - client.top;
                let dlg = GetParent(hwnd).ok();
                let ctx = dlg.and_then(|d| {
                    (crate::get_window_long_ptr(d, GWLP_USERDATA) as *const Context).as_ref()
                });
                gdi::with_buffer(hdc, w, h, ps.rcPaint, |dc| {
                    gdi::fill(dc, client, DARK_DIALOG);
                    let mut item0 = RECT::default();
                    let strip_bottom = if SendMessageW(
                        hwnd,
                        TCM_GETITEMRECT,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item0 as *mut _ as isize)),
                    )
                    .0 != 0
                    {
                        item0.bottom
                    } else {
                        dialog::px(hwnd, 24)
                    };
                    let pane_rc = RECT {
                        left: 0,
                        top: strip_bottom,
                        right: client.right,
                        bottom: client.bottom,
                    };
                    gdi::fill(dc, pane_rc, DARK_PAGE);
                    if let Some(ctx) = ctx {
                        FrameRect(dc, &pane_rc, ctx.dark_border_brush.0);
                    }

                    let count = SendMessageW(hwnd, TCM_GETITEMCOUNT, None, None).0;
                    let sel = SendMessageW(hwnd, TCM_GETCURSEL, None, None).0;
                    let font_res = SendMessageW(hwnd, WM_GETFONT, None, None).0;
                    let font = (font_res != 0).then_some(HFONT(font_res as *mut _));
                    let focused = GetFocus() == hwnd;

                    for i in 0..count {
                        let mut rc = RECT::default();
                        if SendMessageW(
                            hwnd,
                            TCM_GETITEMRECT,
                            Some(WPARAM(i as usize)),
                            Some(LPARAM(&mut rc as *mut _ as isize)),
                        )
                        .0 == 0
                        {
                            continue;
                        }
                        let mut buf = [0u16; 64];
                        let mut tci = TCITEMW {
                            mask: TCIF_TEXT,
                            pszText: PWSTR(buf.as_mut_ptr()),
                            cchTextMax: buf.len() as i32,
                            ..Default::default()
                        };
                        let _ = SendMessageW(
                            hwnd,
                            TCM_GETITEMW,
                            Some(WPARAM(i as usize)),
                            Some(LPARAM(&mut tci as *mut _ as isize)),
                        );
                        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                        let label = String::from_utf16_lossy(&buf[..len]);

                        let is_sel = i == sel;
                        if is_sel {
                            let tab_rc = RECT {
                                left: rc.left,
                                top: rc.top,
                                right: rc.right,
                                bottom: strip_bottom + 1,
                            };
                            gdi::fill(dc, tab_rc, DARK_PAGE);
                            if let Some(ctx) = ctx {
                                FrameRect(dc, &tab_rc, ctx.dark_border_brush.0);
                                let seam = RECT {
                                    left: tab_rc.left + 1,
                                    top: strip_bottom,
                                    right: tab_rc.right - 1,
                                    bottom: strip_bottom + 1,
                                };
                                gdi::fill(dc, seam, DARK_PAGE);
                            }
                            let accent = RECT {
                                left: tab_rc.left + 1,
                                top: tab_rc.top,
                                right: tab_rc.right - 1,
                                bottom: tab_rc.top + dialog::px(hwnd, 2).max(2),
                            };
                            gdi::fill(dc, accent, DARK_ACCENT);
                            gdi::text(
                                dc,
                                tab_rc,
                                &label,
                                font,
                                DARK_TEXT,
                                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                            );
                            if focused {
                                let pad = dialog::px(hwnd, 3);
                                let focus_rc = RECT {
                                    left: tab_rc.left + pad,
                                    top: tab_rc.top + pad,
                                    right: tab_rc.right - pad,
                                    bottom: strip_bottom - pad,
                                };
                                let _ = DrawFocusRect(dc, &focus_rc);
                            }
                        } else {
                            let tab_rc = RECT {
                                left: rc.left + 1,
                                top: rc.top + dialog::px(hwnd, 2),
                                right: rc.right - 1,
                                bottom: strip_bottom,
                            };
                            gdi::fill(dc, tab_rc, DARK_TAB_INACTIVE);
                            if let Some(ctx) = ctx {
                                FrameRect(dc, &tab_rc, ctx.dark_border_muted_brush.0);
                            }
                            gdi::text(
                                dc,
                                tab_rc,
                                &label,
                                font,
                                DARK_TEXT_MUTED,
                                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                            );
                        }
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => CallWindowProcW(orig, hwnd, msg, wparam, lparam),
        }
    })
}

/// The control `id`, on whichever page it is. `pages` are the already-resolved page windows
/// (`ctx.pages`), so this never re-discovers them through `dlg`.
unsafe fn item(dlg: HWND, pages: &Pages, id: i32) -> HWND {
    if let Ok(hwnd) = GetDlgItem(Some(dlg), id) {
        return hwnd;
    }
    pages
        .iter()
        .find_map(|&page| GetDlgItem(Some(page), id).ok())
        .unwrap_or_default()
}

/// Enables or disables a control, moving keyboard focus to OK first if a focused control is
/// about to be disabled.
unsafe fn set_enabled(dlg: HWND, pages: &Pages, id: i32, enabled: bool) {
    let hwnd = item(dlg, pages, id);
    if hwnd.is_invalid() {
        return;
    }
    if !enabled && GetFocus() == hwnd {
        if let Ok(ok) = GetDlgItem(Some(dlg), IDOK.0) {
            let _ = SetFocus(Some(ok));
        }
    }
    let _ = EnableWindow(hwnd, enabled);
}

/// Shows page `index` (and selects its tab), hides the others; keeps the keyboard focus visible.
unsafe fn show_page(dlg: HWND, ctx: &Context, index: usize) {
    LAST_PAGE.store(index, Ordering::Relaxed);
    let Ok(tabs) = GetDlgItem(Some(dlg), IDC_TABS) else {
        return;
    };
    SendMessageW(tabs, TCM_SETCURSEL, Some(WPARAM(index)), None);
    for (i, &page) in ctx.pages.iter().enumerate() {
        let _ = ShowWindow(page, if i == index { SW_SHOWNA } else { SW_HIDE });
    }
    // A hidden control can't keep the focus: hand it to the tab strip.
    let focus = GetFocus();
    if focus.is_invalid() || !IsWindowVisible(focus).as_bool() {
        let _ = SetFocus(Some(tabs));
    }
}

/// Ctrl+Tab / Ctrl+Shift+Tab from the modal loop: the next / previous page.
unsafe fn turn_page(dlg: HWND, ctx: &Context, back: bool) {
    let current = LAST_PAGE.load(Ordering::Relaxed).min(PAGE_COUNT - 1);
    let next = if back {
        (current + PAGE_COUNT - 1) % PAGE_COUNT
    } else {
        (current + 1) % PAGE_COUNT
    };
    show_page(dlg, ctx, next);
}

/// Opens the template editor; the result is kept in `ctx` and saved on Apply / OK.
unsafe fn edit_osd_template(dlg: HWND, ctx: &Context, video: bool) {
    let cfg = ctx.config.borrow();
    let (title, template, default, fields) = if video {
        (
            tr("Video OSD"),
            cfg.video_osd.clone(),
            osd_template::DEFAULT_VIDEO,
            osd_template::VIDEO_FIELDS,
        )
    } else {
        (
            tr("Photo OSD"),
            cfg.photo_osd.clone(),
            osd_template::DEFAULT_PHOTO,
            osd_template::PHOTO_FIELDS,
        )
    };
    drop(cfg);
    if let Some(edited) = osd_template_dialog::show(dlg, title, &template, default, fields) {
        let mut cfg = ctx.config.borrow_mut();
        if video {
            cfg.video_osd = edited;
        } else {
            cfg.photo_osd = edited;
        }
        drop(cfg);
        sync_control_states(dlg, ctx);
    }
}

#[derive(Clone, Copy)]
enum StatusBarKind {
    Photo,
    Video,
    Audio,
}

unsafe fn edit_status_bar_template(dlg: HWND, ctx: &Context, kind: StatusBarKind) {
    let cfg = ctx.config.borrow();
    let (title, template, default, fields) = match kind {
        StatusBarKind::Photo => (
            tr("Photo status bar"),
            cfg.photo_status_bar_template.clone(),
            osd_template::DEFAULT_PHOTO_STATUS_BAR,
            osd_template::PHOTO_FIELDS,
        ),
        StatusBarKind::Video => (
            tr("Video status bar"),
            cfg.video_status_bar_template.clone(),
            osd_template::DEFAULT_VIDEO_STATUS_BAR,
            osd_template::VIDEO_FIELDS,
        ),
        StatusBarKind::Audio => (
            tr("Audio status bar"),
            cfg.audio_status_bar_template.clone(),
            osd_template::DEFAULT_AUDIO_STATUS_BAR,
            osd_template::AUDIO_FIELDS,
        ),
    };
    drop(cfg);
    let hint = tr("{field} — the field's value. <…> — a block hidden when a field in it is empty.\n| — section separator (|| for a literal |). {{ }} << >> — the characters themselves.");
    if let Some(edited) =
        osd_template_dialog::show_with_hint(dlg, title, &template, default, fields, hint)
    {
        let mut cfg = ctx.config.borrow_mut();
        match kind {
            StatusBarKind::Photo => cfg.photo_status_bar_template = edited,
            StatusBarKind::Video => cfg.video_status_bar_template = edited,
            StatusBarKind::Audio => cfg.audio_status_bar_template = edited,
        }
        drop(cfg);
        sync_control_states(dlg, ctx);
    }
}

fn registered_label() -> &'static str {
    tr("WDX registered")
}

/// Adds this DLL to `[ContentPlugins]` right away (independent of OK / Cancel), then greys the button.
unsafe fn register_wdx(dlg: HWND, ctx: &Context) {
    let result = ctx
        .registration
        .borrow_mut()
        .as_mut()
        .map(Registration::register);
    let Some(result) = result else {
        show_error(
            dlg,
            tr(
                "wincmd.ini not found. Add the plugin manually: Configuration → Options → Plugins → Content plugins → Add, select mediares.wlx64.",
            ),
        );
        return;
    };
    if let Err(message) = result {
        show_error(dlg, &message);
        return;
    }
    MessageBoxW(
        Some(dlg),
        &HSTRING::from(tr("WDX registered, restart Total Commander.")),
        w!("Mediares"),
        MB_OK | MB_ICONINFORMATION,
    );
    let button = item(dlg, &ctx.pages, IDC_REGISTER_WDX);
    let _ = SetWindowTextW(button, &HSTRING::from(registered_label()));
    set_enabled(dlg, &ctx.pages, IDC_REGISTER_WDX, false);
}

/// Updates `N_detect=` in `wincmd.ini` right away, then greys the button with a clear status label.
unsafe fn update_detect_string(dlg: HWND, ctx: &Context) {
    if let Some(mut sync) = DetectSync::find().filter(DetectSync::needs_update) {
        let skip_custom = sync.replaces_custom_rule()
            && MessageBoxW(
                Some(dlg),
                &HSTRING::from(tr(
                    "Replace custom detect rules that cannot be updated automatically with the default rules? Choose No to keep them and update the other rules.",
                )),
                w!("Mediares"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            ) != IDYES;
        if skip_custom {
            sync.skip_custom_rules();
            if !sync.needs_update() {
                return;
            }
        }
        if let Err(message) = sync.update() {
            show_error(dlg, &message);
            return;
        }
        MessageBoxW(
            Some(dlg),
            &HSTRING::from(tr("Detect string updated, restart Total Commander.")),
            w!("Mediares"),
            MB_OK | MB_ICONINFORMATION,
        );
        if skip_custom {
            return;
        }
    }
    ctx.detect_status.set(DetectStatus::UpToDate);
    let button = item(dlg, &ctx.pages, IDC_UPDATE_DETECT);
    let _ = SetWindowTextW(button, &HSTRING::from(DetectStatus::UpToDate.label()));
    set_enabled(dlg, &ctx.pages, IDC_UPDATE_DETECT, false);
}

unsafe fn is_checked(dlg: HWND, pages: &Pages, id: i32) -> bool {
    SendMessageW(item(dlg, pages, id), BM_GETCHECK, None, None).0 as usize == BST_CHECKED
}

unsafe fn set_checked(dlg: HWND, pages: &Pages, id: i32, checked: bool) {
    let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
    SendMessageW(item(dlg, pages, id), BM_SETCHECK, Some(WPARAM(state)), None);
}

/// "Язык / Language:": the English word stays, so a wrong language is easy to switch back.
fn language_caption() -> String {
    match tr("Language") {
        "Language" => "Language:".to_string(),
        translated => format!("{translated} / Language:"),
    }
}

unsafe fn selected<T: Clone>(dlg: HWND, pages: &Pages, id: i32, options: &[T]) -> Option<T> {
    let idx = SendMessageW(item(dlg, pages, id), CB_GETCURSEL, None, None).0;
    usize::try_from(idx)
        .ok()
        .and_then(|i| options.get(i).cloned())
}

unsafe fn select_index(dlg: HWND, pages: &Pages, id: i32, idx: usize) {
    SendMessageW(item(dlg, pages, id), CB_SETCURSEL, Some(WPARAM(idx)), None);
}

unsafe fn collect_config(dlg: HWND, ctx: &Context) -> ViewerConfig {
    let pages = &ctx.pages;
    let applied = ctx.applied.borrow();
    let mut cfg = ctx.config.borrow().clone();
    let picked_lang = selected(dlg, pages, IDC_LANGUAGE, &LangSetting::all()).unwrap_or(cfg.language);
    cfg.language = if applied.language == LangSetting::Auto
        && picked_lang == applied.language.or_detected()
    {
        LangSetting::Auto
    } else {
        picked_lang
    };
    cfg.separate_media_types = is_checked(dlg, pages, IDC_SEPARATE_MEDIA_TYPES);
    cfg.start_fullscreen = is_checked(dlg, pages, IDC_START_FULLSCREEN);
    cfg.auto_rotate_exif = is_checked(dlg, pages, IDC_AUTO_ROTATE_EXIF);
    cfg.osd = selected(dlg, pages, IDC_SHOW_OSD, &OsdMode::ALL).unwrap_or(cfg.osd);
    cfg.loupe_scale =
        selected(dlg, pages, IDC_LOUPE_SCALE, &ctx.loupe_scales).unwrap_or(cfg.loupe_scale);
    cfg.osd_font_size =
        selected(dlg, pages, IDC_FONT_SIZE, &ctx.font_sizes).unwrap_or(cfg.osd_font_size);
    cfg.osd_font_color = ctx.color.get();
    cfg.playlist_thumbnail_height = selected(
        dlg,
        pages,
        IDC_PLAYLIST_THUMBNAIL_HEIGHT,
        &ctx.playlist_thumbnail_heights,
    )
    .unwrap_or(cfg.playlist_thumbnail_height);
    cfg.audio_cover_placeholder = is_checked(dlg, pages, IDC_AUDIO_COVER_PLACEHOLDER);
    cfg.queue.mode =
        selected(dlg, pages, IDC_PLAYBACK_MODE, &PlaybackMode::ALL).unwrap_or(cfg.queue.mode);
    cfg.queue.shuffle = is_checked(dlg, pages, IDC_SHUFFLE);
    cfg.overlay_photo = is_checked(dlg, pages, IDC_OVERLAY_PHOTO);
    cfg.overlay_video = is_checked(dlg, pages, IDC_OVERLAY_VIDEO);
    cfg.overlay_autohide = is_checked(dlg, pages, IDC_OVERLAY_AUTOHIDE);
    cfg.slideshow_seconds = selected(dlg, pages, IDC_SLIDESHOW, &ctx.slideshow_seconds)
        .unwrap_or(cfg.slideshow_seconds);
    cfg.photo_background = ctx.background.get();
    cfg.checkerboard = is_checked(dlg, pages, IDC_CHECKERBOARD);
    cfg.no_upscale = is_checked(dlg, pages, IDC_NO_UPSCALE);
    cfg.smooth_zoom = is_checked(dlg, pages, IDC_SMOOTH_ZOOM);
    cfg.keep_zoom = is_checked(dlg, pages, IDC_KEEP_ZOOM);
    cfg.skip_raw_twins = is_checked(dlg, pages, IDC_SKIP_RAW_TWINS);
    cfg.replay_gain = is_checked(dlg, pages, IDC_REPLAY_GAIN);
    cfg.confirm_delete = is_checked(dlg, pages, IDC_CONFIRM_DELETE);
    cfg.resume_video = is_checked(dlg, pages, IDC_RESUME_VIDEO);
    cfg.resume_threshold_sec = selected(dlg, pages, IDC_RESUME_THRESHOLD, &ctx.resume_thresholds)
        .unwrap_or(cfg.resume_threshold_sec);
    cfg.seek_preview = is_checked(dlg, pages, IDC_SEEK_PREVIEW);
    cfg.wheel_zoom = is_checked(dlg, pages, IDC_WHEEL_ZOOM);
    cfg.seek_step_sec =
        selected(dlg, pages, IDC_SEEK_STEP, &ctx.seek_steps).unwrap_or(cfg.seek_step_sec);
    cfg.frame_format =
        selected(dlg, pages, IDC_FRAME_FORMAT, &PictureFormat::ALL).unwrap_or(cfg.frame_format);
    cfg.contact_sheet_columns = selected(dlg, pages, IDC_CONTACT_COLUMNS, &ctx.grid_columns)
        .unwrap_or(cfg.contact_sheet_columns);
    cfg.contact_sheet_rows =
        selected(dlg, pages, IDC_CONTACT_ROWS, &ctx.grid_rows).unwrap_or(cfg.contact_sheet_rows);
    cfg.osd_font_name = selected(dlg, pages, IDC_OSD_FONT_FAMILY, &ctx.font_families)
        .unwrap_or_else(|| cfg.osd_font_name.clone());
    cfg.photo_editor = edit_text(dlg, pages, IDC_PHOTO_EDITOR);
    cfg.video_editor = edit_text(dlg, pages, IDC_VIDEO_EDITOR);
    cfg.audio_editor = edit_text(dlg, pages, IDC_AUDIO_EDITOR);
    cfg.mpv_config = edit_text(dlg, pages, IDC_MPV_CONFIG);
    cfg.photo_status_bar = is_checked(dlg, pages, IDC_PHOTO_STATUS_BAR);
    cfg.video_status_bar = is_checked(dlg, pages, IDC_VIDEO_STATUS_BAR);
    cfg.audio_status_bar = is_checked(dlg, pages, IDC_AUDIO_STATUS_BAR);
    cfg
}

unsafe fn sync_control_states(dlg: HWND, ctx: &Context) {
    let pages = &ctx.pages;

    let resume_on = is_checked(dlg, pages, IDC_RESUME_VIDEO);
    set_enabled(dlg, pages, IDC_RESUME_THRESHOLD, resume_on);
    set_enabled(dlg, pages, IDC_RESUME_SUFFIX, resume_on);

    let shuffle_on = selected(dlg, pages, IDC_PLAYBACK_MODE, &PlaybackMode::ALL)
        .is_some_and(PlaybackMode::advances);
    set_enabled(dlg, pages, IDC_SHUFFLE, shuffle_on);

    let autohide_on =
        is_checked(dlg, pages, IDC_OVERLAY_PHOTO) || is_checked(dlg, pages, IDC_OVERLAY_VIDEO);
    set_enabled(dlg, pages, IDC_OVERLAY_AUTOHIDE, autohide_on);

    let osd_on = selected(dlg, pages, IDC_SHOW_OSD, &OsdMode::ALL) != Some(OsdMode::Off);
    for id in [
        IDC_FONT_SIZE,
        IDC_OSD_FONT_FAMILY,
        IDC_COLOR_PREVIEW,
        IDC_PHOTO_OSD,
        IDC_VIDEO_OSD,
    ] {
        set_enabled(dlg, pages, id, osd_on);
    }

    for (check_id, btn_id) in [
        (IDC_PHOTO_STATUS_BAR, IDC_PHOTO_STATUS_BAR_TEMPLATE),
        (IDC_VIDEO_STATUS_BAR, IDC_VIDEO_STATUS_BAR_TEMPLATE),
        (IDC_AUDIO_STATUS_BAR, IDC_AUDIO_STATUS_BAR_TEMPLATE),
    ] {
        set_enabled(dlg, pages, btn_id, is_checked(dlg, pages, check_id));
    }

    for (edit_id, clear_id) in [
        (IDC_PHOTO_EDITOR, IDC_CLEAR_PHOTO_EDITOR),
        (IDC_VIDEO_EDITOR, IDC_CLEAR_VIDEO_EDITOR),
        (IDC_AUDIO_EDITOR, IDC_CLEAR_AUDIO_EDITOR),
        (IDC_MPV_CONFIG, IDC_CLEAR_MPV_CONFIG),
    ] {
        set_enabled(dlg, pages, clear_id, !edit_text(dlg, pages, edit_id).is_empty());
    }

    let dirty = collect_config(dlg, ctx) != *ctx.applied.borrow();
    set_enabled(dlg, pages, IDC_APPLY, dirty);
}

unsafe fn apply_changes(dlg: HWND, ctx: &Context) {
    let cfg = collect_config(dlg, ctx);
    let prev = ctx.applied.borrow().clone();
    if cfg == prev {
        return;
    }
    if !cfg.save(&prev) {
        show_error(
            dlg,
            &format!(
                "{}\n\n{}",
                tr(
                    "Could not save the settings to this file; they apply until Total Commander is closed:"
                ),
                crate::config::ini_path().display()
            ),
        );
    }
    (ctx.apply_fn)(ctx.apply_ptr, &cfg);
    *ctx.applied.borrow_mut() = cfg.clone();
    ctx.result.replace(Some(cfg));
    sync_control_states(dlg, ctx);
}

unsafe fn update_preview_font(dlg: HWND, ctx: &Context) {
    let family = selected(dlg, &ctx.pages, IDC_OSD_FONT_FAMILY, &ctx.font_families)
        .unwrap_or_else(|| "Segoe UI".to_string());
    let new_font = dialog::font(dlg, &family, -14);
    let preview = item(dlg, &ctx.pages, IDC_COLOR_PREVIEW);
    SendMessageW(
        preview,
        WM_SETFONT,
        Some(WPARAM(new_font.0 .0 as usize)),
        Some(LPARAM(1)),
    );
    ctx.preview_font.replace(new_font);
    let _ = InvalidateRect(Some(preview), None, true);
}

unsafe fn reset_defaults(dlg: HWND, ctx: &Context) {
    let answer = MessageBoxW(
        Some(dlg),
        &HSTRING::from(tr("Reset all settings to their default values?")),
        w!("Mediares"),
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
    );
    if answer != IDYES {
        return;
    }
    let d = ViewerConfig::default();
    let pages = &ctx.pages;

    {
        let mut cfg = ctx.config.borrow_mut();
        cfg.photo_osd = d.photo_osd.clone();
        cfg.video_osd = d.video_osd.clone();
        cfg.photo_status_bar_template = d.photo_status_bar_template.clone();
        cfg.video_status_bar_template = d.video_status_bar_template.clone();
        cfg.audio_status_bar_template = d.audio_status_bar_template.clone();
    }
    ctx.color.set(d.osd_font_color);
    ctx.background.set(d.photo_background);
    ctx.background_brush
        .replace(gdi::solid_brush(d.photo_background));

    for (id, checked) in [
        (IDC_AUTO_ROTATE_EXIF, d.auto_rotate_exif),
        (IDC_NO_UPSCALE, d.no_upscale),
        (IDC_SMOOTH_ZOOM, d.smooth_zoom),
        (IDC_KEEP_ZOOM, d.keep_zoom),
        (IDC_SKIP_RAW_TWINS, d.skip_raw_twins),
        (IDC_WHEEL_ZOOM, d.wheel_zoom),
        (IDC_CHECKERBOARD, d.checkerboard),
        (IDC_SHUFFLE, d.queue.shuffle),
        (IDC_RESUME_VIDEO, d.resume_video),
        (IDC_REPLAY_GAIN, d.replay_gain),
        (IDC_AUDIO_COVER_PLACEHOLDER, d.audio_cover_placeholder),
        (IDC_SEEK_PREVIEW, d.seek_preview),
        (IDC_START_FULLSCREEN, d.start_fullscreen),
        (IDC_OVERLAY_PHOTO, d.overlay_photo),
        (IDC_OVERLAY_VIDEO, d.overlay_video),
        (IDC_OVERLAY_AUTOHIDE, d.overlay_autohide),
        (IDC_PHOTO_STATUS_BAR, d.photo_status_bar),
        (IDC_VIDEO_STATUS_BAR, d.video_status_bar),
        (IDC_AUDIO_STATUS_BAR, d.audio_status_bar),
        (IDC_SEPARATE_MEDIA_TYPES, d.separate_media_types),
        (IDC_CONFIRM_DELETE, d.confirm_delete),
    ] {
        set_checked(dlg, pages, id, checked);
    }

    select_index(
        dlg,
        pages,
        IDC_PLAYLIST_THUMBNAIL_HEIGHT,
        ctx.playlist_thumbnail_heights
            .iter()
            .position(|&h| h == d.playlist_thumbnail_height)
            .unwrap_or(0),
    );
    select_index(
        dlg,
        pages,
        IDC_LOUPE_SCALE,
        ctx.loupe_scales
            .iter()
            .position(|s| (s - d.loupe_scale).abs() < 0.05)
            .unwrap_or(0),
    );
    select_index(
        dlg,
        pages,
        IDC_SLIDESHOW,
        ctx.slideshow_seconds
            .iter()
            .position(|&s| s == d.slideshow_seconds)
            .unwrap_or(0),
    );
    select_index(dlg, pages, IDC_PLAYBACK_MODE, d.queue.mode.index() as usize);
    select_index(
        dlg,
        pages,
        IDC_RESUME_THRESHOLD,
        ctx.resume_thresholds
            .iter()
            .position(|&s| s == d.resume_threshold_sec)
            .unwrap_or(0),
    );
    select_index(
        dlg,
        pages,
        IDC_SEEK_STEP,
        ctx.seek_steps
            .iter()
            .position(|&s| s == d.seek_step_sec)
            .unwrap_or(0),
    );
    select_index(
        dlg,
        pages,
        IDC_FRAME_FORMAT,
        PictureFormat::ALL
            .iter()
            .position(|&f| f == d.frame_format)
            .unwrap_or(0),
    );
    select_index(
        dlg,
        pages,
        IDC_CONTACT_COLUMNS,
        ctx.grid_columns
            .iter()
            .position(|&v| v == d.contact_sheet_columns)
            .unwrap_or(0),
    );
    select_index(
        dlg,
        pages,
        IDC_CONTACT_ROWS,
        ctx.grid_rows
            .iter()
            .position(|&v| v == d.contact_sheet_rows)
            .unwrap_or(0),
    );
    select_index(dlg, pages, IDC_SHOW_OSD, d.osd.index() as usize);
    select_index(
        dlg,
        pages,
        IDC_FONT_SIZE,
        ctx.font_sizes
            .iter()
            .position(|&s| s == d.osd_font_size)
            .unwrap_or(0),
    );
    select_index(
        dlg,
        pages,
        IDC_OSD_FONT_FAMILY,
        ctx.font_families
            .iter()
            .position(|f| f.eq_ignore_ascii_case(&d.osd_font_name))
            .unwrap_or(0),
    );
    let lang = LangSetting::Fixed(d.language.resolve().code);
    select_index(
        dlg,
        pages,
        IDC_LANGUAGE,
        LangSetting::all()
            .iter()
            .position(|&l| l == lang)
            .unwrap_or(0),
    );

    for (edit_id, value) in [
        (IDC_PHOTO_EDITOR, d.photo_editor.as_str()),
        (IDC_VIDEO_EDITOR, d.video_editor.as_str()),
        (IDC_AUDIO_EDITOR, d.audio_editor.as_str()),
        (IDC_MPV_CONFIG, d.mpv_config.as_str()),
    ] {
        let _ = SetWindowTextW(item(dlg, pages, edit_id), &HSTRING::from(value));
    }

    update_preview_font(dlg, ctx);
    repaint_previews(dlg, pages);
    sync_control_states(dlg, ctx);
}

/// The system color picker starting at `initial`; `None` if cancelled.
unsafe fn pick_color(dlg: HWND, initial: u32) -> Option<u32> {
    let mut custom = CUSTOM_COLORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or_else(|| {
            let mut colors = [COLORREF(0x00FF_FFFF); 16];
            for (slot, &c) in colors.iter_mut().zip(&PRESET_COLORS) {
                *slot = COLORREF(c);
            }
            colors
        });
    let mut cc = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: dlg,
        rgbResult: COLORREF(initial),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN,
        ..Default::default()
    };
    let picked = ChooseColorW(&mut cc).as_bool().then_some(cc.rgbResult.0);
    *CUSTOM_COLORS.lock().unwrap_or_else(|e| e.into_inner()) = Some(custom);
    picked
}

unsafe fn repaint_previews(dlg: HWND, pages: &Pages) {
    for id in [IDC_COLOR_PREVIEW, IDC_BACKGROUND_PREVIEW] {
        let _ = InvalidateRect(Some(item(dlg, pages, id)), None, true);
    }
}

unsafe fn edit_text(dlg: HWND, pages: &Pages, id: i32) -> String {
    dialog::window_text(item(dlg, pages, id)).trim().to_string()
}

/// "Обзор...": picks a program and puts its path into the edit box `edit_id`, keeping the
/// arguments already written after the old one.
unsafe fn browse_program(dlg: HWND, pages: &Pages, edit_id: i32) {
    let command = edit_text(dlg, pages, edit_id);
    let (program, args) = split_command(&command, |p| Path::new(p).is_file());
    let filter = HSTRING::from(tr("Programs (*.exe)\0*.exe\0All files (*.*)\0*.*\0"));
    let title = HSTRING::from(tr("Choose an editor"));
    // The dialog opens at the current program; a name it rejects (it refuses to open at all
    // then) is dropped.
    for initial in [program, ""] {
        let mut file = [0u16; 1024];
        let name: Vec<u16> = initial.encode_utf16().take(file.len() - 1).collect();
        file[..name.len()].copy_from_slice(&name);
        let mut ofn = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: dlg,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            lpstrFile: PWSTR(file.as_mut_ptr()),
            nMaxFile: file.len() as u32,
            lpstrTitle: PCWSTR(title.as_ptr()),
            Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
            ..Default::default()
        };
        if GetOpenFileNameW(&mut ofn).as_bool() {
            let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
            let picked = String::from_utf16_lossy(&file[..len]);
            let text = if args.is_empty() {
                picked
            } else {
                format!("\"{picked}\" {args}")
            };
            let _ = SetWindowTextW(item(dlg, pages, edit_id), &HSTRING::from(text));
            return;
        }
        if initial.is_empty() || CommDlgExtendedError() != FNERR_INVALIDFILENAME {
            return;
        }
    }
}

unsafe fn browse_mpv_config(dlg: HWND, pages: &Pages) {
    let current = edit_text(dlg, pages, IDC_MPV_CONFIG);
    let filter = HSTRING::from(tr("mpv config (*.conf)\0*.conf\0All files (*.*)\0*.*\0"));
    let title = HSTRING::from(tr("Choose mpv.conf"));
    for initial in [current.as_str(), ""] {
        let mut file = [0u16; 1024];
        let name: Vec<u16> = initial.encode_utf16().take(file.len() - 1).collect();
        file[..name.len()].copy_from_slice(&name);
        let mut ofn = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: dlg,
            lpstrFilter: PCWSTR(filter.as_ptr()),
            lpstrFile: PWSTR(file.as_mut_ptr()),
            nMaxFile: file.len() as u32,
            lpstrTitle: PCWSTR(title.as_ptr()),
            Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
            ..Default::default()
        };
        if GetOpenFileNameW(&mut ofn).as_bool() {
            let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
            let picked = String::from_utf16_lossy(&file[..len]);
            let _ = SetWindowTextW(item(dlg, pages, IDC_MPV_CONFIG), &HSTRING::from(picked));
            return;
        }
        if initial.is_empty() || CommDlgExtendedError() != FNERR_INVALIDFILENAME {
            return;
        }
    }
}

unsafe fn clear_editor(dlg: HWND, ctx: &Context, edit_id: i32) {
    let edit = item(dlg, &ctx.pages, edit_id);
    let _ = SetWindowTextW(edit, w!(""));
    let _ = SetFocus(Some(edit));
    sync_control_states(dlg, ctx);
}

unsafe fn choose_color(dlg: HWND, ctx: &Context) {
    if let Some(color) = pick_color(dlg, ctx.color.get()) {
        ctx.color.set(color);
        repaint_previews(dlg, &ctx.pages);
        sync_control_states(dlg, ctx);
    }
}

unsafe fn choose_background(dlg: HWND, ctx: &Context) {
    if let Some(color) = pick_color(dlg, ctx.background.get()) {
        ctx.background.set(color);
        ctx.background_brush.replace(gdi::solid_brush(color));
        repaint_previews(dlg, &ctx.pages);
        sync_control_states(dlg, ctx);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    mediares_core::ffi::guard(LRESULT(0), || unsafe {
        let ctx = (crate::get_window_long_ptr(hwnd, GWLP_USERDATA) as *const Context).as_ref();
        let Some(ctx) = ctx else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };

        match msg {
            WM_ERASEBKGND if ctx.dark_mode => {
                let mut rc = RECT::default();
                if GetClientRect(hwnd, &mut rc).is_ok() {
                    gdi::fill(HDC(wparam.0 as *mut _), rc, DARK_DIALOG);
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CTLCOLORBTN if ctx.dark_mode => {
                let hdc = HDC(wparam.0 as *mut _);
                SetBkMode(hdc, OPAQUE);
                SetBkColor(hdc, COLORREF(DARK_DIALOG));
                SetTextColor(hdc, COLORREF(DARK_TEXT));
                LRESULT(ctx.dark_dialog_brush.0 .0 as isize)
            }
            WM_CTLCOLORSTATIC
                if GetDlgCtrlID(HWND(lparam.0 as *mut _)) == IDC_BACKGROUND_PREVIEW =>
            {
                let hdc = HDC(wparam.0 as *mut _);
                SetBkMode(hdc, OPAQUE);
                SetBkColor(hdc, COLORREF(ctx.background.get()));
                SetTextColor(hdc, COLORREF(ctx.color.get()));
                LRESULT(ctx.background_brush.borrow().0 .0 as isize)
            }
            WM_NOTIFY if lparam.0 != 0 => {
                let header = &*(lparam.0 as *const NMHDR);
                if header.idFrom == IDC_TABS as usize && header.code == TCN_SELCHANGE {
                    let index = SendMessageW(header.hwndFrom, TCM_GETCURSEL, None, None).0;
                    if let Ok(index) = usize::try_from(index) {
                        show_page(hwnd, ctx, index);
                    }
                }
                LRESULT(0)
            }
            dialog::WM_TURN_PAGE => {
                turn_page(hwnd, ctx, wparam.0 != 0);
                LRESULT(1)
            }
            WM_COMMAND => {
                let id = dialog::loword(wparam) as i32;
                let code = (wparam.0 >> 16) as u32;
                match id {
                    IDC_COLOR_PREVIEW if code == BN_CLICKED => choose_color(hwnd, ctx),
                    IDC_CHOOSE_BACKGROUND | IDC_BACKGROUND_PREVIEW
                        if id == IDC_CHOOSE_BACKGROUND || code == STN_CLICKED =>
                    {
                        choose_background(hwnd, ctx)
                    }
                    IDC_BROWSE_PHOTO_EDITOR => {
                        browse_program(hwnd, &ctx.pages, IDC_PHOTO_EDITOR);
                        sync_control_states(hwnd, ctx);
                    }
                    IDC_BROWSE_VIDEO_EDITOR => {
                        browse_program(hwnd, &ctx.pages, IDC_VIDEO_EDITOR);
                        sync_control_states(hwnd, ctx);
                    }
                    IDC_BROWSE_AUDIO_EDITOR => {
                        browse_program(hwnd, &ctx.pages, IDC_AUDIO_EDITOR);
                        sync_control_states(hwnd, ctx);
                    }
                    IDC_CLEAR_PHOTO_EDITOR => clear_editor(hwnd, ctx, IDC_PHOTO_EDITOR),
                    IDC_CLEAR_VIDEO_EDITOR => clear_editor(hwnd, ctx, IDC_VIDEO_EDITOR),
                    IDC_CLEAR_AUDIO_EDITOR => clear_editor(hwnd, ctx, IDC_AUDIO_EDITOR),
                    IDC_BROWSE_MPV_CONFIG => {
                        browse_mpv_config(hwnd, &ctx.pages);
                        sync_control_states(hwnd, ctx);
                    }
                    IDC_CLEAR_MPV_CONFIG => clear_editor(hwnd, ctx, IDC_MPV_CONFIG),
                    IDC_REGISTER_WDX => register_wdx(hwnd, ctx),
                    IDC_UPDATE_DETECT => update_detect_string(hwnd, ctx),
                    IDC_PHOTO_OSD => edit_osd_template(hwnd, ctx, false),
                    IDC_VIDEO_OSD => edit_osd_template(hwnd, ctx, true),
                    IDC_PHOTO_STATUS_BAR_TEMPLATE => {
                        edit_status_bar_template(hwnd, ctx, StatusBarKind::Photo)
                    }
                    IDC_VIDEO_STATUS_BAR_TEMPLATE => {
                        edit_status_bar_template(hwnd, ctx, StatusBarKind::Video)
                    }
                    IDC_AUDIO_STATUS_BAR_TEMPLATE => {
                        edit_status_bar_template(hwnd, ctx, StatusBarKind::Audio)
                    }
                    IDC_OSD_FONT_FAMILY if code == CBN_SELCHANGE => {
                        update_preview_font(hwnd, ctx);
                        sync_control_states(hwnd, ctx);
                    }
                    IDC_DEFAULTS => reset_defaults(hwnd, ctx),
                    IDC_APPLY => apply_changes(hwnd, ctx),
                    id if id == IDOK.0 => {
                        apply_changes(hwnd, ctx);
                        dialog::close(hwnd);
                    }
                    id if id == IDCANCEL.0 => dialog::close(hwnd),
                    _ => {
                        if code == BN_CLICKED || code == CBN_SELCHANGE || code == EN_CHANGE {
                            sync_control_states(hwnd, ctx);
                        }
                        return DefWindowProcW(hwnd, msg, wparam, lparam);
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                dialog::close(hwnd);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                crate::set_window_long_ptr(hwnd, GWLP_USERDATA, 0);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_value_is_kept_in_options() {
        assert_eq!(with_current(LOUPE_SCALES, 2.0, |a, b| a == b), LOUPE_SCALES);
        assert_eq!(with_current(FONT_SIZES, 15, |a, b| a == b)[3], 15);
        assert!(with_current(LOUPE_SCALES, 4.0, |a, b| a == b).contains(&4.0));
    }

    #[test]
    fn custom_font_is_kept_case_insensitively() {
        assert_eq!(
            with_current_str(FALLBACK_FONT_FAMILIES, "segoe ui").len(),
            FALLBACK_FONT_FAMILIES.len()
        );
        assert!(with_current_str(FALLBACK_FONT_FAMILIES, "Comic Sans MS")
            .contains(&"Comic Sans MS".to_string()));
        let dynamic = vec!["Arial".to_string(), "Verdana".to_string()];
        assert_eq!(with_current_str(&dynamic, "arial").len(), 2);
        assert_eq!(with_current_str(&dynamic, "   ").len(), 2);
        assert!(with_current_str(&dynamic, "Consolas").contains(&"Consolas".to_string()));
    }

    #[test]
    fn detect_status_maps_probe_state() {
        assert_eq!(DetectStatus::from_probe(None), DetectStatus::IniNotFound);
    }
}
