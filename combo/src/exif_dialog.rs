//! Modal dialog showing file metadata for photos, videos, and audio.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use mediares_core::audio_tags::{read_tags, AudioTags};
use mediares_core::cache::{
    get_audio_meta, get_exif, get_image_extra, get_image_size, get_pixel_format, get_video_meta,
    get_video_tags,
};
use mediares_core::exif::ExifInfo;
use mediares_core::image_decode::PixelFormat;
use mediares_core::image_meta::ImageExtraMeta;
use mediares_core::mf_audio::AudioStreamMeta;
use mediares_core::probe::{probe_file_or_content, MediaType};
use mediares_core::video_frame::{detect_video_container, VideoMeta};
use mediares_core::video_tags::VideoTags;
use windows::core::HSTRING;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetDlgItem, MessageBoxW, MoveWindow, PostMessageW, PostThreadMessageW,
    SetDlgItemTextW, ShowWindow, BS_DEFPUSHBUTTON, DC_HASDEFID, DM_GETDEFID, ES_AUTOVSCROLL,
    ES_MULTILINE, ES_READONLY, GWLP_USERDATA, IDCANCEL, IDOK, IDYES, MB_DEFBUTTON2, MB_ICONWARNING,
    MB_YESNO, SW_HIDE, SW_SHOWNA, WM_CLOSE, WM_COMMAND, WM_KEYDOWN, WS_BORDER, WS_TABSTOP,
    WS_VSCROLL,
};

use crate::dialog;
use crate::i18n::tr;
use crate::osd_template;
use crate::transport_bar::format_time;

const CLASS_NAME: PCWSTR = w!("MediaresExifDialogClass");
const IDC_EXIF_TEXT: usize = 201;
const IDC_OPEN_MAP: i32 = 202;
const IDC_CLEAR: i32 = 203;
const IDC_COPY: i32 = 204;
const WM_EXIF_READY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x31;

/// Live state supplied by the active viewer so libmpv-only formats and runtime tracks appear.
#[derive(Default, Clone)]
pub struct LiveInfo {
    pub audio_tracks: Vec<String>,
    pub subtitle_tracks: Vec<String>,
    pub has_external_lyrics: bool,
    pub video_meta: Option<VideoMeta>,
    pub video_tags: Option<VideoTags>,
    pub audio_tags: Option<AudioTags>,
}

/// What the dialog's buttons work on; lives in the window until it is gone.
struct Data {
    path: PathBuf,
    token: usize,
    metadata: Option<Receiver<Metadata>>,
    place: Cell<Option<(f64, f64)>>,
    cleared: Cell<bool>,
    text: RefCell<String>,
}

#[derive(Default)]
enum MediaDetails {
    #[default]
    None,
    Photo {
        exif: Option<ExifInfo>,
        extra: Option<ImageExtraMeta>,
        size: Option<(u32, u32)>,
        pixel: Option<PixelFormat>,
        jpeg: bool,
    },
    Video {
        container: Option<String>,
        meta: Option<VideoMeta>,
        tags: Option<VideoTags>,
        audio_tracks: Vec<String>,
        subtitle_tracks: Vec<String>,
    },
    Audio {
        tags: Option<AudioTags>,
        stream: Option<AudioStreamMeta>,
        has_external_lyrics: bool,
    },
}

#[derive(Default)]
struct Metadata {
    details: MediaDetails,
}

fn load_metadata(
    dlg: HWND,
    token: usize,
    path: PathBuf,
    read: impl FnOnce(&Path) -> Metadata + Send + 'static,
) -> Option<Receiver<Metadata>> {
    let (send, receive) = mpsc::channel();
    let window = dlg.0 as isize;
    std::thread::Builder::new()
        .name("mediares-exif".into())
        .spawn(move || {
            let metadata = mediares_core::ffi::guard(Metadata::default(), || read(&path));
            if send.send(metadata).is_ok() {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(window as *mut _)),
                        WM_EXIF_READY,
                        WPARAM(token),
                        LPARAM(0),
                    );
                }
            }
        })
        .ok()?;
    Some(receive)
}

