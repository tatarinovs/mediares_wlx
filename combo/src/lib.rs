//! Combo Total Commander plugin: WDX content fields + WLX Lister viewer in one DLL.

// Exported `unsafe extern` functions follow the TC plugin API contract (valid pointers/handles from TC).
#![allow(clippy::missing_safety_doc)]

mod audio_view;
mod config;
mod contact_sheet;
mod dialog;
mod exif_dialog;
mod file_actions;
mod fp_env;
mod icon_sheet;
mod fullscreen;
mod gdi;
mod gif_anim;
mod histogram;
mod i18n;
mod image_cache;
mod image_view;
mod media_events;
mod media_view;
mod osd_template;
mod osd_template_dialog;
mod overlay;
mod playback_audio;
mod playback_mpv;
mod playback_video;
mod playlist;
mod print;
mod resume;
mod save_as;
mod seek_preview;
mod settings_dialog;
mod shortcut;
mod smooth;
mod snapshot;
mod state;
mod status_bar;
mod tc_register;
mod transport_bar;
mod video_view;
mod window;
mod wsola;

use std::os::raw::{c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use mediares_core::ffi::{guard, pstr_to_path, pwstr_to_path, write_ansi};
use mediares_core::probe::{MediaType, detect_extensions};
use mediares_core::tc_api::*;
use windows::Win32::Foundation::{HINSTANCE, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Gdi::HBITMAP;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};
use windows::core::BOOL;
use windows::core::PCWSTR;

const DLL_PROCESS_ATTACH: u32 = 1;

static MODULE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Handle of this DLL (window classes are registered against it, not against the host exe).
pub(crate) fn module() -> HINSTANCE {
    HINSTANCE(MODULE.load(Ordering::Relaxed))
}

#[inline]
pub(crate) unsafe fn get_window_long_ptr(
    hwnd: HWND,
    index: windows::Win32::UI::WindowsAndMessaging::WINDOW_LONG_PTR_INDEX,
) -> isize {
    windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, index) as isize
}

#[inline]
pub(crate) unsafe fn set_window_long_ptr(
    hwnd: HWND,
    index: windows::Win32::UI::WindowsAndMessaging::WINDOW_LONG_PTR_INDEX,
    value: isize,
) -> isize {
    #[cfg(target_pointer_width = "32")]
    {
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(hwnd, index, value as i32)
            as isize
    }
    #[cfg(not(target_pointer_width = "32"))]
    {
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(hwnd, index, value)
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(hinst: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(hinst.0, Ordering::Relaxed);
        // Never unmapped: Media Foundation finishes a media engine's shutdown on its own threads and
        // calls back into our notify object after the Lister closed, and the decoder pool threads
        // stay parked in our code. If TC's `FreeLibrary` unmapped the DLL, those threads would
        // execute freed memory — an access violation that leaves TC hanging in error reporting.
        let mut pinned = HMODULE::default();
        let _ = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            PCWSTR(DllMain as *const () as *const u16),
            &mut pinned,
        );
    }
    BOOL(1)
}

// ==========================================
// Total Commander WDX (Content Plugin) API
// ==========================================

mediares_core::export_content_plugin!(init = init_formats);

// ==========================================
// Total Commander WLX (Lister Plugin) API
// ==========================================

/// With libmpv installed, recognize its additional formats and register it for photo decoding.
pub(crate) fn init_formats() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if playback_mpv::dll_present() {
            mediares_core::probe::enable_mpv_formats();
            mediares_core::image_decode::set_external_decoder(
                playback_mpv::PICTURE_EXTS,
                playback_mpv::HEIF_EXTS,
                playback_mpv::picture,
            );
            mediares_core::cache::set_meta_fallback(mediares_core::cache::MetaFallback {
                video: playback_mpv::video_meta,
                audio: playback_mpv::audio_meta,
            });
        }
    });
}

