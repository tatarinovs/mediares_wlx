//! Video content: a child surface the media engine renders into, filling the area above
//! the transport bar (the bar itself belongs to [`crate::media_view`]).
//!
//! Windows routes input over the disabled surface and its children to the viewer.

use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use mediares_core::cache::{get_video_meta, get_video_tags, is_video_meta_cached};
use mediares_core::keyframes::{KeyFrame, KeyframeIndex};
use mediares_core::video_frame::{probe_video_source, VideoMeta};
use mediares_core::video_tags::VideoTags;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetStockObject, InvalidateRect, UpdateWindow, BLACK_BRUSH, HBRUSH,
};
use windows::Win32::Media::MediaFoundation::{
    MF_MEDIA_ENGINE_EVENT_DURATIONCHANGE, MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_FORMATCHANGE, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_EVENT_PAUSE, MF_MEDIA_ENGINE_EVENT_PLAY, MF_MEDIA_ENGINE_EVENT_PLAYING,
    MF_MEDIA_ENGINE_EVENT_SEEKED, MF_MEDIA_ENGINE_EVENT_TIMEUPDATE,
    MF_MEDIA_ENGINE_EVENT_VOLUMECHANGE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindow, IsWindow, KillTimer,
    MoveWindow, SetTimer, SetWindowPos, ShowWindow, GW_CHILD, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_NOSENDCHANGING, SWP_NOZORDER, SW_HIDE, SW_SHOWNA, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_CHILD, WS_CLIPSIBLINGS, WS_DISABLED, WS_VISIBLE,
};

use crate::gdi;
use crate::i18n::tr;
use crate::image_view::FrameLoupe;
use crate::media_view::EventEffect;
use crate::module;
use crate::playback_mpv::{self, MpvPlayer};
use crate::playback_video::{frame_sec, AudioTrack, Osd, SubtitleTrack, VideoPlayer};
use crate::resume;
use crate::transport_bar::{self, format_time, Transport, SEEK_END_MARGIN_SEC};

const SURFACE_CLASS: PCWSTR = w!("MediaresVideoSurface");
/// Viewer timer that pumps frames from the engine to the swap chain.
pub const RENDER_TIMER_ID: usize = 0x4D52;
/// USER_TIMER_MINIMUM; the effective period is the system tick (~15 ms, 60+ fps).
const RENDER_INTERVAL_MS: u32 = 10;
/// "Previous key frame" looks this far behind the current position, so repeated presses keep
/// stepping back while the video plays on from the frame it just landed on.
const KEYFRAME_BACK_SLACK_SEC: f64 = 0.3;

/// Child window the engine presents into; destroyed on drop.
pub struct Surface(pub HWND);

impl Surface {
    /// A hidden surface serves the engine when it only plays audio.
    pub unsafe fn new(viewer: HWND, visible: bool) -> Option<Self> {
        Self::with_bounds(
            viewer,
            RECT {
                left: 0,
                top: 0,
                right: 1,
                bottom: 1,
            },
            visible,
        )
    }

    pub unsafe fn with_bounds(viewer: HWND, area: RECT, visible: bool) -> Option<Self> {
        register_surface_class();
        // mpv creates its render window on another thread. Disabling input on the
        // parent surface also covers that child from its first frame.
        let style = WS_CHILD
            | WS_CLIPSIBLINGS
            | WS_DISABLED
            | if visible { WS_VISIBLE } else { WINDOW_STYLE(0) };
        let w = (area.right - area.left).max(1);
        let h = (area.bottom - area.top).max(1);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            SURFACE_CLASS,
            None,
            style,
            area.left,
            area.top,
            w,
            h,
            Some(viewer),
            None,
            Some(module()),
            None,
        )
        .ok()
        .map(Self)
    }
}

fn surface_rect(area: RECT, floating_bar: bool, is_mpv: bool) -> (i32, i32, i32, i32) {
    // A monitor-sized WGL drawable can trigger exclusive presentation on Windows
    // and cover the floating bar and popup menus. Keep the fullscreen viewer at
    // monitor size and leave one row below the embedded mpv drawable.
    let bottom_inset = i32::from(floating_bar && is_mpv);
    let w = (area.right - area.left).max(1);
    let h = (area.bottom - area.top - bottom_inset).max(1);
    (area.left, area.top, w, h)
}

/// Ensures mpv's child window matches `surface` even if a resize raced with
/// `gui_thread` startup before its `WH_CALLWNDPROC` hook was installed.
unsafe fn sync_mpv_child_size(surface: HWND, w: i32, h: i32) {
    let Ok(child) = GetWindow(surface, GW_CHILD) else {
        return;
    };
    if child.0.is_null() {
        return;
    }
    let mut rc = RECT::default();
    if GetClientRect(child, &mut rc).is_ok() && (rc.right != w || rc.bottom != h) {
        let _ = SetWindowPos(
            child,
            None,
            0,
            0,
            w,
            h,
            SWP_ASYNCWINDOWPOS
                | SWP_NOACTIVATE
                | SWP_NOZORDER
                | SWP_NOOWNERZORDER
                | SWP_NOSENDCHANGING,
        );
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.0)).as_bool() {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

unsafe extern "system" fn surface_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn register_surface_class() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| unsafe {
        let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
        crate::gdi::register_class(SURFACE_CLASS, Some(surface_proc), Default::default(), black);
    });
}

/// The media engine, or libmpv when it is installed.
enum Player {
    Mf(VideoPlayer),
    Mpv(MpvPlayer),
}

impl Player {
    fn take_events(&self, token: usize) -> Vec<crate::media_events::Event> {
        match self {
            Self::Mf(p) => p.take_events(token),
            Self::Mpv(p) => p.take_events(token),
        }
    }
    fn is_ended(&self) -> bool {
        match self {
            Self::Mf(p) => p.is_ended(),
            Self::Mpv(p) => p.is_ended(),
        }
    }
    /// The media engine, if that is the player.
    fn mf(&self) -> Option<&VideoPlayer> {
        match self {
            Self::Mf(p) => Some(p),
            Self::Mpv(_) => None,
        }
    }

    unsafe fn new(surface: HWND, viewer: HWND, mpv_config: &str) -> Option<Self> {
        if playback_mpv::available() {
            if let Some(p) = MpvPlayer::new(surface, viewer, mpv_config) {
                return Some(Self::Mpv(p));
            }
        }
        VideoPlayer::new(surface, viewer, true).ok().map(Self::Mf)
    }

    unsafe fn open(&self, path: &Path, write_sharing: bool) -> bool {
        match self {
            Self::Mf(p) => p.open(path, write_sharing).is_ok(),
            Self::Mpv(p) => p.open(path),
        }
    }

    /// MF must reject unreadable sources before returning from ListLoad(W)/ListLoadNext(W),
    /// so Total Commander can try the next plugin. mpv supplies uncached metadata itself.
    fn probe_meta(path: &Path) -> Option<(VideoMeta, bool)> {
        if playback_mpv::available() {
            if is_video_meta_cached(path) {
                Some((
                    get_video_meta(path)
                        .map(|m| (*m).clone())
                        .unwrap_or_default(),
                    false,
                ))
            } else {
                Some((VideoMeta::default(), false))
            }
        } else if path.extension().is_none() {
            None
        } else {
            // Cached properties do not prove that MF can open the source now.
            probe_video_source(path)
        }
    }

