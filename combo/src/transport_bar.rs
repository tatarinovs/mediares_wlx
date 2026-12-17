//! Transport bar: previous / play-pause / next, time, seekable timeline, mute and volume.
//!
//! Layout, GDI painting and hit-testing work over a plain [`BarState`]; [`BarControl`] turns
//! mouse input into calls on any [`Transport`] (the video engine or the audio player).

use std::sync::Mutex;
use std::time::Duration;

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    IntersectClipRect, RestoreDC, SaveDC, SelectObject, DRAW_TEXT_FORMAT, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HDC, HFONT,
};

use crate::gdi::{self, contains, fill, polygon};

const BAR_HEIGHT: f32 = 40.0;
pub const BG: u32 = 0x00202020;
const TRACK: u32 = 0x00505050;
const FILL: u32 = 0x00FFCC80; // COLORREF is BGR: a light blue
pub const ICON: u32 = 0x00E8E8E8;
const TEXT: u32 = 0x00D0D0D0;
const ERROR_TEXT: u32 = 0x006060FF;
/// Slider label over the filled part (the light [`FILL`]).
const TEXT_ON_FILL: u32 = 0x00202020;
const ERROR_ON_FILL: u32 = 0x000000A0;
/// The ends of an A-B loop (orange).
const LOOP_MARK: u32 = 0x0000A5FF;
/// Height of the slider strips, which hold their label inside.
const STRIP_HEIGHT: f32 = 18.0;
/// Up / Down step for audio, which has no key frames.
pub const FINE_STEP_SEC: f64 = 1.0;
pub const SEEK_END_MARGIN_SEC: f64 = 1.0;
/// Key auto-repeat of the arrow-key step is cut down to one step per this interval.
pub const SEEK_REPEAT_INTERVAL: Duration = Duration::from_millis(80);
const VOLUME_STEP: f64 = 0.05;

/// Volume and mute survive switching between files and between audio and video; the volume
/// also survives restarting TC (mute doesn't, so a new session never starts silent).
struct AudioLevel {
    volume: f64,
    muted: bool,
    /// Volume changed since it was last written to the INI.
    dirty: bool,
}

/// `None` until the saved volume is first needed.
static AUDIO_LEVEL: Mutex<Option<AudioLevel>> = Mutex::new(None);

fn with_audio_level<R>(f: impl FnOnce(&mut AudioLevel) -> R) -> R {
    let mut level = AUDIO_LEVEL.lock().unwrap_or_else(|e| e.into_inner());
    f(level.get_or_insert_with(|| AudioLevel {
        volume: crate::config::load_volume(),
        muted: false,
        dirty: false,
    }))
}

/// Writes the volume to the INI if it changed; called when the viewer window closes.
pub fn save_audio_level() {
    let volume = with_audio_level(|l| std::mem::take(&mut l.dirty).then_some(l.volume));
    if let Some(volume) = volume {
        crate::config::save_volume(volume);
    }
}

/// `None` until the saved time counter mode is first needed.
static TIME_REMAINING: Mutex<Option<bool>> = Mutex::new(None);

pub fn time_remaining() -> bool {
    let mut mode = TIME_REMAINING.lock().unwrap_or_else(|e| e.into_inner());
    *mode.get_or_insert_with(crate::config::load_time_remaining)
}

fn toggle_time_remaining() -> bool {
    let next = {
        let mut mode = TIME_REMAINING.lock().unwrap_or_else(|e| e.into_inner());
        let current = *mode.get_or_insert_with(crate::config::load_time_remaining);
        let next = !current;
        *mode = Some(next);
        next
    };
    crate::config::save_time_remaining(next);
    next
}

/// Playback controls shared by the video engine and the audio player.
pub trait Transport {
    fn is_playing(&self) -> bool;
    /// Starts or resumes playback (from the start once the end was reached).
    fn play(&self);
    fn pause(&self);
    /// Position in seconds.
    fn position(&self) -> f64;
    /// Duration in seconds (0 while unknown).
    fn duration(&self) -> f64;
    /// `approximate` seeks may snap to a nearby key frame — fast enough for scrubbing.
    fn seek(&self, seconds: f64, approximate: bool);
    fn volume(&self) -> f64;
    fn set_volume(&self, volume: f64);
    fn is_muted(&self) -> bool;
    fn set_muted(&self, muted: bool);

