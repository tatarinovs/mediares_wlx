//! Video playback via `IMFMediaEngine` (video + its audio track, A/V sync handled by MF). Also
//! the fallback for audio formats the pure-Rust decoder doesn't cover (WMA, Opus, AC3).
//!
//! The engine runs in frame-server mode: a render thread asks it for the current frame
//! (`OnVideoStreamTick`) once per desktop composition and copies a new one with
//! `TransferVideoFrame` into our own D3D11 swap chain on the surface HWND. (The engine's windowed
//! mode binds to the window's composition target and breaks when the viewer is re-parented for
//! fullscreen.) Paced by a window timer instead, presents drifted against the display's refresh
//! and about one frame in twenty never reached the screen. Engine events arrive on MF worker
//! threads and are forwarded to the viewer as [`WM_MEDIA_EVENT`] (`wparam` = event, `lparam` =
//! param 1).

mod subtitles;

use mediares_core::mf_api;
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mediares_core::keyframes::KeyPicture;
use mediares_core::mf_init::{mf_scope, ComScope, PropVariant};
use windows::core::{implement, Interface, BSTR};
use windows::Win32::Foundation::{E_FAIL, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface1, IDXGISwapChain1, DXGI_MWA_NO_ALT_ENTER,
    DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_GDI_COMPATIBLE, DXGI_SWAP_EFFECT, DXGI_SWAP_EFFECT_DISCARD,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{
    FillRect, GetStockObject, SetBrushOrgEx, SetStretchBltMode, StretchDIBits, BLACK_BRUSH,
    DIB_RGB_COLORS, HALFTONE, HBRUSH, HFONT, SRCCOPY,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFDXGIDeviceManager, IMFMediaEngine,
    IMFMediaEngineClassFactory, IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl,
    MFMediaType_Audio, MFARGB, MF_MEDIA_ENGINE_CALLBACK, MF_MEDIA_ENGINE_DXGI_MANAGER,
    MF_MEDIA_ENGINE_SEEK_MODE_APPROXIMATE, MF_MEDIA_ENGINE_SEEK_MODE_NORMAL,
    MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AVG_BITRATE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SD_LANGUAGE,
    MF_SD_STREAM_NAME,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::i18n::tr;
use crate::transport_bar::{clamp_to_duration, Transport};
use subtitles::{Cues, Subtitles};

use crate::media_events::{Event, Events};

#[implement(IMFMediaEngineNotify)]
struct EngineNotify {
    /// A mailbox belonging to one engine/file, including callbacks delivered during shutdown.
    events: Events,
}

impl IMFMediaEngineNotify_Impl for EngineNotify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, _param2: u32) -> windows::core::Result<()> {
        let token = self.events.token();
        self.events.post(token, event as i32, param1 as isize);
        Ok(())
    }
}

/// D3D11 swap chain on the surface window that frames are transferred into.
struct Output {
    device: ID3D11Device,
    swap_chain: IDXGISwapChain1,
    size: (u32, u32),
    last_pts: Option<i64>,
    /// Redraw even without a new frame (after a resize).
    dirty: bool,
    /// OSD text on the last presented frame.
    last_osd: Option<String>,
    last_subtitle: Option<Arc<str>>,
    subtitle_font: Option<(i32, crate::gdi::Font)>,
    subtitle_inset: i32,
}

/// Info line drawn into the video frame (GDI on the swap chain's back buffer).
#[derive(Clone, Copy)]
pub struct Osd<'a> {
    pub text: &'a str,
    pub font: HFONT,
    pub color: u32,
}

/// [`Osd`] handed over to the render thread.
#[derive(PartialEq)]
struct OwnedOsd {
    text: String,
    font: HFONT,
    color: u32,
}

impl OwnedOsd {
    fn borrowed(&self) -> Osd<'_> {
        Osd {
            text: &self.text,
            font: self.font,
            color: self.color,
        }
    }
}

impl Output {
    unsafe fn new(surface: HWND) -> windows::core::Result<Self> {
        let device = create_device()?;
        let factory: IDXGIFactory2 = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
        let make = |effect: DXGI_SWAP_EFFECT, buffers: u32| {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: 1,
                Height: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: buffers,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: effect,
                // Lets GDI draw the OSD onto the back buffer.
                Flags: DXGI_SWAP_CHAIN_FLAG_GDI_COMPATIBLE.0 as u32,
                ..Default::default()
            };
            factory.CreateSwapChainForHwnd(&device, surface, &desc, None, None)
        };
        // Flip model is preferred; the legacy blt model is a fallback for old drivers.
        let swap_chain = make(DXGI_SWAP_EFFECT_FLIP_DISCARD, 2)
            .or_else(|_| make(DXGI_SWAP_EFFECT_DISCARD, 1))?;
        let _ = factory
            .MakeWindowAssociation(surface, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES);
        Ok(Self {
            device,
            swap_chain,
            size: (1, 1),
            last_pts: None,
            dirty: true,
            last_osd: None,
            last_subtitle: None,
            subtitle_font: None,
            subtitle_inset: 0,
        })
    }
}