/// Shows the dialog for any media file; true if JPEG metadata was cleared from it.
pub unsafe fn show_info(owner: HWND, file_path: &Path, live: LiveInfo) -> bool {
    show_with_reader(owner, file_path, move |path| read_metadata(path, live))
}

fn read_metadata(path: &Path, live: LiveInfo) -> Metadata {
    let kind = probe_file_or_content(path);
    let details = if kind == MediaType::Video {
        let meta = live
            .video_meta
            .or_else(|| get_video_meta(path).map(|m| (*m).clone()));
        let tags = live
            .video_tags
            .or_else(|| get_video_tags(path).map(|t| (*t).clone()));
        MediaDetails::Video {
            container: detect_video_container(path),
            meta,
            tags,
            audio_tracks: live.audio_tracks,
            subtitle_tracks: live.subtitle_tracks,
        }
    } else if kind == MediaType::Audio {
        let tags = live.audio_tags.or_else(|| read_tags(path, false));
        let stream = if tags.is_none() {
            get_audio_meta(path).map(|s| (*s).clone())
        } else {
            None
        };
        MediaDetails::Audio {
            tags,
            stream,
            has_external_lyrics: live.has_external_lyrics,
        }
    } else {
        let exif = get_exif(path).map(|e| (*e).clone());
        let extra = get_image_extra(path).map(|e| (*e).clone());
        let size = get_image_size(path).or_else(|| {
            exif.as_ref()
                .and_then(|e| e.width.zip(e.height))
                .filter(|&(w, h)| w > 0 && h > 0)
        });
        let pixel = (kind == MediaType::StandardImage)
            .then(|| get_pixel_format(path))
            .flatten();
        MediaDetails::Photo {
            exif,
            extra,
            size,
            pixel,
            jpeg: mediares_core::image_decode::is_jpeg(path),
        }
    };
    Metadata { details }
}

unsafe fn show_with_reader(
    owner: HWND,
    file_path: &Path,
    read: impl FnOnce(&Path) -> Metadata + Send + 'static,
) -> bool {
    dialog::register_class(CLASS_NAME, Some(wnd_proc));
    let filename = file_path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let Some(dlg) = dialog::create_frame(
        owner,
        CLASS_NAME,
        &format!("{} - {}", tr("File info"), filename),
        540,
        440,
    ) else {
        return false;
    };

    let token = crate::media_events::next_token();
    let metadata = load_metadata(dlg, token, file_path.to_path_buf(), read);
    let initial_text = if metadata.is_some() {
        tr("Reading metadata...").to_string()
    } else {
        format_details(file_path, &MediaDetails::None)
    };
    // Monospace so the label column lines up.
    let font = dialog::font(dlg, "Consolas", -13);
    let ui_font = dialog::font(dlg, "Segoe UI", -12);
    let edit_style = WS_TABSTOP.0
        | WS_VSCROLL.0
        | WS_BORDER.0
        | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
    let text = dialog::control(
        dlg,
        w!("EDIT"),
        &initial_text,
        edit_style,
        (15, 15, 495, 335),
        IDC_EXIF_TEXT,
        font.0,
    );
    let close = dialog::control(
        dlg,
        w!("BUTTON"),
        tr("Close"),
        WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32,
        (410, 360, 100, 28),
        IDOK.0 as usize,
        ui_font.0,
    );

    for (id, label, rect) in [
        (IDC_OPEN_MAP, tr("Open on map"), (15, 360, 120, 28)),
        (IDC_COPY, tr("Copy"), (145, 360, 105, 28)),
        (IDC_CLEAR, tr("Clear EXIF"), (260, 360, 140, 28)),
    ] {
        let button = dialog::control(
            dlg,
            w!("BUTTON"),
            label,
            WS_TABSTOP.0,
            rect,
            id as usize,
            ui_font.0,
        );
        let _ = ShowWindow(button, SW_HIDE);
    }
    let data = Box::into_raw(Box::new(Data {
        path: file_path.to_path_buf(),
        token,
        metadata,
        place: Cell::new(None),
        cleared: Cell::new(false),
        text: RefCell::new(initial_text),
    }));
    crate::set_window_long_ptr(dlg, GWLP_USERDATA, data as isize);

    dialog::run_modal_with(dlg, close, |msg| {
        // The multiline EDIT claims Enter even when its contents are read-only.
        if msg.hwnd == text && msg.message == WM_KEYDOWN && msg.wParam.0 == usize::from(VK_RETURN.0)
        {
            dialog::close(dlg);
            return true;
        }
        false
    });
    // run_modal returns only after the window is destroyed, so nothing references `data` anymore.
    Box::from_raw(data).cleared.get()
}

