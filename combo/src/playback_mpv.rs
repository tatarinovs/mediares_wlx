//! Playback via libmpv when `libmpv-2.dll` is found (next to the plugin or next to TC): video
//! instead of [`crate::playback_video`], audio the pure-Rust player can't decode, video
//! thumbnails, and photos WIC has no Store extension for (HEIC, AVIF, JPEG XL). Plays whatever
//! mpv's FFmpeg can, regardless of the system's Media Foundation codecs.
//!
//! mpv renders video into its own child window inside the surface (`wid`). Its events are read
//! on a thread of ours and posted to the viewer as [`WM_MEDIA_EVENT`] with the matching Media
//! Foundation event codes, so the viewer handles both backends alike.
//!
//! The GPU shader cache is essential: without it every new player compiles the renderer's
//! shaders again, about 250 ms before the first frame.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{s, HSTRING};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::LOGFONTW;
use windows::Win32::Media::MediaFoundation::{
    MF_MEDIA_ENGINE_EVENT, MF_MEDIA_ENGINE_EVENT_DURATIONCHANGE, MF_MEDIA_ENGINE_EVENT_ENDED,
    MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_FORMATCHANGE,
    MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_EVENT_PAUSE,
    MF_MEDIA_ENGINE_EVENT_SEEKED, MF_MEDIA_ENGINE_EVENT_TIMEUPDATE,
    MF_MEDIA_ENGINE_EVENT_VOLUMECHANGE,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH,
};

use mediares_core::audio_tags::AudioTags;
use mediares_core::image::{DynamicImage, RgbaImage};
use mediares_core::mf_audio::AudioStreamMeta;
use mediares_core::video_frame::VideoMeta;

use crate::media_events::{Event as MediaEvent, Events};
use crate::playback_video::{AudioTrack, Osd, SubtitleTrack};
use crate::transport_bar::Transport;

const DLL_NAME: &str = "libmpv-2.dll";

// mpv_format
const FORMAT_NONE: c_int = 0;
const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;
const FORMAT_NODE_MAP: c_int = 8;
const FORMAT_BYTE_ARRAY: c_int = 9;

// mpv_event_id
const EVENT_NONE: c_int = 0;
const EVENT_SHUTDOWN: c_int = 1;
const EVENT_END_FILE: c_int = 7;
const EVENT_FILE_LOADED: c_int = 8;
const EVENT_VIDEO_RECONFIG: c_int = 17;
const EVENT_PLAYBACK_RESTART: c_int = 21;
const EVENT_PROPERTY_CHANGE: c_int = 22;

/// `mpv_end_file_reason`
const END_FILE_ERROR: c_int = 4;

#[repr(C)]
struct Event {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct EventProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct EventEndFile {
    reason: c_int,
    error: c_int,
}

#[repr(C)]
struct Node {
    u: NodeValue,
    format: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
union NodeValue {
    string: *mut c_char,
    int64: i64,
    list: *mut NodeList,
    ba: *mut ByteArray,
}

#[repr(C)]
struct NodeList {
    num: c_int,
    values: *mut Node,
    keys: *mut *mut c_char,
}

#[repr(C)]
struct ByteArray {
    data: *mut c_void,
    size: usize,
}

type Handle = *mut c_void;

/// libmpv entry points (the DLL stays loaded for the life of the process).
struct Api {
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(Handle),
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    load_config_file: Option<unsafe extern "C" fn(Handle, *const c_char) -> c_int>,
    get_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    command_ret: unsafe extern "C" fn(Handle, *const *const c_char, *mut Node) -> c_int,
    free_node_contents: unsafe extern "C" fn(*mut Node),
    observe_property: unsafe extern "C" fn(Handle, u64, *const c_char, c_int) -> c_int,
    wait_event: unsafe extern "C" fn(Handle, f64) -> *mut Event,
    wakeup: unsafe extern "C" fn(Handle),
    free: unsafe extern "C" fn(*mut c_void),
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe { load_api() }).as_ref()
}

/// libmpv can be loaded: video plays through it.
pub fn available() -> bool {
    api().is_some()
}

/// Advertise optional formats based on the DLL's presence. Opening it here, even to
/// read only the PE header, can block the first Lister call on an antivirus scan.
pub fn dll_present() -> bool {
    dll_candidates().next().is_some()
}

fn matches_process_arch(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut dos = [0u8; 64];
    if file.read_exact(&mut dos).is_err() || &dos[..2] != b"MZ" {
        return false;
    }
    let pe_off = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]) as u64;
    if file.seek(SeekFrom::Start(pe_off)).is_err() {
        return false;
    }
    let mut pe = [0u8; 6];
    if file.read_exact(&mut pe).is_err() || &pe[..4] != b"PE\0\0" {
        return false;
    }
    let machine = u16::from_le_bytes([pe[4], pe[5]]);
    #[cfg(target_arch = "x86")]
    return machine == 0x014C;
    #[cfg(target_arch = "x86_64")]
    return machine == 0x8664;
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    return false;
}

/// Next to the plugin, then next to TC. Never by bare name: the DLL search path includes the
/// current directory, which in TC is whatever folder the panel shows.
fn dll_candidates() -> impl Iterator<Item = PathBuf> {
    let exe = std::env::current_exe().ok();
    [crate::config::dll_path(), exe]
        .into_iter()
        .flatten()
        .filter_map(|p| Some(p.parent()?.join(DLL_NAME)))
        .filter(|p| p.is_file())
}