    fn toggle_play(&self) {
        if self.is_playing() {
            self.pause()
        } else {
            self.play()
        }
    }
}

/// Applies the remembered volume / mute to a freshly created player.
pub fn restore_audio_level(t: &dyn Transport) {
    let (volume, muted) = with_audio_level(|l| (l.volume, l.muted));
    t.set_volume(volume);
    t.set_muted(muted);
}

fn remember_audio_level(t: &dyn Transport) {
    let (volume, muted) = (t.volume(), t.is_muted());
    with_audio_level(|l| {
        l.dirty |= l.volume != volume;
        l.volume = volume;
        l.muted = muted;
    });
}

pub fn set_volume(t: &dyn Transport, volume: f64) {
    t.set_volume(volume.clamp(0.0, 1.0));
    if volume > 0.0 {
        t.set_muted(false);
    }
    remember_audio_level(t);
}

pub fn change_volume(t: &dyn Transport, up: bool) {
    set_volume(t, t.volume() + if up { VOLUME_STEP } else { -VOLUME_STEP });
}

pub fn toggle_mute(t: &dyn Transport) {
    t.set_muted(!t.is_muted());
    remember_audio_level(t);
}

/// A seek target within the stream; `duration` 0 (unknown, e.g. a file without an index) leaves
/// it unbounded rather than sending every seek to the start.
pub fn clamp_to_duration(seconds: f64, duration: f64) -> f64 {
    if duration > 0.0 {
        seconds.clamp(0.0, duration)
    } else {
        seconds.max(0.0)
    }
}

/// `base` ± `step` s, kept within the stream (`duration` 0 = unknown). Stepping forward stops
/// [`SEEK_END_MARGIN_SEC`] short of the end: reaching it would end the file and let the play queue
/// move on to the next one while the key is still held.
pub fn step_target(base: f64, duration: f64, forward: bool, step: f64) -> f64 {
    if !forward {
        return (base - step).max(0.0);
    }
    let target = base + step;
    if duration > 0.0 {
        // Never backwards when already inside the margin.
        target.min((duration - SEEK_END_MARGIN_SEC).max(base))
    } else {
        target
    }
}

/// ±`step` s. For a player whose position follows a seek at once (audio; video has its own).
pub fn seek_by(t: &dyn Transport, forward: bool, step: f64) {
    let base = t.position();
    let target = step_target(base, t.duration(), forward, step);
    // Already at the start / end: seeking there again would only restart the seek.
    if target != base {
        t.seek(target, false);
    }
}

pub fn bar_state(t: &dyn Transport, known_duration: f64) -> BarState {
    BarState {
        playing: t.is_playing(),
        position: t.position(),
        duration: t.duration().max(known_duration),
        volume: t.volume(),
        muted: t.is_muted(),
        remaining: time_remaining(),
    }
}

/// What is marked along the timeline, in seconds.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Marks {
    /// Chapter starts (the first one, at 0, isn't drawn).
    pub chapters: Vec<f64>,
    /// Ends of the A-B loop set so far.
    pub loop_a: Option<f64>,
    pub loop_b: Option<f64>,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct BarState {
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub muted: bool,
    pub remaining: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub bar: RECT,
    /// Empty when there is nothing to skip to.
    pub prev: RECT,
    pub play: RECT,
    pub next: RECT,
    pub time: RECT,
    pub timeline: RECT,
    /// Empty unless the current video has multiple audio tracks.
    pub audio_track: RECT,
    /// Empty when there are no subtitle tracks or the window is too narrow.
    pub subtitle_track: RECT,
    pub speaker: RECT,
    pub volume: RECT,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Prev,
    Play,
    Next,
    Time,
    /// Fraction of the duration under the cursor (0..=1).
    Timeline(f64),
    AudioTrack,
    SubtitleTrack,
    Speaker,
    /// Volume under the cursor (0..=1).
    Volume(f64),
    Bar,
    Outside,
}

pub fn height(dpi_scale: f32) -> i32 {
    (BAR_HEIGHT * dpi_scale).round() as i32
}

