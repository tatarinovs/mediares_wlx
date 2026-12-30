//! Viewer configuration stored in `mediares.ini`.
//!
//! Location: next to the DLL by default when writable (or already present), otherwise in the
//! directory of TC's plugin INI passed via `ListSetDefaultParams` (for read-only folders like
//! Program Files).

use std::path::{Path, PathBuf};

use mediares_core::probe::MediaGroup;
use windows::core::{w, HSTRING, PCWSTR};

use crate::i18n::{tr, LangSetting};
use crate::osd_template;
use crate::playlist::{PlaybackMode, QueueOptions};
use crate::snapshot::PictureFormat;
use windows::Win32::System::WindowsProgramming::{
    GetPrivateProfileIntW, GetPrivateProfileSectionW, WritePrivateProfileStringW,
};

const SECTION: PCWSTR = w!("Settings");
const AUDIO_PLAYLIST: PCWSTR = w!("AudioPlaylist");
const PHOTO_PLAYLIST: PCWSTR = w!("PhotoPlaylist");
const VIDEO_PLAYLIST: PCWSTR = w!("VideoPlaylist");
const AUDIO_SPEED: PCWSTR = w!("AudioSpeed");
const VIDEO_SPEED: PCWSTR = w!("VideoSpeed");

pub use mediares_core::config::{dll_path, ini_path, set_tc_ini_path, tc_ini_dir};

/// A file or folder that only makes sense on this machine (shader cache, video positions,
/// wallpaper), in `DataLocation` from `mediares.ini` or `%LOCALAPPDATA%\mediares`.
/// The parent folder is created on demand.
pub fn local_path(name: &str) -> PathBuf {
    let path = match mediares_core::config::data_dir() {
        Some(dir) => dir.join(name),
        None => ini_path().with_file_name(name),
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    path
}

/// Player volume (0..=1) left by the previous session; full volume if none was saved.
pub fn load_volume() -> f64 {
    let ini = HSTRING::from(ini_path().as_os_str());
    let percent = unsafe { GetPrivateProfileIntW(SECTION, w!("Volume"), 100, &ini) };
    f64::from(percent.clamp(0, 100)) / 100.0
}

pub fn save_volume(volume: f64) {
    let path = ini_path();
    prepare_unicode(&path);
    let ini = HSTRING::from(path.as_os_str());
    let percent = (volume.clamp(0.0, 1.0) * 100.0).round() as i32;
    unsafe {
        let _ = WritePrivateProfileStringW(
            SECTION,
            w!("Volume"),
            &HSTRING::from(percent.to_string()),
            &ini,
        );
    }
}

pub fn load_audio_speed() -> f64 {
    load_speed_from(&ini_path(), AUDIO_SPEED)
}

pub fn save_audio_speed(rate: f64) {
    save_speed_to(&ini_path(), AUDIO_SPEED, rate);
}

pub fn load_video_speed() -> f64 {
    load_speed_from(&ini_path(), VIDEO_SPEED)
}

pub fn save_video_speed(rate: f64) {
    save_speed_to(&ini_path(), VIDEO_SPEED, rate);
}

fn load_speed_from(path: &Path, key: PCWSTR) -> f64 {
    let ini = HSTRING::from(path.as_os_str());
    let pct = unsafe { GetPrivateProfileIntW(SECTION, key, 100, &ini) };
    f64::from(pct.clamp(25, 300)) / 100.0
}

fn save_speed_to(path: &Path, key: PCWSTR, rate: f64) {
    let pct = (rate.clamp(0.25, 3.0) * 100.0).round() as i32;
    prepare_unicode(path);
    let ini = HSTRING::from(path.as_os_str());
    unsafe {
        let _ = WritePrivateProfileStringW(SECTION, key, &HSTRING::from(pct.to_string()), &ini);
    }
}

pub fn load_playlist_width() -> i32 {
    let ini = HSTRING::from(ini_path().as_os_str());
    unsafe { GetPrivateProfileIntW(SECTION, w!("FolderPlaylistWidth"), 0, &ini) as i32 }.max(0)
}

pub fn save_playlist_width(width: i32) {
    let path = ini_path();
    prepare_unicode(&path);
    let ini = HSTRING::from(path.as_os_str());
    unsafe {
        let _ = WritePrivateProfileStringW(
            SECTION,
            w!("FolderPlaylistWidth"),
            &HSTRING::from(width.to_string()),
            &ini,
        );
    }
}

/// Panel visibility is saved on a toggle, independently for each media group.
pub struct FolderPlaylistVisibility {
    audio: bool,
    photo: bool,
    video: bool,
}

impl FolderPlaylistVisibility {
    pub fn load() -> Self {
        Self::load_from(&ini_path())
    }

    fn load_from(path: &Path) -> Self {
        let ini = HSTRING::from(path.as_os_str());
        unsafe {
            Self {
                audio: GetPrivateProfileIntW(SECTION, AUDIO_PLAYLIST, 1, &ini) != 0,
                photo: GetPrivateProfileIntW(SECTION, PHOTO_PLAYLIST, 0, &ini) != 0,
                video: GetPrivateProfileIntW(SECTION, VIDEO_PLAYLIST, 0, &ini) != 0,
            }
        }
    }

    pub fn visible(&self, group: MediaGroup) -> bool {
        match group {
            MediaGroup::Audio => self.audio,
            MediaGroup::Photo => self.photo,
            MediaGroup::Video => self.video,
        }
    }

    pub fn toggle(&mut self, group: MediaGroup) {
        self.toggle_at(group, &ini_path());
    }

    fn toggle_at(&mut self, group: MediaGroup, path: &Path) {
        let (visible, key) = match group {
            MediaGroup::Audio => (&mut self.audio, AUDIO_PLAYLIST),
            MediaGroup::Photo => (&mut self.photo, PHOTO_PLAYLIST),
            MediaGroup::Video => (&mut self.video, VIDEO_PLAYLIST),
        };
        *visible = !*visible;
        save_flag(path, key, *visible);
    }
}

const PLAYLIST_THUMBNAIL_RANGE: (i32, i32) = (28, 128);
pub const PLAYLIST_THUMBNAIL_HEIGHTS: &[i32] = &[
    PLAYLIST_THUMBNAIL_RANGE.0,
    42,
    64,
    96,
    PLAYLIST_THUMBNAIL_RANGE.1,
];

/// Transport time counter mode left by the previous session (`false` = total duration,
/// `true` = remaining time).
pub fn load_time_remaining() -> bool {
    load_time_remaining_from(&ini_path())
}

pub fn save_time_remaining(remaining: bool) {
    save_time_remaining_to(remaining, &ini_path());
}

fn load_time_remaining_from(path: &Path) -> bool {
    let ini = HSTRING::from(path.as_os_str());
    unsafe { GetPrivateProfileIntW(SECTION, w!("TimeRemaining"), 0, &ini) != 0 }
}

fn save_time_remaining_to(remaining: bool, path: &Path) {
    save_flag(path, w!("TimeRemaining"), remaining);
}

fn save_flag(path: &Path, key: PCWSTR, value: bool) {
    prepare_unicode(path);
    let ini = HSTRING::from(path.as_os_str());
    unsafe {
        let _ =
            WritePrivateProfileStringW(SECTION, key, if value { w!("1") } else { w!("0") }, &ini);
    }
}

/// Readies `ini` for writing in UTF-16. `WritePrivateProfileStringW` writes the ANSI code page
/// unless the file already starts with a UTF-16 byte order mark, and an editor path or an OSD
/// template with a character outside that code page would come back as "?". A missing file is
/// created with the mark; one in another encoding (older versions, a hand edit) is converted
/// once, read as UTF-8 if it is valid UTF-8 and in the ANSI code page otherwise.
fn prepare_unicode(ini: &Path) {
    use std::io::{Read, Seek, SeekFrom};

    let bytes = match std::fs::File::open(ini) {
        Ok(mut file) => {
            let mut bom = [0u8; 2];
            if file.read_exact(&mut bom).is_ok() && bom == [0xFF, 0xFE] {
                return;
            }
            if file.seek(SeekFrom::Start(0)).is_err() {
                return;
            }
            let mut bytes = Vec::new();
            if file.read_to_end(&mut bytes).is_err() {
                return;
            }
            bytes
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        // Unreadable now (locked...): left alone rather than risk its content.
        Err(_) => return,
    };
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let text = match std::str::from_utf8(body) {
        Ok(text) => text.to_owned(),
        Err(_) => match mediares_core::ffi::ansi_to_os_string(body) {
            Some(text) => text.to_string_lossy().into_owned(),
            None => return,
        },
    };
    let wide: Vec<u8> = [0xFEFFu16]
        .into_iter()
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let _ = mediares_core::file_write::replace(ini, |out| out.write_all(&wide));
}

/// Where the on-screen info line is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsdMode {
    Off,
    Photo,
    Video,
    Both,
}

impl OsdMode {
    pub const ALL: [OsdMode; 4] = [OsdMode::Off, OsdMode::Photo, OsdMode::Video, OsdMode::Both];

    pub fn from_index(i: i32) -> Option<Self> {
        Self::ALL.get(usize::try_from(i).ok()?).copied()
    }

    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn label(self) -> &'static str {
        match self {
            OsdMode::Off => tr("Hidden"),
            OsdMode::Photo => tr("On photos"),
            OsdMode::Video => tr("On videos"),
            OsdMode::Both => tr("On photos and videos"),
        }
    }

    pub fn photo(self) -> bool {
        matches!(self, OsdMode::Photo | OsdMode::Both)
    }

    pub fn video(self) -> bool {
        matches!(self, OsdMode::Video | OsdMode::Both)
    }

    /// Mode with the photo / video part switched on or off.
    pub fn with(self, photo: bool, video: bool) -> Self {
        match (photo, video) {
            (false, false) => OsdMode::Off,
            (true, false) => OsdMode::Photo,
            (false, true) => OsdMode::Video,
            (true, true) => OsdMode::Both,
        }
    }
}