unsafe fn show_metadata(hwnd: HWND, data: &Data) {
    let Some(metadata) = data
        .metadata
        .as_ref()
        .and_then(|result| result.try_recv().ok())
    else {
        return;
    };
    let (place, jpeg) = match &metadata.details {
        MediaDetails::Photo { exif, jpeg, .. } => (exif.as_ref().and_then(ExifInfo::gps), *jpeg),
        _ => (None, false),
    };
    data.place.set(place);
    let formatted = format_details(&data.path, &metadata.details);
    *data.text.borrow_mut() = formatted.clone();
    let _ = SetDlgItemTextW(hwnd, IDC_EXIF_TEXT as i32, &HSTRING::from(formatted));
    layout_action_buttons(hwnd, place.is_some(), true, jpeg);
}

unsafe fn layout_action_buttons(hwnd: HWND, show_map: bool, show_copy: bool, show_clear: bool) {
    let mut x = 15;
    for (id, width, visible) in [
        (IDC_OPEN_MAP, 120, show_map),
        (IDC_COPY, 105, show_copy),
        (IDC_CLEAR, 140, show_clear),
    ] {
        if let Ok(button) = GetDlgItem(Some(hwnd), id) {
            if visible {
                let _ = MoveWindow(
                    button,
                    dialog::px(hwnd, x),
                    dialog::px(hwnd, 360),
                    dialog::px(hwnd, width),
                    dialog::px(hwnd, 28),
                    true,
                );
                let _ = ShowWindow(button, SW_SHOWNA);
                x += width + 10;
            } else {
                let _ = ShowWindow(button, SW_HIDE);
            }
        }
    }
}

/// Asks, then strips the file's metadata down to orientation and size and shows what is left.
unsafe fn clear(dlg: HWND, data: &Data) {
    let answer = MessageBoxW(
        Some(dlg),
        &HSTRING::from(tr(
            "Remove all metadata from the file (camera, dates, GPS, XMP, comments) except the orientation and size?\nThe picture itself does not change.",
        )),
        w!("Mediares"),
        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
    );
    if answer != IDYES {
        return;
    }
    if let Err(e) = mediares_core::orientation::clear_jpeg_metadata(&data.path) {
        crate::file_actions::show_error(
            dlg,
            &format!(
                "{}:\n{}\n\n{}",
                tr("Could not clear the metadata"),
                data.path.display(),
                e
            ),
        );
        return;
    }
    crate::image_cache::invalidate_path(&data.path);
    mediares_core::cache::invalidate_image(&data.path);
    data.cleared.set(true);
    data.place.set(None);
    let info = get_exif(&data.path).map(|e| (*e).clone());
    let size = get_image_size(&data.path);
    let pixel = get_pixel_format(&data.path);
    let formatted = format_details(
        &data.path,
        &MediaDetails::Photo {
            exif: info,
            extra: None,
            size,
            pixel,
            jpeg: true,
        },
    );
    *data.text.borrow_mut() = formatted.clone();
    let _ = SetDlgItemTextW(dlg, IDC_EXIF_TEXT as i32, &HSTRING::from(formatted));
    layout_action_buttons(dlg, false, true, true);
    if let Ok(button) = GetDlgItem(Some(dlg), IDC_CLEAR) {
        // Focus leaves the button before it is disabled, or keyboard navigation gets stuck.
        if let Ok(close) = GetDlgItem(Some(dlg), IDOK.0) {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(close));
        }
        let _ = EnableWindow(button, false);
    }
}