unsafe fn load_api() -> Option<Api> {
    let mut compatible = dll_candidates().filter(|p| matches_process_arch(p));
    let module = compatible.find_map(|p| {
        // Altered search path: the DLL's own dependencies resolve from its folder.
        LoadLibraryExW(
            &HSTRING::from(p.as_path()),
            None,
            LOAD_WITH_ALTERED_SEARCH_PATH,
        )
        .ok()
    })?;
    macro_rules! entry {
        ($name:literal) => {{
            let Some(f) = GetProcAddress(module, s!($name)) else {
                let _ = windows::Win32::Foundation::FreeLibrary(module);
                return None;
            };
            // Every field is a function pointer, the size of `f`.
            std::mem::transmute_copy(&f)
        }};
    }
    Some(Api {
        create: entry!("mpv_create"),
        initialize: entry!("mpv_initialize"),
        terminate_destroy: entry!("mpv_terminate_destroy"),
        set_option_string: entry!("mpv_set_option_string"),
        set_property_string: entry!("mpv_set_property_string"),
        load_config_file: GetProcAddress(module, s!("mpv_load_config_file"))
            .map(|f| std::mem::transmute_copy(&f)),
        get_property: entry!("mpv_get_property"),
        command: entry!("mpv_command"),
        command_ret: entry!("mpv_command_ret"),
        free_node_contents: entry!("mpv_free_node_contents"),
        observe_property: entry!("mpv_observe_property"),
        wait_event: entry!("mpv_wait_event"),
        wakeup: entry!("mpv_wakeup"),
        free: entry!("mpv_free"),
    })
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Every handle: the user's mpv.conf, scripts and key bindings stay out of the viewer.
const BASE_OPTIONS: &[(&str, &str)] = &[
    ("config", "no"),
    ("terminal", "no"),
    ("load-scripts", "no"),
    ("ytdl", "no"),
    ("osc", "no"),
    ("input-default-bindings", "no"),
    ("input-vo-keyboard", "no"),
    ("input-media-keys", "no"),
];

/// Options re-applied after loading a user `mpv.conf` so it cannot hijack embedded hosting,
/// input, cursor handling, or OSD overlay ownership.
const VIEWER_INVARIANT_OPTIONS: &[(&str, &str)] = &[
    ("config", "no"),
    ("terminal", "no"),
    ("load-scripts", "no"),
    ("ytdl", "no"),
    ("osc", "no"),
    ("input-default-bindings", "no"),
    ("input-vo-keyboard", "no"),
    ("input-media-keys", "no"),
    ("idle", "yes"),
    ("keep-open", "yes"),
    ("volume-max", "100"),
    ("input-cursor", "no"),
    ("input-cursor-passthrough", "yes"),
    ("cursor-autohide", "no"),
    ("osd-level", "0"),
    ("osd-bar", "no"),
];

/// An initialized handle with [`BASE_OPTIONS`] and `options`.
unsafe fn create_handle(api: &Api, options: &[(&str, &str)]) -> Option<Handle> {
    let _fp = crate::fp_env::Scope::new();
    let handle = (api.create)();
    if handle.is_null() {
        return None;
    }
    for &(name, value) in BASE_OPTIONS.iter().chain(options) {
        (api.set_option_string)(handle, cstr(name).as_ptr(), cstr(value).as_ptr());
    }
    if (api.initialize)(handle) < 0 {
        (api.terminate_destroy)(handle);
        return None;
    }
    Some(handle)
}

/// An initialized video handle, optionally loading a user `mpv.conf` (and falling back to the
/// built-in defaults if initialization fails with that config).
unsafe fn create_video_handle(
    api: &Api,
    wid: &str,
    shader_cache: &str,
    mpv_config: &str,
) -> Option<Handle> {
    let try_build = |config_path: Option<&Path>| -> Option<Handle> {
        let _fp = crate::fp_env::Scope::new();
        let handle = (api.create)();
        if handle.is_null() {
            return None;
        }
        let defaults = [
            ("wid", wid),
            ("gpu-shader-cache-dir", shader_cache),
            // Clicks and the cursor belong to the viewer (the surface is transparent to them).
            ("input-cursor", "no"),
            ("input-cursor-passthrough", "yes"),
            ("cursor-autohide", "no"),
            ("osd-level", "0"),
            ("osd-bar", "no"),
            ("vo", "gpu-next"),
            ("hwdec", "auto-safe"),
            ("deinterlace", "auto"),
            // Keep reading video packets ahead through brief stalls on a busy disk.
            ("demuxer-readahead-secs", "8"),
            ("gpu-shader-cache", "yes"),
            ("screenshot-sw", "no"),
        ];
        for &(name, value) in BASE_OPTIONS
            .iter()
            .chain(PLAYER_OPTIONS)
            .chain(&defaults)
        {
            (api.set_option_string)(handle, cstr(name).as_ptr(), cstr(value).as_ptr());
        }
        if let (Some(path), Some(load_cfg)) = (config_path, api.load_config_file) {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                (api.set_option_string)(
                    handle,
                    cstr("config-dir").as_ptr(),
                    cstr(&parent.to_string_lossy()).as_ptr(),
                );
            }
            // Non-zero returns (e.g. MPV_ERROR_OPTION_ERROR for options missing in compact builds)
            // still apply the recognized options; only `mpv_initialize` decides fatal failure.
            let _ = load_cfg(handle, cstr(&path.to_string_lossy()).as_ptr());
            for &(name, value) in VIEWER_INVARIANT_OPTIONS {
                (api.set_option_string)(handle, cstr(name).as_ptr(), cstr(value).as_ptr());
            }
            (api.set_option_string)(handle, cstr("wid").as_ptr(), cstr(wid).as_ptr());
        }
        if (api.initialize)(handle) < 0 {
            (api.terminate_destroy)(handle);
            return None;
        }
        Some(handle)
    };
    let trimmed = mpv_config.trim();
    let user_cfg = (!trimmed.is_empty())
        .then(|| Path::new(trimmed))
        .filter(|p| p.is_file());
    if user_cfg.is_some() {
        try_build(user_cfg).or_else(|| try_build(None))
    } else {
        try_build(None)
    }
}

unsafe fn command(api: &Api, handle: Handle, args: &[&str]) -> bool {
    let owned: Vec<CString> = args.iter().map(|a| cstr(a)).collect();
    let mut argv: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
    argv.push(std::ptr::null());
    (api.command)(handle, argv.as_ptr()) >= 0
}

/// The current video frame at its native size, as top-down BGRA rows.
unsafe fn screenshot(api: &Api, handle: Handle) -> Option<(u32, u32, Vec<u8>)> {
    let args = [cstr("screenshot-raw"), cstr("video")];
    let argv = [args[0].as_ptr(), args[1].as_ptr(), std::ptr::null()];
    let mut node = Node {
        u: NodeValue { int64: 0 },
        format: FORMAT_NONE,
    };
    if (api.command_ret)(handle, argv.as_ptr(), &mut node) < 0 {
        return None;
    }
    let frame = read_screenshot(&node);
    (api.free_node_contents)(&mut node);
    frame
}

/// How long a video thumbnail may take to decode.
const VIDEO_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
/// A photo: a 24 MP HEIC takes about 0.6 s.
const PICTURE_TIMEOUT: Duration = Duration::from_secs(3);

/// Photo formats supported by the optional libmpv decoder.
pub const PICTURE_EXTS: &[&str] = &["heic", "heif", "hif", "avif", "jxl"];
pub const HEIF_EXTS: &[&str] = &["heic", "heif", "hif"];

/// The frame at `fraction` (0..1) of the duration (the key frame before it), for thumbnails.
pub fn video_frame(path: &Path, fraction: f64, fit: (u32, u32)) -> Option<RgbaImage> {
    let start = format!("{:.3}%", fraction.clamp(0.0, 1.0) * 100.0);
    grab_frame(path, &start, VIDEO_FRAME_TIMEOUT, Some(fit), &[]).map(|frame| frame.image)
}

/// A photo with the container transforms applied by mpv (HEIF `irot` / `imir`).
pub fn picture(path: &Path, fit: Option<(u32, u32)>) -> Option<(DynamicImage, (u32, u32))> {
    let heic = mediares_core::probe::has_extension(path, HEIF_EXTS);
    let options: &[(&str, &str)] = if heic {
        // A tiled HEIC opens a decoder for each small, independent still image.
        &[("vd-lavc-threads", "1")]
    } else {
        &[]
    };
    if let Some(fit) = fit {
        let frame = grab_frame(path, "0", PICTURE_TIMEOUT, Some(fit), options)?;
        if let Some(full) = frame.source_size {
            let expected = mediares_core::image_decode::fitted_size(full, fit);
            let (w, h) = frame.image.dimensions();
            // If the filter is unavailable, the caller can shrink the full image.
            if (w, h) == full
                || (w <= fit.0
                    && h <= fit.1
                    && w.abs_diff(expected.0) <= 1
                    && h.abs_diff(expected.1) <= 1)
            {
                return Some((DynamicImage::ImageRgba8(frame.image), full));
            }
        }
        // A container rotation after scaling can change the effective bounds.
    }
    let frame = grab_frame(path, "0", PICTURE_TIMEOUT, None, options)?;
    let full = frame.image.dimensions();
    Some((DynamicImage::ImageRgba8(frame.image), full))
}

struct GrabbedFrame {
    image: RgbaImage,
    source_size: Option<(u32, u32)>,
}

/// The first frame from `start`, decoded without a window or sound.
fn grab_frame(
    path: &Path,
    start: &str,
    timeout: Duration,
    fit: Option<(u32, u32)>,
    extra_options: &[(&str, &str)],
) -> Option<GrabbedFrame> {
    let _fp = crate::fp_env::Scope::new();
    let api = api()?;
    let ((w, h, mut pixels), source_size) = unsafe {
        let filter = fit.map(|(w, h)| {
            format!(
                "lavfi=[scale=w='min(iw,{})':h='min(ih,{})':force_original_aspect_ratio=decrease]",
                w.max(1),
                h.max(1)
            )
        });
        let mut options = vec![
            ("vo", "null"),
            ("ao", "null"),
            ("aid", "no"),
            ("sid", "no"),
            ("pause", "yes"),
            ("hwdec", "no"),
            ("hr-seek", "no"),
            ("start", start),
            ("idle", "yes"),
            ("keep-open", "yes"),
        ];
        options.extend_from_slice(extra_options);
        if let Some(filter) = &filter {
            options.push(("vf", filter));
        }
        let handle = create_handle(api, &options)?;
        let frame = first_frame(api, handle, path, timeout).map(|frame| {
            let source = fit.and_then(|_| Props { api, handle }.source_image_size());
            (frame, source)
        });
        (api.terminate_destroy)(handle);
        frame?
    };
    pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .for_each(|px| px.swap(0, 2));
    Some(GrabbedFrame {
        image: RgbaImage::from_raw(w, h, pixels)?,
        source_size,
    })
}