    unsafe fn render(&self, osd: Option<Osd<'_>>) {
        match self {
            Self::Mf(p) => p.render(osd),
            Self::Mpv(p) => p.render(osd),
        }
    }

    unsafe fn resize(&self, width: i32, height: i32) {
        match self {
            Self::Mf(p) => p.resize(width, height),
            Self::Mpv(p) => p.resize(width, height),
        }
    }

    unsafe fn native_size(&self) -> Option<(u32, u32)> {
        match self {
            Self::Mf(p) => p.native_size(),
            Self::Mpv(p) => p.native_size(),
        }
    }

    unsafe fn capture_frame(&self) -> Option<(u32, u32, Vec<u8>)> {
        match self {
            Self::Mf(p) => p.capture_frame(),
            Self::Mpv(p) => p.capture_frame(),
        }
    }

    unsafe fn set_rate(&self, rate: f64) {
        match self {
            Self::Mf(p) => p.set_rate(rate),
            Self::Mpv(p) => p.set_rate(rate),
        }
    }

    unsafe fn set_current_rate(&self, rate: f64) {
        match self {
            Self::Mf(p) => p.set_current_rate(rate),
            Self::Mpv(p) => p.set_rate(rate),
        }
    }

    unsafe fn is_paused(&self) -> bool {
        match self {
            Self::Mf(p) => p.is_paused(),
            Self::Mpv(p) => p.is_paused(),
        }
    }

    unsafe fn is_seeking(&self) -> bool {
        match self {
            Self::Mf(p) => p.is_seeking(),
            Self::Mpv(p) => p.is_seeking(),
        }
    }

    fn presented_pts(&self) -> Option<i64> {
        match self {
            Self::Mf(p) => p.presented_pts(),
            Self::Mpv(_) => None,
        }
    }

    fn set_frame_rate(&self, frame_rate: f64) {
        if let Self::Mf(p) = self {
            p.set_frame_rate(frame_rate);
        }
    }

    /// A frame other than `before` (a [`Self::presented_pts`]) is on screen. mpv reports a seek
    /// done only once its frame is ready, so for it the end of the seek is enough.
    fn shown_since(&self, before: Option<i64>) -> bool {
        match self {
            Self::Mf(p) => p.presented_pts() != before,
            Self::Mpv(_) => true,
        }
    }

    unsafe fn error_code(&self) -> Option<u16> {
        match self {
            Self::Mf(p) => p.error_code(),
            Self::Mpv(p) => p.error_code(),
        }
    }

    /// Stream properties of the loaded file, from players that know them (mpv).
    fn stream_meta(&self) -> Option<VideoMeta> {
        match self {
            Self::Mf(_) => None,
            Self::Mpv(p) => p.stream_meta(),
        }
    }

    /// Chapters of the loaded file, from players that read them (mpv, any container).
    fn chapters(&self) -> Vec<(f64, String)> {
        match self {
            Self::Mf(_) => Vec::new(),
            Self::Mpv(p) => p.chapters(),
        }
    }

    unsafe fn audio_tracks(&self) -> Vec<AudioTrack> {
        match self {
            Self::Mf(p) => p.audio_tracks(),
            Self::Mpv(p) => p.audio_tracks(),
        }
    }

    unsafe fn select_audio_track(&self, id: i64) -> Option<(AudioTrack, usize)> {
        match self {
            Self::Mf(p) => p.select_audio_track(id),
            Self::Mpv(p) => p.select_audio_track(id),
        }
    }

    unsafe fn cycle_audio_track(&self) -> Option<(AudioTrack, usize)> {
        match self {
            Self::Mf(p) => p.cycle_audio_track(),
            Self::Mpv(p) => p.cycle_audio_track(),
        }
    }
}

/// Play, pause, seek, volume... go straight to the backend's [`Transport`].
impl std::ops::Deref for Player {
    type Target = dyn Transport;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Mf(p) => p,
            Self::Mpv(p) => p,
        }
    }
}

/// Field order matters: the player (engine) shuts down before its surface window is destroyed.
pub struct VideoView {
    player: Player,
    surface: Surface,
    viewer: HWND,
    path: PathBuf,
    chapter_probe: Option<ChapterProbe>,
    /// Opened on first use (holding `None`: the file has none to offer); reset when the file
    /// changes.
    keyframes: OnceCell<Option<KeyframeIndex>>,
    /// Stream properties; the size is updated once the engine knows it.
    pub info: VideoMeta,
    /// Audio tracks of the current file (updated on metadata load / track switch).
    audio_tracks: Vec<AudioTrack>,
    subtitle_button: Option<bool>,
    /// Chapter starts (seconds) and titles.
    chapters: Vec<(f64, String)>,
    error: Option<String>,
    osd: Option<VideoOsd>,
    rate: f64,
    /// Remember where long videos are left and continue from there.
    resume: bool,
    /// Videos shorter than this (seconds) always start from the beginning.
    resume_threshold: f64,
    /// Once the file is loaded, look up where it was left (its duration decides).
    resume_pending: bool,
    /// Just continued from here (the bar says so).
    resumed_to: Option<f64>,
    /// Metadata arrived: the position is meaningful and may be remembered.
    loaded: bool,
    /// A forward frame step in progress.
    stepping: Option<Step>,
    /// Paused by a frame step: to reach the next frame the player runs for a moment (the media
    /// engine slowly, mpv by unpausing itself), but that counts as paused until play / pause.
    step_paused: Cell<bool>,
    /// How seeking behaves on this file.
    seek_profile: SeekProfile,
    /// A step back was requested to here; checked when the seek completes.
    back_target: Option<f64>,
    /// Seeking with the arrow keys.
    key_seek: Option<KeySeek>,
    /// The time of the key frame on screen while the engine is still elsewhere
    /// ([`SeekProfile::Previewed`]).
    preview: Cell<Option<f64>>,
    /// The seek that settled a preview, until its landing is checked.
    settle_check: Cell<Option<SettleCheck>>,
    /// The paused frame magnified while the left button is held; the surface is hidden then
    /// and the viewer draws it.
    loupe: Option<FrameLoupe>,
    /// View-only clockwise video rotation override (degrees, libmpv only).
    video_rotate: Option<i32>,
}

/// How seeking behaves on the current file.
#[derive(Clone, Copy, PartialEq)]
enum SeekProfile {
    /// Seeks land on the requested frame: indexed containers on the media engine, and mpv.
    Precise,
    /// The media engine snaps seeks to the next group of pictures (MPEG program streams, and
    /// files found out at run time), so stepping back is not offered.
    Snapping,
    /// Transport streams on the media engine. Their source seeks by a bitrate estimate: exact
    /// seeks take up to seconds, approximate ones land up to a minute off. So, as mpv does by
    /// default, arrow keys and the timeline go to key frames, shown decoded from the index while
    /// the engine stays put; it follows once they rest, always exactly.
    Previewed,
}