fn format_aligned(rows: &[(&str, String)]) -> String {
    let width = rows
        .iter()
        .map(|(k, _)| k.chars().count())
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|(k, v)| format!("{:<width$} : {}\r\n", k, v))
        .collect()
}

fn format_details(file_path: &Path, details: &MediaDetails) -> String {
    let mut rows: Vec<(&'static str, String)> = Vec::new();
    let mut ai_params: Option<String> = None;

    match details {
        MediaDetails::None => {}
        MediaDetails::Photo {
            exif,
            extra,
            size,
            pixel,
            ..
        } => {
            if let Some((w, h)) = size {
                rows.push((tr("Resolution"), format!("{w} x {h}")));
            }
            if let Some(p) = pixel {
                rows.push((
                    tr("Bit depth"),
                    format!("{} {}", p.bits_per_channel, tr("bit")),
                ));
                rows.push((tr("Bits per pixel"), p.bits_per_pixel.to_string()));
                if let Some(compression) = &p.compression {
                    rows.push((tr("Compression"), compression.clone()));
                }
                if p.alpha {
                    rows.push((tr("Alpha channel"), tr("Yes").to_string()));
                }
            }
            if let Some(ex) = extra {
                if let Some(dpi) = ex.dpi {
                    rows.push((tr("DPI"), dpi.to_string()));
                }
                if let Some(q) = ex.jpeg_quality {
                    rows.push((tr("JPEG quality"), format!("{q}%")));
                }
                if let Some(pages) = ex.pages.filter(|&p| p > 1) {
                    rows.push((tr("Pages"), pages.to_string()));
                }
                if ex.is_animated == Some(true) {
                    rows.push((tr("Animated"), tr("Yes").to_string()));
                }
                ai_params = ex.ai_parameters.clone();
            }
            if let Some(info) = exif {
                rows.extend(display_rows(info));
            }
        }
        MediaDetails::Video {
            container,
            meta,
            tags,
            audio_tracks,
            subtitle_tracks,
        } => {
            if let Some(c) = container {
                rows.push((tr("Container"), c.clone()));
            }
            if let Some(m) = meta {
                if m.width > 0 && m.height > 0 {
                    rows.push((tr("Resolution"), format!("{} x {}", m.width, m.height)));
                }
                if m.frame_rate > 0.0 {
                    rows.push((
                        tr("Frames per second"),
                        osd_template::format_fps(m.frame_rate),
                    ));
                }
                if m.duration_sec > 0.0 {
                    rows.push((tr("Duration"), format_time(m.duration_sec)));
                }
                if let Some(c) = &m.codec {
                    rows.push((tr("Video codec"), c.clone()));
                }
                if let Some(hdr) = m.dynamic_range {
                    rows.push((tr("Dynamic range"), hdr.to_string()));
                }
                if let Some(rot) = m.rotation.filter(|&r| r != 0) {
                    rows.push((tr("Rotation"), format!("{rot}°")));
                }
                if let Some(kbps) = m.bitrate_kbps {
                    rows.push((tr("Bitrate"), format!("{kbps} {}", tr("kbps"))));
                }
                if let Some(kbps) = m.video_bitrate_kbps {
                    rows.push((tr("Video bitrate"), format!("{kbps} {}", tr("kbps"))));
                }
                if let Some(ac) = &m.audio_codec {
                    rows.push((tr("Audio codec"), ac.clone()));
                }
                if let Some(kbps) = m.audio_bitrate_kbps {
                    rows.push((tr("Audio bitrate"), format!("{kbps} {}", tr("kbps"))));
                }
                if let Some(ch) = m.audio_channels {
                    rows.push((tr("Audio channels"), osd_template::channels(ch)));
                }
                if let Some(sr) = m.audio_sample_rate {
                    rows.push((tr("Sample rate"), format!("{sr} {}", tr("Hz"))));
                }
                if !audio_tracks.is_empty() {
                    rows.push((tr("Audio tracks"), audio_tracks.join("; ")));
                } else if let Some(n) = m.audio_streams.filter(|&n| n > 0) {
                    let v = match &m.audio_lang {
                        Some(lang) => format!("{n} ({lang})"),
                        None => n.to_string(),
                    };
                    rows.push((tr("Audio tracks"), v));
                }
                if !subtitle_tracks.is_empty() {
                    rows.push((tr("Subtitle tracks"), subtitle_tracks.join("; ")));
                } else if let Some(n) = m.subtitle_streams.filter(|&n| n > 0) {
                    let v = match &m.subtitle_lang {
                        Some(lang) => format!("{n} ({lang})"),
                        None => n.to_string(),
                    };
                    rows.push((tr("Subtitle tracks"), v));
                }
            }
            if let Some(t) = tags {
                if let Some(v) = &t.title {
                    rows.push((tr("Title"), v.clone()));
                }
                if let Some(v) = &t.artist {
                    rows.push((tr("Artist"), v.clone()));
                }
                if let Some(v) = &t.director {
                    rows.push((tr("Director"), v.clone()));
                }
                if let Some(v) = &t.date {
                    rows.push((tr("Date / year"), v.clone()));
                }
                if let Some(v) = &t.genre {
                    rows.push((tr("Genre"), v.clone()));
                }
                if let Some(v) = &t.comment {
                    rows.push((tr("Comment"), v.clone()));
                }
            }
        }
        MediaDetails::Audio {
            tags,
            stream,
            has_external_lyrics,
        } => {
            if let Some(t) = tags {
                if let Some(v) = &t.title {
                    rows.push((tr("Title"), v.clone()));
                }
                if let Some(v) = &t.artist {
                    rows.push((tr("Artist"), v.clone()));
                }
                if let Some(v) = &t.album {
                    rows.push((tr("Album"), v.clone()));
                }
                if let Some(v) = &t.album_artist {
                    rows.push((tr("Album artist"), v.clone()));
                }
                if let Some(y) = t.year {
                    rows.push((tr("Date / year"), y.to_string()));
                }
                if let Some(n) = t.track {
                    let v = match t.track_total {
                        Some(tot) => format!("{n}/{tot}"),
                        None => n.to_string(),
                    };
                    rows.push((tr("Track"), v));
                }
                if let Some(n) = t.disc {
                    let v = match t.disc_total {
                        Some(tot) => format!("{n}/{tot}"),
                        None => n.to_string(),
                    };
                    rows.push((tr("Disc"), v));
                }
                if let Some(v) = &t.genre {
                    rows.push((tr("Genre"), v.clone()));
                }
                if let Some(v) = &t.composer {
                    rows.push((tr("Composer"), v.clone()));
                }
                push_audio_stream_rows(
                    &mut rows,
                    &AudioStreamRow {
                        codec: t.codec,
                        lossless: t.lossless,
                        duration_sec: t.duration_sec,
                        bitrate_kbps: t.bitrate_kbps,
                        sample_rate: t.sample_rate,
                        bit_depth: t.bit_depth.map(u32::from),
                        channels: t.channels.map(u32::from),
                    },
                );
                if let Some(rg) = t.replay_gain_db {
                    rows.push((tr("ReplayGain"), format!("{rg:+.2} dB")));
                }
                rows.push((
                    tr("Album art"),
                    tr(if t.has_cover { "Yes" } else { "No" }).to_string(),
                ));
                let lyrics_label = if t.has_lyrics {
                    tr("Embedded")
                } else if *has_external_lyrics {
                    tr("External")
                } else {
                    tr("No")
                };
                rows.push((tr("Lyrics"), lyrics_label.to_string()));
                if let Some(v) = &t.comment {
                    rows.push((tr("Comment"), v.clone()));
                }
            } else if let Some(s) = stream {
                push_audio_stream_rows(
                    &mut rows,
                    &AudioStreamRow {
                        codec: s.codec.as_deref(),
                        lossless: s.lossless,
                        duration_sec: s.duration_sec,
                        bitrate_kbps: s.bitrate_kbps,
                        sample_rate: s.sample_rate,
                        bit_depth: s.bit_depth,
                        channels: s.channels,
                    },
                );
            }
        }
    }

    let mut text = if rows.is_empty() && ai_params.is_none() {
        format!(
            "{}\r\n",
            tr("No metadata found, or the format is not supported.")
        )
    } else {
        format_aligned(&rows)
    };
    if let Some(ai) = ai_params {
        text.push_str(&format!(
            "\r\n--- {} ---\r\n{}\r\n",
            tr("AI generation parameters"),
            ai
        ));
    }
    text.push_str(&format!("\r\n--- {} ---\r\n", tr("File path")));
    text.push_str(&file_path.to_string_lossy());
    text.push_str("\r\n");
    text
}

struct AudioStreamRow<'a> {
    codec: Option<&'a str>,
    lossless: Option<bool>,
    duration_sec: f64,
    bitrate_kbps: Option<u32>,
    sample_rate: Option<u32>,
    bit_depth: Option<u32>,
    channels: Option<u32>,
}