unsafe fn draw_text(out: &mut Output, osd: Option<Osd<'_>>, subtitle: Option<&str>) {
    let Ok(surface) = out.swap_chain.GetBuffer::<IDXGISurface1>(0) else {
        return;
    };
    // `false`: keep the frame that was just transferred.
    let Ok(dc) = surface.GetDC(false) else { return };
    if let Some(osd) = osd {
        crate::image_view::draw_osd_text(dc, osd.text, osd.font, osd.color);
    }
    if let Some(subtitle) = subtitle {
        draw_subtitle(out, dc, subtitle);
    }
    let _ = surface.ReleaseDC(None);
}

unsafe fn draw_subtitle(out: &mut Output, dc: windows::Win32::Graphics::Gdi::HDC, text: &str) {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{
        DrawTextW, SelectObject, SetBkMode, SetTextColor, DT_CALCRECT, DT_CENTER, DT_NOPREFIX,
        DT_WORDBREAK, TRANSPARENT,
    };

    let (width, height) = (out.size.0 as i32, out.size.1 as i32);
    let font_height = (height / 23).clamp(16, 64);
    let margin = font_height / 2;
    let bottom = height - out.subtitle_inset - margin;
    if width <= 2 * margin || bottom <= margin {
        return;
    }
    if out
        .subtitle_font
        .as_ref()
        .is_none_or(|(size, _)| *size != font_height)
    {
        out.subtitle_font = Some((
            font_height,
            crate::gdi::create_font("Segoe UI", -font_height, true),
        ));
    }
    let (_, font) = out.subtitle_font.as_ref().unwrap();
    let old = SelectObject(dc, font.0.into());
    let area_width = width - 2 * margin;
    let mut bounds = crate::gdi::rect(area_width, 0);
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let flags = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX;
    let text_height = DrawTextW(dc, &mut wide, &mut bounds, flags | DT_CALCRECT);
    if text_height > 0 {
        let top = (bottom - text_height).max(margin);
        let mut area = RECT {
            left: margin,
            right: width - margin,
            top,
            bottom,
        };
        let outline = (font_height / 20).max(1);
        let diagonal = (outline * 3 + 1) / 4;
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0));
        for (dx, dy) in [
            (-outline, 0),
            (outline, 0),
            (0, -outline),
            (0, outline),
            (-diagonal, -diagonal),
            (-diagonal, diagonal),
            (diagonal, -diagonal),
            (diagonal, diagonal),
        ] {
            let mut shifted = RECT {
                left: area.left + dx,
                top: area.top + dy,
                right: area.right + dx,
                bottom: area.bottom + dy,
            };
            DrawTextW(dc, &mut wide, &mut shifted, flags);
        }
        SetTextColor(dc, COLORREF(0xFFFFFF));
        DrawTextW(dc, &mut wide, &mut area, flags);
    }
    SelectObject(dc, old);
}