unsafe fn first_frame(
    api: &Api,
    handle: Handle,
    path: &Path,
    timeout: Duration,
) -> Option<(u32, u32, Vec<u8>)> {
    if !command(api, handle, &["loadfile", &path.to_string_lossy()]) {
        return None;
    }
    wait_frame(api, handle, timeout)
}

unsafe fn wait_frame(api: &Api, handle: Handle, timeout: Duration) -> Option<(u32, u32, Vec<u8>)> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        match (*(api.wait_event)(handle, left.as_secs_f64())).event_id {
            // Timed out, or the file failed.
            EVENT_NONE | EVENT_END_FILE | EVENT_SHUTDOWN => return None,
            // Paused: the frame at the start position is on the (null) video output.
            EVENT_PLAYBACK_RESTART => return screenshot(api, handle),
            _ => {}
        }
    }
}

/// One demuxer/decoder for all the frames of a contact sheet.
pub struct FrameSession {
    api: &'static Api,
    handle: Handle,
}

impl FrameSession {
    pub fn open(path: &Path, fit: (u32, u32)) -> Option<Self> {
        let api = api()?;
        let filter = format!(
            "lavfi=[scale=w='min(iw,{})':h='min(ih,{})':force_original_aspect_ratio=decrease]",
            fit.0.max(1),
            fit.1.max(1)
        );
        unsafe {
            let handle = create_handle(
                api,
                &[
                    ("vo", "null"),
                    ("ao", "null"),
                    ("aid", "no"),
                    ("sid", "no"),
                    ("pause", "yes"),
                    ("hwdec", "no"),
                    ("idle", "yes"),
                    ("keep-open", "yes"),
                    ("vf", &filter),
                ],
            )?;
            let session = Self { api, handle };
            first_frame(api, handle, path, VIDEO_FRAME_TIMEOUT)?;
            Some(session)
        }
    }

    pub fn frame_at(&self, seconds: f64) -> Option<(RgbaImage, f64)> {
        unsafe {
            if !command(
                self.api,
                self.handle,
                &[
                    "seek",
                    &format!("{:.6}", seconds.max(0.0)),
                    "absolute+exact",
                ],
            ) {
                return None;
            }
            let (w, h, mut pixels) = wait_frame(self.api, self.handle, VIDEO_FRAME_TIMEOUT)?;
            let shown = get_f64(self.api, self.handle, "time-pos").unwrap_or(seconds);
            pixels
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p.swap(0, 2));
            Some((RgbaImage::from_raw(w, h, pixels)?, shown))
        }
    }
}

impl Drop for FrameSession {
    fn drop(&mut self) {
        unsafe { (self.api.terminate_destroy)(self.handle) };
    }
}

unsafe fn get_raw<T: Default>(api: &Api, handle: Handle, name: &str, format: c_int) -> Option<T> {
    let mut value = T::default();
    let r = (api.get_property)(
        handle,
        cstr(name).as_ptr(),
        format,
        &mut value as *mut T as *mut c_void,
    );
    (r >= 0).then_some(value)
}

unsafe fn get_f64(api: &Api, handle: Handle, name: &str) -> Option<f64> {
    get_raw::<f64>(api, handle, name, FORMAT_DOUBLE).filter(|v| v.is_finite())
}

unsafe fn get_i64(api: &Api, handle: Handle, name: &str) -> Option<i64> {
    get_raw(api, handle, name, FORMAT_INT64)
}

unsafe fn get_flag(api: &Api, handle: Handle, name: &str) -> bool {
    get_raw::<c_int>(api, handle, name, FORMAT_FLAG).is_some_and(|v| v != 0)
}

unsafe fn get_string(api: &Api, handle: Handle, name: &str) -> Option<String> {
    let value: *mut c_char = get_raw::<usize>(api, handle, name, FORMAT_STRING)? as *mut c_char;
    if value.is_null() {
        return None;
    }
    let text = CStr::from_ptr(value).to_string_lossy().trim().to_string();
    (api.free)(value as *mut c_void);
    Some(text).filter(|t| !t.is_empty())
}

/// How long reading a file's streams may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads the properties of a file mpv has loaded.
#[derive(Clone, Copy)]
struct Props {
    api: &'static Api,
    handle: Handle,
}

/// A file opened by mpv's demuxer, nothing decoded: its streams, for files Media Foundation can't
/// open.
struct Probe(Props);

impl std::ops::Deref for Probe {
    type Target = Props;

    fn deref(&self) -> &Props {
        &self.0
    }
}

impl Probe {
    fn open(path: &Path) -> Option<Self> {
        let api = api()?;
        unsafe {
            let handle = create_handle(
                api,
                &[
                    ("vo", "null"),
                    ("ao", "null"),
                    ("pause", "yes"),
                    ("idle", "yes"),
                ],
            )?;
            let probe = Self(Props { api, handle });
            if !command(api, handle, &["loadfile", &path.to_string_lossy()]) {
                return None;
            }
            let deadline = Instant::now() + PROBE_TIMEOUT;
            loop {
                let left = deadline.checked_duration_since(Instant::now())?;
                match (*(api.wait_event)(handle, left.as_secs_f64())).event_id {
                    EVENT_NONE | EVENT_END_FILE | EVENT_SHUTDOWN => return None,
                    EVENT_FILE_LOADED => return Some(probe),
                    _ => {}
                }
            }
        }
    }
}

impl Props {
    /// Display dimensions before scaling, in the orientation of the output frame.
    fn source_image_size(&self) -> Option<(u32, u32)> {
        let w = self.u32("video-params/dw")?;
        let h = self.u32("video-params/dh")?;
        let before = self.u32("video-params/rotate").unwrap_or(0);
        let after = self.u32("video-out-params/rotate").unwrap_or(0);
        match before.abs_diff(after) % 180 {
            0 => Some((w, h)),
            90 => Some((h, w)),
            _ => None,
        }
    }

    fn i64(&self, name: &str) -> Option<i64> {
        unsafe { get_i64(self.api, self.handle, name) }
    }

    fn f64(&self, name: &str) -> Option<f64> {
        unsafe { get_f64(self.api, self.handle, name) }
    }

    fn u32(&self, name: &str) -> Option<u32> {
        self.i64(name)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
    }

    fn string(&self, name: &str) -> Option<String> {
        unsafe { get_string(self.api, self.handle, name) }
    }

    fn track_bitrate_kbps(&self, prefix: &str) -> Option<u32> {
        if let Some(kbps) = self
            .i64(&format!("{prefix}demux-bitrate"))
            .and_then(|v| u64::try_from(v).ok())
            .and_then(mediares_core::video_frame::bps_to_kbps)
        {
            return Some(kbps);
        }
        if let Some(kbps) = self
            .string(&format!("{prefix}metadata/by-key/BPS"))
            .as_deref()
            .and_then(mediares_core::video_tags::parse_bps_str)
        {
            return Some(kbps);
        }
        let count = self
            .i64(&format!("{prefix}metadata/list/count"))
            .unwrap_or(0)
            .clamp(0, 64);
        let mut lang_bps = None;
        let mut exact_bytes = None;
        let mut lang_bytes = None;
        let mut exact_duration = None;
        let mut lang_duration = None;
        for i in 0..count {
            let Some(key) = self.string(&format!("{prefix}metadata/list/{i}/key")) else {
                continue;
            };
            let Some(value) = self.string(&format!("{prefix}metadata/list/{i}/value")) else {
                continue;
            };
            let upper = key.to_ascii_uppercase();
            if upper == "BPS" {
                if let Some(kbps) = mediares_core::video_tags::parse_bps_str(&value) {
                    return Some(kbps);
                }
            } else if upper.starts_with("BPS-") {
                lang_bps = lang_bps.or_else(|| mediares_core::video_tags::parse_bps_str(&value));
            } else if upper == "NUMBER_OF_BYTES" {
                exact_bytes =
                    exact_bytes.or_else(|| value.trim().parse::<u64>().ok().filter(|&b| b > 0));
            } else if upper.starts_with("NUMBER_OF_BYTES-") {
                lang_bytes =
                    lang_bytes.or_else(|| value.trim().parse::<u64>().ok().filter(|&b| b > 0));
            } else if upper == "DURATION" {
                exact_duration = exact_duration
                    .or_else(|| mediares_core::video_tags::parse_mkv_duration(&value));
            } else if upper.starts_with("DURATION-") {
                lang_duration =
                    lang_duration.or_else(|| mediares_core::video_tags::parse_mkv_duration(&value));
            }
        }
        lang_bps.or_else(|| {
            exact_bytes
                .or(lang_bytes)
                .zip(exact_duration.or(lang_duration))
                .and_then(|(b, d)| mediares_core::video_frame::bytes_duration_to_kbps(b, d))
        })
    }