fn push_audio_stream_rows(rows: &mut Vec<(&'static str, String)>, info: &AudioStreamRow<'_>) {
    if let Some(c) = info.codec {
        rows.push((tr("Audio codec"), c.to_owned()));
    }
    if let Some(lossless) = info.lossless {
        rows.push((
            tr("Lossless"),
            tr(if lossless { "Yes" } else { "No" }).to_string(),
        ));
    }
    if info.duration_sec > 0.0 {
        rows.push((tr("Duration"), format_time(info.duration_sec)));
    }
    if let Some(kbps) = info.bitrate_kbps {
        rows.push((tr("Bitrate"), format!("{kbps} {}", tr("kbps"))));
    }
    if let Some(sr) = info.sample_rate {
        rows.push((tr("Sample rate"), format!("{sr} {}", tr("Hz"))));
    }
    if let Some(bits) = info.bit_depth {
        rows.push((tr("Bit depth"), format!("{bits} {}", tr("bit"))));
    }
    if let Some(ch) = info.channels {
        rows.push((tr("Audio channels"), osd_template::channels(ch)));
    }
}

fn display_rows(info: &ExifInfo) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    let mut push = |label: &'static str, value: Option<String>| {
        if let Some(v) = value {
            rows.push((label, v));
        }
    };

    push(tr("Make"), info.make.clone());
    push(tr("Camera model"), info.model.clone());
    push(tr("Lens"), info.lens_model.clone());
    match (&info.date_time_original, &info.date_time) {
        (Some(taken), _) => push(tr("Date and time taken"), Some(taken.clone())),
        (None, modified) => push(tr("Date modified"), modified.clone()),
    }
    push(
        tr("Exposure"),
        info.exposure_time
            .as_ref()
            .map(|s| format!("{} {}", s, tr("s"))),
    );
    push(tr("Aperture"), info.f_number.map(|f| format!("f/{:.1}", f)));
    push(tr("Sensitivity (ISO)"), info.iso.map(|v| v.to_string()));
    push(
        tr("Focal length"),
        info.focal_length.map(|f| match info.focal_length_35mm {
            Some(eq) => format!(
                "{:.1} {mm} ({} {} {mm})",
                f,
                tr("equiv."),
                eq,
                mm = tr("mm")
            ),
            None => format!("{:.1} {}", f, tr("mm")),
        }),
    );
    push(
        tr("Flash"),
        info.flash_fired
            .map(|f| if f { tr("Fired") } else { tr("Did not fire") }.to_string()),
    );
    push(
        tr("EXIF orientation"),
        info.orientation
            .map(|o| format!("{} ({} {})", orientation_name(o), tr("code"), o)),
    );
    push(
        tr("EXIF dimensions"),
        info.width
            .zip(info.height)
            .map(|(w, h)| format!("{} x {}", w, h)),
    );
    push(tr("Software"), info.software.clone());
    push(
        tr("GPS coordinates"),
        info.gps()
            .map(|(lat, lon)| format!("{:.6}, {:.6}", lat, lon)),
    );
    rows
}