impl SeekProfile {
    fn of(player: &Player, path: &Path) -> Self {
        use mediares_core::probe::{has_extension, is_transport_stream};
        match player {
            Player::Mf(_) if is_transport_stream(path) => Self::Previewed,
            Player::Mf(_) if has_extension(path, &["mpg", "mpeg", "vob"]) => Self::Snapping,
            _ => Self::Precise,
        }
    }
}

/// Arrow-key seeking, from the first press until the key is released. Playback pauses while the
/// key is held; only one seek is sent to the engine at a time: steps arriving meanwhile just move
/// the target, sent once the engine has shown the frame of the previous one (as VLC postpones
/// seeks until its decoders are fed). The bar shows the target meanwhile.
struct KeySeek {
    target: f64,
    /// How `target` is reached.
    landing: Landing,
    /// When the target last stepped.
    at: Instant,
    /// Last target handed to the engine (NaN: none yet).
    sent: f64,
    /// The frame on screen when `sent` went out.
    pts_at_send: Option<i64>,
    /// When the engine was first seen done with `sent`.
    seek_done: Option<Instant>,
    /// Playback resumes once the key is released (play / pause while seeking change it).
    was_playing: Cell<bool>,
}

/// How a [`KeySeek`] target is reached.
enum Landing {
    /// An exact seek: it decodes from the preceding key frame up to the target.
    Exact,
    /// A frame step back (`,` on the media engine): exact, and checked for accurate seeking.
    FrameBack,
    /// Wherever an approximate seek lands (held keys without a key frame index).
    Approximate,
    /// The key frame's picture, the engine left where it is ([`SeekProfile::Previewed`]).
    Preview(KeyFrame),
}

/// No step for this long: the key was released.
const KEY_SEEK_QUIET: Duration = Duration::from_millis(250);
/// A finished seek whose frame hasn't shown up by then doesn't hold the next one back any longer
/// (VLC's limit, too).
const SEEK_SETTLE: Duration = Duration::from_millis(125);

/// The seek settling a previewed key frame, until the frame it brought is on screen (see
/// [`VideoView::check_landing`]).
#[derive(Clone, Copy)]
struct SettleCheck {
    /// The key frame previewed.
    key: f64,
    /// Where the engine was sent.
    sent: f64,
    /// The frame on screen when it was sent.
    pts_before: Option<i64>,
    /// When the seek was seen done without a new frame on screen.
    done: Option<Instant>,
    /// Already sent again earlier: not corrected twice.
    corrected: bool,
}

/// A settled preview landing this much after its key frame is sent again (the next frame a
/// decoder can start from is at least about half a second further).
const LATE_LANDING_SEC: f64 = 0.25;
/// A settled seek showing no other frame this long after it is done landed on the one shown.
const LANDING_WAIT: Duration = Duration::from_secs(1);

/// Forward frame step: the video plays slowly and muted until the next frame is on screen.
struct Step {
    from_pts: Option<i64>,
    /// Frames still to go (the key can be pressed again, or held, before a step finishes).
    remaining: u32,
    muted: bool,
}

/// Playback speeds `[` / `]` step through.
const RATES: &[f64] = &[0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];
/// Speed while stepping: frames arrive slower than the render tick, so it stops on the next one.
const STEP_RATE: f64 = 0.25;

pub(crate) fn step_rate(current: f64, faster: Option<bool>) -> f64 {
    let at = RATES
        .iter()
        .position(|&r| r >= current)
        .unwrap_or(RATES.len() - 1);
    match faster {
        None => 1.0,
        Some(true) => RATES[(at + 1).min(RATES.len() - 1)],
        Some(false) => RATES[at.saturating_sub(1)],
    }
}

/// Font and colour of the OSD (the viewer config's OSD settings).
#[derive(Clone, PartialEq)]
pub struct OsdStyle {
    pub face: String,
    pub size_pt: i32,
    pub color: u32,
}

struct VideoOsd {
    style: OsdStyle,
    font: crate::gdi::Font,
    /// The DPI `font` was made for.
    dpi: i32,
    /// Parsed once per change, rendered on every frame.
    template: crate::osd_template::Template,
    fields: HashMap<&'static str, String>,
}

/// What the OSD shows: a template and the values of its fields, except the playback position
/// and duration, which are filled per frame.
pub struct OsdText {
    pub template: String,
    pub fields: HashMap<&'static str, String>,
}

impl VideoView {
    pub fn take_events(&self, token: usize) -> Vec<crate::media_events::Event> {
        self.player.take_events(token)
    }
    unsafe fn create_player(
        viewer: HWND,
        path: &Path,
        area: RECT,
        floating_bar: bool,
        mpv_config: &str,
    ) -> Option<(Surface, Player, VideoMeta, bool)> {
        let (mut info, mut write_sharing) = Player::probe_meta(path)?;
        let (x, y, w, h) = surface_rect(area, floating_bar, playback_mpv::available());
        let surface = Surface::with_bounds(
            viewer,
            RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            true,
        )?;
        let player = Player::new(surface.0, viewer, mpv_config)?;
        player.resize(w, h);
        if matches!(player, Player::Mf(_)) {
            path.extension()?;
            if playback_mpv::available() {
                (info, write_sharing) = probe_video_source(path)?;
            }
        }
        Some((surface, player, info, write_sharing))
    }

    /// Creates the surface inside `viewer` and opens `path`. MF metadata validation finishes
    /// before accepting the file, allowing Total Commander to fall back to another plugin.
    pub unsafe fn new(
        viewer: HWND,
        path: &Path,
        area: RECT,
        options: &crate::media_view::OpenOptions,
    ) -> Option<Self> {
        let (surface, player, info, write_sharing) =
            Self::create_player(viewer, path, area, false, &options.mpv_config)?;
        transport_bar::restore_audio_level(&*player);
        let rate = crate::config::load_video_speed();
        if (rate - 1.0).abs() > f64::EPSILON {
            player.set_rate(rate);
        }
        if let Player::Mpv(mpv) = &player {
            mpv.set_deinterlace(options.deinterlace);
        }
        let deferred = options.defer_initial_video && matches!(player, Player::Mpv(_));
        if !deferred && !player.open(path, write_sharing) {
            return None;
        }
        player.set_frame_rate(info.frame_rate);
        let chapter_probe = ChapterProbe::start(path);

        SetTimer(Some(viewer), RENDER_TIMER_ID, RENDER_INTERVAL_MS, None);
        let seek_profile = SeekProfile::of(&player, path);
        Some(Self {
            player,
            surface,
            viewer,
            path: path.to_path_buf(),
            chapter_probe,
            keyframes: OnceCell::new(),
            chapters: Vec::new(),
            info,
            audio_tracks: Vec::new(),
            subtitle_button: None,
            error: None,
            osd: None,
            rate,
            resume: options.resume,
            resume_threshold: options.resume_threshold,
            resume_pending: options.resume,
            resumed_to: None,
            loaded: false,
            stepping: None,
            step_paused: Cell::new(false),
            seek_profile,
            back_target: None,
            key_seek: None,
            preview: Cell::new(None),
            settle_check: Cell::new(None),
            loupe: None,
            video_rotate: None,
        })
    }

