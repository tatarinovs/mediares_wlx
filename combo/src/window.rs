//! Lister viewer window: creation, message handling and user commands.
//!
//! State lives in a `Box<ViewerState>` behind `GWLP_USERDATA`. Handlers fetch it per message and
//! serialize reentrant callbacks through `access`, re-fetching state after modal loops.

use std::path::Path;
use std::sync::Once;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, InvalidateRect, ScreenToClient, UpdateWindow, HBRUSH,
    PAINTSTRUCT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetClientRect, GetCursorPos,
    IsIconic, IsWindowVisible, KillTimer, LoadCursorW, PeekMessageW, PostMessageW, SetCursor,
    SetTimer, SetWindowTextW, ShowWindow, CS_DBLCLKS, GWLP_USERDATA, GWL_STYLE, IDC_ARROW,
    IDC_CROSS, IDC_HAND, IDC_SIZEALL, MSG, PM_NOREMOVE, PM_REMOVE, SW_PARENTCLOSING, SW_SHOW,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TRACK_POPUP_MENU_FLAGS,
    WINDOWPOS, WINDOW_EX_STYLE, WM_APP, WM_APPCOMMAND, WM_CAPTURECHANGED, WM_CLOSE, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE, WM_SYSKEYDOWN, WM_THEMECHANGED, WM_TIMER,
    WM_WINDOWPOSCHANGING, WM_XBUTTONDOWN, WS_CHILD, WS_CLIPCHILDREN,
};

use mediares_core::tc_api::{
    LCP_CENTER, LCP_FITLARGERONLY, LCP_FITTOWINDOW, LC_COPY, LC_NEWPARAMS,
};

use crate::config::ViewerConfig;
use crate::contact_sheet::WM_CONTACT_SHEET;
use crate::gif_anim::{GIF_ANIM_TIMER_ID, WM_GIF_FRAME};
use crate::i18n::{n, tr};
use crate::image_cache::WM_IMAGE_READY;
use crate::image_view::{self, point_from_lparam, view_size};
use crate::media_events::WM_MEDIA_EVENT;
use crate::media_view::{Content, EventEffect};
use crate::overlay::{self, PanelKind, PhotoButton, OVERLAY_TIMER_ID};
use crate::playback_video::SubtitleTrack;
use crate::seek_preview::WM_SEEK_PREVIEW;
use crate::state::{
    Arrived, Drag, ViewerState, ZoomMode, IMAGE_LOADING_TIMER_ID, TOAST_TIMER_ID, WM_DIR_SCANNED,
    WM_PLAYLIST_READY,
};
use crate::transport_bar::Click;
use crate::{
    config, dialog, exif_dialog, file_actions, fullscreen, gdi, module, osd_template, save_as,
    settings_dialog, snapshot,
};
use mediares_core::exif::read_orientation;
use mediares_core::image_decode::is_jpeg;

const CLASS_NAME: PCWSTR = w!("MediaresListerViewerClass");
/// `TrackMouseEvent` reports the cursor leaving (in `windows` only with the Controls feature).
const WM_MOUSELEAVE: u32 = 0x02A3;

mod file_commands;
use file_commands::print;
mod access;
pub(crate) mod folder_playlist;
pub(crate) use access::fullscreen as pin_fullscreen;
use file_commands::{delete_current, leave_fullscreen, save_rotation, set_wallpaper};
use folder_playlist::{WM_FOLDER_MOUSEMOVE, WM_FOLDER_PREVIEWS, WM_FOLDER_RESIZE};
mod commands;
use commands::Command;
mod navigation_keys;
use navigation_keys::{WM_NAVIGATION_KEY, WM_PLAYLIST_KEY};

const VK_ESCAPE: u16 = 0x1B;
/// Track selection commands start here. Subtitle commands follow the audio track IDs.
const AUDIO_TRACK_CMD_BASE: u32 = 1000;

unsafe fn register_class() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| unsafe {
        gdi::register_class(CLASS_NAME, Some(wnd_proc), CS_DBLCLKS, HBRUSH::default());
    });
}

/// Creates the viewer for `path`, or returns `None` (so TC tries other plugins) if it can't be
/// displayed.
pub unsafe fn create_viewer(lister: HWND, path: &Path, show_flags: i32) -> Option<HWND> {
    let entry = crate::shortcut::MediaEntry::resolve_viewer(path.to_path_buf())?;
    if entry.kind == mediares_core::probe::MediaType::Unsupported {
        return None;
    }

    register_class();

    let mut rc = RECT::default();
    let _ = GetClientRect(lister, &mut rc);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        CLASS_NAME,
        w!("MediaresViewer"),
        // Hidden until the content is loaded; clip children so painting never covers the video.
        WS_CHILD | WS_CLIPCHILDREN,
        0,
        0,
        rc.right - rc.left,
        rc.bottom - rc.top,
        Some(lister),
        None,
        Some(module()),
        None,
    )
    .ok()?;

    // The window exists before loading: a video needs it to host its rendering surface.
    let config = ViewerConfig::load();
    // Only the standalone Lister (F3) starts fullscreen, not the Quick View panel (Ctrl+Q).
    let standalone = !is_quick_view(lister);
    let start_fullscreen = config.start_fullscreen && standalone;
    let Some(mut state) =
        ViewerState::new(hwnd, lister, entry, config, start_fullscreen, standalone).map(Box::new)
    else {
        let _ = DestroyWindow(hwnd);
        return None;
    };
    snapshot::cleanup_on_start(&state.file_path);
    state.show_flags = show_flags;
    crate::set_window_long_ptr(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
    navigation_keys::attach(hwnd);
    let opened = access::run(hwnd, None, || {
        let state = get_state(hwnd)?;
        if start_fullscreen {
            fullscreen::toggle(state);
            if let Some(media) = &state.media {
                // libmpv sizes its child window when loadfile starts the video output.
                // The surface must already have its fullscreen bounds at that point.
                if !media.start_initial_video() {
                    return None;
                }
            }
        }
        folder_playlist::Panel::sync(state);
        if state.fullscreen.is_some() {
            // Paint the popup before returning: TC shows its (white) Lister window right after
            // `ListLoad`, and an unpainted popup would let it show through until the first WM_PAINT.
            redraw(hwnd);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        update_title(state);
        Some(hwnd)
    });
    if opened.is_none() {
        let _ = DestroyWindow(hwnd);
    }
    opened
}

pub unsafe fn close_viewer(hwnd: HWND) {
    if access::defer_close(hwnd) {
        return;
    }
    access::run(hwnd, (), || {
        // The player goes first, while the viewer is still whole: libmpv's window lives on its own
        // thread, and if that thread ended in the middle of destroying the active (fullscreen)
        // viewer, Windows would activate nothing and TC's panel would be left without the focus.
        if let Some(state) = get_live_state(hwnd) {
            state.media = None;
        }
        let _ = DestroyWindow(hwnd);
        crate::smooth::release();
        gdi::release_buffers();
    })
}

/// `ListLoadNext`: shows `path` in the existing window. False if it can't be displayed.
pub unsafe fn load_next(lister: HWND, hwnd: HWND, path: &Path, show_flags: i32) -> bool {
    access::run(hwnd, false, || {
        let Some(state) = get_state(hwnd) else {
            return false;
        };
        state.lister = lister;
        state.show_flags = show_flags;
        state.dark_mode = dialog::tc_dark_mode();
        if !state.set_file(path) {
            return false;
        }
        refresh(state);
        true
    })
}

/// `ListSendCommand`. A toggled `LCP_FITTOWINDOW` means the user pressed TC's `F` hotkey,
/// which we map to fullscreen (the viewer always fits the window anyway); a toggled
/// `LCP_FITLARGERONLY` is TC's `L` ("fit larger only"), our rotate left; a toggled `LCP_CENTER`
/// is TC's `C` ("center images"), our compare.
pub unsafe fn send_command(hwnd: HWND, command: i32, parameter: i32) -> bool {
    access::run(hwnd, false, || {
        let Some(state) = get_state(hwnd) else {
            return false;
        };
        if command != LC_NEWPARAMS && command != LC_COPY {
            return false;
        }
        if command == LC_COPY {
            execute(hwnd, Command::Copy);
            return true;
        }
        let toggled = state.show_flags ^ parameter;
        state.show_flags = parameter;
        // `L` alone, whatever TC does to the fit flag along with it.
        if toggled & LCP_FITLARGERONLY != 0 {
            execute(hwnd, Command::RotateLeft);
        } else if toggled & LCP_FITTOWINDOW != 0 {
            execute(hwnd, Command::ToggleFullscreen);
        } else if toggled & LCP_CENTER != 0 && state.media.is_none() {
            execute(hwnd, Command::ToggleCompare);
        }
        true
    })
}

/// TC's Quick View panel (Ctrl+Q) hosts the plugin in a child window of the main window,
/// while the Lister (F3) is a top-level window.
unsafe fn is_quick_view(parent: HWND) -> bool {
    crate::get_window_long_ptr(parent, GWL_STYLE) as u32 & WS_CHILD.0 != 0
}

unsafe fn get_state<'a>(hwnd: HWND) -> Option<&'a mut ViewerState> {
    (crate::get_window_long_ptr(hwnd, GWLP_USERDATA) as *mut ViewerState).as_mut()
}

/// Like [`get_state`], but first verifies `hwnd` is still one of our viewer windows. Used after
/// modal loops, during which the viewer may have been destroyed and its handle reused.
unsafe fn get_live_state<'a>(hwnd: HWND) -> Option<&'a mut ViewerState> {
    let mut class = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut class) as usize;
    let ours = HSTRING::from_wide(&class[..len]) == CLASS_NAME.to_hstring();
    if ours {
        get_state(hwnd)
    } else {
        None
    }
}

unsafe fn redraw(hwnd: HWND) {
    let _ = InvalidateRect(Some(hwnd), None, false);
    let _ = UpdateWindow(hwnd);
}

/// Repaints synchronously and updates the Lister caption (and the fullscreen panel).
unsafe fn refresh(state: &mut ViewerState) {
    fullscreen::sync_overlay(state);
    folder_playlist::Panel::sync(state);
    if state.media.is_none() {
        if let (Some(img), Some(view)) = (state.image.clone(), view_size(state)) {
            image_view::clamp_offset(state, &img, view);
        }
    }
    sync_video_osd(state);
    update_title(state);
    redraw(state.hwnd);
}

unsafe fn update_title(state: &ViewerState) {
    if state.lister.is_invalid() {
        return;
    }
    let title = caption(state) + " - Mediares Lister";
    let _ = SetWindowTextW(state.lister, &HSTRING::from(title));
}