/// Bar along the bottom of a `width` x `height` client area; `skip` adds previous/next buttons;
/// Track selectors sit next to the speaker button.
pub fn layout(
    width: i32,
    height_px: i32,
    dpi_scale: f32,
    skip: bool,
    audio_track: bool,
    subtitle_track: bool,
) -> Layout {
    let s = |v: f32| (v * dpi_scale).round() as i32;
    let bar_h = height(dpi_scale);
    let top = height_px - bar_h;
    let bar = RECT {
        left: 0,
        top,
        right: width,
        bottom: height_px,
    };
    let row = |left: i32, right: i32| RECT {
        left,
        top,
        right,
        bottom: height_px,
    };

    let button = |left: i32, on: bool| {
        if on {
            row(left, left + bar_h)
        } else {
            row(left, left)
        }
    };
    let prev = button(s(4.0), skip);
    let play = button(prev.right, true);
    let next = button(play.right, skip);
    let time = row(next.right + s(4.0), next.right + s(4.0) + s(120.0));
    let volume_right = (width - s(12.0)).max(time.right);
    let track_w = s(56.0);
    let subtitle_w = s(26.0);
    let track_gap = s(6.0);
    let track_slots = if audio_track { track_w + track_gap } else { 0 }
        + if subtitle_track {
            subtitle_w + track_gap
        } else {
            0
        };
    // In a narrow window the timeline keeps its room and the volume slider goes (mute stays).
    let fixed = volume_right - time.right - s(8.0 + 12.0 + 8.0) - bar_h;
    let volume_w = if fixed - track_slots - s(80.0) >= s(120.0) {
        s(80.0)
    } else {
        0
    };
    let volume = row((volume_right - volume_w).max(time.right), volume_right);
    let speaker_gap = s(8.0);
    let speaker = if volume.left - speaker_gap - bar_h >= time.right {
        row(volume.left - speaker_gap - bar_h, volume.left - speaker_gap)
    } else {
        row(volume.left, volume.left)
    };
    let mut right = speaker.left;
    let mut track_button = |enabled, width| {
        if enabled && right - width - time.right >= s(8.0 + 10.0 + 60.0) {
            let rect = row(right - track_gap - width, right - track_gap);
            right = rect.left;
            rect
        } else {
            row(right, right)
        }
    };
    let audio_track = track_button(audio_track, track_w);
    let subtitle_track = track_button(subtitle_track, subtitle_w);
    let gap = if right == speaker.left {
        s(12.0)
    } else {
        s(10.0)
    };
    let timeline = row(time.right + s(8.0), (right - gap).max(time.right + s(8.0)));
    Layout {
        bar,
        prev,
        play,
        next,
        time,
        timeline,
        audio_track,
        subtitle_track,
        speaker,
        volume,
    }
}

fn fraction(r: &RECT, x: i32) -> f64 {
    let w = (r.right - r.left).max(1) as f64;
    ((x - r.left) as f64 / w).clamp(0.0, 1.0)
}

pub fn hit(l: &Layout, x: i32, y: i32) -> Hit {
    if !contains(&l.bar, x, y) {
        Hit::Outside
    } else if contains(&l.prev, x, y) {
        Hit::Prev
    } else if contains(&l.play, x, y) {
        Hit::Play
    } else if contains(&l.next, x, y) {
        Hit::Next
    } else if contains(&l.timeline, x, y) {
        Hit::Timeline(fraction(&l.timeline, x))
    } else if contains(&l.audio_track, x, y) {
        Hit::AudioTrack
    } else if contains(&l.subtitle_track, x, y) {
        Hit::SubtitleTrack
    } else if contains(&l.speaker, x, y) {
        Hit::Speaker
    } else if contains(&l.volume, x, y) {
        Hit::Volume(fraction(&l.volume, x))
    } else if contains(&l.time, x, y) {
        Hit::Time
    } else {
        Hit::Bar
    }
}

/// Position along a slider for a drag that may leave its rectangle.
pub fn timeline_fraction(l: &Layout, x: i32) -> f64 {
    fraction(&l.timeline, x)
}

pub fn volume_fraction(l: &Layout, x: i32) -> f64 {
    fraction(&l.volume, x)
}

enum BarDrag {
    Timeline { was_playing: bool },
    Volume,
}

/// What a click in the viewer meant for the player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Click {
    /// Not on the bar (the picture / cover): callers toggle playback.
    Outside,
    /// Handled by the bar.
    Bar,
    /// Previous (`false`) / next (`true`) button: the caller switches files.
    Skip(bool),
    /// Audio track selector button: the caller opens the track menu.
    AudioTrack,
    SubtitleTrack,
}