pub const LOUPE_SCALE_RANGE: (f32, f32) = (1.0, 5.0);
pub const FONT_SIZE_RANGE: (i32, i32) = (8, 72);
pub const SEEK_STEP_RANGE: (i32, i32) = (1, 600);
pub const RESUME_THRESHOLD_RANGE: (i32, i32) = (10, 3600);
pub const CONTACT_SHEET_GRID_RANGE: (i32, i32) = (1, 10);

#[derive(Debug, Clone, PartialEq)]
pub struct ViewerConfig {
    pub language: LangSetting,
    pub start_fullscreen: bool,
    pub osd: OsdMode,
    pub osd_font_size: i32,
    /// COLORREF (0x00BBGGRR)
    pub osd_font_color: u32,
    pub osd_font_name: String,
    pub auto_rotate_exif: bool,
    pub loupe_scale: f32,
    pub queue: QueueOptions,
    /// Fullscreen: ◀ ▶ buttons floating over photos.
    pub overlay_photo: bool,
    /// Fullscreen: the transport bar floats over the video (otherwise it stays below it).
    pub overlay_video: bool,
    /// Fullscreen: those panels hide when idle and reappear when the mouse nears the bottom.
    pub overlay_autohide: bool,
    pub slideshow_seconds: u32,
    /// COLORREF around photos (and under their transparency).
    pub photo_background: u32,
    /// Composite alpha transparency onto a checkerboard instead of `photo_background`.
    pub checkerboard: bool,
    /// Fit mode shows images smaller than the window at 100% instead of enlarging them.
    pub no_upscale: bool,
    /// Enlarged photos and album art are smoothed (bicubic) instead of showing square pixels.
    pub smooth_zoom: bool,
    /// Zoomed in, the next photo shows the same place at the same zoom (comparing a series).
    pub keep_zoom: bool,
    /// Navigation passes over RAW files whose JPEG (or HEIC) of the same name is in the folder.
    pub skip_raw_twins: bool,
    /// Browsing and playback stay within the current media type (photos, videos, or audio).
    pub separate_media_types: bool,
    pub playlist_thumbnail_height: i32,
    pub audio_cover_placeholder: bool,
    /// Ask before Del moves the file to the Recycle Bin.
    pub confirm_delete: bool,
    /// Long videos continue where they were left.
    pub resume_video: bool,
    /// Audio plays at the loudness its ReplayGain tags ask for.
    pub replay_gain: bool,
    /// Left / Right arrow step, seconds.
    pub seek_step_sec: u32,
    pub frame_format: PictureFormat,
    /// Videos shorter than this (seconds) never offer to resume.
    pub resume_threshold_sec: u32,
    /// Grid of the contact sheet (Ctrl+Shift+S).
    pub contact_sheet_columns: u32,
    pub contact_sheet_rows: u32,
    /// The frame under the cursor on the timeline while scrubbing a video.
    pub seek_preview: bool,
    /// The wheel over a photo zooms it; Ctrl+wheel then pages through the files instead of the
    /// other way round.
    pub wheel_zoom: bool,
    /// Programs for "Открыть в редакторе"; empty = the file type's Edit verb or default program.
    pub photo_editor: String,
    pub video_editor: String,
    pub audio_editor: String,
    /// OSD templates (see [`crate::osd_template`]).
    pub photo_osd: String,
    pub video_osd: String,
    /// Photo, video, and audio status bars in windowed mode and Quick View (hidden in full screen).
    pub photo_status_bar: bool,
    pub video_status_bar: bool,
    pub audio_status_bar: bool,
    pub photo_status_bar_template: String,
    pub video_status_bar_template: String,
    pub audio_status_bar_template: String,
    /// Deinterlacing mode for libmpv video playback.
    pub deinterlace: Deinterlace,
    /// Optional path to a user `mpv.conf` loaded by libmpv for video rendering profiles/shaders.
    pub mpv_config: String,
}