/// Video OSD per the config's template.
unsafe fn sync_video_osd(state: &mut ViewerState) {
    let position = state.list_position();
    let Some(video) = state.media.as_mut().and_then(|m| m.video_mut()) else {
        return;
    };
    let config = &state.config;
    let style = config.osd.video().then(|| crate::video_view::OsdStyle {
        face: config.osd_font_name.clone(),
        size_pt: config.osd_font_size,
        color: config.osd_font_color,
    });
    if style.is_none() {
        video.set_osd(
            None,
            crate::video_view::OsdText {
                template: String::new(),
                fields: Default::default(),
            },
        );
        return;
    }
    let template = config.video_osd.clone();
    let (width, height, fps) = (video.info.width, video.info.height, video.info.frame_rate);
    let tags = osd_template::uses_any(&template, osd_template::VIDEO_TAG_KEYS)
        .then(|| video.tags())
        .flatten()
        .unwrap_or_default();
    let meta = Some(&video.info);
    let mut fields = std::collections::HashMap::new();
    for (_, group) in osd_template::VIDEO_FIELDS {
        for field in *group {
            let value =
                osd_template::file_field(&state.file_path, state.file_size, position, field.key)
                    .or_else(|| osd_template::video_field(meta, &tags, field.key))
                    .or_else(|| match field.key {
                        "width" => Some(width.to_string()),
                        "height" => Some(height.to_string()),
                        "fps" => Some(osd_template::format_fps(fps)),
                        _ => None,
                    });
            if let Some(value) = value {
                fields.insert(field.key, value);
            }
        }
    }
    video.set_osd(style, crate::video_view::OsdText { template, fields });
}

fn media_status_bar_text(state: &ViewerState) -> String {
    let position = state.list_position();
    let file =
        |key: &str| osd_template::file_field(&state.file_path, state.file_size, position, key);
    let Some(media) = &state.media else {
        return String::new();
    };
    let duration_sec = media.transport().duration();
    let format_opt = |sec: f64| {
        if sec > 0.0 {
            crate::transport_bar::format_time(sec)
        } else {
            String::new()
        }
    };
    match &media.content {
        Content::Video(v) => {
            let template = &state.config.video_status_bar_template;
            let tags = osd_template::uses_any(template, osd_template::VIDEO_TAG_KEYS)
                .then(|| v.tags())
                .flatten()
                .unwrap_or_default();
            let pos = crate::transport_bar::format_time(v.transport().position());
            let dur = format_opt(duration_sec.max(v.info.duration_sec));
            osd_template::render(template, |key| {
                file(key)
                    .or_else(|| osd_template::video_field(Some(&v.info), &tags, key))
                    .or_else(|| {
                        Some(match key {
                            "width" => {
                                if v.info.width > 0 {
                                    v.info.width.to_string()
                                } else {
                                    String::new()
                                }
                            }
                            "height" => {
                                if v.info.height > 0 {
                                    v.info.height.to_string()
                                } else {
                                    String::new()
                                }
                            }
                            "fps" => osd_template::format_fps(v.info.frame_rate),
                            "time" => pos.clone(),
                            "duration" => dur.clone(),
                            "speed" => osd_template::format_speed(v.rate()),
                            "hwdec" => v.decoding_mode().unwrap_or_default(),
                            _ => return None,
                        })
                    })
                    .map(|val| match key {
                        "video_bitrate" if val.is_empty() => v
                            .live_video_bitrate_kbps()
                            .map(|k| k.to_string())
                            .unwrap_or_default(),
                        "audio_bitrate" if val.is_empty() => v
                            .live_audio_bitrate_kbps()
                            .map(|k| k.to_string())
                            .unwrap_or_default(),
                        _ => val,
                    })
            })
        }
        Content::Audio(a) => {
            let template = &state.config.audio_status_bar_template;
            let pos = crate::transport_bar::format_time(a.transport().position());
            let dur = format_opt(duration_sec.max(a.known_duration()));
            osd_template::render(template, |key| {
                file(key)
                    .or_else(|| osd_template::audio_field(&a.tags, a.format_name(), key))
                    .or_else(|| match key {
                        "time" => Some(pos.clone()),
                        "duration" => Some(dur.clone()),
                        "speed" => Some(osd_template::format_speed(a.rate())),
                        _ => None,
                    })
            })
        }
    }
}

/// "name - [details] [3/12]" for the Lister caption.
unsafe fn caption(state: &ViewerState) -> String {
    let name = state
        .file_path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let mut title = name.into_owned();
    if let Some(img) = &state.image {
        let (w, h) = img.full;
        let mp = w as f64 * h as f64 / 1_000_000.0;
        title += &format!(" - [{}x{}, {:.1} MP]", w, h, mp);
        if let Some(zoom) = image_view::zoom_percent(state) {
            title += &format!(" [{}%]", zoom);
        }
        if state.pages > 1 {
            title += &format!(" [{} {}/{}]", tr("page"), state.page + 1, state.pages);
        }
    } else if let Some(media) = &state.media {
        if let Some(tagged) = media.display_title() {
            title = tagged;
        }
        title += &format!(" - [{}]", media.title_info());
    }
    if state.has_content() {
        if let Some((idx, total)) = state.list_position() {
            let list = state
                .playlist
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| format!(" · {}", n.to_string_lossy()));
            title += &format!(" [{}/{}{}]", idx + 1, total, list.unwrap_or_default());
        }
    }
    if state.slideshow {
        title += tr(" [slideshow]");
    }
    title
}

/// Posted by the fullscreen panel's buttons, so that the command (which may replace the panel) runs
/// outside the panel's own window procedure. `wparam` = command id.
const WM_OVERLAY_COMMAND: u32 = WM_APP + 0x11;