/// Draws `picture` letterboxed in its shown shape (as the engine does its frames), with the OSD.
unsafe fn present_picture(out: &mut Output, picture: &KeyPicture, osd: Option<Osd<'_>>) {
    let Ok(surface) = out.swap_chain.GetBuffer::<IDXGISurface1>(0) else {
        return;
    };
    // `true`: everything is drawn anew.
    let Ok(dc) = surface.GetDC(true) else { return };
    let (cw, ch) = (out.size.0 as i32, out.size.1 as i32);
    let all = RECT {
        left: 0,
        top: 0,
        right: cw,
        bottom: ch,
    };
    FillRect(dc, &all, HBRUSH(GetStockObject(BLACK_BRUSH).0));
    let (pw, ph) = (picture.shown.0 as f64, picture.shown.1 as f64);
    let scale = (cw as f64 / pw).min(ch as f64 / ph);
    let (dw, dh) = ((pw * scale).round() as i32, (ph * scale).round() as i32);
    let bmi = crate::gdi::bitmap_info(picture.width, -(picture.height as i32));
    SetStretchBltMode(dc, HALFTONE);
    let _ = SetBrushOrgEx(dc, 0, 0, None);
    StretchDIBits(
        dc,
        (cw - dw) / 2,
        (ch - dh) / 2,
        dw,
        dh,
        0,
        0,
        picture.width as i32,
        picture.height as i32,
        Some(picture.bgra.as_ptr() as *const _),
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    if let Some(osd) = &osd {
        crate::image_view::draw_osd_text(dc, osd.text, osd.font, osd.color);
    }
    let _ = surface.ReleaseDC(None);
    drop(surface);
    let _ = out.swap_chain.Present(0, DXGI_PRESENT(0));
    out.dirty = false;
    out.last_osd = osd.map(|o| o.text.to_string());
    out.last_subtitle = None;
}

unsafe fn create_device() -> windows::core::Result<ID3D11Device> {
    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let try_driver = |driver: D3D_DRIVER_TYPE| {
        let mut device = None;
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .and_then(|_| device.ok_or_else(|| E_FAIL.into()))
    };
    let device =
        try_driver(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| try_driver(D3D_DRIVER_TYPE_WARP))?;
    // The media engine and our render thread use the device from their own threads.
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    Ok(device)
}

/// Frame length when the stream doesn't state its rate (25 fps).
const FALLBACK_FRAME_SEC: f64 = 0.04;

/// Length of one frame at `frame_rate` fps (25 if unknown).
pub fn frame_sec(frame_rate: f64) -> f64 {
    if frame_rate > 0.0 {
        1.0 / frame_rate
    } else {
        FALLBACK_FRAME_SEC
    }
}

/// Once a seek is done, an exact one waits this long at most for its frame (sources without
/// accurate seeking may never deliver it).
const HOLD_TIMEOUT: Duration = Duration::from_millis(300);

/// `OnVideoStreamTick` time while there is no frame (seeking).
const NO_FRAME: i64 = i64::MIN;

/// Frames aren't presented until the seek is done and one at least as late as `earliest`
/// arrives.
#[derive(Clone, Copy)]
struct Hold {
    /// 100 ns units, as `OnVideoStreamTick` reports.
    earliest: i64,
    since: Instant,
}

/// See [`VideoPlayer::show_picture`].
struct Preview {
    picture: KeyPicture,
    /// [`VideoPlayer::end_preview`] was called: the picture only stands in until the engine has a
    /// frame to show.
    ending: bool,
}

/// The output and what decides what goes on it, shared by the viewer and the render thread.
struct Screen {
    out: Output,
    /// After an exact seek: it decodes from the key frame before the target, and the engine
    /// hands out those frames on the way; showing them flashes an older picture first.
    hold: Option<Hold>,
    /// A picture decoded outside the engine, shown instead of its frames (see
    /// [`VideoPlayer::show_picture`]).
    preview: Option<Preview>,
    /// The OSD to draw on the frames.
    osd: Option<OwnedOsd>,
}

/// What the render thread needs. The engine is used from both threads: in frame-server mode it
/// is meant to be (Microsoft's own sample renders on a thread of its own); the D3D device is
/// multithread-protected.
struct Shared {
    engine: IMFMediaEngine,
    screen: Mutex<Screen>,
    cues: Option<Arc<Mutex<Cues>>>,
    stop: AtomicBool,
}

// SAFETY: the engine is free-threaded, and everything else is used under the `screen` lock.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Screen> {
        self.screen.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Composition ticks shorter than this mean the desktop isn't composing (a minimized window,
/// some remote sessions): `DwmFlush` returns at once.
const MIN_COMPOSITION_TICK: Duration = Duration::from_millis(2);
/// The pace without composition.
const FALLBACK_TICK: Duration = Duration::from_millis(10);

/// Presents the engine's frames, once per desktop composition, until told to stop.
fn render_loop(shared: Arc<Shared>) {
    let _com = ComScope::new();
    let mut quick = 0;
    while !shared.stop.load(Ordering::Relaxed) {
        let started = Instant::now();
        let composed = unsafe { DwmFlush() }.is_ok();
        quick = if composed && started.elapsed() >= MIN_COMPOSITION_TICK {
            0
        } else {
            quick + 1
        };
        // One quick return happens when called right before a composition.
        if quick > 2 {
            std::thread::sleep(FALLBACK_TICK);
        }
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let subtitle = shared
            .cues
            .as_ref()
            .and_then(|cues| cues.lock().unwrap_or_else(|e| e.into_inner()).picture());
        let mut screen = shared.lock();
        unsafe { screen.tick(&shared.engine, subtitle) };
    }
}

impl Screen {
    /// Presents the engine's frame when it changes or needs to be redrawn with updated text.
    /// A preview stands in while there is no engine frame to show.
    unsafe fn tick(&mut self, engine: &IMFMediaEngine, subtitle: Option<Arc<str>>) {
        let osd_changed = self.out.last_osd.as_deref() != self.osd.as_ref().map(|o| &*o.text);
        let subtitle_changed = self.out.last_subtitle != subtitle;
        let (previewing, ending) = match &self.preview {
            Some(p) => (!p.ending, p.ending),
            None => (false, false),
        };
        // The engine's frames are pulled under a preview too: that is what carries its seeks
        // through (one may be under way to where an earlier preview settled).
        let frame = self
            .presentable_frame(engine, self.out.dirty && !previewing && !ending)
            .filter(|_| !previewing)
            .or_else(|| {
                // A track switch can change the text while the paused engine has no new frame.
                if subtitle_changed
                    && self.preview.is_none()
                    && self.hold.is_none()
                    && !engine.IsSeeking().as_bool()
                {
                    self.out.last_pts
                } else {
                    None
                }
            });
        let osd = self.osd.as_ref().map(OwnedOsd::borrowed);
        match frame {
            Some(pts) => {
                if (self.out.last_pts != Some(pts)
                    || self.out.dirty
                    || osd_changed
                    || subtitle_changed)
                    && present_frame(engine, &mut self.out, pts, osd, subtitle)
                {
                    self.preview = None;
                }
            }
            None => {
                if let Some(preview) = &self.preview {
                    if self.out.dirty || osd_changed || self.out.last_subtitle.is_some() {
                        present_picture(&mut self.out, &preview.picture, osd);
                    }
                }
            }
        }
    }

    /// The time of the engine's current frame if it may be shown. While seeking there is none:
    /// presenting would flash a blank picture, and callers would take it for the seek's frame;
    /// only a `redraw` (resize) shows the one the engine still holds after an approximate seek.
    /// After an exact seek, nothing before the target's frame (see [`Hold`]).
    unsafe fn presentable_frame(&mut self, engine: &IMFMediaEngine, redraw: bool) -> Option<i64> {
        let pts = engine.OnVideoStreamTick().ok()?;
        if engine.IsSeeking().as_bool() {
            if let Some(hold) = &mut self.hold {
                // The timeout runs from the end of the seek: slow sources take seconds.
                hold.since = Instant::now();
                return None;
            }
            return (redraw && pts != NO_FRAME).then_some(pts);
        }
        if let Some(hold) = self.hold {
            if pts < hold.earliest && hold.since.elapsed() < HOLD_TIMEOUT {
                return None;
            }
            self.hold = None;
        }
        Some(pts)
    }
}

/// Transfers the engine's frame to the screen; false if it failed.
unsafe fn present_frame(
    engine: &IMFMediaEngine,
    out: &mut Output,
    pts: i64,
    osd: Option<Osd<'_>>,
    subtitle: Option<Arc<str>>,
) -> bool {
    let Ok(back_buffer) = out.swap_chain.GetBuffer::<ID3D11Texture2D>(0) else {
        return false;
    };
    let dst = RECT {
        left: 0,
        top: 0,
        right: out.size.0 as i32,
        bottom: out.size.1 as i32,
    };
    let black = MFARGB {
        rgbBlue: 0,
        rgbGreen: 0,
        rgbRed: 0,
        rgbAlpha: 255,
    };
    if engine
        .TransferVideoFrame(&back_buffer, None, &dst, Some(&black))
        .is_err()
    {
        return false;
    }
    drop(back_buffer);
    if osd.is_some() || subtitle.is_some() {
        draw_text(out, osd, subtitle.as_deref());
    }
    let _ = out.swap_chain.Present(0, DXGI_PRESENT(0));
    out.last_pts = Some(pts);
    out.dirty = false;
    out.last_osd = osd.map(|o| o.text.to_string());
    out.last_subtitle = subtitle;
    true
}

/// Field order matters: the engine is released before the device manager and COM.
pub struct VideoPlayer {
    events: Events,
    subtitles: Option<Subtitles>,
    engine: IMFMediaEngine,
    engine_ex: Option<IMFMediaEngineEx>,
    /// Frame length of the current file (see [`Self::set_frame_rate`]).
    frame: Cell<f64>,
    shared: Arc<Shared>,
    renderer: Option<JoinHandle<()>>,
    _manager: IMFDXGIDeviceManager,
    _com: ComScope,
}

impl VideoPlayer {
    /// Creates an engine rendering into `surface` and notifying `events_to`.
    pub unsafe fn new(surface: HWND, events_to: HWND, video: bool) -> windows::core::Result<Self> {
        let com = mf_scope().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let output = Output::new(surface)?;

        let mut reset_token = 0u32;
        let manager = mf_api::dxgi_device_manager(&mut reset_token)?;
        manager.ResetDevice(&output.device, reset_token)?;

        let factory: IMFMediaEngineClassFactory =
            CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
        let events = Events::new(events_to);
        let notify: IMFMediaEngineNotify = EngineNotify {
            events: events.clone(),
        }
        .into();

        let attributes = mf_api::attributes(3)?;
        attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
        attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
        attributes.SetUINT32(
            &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
            DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
        )?;

        let engine = factory.CreateInstance(0, &attributes)?;
        let engine_ex = engine.cast::<IMFMediaEngineEx>().ok();
        let subtitles = video.then(|| Subtitles::new(&engine, &events)).flatten();
        let shared = Arc::new(Shared {
            engine: engine.clone(),
            cues: subtitles.as_ref().map(|subtitles| subtitles.cues.clone()),
            screen: Mutex::new(Screen {
                out: output,
                hold: None,
                preview: None,
                osd: None,
            }),
            stop: AtomicBool::new(false),
        });
        let renderer = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("mediares-video-render".into())
                .spawn(move || render_loop(shared))
                .map_err(|_| windows::core::Error::from(E_FAIL))?
        };
        Ok(Self {
            events,
            subtitles,
            engine,
            engine_ex,
            frame: Cell::new(FALLBACK_FRAME_SEC),
            shared,
            renderer: Some(renderer),
            _manager: manager,
            _com: com,
        })
    }

    fn screen(&self) -> MutexGuard<'_, Screen> {
        self.shared.lock()
    }

    /// Opens `path` and starts playback (asynchronous; errors arrive as an ERROR event).
    pub unsafe fn open(&self, path: &Path, write_sharing: bool) -> windows::core::Result<()> {
        self.events.begin_file();
        {
            let mut screen = self.screen();
            screen.out.last_pts = None;
            screen.hold = None;
            screen.preview = None;
        }
        let source = BSTR::from(path.as_os_str().to_string_lossy().as_ref());
        if write_sharing {
            let engine = self.engine_ex.as_ref().ok_or_else(|| {
                windows::core::Error::from(windows::Win32::Foundation::E_NOINTERFACE)
            })?;
            let stream = mediares_core::mf_init::open_shared_stream(path)?;
            engine.SetSourceFromByteStream(&stream, &source)?;
        } else {
            self.engine.SetSource(&source)?;
        }
        if let Some(subtitles) = &self.subtitles {
            subtitles.add_sidecars(path);
        }
        self.engine.Play()
    }

    pub fn subtitle_tracks(&self) -> Vec<SubtitleTrack> {
        self.subtitles
            .as_ref()
            .map(|s| unsafe { s.tracks() })
            .unwrap_or_default()
    }

    pub fn select_subtitle_track(&self, id: Option<i64>) {
        if let Some(subtitles) = &self.subtitles {
            unsafe { subtitles.select(id) };
        }
    }

    pub fn set_subtitle_inset(&self, inset: i32) {
        let mut screen = self.screen();
        if screen.out.subtitle_inset != inset {
            screen.out.subtitle_inset = inset;
            screen.out.dirty = true;
        }
    }

    pub fn take_events(&self, token: usize) -> Vec<Event> {
        self.events.take(token)
    }
    pub fn is_ended(&self) -> bool {
        unsafe { self.engine.IsEnded().as_bool() }
    }

    /// Shows `picture` instead of the engine's frames until [`Self::end_preview`]: the viewer
    /// shows key frames it decoded itself where the engine's seeks take seconds.
    pub fn show_picture(&self, picture: KeyPicture) {
        let mut screen = self.screen();
        screen.preview = Some(Preview {
            picture,
            ending: false,
        });
        screen.out.dirty = true;
    }

    /// Back to the engine's frames. The picture stays on screen until the engine has one (it may
    /// not even have been drawn yet: a click on the timeline ends its preview at once).
    pub fn end_preview(&self) {
        if let Some(preview) = self.screen().preview.as_mut() {
            preview.ending = true;
        }
    }

    /// The viewer's render tick: the OSD for the frames from now on (the render thread draws
    /// them).
    pub unsafe fn render(&self, osd: Option<Osd<'_>>) {
        let osd = osd.map(|o| OwnedOsd {
            text: o.text.to_string(),
            font: o.font,
            color: o.color,
        });
        let mut screen = self.screen();
        if screen.osd != osd {
            screen.osd = osd;
            screen.out.dirty = true;
        }
    }

    /// Resizes the swap chain to the surface's new client size.
    pub unsafe fn resize(&self, width: i32, height: i32) {
        let mut screen = self.screen();
        let out = &mut screen.out;
        let size = (width.max(1) as u32, height.max(1) as u32);
        if size != out.size
            && out
                .swap_chain
                .ResizeBuffers(
                    0,
                    size.0,
                    size.1,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG_GDI_COMPATIBLE,
                )
                .is_ok()
        {
            out.size = size;
        }
        out.dirty = true;
    }

    /// Native frame size once metadata is loaded.
    pub unsafe fn native_size(&self) -> Option<(u32, u32)> {
        let (mut w, mut h) = (0u32, 0u32);
        self.engine
            .GetNativeVideoSize(Some(&mut w), Some(&mut h))
            .ok()?;
        (w > 0 && h > 0).then_some((w, h))
    }

    /// The current frame at its native size, as top-down BGRA rows.
    pub unsafe fn capture_frame(&self) -> Option<(u32, u32, Vec<u8>)> {
        let (width, height) = self.native_size()?;
        let screen = self.screen();
        let device = &screen.out.device;
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut target: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut target))
            .ok()?;
        let target = target?;
        let dst = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        let black = MFARGB {
            rgbBlue: 0,
            rgbGreen: 0,
            rgbRed: 0,
            rgbAlpha: 255,
        };
        self.engine
            .TransferVideoFrame(&target, None, &dst, Some(&black))
            .ok()?;

        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut staging))
            .ok()?;
        let staging = staging?;
        let context = device.GetImmediateContext().ok()?;
        context.CopyResource(&staging, &target);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .ok()?;
        let row = width as usize * 4;
        let mut pixels = Vec::with_capacity(row * height as usize);
        for y in 0..height as usize {
            let line = std::slice::from_raw_parts(
                (mapped.pData as *const u8).add(y * mapped.RowPitch as usize),
                row,
            );
            pixels.extend_from_slice(line);
        }
        context.Unmap(&staging, 0);
        // The alpha channel is undefined for video: make it opaque.
        pixels
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|px| px[3] = 255);
        Some((width, height, pixels))
    }

    /// The speed for this and following files.
    pub unsafe fn set_rate(&self, rate: f64) {
        let _ = self.engine.SetDefaultPlaybackRate(rate);
        self.set_current_rate(rate);
    }

    /// The speed until the next file (or the next `set_rate`).
    pub unsafe fn set_current_rate(&self, rate: f64) {
        let _ = self.engine.SetPlaybackRate(rate);
    }

    pub unsafe fn is_paused(&self) -> bool {
        self.engine.IsPaused().as_bool() || self.engine.IsEnded().as_bool()
    }

    /// A seek is still in progress.
    pub unsafe fn is_seeking(&self) -> bool {
        self.engine.IsSeeking().as_bool()
    }

    /// Timestamp of the frame last put on screen.
    pub fn presented_pts(&self) -> Option<i64> {
        self.screen().out.last_pts
    }

    /// Frame rate of the file being opened (0 if unknown).
    pub fn set_frame_rate(&self, frame_rate: f64) {
        self.frame.set(frame_sec(frame_rate));
    }

    /// Engine error code (`MF_MEDIA_ENGINE_ERR`), if playback failed.
    pub unsafe fn error_code(&self) -> Option<u16> {
        self.engine.GetError().ok().map(|e| e.GetErrorCode())
    }

    /// Audio tracks of the loaded file, in stream order.
    pub unsafe fn audio_tracks(&self) -> Vec<AudioTrack> {
        let Some(ex) = self.engine_ex.as_ref() else {
            return Vec::new();
        };
        let Ok(streams) = ex.GetNumberOfStreams() else {
            return Vec::new();
        };
        let mut tracks = Vec::new();
        for i in 0..streams {
            if stream_major_type(ex, i) != Some(MFMediaType_Audio) {
                continue;
            }
            let selected = ex.GetStreamSelection(i).is_ok_and(|on| on.as_bool());
            tracks.push(AudioTrack {
                number: tracks.len() + 1,
                id: i64::from(i),
                title: stream_name(ex, i),
                language: stream_language(ex, i),
                codec: stream_audio_codec(ex, i),
                channels: stream_audio_channels(ex, i),
                bitrate_kbps: stream_audio_bitrate(ex, i),
                selected,
            });
        }
        tracks
    }

    /// Selects the audio track with stream id `id`; returns it and the total track count.
    pub unsafe fn select_audio_track(&self, id: i64) -> Option<(AudioTrack, usize)> {
        let tracks = self.audio_tracks();
        let pos = tracks.iter().position(|t| t.id == id)?;
        self.select_audio_track_at(&tracks, pos)
    }

    unsafe fn select_audio_track_at(
        &self,
        tracks: &[AudioTrack],
        pos: usize,
    ) -> Option<(AudioTrack, usize)> {
        let ex = self.engine_ex.as_ref()?;
        let mut chosen = tracks[pos].clone();
        let changed = tracks
            .iter()
            .try_for_each(|t| ex.SetStreamSelection(t.id as u32, t.id == chosen.id))
            .and_then(|()| ex.ApplyStreamSelections());
        if changed.is_err()
            || !ex
                .GetStreamSelection(chosen.id as u32)
                .is_ok_and(|on| on.as_bool())
        {
            for track in tracks {
                let _ = ex.SetStreamSelection(track.id as u32, track.selected);
            }
            let _ = ex.ApplyStreamSelections();
            return None;
        }
        chosen.selected = true;
        Some((chosen, tracks.len()))
    }

    /// Switches to the next audio track of the file: returns the chosen track and the total
    /// count. `None` when there are fewer than two tracks.
    pub unsafe fn cycle_audio_track(&self) -> Option<(AudioTrack, usize)> {
        let tracks = self.audio_tracks();
        if tracks.len() < 2 {
            return None;
        }
        let next = tracks
            .iter()
            .position(|t| t.selected)
            .map_or(0, |current| (current + 1) % tracks.len());
        self.select_audio_track_at(&tracks, next)
    }
}