fn orientation_name(code: u16) -> &'static str {
    match code {
        1 => tr("Normal (0°)"),
        2 => tr("Mirrored horizontally"),
        3 => tr("Rotated 180°"),
        4 => tr("Mirrored vertically"),
        5 => tr("Rotated 90° counterclockwise and mirrored"),
        6 => tr("Rotated 90° clockwise"),
        7 => tr("Rotated 90° clockwise and mirrored"),
        8 => tr("Rotated 270° clockwise"),
        _ => tr("Unknown"),
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    mediares_core::ffi::guard(LRESULT(0), || unsafe {
        let id = dialog::loword(wparam) as i32;
        match msg {
            // This window is created with CreateWindowExW. IsDialogMessageW asks it for
            // the default button when Enter is pressed in the read-only text control.
            DM_GETDEFID => LRESULT(((DC_HASDEFID << 16) | IDOK.0 as u32) as isize),
            WM_COMMAND if id == IDOK.0 || id == IDCANCEL.0 => {
                dialog::close(hwnd);
                LRESULT(0)
            }
            WM_EXIF_READY => {
                let data = crate::get_window_long_ptr(hwnd, GWLP_USERDATA) as *const Data;
                if let Some(data) = data.as_ref().filter(|data| data.token == wparam.0) {
                    show_metadata(hwnd, data);
                }
                LRESULT(0)
            }
            WM_COMMAND if id == IDC_OPEN_MAP || id == IDC_CLEAR || id == IDC_COPY => {
                let data = crate::get_window_long_ptr(hwnd, GWLP_USERDATA) as *mut Data;
                if let Some(data) = data.as_ref() {
                    if id == IDC_CLEAR {
                        clear(hwnd, data);
                    } else if id == IDC_COPY {
                        let text = data.text.borrow().clone();
                        if crate::snapshot::copy_text_to_clipboard(hwnd, &text) {
                            let _ = SetDlgItemTextW(hwnd, IDC_COPY, &HSTRING::from(tr("Copied")));
                        }
                    } else if let Some(place) = data.place.get() {
                        crate::file_actions::open_map(hwnd, place);
                    }
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_NCDESTROY => {
                crate::set_window_long_ptr(hwnd, GWLP_USERDATA, 0);
                // A sent message can destroy the window while GetMessageW waits for a post.
                let _ = PostThreadMessageW(
                    GetCurrentThreadId(),
                    windows::Win32::UI::WindowsAndMessaging::WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                );
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                dialog::close(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsWindowVisible, SendMessageW, WM_QUIT,
    };

    #[test]
    fn closes_while_the_exif_reader_is_still_waiting() {
        let ui_thread = unsafe { GetCurrentThreadId() };
        let file = format!("exif-close-test-{}-{ui_thread}.jpg", std::process::id());
        let title = HSTRING::from(format!("{} - {file}", tr("File info")));
        let (reading, reader_started) = mpsc::channel();
        let (release, reader_may_finish) = mpsc::channel();
        let (closed, modal_returned) = mpsc::channel();
        let close_window = std::thread::spawn(move || unsafe {
            let timeout = Duration::from_secs(3);
            let deadline = Instant::now() + timeout;
            let ok = reader_started.recv_timeout(timeout).is_ok()
                && loop {
                    if let Ok(hwnd) = FindWindowW(CLASS_NAME, &title) {
                        if IsWindowVisible(hwnd).as_bool() {
                            SendMessageW(hwnd, WM_CLOSE, None, None);
                            break modal_returned.recv_timeout(timeout).is_ok();
                        }
                    }
                    if Instant::now() >= deadline {
                        break false;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
            if !ok {
                let _ = PostThreadMessageW(ui_thread, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            ok
        });
        let cleared = unsafe {
            show_with_reader(HWND::default(), Path::new(&file), move |_| {
                let _ = reading.send(());
                let _ = reader_may_finish.recv_timeout(Duration::from_secs(10));
                Metadata::default()
            })
        };
        let _ = closed.send(());
        let _ = release.send(());
        assert!(close_window.join().unwrap());
        assert!(!cleared);
    }

    #[test]
    fn display_rows_format_values() {
        let info = ExifInfo {
            make: Some("Canon".into()),
            model: Some("EOS R5".into()),
            orientation: Some(6),
            f_number: Some(2.8),
            iso: Some(400),
            exposure_time: Some("1/250".into()),
            gps_latitude: Some(55.751244),
            gps_longitude: Some(-37.618423),
            ..Default::default()
        };
        let rows = display_rows(&info);
        let has = |k: &str, v: &str| rows.iter().any(|(rk, rv)| *rk == k && rv == v);
        assert!(has(tr("Make"), "Canon"));
        assert!(has(tr("Camera model"), "EOS R5"));
        assert!(has(
            tr("EXIF orientation"),
            "Поворот на 90° по часовой (код 6)"
        ));
        assert!(has(tr("Aperture"), "f/2.8"));
        assert!(has(tr("Sensitivity (ISO)"), "400"));
        assert!(has(tr("GPS coordinates"), "55.751244, -37.618423"));
        // Cyrillic "с" (seconds); the old pair had a Latin "c" by mistake.
        assert!(has(tr("Exposure"), "1/250 \u{0441}"));
    }

    #[test]
    fn formats_photo_ai_video_and_audio_details() {
        let photo = format_details(
            Path::new("C:\\art.png"),
            &MediaDetails::Photo {
                exif: None,
                extra: Some(ImageExtraMeta {
                    dpi: Some(300),
                    jpeg_quality: Some(85),
                    ai_parameters: Some("Steps: 20, Sampler: Euler".into()),
                    is_animated: Some(false),
                    pages: Some(1),
                }),
                size: Some((1024, 1024)),
                pixel: Some(PixelFormat {
                    bits_per_channel: 8,
                    bits_per_pixel: 32,
                    channels: 4,
                    alpha: true,
                    compression: Some("ZIP (Deflate)".into()),
                }),
                jpeg: false,
            },
        );
        assert!(photo.contains("1024 x 1024"));
        assert!(photo.contains("300"));
        assert!(photo.contains("85%"));
        assert!(photo.contains("Steps: 20, Sampler: Euler"));

        let video = format_details(
            Path::new("C:\\clip.mkv"),
            &MediaDetails::Video {
                container: Some("Matroska".into()),
                meta: Some(VideoMeta {
                    width: 1920,
                    height: 1080,
                    duration_sec: 90.0,
                    frame_rate: 24.0,
                    codec: Some("HEVC".into()),
                    bitrate_kbps: Some(8000),
                    video_bitrate_kbps: Some(7800),
                    audio_bitrate_kbps: Some(192),
                    audio_codec: Some("AAC".into()),
                    audio_channels: Some(2),
                    audio_sample_rate: Some(48000),
                    rotation: None,
                    dynamic_range: Some("HDR10"),
                    audio_streams: Some(2),
                    audio_lang: Some("eng".into()),
                    subtitle_streams: Some(1),
                    subtitle_lang: Some("rus".into()),
                }),
                tags: None,
                audio_tracks: vec!["1. English".into()],
                subtitle_tracks: vec!["1. Russian".into()],
            },
        );
        assert!(video.contains("Matroska"));
        assert!(video.contains("1920 x 1080"));
        assert!(video.contains("HDR10"));
        assert!(video.contains("7800"));
        assert!(video.contains("192"));
        assert!(video.contains("1. Russian"));

        let audio = format_details(
            Path::new("C:\\song.flac"),
            &MediaDetails::Audio {
                tags: Some(AudioTags {
                    title: Some("Track".into()),
                    artist: Some("Band".into()),
                    codec: Some("FLAC"),
                    lossless: Some(true),
                    has_cover: true,
                    has_lyrics: false,
                    ..Default::default()
                }),
                stream: None,
                has_external_lyrics: true,
            },
        );
        assert!(audio.contains("Track"));
        assert!(audio.contains("FLAC"));
        assert!(audio.contains(tr("External")));
    }
}
