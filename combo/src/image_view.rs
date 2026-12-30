//! Photo view: zoom/pan/loupe geometry and GDI double-buffered rendering with the OSD overlay.

use std::{path::Path, sync::Arc};

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    CreatePen, DeleteObject, DrawTextW, GetStockObject, IntersectClipRect, InvalidateRect,
    Rectangle, RestoreDC, SaveDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchDIBits,
    COLORONCOLOR, DEFAULT_GUI_FONT, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS,
    DT_EXPANDTABS, DT_LEFT, DT_NOCLIP, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DT_VCENTER, HALFTONE,
    HDC, HFONT, NULL_BRUSH, PS_SOLID, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::gdi::{self, Font};
use crate::i18n::tr;
use crate::image_cache::{DecodedImage, BACKGROUND};
use crate::osd_template;
use crate::smooth;
use crate::state::{Loupe, ViewerState, ZoomMode};

const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 50.0;
const ZOOM_STEP: f32 = 1.25;
/// Zooming out to within this fraction of the fit scale snaps back to Fit.
const FIT_SNAP: f32 = 0.04;
/// Manual zoom and the loupe beyond this show the pixels as they are (to judge sharpness);
/// fitting a small image into the window is smoothed at any scale.
const MAX_SMOOTH_ZOOM: f32 = 4.0;
const OSD_MARGIN: i32 = 10;
/// The loupe enlarges a video frame at least this much over its fitted size: a frame often has
/// fewer pixels than the window, and the loupe scale counts them.
const FRAME_LOUPE_MIN: f32 = 2.0;