/// One audio track of a video file, returned by both Media Foundation and libmpv backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioTrack {
    /// 1-based position among the file's audio tracks.
    pub number: usize,
    /// Backend track identifier: mpv `track-list/i/id` or MF stream index.
    pub id: i64,
    pub title: Option<String>,
    pub language: Option<String>,
    pub codec: Option<String>,
    pub channels: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub selected: bool,
}

pub struct SubtitleTrack {
    pub id: i64,
    pub label: String,
    pub selected: bool,
}

impl SubtitleTrack {
    pub fn new(
        index: usize,
        id: i64,
        title: Option<&str>,
        language: Option<&str>,
        selected: bool,
    ) -> Self {
        let title = title.filter(|title| !title.trim().is_empty());
        let language =
            language.filter(|lang| !lang.trim().is_empty() && !lang.eq_ignore_ascii_case("und"));
        let number = index + 1;
        let label = match (title, language) {
            (Some(title), Some(lang)) => format!("{number}. {title} ({lang})"),
            (Some(name), None) | (None, Some(name)) => format!("{number}. {name}"),
            (None, None) => format!("{} {number}", crate::i18n::tr("Subtitle track")),
        };
        Self {
            id,
            label,
            selected,
        }
    }
}

impl AudioTrack {
    /// Label for menus: `1. Title (rus, AC-3, 5.1)` / `1. rus (AAC, стерео)` / `Аудиодорожка 1`.
    pub fn menu_label(&self) -> String {
        let head = match (&self.title, &self.language) {
            (Some(t), _) => format!("{}. {t}", self.number),
            (None, Some(l)) => format!("{}. {l}", self.number),
            (None, None) => format!("{} {}", tr("Audio track"), self.number),
        };
        let mut details = Vec::new();
        if self.title.is_some() {
            if let Some(lang) = &self.language {
                details.push(lang.clone());
            }
        }
        if let Some(codec) = &self.codec {
            details.push(codec.clone());
        }
        if let Some(ch) = self.channels {
            details.push(crate::osd_template::channels(ch));
        }
        if details.is_empty() {
            head
        } else {
            format!("{head} ({})", details.join(", "))
        }
    }