/// Deinterlacing mode for libmpv.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Deinterlace {
    #[default]
    Auto,
    On,
    Off,
}

impl Deinterlace {
    pub fn from_ini(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "yes" | "on" | "1" | "true" => Self::On,
            "no" | "off" | "0" | "false" => Self::Off,
            _ => Self::Auto,
        }
    }

    pub fn as_mpv(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "yes",
            Self::Off => "no",
        }
    }
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self {
            language: LangSetting::Auto,
            start_fullscreen: false,
            osd: OsdMode::Photo,
            osd_font_size: 14,
            osd_font_color: 0x0000FF00,
            osd_font_name: "Segoe UI".to_string(),
            auto_rotate_exif: true,
            loupe_scale: 1.0,
            queue: QueueOptions::default(),
            overlay_photo: true,
            overlay_video: true,
            overlay_autohide: true,
            slideshow_seconds: 4,
            photo_background: crate::image_cache::BACKGROUND,
            checkerboard: false,
            no_upscale: false,
            smooth_zoom: true,
            keep_zoom: false,
            skip_raw_twins: false,
            separate_media_types: false,
            playlist_thumbnail_height: 42,
            audio_cover_placeholder: true,
            confirm_delete: true,
            resume_video: true,
            replay_gain: false,
            seek_step_sec: 5,
            frame_format: PictureFormat::Png,
            resume_threshold_sec: crate::resume::DEFAULT_MIN_DURATION_SEC as u32,
            contact_sheet_columns: 4,
            contact_sheet_rows: 4,
            seek_preview: true,
            wheel_zoom: false,
            photo_editor: String::new(),
            video_editor: String::new(),
            audio_editor: String::new(),
            photo_osd: osd_template::DEFAULT_PHOTO.to_string(),
            video_osd: osd_template::DEFAULT_VIDEO.to_string(),
            photo_status_bar: true,
            video_status_bar: true,
            audio_status_bar: true,
            photo_status_bar_template: osd_template::DEFAULT_PHOTO_STATUS_BAR.to_string(),
            video_status_bar_template: osd_template::DEFAULT_VIDEO_STATUS_BAR.to_string(),
            audio_status_bar_template: osd_template::DEFAULT_AUDIO_STATUS_BAR.to_string(),
            deinterlace: Deinterlace::Auto,
            mpv_config: String::new(),
        }
    }
}

/// An INI template; empty means the default, `\` means intentionally blank.
fn template(value: String, default: &str) -> String {
    if value == "\\" {
        return String::new();
    }
    let value = osd_template::from_ini(&value);
    if value.trim().is_empty() {
        default.to_string()
    } else {
        value
    }
}

fn template_to_ini(value: &str, default: &str) -> String {
    if value == default {
        String::new()
    } else if value.trim().is_empty() {
        "\\".to_string()
    } else {
        osd_template::to_ini(value)
    }
}

/// The `[Settings]` section, read from the INI at once: every `GetPrivateProfile*` call opens and
/// parses the whole file again, which adds up over the ~35 keys on a slow flash drive. Values are
/// read as those calls read them.
struct Section(Vec<(String, String)>);

impl Section {
    fn read(ini: &HSTRING) -> Self {
        // `key=value` entries, each NUL-terminated; the length is the buffer's minus 2 when it
        // was too small.
        let mut buf = vec![0u16; 16 * 1024];
        let len = loop {
            let len = unsafe { GetPrivateProfileSectionW(SECTION, Some(&mut buf), ini) } as usize;
            if len + 2 < buf.len() || buf.len() >= 1 << 20 {
                break len;
            }
            buf = vec![0u16; buf.len() * 4];
        };
        Self::parse(&String::from_utf16_lossy(&buf[..len]))
    }

    /// Entries as the section read returns them: keys and values trimmed, comments left out.
    fn parse(entries: &str) -> Self {
        let pairs = entries
            .split('\0')
            .filter_map(|entry| entry.split_once('='))
            .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
            .collect();
        Self(pairs)
    }

