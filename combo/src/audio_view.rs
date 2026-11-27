//! Audio content: album art (embedded, or cover.jpg / folder.jpg next to the file) and tags,
//! painted into the area above the transport bar.
//!
//! Playback is pure Rust ([`AudioPlayer`]); formats symphonia can't decode (WMA, Opus, AC3, and
//! with libmpv APE, WavPack, DSD...) fall back to libmpv if installed, otherwise to the Media
//! Foundation engine with a hidden surface.

use std::path::Path;
use std::sync::{Arc, Mutex};

use mediares_core::audio_tags::{read_tags, AudioTags};
use mediares_core::probe::MediaType;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    DrawTextW, IntersectClipRect, InvalidateRect, RestoreDC, SaveDC, SelectObject,
    DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_EXPANDTABS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HDC, HFONT,
};
use windows::Win32::Media::MediaFoundation::{
    MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::gdi::{self, fill, Font};
use crate::i18n::{self, tr};
use crate::image_cache::{self, DecodeOptions, DecodedImage, BACKGROUND};
use crate::image_view::draw_fitted;
use crate::media_view::EventEffect;
use crate::osd_template;
use crate::playback_audio::AudioPlayer;
use crate::playback_mpv::{self, MpvPlayer};
use crate::playback_video::VideoPlayer;
use crate::transport_bar::{self, format_time, Transport};
use crate::video_view::{engine_error_text, is_progress_event, Surface};

/// Viewer timer that refreshes the bar and notices the end of the track.
pub const PROGRESS_TIMER_ID: usize = 0x4D53;
const PROGRESS_INTERVAL_MS: u32 = 200;
/// The next file of the queue is decoded ahead this long before the end (gapless playback).
const PRELOAD_BEFORE_END_SEC: f64 = 4.0;

/// Picture files used as album art when the track has none embedded, in order of preference.
const COVER_STEMS: &[&str] = &["cover", "folder", "front", "albumart", "album"];
const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp"];

const TITLE_COLOR: u32 = 0x00F0F0F0;
const TEXT_COLOR: u32 = 0x00C8C8C8;
const DIM_COLOR: u32 = 0x00909090;
const PLACEHOLDER: u32 = 0x00282828;

enum Backend {
    Native(AudioPlayer),
    Mpv(MpvPlayer),
    /// Field order matters: the engine shuts down before its surface is destroyed.
    Engine {
        player: VideoPlayer,
        _surface: Surface,
        duration: f64,
    },
}

impl Backend {
    /// The pure-Rust player first, then libmpv or Media Foundation for what it can't decode.
    unsafe fn create(viewer: HWND, path: &Path) -> Option<Self> {
        if let Some(mut player) = AudioPlayer::new() {
            transport_bar::restore_audio_level(&player);
            if player.open(path) {
                return Some(Backend::Native(player));
            }
        }
        Self::fallback(viewer, path)
    }

    /// libmpv, else Media Foundation: for what the pure-Rust player can't decode.
    unsafe fn fallback(viewer: HWND, path: &Path) -> Option<Self> {
        if playback_mpv::available() {
            let player = MpvPlayer::new_audio(viewer)?;
            transport_bar::restore_audio_level(&player);
            return player.open(path).then_some(Backend::Mpv(player));
        }
        // Validate the current source; a disk-cache hit can outlive access or codec changes.
        let duration = mediares_core::mf_audio::probe_audio_meta(path)?.duration_sec;
        let surface = Surface::new(viewer, false)?;
        let player = VideoPlayer::new(surface.0, viewer).ok()?;
        transport_bar::restore_audio_level(&player);
        player.open(path, false).ok()?;
        Some(Backend::Engine {
            player,
            _surface: surface,
            duration,
        })
    }

    fn transport(&self) -> &dyn Transport {
        match self {
            Backend::Native(p) => p,
            Backend::Mpv(p) => p,
            Backend::Engine { player, .. } => player,
        }
    }
}

struct Fonts {
    dpi_key: i32,
    title: Font,
    text: Font,
    small: Font,
    note: Font,
    lyrics: Font,
}

/// The song text shown in place of the album art.
#[derive(Default)]
struct LyricsBox {
    /// Where it was last painted (client coordinates); empty while the art is shown.
    rect: RECT,
    /// Height of the whole text at that width; more than the box: it scrolls.
    text_height: i32,
    /// Height the text has inside the box (without the padding).
    room: i32,
    /// Scrolled by the wheel: stays put until the next track. Otherwise it follows the playback.
    manual: Option<i32>,
    /// The offset last painted, to repaint only when it moved.
    painted: i32,
}

/// Room above and below the text inside its box, at 96 DPI.
const LYRICS_PADDING: f32 = 16.0;
/// Share of the track at its start and at its end while the text doesn't scroll.
const LYRICS_HOLD: f64 = 0.1;

pub struct AudioView {
    backend: Backend,
    viewer: HWND,
    pub tags: AudioTags,
    file_stem: String,
    /// "MP3", "FLAC"...
    format: String,
    cover: Option<Arc<DecodedImage>>,
    metadata: Option<MetadataTask>,
    error: Option<String>,
    end_reported: bool,
    fonts: Option<Fonts>,
    /// Apply the tracks' ReplayGain.
    replay_gain: bool,
    /// The next file was asked for (once per track).
    preload_asked: bool,
    /// Y: the song text in place of the album art; kept for the next tracks.
    show_lyrics: bool,
    lyrics_box: LyricsBox,
}

impl AudioView {
    pub fn take_events(&self, token: usize) -> Vec<crate::media_events::Event> {
        match &self.backend {
            Backend::Native(_) => Vec::new(),
            Backend::Mpv(p) => p.take_events(token),
            Backend::Engine { player, .. } => player.take_events(token),
        }
    }
    /// Starts playing `path`; `None` if neither decoder can play it.
    pub unsafe fn new(viewer: HWND, path: &Path, replay_gain: bool) -> Option<Self> {
        let backend = Backend::create(viewer, path)?;
        SetTimer(Some(viewer), PROGRESS_TIMER_ID, PROGRESS_INTERVAL_MS, None);
        let mut view = Self {
            backend,
            viewer,
            tags: AudioTags::default(),
            file_stem: String::new(),
            format: String::new(),
            cover: None,
            metadata: None,
            error: None,
            end_reported: false,
            fonts: None,
            replay_gain,
            preload_asked: false,
            show_lyrics: false,
            lyrics_box: LyricsBox::default(),
        };
        view.load_meta(path);
        Some(view)
    }

    pub unsafe fn restart_timer(&self) {
        SetTimer(
            Some(self.viewer),
            PROGRESS_TIMER_ID,
            PROGRESS_INTERVAL_MS,
            None,
        );
    }

    /// Switches to another file, reusing the output device when possible.
    pub unsafe fn open(&mut self, path: &Path, replay_gain: bool) -> bool {
        self.replay_gain = replay_gain;
        if let Backend::Native(player) = &mut self.backend {
            if !player.open(path) {
                let Some(backend) = Backend::fallback(self.viewer, path) else {
                    return false;
                };
                self.backend = backend;
            }
        } else {
            let Some(backend) = Backend::create(self.viewer, path) else {
                return false;
            };
            self.backend = backend;
        }
        self.load_meta(path);
        true
    }

    fn load_meta(&mut self, path: &Path) {
        // ReplayGain is applied immediately when tags are already cached in RAM; otherwise
        // MetadataTask loads tags, ReplayGain, and cover art off the UI thread.
        self.tags = if self.replay_gain && mediares_core::cache::is_tags_cached(path) {
            mediares_core::cache::get_tags(path).map_or_else(AudioTags::default, |t| (*t).clone())
        } else {
            AudioTags::default()
        };
        self.cover = None;
        self.metadata = MetadataTask::start(path);
        self.file_stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.format = path
            .extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .unwrap_or_default();
        self.error = None;
        self.end_reported = false;
        self.preload_asked = false;
        self.lyrics_box = LyricsBox::default();
        self.apply_replay_gain();
    }

    /// The ReplayGain setting changed: the track playing follows it.
    pub fn set_replay_gain(&mut self, on: bool) {
        if self.replay_gain != on {
            self.replay_gain = on;
            self.apply_replay_gain();
        }
    }

    /// The track's ReplayGain (or none) for the player.
    fn apply_replay_gain(&self) {
        match &self.backend {
            Backend::Native(player) => {
                let factor = self.tags.replay_gain_factor().filter(|_| self.replay_gain);
                player.set_track_gain(factor.unwrap_or(1.0));
            }
            Backend::Mpv(player) => player.set_replay_gain(self.replay_gain),
            Backend::Engine { .. } => {}
        }
    }

    pub fn cancel_preload(&mut self) -> bool {
        let cancelled = match &mut self.backend {
            Backend::Native(p) => p.cancel_preload(),
            _ => true,
        };
        if cancelled {
            self.preload_asked = false;
        }
        cancelled
    }

    /// Decodes `path`, the next file of the queue, ahead so it follows without a gap. False if
    /// the player can't (another sample rate, or not the built-in decoder).
    pub fn preload(&mut self, path: &Path) -> bool {
        let Backend::Native(player) = &mut self.backend else {
            return false;
        };
        let gain = self
            .replay_gain
            .then(|| read_tags(path, false)?.replay_gain_factor())
            .flatten();
        player.preload(path, gain.unwrap_or(1.0))
    }

    pub fn transport(&self) -> &dyn Transport {
        self.backend.transport()
    }

    /// Duration from the tags (or Media Foundation's probe), while the player doesn't know it.
    pub fn known_duration(&self) -> f64 {
        match &self.backend {
            Backend::Engine { duration, .. } => duration.max(self.tags.duration_sec),
            Backend::Native(_) | Backend::Mpv(_) => self.tags.duration_sec,
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// "FLAC, 1411 кбит/с, 3:45"
    pub fn title_info(&self) -> String {
        let mut parts = vec![self.format.clone()];
        if let Some(kbps) = self.tags.bitrate_kbps {
            parts.push(format!("{} {}", kbps, tr("kbps")));
        }
        parts.push(format_time(
            self.transport().duration().max(self.known_duration()),
        ));
        parts.join(", ")
    }

    /// The album art shown (embedded or from the folder).
    pub fn cover(&self) -> Option<Arc<DecodedImage>> {
        self.cover.clone()
    }

    /// "Artist — Title" for the window caption, if tagged.
    pub fn display_title(&self) -> Option<String> {
        self.tags.display_title()
    }

    /// `WM_TIMER` with [`PROGRESS_TIMER_ID`].
    pub fn on_tick(&mut self) -> EventEffect {
        if let Some((mut tags, cover)) = self.metadata.as_ref().and_then(MetadataTask::take) {
            if let Backend::Mpv(player) = &self.backend {
                player.fill_tags(&mut tags);
            }
            self.tags = tags;
            self.cover = cover;
            self.metadata = None;
            self.apply_replay_gain();
            return EventEffect::Relayout;
        }
        self.follow_playback();
        let Backend::Native(player) = &self.backend else {
            return EventEffect::None;
        };
        let ended = player.is_ended();
        if !ended {
            self.end_reported = false;
        } else if !self.end_reported {
            self.end_reported = true;
            return EventEffect::Ended;
        }
        let left = player.duration() - player.position();
        if !self.preload_asked
            && player.is_playing()
            && player.duration() > 0.0
            && left < PRELOAD_BEFORE_END_SEC
        {
            self.preload_asked = true;
            return EventEffect::PreloadNext;
        }
        if player.is_playing() {
            EventEffect::RepaintBar
        } else {
            EventEffect::None
        }
    }

    /// Media Foundation events (engine and libmpv backends).
    pub fn on_event(&mut self, event: i32, _param1: isize) -> EventEffect {
        let error_code = match &self.backend {
            Backend::Native(_) => return EventEffect::None,
            Backend::Mpv(player) => player.error_code(),
            Backend::Engine { player, .. } => unsafe { player.error_code() },
        };
        match event {
            e if e == MF_MEDIA_ENGINE_EVENT_ENDED.0 => {
                let ended = match &self.backend {
                    Backend::Native(p) => p.is_ended(),
                    Backend::Mpv(p) => p.is_ended(),
                    Backend::Engine { player, .. } => player.is_ended(),
                };
                if ended {
                    EventEffect::Ended
                } else {
                    EventEffect::None
                }
            }
            e if e == MF_MEDIA_ENGINE_EVENT_ERROR.0 => {
                let Some(code) = error_code else {
                    return EventEffect::None;
                };
                self.error = Some(engine_error_text(code));
                EventEffect::RepaintBar
            }
            // The caption shows the duration.
            e if e == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 => {
                self.error = None;
                if let Backend::Mpv(player) = &self.backend {
                    player.fill_tags(&mut self.tags);
                }
                EventEffect::Relayout
            }
            e if is_progress_event(e) => {
                self.follow_playback();
                EventEffect::RepaintBar
            }
            _ => EventEffect::None,
        }
    }

    fn fonts(&mut self, scale: f32) -> &Fonts {
        let key = (scale * 100.0).round() as i32;
        if self.fonts.as_ref().is_none_or(|f| f.dpi_key != key) {
            let px = |pt: f32| -(pt * scale).round() as i32;
            self.fonts = Some(unsafe {
                Fonts {
                    dpi_key: key,
                    title: gdi::create_font("Segoe UI Semibold", px(24.0), false),
                    text: gdi::create_font("Segoe UI", px(17.0), false),
                    small: gdi::create_font("Segoe UI", px(13.0), false),
                    note: gdi::create_font("Segoe UI Symbol", px(96.0), false),
                    lyrics: gdi::create_font("Segoe UI", px(15.0), false),
                }
            });
        }
        self.fonts.as_ref().expect("just created")
    }

    /// Paints art and tags into `area`: side by side in a wide window, stacked in a tall one.
    pub unsafe fn paint(&mut self, dc: HDC, area: RECT, scale: f32, smooth: bool) {
        fill(dc, area, BACKGROUND);
        let s = |v: f32| (v * scale).round() as i32;
        let m = s(24.0);
        let inner = RECT {
            left: area.left + m,
            top: area.top + m,
            right: area.right - m,
            bottom: area.bottom - m,
        };
        let (w, h) = (inner.right - inner.left, inner.bottom - inner.top);
        if w < s(40.0) || h < s(20.0) {
            return;
        }

        let lines = self.text_lines();
        let cover = self.cover.clone();
        let fonts = self.fonts(scale);
        let (title_font, text_font, small_font, note_font, lyrics_font) = (
            fonts.title.0,
            fonts.text.0,
            fonts.small.0,
            fonts.note.0,
            fonts.lyrics.0,
        );
        let line_h = |kind: LineKind| match kind {
            LineKind::Title => s(34.0),
            LineKind::Text => s(26.0),
            LineKind::Small => s(22.0),
        };
        let text_h: i32 = lines.iter().map(|(_, k)| line_h(*k)).sum();
        let gap = s(24.0);

        let wide = w as f32 > h as f32 * 1.4;
        let (art, text_rect, align) = if wide {
            let side = h.min(w * 2 / 5);
            // Lines of a song text want more width than a square gives.
            let width = if self.shown_lyrics().is_some() {
                side.max(w / 2)
            } else {
                side
            };
            let art = RECT {
                left: inner.left,
                top: inner.top + (h - side) / 2,
                right: inner.left + width,
                bottom: inner.top + (h - side) / 2 + side,
            };
            let top = inner.top + (h - text_h).max(0) / 2;
            (
                art,
                RECT {
                    left: art.right + gap,
                    top,
                    right: inner.right,
                    bottom: top + text_h,
                },
                DT_LEFT,
            )
        } else {
            let side = w.min(h - text_h - gap).max(0);
            let side = if side < s(64.0) { 0 } else { side };
            let block = side + if side > 0 { gap } else { 0 } + text_h;
            let top = inner.top + (h - block).max(0) / 2;
            let left = inner.left + (w - side) / 2;
            let art = RECT {
                left,
                top,
                right: left + side,
                bottom: top + side,
            };
            let text_top = art.bottom + if side > 0 { gap } else { 0 };
            (
                art,
                RECT {
                    left: inner.left,
                    top: text_top,
                    right: inner.right,
                    bottom: text_top + text_h,
                },
                DT_CENTER,
            )
        };

        let lyrics = self.shown_lyrics().map(str::to_owned);
        self.lyrics_box.rect = RECT::default();
        if let (Some(lyrics), true) = (&lyrics, art.right > art.left) {
            self.paint_lyrics(dc, art, lyrics, lyrics_font, s(LYRICS_PADDING));
        } else if art.right > art.left {
            match &cover {
                Some(img) => draw_fitted(dc, img, art, smooth),
                None => {
                    fill(dc, art, PLACEHOLDER);
                    text(dc, art, "♫", note_font, DIM_COLOR, DT_CENTER);
                }
            }
        }

        let mut y = text_rect.top;
        for (line, kind) in &lines {
            let (font, color) = match kind {
                LineKind::Title => (title_font, TITLE_COLOR),
                LineKind::Text => (text_font, TEXT_COLOR),
                LineKind::Small => (small_font, DIM_COLOR),
            };
            let r = RECT {
                left: text_rect.left,
                top: y,
                right: text_rect.right,
                bottom: y + line_h(*kind),
            };
            text(dc, r, line, font, color, align);
            y = r.bottom;
        }
    }

    fn text_lines(&self) -> Vec<(String, LineKind)> {
        let t = &self.tags;
        let mut lines = vec![(
            t.title.clone().unwrap_or_else(|| self.file_stem.clone()),
            LineKind::Title,
        )];
        if let Some(artist) = t.any_artist() {
            lines.push((artist.to_string(), LineKind::Text));
        }
        let album = match (&t.album, t.year) {
            (Some(a), Some(y)) => Some(format!("{} ({})", a, y)),
            (Some(a), None) => Some(a.clone()),
            (None, Some(y)) => Some(y.to_string()),
            (None, None) => None,
        };
        if let Some(album) = album {
            lines.push((album, LineKind::Text));
        }
        let format = [self.format.clone(), format_line(t)]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push((format, LineKind::Small));
        if t.lyrics.is_some() {
            let hint = if self.show_lyrics {
                tr("Album art: Y")
            } else {
                tr("Lyrics: Y")
            };
            lines.push((hint.to_string(), LineKind::Small));
        }
        lines
    }

    /// Y: the song text in place of the album art and back. False if the tags hold no text.
    pub fn toggle_lyrics(&mut self) -> bool {
        if self.tags.lyrics.is_none() {
            return false;
        }
        self.show_lyrics = !self.show_lyrics;
        true
    }

    /// The song text, while it is shown in place of the album art.
    fn shown_lyrics(&self) -> Option<&str> {
        self.tags.lyrics.as_deref().filter(|_| self.show_lyrics)
    }

    /// The text box in the art's square `art`; scrolled to the playback position (or the wheel's).
    unsafe fn paint_lyrics(&mut self, dc: HDC, art: RECT, lyrics: &str, font: HFONT, pad: i32) {
        fill(dc, art, PLACEHOLDER);
        let inner = RECT {
            left: art.left + pad,
            top: art.top + pad,
            right: art.right - pad,
            bottom: art.bottom - pad,
        };
        if inner.right <= inner.left || inner.bottom <= inner.top {
            return;
        }
        let flags = DT_CENTER | DT_WORDBREAK | DT_NOPREFIX | DT_EXPANDTABS;
        let mut wide: Vec<u16> = lyrics.encode_utf16().collect();
        let mut measured = inner;
        let old = SelectObject(dc, font.into());
        DrawTextW(dc, &mut wide, &mut measured, flags | DT_CALCRECT);
        SelectObject(dc, old);
        let text_height = measured.bottom - measured.top;
        let room = inner.bottom - inner.top;

        let lb = &mut self.lyrics_box;
        lb.rect = art;
        lb.text_height = text_height;
        lb.room = room;
        let offset = self.lyrics_offset();
        self.lyrics_box.painted = offset;
        // Short texts sit in the middle of the box.
        let top = if text_height < room {
            inner.top + (room - text_height) / 2
        } else {
            inner.top - offset
        };
        let r = RECT {
            top,
            bottom: top + text_height,
            ..inner
        };
        let saved = SaveDC(dc);
        IntersectClipRect(dc, inner.left, inner.top, inner.right, inner.bottom);
        gdi::text(dc, r, lyrics, Some(font), TEXT_COLOR, flags);
        let _ = RestoreDC(dc, saved);
    }

    /// How far the text can scroll: its height beyond the box.
    fn lyrics_offset_limit(&self) -> i32 {
        let lb = &self.lyrics_box;
        (lb.text_height - lb.room).max(0)
    }

    /// How far the text is scrolled: the wheel's choice, else in step with the playback.
    fn lyrics_offset(&self) -> i32 {
        let limit = self.lyrics_offset_limit();
        if let Some(manual) = self.lyrics_box.manual {
            return manual.clamp(0, limit);
        }
        let transport = self.transport();
        let duration = transport.duration().max(self.known_duration());
        if limit == 0 || duration <= 0.0 {
            return 0;
        }
        // The first screen stays for the intro, the last one for the outro.
        let progress = (transport.position() / duration - LYRICS_HOLD) / (1.0 - 2.0 * LYRICS_HOLD);
        let progress = progress.clamp(0.0, 1.0);
        (f64::from(limit) * progress).round() as i32
    }

    /// Repaints the text box once the playback has moved the text by a pixel.
    fn follow_playback(&self) {
        let lb = &self.lyrics_box;
        if lb.rect.right <= lb.rect.left || lb.manual.is_some() {
            return;
        }
        if self.lyrics_offset() != lb.painted {
            unsafe {
                let _ = InvalidateRect(Some(self.viewer), Some(&lb.rect), false);
            }
        }
    }

    /// The wheel over the text box scrolls it (`delta` as `WM_MOUSEWHEEL` gives it). False if the
    /// point isn't over a text that scrolls: the wheel then does what it does elsewhere.
    pub fn scroll_lyrics(&mut self, x: i32, y: i32, delta: i16) -> bool {
        let r = self.lyrics_box.rect;
        let over = x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if !over || self.lyrics_offset_limit() == 0 {
            return false;
        }
        let current = self.lyrics_offset();
        // A notch scrolls a sixth of the box.
        let step = -i32::from(delta) * (self.lyrics_box.room / 6).max(1) / 120;
        self.lyrics_box.manual = Some((current + step).clamp(0, self.lyrics_offset_limit()));
        unsafe {
            let _ = InvalidateRect(Some(self.viewer), Some(&r), false);
        }
        true
    }
}

type Metadata = (AudioTags, Option<Arc<DecodedImage>>);
struct MetadataTask(Arc<Mutex<Option<Metadata>>>);

impl MetadataTask {
    fn start(path: &Path) -> Option<Self> {
        let result = Arc::new(Mutex::new(None));
        let weak = Arc::downgrade(&result);
        let path = path.to_path_buf();
        std::thread::Builder::new()
            .name("mediares-audio-metadata".into())
            .spawn(move || {
                if weak.strong_count() == 0 {
                    return;
                }
                let _com = mediares_core::mf_init::ComScope::new();
                let mut tags = read_tags(&path, true).unwrap_or_default();
                let cover = tags
                    .cover
                    .take()
                    .and_then(|bytes| image_cache::decode_picture(&bytes))
                    .map(Arc::new)
                    .or_else(|| folder_cover(&path));
                if let Some(result) = weak.upgrade() {
                    *result.lock().unwrap_or_else(|e| e.into_inner()) = Some((tags, cover));
                }
            })
            .ok()?;
        Some(Self(result))
    }

    fn take(&self) -> Option<Metadata> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl Drop for AudioView {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.viewer), PROGRESS_TIMER_ID);
        }
    }
}