/// Messages of the fullscreen panel window (see `overlay.rs`); `None` = default handling.
pub unsafe fn overlay_message(
    viewer: HWND,
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    if access::defer_overlay(viewer, window, msg) {
        return None;
    }
    access::run(viewer, None, || {
        let state = get_live_state(viewer)?;
        let fs = state.overlay.as_mut()?;
        let kind = fs.kind_of(window)?;
        let pt = point_from_lparam(lparam.0);
        if matches!(msg, WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP) {
            fs.panel_used(viewer, kind);
        }
        match (msg, kind) {
            (WM_PAINT, PanelKind::Close) => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(window, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(window, &mut rc);
                let scale = gdi::dpi_scale(window);
                let hot = fs.close_hot();
                gdi::with_buffer(hdc, rc.right, rc.bottom, rc, |dc| unsafe {
                    overlay::paint_close_button(dc, rc, scale, hot)
                });
                let _ = EndPaint(window, &ps);
            }
            // Mouse moves light it up through `panel_used`. Like a caption button: pressed, it closes
            // on release over it.
            (WM_MOUSELEAVE, PanelKind::Close) => fs.set_close_hot(false),
            (WM_LBUTTONDOWN, PanelKind::Close) => {
                let _ = SetCapture(window);
            }
            (WM_LBUTTONUP, PanelKind::Close) => {
                let _ = ReleaseCapture();
                if fs.close_hot() {
                    let _ = PostMessageW(
                        Some(viewer),
                        WM_OVERLAY_COMMAND,
                        WPARAM(Command::Close as usize),
                        LPARAM(0),
                    );
                }
            }
            (WM_PAINT, PanelKind::Video) => state.media.as_mut()?.paint_bar_host(window),
            (WM_PAINT, PanelKind::Photo) => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(window, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(window, &mut rc);
                let scale = gdi::dpi_scale(window);
                let playing = state.slideshow;
                gdi::with_buffer(hdc, rc.right, rc.bottom, rc, |dc| unsafe {
                    overlay::paint_photo_panel(dc, rc, scale, playing)
                });
                let _ = EndPaint(window, &ps);
            }
            (WM_MOUSEMOVE, PanelKind::Video) => {
                state.media.as_mut()?.bar_host_mouse_move(pt.x, pt.y)
            }
            (WM_MOUSELEAVE, PanelKind::Video) => state.media.as_ref()?.hide_preview(),
            (WM_RBUTTONUP, PanelKind::Video) => {
                let mut screen = pt;
                let _ = ClientToScreen(window, &mut screen);
                show_context_menu(viewer, screen);
            }
            (WM_LBUTTONDOWN, PanelKind::Video) => {
                let media = state.media.as_mut()?;
                match media.bar_mouse_down(pt.x, pt.y) {
                    Click::Bar if media.is_dragging() => {
                        let _ = SetCapture(window);
                    }
                    Click::Skip(forward) => {
                        let cmd = Command::track(forward);
                        let _ = PostMessageW(
                            Some(viewer),
                            WM_OVERLAY_COMMAND,
                            WPARAM(cmd as usize),
                            LPARAM(0),
                        );
                    }
                    media_click @ (Click::AudioTrack | Click::SubtitleTrack) => {
                        let cmd = if matches!(media_click, Click::AudioTrack) {
                            Command::ChooseAudioTrack
                        } else {
                            Command::ChooseSubtitleTrack
                        };
                        let _ = PostMessageW(
                            Some(viewer),
                            WM_OVERLAY_COMMAND,
                            WPARAM(cmd as usize),
                            LPARAM(0),
                        );
                    }
                    _ => {}
                }
            }
            (WM_LBUTTONDOWN, PanelKind::Photo) => {
                let command =
                    overlay::hit_photo(gdi::dpi_scale(window), pt.x, pt.y).map(|b| match b {
                        PhotoButton::Previous => Command::Previous,
                        PhotoButton::Slideshow => Command::ToggleSlideshow,
                        PhotoButton::Next => Command::Next,
                    });
                if let Some(cmd) = command {
                    let _ = PostMessageW(
                        Some(viewer),
                        WM_OVERLAY_COMMAND,
                        WPARAM(cmd as usize),
                        LPARAM(0),
                    );
                }
            }
            (WM_LBUTTONUP, _) => {
                if kind == PanelKind::Video {
                    if let Some(media) = state.media.as_mut().filter(|m| m.is_dragging()) {
                        media.mouse_up(pt.x);
                    }
                }
                let _ = ReleaseCapture();
            }
            (WM_CAPTURECHANGED, PanelKind::Video) if HWND(lparam.0 as *mut _) != window => {
                let x = cursor_in(window).x;
                state.media.as_mut()?.capture_lost(x);
            }
            (WM_MOUSEMOVE, _) => {}
            // Wheel over the floating bar: volume.
            (WM_MOUSEWHEEL, PanelKind::Video) => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                let notches = wheel_notches(&mut state.wheel_rest, delta);
                let media = state.media.as_mut()?;
                for _ in 0..notches.unsigned_abs().min(MAX_WHEEL_NOTCHES) {
                    media.change_volume(notches > 0);
                }
                media.invalidate_bar();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    })
}

/// Drops the auto-repeats of `vk` that queued up while a seek step ran: on a long transport
/// stream a key frame lookup can take longer than the repeat interval, and the backlog went on
/// seeking after the key was released. A new press (previous key state up) stays.
unsafe fn drop_key_repeats(hwnd: HWND, vk: u16) {
    const PREVIOUSLY_DOWN: isize = 1 << 30;
    let mut msg = MSG::default();
    while PeekMessageW(&mut msg, Some(hwnd), WM_KEYDOWN, WM_KEYDOWN, PM_NOREMOVE).as_bool()
        && msg.wParam.0 as u16 == vk
        && msg.lParam.0 & PREVIOUSLY_DOWN != 0
    {
        let _ = PeekMessageW(&mut msg, Some(hwnd), WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE);
    }
}

unsafe fn forward_to_lister(state: &ViewerState, wparam: WPARAM, lparam: LPARAM) {
    if !state.lister.is_invalid() {
        let _ = PostMessageW(Some(state.lister), WM_KEYDOWN, wparam, lparam);
    }
}

unsafe fn execute(hwnd: HWND, command: Command) {
    let Some(state) = get_state(hwnd) else { return };
    // Keys of the other kind of content (Z, E, L... on a video) do nothing, as the menu has no
    // such items there.
    let video = state.media.as_ref().is_some_and(|m| m.is_video());
    if !command.available(state.media.is_some(), video) {
        return;
    }
    if let Some(media) = state.media.as_mut() {
        media.end_loupe();
    }
    match command {
        Command::ToggleFullscreen => {
            state.drag = None;
            image_view::loupe_end(state);
            fullscreen::toggle(state);
            refresh(state);
        }
        // TC's Quick View panel can't be closed from here: the button only leaves fullscreen.
        Command::Close if is_quick_view(state.lister) => {
            if state.fullscreen.is_some() {
                execute(hwnd, Command::ToggleFullscreen);
            }
        }
        // The Lister destroys the viewer (`ListCloseWindow`) without first leaving fullscreen,
        // so its window never shows.
        Command::Close => {
            let _ = PostMessageW(Some(state.lister), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        Command::ToggleCompare => {
            if state.toggle_compare() {
                refresh(state);
            }
        }
        Command::ToggleKeepZoom => {
            let before = state.config.clone();
            state.config.keep_zoom = !before.keep_zoom;
            state.config.save(&before);
            state.show_toast(if state.config.keep_zoom {
                tr("Keep zoom: on")
            } else {
                tr("Keep zoom: off")
            });
        }
        Command::ToggleCheckerboard => {
            let before = state.config.clone();
            let mut next = before.clone();
            next.checkerboard = !before.checkerboard;
            next.save(&before);
            state.apply_config(next);
            state.show_toast(if state.config.checkerboard {
                tr("Checkerboard transparency: on")
            } else {
                tr("Checkerboard transparency: off")
            });
            refresh(state);
        }
        Command::ToggleHistogram => {
            state.show_histogram = !state.show_histogram;
            if !state.show_histogram {
                state.histogram = None;
            }
            redraw(hwnd);
        }
        Command::ToggleColorPicker => {
            state.color_picker = !state.color_picker;
            if state.color_picker {
                let pt = cursor_in(hwnd);
                state.picker_cursor = Some((pt.x, pt.y));
                state.show_toast(tr("Color picker: click to copy HEX"));
            } else {
                state.picker_cursor = None;
            }
            redraw(hwnd);
        }
        Command::ToggleAnimPause => {
            if let Some(paused) = state.toggle_anim_pause() {
                state.show_toast(if paused {
                    tr("Animation paused")
                } else {
                    tr("Animation resumed")
                });
            }
        }
        Command::AnimFrameBack | Command::AnimFrameForward => {
            if let Some((idx, total)) = state.step_anim_frame(command == Command::AnimFrameForward)
            {
                let label = if total > 0 {
                    format!("{} {}/{}", tr("Frame"), idx, total)
                } else {
                    format!("{} {}", tr("Frame"), idx)
                };
                state.show_toast(label);
                refresh(state);
            }
        }
        Command::ToggleOsd => {
            // Switches the OSD for the kind of content shown (audio has none).
            let before = state.config.clone();
            let osd = before.osd;
            state.config.osd = match (video, state.shows_photo()) {
                (true, _) => osd.with(osd.photo(), !osd.video()),
                (false, true) => osd.with(!osd.photo(), osd.video()),
                (false, false) => return,
            };
            state.config.save(&before);
            refresh(state);
        }
        Command::ToggleStatusBar => {
            let before = state.config.clone();
            match &state.media {
                None => state.config.photo_status_bar = !before.photo_status_bar,
                Some(m) if m.is_video() => state.config.video_status_bar = !before.video_status_bar,
                Some(_) => state.config.audio_status_bar = !before.audio_status_bar,
            }
            state.config.save(&before);
            refresh(state);
        }
        Command::ShowExif => {
            let path = state.file_path.clone();
            let mut live = exif_dialog::LiveInfo::default();
            if let Some(media) = state.media.as_mut() {
                if media.is_video() {
                    let tracks = media.audio_tracks_refreshed();
                    live.audio_tracks = tracks.into_iter().map(|t| t.menu_label()).collect();
                    if let Some(Content::Video(v)) = state.media.as_ref().map(|m| &m.content) {
                        live.subtitle_tracks =
                            v.subtitle_tracks().into_iter().map(|s| s.label).collect();
                        live.video_meta = Some(v.info.clone());
                        live.video_tags = v.tags().map(|t| (*t).clone());
                    }
                } else if let Some(a) = media.audio() {
                    live.has_external_lyrics = a.has_external_lyrics();
                    live.audio_tags = Some(a.tags.clone());
                }
            }
            let cleared = access::suspend(hwnd, || {
                exif_dialog::show_info(dialog::modal_owner(hwnd), &path, live)
            });
            // The OSD shows camera fields read before; the state may be gone with the window.
            if let (true, Some(state)) = (cleared, get_live_state(hwnd)) {
                if state.media.is_none() && state.file_path == path {
                    state.reload();
                    refresh(state);
                }
            }
        }
        Command::OpenMap => {
            if let Some(place) = state.photo_gps() {
                file_actions::open_map(hwnd, place);
            }
        }
        Command::ShowSettings => {
            let current = state.config.clone();
            access::suspend(hwnd, || {
                settings_dialog::show(dialog::modal_owner(hwnd), &current, |config| {
                    access::run(hwnd, (), || {
                        if let Some(state) = get_live_state(hwnd) {
                            state.apply_config(config.clone());
                            refresh(state);
                        }
                    });
                });
            });
        }
        Command::Next | Command::Previous => {
            if state.navigate(command == Command::Next) {
                refresh(state);
            }
        }
        Command::FirstFile | Command::LastFile => {
            if state.navigate_edge(command == Command::FirstFile) {
                refresh(state);
            }
        }
        Command::NextPage | Command::PreviousPage => {
            if state.turn_page(command == Command::NextPage) {
                refresh(state);
            }
        }
        Command::Copy => {
            // The picture for editors, plus a file for pasting into a folder: the photo itself,
            // or the frame / album art saved as a temporary PNG.
            let (picture, file) = match &state.media {
                Some(media) => {
                    let picture = media.current_picture();
                    let file = picture.as_ref().and_then(|img| {
                        let suffix = if media.is_video() {
                            snapshot::time_label(media.position())
                        } else {
                            "cover".to_string()
                        };
                        snapshot::save_temp_png(img, &state.file_path, &suffix)
                    });
                    (picture, file)
                }
                None => {
                    let picture = state.whole_image();
                    // A page of a multi-page file is pasted as a file of its own.
                    let file = match state.shown_page() {
                        Some(page) => picture.as_ref().and_then(|img| {
                            snapshot::save_temp_png(
                                img,
                                &state.file_path,
                                &format!("p{}", page + 1),
                            )
                        }),
                        None => Some(state.file_path.clone()),
                    };
                    (picture, file)
                }
            };
            let copied =
                picture.is_some_and(|img| snapshot::copy_to_clipboard(hwnd, &img, file.as_deref()));
            if let Some(media) = state.media.as_mut() {
                let text = if copied {
                    tr("Image copied to the clipboard")
                } else {
                    tr("Nothing to copy")
                };
                media.show_status(text.to_string());
            } else if copied {
                state.show_toast(tr("Image copied to the clipboard"));
            }
        }
        Command::SaveFrame => {
            let (path, format) = (state.file_path.clone(), state.config.frame_format);
            let Some(media) = state.media.as_mut().filter(|m| m.is_video()) else {
                return;
            };
            let saved = media.current_picture().and_then(|frame| {
                let stem = path.file_stem()?.to_string_lossy();
                let stem = format!("{stem}_{}", snapshot::time_label(media.position()));
                snapshot::save_unique_picture(&frame, &path, &stem, format)
            });
            let text = match saved {
                Some(target) => format!(
                    "{}: {}",
                    tr("Frame saved"),
                    target.file_name().unwrap_or_default().to_string_lossy()
                ),
                None => tr("Could not save the frame").to_string(),
            };
            media.show_status(text);
        }
        Command::ToggleSlideshow => {
            let run = !state.slideshow && state.shows_photo();
            set_slideshow(state, run);
            update_title(state);
        }
        Command::RotateLeft | Command::RotateRight => {
            let cw = command == Command::RotateRight;
            if let Some(media) = state.media.as_mut() {
                media.rotate_video(cw);
            } else if state.rotate(cw) {
                refresh(state);
            }
        }
        Command::FlipHorizontal | Command::FlipVertical => {
            if state.flip(command == Command::FlipHorizontal) {
                state.show_toast(if command == Command::FlipHorizontal {
                    tr("Flipped horizontally")
                } else {
                    tr("Flipped vertically")
                });
                refresh(state);
            }
        }
        Command::Delete => delete_current(hwnd),
        Command::OpenInEditor => {
            leave_fullscreen(hwnd);
            let Some(state) = get_state(hwnd) else { return };
            let editor = match &state.media {
                None => state.config.photo_editor.clone(),
                Some(media) if media.is_video() => state.config.video_editor.clone(),
                Some(_) => state.config.audio_editor.clone(),
            };
            let path = state.file_path.clone();
            if !file_actions::open_in_editor(hwnd, &path, &editor) {
                let text = if editor.is_empty() {
                    tr("Could not open the file in an external program.").to_string()
                } else {
                    format!(
                        "{}:\n{}\n\n{}",
                        tr("Could not start the editor"),
                        editor,
                        tr("The path is set in Settings (S)."),
                    )
                };
                access::suspend(hwnd, || {
                    file_actions::show_error(dialog::modal_owner(hwnd), &text)
                });
            }
        }
        Command::ShowInFolder => {
            let path = state.file_path.clone();
            leave_fullscreen(hwnd);
            file_actions::show_in_folder(hwnd, &path);
        }
        Command::SetWallpaper => set_wallpaper(hwnd),
        Command::SaveRotation => save_rotation(hwnd),
        Command::Print => {
            print(hwnd, None, None);
        }
        Command::SaveAs => {
            if state.media.is_none() && state.image.is_some() {
                let (path, transform) = (state.file_path.clone(), state.transform);
                let page = state.shown_page();
                let auto_rotate = state.config.auto_rotate_exif;
                let displayed_image = state
                    .image
                    .as_ref()
                    .filter(|_| state.is_animated() || mediares_core::icons::handles(&path))
                    .cloned();
                if let Some(target) = access::suspend(hwnd, || {
                    save_as::save_as(
                        dialog::modal_owner(hwnd),
                        &path,
                        page,
                        transform,
                        auto_rotate,
                        displayed_image.as_deref(),
                    )
                }) {
                    if let Some(state) = get_live_state(hwnd) {
                        state.show_toast(format!(
                            "{}: {}",
                            tr("Saved"),
                            target.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                }
            } else if let Some((bytes, img)) = state
                .media
                .as_ref()
                .and_then(|m| m.audio())
                .and_then(|a| a.cover_for_save())
            {
                let path = state.file_path.clone();
                if let Some(target) = access::suspend(hwnd, || {
                    save_as::save_cover(dialog::modal_owner(hwnd), &path, bytes, &img)
                }) {
                    if let Some(media) = get_live_state(hwnd).and_then(|s| s.media.as_mut()) {
                        media.show_status(format!(
                            "{}: {}",
                            tr("Saved"),
                            target.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                }
            }
        }
        Command::Slower | Command::Faster | Command::NormalSpeed => {
            if let Some(media) = state.media.as_mut() {
                media.change_rate(match command {
                    Command::Slower => Some(false),
                    Command::Faster => Some(true),
                    _ => None,
                });
            }
        }
        Command::ShowLyrics => {
            let Some(media) = state.media.as_mut() else {
                return;
            };
            if media.audio_mut().is_some_and(|a| a.toggle_lyrics()) {
                let _ = InvalidateRect(Some(hwnd), None, false);
            } else if media.audio().is_some() {
                media.show_status(tr("No lyrics found").to_string());
            }
        }
        Command::SaveContactSheet => {
            let (path, format, size) = (
                state.file_path.clone(),
                state.config.frame_format,
                state.file_size,
            );
            let Some(media) = state.media.as_mut() else {
                return;
            };
            if media.contact_sheet.is_some() {
                return;
            }
            let Some(video) = media.video_mut() else {
                return;
            };
            let info = &video.info;
            let duration = video.transport().duration().max(info.duration_sec);
            let mut details = vec![format!("{}x{}", info.width, info.height)];
            details.extend(info.codec.clone());
            details.push(crate::transport_bar::format_time(duration));
            details.push(image_view::format_size(size));
            let sheet = crate::contact_sheet::SheetInfo {
                duration,
                details: details.join(" · "),
                columns: state.config.contact_sheet_columns,
                rows: state.config.contact_sheet_rows,
            };
            media.contact_sheet = crate::contact_sheet::start(hwnd, &path, sheet, format);
            media.show_status(
                if media.contact_sheet.is_some() {
                    tr("Making the contact sheet...")
                } else {
                    tr("Could not make the contact sheet")
                }
                .to_string(),
            );
        }
        Command::AbLoop => {
            if let Some(media) = state.media.as_mut() {
                media.toggle_ab_loop();
            }
        }
        Command::NextAudioTrack => {
            if state.media.as_mut().is_some_and(|m| m.cycle_audio_track()) {
                sync_video_osd(state);
            }
        }
        Command::NextSubtitleTrack => {
            if let Some(media) = state.media.as_mut() {
                media.cycle_subtitle_track();
            }
        }
        Command::PrevChapter | Command::NextChapter => {
            if let Some(media) = state.media.as_mut() {
                media.jump_chapter(command == Command::NextChapter);
            }
        }
        Command::DeinterlaceAuto | Command::DeinterlaceOn | Command::DeinterlaceOff => {
            if let Some(mode) = command.deinterlace_mode() {
                let before = state.config.clone();
                state.config.deinterlace = mode;
                state.config.save(&before);
                if let Some(Content::Video(v)) = state.media.as_ref().map(|m| &m.content) {
                    v.set_deinterlace(mode);
                }
            }
        }
        Command::ChooseAudioTrack => show_audio_track_menu(hwnd),
        Command::ChooseSubtitleTrack => show_subtitle_track_menu(hwnd),
        Command::FrameBack | Command::FrameForward => {
            if let Some(media) = state.media.as_mut() {
                media.frame_step(command == Command::FrameForward);
                media.invalidate_bar();
            }
        }
        Command::NextTrack | Command::PreviousTrack => {
            if state.skip_track(command == Command::NextTrack) {
                refresh(state);
            }
        }
        Command::ToggleFolderPlaylist => {
            state.drag = None;
            image_view::loupe_end(state);
            state.toggle_folder_playlist();
            refresh(state);
        }
        Command::RemoveFromQueue | Command::MoveQueueUp | Command::MoveQueueDown => {
            let Some(index) = state.folder_playlist.selected_entry() else {
                return;
            };
            let direction = match command {
                Command::MoveQueueUp => Some(false),
                Command::MoveQueueDown => Some(true),
                _ => None,
            };
            let top = state.folder_playlist.top_index();
            if let Some(selected) = state.edit_media_queue(index, direction) {
                refresh(state);
                state.folder_playlist.select_entry(selected, top);
            }
        }
        Command::PlaybackStop
        | Command::PlaybackOnce
        | Command::PlaybackRepeatList
        | Command::PlaybackRepeatFile
        | Command::ToggleShuffle => {
            let before = state.config.clone();
            let mut queue = state.config.queue;
            if let Some(mode) = command.playback_mode() {
                queue.mode = mode;
            } else {
                queue.shuffle = !queue.shuffle;
            }
            state.set_queue(queue);
            state.config.save(&before);
        }
        Command::ZoomIn | Command::ZoomOut => {
            if let Some(view) = view_size(state) {
                zoom_at(
                    state,
                    view,
                    command == Command::ZoomIn,
                    (view.0 / 2.0, view.1 / 2.0),
                );
            }
        }
        Command::ZoomActualSize | Command::Zoom200 | Command::Zoom300 => {
            if let (Some(img), Some(view)) = (state.image.clone(), view_size(state)) {
                let scale = match command {
                    Command::Zoom200 => 2.0,
                    Command::Zoom300 => 3.0,
                    _ => 1.0,
                };
                image_view::zoom_to(state, &img, view, scale, (view.0 / 2.0, view.1 / 2.0));
                refresh(state);
            }
        }
        Command::ZoomFit => {
            state.loupe = None;
            state.drag = None;
            state.zoom = ZoomMode::Fit;
            refresh(state);
        }
        Command::PanLeft => pan_by(state, hwnd, (1.0, 0.0)),
        Command::PanRight => pan_by(state, hwnd, (-1.0, 0.0)),
        Command::PanUp => pan_by(state, hwnd, (0.0, 1.0)),
        Command::PanDown => pan_by(state, hwnd, (0.0, -1.0)),
        Command::TogglePlay
        | Command::ToggleMute
        | Command::SeekStart
        | Command::SeekBack
        | Command::SeekForward
        | Command::KeyframeBack
        | Command::KeyframeForward
        | Command::VolumeUp
        | Command::VolumeDown => {
            let Some(media) = state.media.as_mut() else {
                return;
            };
            match command {
                Command::TogglePlay => media.toggle_play(),
                Command::ToggleMute => media.toggle_mute(),
                Command::SeekStart => media.seek_start(),
                Command::SeekBack | Command::SeekForward => {
                    let step = state.config.seek_step_sec as f64;
                    media.seek_by(command == Command::SeekForward, step)
                }
                Command::KeyframeBack | Command::KeyframeForward => {
                    media.seek_keyframe(command == Command::KeyframeForward)
                }
                _ => media.change_volume(command == Command::VolumeUp),
            }
            media.repaint_bar();
        }
    }
}

/// Another program is about to open: the user goes to it from the normal Lister.
/// Viewer timer of the slideshow.
const SLIDESHOW_TIMER_ID: usize = 0x4D56;

unsafe fn set_slideshow(state: &mut ViewerState, run: bool) {
    state.slideshow = run;
    if run {
        SetTimer(
            Some(state.hwnd),
            SLIDESHOW_TIMER_ID,
            state.config.slideshow_seconds.max(1) * 1000,
            None,
        );
    } else {
        let _ = KillTimer(Some(state.hwnd), SLIDESHOW_TIMER_ID);
    }
    if let Some(fs) = &state.overlay {
        fs.invalidate_panel();
    }
}

/// Reacts to an engine event or a player timer tick.
unsafe fn apply_effect(hwnd: HWND, effect: EventEffect) {
    let Some(state) = get_state(hwnd) else { return };
    match effect {
        EventEffect::Relayout => {
            if let Some(media) = &state.media {
                media.layout();
            }
            refresh(state);
        }
        EventEffect::RepaintBar => {
            if let Some(media) = &state.media {
                media.invalidate_bar();
            }
        }
        EventEffect::Ended => {
            if state.playback_ended() {
                refresh(state);
            } else if let Some(media) = &state.media {
                media.invalidate_bar();
            }
        }
        EventEffect::PreloadNext => state.preload_next(),
        EventEffect::None => {}
    }
}

unsafe fn zoom_at(state: &mut ViewerState, view: (f32, f32), zoom_in: bool, anchor: (f32, f32)) {
    if let Some(img) = state.image.clone() {
        image_view::zoom_step(state, &img, view, zoom_in, anchor);
        refresh(state);
    }
}

/// Pans a zoomed-in photo by `direction` (unit vector) times the DPI-scaled step.
unsafe fn pan_by(state: &mut ViewerState, hwnd: HWND, direction: (f32, f32)) {
    const STEP: f32 = 48.0;
    let step = STEP * gdi::dpi_scale(hwnd);
    let (Some(img), Some(view)) = (state.image.clone(), view_size(state)) else {
        return;
    };
    state.offset = (
        state.offset.0 + direction.0 * step,
        state.offset.1 + direction.1 * step,
    );
    image_view::clamp_offset(state, &img, view);
    redraw(hwnd);
}

unsafe fn select_video_audio_track(state: &mut ViewerState, id: i64) {
    if state
        .media
        .as_mut()
        .is_some_and(|m| m.select_audio_track(id))
    {
        sync_video_osd(state);
    }
}

use crate::dialog::PopupMenu;

unsafe fn show_audio_track_menu(hwnd: HWND) {
    let Some(state) = get_state(hwnd) else { return };
    let Some(media) = state.media.as_mut() else {
        return;
    };
    let tracks = media.audio_tracks_refreshed();
    if tracks.len() < 2 {
        return;
    }
    let anchor = media.audio_track_button_rect();
    if let Some(fs) = state.overlay.as_mut() {
        fs.reveal_cursor(hwnd);
    }
    let Some(menu) = PopupMenu::new() else {
        return;
    };
    for (i, track) in tracks.iter().enumerate() {
        menu.item(
            AUDIO_TRACK_CMD_BASE + i as u32,
            &track.menu_label(),
            track.selected,
        );
    }
    let (at, flags) = track_menu_position(anchor);
    let id = access::suspend(hwnd, || menu.track(hwnd, at, flags));

    if let Some(track) = id
        .checked_sub(AUDIO_TRACK_CMD_BASE)
        .and_then(|i| tracks.get(i as usize))
    {
        if let Some(state) = get_live_state(hwnd) {
            select_video_audio_track(state, track.id);
        }
    }
}

unsafe fn track_menu_position(anchor: Option<(HWND, RECT)>) -> (POINT, TRACK_POPUP_MENU_FLAGS) {
    match anchor {
        Some((host, rect)) => {
            let mut pt = POINT {
                x: rect.left,
                y: rect.top,
            };
            let _ = ClientToScreen(host, &mut pt);
            (
                pt,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            )
        }
        None => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            (pt, TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD)
        }
    }
}

unsafe fn subtitle_track_menu(tracks: &[SubtitleTrack], base: u32) -> Option<PopupMenu> {
    if tracks.is_empty() {
        return None;
    }
    let menu = PopupMenu::new()?;
    menu.item(
        base,
        tr("Turn off subtitles"),
        tracks.iter().all(|track| !track.selected),
    );
    for (i, track) in tracks.iter().enumerate() {
        menu.item(base + 1 + i as u32, &track.label, track.selected);
    }
    menu.separator();
    menu.item(
        Command::NextSubtitleTrack as u32,
        tr("Next subtitle track\tV"),
        false,
    );
    Some(menu)
}

unsafe fn select_subtitle_from_menu(
    hwnd: HWND,
    path: &Path,
    tracks: &[SubtitleTrack],
    base: u32,
    id: u32,
) -> bool {
    let Some(index) = id.checked_sub(base).filter(|&i| i as usize <= tracks.len()) else {
        return false;
    };
    let track = index.checked_sub(1).map(|i| tracks[i as usize].id);
    if let Some(state) = get_live_state(hwnd).filter(|state| state.file_path == path) {
        if let Some(Content::Video(v)) = state.media.as_ref().map(|m| &m.content) {
            v.select_subtitle_track(track);
        }
    }
    true
}

unsafe fn show_subtitle_track_menu(hwnd: HWND) {
    let Some(state) = get_state(hwnd) else { return };
    let Some(media) = state.media.as_ref() else {
        return;
    };
    let Content::Video(video) = &media.content else {
        return;
    };
    let tracks = video.subtitle_tracks();
    let Some(menu) = subtitle_track_menu(&tracks, AUDIO_TRACK_CMD_BASE) else {
        return;
    };
    let path = state.file_path.clone();
    let (at, flags) = track_menu_position(media.subtitle_track_button_rect());
    if let Some(fs) = state.overlay.as_mut() {
        fs.reveal_cursor(hwnd);
    }
    let id = access::suspend(hwnd, || menu.track(hwnd, at, flags));
    if id == Command::NextSubtitleTrack as u32 {
        if get_live_state(hwnd).is_some_and(|state| state.file_path == path) {
            execute(hwnd, Command::NextSubtitleTrack);
        }
    } else {
        select_subtitle_from_menu(hwnd, &path, &tracks, AUDIO_TRACK_CMD_BASE, id);
    }
}

unsafe fn show_context_menu(hwnd: HWND, screen: POINT) {
    let Some(state) = get_state(hwnd) else { return };
    let (fullscreen, media, queue) = (
        state.fullscreen.is_some(),
        state.media.is_some(),
        state.config.queue,
    );
    let video = state.media.as_ref().is_some_and(|m| m.is_video());
    let audio_tracks = if video {
        state
            .media
            .as_mut()
            .map(|m| m.audio_tracks_refreshed())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let subtitle_tracks = match state.media.as_ref().map(|m| &m.content) {
        Some(Content::Video(v)) => v.subtitle_tracks(),
        _ => Vec::new(),
    };
    let uses_mpv = matches!(
        state.media.as_ref().map(|m| &m.content),
        Some(Content::Video(v)) if v.uses_mpv()
    );
    let has_chapters = matches!(
        state.media.as_ref().map(|m| &m.content),
        Some(Content::Video(v)) if !v.chapters().is_empty()
    );
    let has_cover = matches!(
        state.media.as_ref().map(|m| &m.content),
        Some(Content::Audio(a)) if a.cover().is_some()
    );
    let animated = !media && state.is_animated();
    let subtitle_path = (!subtitle_tracks.is_empty()).then(|| state.file_path.clone());
    let subtitle_cmd_base = AUDIO_TRACK_CMD_BASE + audio_tracks.len() as u32;
    let osd = if video {
        state.config.osd.video()
    } else {
        state.config.osd.photo()
    };
    let gps = state.photo_gps().is_some();
    let pages = state.pages > 1;

    let Some(menu) = PopupMenu::new() else {
        return;
    };
    // Fullscreen hides the idle cursor: the menu needs it.
    if let Some(fs) = state.overlay.as_mut() {
        fs.reveal_cursor(hwnd);
    }
    let items = Command::MENU.iter().filter(|item| {
        item.is_none_or(|(cmd, _)| {
            cmd.available(media, video)
                && (cmd != Command::OpenMap || gps)
                && (cmd != Command::ToggleStatusBar || !fullscreen)
                && (cmd != Command::ToggleFolderPlaylist || state.folder_playlist_group().is_some())
                && (!matches!(
                    cmd,
                    Command::RemoveFromQueue | Command::MoveQueueUp | Command::MoveQueueDown
                ) || (state.enabled_folder_playlist_group().is_some()
                    && state.folder_playlist.selected_entry().is_some()))
                && (!matches!(cmd, Command::NextPage | Command::PreviousPage) || pages)
                && (!matches!(
                    cmd,
                    Command::ToggleAnimPause | Command::AnimFrameBack | Command::AnimFrameForward
                ) || animated)
                && (!matches!(cmd, Command::RotateLeft | Command::RotateRight)
                    || !media
                    || uses_mpv)
                && (cmd != Command::SaveAs || !media || has_cover)
        })
    });
    let mut previous_was_separator = true;
    for item in items {
        // Skip separators that would end up leading or doubled after filtering.
        if item.is_none() && previous_was_separator {
            continue;
        }
        previous_was_separator = item.is_none();
        match item {
            Some((cmd, label)) => {
                if *cmd == Command::NextAudioTrack {
                    if let Some(sub) = subtitle_track_menu(&subtitle_tracks, subtitle_cmd_base) {
                        menu.submenu(tr("Subtitles"), sub);
                    }
                }
                if *cmd == Command::NextAudioTrack && has_chapters {
                    if let Some(sub) = PopupMenu::new() {
                        sub.item(
                            Command::PrevChapter as u32,
                            tr("Previous chapter\tShift+Left"),
                            false,
                        );
                        sub.item(
                            Command::NextChapter as u32,
                            tr("Next chapter\tShift+Right"),
                            false,
                        );
                        menu.submenu(tr("Chapters"), sub);
                    }
                }
                if *cmd == Command::NextAudioTrack && audio_tracks.len() > 1 {
                    if let Some(sub) = PopupMenu::new() {
                        for (i, track) in audio_tracks.iter().enumerate() {
                            sub.item(
                                AUDIO_TRACK_CMD_BASE + i as u32,
                                &track.menu_label(),
                                track.selected,
                            );
                        }
                        sub.separator();
                        sub.item(Command::NextAudioTrack as u32, tr(label), false);
                        menu.submenu(tr("Audio track"), sub);
                    }
                } else if *cmd == Command::PlaybackStop {
                    if let Some(sub) = PopupMenu::new() {
                        for (command, mode) in Command::PLAYBACK_MODES {
                            sub.item(command as u32, mode.label(), mode == queue.mode);
                        }
                        menu.submenu(tr(label), sub);
                    }
                } else {
                    let checked = match cmd {
                        Command::ToggleFullscreen => fullscreen,
                        Command::ToggleOsd => osd,
                        Command::ToggleStatusBar => crate::status_bar::enabled(state),
                        Command::ToggleFolderPlaylist => {
                            state.enabled_folder_playlist_group().is_some()
                        }
                        Command::ToggleShuffle => queue.shuffle,
                        Command::ToggleKeepZoom => state.config.keep_zoom,
                        Command::ToggleCompare => state.compare.is_some(),
                        Command::ToggleCheckerboard => state.config.checkerboard,
                        Command::ToggleHistogram => state.show_histogram,
                        Command::ToggleColorPicker => state.color_picker,
                        Command::ToggleAnimPause => state.is_anim_paused(),
                        _ => false,
                    };
                    let label = if *cmd == Command::SaveAs && media {
                        n("Save cover as...\tCtrl+S")
                    } else {
                        cmd.media_label(media).unwrap_or(*label)
                    };
                    menu.item(*cmd as u32, tr(label), checked);
                }
                if *cmd == Command::NextAudioTrack && uses_mpv {
                    if let Some(sub) = PopupMenu::new() {
                        let current = state.config.deinterlace;
                        sub.item(
                            Command::DeinterlaceAuto as u32,
                            tr("Auto"),
                            current == crate::config::Deinterlace::Auto,
                        );
                        sub.item(
                            Command::DeinterlaceOn as u32,
                            tr("On"),
                            current == crate::config::Deinterlace::On,
                        );
                        sub.item(
                            Command::DeinterlaceOff as u32,
                            tr("Off"),
                            current == crate::config::Deinterlace::Off,
                        );
                        menu.submenu(tr("Deinterlace"), sub);
                    }
                }
            }
            None => menu.separator(),
        }
    }
    let id = access::suspend(hwnd, || {
        menu.track(
            hwnd,
            screen,
            TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
        )
    });

    if subtitle_path.is_some_and(|path| {
        select_subtitle_from_menu(hwnd, &path, &subtitle_tracks, subtitle_cmd_base, id)
    }) {
        return;
    }

    if let Some(track) = id
        .checked_sub(AUDIO_TRACK_CMD_BASE)
        .and_then(|i| audio_tracks.get(i as usize))
    {
        if let Some(state) = get_live_state(hwnd) {
            select_video_audio_track(state, track.id);
        }
    } else if let Some(cmd) =
        Command::from_raw(id as usize).filter(|_| get_live_state(hwnd).is_some())
    {
        execute(hwnd, cmd);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    mediares_core::ffi::guard(LRESULT(0), || unsafe {
        if msg == WM_NCDESTROY {
            navigation_keys::detach(hwnd);
        }
        // Only viewer handlers need exclusive access. Let Windows process its own
        // messages even during TrackPopupMenu, a modal dialog, or a fullscreen transition.
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            // WM_CLOSE can destroy the state and must wait for an active handler to finish.
            WM_CLOSE | WM_DESTROY | WM_NCDESTROY | WM_PAINT | WM_WINDOWPOSCHANGING
            | WM_MEDIA_EVENT | WM_OVERLAY_COMMAND | WM_MOUSELEAVE | WM_CONTACT_SHEET
            | WM_SEEK_PREVIEW | WM_DIR_SCANNED | WM_IMAGE_READY | WM_GIF_FRAME
            | WM_PLAYLIST_READY | WM_TIMER | WM_SHOWWINDOW | WM_APPCOMMAND | WM_SIZE
            | WM_RBUTTONUP | WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP | WM_CAPTURECHANGED
            | WM_LBUTTONDBLCLK | WM_SETCURSOR | WM_MOUSEWHEEL | WM_XBUTTONDOWN | WM_KEYDOWN
            | WM_SYSKEYDOWN | WM_NAVIGATION_KEY | WM_PLAYLIST_KEY | WM_COMMAND | WM_CONTEXTMENU
            | WM_SETTINGCHANGE | WM_THEMECHANGED
            | WM_FOLDER_PREVIEWS | WM_FOLDER_MOUSEMOVE | WM_FOLDER_RESIZE => {}
            _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
        }
        if let Some(result) = access::nested(hwnd, msg, wparam, lparam) {
            return if msg == WM_NCDESTROY {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            } else {
                result
            };
        }
        access::run(hwnd, LRESULT(0), || {
            handle_message(hwnd, msg, wparam, lparam)
        })
    })
}

unsafe fn handle_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !hdc.is_invalid() {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
                match get_state(hwnd) {
                    Some(state) if state.media.is_some() => {
                        let status_text = (crate::status_bar::height(state, h) > 0)
                            .then(|| media_status_bar_text(state));
                        let ViewerState {
                            media: Some(media),
                            config,
                            dark_mode,
                            status_font,
                            ..
                        } = state
                        else {
                            unreachable!()
                        };
                        let status = status_text.as_deref().map(|text| {
                            crate::media_view::StatusBarPaint {
                                text,
                                dark_mode: *dark_mode,
                                font: status_font,
                            }
                        });
                        media.paint(hdc, w, h, ps.rcPaint, config, status);
                    }
                    state => image_view::paint(hdc, state, w, h, ps.rcPaint),
                }
                let _ = EndPaint(hwnd, &ps);
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let ptr = crate::set_window_long_ptr(hwnd, GWLP_USERDATA, 0) as *mut ViewerState;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        WM_DESTROY => {
            // Shut the engine down while its surface window still exists.
            if let Some(state) = get_state(hwnd) {
                state.stop_animation();
                state.media = None;
            }
            crate::transport_bar::save_audio_level();
            return LRESULT(0);
        }
        _ => {}
    }

    let Some(state) = get_state(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };

    match msg {
        WM_WINDOWPOSCHANGING => {
            if let Some(pos) = (lparam.0 as *mut WINDOWPOS).as_mut() {
                fullscreen::pin(state, pos);
            }
        }
        WM_MEDIA_EVENT => {
            let effects = state
                .media
                .as_mut()
                .map(|media| media.on_events(wparam.0))
                .unwrap_or_default();
            for effect in effects {
                apply_effect(hwnd, effect);
            }
        }
        WM_OVERLAY_COMMAND => {
            if let Some(cmd) = Command::from_raw(wparam.0) {
                execute(hwnd, cmd);
            }
        }
        WM_MOUSELEAVE => {
            if let Some(media) = &state.media {
                media.hide_preview();
            } else if state.picker_cursor.take().is_some() {
                redraw(hwnd);
            }
        }
        WM_CONTACT_SHEET => {
            if let Some(media) = state.media.as_mut() {
                if let Some(text) = media
                    .contact_sheet
                    .as_ref()
                    .and_then(|task| task.take_message(wparam.0))
                {
                    media.contact_sheet = None;
                    media.show_status(text);
                }
            }
        }
        WM_SEEK_PREVIEW => {
            if let Some(media) = &state.media {
                media.preview_ready(wparam.0);
            }
        }
        // The folder's files arrived: the position in the caption, the neighbours to prefetch.
        WM_DIR_SCANNED => {
            if state.dir_scanned() {
                if state.enabled_folder_playlist_group().is_some() {
                    refresh(state);
                } else {
                    fullscreen::sync_overlay(state);
                    sync_video_osd(state);
                    update_title(state);
                    if (state.media.is_none() && state.config.osd.photo())
                        || crate::status_bar::enabled(state)
                    {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
        }
        WM_PLAYLIST_READY => {
            if state.playlist_scanned() {
                refresh(state);
            }
        }
        WM_IMAGE_READY => match state.image_ready() {
            Arrived::Photo => {
                if state.slideshow {
                    set_slideshow(state, true);
                }
                refresh(state);
            }
            // Sharper when zoomed in; nothing else changes.
            Arrived::Whole => redraw(hwnd),
            Arrived::Nothing => {}
        },
        WM_GIF_FRAME => {
            if state.on_gif_frame(wparam.0) {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_TIMER if wparam.0 == GIF_ANIM_TIMER_ID => {
            if !IsWindowVisible(hwnd).as_bool()
                || (!state.lister.is_invalid() && IsIconic(state.lister).as_bool())
            {
                state.defer_gif_tick();
            } else if state.on_gif_timer() {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
        WM_TIMER if wparam.0 == IMAGE_LOADING_TIMER_ID => {
            if state.on_loading_timer() {
                image_view::invalidate_loading(state);
            }
        }
        WM_TIMER if wparam.0 == TOAST_TIMER_ID => {
            if state.clear_toast() {
                redraw(hwnd);
            }
        }
        // A photo still decoding gets its full slideshow interval once it is shown.
        WM_TIMER if wparam.0 == SLIDESHOW_TIMER_ID && state.pending.is_some() => {}
        WM_TIMER if wparam.0 == SLIDESHOW_TIMER_ID => {
            // Stops by itself when a video / audio file was opened or there's no other photo.
            if state.shows_photo() && state.next_photo() && state.shows_photo() {
                refresh(state);
            } else {
                set_slideshow(state, false);
                update_title(state);
            }
        }
        WM_TIMER if wparam.0 == OVERLAY_TIMER_ID => {
            let busy = state.media.as_ref().is_some_and(|m| m.is_dragging());
            if let Some(fs) = state.overlay.as_mut() {
                fs.idle(hwnd, busy);
            }
        }
        WM_TIMER => {
            match state
                .media
                .as_mut()
                .and_then(|media| media.on_timer(wparam.0))
            {
                Some(effect) => apply_effect(hwnd, effect),
                None => return DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            let dark_mode = dialog::tc_dark_mode();
            if state.dark_mode != dark_mode {
                state.dark_mode = dark_mode;
                redraw(hwnd);
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        WM_SHOWWINDOW => {
            // Lister minimized: don't keep playing a video unseen (music may go on). Plain
            // hide/show pairs also come from SetParent when toggling fullscreen and must not pause.
            if wparam.0 == 0 && lparam.0 as u32 == SW_PARENTCLOSING.0 {
                if let Some(media) = state.media.as_ref().filter(|m| m.is_video()) {
                    media.pause();
                }
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        WM_APPCOMMAND if state.media.is_some() => {
            // Multimedia keys delivered as app commands (GET_APPCOMMAND_LPARAM).
            let code = ((lparam.0 >> 16) & 0x0FFF) as u32;
            let command = match code {
                11 => Some(Command::NextTrack),     // APPCOMMAND_MEDIA_NEXTTRACK
                12 => Some(Command::PreviousTrack), // APPCOMMAND_MEDIA_PREVIOUSTRACK
                14 => Some(Command::TogglePlay),    // APPCOMMAND_MEDIA_PLAY_PAUSE
                // MEDIA_PLAY / MEDIA_PAUSE (remotes with separate keys) set the state.
                46 | 47 => {
                    if let Some(media) = &state.media {
                        match code {
                            46 => media.transport().play(),
                            _ => media.pause(),
                        }
                        media.invalidate_bar();
                    }
                    return LRESULT(1);
                }
                _ => None,
            };
            match command {
                Some(cmd) => {
                    execute(hwnd, cmd);
                    return LRESULT(1);
                }
                None => return DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
        WM_SIZE => {
            folder_playlist::Panel::sync(state);
            if let Some(media) = &state.media {
                media.layout();
            }
            if let (Some(img), Some(view)) = (state.image.clone(), view_size(state)) {
                image_view::clamp_offset(state, &img, view);
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            update_title(state);
        }
        WM_COMMAND => {
            if let Some(idx) = state.folder_playlist.activated(wparam, lparam) {
                let _ = SetFocus(Some(hwnd));
                state.go_to(idx);
                refresh(state);
            }
        }
        WM_CONTEXTMENU if state.folder_playlist.owns(HWND(wparam.0 as *mut _)) => {
            let mut pt = point_from_lparam(lparam.0);
            if lparam.0 == -1 {
                let _ = GetCursorPos(&mut pt);
            }
            show_context_menu(hwnd, pt);
        }
        WM_FOLDER_PREVIEWS => {
            folder_playlist::Panel::preview_ready(state, HWND(wparam.0 as *mut _));
        }
        WM_FOLDER_RESIZE => {
            folder_playlist::Panel::resize(state, HWND(wparam.0 as *mut _), lparam.0 as i32);
        }
        WM_FOLDER_MOUSEMOVE if state.folder_playlist.owns(HWND(wparam.0 as *mut _)) => {
            if let Some(overlay) = &mut state.overlay {
                overlay.mouse_moved(hwnd);
            }
        }
        WM_RBUTTONUP => {
            let mut pt = point_from_lparam(lparam.0);
            let _ = ClientToScreen(hwnd, &mut pt);
            show_context_menu(hwnd, pt);
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(hwnd));
            let pt = point_from_lparam(lparam.0);
            if crate::status_bar::over(state, pt.y) {
                return LRESULT(0);
            }
            let loupe_scale = state.config.loupe_scale;
            if let Some(media) = state.media.as_mut() {
                match media.mouse_down(pt.x, pt.y) {
                    Click::Outside => {
                        if media.picture_down(pt.x, pt.y, loupe_scale) {
                            let _ = SetCapture(hwnd);
                        }
                    }
                    Click::Bar if media.is_dragging() => {
                        let _ = SetCapture(hwnd);
                    }
                    Click::Bar => {}
                    Click::Skip(forward) => execute(hwnd, Command::track(forward)),
                    Click::AudioTrack => execute(hwnd, Command::ChooseAudioTrack),
                    Click::SubtitleTrack => execute(hwnd, Command::ChooseSubtitleTrack),
                }
                return LRESULT(0);
            }
            let (Some(img), Some(view)) = (state.image.clone(), view_size(state)) else {
                return LRESULT(0);
            };
            if state.color_picker {
                if let Some(px) = image_view::sample_pixel(state, &img, view, (pt.x, pt.y)) {
                    let hex = px.hex();
                    if snapshot::copy_text_to_clipboard(hwnd, &hex) {
                        state.show_toast(format!("{}: {}", tr("Copied"), hex));
                    }
                }
                return LRESULT(0);
            }
            if state.zoom == ZoomMode::Fit {
                let at = image_view::to_view(state, (pt.x, pt.y));
                image_view::loupe_begin(state, &img, view, at);
                refresh(state);
            } else {
                state.drag = Some(Drag {
                    start: (pt.x, pt.y),
                    start_offset: state.offset,
                });
            }
            let _ = SetCapture(hwnd);
        }
        WM_MOUSEMOVE => {
            let pt = point_from_lparam(lparam.0);
            if let Some(fs) = state.overlay.as_mut() {
                fs.mouse_moved(hwnd);
            }
            if let Some(media) = state.media.as_mut() {
                if !media.picture_move(pt.x, pt.y) {
                    media.mouse_move(pt.x, pt.y);
                }
                return LRESULT(0);
            }
            let (Some(img), Some(view)) = (state.image.clone(), view_size(state)) else {
                return LRESULT(0);
            };
            if let Some(drag) = state.drag {
                state.offset = (
                    drag.start_offset.0 + (pt.x - drag.start.0) as f32,
                    drag.start_offset.1 + (pt.y - drag.start.1) as f32,
                );
                image_view::clamp_offset(state, &img, view);
                redraw(hwnd);
            } else if state.loupe.is_some() {
                let at = image_view::to_view(state, (pt.x, pt.y));
                image_view::loupe_follow(state, &img, view, at);
                redraw(hwnd);
            } else if state.color_picker {
                if crate::status_bar::over(state, pt.y) {
                    if state.picker_cursor.take().is_some() {
                        redraw(hwnd);
                    }
                    return LRESULT(0);
                }
                state.picker_cursor = Some((pt.x, pt.y));
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut track);
                redraw(hwnd);
            }
        }
        WM_LBUTTONUP => {
            // Released after the button's work is done: losing the capture ends it otherwise
            // (see WM_CAPTURECHANGED).
            if let Some(media) = state.media.as_mut() {
                if media.is_dragging() {
                    media.mouse_up(point_from_lparam(lparam.0).x);
                }
                media.picture_up();
            } else {
                state.drag = None;
                if image_view::loupe_end(state) {
                    refresh(state);
                }
            }
            let _ = ReleaseCapture();
        }
        // Another window took the mouse (a menu, Alt+Tab, a dialog): the button may come up
        // elsewhere, so whatever it was doing ends here.
        WM_CAPTURECHANGED if HWND(lparam.0 as *mut _) != hwnd => {
            let pt = cursor_in(hwnd);
            if let Some(media) = state.media.as_mut() {
                media.capture_lost(pt.x);
            } else {
                state.drag = None;
                if image_view::loupe_end(state) {
                    refresh(state);
                }
            }
        }
        WM_LBUTTONDBLCLK => {
            let pt = point_from_lparam(lparam.0);
            if crate::status_bar::over(state, pt.y) {
                return LRESULT(0);
            }
            if let Some(media) = state.media.as_mut() {
                match media.mouse_down(pt.x, pt.y) {
                    // The first click of the pair played or paused: undo that (not after holding
                    // the button for the loupe).
                    Click::Outside => {
                        if media.take_click_toggled() {
                            media.toggle_play();
                        }
                        execute(hwnd, Command::ToggleFullscreen);
                    }
                    Click::Bar if media.is_dragging() => {
                        let _ = SetCapture(hwnd);
                    }
                    Click::Bar => {}
                    Click::Skip(forward) => execute(hwnd, Command::track(forward)),
                    Click::AudioTrack => execute(hwnd, Command::ChooseAudioTrack),
                    Click::SubtitleTrack => execute(hwnd, Command::ChooseSubtitleTrack),
                }
                return LRESULT(0);
            }
            let _ = ReleaseCapture();
            execute(hwnd, Command::ToggleFullscreen);
        }
        WM_SETCURSOR => {
            // Fullscreen and idle: no cursor over the picture.
            if state.overlay.as_ref().is_some_and(|fs| fs.cursor_hidden()) {
                SetCursor(None);
                return LRESULT(1);
            }
            let on_status_bar =
                state.drag.is_none() && crate::status_bar::over(state, cursor_in(hwnd).y);
            let cursor = if state.drag.is_some() {
                IDC_SIZEALL
            } else if on_status_bar {
                IDC_ARROW
            } else if state.color_picker && state.media.is_none() {
                IDC_CROSS
            } else if state.zoom != ZoomMode::Fit {
                IDC_HAND
            } else {
                IDC_ARROW
            };
            if let Ok(c) = LoadCursorW(None, cursor) {
                SetCursor(Some(c));
                return LRESULT(1);
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let mut pt = point_from_lparam(lparam.0);
            let _ = ScreenToClient(hwnd, &mut pt);
            if state.folder_playlist.scroll_at(pt.x, pt.y, wparam, lparam) {
                return LRESULT(0);
            }
            // Over the picture the wheel pages through the files (and the pages of a photo), and
            // Ctrl+wheel zooms photos (or the other way round, a setting); volume is the wheel over
            // the transport bar, or Ctrl+wheel there.
            let volume = state
                .media
                .as_ref()
                .is_some_and(|m| ctrl_down() || m.over_bar(pt.x, pt.y));
            // The wheel over a song text that doesn't fit scrolls it, by as much as it turned.
            if !volume
                && state
                    .media
                    .as_mut()
                    .and_then(|m| m.audio_mut())
                    .is_some_and(|a| a.scroll_lyrics(pt.x, pt.y, delta))
            {
                return LRESULT(0);
            }
            let notches = wheel_notches(&mut state.wheel_rest, delta);
            let up = notches > 0;
            let photo = state.media.is_none();
            let command = match (volume, photo && (ctrl_down() != state.config.wheel_zoom)) {
                (true, _) if up => Some(Command::VolumeUp),
                (true, _) => Some(Command::VolumeDown),
                (false, true) => None,
                (false, false) => Some(match (up, photo) {
                    (false, true) => Command::NextPage,
                    (true, true) => Command::PreviousPage,
                    (false, false) => Command::Next,
                    (true, false) => Command::Previous,
                }),
            };
            for _ in 0..notches.unsigned_abs().min(MAX_WHEEL_NOTCHES) {
                match command {
                    Some(cmd) => execute(hwnd, cmd),
                    None => {
                        let Some(state) = get_state(hwnd) else { break };
                        if let Some(view) = view_size(state) {
                            let (x, y) = image_view::to_view(state, (pt.x, pt.y));
                            zoom_at(state, view, up, (x as f32, y as f32));
                        }
                    }
                }
            }
        }
        WM_XBUTTONDOWN => {
            match (wparam.0 >> 16) & 0xFFFF {
                1 => execute(hwnd, Command::Previous),
                2 => execute(hwnd, Command::Next),
                _ => {}
            }
            return LRESULT(1);
        }
        WM_NAVIGATION_KEY => {
            execute(
                hwnd,
                if wparam.0 == 0x4E {
                    Command::Next
                } else {
                    Command::Previous
                },
            );
        }
        WM_PLAYLIST_KEY | WM_KEYDOWN
            if wparam.0 == 0x09 && (msg == WM_PLAYLIST_KEY || !ctrl_down()) =>
        {
            if !state
                .folder_playlist
                .toggle_focus(hwnd, lparam.0 & (1 << 30) != 0)
            {
                forward_to_lister(state, wparam, lparam);
            }
        }
        WM_PLAYLIST_KEY => {
            if state.folder_playlist_group().is_none() {
                forward_to_lister(state, wparam, lparam);
            } else if lparam.0 & (1 << 30) == 0 {
                execute(hwnd, Command::ToggleFolderPlaylist);
            }
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let zoomed = state.media.is_none() && state.zoom != ZoomMode::Fit;
            if vk == VK_ESCAPE && state.color_picker && state.media.is_none() {
                state.color_picker = false;
                state.picker_cursor = None;
                redraw(hwnd);
            } else if vk == VK_ESCAPE && state.fullscreen.is_some() {
                execute(hwnd, Command::ToggleFullscreen);
            } else if let Some(cmd) =
                Command::from_key(vk, ctrl_down(), shift_down(), state.media.is_some(), zoomed)
            {
                if cmd == Command::ToggleFolderPlaylist {
                    if state.folder_playlist_group().is_none() {
                        forward_to_lister(state, wparam, lparam);
                    } else if lparam.0 & (1 << 30) == 0 {
                        execute(hwnd, cmd);
                    }
                    return LRESULT(0);
                }
                execute(hwnd, cmd);
                if matches!(
                    cmd,
                    Command::SeekBack
                        | Command::SeekForward
                        | Command::KeyframeBack
                        | Command::KeyframeForward
                ) {
                    drop_key_repeats(hwnd, vk);
                }
            } else {
                forward_to_lister(state, wparam, lparam);
            }
        }
        WM_SYSKEYDOWN if (wparam.0 as u16) == 0x0D && (lparam.0 & (1 << 29)) != 0 => {
            execute(hwnd, Command::ShowExif);
        }
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

/// Most steps one wheel message makes (a fast flick of a free-spinning wheel).
const MAX_WHEEL_NOTCHES: u32 = 10;

/// Whole notches turned with `delta` (`WM_MOUSEWHEEL`; up is positive); the rest stays in `rest`
/// for the next message: touchpads and smooth wheels send a fraction of a notch at a time. A turn
/// the other way starts afresh.
fn wheel_notches(rest: &mut i32, delta: i16) -> i32 {
    const WHEEL_DELTA: i32 = 120;
    let delta = i32::from(delta);
    if (*rest > 0 && delta < 0) || (*rest < 0 && delta > 0) {
        *rest = 0;
    }
    *rest += delta;
    let notches = *rest / WHEEL_DELTA;
    *rest -= notches * WHEEL_DELTA;
    notches
}

/// The cursor in `hwnd`'s client coordinates.
unsafe fn cursor_in(hwnd: HWND) -> POINT {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = ScreenToClient(hwnd, &mut pt);
    pt
}

unsafe fn ctrl_down() -> bool {
    GetKeyState(VK_CONTROL.0 as i32) < 0
}

unsafe fn shift_down() -> bool {
    GetKeyState(VK_SHIFT.0 as i32) < 0
}

pub unsafe fn print_external(hwnd: HWND, printer: Option<&str>, margins: Option<RECT>) -> bool {
    access::run(hwnd, false, || print(hwnd, printer, margins))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_viewer_handler_allows_deactivation_and_capture_cancellation() {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
        use windows::Win32::UI::WindowsAndMessaging::{
            SendMessageW, WM_CANCELMODE, WM_NCACTIVATE, WS_POPUP,
        };

        unsafe {
            register_class();
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS_NAME,
                None,
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(module()),
                None,
            )
            .unwrap();
            let (can_deactivate, capture_released) = access::run(hwnd, (false, false), || {
                // FALSE wParam deactivates the viewer. FALSE return vetoes the change.
                let deactivated =
                    SendMessageW(hwnd, WM_NCACTIVATE, Some(WPARAM(0)), Some(LPARAM(-1))).0 != 0;
                SetCapture(hwnd);
                assert_eq!(GetCapture(), hwnd);
                SendMessageW(hwnd, WM_CANCELMODE, None, None);
                (deactivated, GetCapture().is_invalid())
            });
            DestroyWindow(hwnd).unwrap();
            assert!(can_deactivate);
            assert!(capture_released);
        }
    }

    #[test]
    fn ctrl_combinations_go_to_lister() {
        assert_eq!(
            Command::from_key(0x50, false, false, false, false),
            Some(Command::Previous)
        ); // P
        assert_eq!(Command::from_key(0x50, true, false, false, false), None); // Ctrl+P: print in Lister
        assert_eq!(
            Command::from_key(0x43, true, false, false, false),
            Some(Command::Copy)
        ); // Ctrl+C: the picture
        assert_eq!(
            Command::from_key(0x53, false, true, true, false),
            Some(Command::SaveFrame)
        ); // Shift+S
        assert_eq!(
            Command::from_key(0x53, false, false, true, false),
            Some(Command::ShowSettings)
        ); // S
        assert_eq!(
            Command::from_key(0xBB, true, false, false, false),
            Some(Command::ZoomIn)
        );
        for (vk, zoom) in [
            (0x30, Command::ZoomFit),
            (0x31, Command::ZoomActualSize),
            (0x62, Command::Zoom200),
            (0x33, Command::Zoom300),
        ] {
            assert_eq!(Command::from_key(vk, true, false, false, false), Some(zoom));
        }
        assert_eq!(Command::from_key(0x31, false, false, false, false), None); // 1: Lister's text mode
        for media in [false, true] {
            assert_eq!(
                Command::from_key(0x73, false, false, media, false),
                Some(Command::OpenInEditor)
            ); // F4
            assert_eq!(
                Command::from_key(0x0D, true, false, media, false),
                Some(Command::ShowInFolder)
            ); // Ctrl+Enter
        }
        assert_eq!(
            Command::from_key(0x0D, false, false, false, false),
            Some(Command::ToggleFullscreen)
        ); // Enter
    }

    #[test]
    fn video_keys_override_navigation() {
        assert_eq!(
            Command::from_key(0x20, false, false, true, false),
            Some(Command::TogglePlay)
        ); // Space
        assert_eq!(
            Command::from_key(0x20, false, false, false, false),
            Some(Command::Next)
        );
        assert_eq!(
            Command::from_key(0x27, false, false, true, false),
            Some(Command::SeekForward)
        ); // Right
        assert_eq!(
            Command::from_key(0x26, false, false, true, false),
            Some(Command::KeyframeForward)
        ); // Up
        assert_eq!(
            Command::from_key(0x28, false, false, true, false),
            Some(Command::KeyframeBack)
        ); // Down
        assert_eq!(
            Command::from_key(0xBB, false, false, true, false),
            Some(Command::VolumeUp)
        ); // '+'
        assert_eq!(
            Command::from_key(0xBB, false, false, false, false),
            Some(Command::ZoomIn)
        ); // '+' on a photo
        assert_eq!(
            Command::from_key(0x22, false, false, true, false),
            Some(Command::Next)
        ); // PgDn still navigates
        assert_eq!(
            Command::from_key(0x4E, false, false, true, false),
            Some(Command::Next)
        ); // N
        assert_eq!(
            Command::from_key(0xB0, false, false, true, false),
            Some(Command::NextTrack)
        ); // media key
        assert_eq!(
            Command::from_key(0xB3, true, false, true, false),
            Some(Command::TogglePlay)
        );
        assert_eq!(Command::from_key(0xB0, false, false, false, false), None); // photos: to the Lister
    }

    #[test]
    fn photo_and_video_tool_keys() {
        assert_eq!(
            Command::from_key(0x52, false, false, false, false),
            Some(Command::RotateRight)
        ); // R
        assert_eq!(
            Command::from_key(0x4C, false, false, false, false),
            Some(Command::RotateLeft)
        ); // L
        assert_eq!(
            Command::from_key(0x2E, false, false, false, false),
            Some(Command::Delete)
        ); // Del
        assert_eq!(
            Command::from_key(0x2E, false, false, true, false),
            Some(Command::Delete)
        );
        assert_eq!(
            Command::from_key(0xDD, false, false, true, false),
            Some(Command::Faster)
        ); // ]
        assert_eq!(
            Command::from_key(0xBC, false, false, true, false),
            Some(Command::FrameBack)
        ); // ,
        assert_eq!(
            Command::from_key(0xBE, false, false, false, false),
            Some(Command::AnimFrameForward)
        ); // '.' steps frames on animated photos
        assert_eq!(
            Command::from_key(0x4B, false, false, false, false),
            Some(Command::ToggleAnimPause)
        ); // K
        assert_eq!(
            Command::from_key(0x48, false, false, false, false),
            Some(Command::FlipHorizontal)
        ); // H
        assert_eq!(
            Command::from_key(0x48, false, true, false, false),
            Some(Command::ToggleHistogram)
        ); // Shift+H
        assert_eq!(
            Command::from_key(0x56, false, false, false, false),
            Some(Command::FlipVertical)
        ); // V on photo
        assert_eq!(
            Command::from_key(0x54, false, false, false, false),
            Some(Command::ToggleCheckerboard)
        ); // T
        assert_eq!(
            Command::from_key(0x49, false, false, false, false),
            Some(Command::ToggleColorPicker)
        ); // I
        assert_eq!(
            Command::from_key(0x24, false, false, false, false),
            Some(Command::FirstFile)
        ); // Home
        assert_eq!(
            Command::from_key(0x23, false, false, false, false),
            Some(Command::LastFile)
        ); // End
        assert_eq!(
            Command::from_key(0x24, false, false, true, false),
            Some(Command::FirstFile)
        ); // Home on media
        assert_eq!(
            Command::from_key(0x23, false, false, true, false),
            Some(Command::LastFile)
        ); // End on media
        assert_eq!(
            Command::from_key(0x30, false, false, true, false),
            Some(Command::SeekStart)
        ); // 0 on media
        assert_eq!(
            Command::from_key(0x24, false, true, true, false),
            Some(Command::SeekStart)
        ); // Shift+Home on media
        assert_eq!(
            Command::from_key(0x56, false, false, true, false),
            Some(Command::NextSubtitleTrack)
        ); // V on video
        assert_eq!(
            Command::from_key(0x25, false, true, true, false),
            Some(Command::PrevChapter)
        ); // Shift+Left
        assert_eq!(
            Command::from_key(0x27, false, true, true, false),
            Some(Command::NextChapter)
        ); // Shift+Right
        assert_eq!(
            Command::from_key(0x53, true, false, true, false),
            Some(Command::SaveAs)
        ); // Ctrl+S (cover on audio)
    }

    #[test]
    fn zoomed_photo_arrows_pan_instead_of_paging() {
        for (vk, pan) in [
            (0x25, Command::PanLeft),
            (0x27, Command::PanRight),
            (0x26, Command::PanUp),
            (0x28, Command::PanDown),
        ] {
            assert_eq!(Command::from_key(vk, false, false, false, true), Some(pan));
            // Not zoomed: the same arrows page through files as usual.
            assert_ne!(Command::from_key(vk, false, false, false, false), Some(pan));
            // Ctrl+arrow is never claimed for panning (and today isn't bound to anything).
            assert_eq!(Command::from_key(vk, true, false, false, true), None);
        }
        // `zoomed` never applies with media playing (video/audio has no photo zoom).
        assert_eq!(
            Command::from_key(0x25, false, false, true, true),
            Some(Command::SeekBack)
        );
    }

    #[test]
    fn photo_arrows_turn_pages_up_and_down_go_to_files() {
        let key = |vk| Command::from_key(vk, false, false, false, false);
        assert_eq!(key(0x27), Some(Command::NextPage)); // Right
        assert_eq!(key(0x25), Some(Command::PreviousPage)); // Left
        assert_eq!(key(0x28), Some(Command::Next)); // Down
        assert_eq!(key(0x26), Some(Command::Previous)); // Up
        assert_eq!(key(0x22), Some(Command::Next)); // PgDn
                                                    // Pages are a photo's: on audio/video the arrows seek.
        assert!(!Command::NextPage.available(true, false));
    }

    #[test]
    fn wheel_fractions_add_up_to_notches() {
        let mut rest = 0;
        // A touchpad: a notch over several messages.
        let steps: Vec<i32> = [30, 30, 30, 30, 30]
            .map(|d| wheel_notches(&mut rest, d))
            .into();
        assert_eq!(steps, [0, 0, 0, 1, 0]);
        assert_eq!(rest, 30);
        // Turned back: the rest of the other way is dropped.
        assert_eq!(wheel_notches(&mut rest, -60), 0);
        assert_eq!(wheel_notches(&mut rest, -60), -1);
        // A mouse: a notch per message, two in a fast one.
        assert_eq!(wheel_notches(&mut rest, -120), -1);
        assert_eq!(wheel_notches(&mut rest, 240), 2);
        assert_eq!(rest, 0);
    }

    #[test]
    fn ctrl_page_keys_turn_pages_even_when_zoomed() {
        for zoomed in [false, true] {
            assert_eq!(
                Command::from_key(0x22, true, false, false, zoomed),
                Some(Command::NextPage)
            );
            assert_eq!(
                Command::from_key(0x21, true, false, false, zoomed),
                Some(Command::PreviousPage)
            );
        }
        // Audio / video: Ctrl+PgDn stays the Lister's.
        assert_eq!(Command::from_key(0x22, true, false, true, false), None);
    }

    #[test]
    fn photo_keys_do_not_apply_to_media() {
        // Z, H, T, I: their commands exist for photos only (`execute` ignores them elsewhere).
        for vk in [0x5A, 0x48, 0x54, 0x49] {
            let cmd = Command::from_key(vk, false, false, true, false).expect("mapped");
            assert!(cmd.available(false, false), "{cmd:?} on a photo");
            assert!(!cmd.available(true, true), "{cmd:?} on a video");
        }
        // E is available on photos, videos, and audio.
        let info = Command::from_key(0x45, false, false, true, false).expect("mapped");
        assert!(
            info.available(false, false)
                && info.available(true, true)
                && info.available(true, false)
        );
        // Speed keys now work on both video and audio; frame-step stays video-only.
        let faster = Command::from_key(0xDD, false, false, true, false).expect("mapped");
        assert!(faster.available(true, true) && faster.available(true, false));
        let frame_step = Command::from_key(0xBE, false, false, true, false).expect("mapped");
        assert!(frame_step.available(true, true) && !frame_step.available(true, false));

        // Home/End work on video and audio, not only images.
        let home = Command::from_key(0x24, false, false, false, false).expect("mapped");
        let end = Command::from_key(0x23, false, false, false, false).expect("mapped");
        assert!(home.available(true, true) && home.available(true, false));
        assert!(end.available(true, true) && end.available(true, false));
    }

    #[test]
    fn every_command_round_trips_through_posted_messages() {
        for (cmd, _) in Command::MENU.iter().flatten() {
            assert_eq!(Command::from_raw(*cmd as usize), Some(*cmd));
        }
    }

    #[test]
    fn raw_values_outside_the_commands() {
        assert_eq!(Command::from_raw(0), None);
        assert_eq!(Command::from_raw(Command::ALL.len() + 1), None);
        assert_eq!(Command::from_raw(1), Some(Command::ToggleFullscreen));
        for value in 1..=Command::ALL.len() {
            assert_eq!(Command::from_raw(value).map(|c| c as usize), Some(value));
        }
    }
}