/// Photos, video, audio, M3U playlists, and extensionless files (checked by content).
pub(crate) fn wlx_detect_string() -> &'static str {
    static S: OnceLock<String> = OnceLock::new();
    init_formats();
    S.get_or_init(|| {
        let exts = detect_extensions(&[
            MediaType::StandardImage,
            MediaType::RawImage,
            MediaType::PsdImage,
            MediaType::Video,
            MediaType::Audio,
            MediaType::Playlist,
        ]);
        format!("MULTIMEDIA & (EXT=\"\" | EXT=\"LNK\" | {})", exts)
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListGetDetectString(detect_string: *mut c_char, max_len: c_int) {
    guard((), || unsafe {
        write_ansi(detect_string, max_len.max(0) as usize, wlx_detect_string());
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListSetDefaultParams(dps: *mut ListDefaultParamStruct) {
    guard((), || unsafe {
        if !dps.is_null() && (*dps.cast::<i32>()) >= size_of::<ListDefaultParamStruct>() as i32 {
            let dps = &*dps;
            if dps.default_ini_name.contains(&0) {
                if let Some(ini) = pstr_to_path(dps.default_ini_name.as_ptr()) {
                    config::set_tc_ini_path(&ini);
                }
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListLoadW(
    parent_win: HWND,
    file_to_load: *const u16,
    show_flags: c_int,
) -> HWND {
    guard(HWND::default(), || unsafe {
        load(parent_win, pwstr_to_path(file_to_load), show_flags)
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListLoad(
    parent_win: HWND,
    file_to_load: *const c_char,
    show_flags: c_int,
) -> HWND {
    guard(HWND::default(), || unsafe {
        load(parent_win, pstr_to_path(file_to_load), show_flags)
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListLoadNextW(
    parent_win: HWND,
    list_win: HWND,
    file_to_load: *const u16,
    show_flags: c_int,
) -> c_int {
    guard(LISTPLUGIN_ERROR, || unsafe {
        load_next(
            parent_win,
            list_win,
            pwstr_to_path(file_to_load),
            show_flags,
        )
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListLoadNext(
    parent_win: HWND,
    list_win: HWND,
    file_to_load: *const c_char,
    show_flags: c_int,
) -> c_int {
    guard(LISTPLUGIN_ERROR, || unsafe {
        load_next(parent_win, list_win, pstr_to_path(file_to_load), show_flags)
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListCloseWindow(list_win: HWND) {
    guard((), || unsafe { window::close_viewer(list_win) })
}

/// TC consumes some Lister hotkeys itself (e.g. `F` = "fit image to window") and reports them
/// here as `LC_NEWPARAMS` instead of passing the key to the plugin window.
#[no_mangle]
pub unsafe extern "system" fn ListSendCommand(
    list_win: HWND,
    command: c_int,
    parameter: c_int,
) -> c_int {
    guard(LISTPLUGIN_ERROR, || unsafe {
        if window::send_command(list_win, command, parameter) {
            LISTPLUGIN_OK
        } else {
            LISTPLUGIN_ERROR
        }
    })
}

/// Lister's File > Print (Ctrl+P): the picture on screen, with the margins TC passes.
#[no_mangle]
pub unsafe extern "system" fn ListPrintW(
    list_win: HWND,
    _file_to_print: *const u16,
    def_printer: *const u16,
    _print_flags: c_int,
    margins: *const RECT,
) -> c_int {
    guard(LISTPLUGIN_ERROR, || unsafe {
        let printer = pwstr_to_path(def_printer).map(|s| s.to_string_lossy().into_owned());
        print_result(window::print_external(
            list_win,
            printer.as_deref(),
            margins.as_ref().copied().map(print::tc_margins),
        ))
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListPrint(
    list_win: HWND,
    _file_to_print: *const c_char,
    def_printer: *const c_char,
    _print_flags: c_int,
    margins: *const RECT,
) -> c_int {
    guard(LISTPLUGIN_ERROR, || unsafe {
        let printer = pstr_to_path(def_printer).map(|s| s.to_string_lossy().into_owned());
        print_result(window::print_external(
            list_win,
            printer.as_deref(),
            margins.as_ref().copied().map(print::tc_margins),
        ))
    })
}

fn print_result(printed: bool) -> c_int {
    if printed {
        LISTPLUGIN_OK
    } else {
        LISTPLUGIN_ERROR
    }
}

/// Thumbnail view of TC: a picture for the file fitted into `width` x `height` (the photo, a video
/// frame, the album art). Called on a background thread; TC takes ownership of the bitmap.
#[no_mangle]
pub unsafe extern "system" fn ListGetPreviewBitmapW(
    file_to_load: *const u16,
    width: c_int,
    height: c_int,
    _content_buf: *const c_char,
    _content_buf_len: c_int,
) -> HBITMAP {
    guard(HBITMAP::default(), || unsafe {
        preview_bitmap(pwstr_to_path(file_to_load), width, height)
    })
}

#[no_mangle]
pub unsafe extern "system" fn ListGetPreviewBitmap(
    file_to_load: *const c_char,
    width: c_int,
    height: c_int,
    _content_buf: *const c_char,
    _content_buf_len: c_int,
) -> HBITMAP {
    guard(HBITMAP::default(), || unsafe {
        preview_bitmap(pstr_to_path(file_to_load), width, height)
    })
}

unsafe fn preview_bitmap(path: Option<PathBuf>, width: c_int, height: c_int) -> HBITMAP {
    let _fp = fp_env::Scope::new();
    init_formats();
    let (Some(path), Ok(w), Ok(h)) = (
        path.and_then(shortcut::MediaEntry::resolve),
        u32::try_from(width),
        u32::try_from(height),
    ) else {
        return HBITMAP::default();
    };
    snapshot::thumbnail(&path.target, w, h)
        .and_then(|img| snapshot::to_hbitmap(&img))
        .unwrap_or_default()
}

unsafe fn load(parent: HWND, path: Option<PathBuf>, show_flags: c_int) -> HWND {
    init_formats();
    path.and_then(|p| window::create_viewer(parent, &p, show_flags))
        .unwrap_or_default()
}

unsafe fn load_next(
    parent: HWND,
    list_win: HWND,
    path: Option<PathBuf>,
    show_flags: c_int,
) -> c_int {
    init_formats();
    match path {
        Some(p) if window::load_next(parent, list_win, &p, show_flags) => LISTPLUGIN_OK,
        _ => LISTPLUGIN_ERROR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wlx_detect_string_includes_extensionless_and_fits_tc_limit() {
        let s = wlx_detect_string();
        assert!(s.contains("EXT=\"\""));
        assert!(s.len() < 2048);
    }
}