#[derive(Clone, Copy)]
enum LineKind {
    Title,
    Text,
    Small,
}

/// cover.jpg, folder.jpg... in the track's folder.
pub fn folder_cover(track: &Path) -> Option<Arc<DecodedImage>> {
    let entries = std::fs::read_dir(track.parent()?).ok()?;
    let rank = |p: &Path| -> Option<usize> {
        let stem = p.file_stem()?.to_str()?.to_ascii_lowercase();
        let ext = p.extension()?.to_str()?.to_ascii_lowercase();
        if !COVER_EXTS.contains(&ext.as_str()) {
            return None;
        }
        COVER_STEMS.iter().position(|s| *s == stem)
    };
    let best = entries
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| Some((rank(&p)?, p)))
        .min_by_key(|(r, _)| *r)?;
    image_cache::load(
        &best.1,
        MediaType::StandardImage,
        DecodeOptions {
            auto_rotate: false,
            background: BACKGROUND,
            // Scans of several thousand pixels are reduced while decoding, like embedded art.
            fit: Some((image_cache::PICTURE_SIDE, image_cache::PICTURE_SIDE)),
            page: 0,
        },
    )
}

unsafe fn text(dc: HDC, r: RECT, s: &str, font: HFONT, color: u32, align: DRAW_TEXT_FORMAT) {
    let flags = align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
    gdi::text(dc, r, s, Some(font), color, flags);
}