    pub fn start_initial_video(&self) -> bool {
        match &self.player {
            Player::Mpv(player) => player.open(&self.path),
            Player::Mf(_) => true,
        }
    }

    /// Switches to another file, preserving the speed and audio level.
    pub unsafe fn open(
        &mut self,
        path: &Path,
        area: RECT,
        floating_bar: bool,
        options: &crate::media_view::OpenOptions,
    ) -> bool {
        // Neither engine identifies the source of every callback. Give each file its own
        // engine/mailbox, so even a callback delivered late cannot acquire the next file's token.
        // A flip-model swap chain is exclusive to its HWND while the old engine shuts down.
        let Some((surface, player, info, write_sharing)) =
            Self::create_player(self.viewer, path, area, floating_bar, &options.mpv_config)
        else {
            return false;
        };
        self.remember_position();
        self.loupe_end();
        self.loaded = false;
        self.finish_step();
        self.player.pause();
        player.set_volume(self.player.volume());
        player.set_muted(self.player.is_muted());
        player.set_rate(self.rate);
        if let Player::Mpv(mpv) = &player {
            mpv.set_deinterlace(options.deinterlace);
        }
        player.set_frame_rate(info.frame_rate);
        // Tear down the old player and surface before the new player starts `loadfile`.
        self.player = player;
        self.surface = surface;
        if !self.player.open(path, write_sharing) {
            return false;
        }
        self.seek_profile = SeekProfile::of(&self.player, path);
        self.preview.set(None);
        self.settle_check.set(None);
        self.back_target = None;
        self.key_seek = None;
        self.resume = options.resume;
        self.resume_threshold = options.resume_threshold;
        self.resume_pending = options.resume;
        self.resumed_to = None;
        self.info = info;
        self.audio_tracks.clear();
        self.subtitle_button = None;
        self.chapter_probe = ChapterProbe::start(path);
        self.path = path.to_path_buf();
        self.keyframes = OnceCell::new();
        self.chapters.clear();
        self.step_paused.set(false);
        self.error = None;
        self.video_rotate = None;
        true
    }

    fn remember_position(&self) {
        if self.resume && self.loaded {
            let duration = self.player.duration().max(self.info.duration_sec);
            resume::store(
                &self.path,
                self.player.position(),
                duration,
                self.resume_threshold,
            );
        }
    }

    /// The resume settings changed: they decide whether this file's position is remembered.
    pub fn set_resume(&mut self, resume: bool, threshold: f64) {
        self.resume = resume;
        self.resume_threshold = threshold;
    }