    /// The first value of `key` (any case), without the quotes that enclose it as a whole.
    fn get(&self, key: &str) -> Option<&str> {
        let value = self.raw(key)?;
        let quoted = value.len() >= 2
            && (value.starts_with('"') && value.ends_with('"')
                || value.starts_with('\'') && value.ends_with('\''));
        Some(if quoted {
            &value[1..value.len() - 1]
        } else {
            value
        })
    }

    fn raw(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    }

    fn editor(&self, key: &str) -> String {
        let value = self.raw(key).unwrap_or_default();
        // Keep arguments quoted. Single quotes were also accepted as outer INI delimiters.
        value
            .strip_prefix('\'')
            .and_then(|value| value.strip_suffix('\''))
            .unwrap_or(value)
            .to_string()
    }

    /// As `GetPrivateProfileStringW`: `default` when the key is missing.
    fn string(&self, key: &str, default: &str) -> String {
        self.get(key).unwrap_or(default).to_string()
    }

    /// As `GetPrivateProfileIntW`: `default` when the key is missing or empty, the leading number
    /// otherwise (decimal or `0x` hex, 0 if there is none), wrapping like its 32-bit result.
    fn int(&self, key: &str, default: i32) -> i32 {
        let Some(value) = self.get(key).filter(|v| !v.is_empty()) else {
            return default;
        };
        let (negative, digits) = match value.as_bytes()[0] {
            b'-' => (true, &value[1..]),
            b'+' => (false, &value[1..]),
            _ => (false, value),
        };
        let (radix, digits) = match digits.get(..2) {
            Some("0x" | "0X") => (16, &digits[2..]),
            _ => (10, digits),
        };
        let magnitude = digits
            .chars()
            .map_while(|c| c.to_digit(radix))
            .fold(0u32, |n, d| n.wrapping_mul(radix).wrapping_add(d));
        let n = if negative {
            magnitude.wrapping_neg()
        } else {
            magnitude
        };
        n as i32
    }
}

impl ViewerConfig {
    pub fn load() -> Self {
        let ini = HSTRING::from(ini_path().as_os_str());
        let d = Self::default();
        let section = Section::read(&ini);
        let int = |key: &str, default: i32| section.int(key, default);
        let string = |key: &str, default: &str| section.string(key, default);

        let font_name = string("OSDFontName", &d.osd_font_name);
        let loupe = string("LoupeScale", "1.0")
            .trim()
            .replace(',', ".")
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite());