    /// Short status message for the transport bar when switching tracks.
    pub fn status_label(&self, total: usize) -> String {
        let base = format!("{} {}/{total}", tr("Audio track"), self.number);
        match (&self.title, &self.language) {
            (Some(t), Some(l)) => format!("{base} — {t} ({l})"),
            (Some(t), None) => format!("{base} — {t}"),
            (None, Some(l)) => format!("{base} ({l})"),
            (None, None) => base,
        }
    }

    /// Short uppercase language code (`"RUS"`, `"EN"`) if present and valid.
    pub fn short_lang(&self) -> Option<String> {
        let lang = self.language.as_deref()?;
        let primary = lang.split(['-', '_']).next()?.trim();
        if primary.is_empty()
            || !primary.chars().all(|c| c.is_ascii_alphabetic())
            || primary.eq_ignore_ascii_case("und")
        {
            return None;
        }
        Some(
            primary
                .chars()
                .take(3)
                .collect::<String>()
                .to_ascii_uppercase(),
        )
    }

    /// Compact badge text for the transport-bar track button; `None` when fewer than 2 tracks.
    pub fn badge_label(tracks: &[AudioTrack]) -> Option<String> {
        if tracks.len() < 2 {
            return None;
        }
        let active = tracks
            .iter()
            .find(|t| t.selected)
            .or_else(|| tracks.first())?;
        if let Some(code) = active.short_lang() {
            let same = tracks
                .iter()
                .filter(|t| t.short_lang().as_deref() == Some(code.as_str()))
                .count();
            if same == 1 {
                Some(code)
            } else {
                Some(format!("{} {code}", active.number))
            }
        } else {
            Some(format!("{}/{}", active.number, tracks.len()))
        }
    }
}