pub unsafe fn client_size(hwnd: HWND) -> Option<(f32, f32)> {
    let mut rc = RECT::default();
    GetClientRect(hwnd, &mut rc).ok()?;
    let (w, h) = ((rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32);
    (w > 0.0 && h > 0.0).then_some((w, h))
}

/// Width of the line between the two photos compared.
const DIVIDER: i32 = 2;

/// The area the photo on screen is laid out in: the window, or its right half while comparing
/// (see [`crate::state::Compare`]). Zoom, pan and the loupe work in it.
pub unsafe fn view_size(state: &ViewerState) -> Option<(f32, f32)> {
    let (w, h) = client_size(state.hwnd)?;
    let w = (w - state.folder_playlist.width() as f32).max(1.0);
    let h = (h - crate::status_bar::height(state, h as i32) as f32).max(1.0);
    if state.compare.is_none() {
        return Some((w, h));
    }
    Some((((w as i32 - DIVIDER) / 2).max(1) as f32, h))
}

/// A cursor position in the window as a position in the view (see [`view_size`]): over either
/// half while comparing, so the loupe and wheel zoom act on the same spot of both photos.
pub unsafe fn to_view(state: &ViewerState, (x, y): (i32, i32)) -> (i32, i32) {
    match view_size(state) {
        Some((w, _)) if state.compare.is_some() && x >= w as i32 + DIVIDER => {
            (x - w as i32 - DIVIDER, y)
        }
        _ => (x, y),
    }
}

/// Size of the whole picture: the geometry below works in its pixels (100% = one of them per
/// screen pixel), whichever copy is drawn.
fn size(img: &DecodedImage) -> (f32, f32) {
    (img.full.0 as f32, img.full.1 as f32)
}

fn fit_scale(state: &ViewerState, img: &DecodedImage, (w, h): (f32, f32), path: &Path) -> f32 {
    let (iw, ih) = size(img);
    let s = (w / iw).min(h / ih);
    // The ICO sheet already draws each entry at its native pixel size.
    if state.config.no_upscale || state.is_animated() || mediares_core::icons::handles(path) {
        s.min(1.0)
    } else {
        s
    }
}

/// Current display scale (1.0 = 100%).
pub fn scale(state: &ViewerState, img: &DecodedImage, view: (f32, f32)) -> f32 {
    match state.zoom {
        ZoomMode::Fit => fit_scale(state, img, view, &state.file_path),
        ZoomMode::Custom(s) => s,
    }
}

/// Top-left corner of the image in client coordinates.
fn origin(state: &ViewerState, img: &DecodedImage, view: (f32, f32)) -> (f32, f32) {
    match state.zoom {
        ZoomMode::Fit => {
            let s = fit_scale(state, img, view, &state.file_path);
            let (iw, ih) = size(img);
            (
                ((view.0 - iw * s) / 2.0).round(),
                ((view.1 - ih * s) / 2.0).round(),
            )
        }
        ZoomMode::Custom(_) => state.offset,
    }
}

/// Keeps a zoomed image covering the window, or centered when it is smaller than the window.
fn clamp_axis(offset: f32, image_len: f32, window_len: f32) -> f32 {
    if image_len <= window_len {
        ((window_len - image_len) / 2.0).round()
    } else {
        offset.clamp(window_len - image_len, 0.0).round()
    }
}

pub fn clamp_offset(state: &mut ViewerState, img: &DecodedImage, view: (f32, f32)) {
    if let ZoomMode::Custom(s) = state.zoom {
        let (iw, ih) = size(img);
        state.offset = (
            clamp_axis(state.offset.0, iw * s, view.0),
            clamp_axis(state.offset.1, ih * s, view.1),
        );
    }
}

/// One zoom step from `current`. A step that would jump over 100% stops there, so + and -
/// reach it whatever scale fitting started from.
fn step_scale(current: f32, zoom_in: bool) -> f32 {
    let next = if zoom_in {
        current * ZOOM_STEP
    } else {
        current / ZOOM_STEP
    };
    let crosses = if zoom_in {
        current < 1.0 - 1e-3 && next > 1.0
    } else {
        current > 1.0 + 1e-3 && next < 1.0
    };
    if crosses { 1.0 } else { next }.clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Zooms by one step keeping the image point under `anchor` fixed.
pub fn zoom_step(
    state: &mut ViewerState,
    img: &DecodedImage,
    view: (f32, f32),
    zoom_in: bool,
    anchor: (f32, f32),
) {
    let new_scale = step_scale(scale(state, img, view), zoom_in);
    let fit = fit_scale(state, img, view, &state.file_path);
    if !zoom_in && ((new_scale - fit).abs() / fit < FIT_SNAP) {
        state.loupe = None;
        state.zoom = ZoomMode::Fit;
        return;
    }
    zoom_to(state, img, view, new_scale, anchor);
}

/// Sets the scale keeping the image point under `anchor` fixed.
pub fn zoom_to(
    state: &mut ViewerState,
    img: &DecodedImage,
    view: (f32, f32),
    new_scale: f32,
    anchor: (f32, f32),
) {
    state.loupe = None;
    let current = scale(state, img, view);
    let (ox, oy) = origin(state, img, view);
    let (iw, ih) = size(img);
    let point = (
        (anchor.0 - ox) / current / iw,
        (anchor.1 - oy) / current / ih,
    );
    show_at(state, img, view, new_scale, point, anchor);
}

/// Zooms to `new_scale` with the image point `point` (fractions of the width and height) at
/// window position `at`, as far as the image can still cover the window.
fn show_at(
    state: &mut ViewerState,
    img: &DecodedImage,
    view: (f32, f32),
    new_scale: f32,
    point: (f32, f32),
    at: (f32, f32),
) {
    state.zoom = ZoomMode::Custom(new_scale);
    let (iw, ih) = size(img);
    state.offset = (
        at.0 - point.0 * iw * new_scale,
        at.1 - point.1 * ih * new_scale,
    );
    clamp_offset(state, img, view);
}

/// A zoomed-in view, independent of the picture: its scale and the point of the picture
/// (fractions of the width and height) at the middle of the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeptView {
    scale: f32,
    point: (f32, f32),
}

/// The zoomed-in view of `img`, to show the next photo the same way; `None` when fitted.
pub fn kept_view(state: &ViewerState, img: &DecodedImage, view: (f32, f32)) -> Option<KeptView> {
    let ZoomMode::Custom(scale) = state.zoom else {
        return None;
    };
    let (ox, oy) = origin(state, img, view);
    let (iw, ih) = size(img);
    Some(KeptView {
        scale,
        point: (
            (view.0 / 2.0 - ox) / scale / iw,
            (view.1 / 2.0 - oy) / scale / ih,
        ),
    })
}

/// Shows `img` as `kept` was.
pub fn restore_view(state: &mut ViewerState, img: &DecodedImage, view: (f32, f32), kept: KeptView) {
    let middle = (view.0 / 2.0, view.1 / 2.0);
    show_at(state, img, view, kept.scale, kept.point, middle);
}

/// Starts the loupe: magnify at the configured scale keeping the point under the cursor in place.
pub fn loupe_begin(
    state: &mut ViewerState,
    img: &DecodedImage,
    view: (f32, f32),
    cursor: (i32, i32),
) {
    let (saved_zoom, saved_offset) = (state.zoom, state.offset);
    let press = (cursor.0 as f32, cursor.1 as f32);
    zoom_to(state, img, view, state.config.loupe_scale, press);
    state.loupe = Some(Loupe {
        saved_zoom,
        saved_offset,
        press,
        press_offset: state.offset,
    });
}

/// One axis of [`loupe_follow`]: the offset is `held` with the cursor at `press`, and moves
/// linearly from there to show the picture's start with the cursor at the window's start and
/// its end at the window's end.
fn loupe_axis(cursor: f32, press: f32, held: f32, image_len: f32, window_len: f32) -> f32 {
    let cursor = cursor.clamp(0.0, window_len);
    let far = window_len - image_len;
    if cursor < press {
        held * cursor / press
    } else if press < window_len {
        held + (far - held) * (cursor - press) / (window_len - press)
    } else {
        held
    }
}

/// Moving the cursor away from where the button went down scans the picture up to its edges
/// as the cursor reaches the window's edges.
pub fn loupe_follow(
    state: &mut ViewerState,
    img: &DecodedImage,
    view: (f32, f32),
    cursor: (i32, i32),
) {
    let Some(loupe) = state.loupe else {
        return;
    };
    let ZoomMode::Custom(s) = state.zoom else {
        return;
    };
    let (iw, ih) = size(img);
    state.offset = (
        loupe_axis(
            cursor.0 as f32,
            loupe.press.0,
            loupe.press_offset.0,
            iw * s,
            view.0,
        ),
        loupe_axis(
            cursor.1 as f32,
            loupe.press.1,
            loupe.press_offset.1,
            ih * s,
            view.1,
        ),
    );
    clamp_offset(state, img, view);
}

/// The loupe over a paused video frame, which the player shows fitted (enlarged too) and centered
/// in a view of its own.
pub struct FrameLoupe {
    frame: DecodedImage,
    scale: f32,
    press: (f32, f32),
    press_offset: (f32, f32),
    offset: (f32, f32),
}

impl FrameLoupe {
    /// Magnifies `frame` at `scale` keeping the point under `cursor` in place, as
    /// [`loupe_begin`] does.
    pub fn begin(frame: DecodedImage, view: (f32, f32), scale: f32, cursor: (i32, i32)) -> Self {
        let (iw, ih) = size(&frame);
        let fit = (view.0 / iw).min(view.1 / ih);
        let scale = scale.max(FRAME_LOUPE_MIN * fit);
        let press = (cursor.0 as f32, cursor.1 as f32);
        let anchored = |at: f32, image_len: f32, window_len: f32| {
            let origin = ((window_len - image_len * fit) / 2.0).round();
            let point = (at - origin) / fit;
            clamp_axis(at - point * scale, image_len * scale, window_len)
        };
        let offset = (anchored(press.0, iw, view.0), anchored(press.1, ih, view.1));
        Self {
            frame,
            scale,
            press,
            press_offset: offset,
            offset,
        }
    }

    /// As [`loupe_follow`].
    pub fn follow(&mut self, view: (f32, f32), cursor: (i32, i32)) {
        let (iw, ih) = size(&self.frame);
        let axis = |at: i32, press: f32, held: f32, image_len: f32, window_len: f32| {
            let len = image_len * self.scale;
            clamp_axis(
                loupe_axis(at as f32, press, held, len, window_len),
                len,
                window_len,
            )
        };
        self.offset = (
            axis(cursor.0, self.press.0, self.press_offset.0, iw, view.0),
            axis(cursor.1, self.press.1, self.press_offset.1, ih, view.1),
        );
    }

    /// Draws the magnified frame over `area` (its view); `smooth` as the photo setting.
    pub unsafe fn draw(&self, dc: HDC, area: RECT, smooth: bool) {
        let enlarge = if smooth && self.scale <= MAX_SMOOTH_ZOOM {
            Filter::Smooth
        } else {
            Filter::Pixels
        };
        draw_picture(
            dc,
            &self.frame,
            self.frame.full,
            self.scale,
            self.offset,
            gdi::size(area),
            (area.left, area.top),
            enlarge,
        );
    }
}

pub fn loupe_end(state: &mut ViewerState) -> bool {
    match state.loupe.take() {
        Some(l) => {
            state.zoom = l.saved_zoom;
            state.offset = l.saved_offset;
            true
        }
        None => false,
    }
}

/// Zoom as an integer percentage for the title/OSD.
pub unsafe fn zoom_percent(state: &ViewerState) -> Option<i32> {
    let img = state.image.as_ref()?;
    let view = view_size(state)?;
    Some((scale(state, img, view) * 100.0).round() as i32)
}

/// Source span of one axis that is actually visible, and where it lands in the window.
/// Returns `(src_start, src_len, dst_start, dst_len)`.
fn visible_span(
    origin: f32,
    scale: f32,
    image_len: u32,
    window_len: f32,
) -> Option<(i32, i32, i32, i32)> {
    let (origin, scale) = (origin as f64, scale as f64);
    let s0 = ((-origin) / scale).floor().max(0.0) as u32;
    let s1 = (((window_len as f64 - origin) / scale).ceil().max(0.0) as u32).min(image_len);
    if s1 <= s0 {
        return None;
    }
    let d0 = (origin + s0 as f64 * scale).round() as i32;
    let d1 = (origin + s1 as f64 * scale).round() as i32;
    Some((s0 as i32, (s1 - s0) as i32, d0, (d1 - d0).max(1)))
}

pub unsafe fn paint(
    hdc: HDC,
    state: Option<&mut ViewerState>,
    win_w: i32,
    win_h: i32,
    dirty: RECT,
) {
    let bg = state
        .as_ref()
        .map_or(BACKGROUND, |s| s.config.photo_background);
    let (full_w, full_h) = (win_w, win_h);
    gdi::with_buffer(hdc, full_w, full_h, dirty, |dc| unsafe {
        let bar_h = state
            .as_ref()
            .map_or(0, |s| crate::status_bar::height(s, full_h));
        let content_w = state.as_ref().map_or(full_w, |state| {
            (full_w - state.folder_playlist.width()).max(1)
        });
        let content_h = (full_h - bar_h).max(1);
        let window = gdi::rect(content_w, content_h);
        let Some(state) = state else {
            gdi::fill(dc, window, bg);
            return;
        };
        let loading = state
            .show_loading_indicator()
            .then(|| loading_rect(state.hwnd, window));
        // The timer invalidates just the badge. Its opaque background covers that whole area.
        if let Some(rect) = loading.filter(|r| {
            r.left <= dirty.left
                && r.top <= dirty.top
                && r.right >= dirty.right
                && r.bottom >= dirty.bottom
        }) {
            draw_loading(dc, state.hwnd, rect);
            return;
        }
        gdi::fill(dc, window, bg);
        // Comparing: the reference on the left, the photo on screen on the right.
        let compare = state.compare.clone();
        let (view, at) = match &compare {
            Some(_) => {
                let pane = ((content_w - DIVIDER) / 2).max(1);
                ((pane as f32, content_h as f32), (pane + DIVIDER, 0))
            }
            None => ((content_w as f32, content_h as f32), (0, 0)),
        };
        let area = view_rect(view, at);
        if let Some(reference) = &compare {
            let current = state.image.clone();
            draw_reference(dc, state, reference, current.as_deref(), view);
            let line = RECT {
                left: view.0 as i32,
                right: at.0,
                ..window
            };
            gdi::fill(dc, line, muted_text_color(bg));
        }
        if let Some(img) = state.image.clone() {
            draw_image(dc, state, img, view, at);
        } else if let Some(prev) = state.previous.clone().filter(|_| state.pending.is_some()) {
            draw_fitted(dc, &prev, area, state.config.smooth_zoom);
        } else if state.load_failed {
            let font = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);
            let kind = state.current_kind();
            gdi::text(
                dc,
                area,
                if kind.is_playable() || kind == mediares_core::probe::MediaType::Playlist {
                    tr("Cannot play the file")
                } else {
                    tr("Cannot open the image")
                },
                Some(font),
                muted_text_color(bg),
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        if state.config.osd.photo() {
            draw_osd(dc, state, at.0);
            if let Some(reference) = &compare {
                let name = reference
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                let font = osd_font(state);
                draw_osd_text(dc, &name, font, state.config.osd_font_color);
            }
        }
        if state.show_histogram {
            if let Some(img) = state.image.clone() {
                if state
                    .histogram
                    .as_ref()
                    .is_none_or(|h| h.image_id != img.id)
                {
                    state.histogram = Some(crate::histogram::Histogram::compute(&img));
                }
                if let Some(hist) = &state.histogram {
                    let scale = gdi::dpi_scale(state.hwnd);
                    crate::histogram::draw(dc, hist, window, scale, loading.is_some());
                }
            }
        }
        if state.color_picker {
            if let (Some(img), Some(pt)) = (state.image.clone(), state.picker_cursor) {
                if let Some(px) = sample_pixel(state, &img, view, pt) {
                    draw_color_picker(dc, state.hwnd, window, pt, px);
                }
            }
        }
        if let Some(toast) = state.toast.as_deref() {
            draw_toast(dc, state.hwnd, window, toast);
        }
        if let Some(rect) = loading {
            draw_loading(dc, state.hwnd, rect);
        }
        if bar_h > 0 {
            let bar_rect = RECT {
                left: 0,
                top: full_h - bar_h,
                right: full_w,
                bottom: full_h,
            };
            let text = status_bar_text(state, zoom_percent(state));
            crate::status_bar::draw(dc, state, bar_rect, &text);
        }
    });
}

pub unsafe fn invalidate_loading(state: &ViewerState) {
    let hwnd = state.hwnd;
    let mut window = RECT::default();
    if GetClientRect(hwnd, &mut window).is_ok() {
        window.right -= state.folder_playlist.width();
        window.bottom -= crate::status_bar::height(state, window.bottom - window.top);
        let _ = InvalidateRect(Some(hwnd), Some(&loading_rect(hwnd, window)), false);
    }
}

fn loading_rect(hwnd: HWND, window: RECT) -> RECT {
    let scale = gdi::dpi_scale(hwnd);
    let margin = (12.0 * scale).round() as i32;
    let right = (window.right - margin).max(0);
    let bottom = (window.bottom - margin).max(0);
    RECT {
        left: (right - (176.0 * scale).round() as i32).max(0),
        top: (bottom - (30.0 * scale).round() as i32).max(0),
        right,
        bottom,
    }
}

unsafe fn draw_loading(dc: HDC, hwnd: HWND, rect: RECT) {
    let font = gdi::create_font(
        "Segoe UI",
        -(13.0 * gdi::dpi_scale(hwnd)).round() as i32,
        false,
    );
    gdi::fill(dc, rect, 0x0024_2424);
    gdi::text(
        dc,
        rect,
        tr("Loading image…"),
        Some(font.0),
        0x00FF_FFFF,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
}

/// Gray text that stays readable on the COLORREF `background`.
fn muted_text_color(background: u32) -> u32 {
    let [r, g, b] = [
        background & 0xFF,
        (background >> 8) & 0xFF,
        (background >> 16) & 0xFF,
    ];
    let luma = (r * 299 + g * 587 + b * 114) / 1000;
    if luma > 140 {
        0x0040_4040
    } else {
        0x00A0_A0A0
    }
}

/// Draws the whole image scaled to fit `rect`, centered, keeping its aspect ratio; `smooth`:
/// enlarge with bicubic filtering.
pub unsafe fn draw_fitted(dc: HDC, img: &DecodedImage, rect: RECT, smooth: bool) {
    let (rw, rh) = (
        (rect.right - rect.left) as f32,
        (rect.bottom - rect.top) as f32,
    );
    if rw <= 0.0 || rh <= 0.0 || img.width == 0 || img.height == 0 {
        return;
    }
    let s = (rw / img.width as f32).min(rh / img.height as f32);
    let (dw, dh) = (
        ((img.width as f32 * s).round() as i32).max(1),
        ((img.height as f32 * s).round() as i32).max(1),
    );
    let (dx, dy) = (
        rect.left + (rw as i32 - dw) / 2,
        rect.top + (rh as i32 - dh) / 2,
    );
    let (w, h) = (img.width as i32, img.height as i32);
    stretch(
        dc,
        img,
        (0, w, dx, dw),
        (0, h, dy, dh),
        filter(
            s,
            if smooth {
                Filter::SmoothFit
            } else {
                Filter::Pixels
            },
        ),
        rect,
    );
}

/// The copy to draw at `scale` (of the whole picture): the one fitted to the screen while its
/// pixels suffice, the whole picture beyond that once it has arrived.
fn copy_for_scale(
    state: &mut ViewerState,
    img: Arc<DecodedImage>,
    scale: f32,
) -> Arc<DecodedImage> {
    let needed = scale * img.full.0 as f32;
    if needed > img.width as f32 + 0.5 {
        if let Some(whole) = state.whole_turned() {
            return whole;
        }
    }
    img
}

/// The photo on screen laid out in `view`, drawn with the view's corner at `at`.
unsafe fn draw_image(
    dc: HDC,
    state: &mut ViewerState,
    img: Arc<DecodedImage>,
    view: (f32, f32),
    at: (i32, i32),
) {
    let s = scale(state, &img, view);
    let origin = origin(state, &img, view);
    let src = copy_for_scale(state, img.clone(), s);
    let enlarge = if state.config.smooth_zoom
        && state.zoom == ZoomMode::Fit
        && state.compare.is_none()
        && !state.is_animated()
    {
        Filter::SmoothFit
    } else {
        zoom_filter(state, s)
    };
    draw_picture(dc, &src, img.full, s, origin, view, at, enlarge);
}

fn zoom_filter(state: &ViewerState, scale: f32) -> Filter {
    if state.config.smooth_zoom && (state.zoom == ZoomMode::Fit || scale <= MAX_SMOOTH_ZOOM) {
        Filter::Smooth
    } else {
        Filter::Pixels
    }
}

/// The view of size `view` with its corner at `at`, in window coordinates.
fn view_rect(view: (f32, f32), at: (i32, i32)) -> RECT {
    RECT {
        left: at.0,
        top: at.1,
        right: at.0 + view.0 as i32,
        bottom: at.1 + view.1 as i32,
    }
}

fn reference_layout<'a>(
    state: &ViewerState,
    reference: &'a crate::state::Compare,
    current: Option<&DecodedImage>,
    view: (f32, f32),
) -> (&'a DecodedImage, &'a DecodedImage, f32, (f32, f32)) {
    let img = &*reference.image;
    let (iw, ih) = size(img);
    let kept = current.and_then(|cur| Some((cur, kept_view(state, cur, view)?)));
    let (s, origin) = match kept {
        Some((cur, kept)) => {
            let s = kept.scale * cur.full.0 as f32 / img.full.0 as f32;
            let origin = (
                (view.0 / 2.0 - kept.point.0 * iw * s).round(),
                (view.1 / 2.0 - kept.point.1 * ih * s).round(),
            );
            (s, origin)
        }
        None => {
            let s = fit_scale(state, img, view, &reference.path);
            let origin = (
                ((view.0 - iw * s) / 2.0).round(),
                ((view.1 - ih * s) / 2.0).round(),
            );
            (s, origin)
        }
    };
    let src = match &reference.whole {
        Some(whole) if s * img.full.0 as f32 > img.width as f32 + 0.5 => whole,
        _ => img,
    };
    (img, src, s, origin)
}

/// The reference photo in the left half, showing what the photo on screen shows: fitted when it
/// is, else the same place at the same zoom relative to its size (photos of one scene shot at
/// different resolutions line up).
unsafe fn draw_reference(
    dc: HDC,
    state: &ViewerState,
    reference: &crate::state::Compare,
    current: Option<&DecodedImage>,
    view: (f32, f32),
) {
    let (img, src, s, origin) = reference_layout(state, reference, current, view);
    draw_picture(
        dc,
        src,
        img.full,
        s,
        origin,
        view,
        (0, 0),
        zoom_filter(state, s),
    );
}

/// Draws `src`, a copy of a picture of size `full`, at `scale` (of the whole picture) with its
/// corner at `origin` in `view`, the view's corner at `at`.
#[allow(clippy::too_many_arguments)]
unsafe fn draw_picture(
    dc: HDC,
    src: &DecodedImage,
    full: (u32, u32),
    scale: f32,
    (ox, oy): (f32, f32),
    view: (f32, f32),
    at: (i32, i32),
    enlarge: Filter,
) {
    // Screen pixels per pixel of the copy drawn.
    let (sx, sy) = (
        scale * full.0 as f32 / src.width as f32,
        scale * full.1 as f32 / src.height as f32,
    );
    if let (Some((x0, xl, dx, dw)), Some((y0, yl, dy, dh))) = (
        visible_span(ox, sx, src.width, view.0),
        visible_span(oy, sy, src.height, view.1),
    ) {
        let x = (x0, xl, dx + at.0, dw);
        let y = (y0, yl, dy + at.1, dh);
        stretch(dc, src, x, y, filter(sx, enlarge), view_rect(view, at));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    /// GDI HALFTONE: averages the pixels that merge.
    Shrink,
    /// Each pixel becomes a sharp square.
    Pixels,
    /// Bicubic enlarging (Direct2D).
    Smooth,
    /// Bicubic enlarging of a fitted picture (WIC).
    SmoothFit,
}

fn filter(scale: f32, enlarge: Filter) -> Filter {
    if scale < 1.0 {
        Filter::Shrink
    } else if scale > 1.0 {
        enlarge
    } else {
        Filter::Pixels
    }
}

/// Copies source columns / rows `(start, len)` onto destination `(start, len)` spans; `bounds`:
/// the area being painted.
unsafe fn stretch(
    dc: HDC,
    img: &DecodedImage,
    (sx, sw, dx, dw): (i32, i32, i32, i32),
    (sy, sh, dy, dh): (i32, i32, i32, i32),
    filter: Filter,
    bounds: RECT,
) {
    if filter == Filter::SmoothFit
        && sx == 0
        && sy == 0
        && sw as u32 == img.width
        && sh as u32 == img.height
        && dx >= bounds.left
        && dy >= bounds.top
        && dx + dw <= bounds.right
        && dy + dh <= bounds.bottom
        && smooth::draw_fitted(
            dc,
            img,
            RECT {
                left: dx,
                top: dy,
                right: dx + dw,
                bottom: dy + dh,
            },
        )
    {
        return;
    }
    if matches!(filter, Filter::Smooth | Filter::SmoothFit)
        && smooth::draw(dc, img, (sx, sw, dx, dw), (sy, sh, dy, dh), bounds)
    {
        return;
    }
    // Point the DIB at the first visible row instead of using ySrc: StretchDIBits interprets
    // ySrc of top-down DIBs inconsistently across Windows versions.
    let stride = img.width as usize * 4;
    let rows = &img.bgra[sy as usize * stride..(sy + sh) as usize * stride];
    let bmi = gdi::bitmap_info(img.width, -sh);
    if filter == Filter::Shrink {
        SetStretchBltMode(dc, HALFTONE);
        let _ = SetBrushOrgEx(dc, 0, 0, None);
    } else {
        SetStretchBltMode(dc, COLORONCOLOR);
    }
    let clip =
        dx < bounds.left || dy < bounds.top || dx + dw > bounds.right || dy + dh > bounds.bottom;
    let saved = if clip {
        let s = SaveDC(dc);
        IntersectClipRect(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
        s
    } else {
        0
    };
    StretchDIBits(
        dc,
        dx,
        dy,
        dw,
        dh,
        sx,
        0,
        sw,
        sh,
        Some(rows.as_ptr() as *const _),
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    if saved != 0 {
        let _ = RestoreDC(dc, saved);
    }
}

/// "812 KB", "45.3 MB", "1.27 GB".
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    match bytes as f64 {
        b if b >= 1024.0 * MB => format!("{:.2} GB", b / (1024.0 * MB)),
        b if b >= MB => format!("{:.1} MB", b / MB),
        _ => format!("{} KB", format_thousands(bytes.div_ceil(1024))),
    }
}

pub fn format_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn osd_text(state: &ViewerState, zoom: Option<i32>) -> String {
    render_photo_template(state, &state.config.photo_osd, zoom, true)
}

fn status_bar_text(state: &ViewerState, zoom: Option<i32>) -> String {
    render_photo_template(state, &state.config.photo_status_bar_template, zoom, false)
}

fn render_photo_template(
    state: &ViewerState,
    template: &str,
    zoom: Option<i32>,
    loading_fallback: bool,
) -> String {
    let position = state.list_position();
    let file =
        |key: &str| osd_template::file_field(&state.file_path, state.file_size, position, key);
    let Some(img) = &state.image else {
        if loading_fallback {
            // Still decoding: only what is known without the picture.
            return osd_template::render("{name}< [ {index} / {count} ]>", file);
        }
        return osd_template::render(template, |key| {
            file(key)
                .or_else(|| osd_template::exif_field(None, key))
                .or_else(|| {
                    matches!(
                        key,
                        "page"
                            | "pages"
                            | "page_of"
                            | "width"
                            | "height"
                            | "mp"
                            | "bpp"
                            | "dpi"
                            | "compression"
                            | "jpeg_quality"
                            | "zoom"
                            | "preview"
                    )
                    .then(String::new)
                })
        });
    };
    // Page fields are empty in a file of one page, dropping their `<...>` block.
    let paged = state.pages > 1;
    let page = |text: String| if paged { text } else { String::new() };
    let pixel = osd_template::uses_any(template, &["bpp", "compression"])
        .then(|| mediares_core::cache::get_pixel_format(&state.file_path))
        .flatten();
    let extra = osd_template::uses_any(template, &["dpi", "jpeg_quality"])
        .then(|| mediares_core::cache::get_image_extra(&state.file_path))
        .flatten();
    osd_template::render(template, |key| {
        file(key)
            .or_else(|| osd_template::exif_field(img.exif.as_ref(), key))
            .or_else(|| {
                Some(match key {
                    "page" => page((state.page + 1).to_string()),
                    "pages" => page(state.pages.to_string()),
                    "page_of" => page(format!(
                        "{} {} / {}",
                        tr("page"),
                        state.page + 1,
                        state.pages
                    )),
                    "width" => img.full.0.to_string(),
                    "height" => img.full.1.to_string(),
                    "mp" => format!("{:.2}", img.full.0 as f64 * img.full.1 as f64 / 1_000_000.0),
                    "bpp" => pixel
                        .as_ref()
                        .map(|p| p.bits_per_pixel.to_string())
                        .unwrap_or_default(),
                    "dpi" => extra
                        .as_ref()
                        .and_then(|e| e.dpi)
                        .map(|d| d.to_string())
                        .unwrap_or_default(),
                    "compression" => pixel
                        .as_ref()
                        .and_then(|p| p.compression.clone())
                        .unwrap_or_default(),
                    "jpeg_quality" => extra
                        .as_ref()
                        .and_then(|e| e.jpeg_quality)
                        .map(|q| q.to_string())
                        .unwrap_or_default(),
                    "zoom" => zoom.map(|z| z.to_string()).unwrap_or_default(),
                    "preview" => {
                        if img.is_preview {
                            tr("RAW preview").to_string()
                        } else {
                            String::new()
                        }
                    }
                    _ => return None,
                })
            })
    })
}

/// The OSD font for the DPI of the monitor the viewer is on (the video OSD's is made the same way).
unsafe fn osd_font(state: &mut ViewerState) -> HFONT {
    let dpi = osd_dpi(state.hwnd);
    let config = &state.config;
    if state
        .osd_font
        .as_ref()
        .is_none_or(|(made_for, _)| *made_for != dpi)
    {
        let font = create_osd_font(&config.osd_font_name, config.osd_font_size, dpi);
        state.osd_font = Some((dpi, font));
    }
    state
        .osd_font
        .as_ref()
        .map_or(HFONT::default(), |(_, font)| font.0)
}

/// The DPI OSD fonts are made for: the one of the monitor `hwnd` is on.
pub fn osd_dpi(hwnd: HWND) -> i32 {
    (gdi::dpi_scale(hwnd) * 96.0).round() as i32
}

/// The OSD font (bold, `size_pt` points at `dpi`); shared by the photo and video OSD.
pub unsafe fn create_osd_font(face: &str, size_pt: i32, dpi: i32) -> Font {
    gdi::create_font(face, -((size_pt * dpi + 36) / 72), true)
}

/// OSD text (may span lines) with a 1px black drop shadow, readable over any picture.
pub unsafe fn draw_osd_text(dc: HDC, text: &str, font: HFONT, color: u32) {
    draw_osd_text_at(dc, (OSD_MARGIN, OSD_MARGIN), text, font, color);
}

/// [`draw_osd_text`] with its top left corner at `at`.
unsafe fn draw_osd_text_at(dc: HDC, at: (i32, i32), text: &str, font: HFONT, color: u32) {
    for (offset, color) in [(1, 0), (0, color)] {
        let (x, y) = (at.0 + offset, at.1 + offset);
        let at = RECT {
            left: x,
            top: y,
            right: x + 1,
            bottom: y + 1,
        };
        let flags = DT_LEFT | DT_TOP | DT_NOCLIP | DT_NOPREFIX | DT_EXPANDTABS;
        gdi::text(dc, at, text, Some(font), color, flags);
    }
}

/// The OSD of the photo on screen, `x` pixels from the left (the right half while comparing).
unsafe fn draw_osd(dc: HDC, state: &mut ViewerState, x: i32) {
    let text = osd_text(state, zoom_percent(state));
    let font = osd_font(state);
    draw_osd_text_at(
        dc,
        (x + OSD_MARGIN, OSD_MARGIN),
        &text,
        font,
        state.config.osd_font_color,
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampledPixel {
    pub x: u32,
    pub y: u32,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl SampledPixel {
    pub fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    pub fn colorref(self) -> u32 {
        u32::from(self.r) | (u32::from(self.g) << 8) | (u32::from(self.b) << 16)
    }
}

pub fn sample_pixel_at(
    src: &DecodedImage,
    full: (u32, u32),
    scale: f32,
    origin: (f32, f32),
    view_pt: (i32, i32),
) -> Option<SampledPixel> {
    if scale <= 0.0 || full.0 == 0 || full.1 == 0 || src.width == 0 || src.height == 0 {
        return None;
    }
    let fx = ((view_pt.0 as f32 - origin.0) / scale).floor();
    let fy = ((view_pt.1 as f32 - origin.1) / scale).floor();
    if fx < 0.0 || fy < 0.0 {
        return None;
    }
    let (fx, fy) = (fx as u32, fy as u32);
    if fx >= full.0 || fy >= full.1 {
        return None;
    }
    let sx = ((u64::from(fx) * u64::from(src.width)) / u64::from(full.0)) as u32;
    let sy = ((u64::from(fy) * u64::from(src.height)) / u64::from(full.1)) as u32;
    let sx = sx.min(src.width - 1);
    let sy = sy.min(src.height - 1);
    let i = ((sy as usize) * (src.width as usize) + (sx as usize)) * 4;
    let px = src.bgra.get(i..i + 4)?;
    Some(SampledPixel {
        x: fx,
        y: fy,
        b: px[0],
        g: px[1],
        r: px[2],
    })
}

pub fn sample_pixel(
    state: &ViewerState,
    img: &DecodedImage,
    view: (f32, f32),
    client_pt: (i32, i32),
) -> Option<SampledPixel> {
    if let Some(reference) = &state.compare {
        let pane = view.0 as i32;
        if client_pt.0 < 0 || (client_pt.0 >= pane && client_pt.0 < pane + DIVIDER) {
            return None;
        }
        if client_pt.0 < pane {
            let (ref_img, src, s, orig) = reference_layout(state, reference, Some(img), view);
            return sample_pixel_at(src, ref_img.full, s, orig, client_pt);
        }
        let view_pt = (client_pt.0 - pane - DIVIDER, client_pt.1);
        let s = scale(state, img, view);
        let orig = origin(state, img, view);
        let src = state.whole_cached().unwrap_or(img);
        return sample_pixel_at(src, img.full, s, orig, view_pt);
    }
    let s = scale(state, img, view);
    let orig = origin(state, img, view);
    let src = state.whole_cached().unwrap_or(img);
    sample_pixel_at(src, img.full, s, orig, client_pt)
}

unsafe fn draw_bordered_box(dc: HDC, rect: RECT, fill_color: u32, border_color: u32) {
    gdi::fill(dc, rect, fill_color);
    let pen = CreatePen(PS_SOLID, 1, COLORREF(border_color));
    let old_pen = SelectObject(dc, pen.into());
    let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
    let _ = Rectangle(dc, rect.left, rect.top, rect.right, rect.bottom);
    SelectObject(dc, old_brush);
    SelectObject(dc, old_pen);
    let _ = DeleteObject(pen.into());
}

unsafe fn draw_color_picker(
    dc: HDC,
    hwnd: HWND,
    window: RECT,
    cursor: (i32, i32),
    px: SampledPixel,
) {
    let scale = gdi::dpi_scale(hwnd);
    let s = |v: f32| (v * scale).round() as i32;
    let font = gdi::create_font("Consolas", -s(12.0), false);
    let label = format!(
        "{}  RGB({}, {}, {})  ({}, {})",
        px.hex(),
        px.r,
        px.g,
        px.b,
        px.x,
        px.y
    );
    let mut wide: Vec<u16> = label.encode_utf16().collect();
    let mut measured = RECT::default();
    let old = SelectObject(dc, font.0.into());
    DrawTextW(
        dc,
        &mut wide,
        &mut measured,
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
    );
    SelectObject(dc, old);

    let pad = s(8.0);
    let swatch = s(16.0);
    let gap = s(8.0);
    let box_w = pad + swatch + gap + (measured.right - measured.left) + pad;
    let box_h = swatch.max(measured.bottom - measured.top) + pad * 2;
    let offset = s(18.0);

    let mut left = cursor.0 + offset;
    if left + box_w > window.right - s(6.0) {
        left = (cursor.0 - offset - box_w).max(s(6.0));
    }
    let mut top = cursor.1 + offset;
    if top + box_h > window.bottom - s(6.0) {
        top = (cursor.1 - offset - box_h).max(s(6.0));
    }
    let rect = RECT {
        left,
        top,
        right: left + box_w,
        bottom: top + box_h,
    };
    draw_bordered_box(dc, rect, 0x0020_2020, 0x0060_6060);

    let swatch_top = rect.top + (box_h - swatch) / 2;
    let swatch_rect = RECT {
        left: rect.left + pad,
        top: swatch_top,
        right: rect.left + pad + swatch,
        bottom: swatch_top + swatch,
    };
    draw_bordered_box(dc, swatch_rect, px.colorref(), 0x00A0_A0A0);

    let text_rect = RECT {
        left: swatch_rect.right + gap,
        top: rect.top,
        right: rect.right - pad,
        bottom: rect.bottom,
    };
    gdi::text(
        dc,
        text_rect,
        &label,
        Some(font.0),
        0x00F0_F0F0,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
}

unsafe fn draw_toast(dc: HDC, hwnd: HWND, window: RECT, text: &str) {
    let scale = gdi::dpi_scale(hwnd);
    let s = |v: f32| (v * scale).round() as i32;
    let font = gdi::create_font("Segoe UI", -s(13.0), false);
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut measured = RECT::default();
    let old = SelectObject(dc, font.0.into());
    DrawTextW(
        dc,
        &mut wide,
        &mut measured,
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
    );
    SelectObject(dc, old);

    let pad_x = s(14.0);
    let pad_y = s(7.0);
    let max_w = (window.right - window.left - s(24.0)).max(s(80.0));
    let box_w = ((measured.right - measured.left) + pad_x * 2).min(max_w);
    let box_h = (measured.bottom - measured.top) + pad_y * 2;
    let left = window.left + ((window.right - window.left) - box_w) / 2;
    let bottom = (window.bottom - s(18.0)).max(box_h + s(4.0));
    let rect = RECT {
        left,
        top: bottom - box_h,
        right: left + box_w,
        bottom,
    };
    draw_bordered_box(dc, rect, 0x0024_2424, 0x0058_5858);
    let inner = RECT {
        left: rect.left + pad_x,
        right: rect.right - pad_x,
        ..rect
    };
    gdi::text(
        dc,
        inner,
        text,
        Some(font.0),
        0x00FF_FFFF,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
}

/// Client-relative cursor from a mouse message `LPARAM`.
pub fn point_from_lparam(lparam: isize) -> POINT {
    POINT {
        x: (lparam & 0xFFFF) as i16 as i32,
        y: ((lparam >> 16) & 0xFFFF) as i16 as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_keeps_image_on_screen() {
        assert_eq!(clamp_axis(100.0, 2000.0, 800.0), 0.0);
        assert_eq!(clamp_axis(-5000.0, 2000.0, 800.0), -1200.0);
        assert_eq!(clamp_axis(-300.0, 2000.0, 800.0), -300.0);
        assert_eq!(clamp_axis(-300.0, 400.0, 800.0), 200.0);
    }

    #[test]
    fn loupe_scans_from_the_pressed_point_to_the_edges() {
        // 3000px picture in a 1000px window, pressed at 250 with offset -500 shown there.
        let at = |cursor| loupe_axis(cursor, 250.0, -500.0, 3000.0, 1000.0);
        assert_eq!(at(250.0), -500.0);
        assert_eq!(at(0.0), 0.0);
        assert_eq!(at(1000.0), -2000.0);
        assert_eq!(at(125.0), -250.0);
        assert_eq!(at(625.0), -1250.0);
        assert_eq!(at(-50.0), 0.0);
        // Pressed at the window's edge.
        assert_eq!(loupe_axis(1000.0, 1000.0, -2000.0, 3000.0, 1000.0), -2000.0);
        assert_eq!(loupe_axis(0.0, 0.0, 0.0, 3000.0, 1000.0), 0.0);
        assert_eq!(loupe_axis(1000.0, 0.0, 0.0, 3000.0, 1000.0), -2000.0);
    }

    #[test]
    fn frame_loupe_keeps_the_pressed_point() {
        let frame = || DecodedImage {
            id: DecodedImage::next_id(),
            width: 2000,
            height: 1000,
            full: (2000, 1000),
            bgra: Vec::new(),
            is_preview: false,
            pages: 1,
            exif: None,
        };
        // Fitted at 50% into 1000x1000: 250px bars above and below.
        let loupe = FrameLoupe::begin(frame(), (1000.0, 1000.0), 2.0, (100, 300));
        // Frame pixel (200, 100) stays under the cursor; vertically the frame can't move further
        // down than the window's top.
        assert_eq!(loupe.offset, (-300.0, 0.0));
        let mut loupe = FrameLoupe::begin(frame(), (1000.0, 1000.0), 2.0, (500, 500));
        assert_eq!(loupe.offset, (-1500.0, -500.0));
        loupe.follow((1000.0, 1000.0), (1000, 0));
        assert_eq!(loupe.offset, (-3000.0, 0.0));
        // A frame the window shows enlarged is still magnified twice over that.
        let loupe = FrameLoupe::begin(frame(), (4000.0, 2000.0), 1.0, (0, 0));
        assert_eq!(loupe.scale, 4.0);
    }

    #[test]
    fn visible_span_crops_to_window() {
        // 1000px image at 4x, shifted 1000px left, 800px window: source 250..450 visible.
        assert_eq!(
            visible_span(-1000.0, 4.0, 1000, 800.0),
            Some((250, 200, 0, 800))
        );
        // Fully visible image is drawn whole.
        assert_eq!(
            visible_span(10.0, 0.5, 1000, 800.0),
            Some((0, 1000, 10, 500))
        );
        // Off-screen.
        assert_eq!(visible_span(900.0, 1.0, 100, 800.0), None);
    }

    #[test]
    fn zoom_steps_stop_at_actual_size() {
        // From a fit scale of 37%: 46, 58, 72, 90, then 100 instead of 113.
        let mut s = 0.37;
        for _ in 0..5 {
            s = step_scale(s, true);
        }
        assert_eq!(s, 1.0);
        assert_eq!(step_scale(1.0, true), 1.25);
        assert_eq!(step_scale(1.1, false), 1.0);
        assert_eq!(step_scale(1.0, false), 0.8);
        assert_eq!(step_scale(MAX_ZOOM, true), MAX_ZOOM);
    }

    /// Paints a picture whose left half is black and right half white at `scale` the way the
    /// window does, and returns the blue channel of the middle row.
    fn paint_row(scale: f32, origin_x: f32, width: i32, enlarge: Filter) -> Vec<u8> {
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
        };
        let img = DecodedImage {
            id: DecodedImage::next_id(),
            width: 4,
            height: 4,
            full: (4, 4),
            bgra: (0..16)
                .flat_map(|i| if i % 4 < 2 { [0, 0, 0, 255] } else { [255; 4] })
                .collect(),
            is_preview: false,
            pages: 1,
            exif: None,
        };
        let height = (4.0 * scale) as i32;
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bmi = gdi::bitmap_info(width as u32, -height);
            let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let old = SelectObject(dc, bmp.into());
            let window = gdi::rect(width, height);
            let x = visible_span(origin_x, scale, 4, width as f32).unwrap();
            let y = visible_span(0.0, scale, 4, height as f32).unwrap();
            stretch(dc, &img, x, y, filter(scale, enlarge), window);
            let _ = windows::Win32::Graphics::Gdi::GdiFlush();
            let row = std::slice::from_raw_parts(
                (bits as *const u8).add((height / 2 * width * 4) as usize),
                width as usize * 4,
            );
            let blue = row.iter().step_by(4).copied().collect();
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            blue
        }
    }

    #[test]
    fn enlarged_photos_are_smoothed() {
        for enlarge in [Filter::Smooth, Filter::SmoothFit] {
            for scale in [2.0, 3.0] {
                let w = (4.0 * scale) as i32;
                let row = paint_row(scale, 0.0, w, enlarge);
                // Square pixels would jump from 0 to 255 at the edge; bicubic leaves a ramp.
                let ramp = row.iter().filter(|&&b| b > 20 && b < 235).count();
                assert!(ramp >= 2, "{enlarge:?} {scale}x: {row:?}");
                assert!(
                    row[0] < 20 && row[w as usize - 1] > 235,
                    "{enlarge:?} {scale}x: {row:?}"
                );
            }
        }
        // Zoomed in and panned, only part of the picture is in the window.
        let row = paint_row(3.0, -3.0, 6, Filter::Smooth);
        assert!(row.iter().any(|&b| b > 20 && b < 235), "{row:?}");
        // 100% is drawn as is.
        assert_eq!(paint_row(1.0, 0.0, 4, Filter::SmoothFit), [0, 0, 255, 255]);
    }

    #[test]
    fn thousands() {
        assert_eq!(format_thousands(0), "0");
        assert_eq!(format_thousands(1234567), "1,234,567");
    }

    #[test]
    fn samples_pixel_coordinates_and_hex() {
        let img = DecodedImage {
            id: 1,
            width: 2,
            height: 2,
            full: (4, 4),
            bgra: vec![
                10, 20, 30, 255, // (0,0): RGB(30,20,10)
                40, 50, 60, 255, // (1,0): RGB(60,50,40)
                70, 80, 90, 255, // (0,1)
                100, 110, 120, 255, // (1,1)
            ],
            is_preview: false,
            pages: 1,
            exif: None,
        };
        // Displayed at 2.0x with origin (10, 20): client (16, 24) -> full (3, 2) -> src (1, 1).
        let px = sample_pixel_at(&img, (4, 4), 2.0, (10.0, 20.0), (16, 24)).unwrap();
        assert_eq!(
            px,
            SampledPixel {
                x: 3,
                y: 2,
                r: 120,
                g: 110,
                b: 100
            }
        );
        assert_eq!(px.hex(), "#786E64");
        assert_eq!(
            sample_pixel_at(&img, (4, 4), 2.0, (10.0, 20.0), (9, 20)),
            None
        );
        assert_eq!(
            sample_pixel_at(&img, (4, 4), 2.0, (10.0, 20.0), (18, 28)),
            None
        );
    }

    #[test]
    fn samples_pixel_from_both_panes_in_compare_mode() {
        let make_solid = |id: u64, b: u8, g: u8, r: u8| {
            Arc::new(DecodedImage {
                id,
                width: 2,
                height: 2,
                full: (2, 2),
                bgra: [b, g, r, 255].repeat(4),
                is_preview: false,
                pages: 1,
                exif: None,
            })
        };
        let ref_img = make_solid(1, 10, 20, 30);
        let cur_img = make_solid(2, 40, 50, 60);
        let mut state = ViewerState::test_stub(std::path::PathBuf::from("cur.png"));
        state.config.no_upscale = true;
        state.compare = Some(crate::state::Compare {
            path: std::path::PathBuf::from("ref.png"),
            image: ref_img,
            whole: None,
        });
        // Two 100x100 panes separated by 2px divider at x = 100..102; 2x2 images fit at 1.0x centered.
        let view = (100.0, 100.0);
        let left = sample_pixel(&state, &cur_img, view, (50, 50)).expect("left pane");
        assert_eq!((left.r, left.g, left.b), (30, 20, 10));
        assert_eq!(sample_pixel(&state, &cur_img, view, (100, 50)), None);
        assert_eq!(sample_pixel(&state, &cur_img, view, (101, 50)), None);
        let right = sample_pixel(&state, &cur_img, view, (102 + 50, 50)).expect("right pane");
        assert_eq!((right.r, right.g, right.b), (60, 50, 40));
    }
}