    /// `track-list/N/` of the first track of `kind` ("video" / "audio"); cover art isn't video.
    fn track(&self, kind: &str) -> Option<String> {
        self.tracks(kind)?.next()
    }

    fn tracks<'a>(&'a self, kind: &'a str) -> Option<impl Iterator<Item = String> + 'a> {
        let count = unsafe { get_i64(self.api, self.handle, "track-list/count") }?;
        Some(
            (0..count)
                .map(|i| format!("track-list/{i}/"))
                .filter(move |t| {
                    self.string(&format!("{t}type")).as_deref() == Some(kind)
                        && !unsafe { get_flag(self.api, self.handle, &format!("{t}albumart")) }
                }),
        )
    }

    fn duration(&self) -> f64 {
        self.f64("duration").unwrap_or(0.0).max(0.0)
    }

    /// Whole file (size / duration), kbit/s.
    fn bitrate_kbps(&self) -> Option<u32> {
        let duration = self.duration();
        let size = unsafe { get_i64(self.api, self.handle, "file-size") }?;
        (duration >= 1.0 && size > 0)
            .then(|| (size as f64 * 8.0 / 1000.0 / duration).round() as u32)
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        unsafe { (self.0.api.terminate_destroy)(self.0.handle) };
    }
}

/// FFmpeg codec names as Media Foundation's are shown ("h264" → "H.264").
fn codec_name(codec: &str) -> String {
    let name = match codec {
        "h264" => "H.264",
        "hevc" => "HEVC",
        "av1" => "AV1",
        "vp8" => "VP8",
        "vp9" => "VP9",
        "mpeg1video" => "MPEG-1",
        "mpeg2video" => "MPEG-2",
        "mpeg4" => "MPEG-4",
        "msmpeg4v3" => "DivX 3",
        "rv10" | "rv20" | "rv30" | "rv40" => "RealVideo",
        "theora" => "Theora",
        "dvvideo" => "DV",
        "mjpeg" => "MJPEG",
        "prores" => "ProRes",
        "aac" => "AAC",
        "mp1" => "MP1",
        "mp2" => "MP2",
        "mp3" => "MP3",
        "ac3" => "AC-3",
        "eac3" => "E-AC-3",
        "dts" | "dca" => "DTS",
        "truehd" => "TrueHD",
        "mlp" => "MLP",
        "flac" => "FLAC",
        "alac" => "ALAC",
        "opus" => "Opus",
        "vorbis" => "Vorbis",
        "ape" => "APE",
        "wavpack" => "WavPack",
        "tta" => "TTA",
        "tak" => "TAK",
        "mpc7" | "mpc8" => "Musepack",
        "cook" | "ralf" | "sipr" | "atrac3" => "RealAudio",
        "speex" => "Speex",
        "shorten" => "Shorten",
        "amr_nb" | "amrnb" => "AMR",
        "amr_wb" | "amrwb" => "AMR-WB",
        c if c.starts_with("dsd_") => "DSD",
        c if c.starts_with("pcm_") => "PCM",
        c => return c.to_ascii_uppercase(),
    };
    name.to_string()
}

fn is_lossless(codec: &str) -> bool {
    matches!(
        codec,
        "flac" | "alac" | "ape" | "wavpack" | "tta" | "tak" | "truehd" | "mlp" | "shorten" | "ralf"
    ) || codec.starts_with("pcm_")
        || codec.starts_with("dsd_")
}

/// Stream properties of a video Media Foundation can't open.
pub fn video_meta(path: &Path) -> Option<VideoMeta> {
    let probe = Probe::open(path)?;
    stream_meta(&probe)
}

/// Stream properties of the loaded file.
fn stream_meta(probe: &Props) -> Option<VideoMeta> {
    // RealMedia and the like are often audio only: still worth the duration and codec.
    let mut video_tracks = probe.tracks("video");
    let video = video_tracks.as_mut().and_then(Iterator::next);
    let video_streams = video_tracks.map_or(0, |tracks| {
        tracks.count() as u32 + u32::from(video.is_some())
    });
    let audio_list: Option<Vec<String>> = probe.tracks("audio").map(Iterator::collect);
    let audio = audio_list.as_deref().and_then(|t| t.first()).cloned();
    let audio_streams = audio_list.as_ref().map(|t| t.len() as u32);
    let mut sub_tracks = probe.tracks("sub");
    let sub = sub_tracks.as_mut().and_then(Iterator::next);
    let subtitle_streams =
        sub_tracks.map(|tracks| tracks.count() as u32 + u32::from(sub.is_some()));
    if video.is_none() && audio.is_none() {
        return None;
    }
    let mut audio_bitrate_kbps = None;
    let mut audio_bitrates_sum_kbps = 0u64;
    let mut all_audio_bitrates_known = true;
    if let Some(tracks) = audio_list.as_deref() {
        for (idx, track) in tracks.iter().enumerate() {
            let kbps = probe.track_bitrate_kbps(track);
            if idx == 0 {
                audio_bitrate_kbps = kbps;
            }
            match kbps {
                Some(b) => audio_bitrates_sum_kbps += u64::from(b),
                None => all_audio_bitrates_known = false,
            }
        }
    }
    let bitrate_kbps = probe.bitrate_kbps();
    let video_bitrate_kbps = video
        .as_ref()
        .and_then(|v| probe.track_bitrate_kbps(v))
        .or_else(|| {
            (video_streams == 1 && all_audio_bitrates_known)
                .then_some(bitrate_kbps)
                .flatten()
                .filter(|&total| u64::from(total) > audio_bitrates_sum_kbps)
                .map(|total| (u64::from(total) - audio_bitrates_sum_kbps) as u32)
        });
    let video_prop = |name: &str| video.as_ref().map(|v| format!("{v}{name}"));
    let audio_prop = |name: &str| {
        audio
            .as_ref()
            .and_then(|a| probe.u32(&format!("{a}{name}")))
    };
    Some(VideoMeta {
        width: video_prop("demux-w")
            .and_then(|p| probe.u32(&p))
            .unwrap_or(0),
        height: video_prop("demux-h")
            .and_then(|p| probe.u32(&p))
            .unwrap_or(0),
        duration_sec: probe.duration(),
        frame_rate: video_prop("demux-fps")
            .and_then(|p| probe.f64(&p))
            .unwrap_or(0.0)
            .max(0.0),
        codec: video_prop("codec")
            .and_then(|p| probe.string(&p))
            .map(|c| codec_name(&c)),
        bitrate_kbps,
        video_bitrate_kbps,
        audio_bitrate_kbps,
        audio_codec: audio
            .as_ref()
            .and_then(|a| probe.string(&format!("{a}codec")))
            .map(|c| codec_name(&c)),
        audio_channels: audio_prop("demux-channel-count"),
        audio_sample_rate: audio_prop("demux-samplerate"),
        rotation: video_prop("demux-rotation").and_then(|p| probe.u32(&p)),
        // Known once a frame is decoded (a playing file); a probe doesn't decode.
        dynamic_range: probe
            .string("video-params/gamma")
            .map(|gamma| match gamma.as_str() {
                "pq" => "HDR10",
                "hlg" => "HLG",
                _ => "SDR",
            }),
        audio_streams,
        audio_lang: audio
            .as_ref()
            .and_then(|a| probe.string(&format!("{a}lang")))
            .filter(|l| !l.eq_ignore_ascii_case("und")),
        subtitle_streams,
        subtitle_lang: sub
            .as_ref()
            .and_then(|s| probe.string(&format!("{s}lang")))
            .filter(|l| !l.eq_ignore_ascii_case("und")),
    })
}