/// Mouse handling of the bar: button clicks and slider dragging.
#[derive(Default)]
pub struct BarControl {
    drag: Option<BarDrag>,
}

impl BarControl {
    pub fn mouse_down(
        &mut self,
        t: &dyn Transport,
        l: &Layout,
        known_duration: f64,
        x: i32,
        y: i32,
    ) -> Click {
        match hit(l, x, y) {
            Hit::Outside => return Click::Outside,
            Hit::Prev => return Click::Skip(false),
            Hit::Next => return Click::Skip(true),
            Hit::AudioTrack => return Click::AudioTrack,
            Hit::SubtitleTrack => return Click::SubtitleTrack,
            Hit::Play => t.toggle_play(),
            Hit::Time => {
                toggle_time_remaining();
            }
            Hit::Timeline(f) => {
                let was_playing = t.is_playing();
                t.pause();
                t.seek(f * t.duration().max(known_duration), true);
                self.drag = Some(BarDrag::Timeline { was_playing });
            }
            Hit::Speaker => toggle_mute(t),
            Hit::Volume(v) => {
                set_volume(t, v);
                self.drag = Some(BarDrag::Volume);
            }
            Hit::Bar => {}
        }
        Click::Bar
    }

    /// True while a slider is being dragged (the caller keeps mouse capture).
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// True while the timeline is being dragged.
    pub fn is_dragging_timeline(&self) -> bool {
        matches!(self.drag, Some(BarDrag::Timeline { .. }))
    }

    /// Returns whether anything changed.
    pub fn mouse_move(
        &mut self,
        t: &dyn Transport,
        l: &Layout,
        known_duration: f64,
        x: i32,
    ) -> bool {
        match self.drag {
            Some(BarDrag::Timeline { .. }) => t.seek(
                timeline_fraction(l, x) * t.duration().max(known_duration),
                true,
            ),
            Some(BarDrag::Volume) => set_volume(t, volume_fraction(l, x)),
            None => return false,
        }
        true
    }

    pub fn mouse_up(&mut self, t: &dyn Transport, l: &Layout, known_duration: f64, x: i32) {
        if let Some(BarDrag::Timeline { was_playing }) = self.drag.take() {
            // Final precise seek, then resume if it was playing before scrubbing.
            t.seek(
                timeline_fraction(l, x) * t.duration().max(known_duration),
                false,
            );
            if was_playing {
                t.play();
            }
        }
    }

    pub fn cancel(&mut self) {
        self.drag = None;
    }
}

fn format_seconds(total: u64) -> String {
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{}:{:02}:{:02}", h, m, s)
    } else {
        format!("{}:{:02}", m, s)
    }
}

pub fn format_time(seconds: f64) -> String {
    format_seconds(seconds.max(0.0) as u64)
}

pub fn format_counter(position: f64, duration: f64, remaining: bool) -> String {
    let pos_sec = position.max(0.0) as u64;
    let total_sec = duration.max(0.0) as u64;
    if remaining {
        let rem_sec = total_sec.saturating_sub(pos_sec);
        format!("{} / -{}", format_seconds(pos_sec), format_seconds(rem_sec))
    } else {
        format!(
            "{} / {}",
            format_seconds(pos_sec),
            format_seconds(total_sec)
        )
    }
}

unsafe fn text(dc: HDC, r: RECT, s: &str, color: u32, flags: DRAW_TEXT_FORMAT) {
    gdi::text(dc, r, s, None, color, flags | DT_SINGLELINE | DT_VCENTER);
}

/// Play triangle, or pause bars while `playing`, centred in `r`.
pub unsafe fn play_icon(dc: HDC, r: RECT, playing: bool, dpi_scale: f32) {
    let s = |v: f32| (v * dpi_scale).round() as i32;
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let h = s(8.0);
    if playing {
        let (w, gap) = (s(4.0), s(3.0));
        for left in [cx - gap - w, cx + gap] {
            let bar = RECT {
                left,
                top: cy - h,
                right: left + w,
                bottom: cy + h,
            };
            fill(dc, bar, ICON);
        }
    } else {
        let points = [
            POINT {
                x: cx - h * 2 / 3,
                y: cy - h,
            },
            POINT {
                x: cx - h * 2 / 3,
                y: cy + h,
            },
            POINT { x: cx + h, y: cy },
        ];
        polygon(dc, &points, ICON);
    }
}

