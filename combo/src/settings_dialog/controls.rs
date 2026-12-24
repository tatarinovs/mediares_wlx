//! Tab pages, modern section layout, tooltips, and bottom actions for viewer settings.

use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    SetWindowTheme, TOOLTIPS_CLASSW, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH,
    TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, SendMessageW, SetWindowPos, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON,
    BS_OWNERDRAW, BS_PUSHBUTTON, CBS_DROPDOWNLIST, CB_SETCURSEL, CW_USEDEFAULT, GWLP_WNDPROC,
    HWND_BOTTOM, IDCANCEL, IDOK, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_CLIPSIBLINGS, WS_EX_CLIENTEDGE, WS_EX_TOPMOST, WS_POPUP, WS_TABSTOP,
    WS_VSCROLL,
};

use super::*;

/// Creates the tab strip, its pages with their controls, tooltips, and bottom action buttons;
/// returns `(tabs, pages)`.
pub(super) unsafe fn build_controls(
    dlg: HWND,
    ctx: &Context,
    font: HFONT,
    bold_font: HFONT,
) -> (HWND, Pages) {
    let cfg = ctx.config.borrow();
    let tab = WS_TABSTOP.0;
    let dark = ctx.dark_mode;

    let tabs = dialog::control(
        dlg,
        w!("SysTabControl32"),
        "",
        tab | WS_CLIPSIBLINGS.0,
        (10, 10, 468, 428),
        IDC_TABS as usize,
        font,
    );
    for (i, title) in PAGE_TITLES.iter().enumerate() {
        let mut text: Vec<u16> = tr(title).encode_utf16().chain(Some(0)).collect();
        let item = TCITEMW {
            mask: TCIF_TEXT,
            pszText: PWSTR(text.as_mut_ptr()),
            ..Default::default()
        };
        SendMessageW(
            tabs,
            TCM_INSERTITEMW,
            Some(WPARAM(i)),
            Some(LPARAM(&item as *const _ as isize)),
        );
    }
    if dark {
        let prev =
            crate::set_window_long_ptr(tabs, GWLP_WNDPROC, dark_tab_proc as *const () as isize);
        ORIG_TAB_PROC.store(prev, Ordering::Relaxed);
    }
    let (pages, origin) = create_pages(dlg, tabs, dark);

    let tt = CreateWindowExW(
        WS_EX_TOPMOST,
        TOOLTIPS_CLASSW,
        PCWSTR::null(),
        WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        Some(dlg),
        None,
        Some(module()),
        None,
    )
    .unwrap_or_default();
    if !tt.is_invalid() {
        SendMessageW(
            tt,
            TTM_SETMAXTIPWIDTH,
            None,
            Some(LPARAM(dialog::px(dlg, 300) as isize)),
        );
        if dark {
            let _ = SetWindowTheme(tt, w!("DarkMode_Explorer"), None);
        }
    }
    let add_tip = |parent: HWND, ctrl: HWND, tip: &str| {
        if tt.is_invalid() || ctrl.is_invalid() {
            return;
        }
        let mut wide: Vec<u16> = tip.encode_utf16().chain(Some(0)).collect();
        let ti = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd: parent,
            uId: ctrl.0 as usize,
            lpszText: PWSTR(wide.as_mut_ptr()),
            ..Default::default()
        };
        SendMessageW(
            tt,
            TTM_ADDTOOLW,
            None,
            Some(LPARAM(&ti as *const _ as isize)),
        );
    };

    // Page controls are laid out in 96-DPI dialog coordinates; `origin` is where the pages start.
    let page = Cell::new(PAGE_COUNT);
    let current_parent = || pages.get(page.get()).copied().unwrap_or(dlg);
    let control_ex_font = |class,
                           text: &str,
                           style: u32,
                           ex_style: WINDOW_EX_STYLE,
                           (x, y, w, h): (i32, i32, i32, i32),
                           id: i32,
                           f: HFONT| {
        match pages.get(page.get()) {
            Some(&parent) => {
                let rect = (x - origin.0, y - origin.1, w, h);
                dialog::control_ex(parent, class, text, style, ex_style, rect, id as usize, f)
            }
            None => dialog::control_ex(
                dlg,
                class,
                text,
                style,
                ex_style,
                (x, y, w, h),
                id as usize,
                f,
            ),
        }
    };
    let control = |class, text: &str, style: u32, rect: (i32, i32, i32, i32), id: i32| {
        control_ex_font(class, text, style, WINDOW_EX_STYLE(0), rect, id, font)
    };
    let checkbox = |x: i32, y: i32, width: i32, text: &str, id: i32, checked: bool| -> HWND {
        let hwnd = control(
            w!("BUTTON"),
            text,
            tab | BS_AUTOCHECKBOX as u32,
            (x, y, width, ROW_HEIGHT),
            id,
        );
        if checked {
            SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(BST_CHECKED)), None);
        }
        hwnd
    };
    let combo =
        |(x, y, w): (i32, i32, i32), id: i32, items: Vec<String>, selected: usize| -> HWND {
            let hwnd = control(
                w!("COMBOBOX"),
                "",
                tab | WS_VSCROLL.0 | CBS_DROPDOWNLIST as u32,
                (x, y, w, COMBO_HEIGHT),
                id,
            );
            if dark {
                let _ = SetWindowTheme(hwnd, w!("DarkMode_CFD"), None);
            }
            for item in items {
                dialog::combo_add(hwnd, &item);
            }
            SendMessageW(hwnd, CB_SETCURSEL, Some(WPARAM(selected)), None);
            hwnd
        };
    let field =
        |x: i32, y: i32, text: &str, id: i32, items: Vec<String>, selected: usize, w: i32| {
            control(
                w!("STATIC"),
                text,
                SS_LEFT,
                (x, y + 3, FIELD - x - 10, 20),
                0,
            );
            combo((FIELD, y, w), id, items, selected);
        };
    let button = |x: i32, y: i32, w: i32, text: &str, id: i32| -> HWND {
        let hwnd = control(
            w!("BUTTON"),
            text,
            tab | BS_PUSHBUTTON as u32,
            (x, y, w, BUTTON_HEIGHT),
            id,
        );
        if dark {
            let _ = SetWindowTheme(hwnd, w!("DarkMode_Explorer"), None);
        }
        hwnd
    };
    let section = |text: &str, y: i32| {
        control_ex_font(
            w!("STATIC"),
            text,
            SS_LEFT,
            WINDOW_EX_STYLE(0),
            (SECTION_X, y, SECTION_W, 18),
            IDC_SECTION_TITLE,
            bold_font,
        );
        control(
            w!("STATIC"),
            "",
            if dark { SS_LEFT } else { SS_ETCHEDHORZ },
            (SECTION_X, y + 19, SECTION_W, if dark { 1 } else { 2 }),
            IDC_DIVIDER,
        );
    };
    let row = |top: i32, n: i32| top + SECTION_HEADER + n * ROW;
    let below = |top: i32, rows: i32| top + SECTION_HEADER + rows * ROW + SECTION_GAP;
    let program_row =
        |y: i32, label: &str, path: &str, edit_id: i32, clear_id: i32, browse_id: i32| {
            let parent = current_parent();
            control(w!("STATIC"), label, SS_LEFT, (GROUPED, y + 3, 60, 20), 0);
            let edit = control_ex_font(
                w!("EDIT"),
                path,
                tab | ES_AUTOHSCROLL,
                WS_EX_CLIENTEDGE,
                (GROUPED + 66, y - 1, 250, BUTTON_HEIGHT - 2),
                edit_id,
                font,
            );
            if dark {
                let _ = SetWindowTheme(edit, w!("DarkMode_Explorer"), None);
            }
            let hint = HSTRING::from(tr("the program assigned in Windows"));
            SendMessageW(
                edit,
                EM_SETCUEBANNER,
                Some(WPARAM(1)),
                Some(LPARAM(hint.as_ptr() as isize)),
            );
            add_tip(
                parent,
                edit,
                tr("Path to .exe; command-line arguments are supported"),
            );
            let clear = button(GROUPED + 320, y - 1, 24, "×", clear_id);
            add_tip(parent, clear, tr("Clear (use Windows default)"));
            button(GROUPED + 348, y - 1, 78, tr("Browse..."), browse_id);
        };

    // Page 0: Photo
    page.set(0);
    let viewing = PAGE_TOP;
    section(tr("Viewing"), viewing);
    for (i, (text, id, checked, tip)) in [
        (
            tr("Auto-rotate by EXIF orientation"),
            IDC_AUTO_ROTATE_EXIF,
            cfg.auto_rotate_exif,
            None,
        ),
        (
            tr("Don't enlarge small images"),
            IDC_NO_UPSCALE,
            cfg.no_upscale,
            None,
        ),
        (
            tr("Smooth enlarged images"),
            IDC_SMOOTH_ZOOM,
            cfg.smooth_zoom,
            None,
        ),
        (
            tr("Keep the zoom on the next photo (Z)"),
            IDC_KEEP_ZOOM,
            cfg.keep_zoom,
            None,
        ),
        (
            tr("Skip RAW files that have a JPEG twin"),
            IDC_SKIP_RAW_TWINS,
            cfg.skip_raw_twins,
            Some(tr(
                "Hides RAW files when a JPEG or HEIC with the same name is in the folder",
            )),
        ),
        (
            tr("Mouse wheel zooms the picture (Ctrl+wheel pages instead)"),
            IDC_WHEEL_ZOOM,
            cfg.wheel_zoom,
            None,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let cb = checkbox(
            GROUPED,
            row(viewing, i as i32),
            GROUPED_W,
            text,
            id,
            checked,
        );
        if let Some(tip) = tip {
            add_tip(current_parent(), cb, tip);
        }
    }
    let thumbnail_heights = &ctx.playlist_thumbnail_heights;
    field(
        GROUPED,
        row(viewing, 6),
        tr("Playlist thumbnail size:"),
        IDC_PLAYLIST_THUMBNAIL_HEIGHT,
        thumbnail_heights
            .iter()
            .map(|height| format!("{height} {}", tr("px")))
            .collect(),
        thumbnail_heights
            .iter()
            .position(|&height| height == cfg.playlist_thumbnail_height)
            .unwrap_or(0),
        95,
    );

    let loupe = below(viewing, 7);
    section(tr("Background, loupe and slideshow"), loupe);
    let background = row(loupe, 0);
    control(
        w!("STATIC"),
        tr("Background:"),
        SS_LEFT,
        (GROUPED, background + 3, FIELD - GROUPED - 10, 20),
        0,
    );
    button(
        FIELD,
        background - 1,
        130,
        tr("Choose color..."),
        IDC_CHOOSE_BACKGROUND,
    );
    let bg_preview = control(
        w!("STATIC"),
        "",
        SS_SUNKEN | SS_NOTIFY,
        (FIELD + 140, background - 1, 100, BUTTON_HEIGHT),
        IDC_BACKGROUND_PREVIEW,
    );
    add_tip(current_parent(), bg_preview, tr("Click to choose color"));
    checkbox(
        GROUPED,
        row(loupe, 1),
        GROUPED_W,
        tr("Checkerboard background for transparency (T)"),
        IDC_CHECKERBOARD,
        cfg.checkerboard,
    );
    let loupe_labels = ctx
        .loupe_scales
        .iter()
        .map(|s| crate::i18n::decimal(format!("{}:1", s)))
        .collect();
    let loupe_sel = ctx
        .loupe_scales
        .iter()
        .position(|s| (s - cfg.loupe_scale).abs() < 0.05)
        .unwrap_or(0);
    field(
        GROUPED,
        row(loupe, 2),
        tr("Loupe zoom (left click):"),
        IDC_LOUPE_SCALE,
        loupe_labels,
        loupe_sel,
        95,
    );
    let slide_labels = ctx
        .slideshow_seconds
        .iter()
        .map(|s| format!("{} {}", s, tr("s")))
        .collect();
    let slide_sel = ctx
        .slideshow_seconds
        .iter()
        .position(|&s| s == cfg.slideshow_seconds)
        .unwrap_or(0);
    field(
        GROUPED,
        row(loupe, 3),
        tr("Slideshow interval (F5):"),
        IDC_SLIDESHOW,
        slide_labels,
        slide_sel,
        95,
    );

    // Page 1: Video and audio
    page.set(1);
    let playback = PAGE_TOP;
    section(tr("Playback"), playback);
    let mode_labels = PlaybackMode::ALL
        .iter()
        .map(|mode| mode.label().to_string())
        .collect();
    field(
        GROUPED,
        row(playback, 0),
        tr("Playback mode:"),
        IDC_PLAYBACK_MODE,
        mode_labels,
        cfg.queue.mode.index() as usize,
        240,
    );
    checkbox(
        GROUPED,
        row(playback, 1),
        GROUPED_W,
        tr("Shuffle"),
        IDC_SHUFFLE,
        cfg.queue.shuffle,
    );
    let resume = row(playback, 2);
    checkbox(
        GROUPED,
        resume,
        FIELD - GROUPED - 4,
        tr("Resume media longer than"),
        IDC_RESUME_VIDEO,
        cfg.resume_video,
    );
    let threshold_labels = ctx
        .resume_thresholds
        .iter()
        .map(|s| match s % 60 {
            0 => format!("{} {}", s / 60, tr("min")),
            _ => format!("{} {}", s, tr("s")),
        })
        .collect();
    let threshold_sel = ctx
        .resume_thresholds
        .iter()
        .position(|&s| s == cfg.resume_threshold_sec)
        .unwrap_or(0);
    combo(
        (FIELD, resume, 70),
        IDC_RESUME_THRESHOLD,
        threshold_labels,
        threshold_sel,
    );
    control(
        w!("STATIC"),
        tr("where they stopped"),
        SS_LEFT,
        (FIELD + 78, resume + 3, 172, ROW_HEIGHT),
        IDC_RESUME_SUFFIX,
    );
    let rg = checkbox(
        GROUPED,
        row(playback, 3),
        GROUPED_W,
        tr("Play audio at its ReplayGain loudness"),
        IDC_REPLAY_GAIN,
        cfg.replay_gain,
    );
    add_tip(
        current_parent(),
        rg,
        tr("Normalizes volume using ReplayGain tags in audio files"),
    );
    checkbox(
        GROUPED,
        row(playback, 4),
        GROUPED_W,
        tr("Show a placeholder when there is no album cover"),
        IDC_AUDIO_COVER_PLACEHOLDER,
        cfg.audio_cover_placeholder,
    );

    let seeking = below(playback, 5);
    section(tr("Seeking and snapshots"), seeking);
    checkbox(
        GROUPED,
        row(seeking, 0),
        GROUPED_W,
        tr("Show a frame preview on the timeline"),
        IDC_SEEK_PREVIEW,
        cfg.seek_preview,
    );
    let step_labels = ctx
        .seek_steps
        .iter()
        .map(|s| format!("{} {}", s, tr("s")))
        .collect();
    let step_sel = ctx
        .seek_steps
        .iter()
        .position(|&s| s == cfg.seek_step_sec)
        .unwrap_or(0);
    field(
        GROUPED,
        row(seeking, 1),
        tr("Seek step (← →):"),
        IDC_SEEK_STEP,
        step_labels,
        step_sel,
        95,
    );
    let frame_labels = PictureFormat::ALL
        .iter()
        .map(|f| f.label().to_string())
        .collect();
    let frame_sel = PictureFormat::ALL
        .iter()
        .position(|&f| f == cfg.frame_format)
        .unwrap_or(0);
    field(
        GROUPED,
        row(seeking, 2),
        tr("Frames (Shift+S):"),
        IDC_FRAME_FORMAT,
        frame_labels,
        frame_sel,
        240,
    );
    let sheet = row(seeking, 3);
    control(
        w!("STATIC"),
        tr("Contact sheet (Ctrl+Shift+S):"),
        SS_LEFT,
        (GROUPED, sheet + 3, FIELD - GROUPED - 10, 20),
        0,
    );
    let grid_combo = |options: &[u32], current: u32, x: i32, id: i32| {
        let labels = options.iter().map(u32::to_string).collect();
        let sel = options.iter().position(|&v| v == current).unwrap_or(0);
        combo((x, sheet, 60), id, labels, sel);
    };
    grid_combo(
        &ctx.grid_columns,
        cfg.contact_sheet_columns,
        FIELD,
        IDC_CONTACT_COLUMNS,
    );
    control(
        w!("STATIC"),
        "×",
        SS_CENTER,
        (FIELD + 62, sheet + 3, 20, 20),
        0,
    );
    grid_combo(
        &ctx.grid_rows,
        cfg.contact_sheet_rows,
        FIELD + 84,
        IDC_CONTACT_ROWS,
    );

    let mpv = below(seeking, 4);
    section(tr("Video rendering (libmpv)"), mpv);
    let mpv_row = row(mpv, 0);
    let mpv_parent = current_parent();
    control(
        w!("STATIC"),
        "mpv.conf:",
        SS_LEFT,
        (GROUPED, mpv_row + 3, 72, 20),
        0,
    );
    let mpv_edit = control_ex_font(
        w!("EDIT"),
        &cfg.mpv_config,
        tab | ES_AUTOHSCROLL,
        WS_EX_CLIENTEDGE,
        (GROUPED + 78, mpv_row - 1, 238, BUTTON_HEIGHT - 2),
        IDC_MPV_CONFIG,
        font,
    );
    if dark {
        let _ = SetWindowTheme(mpv_edit, w!("DarkMode_Explorer"), None);
    }
    let mpv_hint = HSTRING::from(tr("not used (built-in defaults)"));
    SendMessageW(
        mpv_edit,
        EM_SETCUEBANNER,
        Some(WPARAM(1)),
        Some(LPARAM(mpv_hint.as_ptr() as isize)),
    );
    add_tip(
        mpv_parent,
        mpv_edit,
        tr("Path to mpv.conf with rendering profiles and shaders (used with libmpv-2.dll)"),
    );
    let mpv_clear = button(GROUPED + 320, mpv_row - 1, 24, "×", IDC_CLEAR_MPV_CONFIG);
    add_tip(mpv_parent, mpv_clear, tr("Clear (use built-in defaults)"));
    button(
        GROUPED + 348,
        mpv_row - 1,
        78,
        tr("Browse..."),
        IDC_BROWSE_MPV_CONFIG,
    );

    // Page 2: Display
    page.set(2);
    let full = PAGE_TOP;
    section(tr("Full screen"), full);
    for (i, (text, id, checked)) in [
        (
            tr("Start in full screen"),
            IDC_START_FULLSCREEN,
            cfg.start_fullscreen,
        ),
        (
            tr("⏮ ⏯ ⏭ buttons over photos"),
            IDC_OVERLAY_PHOTO,
            cfg.overlay_photo,
        ),
        (
            tr("Control bar over videos"),
            IDC_OVERLAY_VIDEO,
            cfg.overlay_video,
        ),
        (
            tr("Hide the bar when idle"),
            IDC_OVERLAY_AUTOHIDE,
            cfg.overlay_autohide,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        checkbox(GROUPED, row(full, i as i32), GROUPED_W, text, id, checked);
    }

    let osd = below(full, 4);
    section(tr("Info line (OSD)"), osd);
    let osd_labels = OsdMode::ALL.iter().map(|m| m.label().to_string()).collect();
    field(
        GROUPED,
        row(osd, 0),
        tr("Show OSD:"),
        IDC_SHOW_OSD,
        osd_labels,
        cfg.osd.index() as usize,
        240,
    );
    let size_row = row(osd, 1);
    let size_labels = ctx.font_sizes.iter().map(|s| format!("{} pt", s)).collect();
    let size_sel = ctx
        .font_sizes
        .iter()
        .position(|&s| s == cfg.osd_font_size)
        .unwrap_or(0);
    field(
        GROUPED,
        size_row,
        tr("Font size:"),
        IDC_FONT_SIZE,
        size_labels,
        size_sel,
        115,
    );
    let color_preview = control_ex_font(
        w!("BUTTON"),
        "Aa",
        tab | BS_OWNERDRAW as u32,
        WINDOW_EX_STYLE(0),
        (FIELD + 125, size_row - 1, 115, BUTTON_HEIGHT),
        IDC_COLOR_PREVIEW,
        ctx.preview_font.borrow().0,
    );
    add_tip(current_parent(), color_preview, tr("Click to choose color"));
    let family_sel = ctx
        .font_families
        .iter()
        .position(|f| f.eq_ignore_ascii_case(&cfg.osd_font_name))
        .unwrap_or(0);
    field(
        GROUPED,
        row(osd, 2),
        tr("Family:"),
        IDC_OSD_FONT_FAMILY,
        ctx.font_families.clone(),
        family_sel,
        240,
    );

    let contents = row(osd, 3);
    control(
        w!("STATIC"),
        tr("Contents:"),
        SS_LEFT,
        (GROUPED, contents + 3, FIELD - GROUPED - 10, 20),
        0,
    );
    button(FIELD, contents - 1, 115, tr("Photos..."), IDC_PHOTO_OSD);
    button(
        FIELD + 125,
        contents - 1,
        115,
        tr("Videos..."),
        IDC_VIDEO_OSD,
    );

    let status_bar = below(osd, 4);
    section(tr("Status bar"), status_bar);
    let sb_show = row(status_bar, 0);
    control(
        w!("STATIC"),
        tr("Show status bar:"),
        SS_LEFT,
        (GROUPED, sb_show + 3, FIELD - GROUPED - 10, 20),
        0,
    );
    let sb_tip = tr("Visible in windowed mode and Quick View; hidden in full screen");
    for (x, text, id, checked) in [
        (FIELD, tr("Photo"), IDC_PHOTO_STATUS_BAR, cfg.photo_status_bar),
        (
            FIELD + 82,
            tr("Video"),
            IDC_VIDEO_STATUS_BAR,
            cfg.video_status_bar,
        ),
        (
            FIELD + 164,
            tr("Audio"),
            IDC_AUDIO_STATUS_BAR,
            cfg.audio_status_bar,
        ),
    ] {
        let cb = checkbox(x, sb_show, 78, text, id, checked);
        add_tip(current_parent(), cb, sb_tip);
    }
    let sb_contents = row(status_bar, 1);
    control(
        w!("STATIC"),
        tr("Contents:"),
        SS_LEFT,
        (GROUPED, sb_contents + 3, FIELD - GROUPED - 10, 20),
        0,
    );
    button(
        FIELD,
        sb_contents - 1,
        76,
        tr("Photo..."),
        IDC_PHOTO_STATUS_BAR_TEMPLATE,
    );
    button(
        FIELD + 82,
        sb_contents - 1,
        76,
        tr("Video..."),
        IDC_VIDEO_STATUS_BAR_TEMPLATE,
    );
    button(
        FIELD + 164,
        sb_contents - 1,
        76,
        tr("Audio..."),
        IDC_AUDIO_STATUS_BAR_TEMPLATE,
    );

    // Page 3: General
    page.set(3);
    let interface = PAGE_TOP;
    section(tr("Interface and files"), interface);
    let languages = LangSetting::all();
    let lang_labels = languages.iter().map(|l| l.label().to_string()).collect();
    let current = LangSetting::Fixed(cfg.language.resolve().code);
    let lang_sel = languages.iter().position(|&l| l == current).unwrap_or(0);
    field(
        GROUPED,
        row(interface, 0),
        &language_caption(),
        IDC_LANGUAGE,
        lang_labels,
        lang_sel,
        240,
    );
    checkbox(
        GROUPED,
        row(interface, 1),
        GROUPED_W,
        tr("Browse only files of the same type (photo, video, audio)"),
        IDC_SEPARATE_MEDIA_TYPES,
        cfg.separate_media_types,
    );
    checkbox(
        GROUPED,
        row(interface, 2),
        GROUPED_W,
        tr("Confirm moving to Recycle Bin (Del)"),
        IDC_CONFIRM_DELETE,
        cfg.confirm_delete,
    );

    let editors = below(interface, 3);
    section(tr("External editors (\"Open in editor\")"), editors);
    program_row(
        row(editors, 0),
        tr("Photo:"),
        &cfg.photo_editor,
        IDC_PHOTO_EDITOR,
        IDC_CLEAR_PHOTO_EDITOR,
        IDC_BROWSE_PHOTO_EDITOR,
    );
    program_row(
        row(editors, 1),
        tr("Video:"),
        &cfg.video_editor,
        IDC_VIDEO_EDITOR,
        IDC_CLEAR_VIDEO_EDITOR,
        IDC_BROWSE_VIDEO_EDITOR,
    );
    program_row(
        row(editors, 2),
        tr("Audio:"),
        &cfg.audio_editor,
        IDC_AUDIO_EDITOR,
        IDC_CLEAR_AUDIO_EDITOR,
        IDC_BROWSE_AUDIO_EDITOR,
    );

    let wdx = below(editors, 3);
    section(tr("Total Commander"), wdx);
    let hint = tr("WDX — fields for TC columns and search. Detect string — formats opened by F3.");
    control(
        w!("STATIC"),
        hint,
        SS_LEFT,
        (GROUPED, row(wdx, 0) + 2, GROUPED_W, 36),
        0,
    );
    let registered = ctx
        .registration
        .borrow()
        .as_ref()
        .is_some_and(|r| r.registered);
    let wdx_label = if registered {
        registered_label()
    } else {
        tr("Register WDX")
    };
    let register = button(GROUPED, row(wdx, 1) + 16, 208, wdx_label, IDC_REGISTER_WDX);
    let _ = EnableWindow(register, !registered);
    let detect_status = ctx.detect_status.get();
    let update_detect = button(
        GROUPED + 218,
        row(wdx, 1) + 16,
        208,
        detect_status.label(),
        IDC_UPDATE_DETECT,
    );
    let _ = EnableWindow(update_detect, detect_status == DetectStatus::Available);

    // Bottom bar outside pages
    page.set(PAGE_COUNT);
    let bottom_btn = |x: i32, w: i32, text: &str, id: i32, default: bool| -> HWND {
        let style = if default {
            BS_DEFPUSHBUTTON as u32
        } else {
            BS_PUSHBUTTON as u32
        };
        let hwnd = control(w!("BUTTON"), text, tab | style, (x, 448, w, 28), id);
        if dark {
            let _ = SetWindowTheme(hwnd, w!("DarkMode_Explorer"), None);
        }
        hwnd
    };
    bottom_btn(10, 125, tr("Default"), IDC_DEFAULTS, false);
    bottom_btn(178, 92, tr("OK"), IDOK.0, true);
    bottom_btn(278, 92, tr("Cancel"), IDCANCEL.0, false);
    let apply = bottom_btn(378, 100, tr("Apply"), IDC_APPLY, false);
    let _ = EnableWindow(apply, false);

    // Under the pages, so its pane never paints over them; it then comes last in the Tab order
    // too, between Apply and the first control of the page, as in property sheets.
    let _ = SetWindowPos(
        tabs,
        Some(HWND_BOTTOM),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
    );
    (tabs, pages)
}