/// e.g. "44,1 кГц · 16 бит · стерео · 320 кбит/с".
fn format_line(t: &AudioTags) -> String {
    let mut parts = Vec::new();
    if let Some(rate) = t.sample_rate {
        let khz = if rate % 1000 == 0 {
            (rate / 1000).to_string()
        } else {
            i18n::decimal(format!("{:.1}", rate as f64 / 1000.0))
        };
        parts.push(format!("{} {}", khz, tr("kHz")));
    }
    if let Some(bits) = t.bit_depth {
        parts.push(format!("{} {}", bits, tr("bit")));
    }
    if let Some(ch) = t.channels {
        parts.push(match ch {
            1 | 2 => osd_template::channels(ch.into()),
            n => format!("{} {}", n, tr("ch")),
        });
    }
    if let Some(kbps) = t.bitrate_kbps {
        parts.push(format!("{} {}", kbps, tr("kbps")));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_format_line() {
        let t = AudioTags {
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            bitrate_kbps: Some(1411),
            ..Default::default()
        };
        assert_eq!(format_line(&t), "44,1 кГц · 16 бит · стерео · 1411 кбит/с");
        let t = AudioTags {
            sample_rate: Some(48000),
            ..Default::default()
        };
        assert_eq!(format_line(&t), "48 кГц");
    }
}