/// Stream properties of audio neither symphonia nor Media Foundation can open.
pub fn audio_meta(path: &Path) -> Option<AudioStreamMeta> {
    let probe = Probe::open(path)?;
    let audio = probe.track("audio")?;
    let codec = probe.string(&format!("{audio}codec"));
    Some(AudioStreamMeta {
        lossless: codec.as_deref().map(is_lossless),
        codec: codec.as_deref().map(codec_name),
        duration_sec: probe.duration(),
        bitrate_kbps: probe.bitrate_kbps(),
        sample_rate: probe.u32(&format!("{audio}demux-samplerate")),
        channels: probe.u32(&format!("{audio}demux-channel-count")),
        bit_depth: None,
    })
}

/// Observed properties, told apart by their reply id.
const OBSERVED: &[(u64, &str, c_int)] = &[
    (1, "time-pos", FORMAT_NONE),
    (2, "pause", FORMAT_NONE),
    (3, "duration", FORMAT_NONE),
    (4, "volume", FORMAT_NONE),
    (5, "mute", FORMAT_NONE),
    (6, "eof-reached", FORMAT_FLAG),
    (7, "hwdec-current", FORMAT_STRING),
    (8, "track-list", FORMAT_NONE),
    (9, "sid", FORMAT_NONE),
];

/// A frame step that shows nothing (the end of the file) stops holding back the next one.
const STEP_TIMEOUT: Duration = Duration::from_millis(500);

/// Position updates are posted at most this often (mpv reports every frame).
const TIME_UPDATE_INTERVAL: Duration = Duration::from_millis(100);

/// What the viewer thread and the event thread share.
struct Shared {
    events: Events,
    stop: AtomicBool,
    /// A seek was sent and mpv hasn't finished it yet.
    seeking: AtomicBool,
    /// Error code (`MF_MEDIA_ENGINE_ERR`) of the last failed file, 0 if none.
    error: AtomicU16,
    /// A frame step was sent and its frame isn't on screen yet.
    stepping: AtomicBool,
    hwdec: Mutex<Option<String>>,
}

/// `Handle` is thread-safe by libmpv's contract.
struct SendHandle(Handle);
unsafe impl Send for SendHandle {}

/// Field order doesn't matter: `Drop` stops the event thread before destroying the handle.
pub struct MpvPlayer {
    api: &'static Api,
    handle: Handle,
    shared: Arc<Shared>,
    events: Option<JoinHandle<()>>,
    /// Surface size, the OSD's coordinate space.
    size: std::cell::Cell<(i32, i32)>,
    /// OSD text on screen, as sent to mpv.
    osd: std::cell::RefCell<Option<String>>,
    /// Unformatted OSD inputs (`(text, font_handle, color)`) last applied, to skip `GetObjectW` /
    /// ASS formatting when nothing changed.
    osd_key: std::cell::RefCell<Option<(String, isize, u32)>>,
    /// The OSD font and its cell height, measured once per font (not on every render tick).
    osd_font: std::cell::RefCell<Option<(LOGFONTW, i32)>>,
    /// When the pending frame step was sent.
    step_sent: std::cell::Cell<Option<Instant>>,
}

/// Both kinds of players.
const PLAYER_OPTIONS: &[(&str, &str)] = &[
    ("idle", "yes"),
    // Stay on the last frame at the end, like the media engine.
    ("keep-open", "yes"),
    ("volume-max", "100"),
];

impl MpvPlayer {
    /// A video player rendering into `surface` and notifying `events_to`.
    pub unsafe fn new(surface: HWND, events_to: HWND, mpv_config: &str) -> Option<Self> {
        let api = api()?;
        let wid = (surface.0 as isize).to_string();
        let cache = crate::config::local_path("mpv_shader_cache");
        let _ = std::fs::create_dir_all(&cache);
        let cache = cache.to_string_lossy();
        let handle = create_video_handle(api, &wid, &cache, mpv_config)?;
        Self::start(api, handle, events_to)
    }

    /// A sound-only player (no window, even for a file's cover art) notifying `events_to`.
    pub unsafe fn new_audio(events_to: HWND) -> Option<Self> {
        let api = api()?;
        let audio = [("vid", "no"), ("audio-display", "no")];
        let handle = create_handle(api, &[PLAYER_OPTIONS, &audio].concat())?;
        Self::start(api, handle, events_to)
    }

    unsafe fn start(api: &'static Api, handle: Handle, events_to: HWND) -> Option<Self> {
        for &(id, name, format) in OBSERVED {
            (api.observe_property)(handle, id, cstr(name).as_ptr(), format);
        }
        let shared = Arc::new(Shared {
            events: Events::new(events_to),
            stop: AtomicBool::new(false),
            seeking: AtomicBool::new(false),
            error: AtomicU16::new(0),
            stepping: AtomicBool::new(false),
            hwdec: Mutex::new(None),
        });
        let events = {
            let shared = shared.clone();
            let h = SendHandle(handle);
            std::thread::Builder::new()
                .name("mpv events".into())
                .spawn(move || {
                    let h = h;
                    event_loop(api, h.0, &shared)
                })
        };
        let Ok(events) = events else {
            (api.terminate_destroy)(handle);
            return None;
        };
        Some(Self {
            api,
            handle,
            shared,
            events: Some(events),
            size: std::cell::Cell::new((1, 1)),
            osd: std::cell::RefCell::new(None),
            osd_key: std::cell::RefCell::new(None),
            osd_font: std::cell::RefCell::new(None),
            step_sent: std::cell::Cell::new(None),
        })
    }

    fn command(&self, args: &[&str]) -> bool {
        unsafe { command(self.api, self.handle, args) }
    }

    fn get_string(&self, name: &str) -> Option<String> {
        unsafe { get_string(self.api, self.handle, name) }
    }

    fn set(&self, name: &str, value: &str) -> bool {
        unsafe {
            (self.api.set_property_string)(self.handle, cstr(name).as_ptr(), cstr(value).as_ptr())
                >= 0
        }
    }

    fn get_f64(&self, name: &str) -> Option<f64> {
        unsafe { get_f64(self.api, self.handle, name) }
    }

    fn get_i64(&self, name: &str) -> Option<i64> {
        unsafe { get_i64(self.api, self.handle, name) }
    }

    fn get_flag(&self, name: &str) -> bool {
        unsafe { get_flag(self.api, self.handle, name) }
    }

    /// Opens `path` and starts playback (asynchronous; errors arrive as an ERROR event).
    pub fn open(&self, path: &Path) -> bool {
        self.shared.events.begin_file();
        self.shared.error.store(0, Ordering::SeqCst);
        self.shared.seeking.store(false, Ordering::SeqCst);
        self.set("pause", "no");
        self.command(&["loadfile", &path.to_string_lossy()])
    }

    pub fn take_events(&self, token: usize) -> Vec<MediaEvent> {
        self.shared.events.take(token)
    }
    pub fn is_ended(&self) -> bool {
        self.get_flag("eof-reached")
    }

    pub fn set_deinterlace(&self, mode: crate::config::Deinterlace) {
        self.set("deinterlace", mode.as_mpv());
    }

    pub fn decoding_mode(&self) -> Option<String> {
        self.shared.hwdec.lock().unwrap().as_deref().map(|mode| {
            if mode == "no" {
                crate::i18n::tr("Software decoding").to_owned()
            } else {
                format!("{} ({mode})", crate::i18n::tr("Hardware decoding"))
            }
        })
    }

    pub fn live_video_bitrate_kbps(&self) -> Option<u32> {
        self.get_i64("video-bitrate")
            .and_then(|v| u64::try_from(v).ok())
            .and_then(mediares_core::video_frame::bps_to_kbps)
    }