        Self {
            // No Language key (or one no longer in the catalog): use TC's language if it has a
            // translation here, English otherwise.
            language: LangSetting::from_ini(&string("Language", "")).or_detected(),
            start_fullscreen: int("StartFullscreen", d.start_fullscreen as i32) != 0,
            // Older configs only had ShowOSD (photos).
            osd: OsdMode::from_index(int("OSDMode", -1)).unwrap_or(if int("ShowOSD", 1) != 0 {
                OsdMode::Photo
            } else {
                OsdMode::Off
            }),
            osd_font_size: int("OSDFontSize", d.osd_font_size)
                .clamp(FONT_SIZE_RANGE.0, FONT_SIZE_RANGE.1),
            osd_font_color: int("OSDFontColor", d.osd_font_color as i32) as u32 & 0x00FF_FFFF,
            osd_font_name: if font_name.trim().is_empty() {
                d.osd_font_name
            } else {
                font_name
            },
            auto_rotate_exif: int("AutoRotateExif", d.auto_rotate_exif as i32) != 0,
            loupe_scale: loupe.map_or(d.loupe_scale, |v| {
                v.clamp(LOUPE_SCALE_RANGE.0, LOUPE_SCALE_RANGE.1)
            }),
            queue: QueueOptions {
                mode: PlaybackMode::from_index(int("PlaybackMode", d.queue.mode.index()))
                    .unwrap_or_default(),
                shuffle: int("Shuffle", d.queue.shuffle as i32) != 0,
            },
            overlay_photo: int("OverlayPhoto", d.overlay_photo as i32) != 0,
            overlay_video: int("OverlayVideo", d.overlay_video as i32) != 0,
            overlay_autohide: int("OverlayAutoHide", d.overlay_autohide as i32) != 0,
            slideshow_seconds: int("SlideshowSeconds", d.slideshow_seconds as i32).clamp(1, 3600)
                as u32,
            photo_background: int("PhotoBackground", d.photo_background as i32) as u32
                & 0x00FF_FFFF,
            checkerboard: int("Checkerboard", d.checkerboard as i32) != 0,
            no_upscale: int("NoUpscale", d.no_upscale as i32) != 0,
            smooth_zoom: int("SmoothZoom", d.smooth_zoom as i32) != 0,
            keep_zoom: int("KeepZoom", d.keep_zoom as i32) != 0,
            skip_raw_twins: int("SkipRawTwins", d.skip_raw_twins as i32) != 0,
            playlist_thumbnail_height: int("PlaylistThumbnailHeight", d.playlist_thumbnail_height)
                .clamp(PLAYLIST_THUMBNAIL_RANGE.0, PLAYLIST_THUMBNAIL_RANGE.1),
            audio_cover_placeholder: int("AudioCoverPlaceholder", d.audio_cover_placeholder as i32)
                != 0,
            separate_media_types: int("SeparateMediaTypes", d.separate_media_types as i32) != 0,
            confirm_delete: int("ConfirmDelete", d.confirm_delete as i32) != 0,
            resume_video: int("ResumeVideo", d.resume_video as i32) != 0,
            replay_gain: int("ReplayGain", d.replay_gain as i32) != 0,
            seek_step_sec: int("SeekStep", d.seek_step_sec as i32)
                .clamp(SEEK_STEP_RANGE.0, SEEK_STEP_RANGE.1) as u32,
            frame_format: PictureFormat::from_ini(&string("FrameFormat", "")),
            resume_threshold_sec: int("ResumeThreshold", d.resume_threshold_sec as i32)
                .clamp(RESUME_THRESHOLD_RANGE.0, RESUME_THRESHOLD_RANGE.1)
                as u32,
            contact_sheet_columns: int("ContactSheetColumns", d.contact_sheet_columns as i32)
                .clamp(CONTACT_SHEET_GRID_RANGE.0, CONTACT_SHEET_GRID_RANGE.1)
                as u32,
            contact_sheet_rows: int("ContactSheetRows", d.contact_sheet_rows as i32)
                .clamp(CONTACT_SHEET_GRID_RANGE.0, CONTACT_SHEET_GRID_RANGE.1)
                as u32,
            seek_preview: int("SeekPreview", d.seek_preview as i32) != 0,
            wheel_zoom: int("WheelZoom", d.wheel_zoom as i32) != 0,
            photo_editor: section.editor("PhotoEditor"),
            video_editor: section.editor("VideoEditor"),
            audio_editor: section.editor("AudioEditor"),
            photo_osd: template(string("PhotoOSDTemplate", ""), osd_template::DEFAULT_PHOTO),
            video_osd: template(string("VideoOSDTemplate", ""), osd_template::DEFAULT_VIDEO),
            photo_status_bar: int("PhotoStatusBar", d.photo_status_bar as i32) != 0,
            video_status_bar: int("VideoStatusBar", d.video_status_bar as i32) != 0,
            audio_status_bar: int("AudioStatusBar", d.audio_status_bar as i32) != 0,
            photo_status_bar_template: template(
                string("PhotoStatusBarTemplate", ""),
                osd_template::DEFAULT_PHOTO_STATUS_BAR,
            ),
            video_status_bar_template: template(
                string("VideoStatusBarTemplate", ""),
                osd_template::DEFAULT_VIDEO_STATUS_BAR,
            ),
            audio_status_bar_template: template(
                string("AudioStatusBarTemplate", ""),
                osd_template::DEFAULT_AUDIO_STATUS_BAR,
            ),
            deinterlace: Deinterlace::from_ini(&string("Deinterlace", "")),
            mpv_config: string("MpvConfig", "").trim().to_string(),
        }
    }

    /// The settings as INI key / value pairs.
    fn entries(&self) -> [(PCWSTR, String); 46] {
        let flag = |b: bool| if b { "1" } else { "0" }.to_string();
        [
            (w!("Language"), self.language.to_ini().to_string()),
            (w!("StartFullscreen"), flag(self.start_fullscreen)),
            (w!("OSDMode"), self.osd.index().to_string()),
            (w!("OSDFontSize"), self.osd_font_size.to_string()),
            (w!("OSDFontColor"), self.osd_font_color.to_string()),
            (w!("OSDFontName"), self.osd_font_name.clone()),
            (w!("AutoRotateExif"), flag(self.auto_rotate_exif)),
            (w!("LoupeScale"), format!("{:.1}", self.loupe_scale)),
            (w!("PlaybackMode"), self.queue.mode.index().to_string()),
            (w!("Shuffle"), flag(self.queue.shuffle)),
            (w!("OverlayPhoto"), flag(self.overlay_photo)),
            (w!("OverlayVideo"), flag(self.overlay_video)),
            (w!("OverlayAutoHide"), flag(self.overlay_autohide)),
            (w!("SlideshowSeconds"), self.slideshow_seconds.to_string()),
            (w!("PhotoBackground"), self.photo_background.to_string()),
            (w!("Checkerboard"), flag(self.checkerboard)),
            (w!("NoUpscale"), flag(self.no_upscale)),
            (w!("SmoothZoom"), flag(self.smooth_zoom)),
            (w!("KeepZoom"), flag(self.keep_zoom)),
            (w!("SkipRawTwins"), flag(self.skip_raw_twins)),
            (
                w!("PlaylistThumbnailHeight"),
                self.playlist_thumbnail_height.to_string(),
            ),
            (
                w!("AudioCoverPlaceholder"),
                flag(self.audio_cover_placeholder),
            ),
            (w!("SeparateMediaTypes"), flag(self.separate_media_types)),
            (w!("ConfirmDelete"), flag(self.confirm_delete)),
            (w!("ResumeVideo"), flag(self.resume_video)),
            (w!("ReplayGain"), flag(self.replay_gain)),
            (w!("SeekStep"), self.seek_step_sec.to_string()),
            (w!("FrameFormat"), self.frame_format.extension().to_string()),
            (w!("ResumeThreshold"), self.resume_threshold_sec.to_string()),
            (
                w!("ContactSheetColumns"),
                self.contact_sheet_columns.to_string(),
            ),
            (w!("ContactSheetRows"), self.contact_sheet_rows.to_string()),
            (w!("SeekPreview"), flag(self.seek_preview)),
            (w!("WheelZoom"), flag(self.wheel_zoom)),
            (w!("PhotoEditor"), self.photo_editor.clone()),
            (w!("VideoEditor"), self.video_editor.clone()),
            (w!("AudioEditor"), self.audio_editor.clone()),
            // The default is stored as empty, so a changed default reaches users who never edited it.
            (
                w!("PhotoOSDTemplate"),
                template_to_ini(&self.photo_osd, osd_template::DEFAULT_PHOTO),
            ),
            (
                w!("VideoOSDTemplate"),
                template_to_ini(&self.video_osd, osd_template::DEFAULT_VIDEO),
            ),
            (w!("PhotoStatusBar"), flag(self.photo_status_bar)),
            (w!("VideoStatusBar"), flag(self.video_status_bar)),
            (w!("AudioStatusBar"), flag(self.audio_status_bar)),
            (
                w!("PhotoStatusBarTemplate"),
                template_to_ini(
                    &self.photo_status_bar_template,
                    osd_template::DEFAULT_PHOTO_STATUS_BAR,
                ),
            ),
            (
                w!("VideoStatusBarTemplate"),
                template_to_ini(
                    &self.video_status_bar_template,
                    osd_template::DEFAULT_VIDEO_STATUS_BAR,
                ),
            ),
            (
                w!("AudioStatusBarTemplate"),
                template_to_ini(
                    &self.audio_status_bar_template,
                    osd_template::DEFAULT_AUDIO_STATUS_BAR,
                ),
            ),
            (w!("Deinterlace"), self.deinterlace.as_mpv().to_string()),
            (w!("MpvConfig"), self.mpv_config.clone()),
        ]
    }

    /// Writes the settings that differ from `before` (what was loaded or last saved), so keys
    /// another viewer window or the user changed in the meantime are kept. Returns false if any
    /// write failed (e.g. read-only location).
    pub fn save(&self, before: &ViewerConfig) -> bool {
        self.save_to(before, &ini_path())
    }

    fn save_to(&self, before: &ViewerConfig, path: &Path) -> bool {
        let changed: Vec<(PCWSTR, String)> = self
            .entries()
            .into_iter()
            .zip(before.entries())
            .filter(|((_, value), (_, old))| value != old)
            .map(|(entry, _)| entry)
            .collect();
        if changed.is_empty() {
            return true;
        }
        prepare_unicode(path);
        let ini = HSTRING::from(path.as_os_str());
        changed
            .into_iter()
            // Every write is attempted, so one failure doesn't drop the rest.
            .filter(|(key, value)| unsafe {
                WritePrivateProfileStringW(SECTION, *key, &HSTRING::from(value), &ini).is_err()
            })
            .count()
            == 0
    }
}