/// Previous / next: a triangle pointing away from the play button, ending in a bar.
pub unsafe fn skip_icon(dc: HDC, r: RECT, forward: bool, dpi_scale: f32) {
    let s = |v: f32| (v * dpi_scale).round() as i32;
    let dir = if forward { 1 } else { -1 };
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let (h, w) = (s(6.0), s(7.0));
    let tip = cx + dir * w / 2;
    let base = cx - dir * w / 2;
    let points = [
        POINT { x: base, y: cy - h },
        POINT { x: base, y: cy + h },
        POINT { x: tip, y: cy },
    ];
    polygon(dc, &points, ICON);
    let bar_x = if forward { tip } else { tip - s(2.0) };
    let bar = RECT {
        left: bar_x,
        top: cy - h,
        right: bar_x + s(2.0),
        bottom: cy + h,
    };
    fill(dc, bar, ICON);
}

/// A text shown inside the timeline.
pub enum Message<'a> {
    Error(&'a str),
    Info(&'a str),
}

/// Chapter starts as gaps across the timeline strip, the A-B loop as orange ticks through it.
unsafe fn paint_marks(dc: HDC, r: RECT, duration: f64, marks: &Marks, dpi_scale: f32) {
    let s = |v: f32| (v * dpi_scale).round() as i32;
    let width = s(2.0).max(1);
    let height = s(STRIP_HEIGHT);
    let top = (r.top + r.bottom - height) / 2;
    // A line `width` wide at `seconds`, reaching `overhang` beyond the strip on both sides.
    let mark = |seconds: f64, overhang: i32, color: u32| {
        let fraction = (seconds / duration).clamp(0.0, 1.0);
        let left = r.left + ((r.right - r.left) as f64 * fraction).round() as i32 - width / 2;
        let line = RECT {
            left,
            right: left + width,
            top: top - overhang,
            bottom: top + height + overhang,
        };
        fill(dc, line, color);
    };
    for &start in marks.chapters.iter().filter(|&&t| t > 0.0 && t < duration) {
        mark(start, 0, BG);
    }
    for end in [marks.loop_a, marks.loop_b].into_iter().flatten() {
        mark(end, s(4.0), LOOP_MARK);
    }
}

/// Slider strip through the middle of `r` (the timeline, the volume), filled up to `value`
/// (0..=1), with `label` inside: light over the track and dark over the filled part, so it reads
/// on both.
unsafe fn strip(
    dc: HDC,
    r: RECT,
    value: f64,
    label: Message<'_>,
    align: DRAW_TEXT_FORMAT,
    dpi_scale: f32,
) {
    let s = |v: f32| (v * dpi_scale).round() as i32;
    let mid = (r.top + r.bottom) / 2;
    let h = s(STRIP_HEIGHT);
    let strip = RECT {
        top: mid - h / 2,
        bottom: mid - h / 2 + h,
        ..r
    };
    let played = RECT {
        right: r.left + ((r.right - r.left) as f64 * value.clamp(0.0, 1.0)).round() as i32,
        ..strip
    };
    fill(dc, strip, TRACK);
    fill(dc, played, FILL);
    let (msg, color, on_fill) = match label {
        Message::Error(m) => (m, ERROR_TEXT, ERROR_ON_FILL),
        Message::Info(m) => (m, TEXT, TEXT_ON_FILL),
    };
    let pad = s(6.0);
    let area = RECT {
        left: strip.left + pad,
        right: strip.right - pad,
        ..strip
    };
    let flags = align | DT_END_ELLIPSIS | DT_NOPREFIX;
    for (clip, color) in [
        (
            RECT {
                left: played.right,
                ..strip
            },
            color,
        ),
        (played, on_fill),
    ] {
        if clip.right > clip.left {
            let saved = SaveDC(dc);
            IntersectClipRect(dc, clip.left, clip.top, clip.right, clip.bottom);
            text(dc, area, msg, color, flags);
            let _ = RestoreDC(dc, saved);
        }
    }
}

/// Paints the bar. `message` (a playback error, "frame saved", the file name) is written inside
/// the timeline; `audio_track` draws the track-selector pill when present.
#[allow(clippy::too_many_arguments)]
pub unsafe fn paint(
    dc: HDC,
    l: &Layout,
    state: &BarState,
    marks: &Marks,
    font: HFONT,
    message: Message<'_>,
    audio_track: Option<&str>,
    subtitle_track: Option<bool>,
    dpi_scale: f32,
) {
    let s = |v: f32| (v * dpi_scale).round() as i32;
    fill(dc, l.bar, BG);
    let old_font = SelectObject(dc, font.into());

    play_icon(dc, l.play, state.playing, dpi_scale);
    for (r, forward) in [(l.prev, false), (l.next, true)] {
        if r.right > r.left {
            skip_icon(dc, r, forward, dpi_scale);
        }
    }

    let time = format_counter(state.position, state.duration, state.remaining);
    text(dc, l.time, &time, TEXT, DT_LEFT);

    let progress = if state.duration > 0.0 {
        state.position / state.duration
    } else {
        0.0
    };
    strip(dc, l.timeline, progress, message, DT_LEFT, dpi_scale);
    if state.duration > 0.0 {
        paint_marks(dc, l.timeline, state.duration, marks, dpi_scale);
    }

    if l.audio_track.right > l.audio_track.left {
        if let Some(label) = audio_track {
            let h = s(STRIP_HEIGHT);
            let mid = (l.audio_track.top + l.audio_track.bottom) / 2;
            let pill = RECT {
                top: mid - h / 2,
                bottom: mid - h / 2 + h,
                ..l.audio_track
            };
            fill(dc, pill, TRACK);
            let arrow_w = s(6.0).max(4);
            let arrow_h = s(3.0).max(2);
            let arrow_cx = pill.right - s(7.0);
            let arrow = [
                POINT {
                    x: arrow_cx - arrow_w / 2,
                    y: mid - arrow_h / 2,
                },
                POINT {
                    x: arrow_cx + arrow_w / 2,
                    y: mid - arrow_h / 2,
                },
                POINT {
                    x: arrow_cx,
                    y: mid + arrow_h - arrow_h / 2,
                },
            ];
            polygon(dc, &arrow, ICON);
            let label_area = RECT {
                left: pill.left + s(4.0),
                right: arrow_cx - arrow_w / 2 - s(2.0),
                ..pill
            };
            text(
                dc,
                label_area,
                label,
                ICON,
                DT_CENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
    }

    if let Some(selected) =
        subtitle_track.filter(|_| l.subtitle_track.right > l.subtitle_track.left)
    {
        let h = s(STRIP_HEIGHT);
        let mid = (l.subtitle_track.top + l.subtitle_track.bottom) / 2;
        let button = RECT {
            top: mid - h / 2,
            bottom: mid - h / 2 + h,
            ..l.subtitle_track
        };
        let (bg, fg) = if selected {
            (FILL, TEXT_ON_FILL)
        } else {
            (TRACK, ICON)
        };
        fill(dc, button, bg);
        text(dc, button, "CC", fg, DT_CENTER);
    }

    // Speaker: box + cone; a red bar when muted.
    if l.speaker.right > l.speaker.left {
        let (sx, sy) = (
            (l.speaker.left + l.speaker.right) / 2,
            (l.speaker.top + l.speaker.bottom) / 2,
        );
        let u = s(3.0);
        polygon(
            dc,
            &[
                POINT {
                    x: sx - 3 * u,
                    y: sy - u,
                },
                POINT {
                    x: sx - u,
                    y: sy - u,
                },
                POINT {
                    x: sx + u,
                    y: sy - 3 * u,
                },
                POINT {
                    x: sx + u,
                    y: sy + 3 * u,
                },
                POINT {
                    x: sx - u,
                    y: sy + u,
                },
                POINT {
                    x: sx - 3 * u,
                    y: sy + u,
                },
            ],
            ICON,
        );
        if state.muted {
            text(
                dc,
                RECT {
                    left: sx + u,
                    ..l.speaker
                },
                "×",
                ERROR_TEXT,
                DT_CENTER,
            );
        }
    }
    if l.volume.right > l.volume.left {
        // Muted: empty, with the volume unmuting returns to in red.
        let percent = format!("{}%", (state.volume * 100.0).round() as i32);
        let (value, label) = if state.muted {
            (0.0, Message::Error(&percent))
        } else {
            (state.volume, Message::Info(&percent))
        };
        strip(dc, l.volume, value, label, DT_CENTER, dpi_scale);
    }

    SelectObject(dc, old_font);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_format() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(75.9), "1:15");
        assert_eq!(format_time(3725.0), "1:02:05");
        assert_eq!(format_time(f64::NAN), "0:00");

        assert_eq!(format_counter(10.9, 100.1, false), "0:10 / 1:40");
        assert_eq!(format_counter(10.9, 100.1, true), "0:10 / -1:30");
        assert_eq!(format_counter(100.5, 100.0, true), "1:40 / -0:00");
        assert_eq!(format_counter(0.0, 0.0, true), "0:00 / -0:00");
        assert_eq!(format_counter(3725.0, 7325.0, true), "1:02:05 / -1:00:00");
    }

    #[test]
    fn hit_testing() {
        let l = layout(1000, 600, 1.0, false, false, false);
        assert_eq!(l.bar.top, 560);
        assert_eq!(hit(&l, l.play.left - 1, 580), Hit::Bar);
        assert_eq!(hit(&l, 10, 100), Hit::Outside);
        assert_eq!(hit(&l, (l.play.left + l.play.right) / 2, 580), Hit::Play);
        assert_eq!(hit(&l, (l.time.left + l.time.right) / 2, 580), Hit::Time);
        match hit(&l, l.timeline.left, 580) {
            Hit::Timeline(f) => assert!(f < 0.01),
            other => panic!("{:?}", other),
        }
        match hit(&l, l.volume.right - 1, 580) {
            Hit::Volume(v) => assert!(v > 0.95),
            other => panic!("{:?}", other),
        }
        assert!(l.timeline.right <= l.speaker.left);
        assert_eq!(l.audio_track.left, l.audio_track.right);

        let l = layout(1000, 600, 1.0, true, true, true);
        assert_eq!(hit(&l, l.prev.left + 1, 580), Hit::Prev);
        assert_eq!(hit(&l, l.next.right - 1, 580), Hit::Next);
        assert!(l.play.left >= l.prev.right && l.time.left >= l.next.right);
        assert!(l.audio_track.right > l.audio_track.left);
        assert!(l.timeline.right <= l.subtitle_track.left);
        assert!(l.subtitle_track.right <= l.audio_track.left);
        assert_eq!(hit(&l, l.subtitle_track.left + 1, 580), Hit::SubtitleTrack);
        assert!(l.audio_track.right <= l.speaker.left);
        assert_eq!(
            hit(&l, (l.audio_track.left + l.audio_track.right) / 2, 580),
            Hit::AudioTrack
        );
    }

    #[test]
    fn narrow_window_does_not_invert_rects() {
        for audio_track in [false, true] {
            let l = layout(150, 100, 1.0, true, audio_track, true);
            assert!(l.timeline.right >= l.timeline.left);
            assert!(l.volume.right >= l.volume.left);
            assert!(l.audio_track.right >= l.audio_track.left);
            assert_eq!(l.subtitle_track.right, l.subtitle_track.left);
        }
        for width in (100..=320).step_by(10) {
            let l = layout(width, 100, 1.0, false, false, false);
            assert!(l.speaker.right >= l.speaker.left);
            assert!(
                l.speaker.left == l.speaker.right || l.speaker.left >= l.time.right,
                "width={width}: speaker={:?}, time={:?}",
                l.speaker,
                l.time
            );
            assert_ne!(
                hit(&l, (l.time.left + l.time.right) / 2, 80),
                Hit::Speaker
            );
        }
    }

    #[test]
    fn step_target_bounds() {
        assert_eq!(step_target(10.0, 100.0, true, 5.0), 15.0);
        assert_eq!(step_target(10.0, 100.0, false, 5.0), 5.0);
        assert_eq!(step_target(2.0, 100.0, false, 5.0), 0.0);
        assert_eq!(step_target(97.0, 100.0, true, 5.0), 99.0);
        assert_eq!(step_target(99.5, 100.0, true, 5.0), 99.5);
        assert_eq!(step_target(99.5, 100.0, false, 5.0), 94.5);
        assert_eq!(step_target(10.0, 0.0, true, 5.0), 15.0);
        assert_eq!(clamp_to_duration(120.0, 100.0), 100.0);
        assert_eq!(clamp_to_duration(120.0, 0.0), 120.0);
        assert_eq!(clamp_to_duration(-1.0, 0.0), 0.0);
    }
}