    pub fn live_audio_bitrate_kbps(&self) -> Option<u32> {
        self.get_i64("audio-bitrate")
            .and_then(|v| u64::try_from(v).ok())
            .and_then(mediares_core::video_frame::bps_to_kbps)
    }

    /// mpv presents frames itself; this only keeps the OSD text up to date.
    pub fn render(&self, osd: Option<Osd<'_>>) {
        let next_key = osd.as_ref().map(|o| (o.text, o.font.0 as isize, o.color));
        if self
            .osd_key
            .borrow()
            .as_ref()
            .map(|(t, f, c)| (t.as_str(), *f, *c))
            == next_key
        {
            return;
        }
        let text = osd.as_ref().map(|o| self.ass_text(o));
        let mut shown = self.osd.borrow_mut();
        if *shown != text {
            let (w, h) = self.size.get();
            match &text {
                Some(t) => {
                    let (w, h) = (w.to_string(), h.to_string());
                    self.command(&["osd-overlay", "1", "ass-events", t, &w, &h]);
                }
                None => {
                    self.command(&["osd-overlay", "1", "none", ""]);
                }
            }
            *shown = text;
        }
        *self.osd_key.borrow_mut() = next_key.map(|(t, f, c)| (t.to_owned(), f, c));
    }

    /// The OSD line as an ASS event, looking like the GDI one: top left, 1 px black shadow.
    fn ass_text(&self, osd: &Osd<'_>) -> String {
        use windows::Win32::Graphics::Gdi::{
            GetDC, GetObjectW, GetTextMetricsW, ReleaseDC, SelectObject, FW_BOLD, TEXTMETRICW,
        };
        let mut lf = LOGFONTW::default();
        unsafe {
            GetObjectW(
                osd.font.into(),
                std::mem::size_of::<LOGFONTW>() as i32,
                Some(&mut lf as *mut _ as *mut c_void),
            );
        }
        let mut cached = self.osd_font.borrow_mut();
        let size = match *cached {
            Some((font, size)) if font == lf => size,
            _ => {
                let mut tm = TEXTMETRICW::default();
                unsafe {
                    let dc = GetDC(None);
                    let old = SelectObject(dc, osd.font.into());
                    let _ = GetTextMetricsW(dc, &mut tm);
                    SelectObject(dc, old);
                    ReleaseDC(None, dc);
                }
                // libass `\fs` is the line height (win ascent + descent), not the em size GDI
                // fonts are created with: that is the GDI cell height.
                let size = if tm.tmHeight > 0 {
                    tm.tmHeight
                } else {
                    lf.lfHeight.abs()
                }
                .max(1);
                *cached = Some((lf, size));
                size
            }
        };
        let face_len = lf
            .lfFaceName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(lf.lfFaceName.len());
        let face = String::from_utf16_lossy(&lf.lfFaceName[..face_len]);
        let bold = (lf.lfWeight >= FW_BOLD.0 as i32) as u8;
        let mut escaped = String::with_capacity(osd.text.len());
        for c in osd.text.chars() {
            match c {
                '\n' => escaped.push_str("\\N"),
                '\r' => {}
                '{' => escaped.push_str("\\{"),
                '}' => escaped.push_str("\\}"),
                // Keeps "\N", "\h"... in the text literal.
                '\\' => escaped.push_str("\\\u{2060}"),
                c => escaped.push(c),
            }
        }
        format!(
            "{{\\an7\\pos(10,10)\\fn{}\\fs{}\\b{}\\c&H{:06X}&\\bord0\\shad1\\4c&H000000&\\4a&H00&}}{}",
            face,
            size,
            bold,
            osd.color & 0xFF_FFFF,
            escaped
        )
    }

    /// mpv follows the surface's size on its own; the size is kept for the OSD.
    pub fn resize(&self, width: i32, height: i32) {
        if self.size.replace((width.max(1), height.max(1))) != (width, height) {
            // Re-send the OSD in the new coordinate space.
            self.osd.borrow_mut().take();
            self.osd_key.borrow_mut().take();
        }
    }

    /// Stream properties of the file, once it is loaded (`LOADEDMETADATA`): what Media
    /// Foundation would report, read from the player instead of opening the file once more.
    pub fn stream_meta(&self) -> Option<VideoMeta> {
        stream_meta(&Props {
            api: self.api,
            handle: self.handle,
        })
    }

    /// Chapters of the loaded file (start in seconds, title), whatever the container.
    pub fn chapters(&self) -> Vec<(f64, String)> {
        let count = self.get_i64("chapter-list/count").unwrap_or(0).max(0);
        (0..count)
            .filter_map(|i| {
                let time = self.get_f64(&format!("chapter-list/{i}/time"))?;
                let title = self
                    .get_string(&format!("chapter-list/{i}/title"))
                    .unwrap_or_default();
                Some((time, title))
            })
            .collect()
    }