unsafe fn stream_major_type(ex: &IMFMediaEngineEx, stream: u32) -> Option<windows::core::GUID> {
    PropVariant(ex.GetStreamAttribute(stream, &MF_MT_MAJOR_TYPE).ok()?).guid()
}

/// The stream's display name, if the container names it.
unsafe fn stream_name(ex: &IMFMediaEngineEx, stream: u32) -> Option<String> {
    let text = PropVariant(ex.GetStreamAttribute(stream, &MF_SD_STREAM_NAME).ok()?).string()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// The stream's language tag ("eng", "rus"...), if the container names it.
unsafe fn stream_language(ex: &IMFMediaEngineEx, stream: u32) -> Option<String> {
    let text = PropVariant(ex.GetStreamAttribute(stream, &MF_SD_LANGUAGE).ok()?).string()?;
    let trimmed = text.trim();
    (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("und")).then(|| trimmed.to_string())
}

unsafe fn stream_audio_codec(ex: &IMFMediaEngineEx, stream: u32) -> Option<String> {
    let guid = PropVariant(ex.GetStreamAttribute(stream, &MF_MT_SUBTYPE).ok()?).guid()?;
    mediares_core::video_frame::audio_codec_name(&guid)
}

unsafe fn stream_audio_channels(ex: &IMFMediaEngineEx, stream: u32) -> Option<u32> {
    PropVariant(
        ex.GetStreamAttribute(stream, &MF_MT_AUDIO_NUM_CHANNELS)
            .ok()?,
    )
    .u32()
    .filter(|&n| n > 0)
}

unsafe fn stream_audio_bitrate(ex: &IMFMediaEngineEx, stream: u32) -> Option<u32> {
    ex.GetStreamAttribute(stream, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND)
        .ok()
        .and_then(|v| PropVariant(v).u32())
        .and_then(|b| mediares_core::video_frame::bps_to_kbps(u64::from(b) * 8))
        .or_else(|| {
            ex.GetStreamAttribute(stream, &MF_MT_AVG_BITRATE)
                .ok()
                .and_then(|v| PropVariant(v).u32())
                .and_then(|b| mediares_core::video_frame::bps_to_kbps(u64::from(b)))
        })
}

// Playback control: plain engine calls on the viewer's thread.
impl Transport for VideoPlayer {
    fn is_playing(&self) -> bool {
        unsafe { !self.engine.IsPaused().as_bool() && !self.engine.IsEnded().as_bool() }
    }

    fn play(&self) {
        unsafe {
            let _ = self.engine.Play();
        }
    }

    fn pause(&self) {
        unsafe {
            let _ = self.engine.Pause();
        }
    }

    fn position(&self) -> f64 {
        finite(unsafe { self.engine.GetCurrentTime() })
    }

    fn duration(&self) -> f64 {
        finite(unsafe { self.engine.GetDuration() })
    }

    fn seek(&self, seconds: f64, approximate: bool) {
        let t = clamp_to_duration(seconds, self.duration());
        // The frame showing at `t` starts up to a frame earlier; the one before it, and the
        // frames decoded on the way from the key frame, start earlier still.
        self.screen().hold = (!approximate).then(|| Hold {
            earliest: ((t - self.frame.get() + 0.001) * 1e7) as i64,
            since: Instant::now(),
        });
        unsafe {
            match &self.engine_ex {
                Some(ex) => {
                    let mode = if approximate {
                        MF_MEDIA_ENGINE_SEEK_MODE_APPROXIMATE
                    } else {
                        MF_MEDIA_ENGINE_SEEK_MODE_NORMAL
                    };
                    let _ = ex.SetCurrentTimeEx(t, mode);
                }
                None => {
                    let _ = self.engine.SetCurrentTime(t);
                }
            }
        }
    }

    fn volume(&self) -> f64 {
        unsafe { self.engine.GetVolume() }
    }

    fn set_volume(&self, volume: f64) {
        unsafe {
            let _ = self.engine.SetVolume(volume.clamp(0.0, 1.0));
        }
    }

    fn is_muted(&self) -> bool {
        unsafe { self.engine.GetMuted().as_bool() }
    }

    fn set_muted(&self, muted: bool) {
        unsafe {
            let _ = self.engine.SetMuted(muted);
        }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.events.close();
        // The render thread stops within a composition tick, before the engine shuts down.
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(renderer) = self.renderer.take() {
            let _ = renderer.join();
        }
        drop(self.subtitles.take());
        // Breaks the engine's internal reference cycles and stops events.
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

fn finite(v: f64) -> f64 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(
        number: usize,
        title: Option<&str>,
        language: Option<&str>,
        codec: Option<&str>,
        channels: Option<u32>,
        selected: bool,
    ) -> AudioTrack {
        AudioTrack {
            number,
            id: number as i64,
            title: title.map(str::to_string),
            language: language.map(str::to_string),
            codec: codec.map(str::to_string),
            channels,
            bitrate_kbps: None,
            selected,
        }
    }

    #[test]
    fn audio_track_labels_and_badges() {
        let t1 = track(1, Some("Дубляж"), Some("rus"), Some("AC-3"), Some(6), true);
        assert_eq!(t1.menu_label(), "1. Дубляж (rus, AC-3, 5.1)");
        assert_eq!(t1.status_label(2), "Аудиодорожка 1/2 — Дубляж (rus)");
        assert_eq!(t1.short_lang().as_deref(), Some("RUS"));

        let t2 = track(2, None, Some("en-US"), Some("AAC"), Some(2), false);
        assert_eq!(t2.menu_label(), "2. en-US (AAC, стерео)");
        assert_eq!(t2.status_label(2), "Аудиодорожка 2/2 (en-US)");
        assert_eq!(t2.short_lang().as_deref(), Some("EN"));

        let t3 = track(3, None, None, None, None, false);
        assert_eq!(t3.menu_label(), "Аудиодорожка 3");
        assert_eq!(t3.status_label(3), "Аудиодорожка 3/3");
        assert_eq!(t3.short_lang(), None);

        // Fewer than 2 tracks -> no badge.
        assert_eq!(AudioTrack::badge_label(std::slice::from_ref(&t1)), None);
        // Unique language -> short code only.
        assert_eq!(
            AudioTrack::badge_label(&[t1.clone(), t2.clone()]).as_deref(),
            Some("RUS")
        );
        // Duplicate languages -> include track number.
        let t1_dup = track(2, Some("Оригинал"), Some("rus"), None, None, false);
        assert_eq!(
            AudioTrack::badge_label(&[t1.clone(), t1_dup]).as_deref(),
            Some("1 RUS")
        );
        // Missing/undetermined language -> N/M.
        let mut t3_sel = t3.clone();
        t3_sel.selected = true;
        let t4 = track(2, None, Some("und"), None, None, false);
        assert_eq!(t4.short_lang(), None);
        assert_eq!(
            AudioTrack::badge_label(&[t3_sel, t4]).as_deref(),
            Some("3/2")
        );
    }
}