    /// Where playback continued from, once (for a status message).
    pub fn take_resumed(&mut self) -> Option<f64> {
        self.resumed_to.take()
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// One step slower / faster through [`RATES`], or back to normal (`None`). Returns the speed.
    pub unsafe fn change_rate(&mut self, faster: Option<bool>) -> f64 {
        self.end_frame_step();
        self.rate = step_rate(self.rate, faster);
        self.player.set_rate(self.rate);
        crate::config::save_video_speed(self.rate);
        self.push_osd();
        self.rate
    }

    /// One frame forward / back, ending paused. False if this file can't step back.
    pub unsafe fn frame_step(&mut self, forward: bool) -> bool {
        let mf = matches!(self.player, Player::Mf(_));
        if mf && !forward && self.seek_profile == SeekProfile::Snapping {
            return false;
        }
        self.step_paused.set(true);
        if mf && !forward {
            self.step_back();
            return true;
        }
        // Steps end paused, so a held seek isn't resumed.
        self.settle_preview();
        self.key_seek = None;
        if let Player::Mpv(p) = &self.player {
            p.frame_step(forward);
            return true;
        }
        match &mut self.stepping {
            // Key auto-repeat outruns a slow decoder: queue at most one more frame, so the
            // picture stops as soon as the key is released.
            Some(step) => step.remaining = (step.remaining + 1).min(2),
            None => {
                let muted = self.player.is_muted();
                self.player.set_muted(true);
                self.player.set_current_rate(STEP_RATE);
                self.stepping = Some(Step {
                    from_pts: self.player.presented_pts(),
                    remaining: 1,
                    muted,
                });
                self.player.play();
            }
        }
        true
    }

    /// One frame back on the media engine: an exact seek, which decodes from the preceding key
    /// frame. Held down, it goes through [`KeySeek`] like the arrow keys: auto-repeat would
    /// otherwise restart the seek before it is done, and while seeking the engine still reports
    /// the old position, so the picture would stand still until the key is released.
    unsafe fn step_back(&mut self) {
        self.finish_step();
        let target = (self.key_seek_base() - frame_sec(self.info.frame_rate)).max(0.0);
        self.key_seek_to(target, Landing::FrameBack, false);
    }

    /// Render tick of a forward step: pause once enough new frames were shown.
    unsafe fn advance_step(&mut self) {
        let Some(step) = &mut self.stepping else {
            return;
        };
        if self.player.is_paused() || !self.step_paused.get() {
            // Paused or played by the user (or the end reached) mid-step.
            self.finish_step();
            return;
        }
        let pts = self.player.presented_pts();
        if pts != step.from_pts {
            step.from_pts = pts;
            step.remaining -= 1;
            if step.remaining == 0 {
                self.player.pause();
                self.finish_step();
            }
        }
    }

    /// Restores the speed and sound a forward step changed.
    unsafe fn finish_step(&mut self) {
        if let Some(step) = self.stepping.take() {
            self.player.set_current_rate(self.rate);
            self.player.set_muted(step.muted);
        }
    }

    pub fn transport(&self) -> &dyn Transport {
        self
    }

    /// The file playing.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Chapter starts (seconds) and titles, in order.
    pub fn chapters(&self) -> &[(f64, String)] {
        &self.chapters
    }

    /// The title of the chapter `seconds` falls in, if it has one.
    pub fn chapter_at(&self, seconds: f64) -> Option<&str> {
        self.chapters
            .iter()
            .rev()
            .find(|(start, _)| *start <= seconds)
            .map(|(_, title)| title.as_str())
            .filter(|t| !t.is_empty())
    }

    pub fn audio_tracks(&self) -> &[AudioTrack] {
        &self.audio_tracks
    }

    pub fn subtitle_tracks(&self) -> Vec<SubtitleTrack> {
        match &self.player {
            Player::Mpv(player) => player.subtitle_tracks(),
            Player::Mf(player) => player.subtitle_tracks(),
        }
    }

    pub fn select_subtitle_track(&self, id: Option<i64>) {
        match &self.player {
            Player::Mpv(player) => player.select_subtitle_track(id),
            Player::Mf(player) => player.select_subtitle_track(id),
        }
    }

    pub fn subtitle_button(&self) -> Option<bool> {
        self.subtitle_button
    }

    fn refresh_subtitle_button(&mut self) {
        let tracks = self.subtitle_tracks();
        self.subtitle_button = (!tracks.is_empty()).then(|| tracks.iter().any(|t| t.selected));
    }

    pub fn uses_mpv(&self) -> bool {
        matches!(&self.player, Player::Mpv(_))
    }

    pub fn set_deinterlace(&self, mode: crate::config::Deinterlace) {
        if let Player::Mpv(player) = &self.player {
            player.set_deinterlace(mode);
        }
    }

    /// View-only video rotation (libmpv only); returns the new angle in degrees.
    pub fn rotate_video(&mut self, clockwise: bool) -> Option<i32> {
        let Player::Mpv(player) = &self.player else {
            return None;
        };
        let current = self
            .video_rotate
            .unwrap_or_else(|| player.video_rotation());
        let next = (current + if clockwise { 90 } else { 270 }).rem_euclid(360);
        player.set_video_rotate(Some(next));
        self.video_rotate = Some(next);
        Some(next)
    }

    /// Cycles subtitle tracks (`None` -> first -> ... -> last -> `None`); returns status text.
    pub fn cycle_subtitle_track(&self) -> Option<String> {
        let tracks = self.subtitle_tracks();
        if tracks.is_empty() {
            return None;
        }
        let next_pos = tracks
            .iter()
            .position(|t| t.selected)
            .map_or(Some(0), |idx| (idx + 1 < tracks.len()).then_some(idx + 1));
        match next_pos {
            Some(idx) => {
                let track = &tracks[idx];
                self.select_subtitle_track(Some(track.id));
                Some(format!("{}: {}", tr("Subtitles"), track.label))
            }
            None => {
                self.select_subtitle_track(None);
                Some(format!("{}: {}", tr("Subtitles"), tr("Off")))
            }
        }
    }

    /// Jumps to the previous or next chapter; returns the chapter label on jump.
    pub fn jump_chapter(&mut self, forward: bool) -> Option<String> {
        if self.chapters.is_empty() {
            return None;
        }
        let pos = self.transport().position();
        let target_idx = if forward {
            self.chapters.iter().position(|(t, _)| *t > pos + 0.5)?
        } else {
            let cur = self
                .chapters
                .iter()
                .rposition(|(t, _)| *t <= pos + 0.25)
                .unwrap_or(0);
            if pos - self.chapters[cur].0 > 2.0 || cur == 0 {
                cur
            } else {
                cur - 1
            }
        };
        let (target_sec, title) = (
            self.chapters[target_idx].0,
            self.chapters[target_idx].1.clone(),
        );
        self.cancel_key_seek();
        self.transport().seek(target_sec, false);
        Some(if title.trim().is_empty() {
            format!("{} {}", tr("Chapter"), target_idx + 1)
        } else {
            title
        })
    }

    pub unsafe fn refresh_audio_tracks(&mut self) -> &[AudioTrack] {
        self.audio_tracks = self.player.audio_tracks();
        &self.audio_tracks
    }

    unsafe fn apply_selected_track(&mut self, track: &AudioTrack) {
        if self.audio_tracks.is_empty() {
            self.audio_tracks = self.player.audio_tracks();
        }
        for t in &mut self.audio_tracks {
            t.selected = t.id == track.id;
        }
        self.info.audio_codec = track.codec.clone();
        self.info.audio_bitrate_kbps = track.bitrate_kbps;
        self.info.audio_channels = track.channels;
        self.info.audio_lang = track.language.clone();
    }

    /// Selects audio track `id`; returns status text, or `None` if unavailable or already active.
    pub unsafe fn select_audio_track(&mut self, id: i64) -> Option<String> {
        if self.audio_tracks.iter().any(|t| t.id == id && t.selected) {
            return None;
        }
        let (track, count) = self.player.select_audio_track(id)?;
        self.apply_selected_track(&track);
        Some(track.status_label(count))
    }

    /// Next audio track; the status text to show, or `None` if there is only one.
    pub unsafe fn cycle_audio_track(&mut self) -> Option<String> {
        let (track, count) = self.player.cycle_audio_track()?;
        self.apply_selected_track(&track);
        Some(track.status_label(count))
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// `WM_TIMER` with [`RENDER_TIMER_ID`].
    pub unsafe fn render(&mut self) -> bool {
        let result = self.chapter_probe.as_ref().and_then(ChapterProbe::take);
        let changed = result.is_some();
        if let Some(result) = result {
            self.chapter_probe = None;
            if self.chapters.is_empty() {
                self.chapters = result;
            }
        }
        self.push_osd();
        self.advance_step();
        // Before a held seek ends and playback resumes from where it landed.
        self.check_landing();
        self.advance_key_seek();
        changed
    }

    /// Hands the OSD, with the text for the current position, to the player.
    unsafe fn push_osd(&self) {
        match &self.osd {
            Some(osd) => {
                let position = format_time(self.position());
                let duration = format_time(self.player.duration().max(self.info.duration_sec));
                let text = osd.template.render(|key| match key {
                    "time" => Some(position.clone()),
                    "duration" => Some(duration.clone()),
                    "speed" => Some(crate::osd_template::format_speed(self.rate)),
                    "hwdec" => match &self.player {
                        Player::Mpv(player) => player.decoding_mode(),
                        Player::Mf(_) => None,
                    },
                    "video_bitrate" => Some(
                        osd.fields
                            .get("video_bitrate")
                            .filter(|s| !s.is_empty())
                            .cloned()
                            .or_else(|| match &self.player {
                                Player::Mpv(player) => {
                                    player.live_video_bitrate_kbps().map(|k| k.to_string())
                                }
                                Player::Mf(_) => None,
                            })
                            .unwrap_or_default(),
                    ),
                    "audio_bitrate" => Some(
                        osd.fields
                            .get("audio_bitrate")
                            .filter(|s| !s.is_empty())
                            .cloned()
                            .or_else(|| match &self.player {
                                Player::Mpv(player) => {
                                    player.live_audio_bitrate_kbps().map(|k| k.to_string())
                                }
                                Player::Mf(_) => None,
                            })
                            .unwrap_or_default(),
                    ),
                    _ => osd.fields.get(key).cloned(),
                });
                self.player.render(Some(Osd {
                    text: &text,
                    font: osd.font.0,
                    color: osd.style.color,
                }));
            }
            None => self.player.render(None),
        }
    }

    pub fn is_seeking(&self) -> bool {
        unsafe { self.player.is_seeking() }
    }

    pub unsafe fn restart_timer(&self) {
        SetTimer(Some(self.viewer), RENDER_TIMER_ID, RENDER_INTERVAL_MS, None);
    }

    /// Tags of the current file (read once, then cached).
    pub fn tags(&self) -> Option<Arc<VideoTags>> {
        get_video_tags(&self.path)
    }

    pub fn decoding_mode(&self) -> Option<String> {
        match &self.player {
            Player::Mpv(player) => player.decoding_mode(),
            Player::Mf(_) => None,
        }
    }

    pub fn live_video_bitrate_kbps(&self) -> Option<u32> {
        match &self.player {
            Player::Mpv(player) => player.live_video_bitrate_kbps(),
            Player::Mf(_) => None,
        }
    }

    pub fn live_audio_bitrate_kbps(&self) -> Option<u32> {
        match &self.player {
            Player::Mpv(player) => player.live_audio_bitrate_kbps(),
            Player::Mf(_) => None,
        }
    }

    /// Shows (`Some`) or hides the OSD.
    pub unsafe fn set_osd(&mut self, style: Option<OsdStyle>, text: OsdText) {
        let new = style.map(|style| {
            let template = crate::osd_template::Template::parse(&text.template);
            let fields = text.fields;
            let dpi = crate::image_view::osd_dpi(self.viewer);
            let font = if self
                .osd
                .as_ref()
                .is_some_and(|osd| osd.style == style && osd.dpi == dpi)
            {
                self.osd.take().unwrap().font
            } else {
                crate::image_view::create_osd_font(&style.face, style.size_pt, dpi)
            };
            VideoOsd {
                font,
                style,
                dpi,
                template,
                fields,
            }
        });
        // The render thread draws with the font it was given last: it gets the new one before
        // the old one is deleted.
        let old = std::mem::replace(&mut self.osd, new);
        self.push_osd();
        drop(old);
    }

    /// Stretches the surface over `area` (viewer client coordinates). The engine letterboxes the
    /// frame inside it, so the OSD sits in the corner of the area, on the black bars if any.
    pub unsafe fn layout(&self, area: RECT, floating_bar: bool) {
        let is_mpv = matches!(self.player, Player::Mpv(_));
        let (x, y, w, h) = surface_rect(area, floating_bar, is_mpv);
        let _ = MoveWindow(self.surface.0, x, y, w, h, true);
        self.player.resize(w, h);
        if is_mpv {
            sync_mpv_child_size(self.surface.0, w, h);
        }
        if let Some(player) = self.player.mf() {
            let inset = if floating_bar {
                transport_bar::height(gdi::dpi_scale(self.viewer))
            } else {
                0
            };
            player.set_subtitle_inset(inset);
        }
    }

    /// Cuts a frame step short, paused as it would have ended, and forgets its step-back check:
    /// another kind of seek (or a speed change) takes over.
    unsafe fn end_frame_step(&mut self) {
        if self.step_paused.get() {
            self.player.pause();
        }
        self.finish_step();
        self.back_target = None;
    }

    /// The key frame index, opened on first use (once: a file without one isn't retried).
    fn keyframe_index(&self) -> Option<&KeyframeIndex> {
        self.keyframes
            .get_or_init(|| KeyframeIndex::open(&self.path))
            .as_ref()
    }

    /// Jumps to the next / previous key frame (exact seek, so the frame shows immediately).
    pub unsafe fn seek_keyframe(&mut self, forward: bool) {
        self.end_frame_step();
        self.cancel_key_seek();
        let now = self.player.position();
        let Some(index) = self.keyframe_index() else {
            return;
        };
        let key = if forward {
            index.next_after(now + 0.01)
        } else {
            index.previous_before(now - KEYFRAME_BACK_SLACK_SEC)
        };
        if let Some(key) = key {
            self.engine_seek(key.time, false);
        }
    }

    /// ±`step` s (see [`KeySeek`]). While the key is held, steps continue from the previous target,
    /// not from the position: that lags behind while seeking.
    pub unsafe fn seek_by(&mut self, forward: bool, step: f64) {
        let was_playing = Transport::is_playing(self);
        self.end_frame_step();
        let duration = self.player.duration();
        let target = transport_bar::step_target(self.key_seek_base(), duration, forward, step);
        // The first press seeks exactly; held-down steps go to key frames. Previewed, every step
        // does (see `SeekProfile::Previewed`).
        let previewed = self.seek_profile == SeekProfile::Previewed;
        let (target, landing) = if self.key_seek.is_none() && !previewed {
            (target, Landing::Exact)
        } else {
            match self.keyframe_toward(target, forward, duration) {
                Some(key) if previewed => (key.time, Landing::Preview(key)),
                Some(key) => (key.time, Landing::Exact),
                None => (target, Landing::Approximate),
            }
        };
        self.key_seek_to(target, landing, was_playing);
    }

    /// Where the next step starts: the previous target while a key is held (the position lags
    /// behind while seeking), else the position.
    fn key_seek_base(&self) -> f64 {
        match &self.key_seek {
            Some(s) => s.target,
            None => self.player.position(),
        }
    }

    /// Moves the held-down target, or starts [`KeySeek`] at it, and sends it if the engine is
    /// ready. Held down (and for frame steps and previews, which stand still) the player pauses,
    /// or it would play between the seeks.
    unsafe fn key_seek_to(&mut self, target: f64, landing: Landing, was_playing: bool) {
        let frame_back = matches!(landing, Landing::FrameBack);
        let stands_still = frame_back || matches!(landing, Landing::Preview(_));
        if (stands_still || self.key_seek.is_some()) && self.player.is_playing() {
            self.player.pause();
        }
        match &mut self.key_seek {
            Some(s) => {
                s.target = target;
                s.landing = landing;
                s.at = Instant::now();
                if frame_back {
                    s.was_playing.set(false);
                }
            }
            None => {
                self.key_seek = Some(KeySeek {
                    target,
                    landing,
                    at: Instant::now(),
                    sent: f64::NAN,
                    pts_at_send: None,
                    seek_done: None,
                    was_playing: Cell::new(was_playing),
                })
            }
        }
        self.send_key_seek();
    }

    /// The key frame at or beyond `target` in the direction of travel, for a held arrow key on
    /// the media engine. Its approximate seek lands on the key frame *before* the target, so
    /// with groups of pictures longer than the step the picture alternately stands and jumps;
    /// these targets advance evenly and decode one frame each. mpv picks well itself (`None`).
    fn keyframe_toward(&self, target: f64, forward: bool, duration: f64) -> Option<KeyFrame> {
        self.player.mf()?;
        let index = self.keyframe_index()?;
        if forward {
            // Not into the end margin (see `step_target`): that would end the file.
            index
                .next_after(target - 1e-3)
                .filter(|key| duration <= 0.0 || key.time <= duration - SEEK_END_MARGIN_SEC)
        } else {
            index.previous_before(target + 1e-3)
        }
    }

    /// Ends arrow-key seeking (released, or another kind of seek takes over); playback resumes
    /// if it was on.
    pub fn cancel_key_seek(&mut self) {
        self.settle_preview();
        if let Some(s) = self.key_seek.take() {
            if s.was_playing.get() && !self.player.is_playing() {
                self.player.play();
            }
        }
    }

    /// Hands the arrow-key target to the engine unless it is still busy with the previous seek,
    /// or done but its frame hasn't reached the screen yet: Media Foundation reports a seek done
    /// before the frame arrives, and a new seek would flush it, leaving the picture stuck while
    /// the key is held. A previewed key frame needs no engine and shows at once.
    unsafe fn send_key_seek(&mut self) {
        let Some(s) = &self.key_seek else { return };
        if s.sent == s.target {
            return;
        }
        if let Landing::Preview(key) = &s.landing {
            if self.show_key_frame(key) {
                if let Some(s) = &mut self.key_seek {
                    s.sent = s.target;
                }
                return;
            }
        }
        let Some(s) = &mut self.key_seek else { return };
        if self.player.is_seeking() {
            s.seek_done = None;
            return;
        }
        if !s.sent.is_nan() {
            let done = *s.seek_done.get_or_insert_with(Instant::now);
            if !self.player.shown_since(s.pts_at_send) && done.elapsed() < SEEK_SETTLE {
                return;
            }
        }
        s.pts_at_send = self.player.presented_pts();
        s.seek_done = None;
        s.sent = s.target;
        let (target, landing) = (s.target, &s.landing);
        let approximate = matches!(landing, Landing::Approximate);
        let checked = matches!(landing, Landing::FrameBack);
        self.engine_seek(target, approximate);
        if checked {
            self.back_target = Some(target);
        }
    }

    /// Render tick / seek completed: sends a target that waited for the engine, and ends arrow-key
    /// seeking once the key is released and the last seek is done (a previewed one is the
    /// engine's turn first).
    unsafe fn advance_key_seek(&mut self) {
        let Some(s) = &self.key_seek else { return };
        if s.sent != s.target {
            self.send_key_seek();
        } else if s.at.elapsed() >= KEY_SEEK_QUIET && !self.player.is_seeking() {
            if self.preview.get().is_some() {
                self.settle_preview();
            } else {
                self.cancel_key_seek();
            }
        }
    }

    /// Every engine seek goes through here: it supersedes a preview, and is exact where
    /// approximate ones land far off.
    fn engine_seek(&self, seconds: f64, approximate: bool) {
        self.settle_check.set(None);
        if self.preview.take().is_some() {
            if let Some(player) = self.player.mf() {
                player.end_preview();
            }
        }
        let approximate = approximate && self.seek_profile != SeekProfile::Previewed;
        self.player.seek(seconds, approximate);
    }

    /// Shows `key` decoded, the engine left where it is; false if it can't be decoded.
    fn show_key_frame(&self, key: &KeyFrame) -> bool {
        let (Some(player), Some(index)) = (self.player.mf(), self.keyframe_index()) else {
            return false;
        };
        let Some(picture) = index.picture(key) else {
            return false;
        };
        player.show_picture(picture);
        self.preview.set(Some(key.time));
        true
    }

    /// Brings the engine to the key frame a preview left on screen: the arrow key was released,
    /// a timeline drag was cut short, or something else takes over.
    pub fn settle_preview(&self) {
        if let Some(time) = self.preview.get() {
            self.settle_to(time, time, false);
        }
    }

    /// Seeks the engine to `target` for the key frame at `key`, checking where it lands.
    fn settle_to(&self, key: f64, target: f64, corrected: bool) {
        let pts_before = self.player.presented_pts();
        self.engine_seek(target.max(0.0), false);
        self.settle_check.set(Some(SettleCheck {
            key,
            sent: target,
            pts_before,
            done: None,
            corrected,
        }));
    }

    /// Render tick after settling a preview. A transport stream's source may land after the
    /// place asked for (by up to a second on camcorder files), and the frames it passed over
    /// are lost: an exact seek to the key frame previewed then shows the next one the decoder
    /// can start from. Once a frame is on screen, a seek that came out late is sent once more,
    /// that much earlier.
    fn check_landing(&self) {
        let Some(mut check) = self.settle_check.get() else {
            return;
        };
        if unsafe { self.player.is_seeking() } {
            return;
        }
        let pts = self.player.presented_pts();
        if pts == check.pts_before {
            // It may have landed on the frame already shown.
            let done = *check.done.get_or_insert_with(Instant::now);
            self.settle_check
                .set((done.elapsed() < LANDING_WAIT).then_some(check));
            return;
        }
        self.settle_check.set(None);
        let Some(pts) = pts else { return };
        let late = pts as f64 / 1e7 - check.key;
        if !check.corrected && late > LATE_LANDING_SEC {
            self.settle_to(check.key, check.sent - late, true);
        }
    }

    /// The frame on screen, at its native size.
    pub unsafe fn capture_frame(&self) -> Option<crate::image_cache::DecodedImage> {
        let (width, height, bgra) = self.player.capture_frame()?;
        Some(crate::image_cache::DecodedImage {
            id: crate::image_cache::DecodedImage::next_id(),
            width,
            height,
            full: (width, height),
            bgra,
            is_preview: false,
            pages: 1,
            exif: None,
        })
    }

    /// Magnifies the paused frame at `scale` (of its pixels) over `area`, the surface's place,
    /// keeping the point under `cursor` (viewer client coordinates) in place. False while
    /// playing, or while the frame on screen isn't the player's ([`SeekProfile::Previewed`]).
    pub unsafe fn loupe_begin(&mut self, area: RECT, scale: f32, cursor: (i32, i32)) -> bool {
        if self.is_playing() || self.preview.get().is_some() {
            return false;
        }
        let Some(frame) = self.capture_frame() else {
            return false;
        };
        let view = gdi::size(area);
        let at = (cursor.0 - area.left, cursor.1 - area.top);
        self.loupe = Some(FrameLoupe::begin(frame, view, scale, at));
        let _ = ShowWindow(self.surface.0, SW_HIDE);
        let _ = InvalidateRect(Some(self.viewer), Some(&area), false);
        true
    }

    /// The cursor moved while the loupe is shown.
    pub unsafe fn loupe_follow(&mut self, area: RECT, cursor: (i32, i32)) {
        if let Some(loupe) = &mut self.loupe {
            loupe.follow(gdi::size(area), (cursor.0 - area.left, cursor.1 - area.top));
            let _ = InvalidateRect(Some(self.viewer), Some(&area), false);
            let _ = UpdateWindow(self.viewer);
        }
    }

    /// Back to the player's picture; false if the loupe wasn't shown.
    pub unsafe fn loupe_end(&mut self) -> bool {
        if self.loupe.take().is_none() {
            return false;
        }
        let _ = ShowWindow(self.surface.0, SW_SHOWNA);
        // The media engine presents its frame again (it may not have kept it while hidden).
        let mut rc = RECT::default();
        let _ = GetClientRect(self.surface.0, &mut rc);
        self.player.resize(rc.right, rc.bottom);
        true
    }

    pub fn loupe(&self) -> Option<&FrameLoupe> {
        self.loupe.as_ref()
    }

    /// "1920x1080, 1:23:45"
    pub fn title_info(&self) -> String {
        format!(
            "{}x{}, {}",
            self.info.width,
            self.info.height,
            format_time(self.info.duration_sec)
        )
    }

    pub unsafe fn on_event(&mut self, event: i32, _param1: isize) -> EventEffect {
        if event == MF_MEDIA_ENGINE_EVENT_SEEKED.0 {
            // Checked before the next step goes out; a stale event (another seek already under
            // way) doesn't tell where this one landed.
            if !self.player.is_seeking() {
                if let Some(target) = self.back_target.take() {
                    let off = (self.player.position() - target).abs();
                    if off > 1.5 * frame_sec(self.info.frame_rate) {
                        self.seek_profile = SeekProfile::Snapping;
                    }
                }
            }
            // A target that waited for this seek goes out now rather than on the next tick.
            self.advance_key_seek();
        }
        match event {
            e if e == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0
                || e == MF_MEDIA_ENGINE_EVENT_FORMATCHANGE.0 =>
            {
                let loaded = e == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0;
                if let Some(meta) = self.player.stream_meta().filter(|_| loaded) {
                    self.player.set_frame_rate(meta.frame_rate);
                    self.info = meta;
                }
                if let Some((w, h)) = self.player.native_size() {
                    self.info.width = w;
                    self.info.height = h;
                }
                if loaded {
                    self.error = None;
                    self.loaded = true;
                    self.audio_tracks = self.player.audio_tracks();
                    if let Some(active) = self.audio_tracks.iter().find(|t| t.selected) {
                        self.info.audio_codec = active
                            .codec
                            .clone()
                            .or_else(|| self.info.audio_codec.take());
                        self.info.audio_bitrate_kbps =
                            active.bitrate_kbps.or(self.info.audio_bitrate_kbps);
                        self.info.audio_channels = active.channels.or(self.info.audio_channels);
                        self.info.audio_lang = active
                            .language
                            .clone()
                            .or_else(|| self.info.audio_lang.take());
                    }
                    self.refresh_subtitle_button();
                    if self.chapters.is_empty() {
                        self.chapters = self.player.chapters();
                    }
                    if std::mem::take(&mut self.resume_pending) {
                        let duration = self.player.duration().max(self.info.duration_sec);
                        if let Some(t) = resume_point(&self.path, duration, self.resume_threshold) {
                            self.engine_seek(t, false);
                            self.resumed_to = Some(t);
                        }
                    }
                } else if self.audio_tracks.is_empty() {
                    self.audio_tracks = self.player.audio_tracks();
                }
                EventEffect::Relayout
            }
            crate::media_events::SUBTITLE_TRACKS_CHANGED => {
                self.refresh_subtitle_button();
                EventEffect::RepaintBar
            }
            e if e == MF_MEDIA_ENGINE_EVENT_ENDED.0 && self.player.is_ended() => EventEffect::Ended,
            e if e == MF_MEDIA_ENGINE_EVENT_ERROR.0 => {
                let Some(code) = self.player.error_code() else {
                    return EventEffect::None;
                };
                self.error = Some(engine_error_text(code));
                EventEffect::RepaintBar
            }
            e if is_progress_event(e) => EventEffect::RepaintBar,
            _ => EventEffect::None,
        }
    }
}

/// Optional chapters do not decide whether the file can be played. Read them in the background;
/// the UI polls an owned mailbox and never joins the worker.
type Chapters = Vec<(f64, String)>;
struct ChapterProbe(Arc<Mutex<Option<Chapters>>>);

impl ChapterProbe {
    fn start(path: &Path) -> Option<Self> {
        let path = path.to_path_buf();
        let result = Arc::new(Mutex::new(None));
        let weak = Arc::downgrade(&result);
        std::thread::Builder::new()
            .name("mediares-video-chapters".into())
            .spawn(move || {
                if weak.strong_count() == 0 {
                    return;
                }
                let chapters = file_chapters(&path);
                if let Some(result) = weak.upgrade() {
                    *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(chapters);
                }
            })
            .ok()?;
        Some(Self(result))
    }

    fn take(&self) -> Option<Chapters> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Chapters the container lists (Matroska, MP4 with Nero chapters).
fn file_chapters(path: &Path) -> Vec<(f64, String)> {
    get_video_tags(path).map_or_else(Vec::new, |t| t.chapters.clone())
}

/// Where to continue a video of `duration` seconds, if it was left there and is long enough.
fn resume_point(path: &Path, duration: f64, min_duration: f64) -> Option<f64> {
    (duration >= min_duration)
        .then(|| resume::load(path))
        .flatten()
}

impl Drop for VideoView {
    fn drop(&mut self) {
        self.remember_position();
        unsafe {
            let _ = KillTimer(Some(self.viewer), RENDER_TIMER_ID);
        }
    }
}

/// The player, as seen through arrow-key seeking and frame steps: their pausing and playing
/// don't count and the bar shows the target.
impl Transport for VideoView {
    fn is_playing(&self) -> bool {
        match &self.key_seek {
            Some(s) => s.was_playing.get(),
            None => !self.step_paused.get() && self.player.is_playing(),
        }
    }

    fn play(&self) {
        if let Some(s) = &self.key_seek {
            s.was_playing.set(true);
        }
        self.step_paused.set(false);
        self.player.play()
    }

    fn pause(&self) {
        if let Some(s) = &self.key_seek {
            s.was_playing.set(false);
        }
        self.step_paused.set(false);
        self.player.pause()
    }

    fn position(&self) -> f64 {
        match &self.key_seek {
            Some(s) => s.target,
            None => self.preview.get().unwrap_or_else(|| self.player.position()),
        }
    }

    fn duration(&self) -> f64 {
        self.player.duration()
    }

    /// Approximate seeks come from the timeline being clicked or dragged. Previewed, they show the
    /// key frame at or before `seconds` (mpv's key frame scrubbing); the exact seek on release
    /// brings the engine there.
    fn seek(&self, seconds: f64, approximate: bool) {
        if approximate && self.seek_profile == SeekProfile::Previewed && self.key_seek.is_none() {
            let key = self
                .keyframe_index()
                .and_then(|index| index.previous_before(seconds + 1e-3));
            if key.is_some_and(|key| self.show_key_frame(&key)) {
                return;
            }
        }
        self.engine_seek(seconds, approximate)
    }

    fn volume(&self) -> f64 {
        self.player.volume()
    }

    fn set_volume(&self, volume: f64) {
        self.player.set_volume(volume)
    }

    fn is_muted(&self) -> bool {
        self.player.is_muted()
    }

    fn set_muted(&self, muted: bool) {
        self.player.set_muted(muted)
    }
}

/// Engine events after which the bar shows something new.
pub fn is_progress_event(event: i32) -> bool {
    [
        MF_MEDIA_ENGINE_EVENT_TIMEUPDATE,
        MF_MEDIA_ENGINE_EVENT_PLAY,
        MF_MEDIA_ENGINE_EVENT_PLAYING,
        MF_MEDIA_ENGINE_EVENT_PAUSE,
        MF_MEDIA_ENGINE_EVENT_SEEKED,
        MF_MEDIA_ENGINE_EVENT_DURATIONCHANGE,
        MF_MEDIA_ENGINE_EVENT_VOLUMECHANGE,
    ]
    .iter()
    .any(|x| x.0 == event)
}

pub fn engine_error_text(code: u16) -> String {
    let reason = match code {
        3 => tr("decoding error"),
        4 => tr("format or codec not supported"),
        5 => tr("file is encrypted"),
        _ => tr("playback error"),
    };
    format!(
        "{}: {} ({} {})",
        tr("Cannot play"),
        reason,
        tr("code"),
        code
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_steps_include_175_25_and_30_and_clamp() {
        assert_eq!(step_rate(1.5, Some(true)), 1.75);
        assert_eq!(step_rate(1.75, Some(true)), 2.0);
        assert_eq!(step_rate(2.0, Some(true)), 2.5);
        assert_eq!(step_rate(2.5, Some(true)), 3.0);
        assert_eq!(step_rate(3.0, Some(true)), 3.0);
        assert_eq!(step_rate(0.25, Some(false)), 0.25);
        assert_eq!(step_rate(2.5, Some(false)), 2.0);
        assert_eq!(step_rate(2.5, None), 1.0);
    }
}