    fn tracks_of_type<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = (String, i64)> + 'a {
        let count = self.get_i64("track-list/count").unwrap_or(0).max(0);
        (0..count).filter_map(move |i| {
            let prefix = format!("track-list/{i}/");
            if self.get_string(&format!("{prefix}type")).as_deref() != Some(kind) {
                return None;
            }
            let id = self.get_i64(&format!("{prefix}id"))?;
            Some((prefix, id))
        })
    }

    /// Audio tracks of the loaded file, in stream order.
    pub fn audio_tracks(&self) -> Vec<AudioTrack> {
        let current_aid = self.get_i64("aid");
        let props = Props {
            api: self.api,
            handle: self.handle,
        };
        let mut tracks = Vec::new();
        for (prefix, id) in self.tracks_of_type("audio") {
            let title = self.get_string(&format!("{prefix}title"));
            let language = self
                .get_string(&format!("{prefix}lang"))
                .filter(|l| !l.eq_ignore_ascii_case("und"));
            let codec = self
                .get_string(&format!("{prefix}codec"))
                .map(|c| codec_name(&c));
            let channels = self
                .get_i64(&format!("{prefix}demux-channel-count"))
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0);
            let bitrate_kbps = props.track_bitrate_kbps(&prefix);
            let selected = match current_aid {
                Some(aid) => aid == id,
                None => self.get_flag(&format!("{prefix}selected")),
            };
            tracks.push(AudioTrack {
                number: tracks.len() + 1,
                id,
                title,
                language,
                codec,
                channels,
                bitrate_kbps,
                selected,
            });
        }
        tracks
    }

    pub fn subtitle_tracks(&self) -> Vec<SubtitleTrack> {
        let current_sid = self.get_i64("sid");
        self.tracks_of_type("sub")
            .enumerate()
            .map(|(index, (prefix, id))| {
                let title = self.get_string(&format!("{prefix}title"));
                let language = self.get_string(&format!("{prefix}lang"));
                SubtitleTrack::new(
                    index,
                    id,
                    title.as_deref(),
                    language.as_deref(),
                    current_sid == Some(id),
                )
            })
            .collect()
    }

    pub fn select_subtitle_track(&self, id: Option<i64>) {
        let value = id.map(|id| id.to_string());
        self.set("sid", value.as_deref().unwrap_or("no"));
    }

    pub fn video_rotation(&self) -> i32 {
        let raw = self.get_i64("video-params/rotate").unwrap_or(0);
        raw.rem_euclid(360) as i32
    }

    pub fn set_video_rotate(&self, angle: Option<i32>) {
        let value = angle.map(|a| a.rem_euclid(360).to_string());
        self.set("video-rotate", value.as_deref().unwrap_or("auto"));
    }

    /// Selects the audio track with `id`; returns it and the total track count.
    pub fn select_audio_track(&self, id: i64) -> Option<(AudioTrack, usize)> {
        let tracks = self.audio_tracks();
        let pos = tracks.iter().position(|t| t.id == id)?;
        self.select_audio_track_at(&tracks, pos)
    }

    fn select_audio_track_at(
        &self,
        tracks: &[AudioTrack],
        pos: usize,
    ) -> Option<(AudioTrack, usize)> {
        let mut chosen = tracks[pos].clone();
        if !self.set("aid", &chosen.id.to_string()) || self.get_i64("aid") != Some(chosen.id) {
            return None;
        }
        chosen.selected = true;
        Some((chosen, tracks.len()))
    }

    /// Switches to the next audio track: returns the chosen track and the total count.
    /// `None` when there are fewer than two tracks.
    pub fn cycle_audio_track(&self) -> Option<(AudioTrack, usize)> {
        let tracks = self.audio_tracks();
        if tracks.len() < 2 {
            return None;
        }
        // Not `cycle audio`: after the last track it switches the sound off ("no") before
        // coming back to the first.
        let next = tracks
            .iter()
            .position(|t| t.selected)
            .map_or(0, |current| (current + 1) % tracks.len());
        self.select_audio_track_at(&tracks, next)
    }

    /// Display size (aspect ratio and rotation applied) once the video is decoded.
    pub fn native_size(&self) -> Option<(u32, u32)> {
        let w = self.get_i64("dwidth")?;
        let h = self.get_i64("dheight")?;
        (w > 0 && h > 0).then_some((w as u32, h as u32))
    }

    /// The current frame at its native size, as top-down BGRA rows.
    pub fn capture_frame(&self) -> Option<(u32, u32, Vec<u8>)> {
        unsafe { screenshot(self.api, self.handle) }
    }

    /// Fills in what `tags` lacks from the loaded file (after `LOADEDMETADATA`): mpv reads the
    /// tags and stream parameters of formats the tag reader doesn't know (APE, WavPack, DSD...).
    pub fn fill_tags(&self, tags: &mut AudioTags) {
        let meta = |key: &str| self.get_string(&format!("metadata/by-key/{key}"));
        let first = |keys: &[&str]| keys.iter().find_map(|k| meta(k));
        // "3/12" → 3; "2006-05-01" → 2006.
        let leading_number = |v: String| -> Option<u32> {
            let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok().filter(|&n| n > 0)
        };
        let fill = |field: &mut Option<String>, keys: &[&str]| {
            if field.is_none() {
                *field = first(keys);
            }
        };
        fill(&mut tags.title, &["title"]);
        // RealMedia calls the artist "author".
        fill(&mut tags.artist, &["artist", "author"]);
        fill(&mut tags.album, &["album"]);
        fill(&mut tags.album_artist, &["album_artist", "album artist"]);
        fill(&mut tags.genre, &["genre"]);
        tags.year = tags
            .year
            .or_else(|| first(&["date", "year"]).and_then(leading_number));
        tags.track = tags
            .track
            .or_else(|| first(&["track"]).and_then(leading_number));
        let positive = |name: &str| self.get_i64(name).filter(|&v| v > 0);
        tags.sample_rate = tags
            .sample_rate
            .or_else(|| positive("audio-params/samplerate").and_then(|v| u32::try_from(v).ok()));
        tags.channels = tags
            .channels
            .or_else(|| positive("audio-params/channel-count").and_then(|v| u8::try_from(v).ok()));
        let duration = self.duration();
        if tags.duration_sec <= 0.0 {
            tags.duration_sec = duration;
        }
        if tags.bitrate_kbps.is_none() && duration > 0.0 {
            tags.bitrate_kbps = positive("file-size")
                .map(|bytes| (bytes as f64 * 8.0 / duration / 1000.0).round() as u32);
        }
    }

    /// Track ReplayGain on or off (mpv reads the tags itself).
    pub fn set_replay_gain(&self, on: bool) {
        self.set("replaygain", if on { "track" } else { "no" });
    }

    pub fn set_rate(&self, rate: f64) {
        self.set("speed", &rate.to_string());
    }

    pub fn is_paused(&self) -> bool {
        self.get_flag("pause") || self.get_flag("eof-reached")
    }

    pub fn is_seeking(&self) -> bool {
        self.shared.seeking.load(Ordering::SeqCst) || self.get_flag("seeking")
    }

    /// One frame forward / back, ending paused. mpv adds up steps sent before the last one is
    /// shown, and key auto-repeat outruns a slow decoder: those are dropped, so the picture
    /// stops as soon as the key is released (at the end of the file no frame comes, hence the
    /// time limit).
    pub fn frame_step(&self, forward: bool) {
        let now = Instant::now();
        if self.shared.stepping.load(Ordering::SeqCst)
            && self.step_sent.get().is_some_and(|t| now - t < STEP_TIMEOUT)
        {
            return;
        }
        self.shared.stepping.store(true, Ordering::SeqCst);
        self.step_sent.set(Some(now));
        self.command(&[if forward {
            "frame-step"
        } else {
            "frame-back-step"
        }]);
    }

    /// Error code (`MF_MEDIA_ENGINE_ERR`), if the file failed.
    pub fn error_code(&self) -> Option<u16> {
        Some(self.shared.error.load(Ordering::SeqCst)).filter(|&c| c != 0)
    }
}

unsafe fn read_screenshot(node: &Node) -> Option<(u32, u32, Vec<u8>)> {
    if node.format != FORMAT_NODE_MAP {
        return None;
    }
    let list = node.u.list.as_ref()?;
    if list.num <= 0 || list.keys.is_null() || list.values.is_null() {
        return None;
    }
    let (mut w, mut h, mut stride, mut data, mut format) = (0i64, 0i64, 0i64, None, None);
    for i in 0..list.num.max(0) as usize {
        let key = *list.keys.add(i);
        if key.is_null() {
            return None;
        }
        let key = CStr::from_ptr(key).to_bytes();
        let value = &*list.values.add(i);
        match (key, value.format) {
            (b"w", FORMAT_INT64) => w = value.u.int64,
            (b"h", FORMAT_INT64) => h = value.u.int64,
            (b"stride", FORMAT_INT64) => stride = value.u.int64,
            (b"format", FORMAT_STRING) if !value.u.string.is_null() => {
                format = Some(CStr::from_ptr(value.u.string).to_bytes())
            }
            (b"data", FORMAT_BYTE_ARRAY) => data = value.u.ba.as_ref(),
            _ => {}
        }
    }
    // "bgr0" / "bgra": already the BGRA byte order.
    let format = format?;
    if !(format == b"bgr0" || format == b"bgra") {
        return None;
    }
    let data = data?;
    let (width, height) = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
    if !mediares_core::image_decode::valid_dimensions(width, height) {
        return None;
    }
    let (w, h, stride) = (
        width as usize,
        height as usize,
        usize::try_from(stride).ok()?,
    );
    let row = w.checked_mul(4)?;
    let needed = stride.checked_mul(h - 1)?.checked_add(row)?;
    if stride < row || data.data.is_null() || data.size < needed || needed > isize::MAX as usize {
        return None;
    }
    let bytes = std::slice::from_raw_parts(data.data as *const u8, needed);
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(row.checked_mul(h)?).ok()?;
    for y in 0..h {
        pixels.extend_from_slice(&bytes[y * stride..y * stride + w * 4]);
    }
    pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .for_each(|px| px[3] = 255);
    Some((w as u32, h as u32, pixels))
}