#[cfg(test)]
impl FolderPlaylistVisibility {
    pub(crate) fn test_all() -> Self {
        Self {
            audio: true,
            photo: true,
            video: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::WindowsProgramming::GetPrivateProfileStringW;

    #[test]
    fn folder_playlist_restores_visibility_independently() {
        let path = std::env::temp_dir().join(format!(
            "mediares_playlist_visibility_{}.ini",
            std::process::id()
        ));
        std::fs::write(&path, "[Settings]\r\n").unwrap();

        let mut photo_window = FolderPlaylistVisibility::load_from(&path);
        let mut audio_window = FolderPlaylistVisibility::load_from(&path);
        assert!(audio_window.visible(MediaGroup::Audio));
        assert!(!photo_window.visible(MediaGroup::Photo));
        assert!(!photo_window.visible(MediaGroup::Video));

        photo_window.toggle_at(MediaGroup::Photo, &path);
        audio_window.toggle_at(MediaGroup::Audio, &path);
        let mut reopened = FolderPlaylistVisibility::load_from(&path);
        assert!(reopened.visible(MediaGroup::Photo));
        assert!(!reopened.visible(MediaGroup::Video));
        assert!(!reopened.visible(MediaGroup::Audio));

        reopened.toggle_at(MediaGroup::Video, &path);
        let reopened = FolderPlaylistVisibility::load_from(&path);
        assert!(reopened.visible(MediaGroup::Photo));
        assert!(reopened.visible(MediaGroup::Video));
        assert!(!reopened.visible(MediaGroup::Audio));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn saving_viewer_settings_preserves_manual_prefetch_key() {
        let path =
            std::env::temp_dir().join(format!("mediares_manual_ini_{}.ini", std::process::id()));
        std::fs::write(
            &path,
            "[Settings]\r\nPrefetchThreads=7\r\nVolume=40\r\n[Other]\r\nCustom=keep\r\n",
        )
        .unwrap();
        let before = ViewerConfig::default();
        let mut after = before.clone();
        after.wheel_zoom = !before.wheel_zoom;
        assert!(after.save_to(&before, &path));
        let ini = HSTRING::from(path.as_os_str());
        let section = Section::read(&ini);
        assert_eq!(section.int("PrefetchThreads", -1), 7);
        assert_eq!(section.int("Volume", -1), 40);
        assert_eq!(section.int("WheelZoom", -1), i32::from(after.wheel_zoom));
        assert!(String::from_utf16_lossy(
            &std::fs::read(&path).unwrap()[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect::<Vec<_>>()
        )
        .contains("Custom=keep"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn time_remaining_round_trip_and_preserved_by_viewer_config_save() {
        let path =
            std::env::temp_dir().join(format!("mediares_time_rem_{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(!load_time_remaining_from(&path));

        save_time_remaining_to(true, &path);
        assert!(load_time_remaining_from(&path));

        let before = ViewerConfig::default();
        let mut after = before.clone();
        after.wheel_zoom = !before.wheel_zoom;
        assert!(after.save_to(&before, &path));
        assert!(load_time_remaining_from(&path));

        save_time_remaining_to(false, &path);
        assert!(!load_time_remaining_from(&path));
        std::fs::remove_file(path).unwrap();
    }

    /// The section read gives what the per-key calls it replaced gave, on the same file.
    #[test]
    fn section_reads_like_the_profile_api() {
        let text = [
            "[Other]",
            "Dup=other section",
            "[settings]",
            "; Comment=1",
            "  Spaced  =   value with spaces   ",
            r#"Quoted="C:\a b\x.exe""#,
            r#"HalfQuoted="C:\a b\x.exe" -n %1"#,
            "Single='abc'",
            "Dup=first",
            "DUP=second",
            "Num1= 12abc",
            "Num2=-5",
            "Num3=0x10",
            "Num4=",
            "Num5=abc",
            "Num6=+7",
            "Num7=4294967295",
            "Num8=16777215",
            "NoEquals",
            "Empty=",
            "Тема=Значение",
        ]
        .join("\r\n");
        let path = std::env::temp_dir().join(format!("mediares_ini_{}.ini", std::process::id()));
        // UTF-16 with a BOM, as the profile API reads non-ASCII text.
        let wide: Vec<u8> = [0xFEFFu16]
            .into_iter()
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        std::fs::write(&path, wide).unwrap();
        let ini = HSTRING::from(path.as_os_str());
        let section = Section::read(&ini);

        let api_string = |key: &str| {
            let mut buf = [0u16; 512];
            let len = unsafe {
                GetPrivateProfileStringW(
                    SECTION,
                    &HSTRING::from(key),
                    w!("<default>"),
                    Some(&mut buf),
                    &ini,
                )
            };
            String::from_utf16_lossy(&buf[..len as usize])
        };
        let api_int =
            |key: &str| unsafe { GetPrivateProfileIntW(SECTION, &HSTRING::from(key), -99, &ini) };
        let strings = [
            "Spaced",
            "Quoted",
            "HalfQuoted",
            "Single",
            "Dup",
            "dup",
            "Comment",
            "; Comment",
            "NoEquals",
            "Empty",
            "Missing",
            "Тема",
        ];
        let ints = [
            "Num1", "Num2", "Num3", "Num4", "Num5", "Num6", "Num7", "Num8", "Missing", "Spaced",
        ];
        let results: Vec<_> = strings
            .iter()
            .map(|k| (api_string(k), section.string(k, "<default>")))
            .collect();
        let numbers: Vec<_> = ints
            .iter()
            .map(|k| (api_int(k), section.int(k, -99)))
            .collect();
        let _ = std::fs::remove_file(&path);

        for (key, (api, ours)) in strings.iter().zip(results) {
            assert_eq!(api, ours, "string {key}");
        }
        for (key, (api, ours)) in ints.iter().zip(numbers) {
            assert_eq!(api, ours, "int {key}");
        }
    }

    /// Text outside the ANSI code page survives a save, in a new INI and in one an older version
    /// wrote in ANSI (whose content is kept).
    #[test]
    fn ini_is_written_in_utf16() {
        let dir = std::env::temp_dir().join(format!("mediares_ini16_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let value = r"C:\Jürgen\編集\ed.exe {name} × — 😀";
        for (name, old) in [
            ("new.ini", None),
            ("old.ini", Some("[Settings]\r\nVolume=40\r\n")),
        ] {
            let path = dir.join(name);
            if let Some(old) = old {
                std::fs::write(&path, old).unwrap();
            }
            prepare_unicode(&path);
            assert!(std::fs::read(&path).unwrap().starts_with(&[0xFF, 0xFE]));
            let ini = HSTRING::from(path.as_os_str());
            unsafe {
                WritePrivateProfileStringW(SECTION, w!("PhotoEditor"), &HSTRING::from(value), &ini)
                    .unwrap();
            }
            let section = Section::read(&ini);
            assert_eq!(section.string("PhotoEditor", ""), value, "{name}");
            if old.is_some() {
                assert_eq!(section.int("Volume", 0), 40);
            }
            // Already UTF-16: left as it is.
            let before = std::fs::read(&path).unwrap();
            prepare_unicode(&path);
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn editor_arguments_keep_their_quotes_after_saving() {
        let path =
            std::env::temp_dir().join(format!("mediares_command_{}.ini", std::process::id()));
        let original = ViewerConfig::default();
        let editor = r#""C:\Program Files\App\app.exe" -n "%1""#;
        let updated = ViewerConfig {
            photo_editor: editor.into(),
            ..original.clone()
        };
        assert!(updated.save_to(&original, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        let _ = std::fs::remove_file(path);
        assert_eq!(section.editor("PhotoEditor"), editor);
        assert_eq!(
            Section::parse(r"PhotoEditor='C:\Program Files\App\app.exe'").editor("PhotoEditor"),
            r"C:\Program Files\App\app.exe"
        );
        assert_eq!(
            crate::file_actions::split_command(editor, |_| false),
            (r"C:\Program Files\App\app.exe", r#"-n "%1""#)
        );
    }

    #[test]
    fn separate_media_types_defaults_false_and_round_trips() {
        let default = ViewerConfig::default();
        assert!(!default.separate_media_types);

        let path = std::env::temp_dir().join(format!(
            "mediares_separate_media_{}.ini",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let updated = ViewerConfig {
            separate_media_types: true,
            ..default.clone()
        };
        assert!(updated.save_to(&default, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        assert_eq!(section.int("SeparateMediaTypes", 0), 1);

        let reverted = ViewerConfig {
            separate_media_types: false,
            ..updated.clone()
        };
        assert!(reverted.save_to(&updated, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(section.int("SeparateMediaTypes", -1), 0);
    }

    #[test]
    fn empty_osd_template_round_trips_distinct_from_default() {
        let default = ViewerConfig::default();
        let path =
            std::env::temp_dir().join(format!("mediares_empty_osd_{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&path);

        // Saving an intentionally blank template writes the blank marker rather than empty.
        let blank = ViewerConfig {
            photo_osd: String::new(),
            video_osd: String::new(),
            ..default.clone()
        };
        assert!(blank.save_to(&default, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        assert_eq!(
            template(
                section.string("PhotoOSDTemplate", ""),
                osd_template::DEFAULT_PHOTO
            ),
            ""
        );
        assert_eq!(
            template(
                section.string("VideoOSDTemplate", ""),
                osd_template::DEFAULT_VIDEO
            ),
            ""
        );

        // A literal single backslash survives round-trip as a backslash, not as blank.
        let literal_backslash = ViewerConfig {
            photo_osd: "\\".into(),
            ..blank.clone()
        };
        assert!(literal_backslash.save_to(&blank, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        assert_eq!(
            template(
                section.string("PhotoOSDTemplate", ""),
                osd_template::DEFAULT_PHOTO
            ),
            "\\"
        );

        // Restoring the default clears the INI value back to default-on-load.
        assert!(default.save_to(&literal_backslash, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            template(
                section.string("PhotoOSDTemplate", ""),
                osd_template::DEFAULT_PHOTO
            ),
            osd_template::DEFAULT_PHOTO
        );
    }

    #[test]
    fn checkerboard_defaults_false_and_round_trips() {
        let default = ViewerConfig::default();
        assert!(!default.checkerboard);

        let path =
            std::env::temp_dir().join(format!("mediares_checkerboard_{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let updated = ViewerConfig {
            checkerboard: true,
            ..default.clone()
        };
        assert!(updated.save_to(&default, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        assert_eq!(section.int("Checkerboard", 0), 1);

        let reverted = ViewerConfig {
            checkerboard: false,
            ..updated.clone()
        };
        assert!(reverted.save_to(&updated, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(section.int("Checkerboard", -1), 0);
    }

    #[test]
    fn mpv_config_defaults_empty_and_round_trips() {
        let default = ViewerConfig::default();
        assert!(default.mpv_config.is_empty());

        let path =
            std::env::temp_dir().join(format!("mediares_mpv_config_{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&path);

        let sample = r"C:\Users\Test User\mpv portable\mpv.conf".to_string();
        let updated = ViewerConfig {
            mpv_config: sample.clone(),
            ..default.clone()
        };
        assert!(updated.save_to(&default, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        assert_eq!(section.string("MpvConfig", ""), sample);

        assert!(default.save_to(&updated, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(section.string("MpvConfig", "fallback"), "");
    }

    #[test]
    fn photo_status_bar_defaults_and_round_trips() {
        let default = ViewerConfig::default();
        assert!(default.photo_status_bar);
        assert!(default.video_status_bar);
        assert!(default.audio_status_bar);
        assert_eq!(
            default.photo_status_bar_template,
            osd_template::DEFAULT_PHOTO_STATUS_BAR
        );
        assert_eq!(
            default.video_status_bar_template,
            osd_template::DEFAULT_VIDEO_STATUS_BAR
        );
        assert_eq!(
            default.audio_status_bar_template,
            osd_template::DEFAULT_AUDIO_STATUS_BAR
        );

        let path = std::env::temp_dir().join(format!(
            "mediares_photo_status_bar_{}.ini",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let updated = ViewerConfig {
            photo_status_bar: false,
            video_status_bar: false,
            audio_status_bar: false,
            photo_status_bar_template: "{name} | {size}".into(),
            video_status_bar_template: "{name} | {codec}".into(),
            audio_status_bar_template: "{artist} | {title}".into(),
            ..default.clone()
        };
        assert!(updated.save_to(&default, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        assert_eq!(section.int("PhotoStatusBar", 1), 0);
        assert_eq!(section.int("VideoStatusBar", 1), 0);
        assert_eq!(section.int("AudioStatusBar", 1), 0);
        assert_eq!(
            template(
                section.string("PhotoStatusBarTemplate", ""),
                osd_template::DEFAULT_PHOTO_STATUS_BAR
            ),
            "{name} | {size}"
        );
        assert_eq!(
            template(
                section.string("VideoStatusBarTemplate", ""),
                osd_template::DEFAULT_VIDEO_STATUS_BAR
            ),
            "{name} | {codec}"
        );
        assert_eq!(
            template(
                section.string("AudioStatusBarTemplate", ""),
                osd_template::DEFAULT_AUDIO_STATUS_BAR
            ),
            "{artist} | {title}"
        );

        // Intentionally blank templates stay distinct from defaults.
        let blank = ViewerConfig {
            photo_status_bar_template: String::new(),
            video_status_bar_template: String::new(),
            audio_status_bar_template: String::new(),
            ..updated.clone()
        };
        assert!(blank.save_to(&updated, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        assert_eq!(
            template(
                section.string("PhotoStatusBarTemplate", ""),
                osd_template::DEFAULT_PHOTO_STATUS_BAR
            ),
            ""
        );
        assert_eq!(
            template(
                section.string("VideoStatusBarTemplate", ""),
                osd_template::DEFAULT_VIDEO_STATUS_BAR
            ),
            ""
        );
        assert_eq!(
            template(
                section.string("AudioStatusBarTemplate", ""),
                osd_template::DEFAULT_AUDIO_STATUS_BAR
            ),
            ""
        );

        // Restoring defaults clears templates back to empty (default-on-load).
        assert!(default.save_to(&blank, &path));
        let section = Section::read(&HSTRING::from(path.as_os_str()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(section.int("PhotoStatusBar", 0), 1);
        assert_eq!(section.int("VideoStatusBar", 0), 1);
        assert_eq!(section.int("AudioStatusBar", 0), 1);
        assert_eq!(
            template(
                section.string("PhotoStatusBarTemplate", ""),
                osd_template::DEFAULT_PHOTO_STATUS_BAR
            ),
            osd_template::DEFAULT_PHOTO_STATUS_BAR
        );
        assert_eq!(
            template(
                section.string("VideoStatusBarTemplate", ""),
                osd_template::DEFAULT_VIDEO_STATUS_BAR
            ),
            osd_template::DEFAULT_VIDEO_STATUS_BAR
        );
        assert_eq!(
            template(
                section.string("AudioStatusBarTemplate", ""),
                osd_template::DEFAULT_AUDIO_STATUS_BAR
            ),
            osd_template::DEFAULT_AUDIO_STATUS_BAR
        );
    }

    #[test]
    fn playback_speeds_round_trip_independently_and_clamp() {
        let path =
            std::env::temp_dir().join(format!("mediares_speeds_{}.ini", std::process::id()));
        std::fs::write(&path, "[Settings]\r\n").unwrap();

        assert_eq!(load_speed_from(&path, AUDIO_SPEED), 1.0);
        assert_eq!(load_speed_from(&path, VIDEO_SPEED), 1.0);

        save_speed_to(&path, AUDIO_SPEED, 1.5);
        save_speed_to(&path, VIDEO_SPEED, 0.75);
        assert_eq!(load_speed_from(&path, AUDIO_SPEED), 1.5);
        assert_eq!(load_speed_from(&path, VIDEO_SPEED), 0.75);

        save_speed_to(&path, AUDIO_SPEED, 1.25);
        assert_eq!(load_speed_from(&path, AUDIO_SPEED), 1.25);
        assert_eq!(load_speed_from(&path, VIDEO_SPEED), 0.75);

        save_speed_to(&path, AUDIO_SPEED, 10.0);
        save_speed_to(&path, VIDEO_SPEED, 0.05);
        assert_eq!(load_speed_from(&path, AUDIO_SPEED), 3.0);
        assert_eq!(load_speed_from(&path, VIDEO_SPEED), 0.25);

        std::fs::remove_file(path).unwrap();
    }
}