/// Reads mpv's events until the player is dropped, posting them to the viewer as media engine
/// events.
fn event_loop(api: &'static Api, handle: Handle, shared: &Shared) {
    let mut last_time_update: Option<Instant> = None;
    while !shared.stop.load(Ordering::SeqCst) {
        let event = unsafe { &*(api.wait_event)(handle, -1.0) };
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        // A player is opened for one file only; callbacks cannot belong to a previous source.
        let token = shared.events.token();
        let post = |event: MF_MEDIA_ENGINE_EVENT| shared.events.post(token, event.0, 0);
        match event.event_id {
            EVENT_NONE => {}
            EVENT_SHUTDOWN => break,
            EVENT_FILE_LOADED => {
                shared.error.store(0, Ordering::SeqCst);
                post(MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA);
            }
            EVENT_VIDEO_RECONFIG => post(MF_MEDIA_ENGINE_EVENT_FORMATCHANGE),
            EVENT_PLAYBACK_RESTART => {
                shared.seeking.store(false, Ordering::SeqCst);
                shared.stepping.store(false, Ordering::SeqCst);
                post(MF_MEDIA_ENGINE_EVENT_SEEKED);
            }
            EVENT_END_FILE => {
                shared.seeking.store(false, Ordering::SeqCst);
                shared.stepping.store(false, Ordering::SeqCst);
                if !event.data.is_null() {
                    let end = unsafe { &*(event.data as *const EventEndFile) };
                    if end.reason == END_FILE_ERROR {
                        // Everything mpv can't open reads as "format or codec not supported"; other
                        // failures as decoding errors.
                        let code = match end.error {
                            -13 | -16 | -17 => 4,
                            _ => 3,
                        };
                        shared.error.store(code, Ordering::SeqCst);
                        post(MF_MEDIA_ENGINE_EVENT_ERROR);
                    }
                }
            }
            EVENT_PROPERTY_CHANGE => match event.reply_userdata {
                1 => {
                    shared.stepping.store(false, Ordering::SeqCst);
                    if last_time_update.is_none_or(|t| t.elapsed() >= TIME_UPDATE_INTERVAL) {
                        last_time_update = Some(Instant::now());
                        post(MF_MEDIA_ENGINE_EVENT_TIMEUPDATE);
                    }
                }
                2 => post(MF_MEDIA_ENGINE_EVENT_PAUSE),
                3 => post(MF_MEDIA_ENGINE_EVENT_DURATIONCHANGE),
                4 | 5 => post(MF_MEDIA_ENGINE_EVENT_VOLUMECHANGE),
                6 if !event.data.is_null() => {
                    let p = unsafe { &*(event.data as *const EventProperty) };
                    if p.format == FORMAT_FLAG
                        && !p.data.is_null()
                        && unsafe { *(p.data as *const c_int) } != 0
                    {
                        post(MF_MEDIA_ENGINE_EVENT_ENDED);
                    }
                }
                7 if !event.data.is_null() => {
                    let p = unsafe { &*(event.data as *const EventProperty) };
                    let mode = if p.format == FORMAT_STRING && !p.data.is_null() {
                        let value = unsafe { *p.data.cast::<*const c_char>() };
                        (!value.is_null()).then(|| {
                            unsafe { CStr::from_ptr(value) }
                                .to_string_lossy()
                                .into_owned()
                        })
                    } else {
                        None
                    };
                    *shared.hwdec.lock().unwrap() = mode;
                }
                8 | 9 => shared
                    .events
                    .post(token, crate::media_events::SUBTITLE_TRACKS_CHANGED, 0),
                _ => {}
            },
            _ => {}
        }
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        self.shared.events.close();
        self.shared.stop.store(true, Ordering::SeqCst);
        unsafe { (self.api.wakeup)(self.handle) };
        if let Some(events) = self.events.take() {
            let _ = events.join();
        }
        unsafe { (self.api.terminate_destroy)(self.handle) };
    }
}

/// mpv's volume is perceptual (cubed into the gain), the media engine's linear: the viewer's
/// volume stays the engine's, so the saved level sounds the same with either.
fn mpv_volume(linear: f64) -> f64 {
    linear.clamp(0.0, 1.0).cbrt() * 100.0
}

impl Transport for MpvPlayer {
    fn is_playing(&self) -> bool {
        !self.is_paused()
    }

    fn play(&self) {
        if self.get_flag("eof-reached") {
            self.seek(0.0, false);
        }
        self.set("pause", "no");
    }

    fn pause(&self) {
        self.set("pause", "yes");
    }

    fn position(&self) -> f64 {
        self.get_f64("time-pos").unwrap_or(0.0).max(0.0)
    }

    fn duration(&self) -> f64 {
        self.get_f64("duration").unwrap_or(0.0).max(0.0)
    }

    fn seek(&self, seconds: f64, approximate: bool) {
        let t = crate::transport_bar::clamp_to_duration(seconds, self.duration());
        let flags = if approximate {
            "absolute+keyframes"
        } else {
            "absolute+exact"
        };
        // Set before the command: mpv may report the seek done before the call returns.
        self.shared.seeking.store(true, Ordering::SeqCst);
        if !self.command(&["seek", &format!("{t:.6}"), flags]) {
            self.shared.seeking.store(false, Ordering::SeqCst);
        }
    }

    fn volume(&self) -> f64 {
        (self.get_f64("volume").unwrap_or(100.0) / 100.0)
            .clamp(0.0, 1.0)
            .powi(3)
    }

    fn set_volume(&self, volume: f64) {
        self.set("volume", &format!("{:.3}", mpv_volume(volume)));
    }

    fn is_muted(&self) -> bool {
        self.get_flag("mute")
    }

    fn set_muted(&self, muted: bool) {
        self.set("mute", if muted { "yes" } else { "no" });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires libmpv and MEDIARES_TEST_HEIC_DIR"]
    fn heic_fit_keeps_the_full_size_for_zoom() {
        let dir = std::env::var_os("MEDIARES_TEST_HEIC_DIR").expect("fixture directory");
        let mut checked = 0;
        for entry in std::fs::read_dir(dir).expect("read fixtures") {
            let path = entry.unwrap().path();
            if !mediares_core::probe::has_extension(&path, &["heic"]) {
                continue;
            }
            let fit = (1920, 1200);
            let start = Instant::now();
            let (fitted, full) = picture(&path, Some(fit)).expect("mpv fitted HEIC");
            let fitted_time = start.elapsed();
            let start = Instant::now();
            let (whole, whole_size) = picture(&path, None).expect("mpv whole HEIC");
            let whole_time = start.elapsed();
            assert_eq!(full, whole_size, "{}", path.display());
            assert_eq!((whole.width(), whole.height()), full);
            let expected = mediares_core::image_decode::fitted_size(full, fit);
            assert!(fitted.width().abs_diff(expected.0) <= 1);
            assert!(fitted.height().abs_diff(expected.1) <= 1);
            assert!(fitted.width() <= fit.0 && fitted.height() <= fit.1);
            eprintln!(
                "{}: {:?} in {:.3}s -> {}x{} in {:.3}s",
                path.display(),
                full,
                whole_time.as_secs_f64(),
                fitted.width(),
                fitted.height(),
                fitted_time.as_secs_f64()
            );
            checked += 1;
        }
        assert!(checked > 0, "no HEIC fixtures");
    }

    #[test]
    #[ignore = "requires libmpv and MEDIARES_TEST_VIDEO"]
    fn contact_sheet_session_seeks_distinct_frames_in_one_decoder() {
        let video = std::env::var_os("MEDIARES_TEST_VIDEO").expect("fixture video");
        let path = Path::new(&video);
        let session = FrameSession::open(path, (120, 90)).expect("open mpv frame session");
        let mut hashes = std::collections::HashSet::new();
        for time in [0.2, 0.8, 1.4, 2.0] {
            let (frame, shown) = session.frame_at(time).expect("seek frame");
            assert!(frame.width() <= 120 && frame.height() <= 90);
            assert!(
                (shown - time).abs() < 0.3,
                "requested {time}, shown {shown}"
            );
            hashes.insert(frame.into_raw());
        }
        assert_eq!(hashes.len(), 4);
    }

    #[test]
    fn volume_round_trips() {
        for v in [0.0, 0.125, 0.5, 1.0] {
            let back = (mpv_volume(v) / 100.0).powi(3);
            assert!((back - v).abs() < 1e-9, "{v} -> {back}");
        }
        assert!((mpv_volume(0.125) - 50.0).abs() < 1e-9);
    }

    #[test]
    fn pe_arch_check_matches_current_process() {
        let dir = std::env::temp_dir().join(format!("mediares_pe_arch_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let make_pe = |name: &str, machine: u16| {
            let path = dir.join(name);
            let mut buf = vec![0u8; 128];
            buf[0..2].copy_from_slice(b"MZ");
            buf[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
            buf[0x40..0x44].copy_from_slice(b"PE\0\0");
            buf[0x44..0x46].copy_from_slice(&machine.to_le_bytes());
            std::fs::write(&path, buf).unwrap();
            path
        };
        let x86 = make_pe("x86.dll", 0x014C);
        let x64 = make_pe("x64.dll", 0x8664);
        assert_eq!(matches_process_arch(&x86), cfg!(target_arch = "x86"));
        assert_eq!(matches_process_arch(&x64), cfg!(target_arch = "x86_64"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
