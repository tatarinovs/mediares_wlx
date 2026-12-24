//! Photo status bar along the bottom edge of the viewer in windowed mode and Quick View.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    DrawTextW, SelectObject, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, HDC, HFONT,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::gdi::{self, Font};
use crate::state::ViewerState;

const BAR_HEIGHT: f32 = 26.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Palette {
    bg: u32,
    border: u32,
    divider: u32,
    text: u32,
}

fn palette(dark_mode: bool) -> Palette {
    if dark_mode {
        Palette {
            bg: 0x0020_2020,
            border: 0x0038_3838,
            divider: 0x0044_4444,
            text: 0x00D8_D8D8,
        }
    } else {
        Palette {
            bg: 0x00F0_F0F0,
            border: 0x00D0_D0D0,
            divider: 0x00C8_C8C8,
            text: 0x0020_2020,
        }
    }
}

/// Height of the status bar at `dpi_scale` inside a client area `client_h` pixels tall.
/// Hidden if the window is too short to keep meaningful space for the image.
pub fn height_px(dpi_scale: f32, client_h: i32) -> i32 {
    let h = (BAR_HEIGHT * dpi_scale).round() as i32;
    if client_h > h * 2 {
        h
    } else {
        0
    }
}

/// Height of the status bar at `dpi_scale` above a media transport bar.
/// Hidden if the window is too short to keep meaningful space for the picture/controls.
pub fn media_height_px(dpi_scale: f32, client_h: i32) -> i32 {
    let h = (BAR_HEIGHT * dpi_scale).round() as i32;
    let transport_h = crate::transport_bar::height(dpi_scale);
    if client_h > transport_h + h * 2 {
        h
    } else {
        0
    }
}

/// Whether the status bar is enabled for the currently displayed media (always hidden in full screen).
pub fn enabled(state: &ViewerState) -> bool {
    if state.fullscreen.is_some() {
        return false;
    }
    match &state.media {
        None => state.config.photo_status_bar,
        Some(m) if m.is_video() => state.config.video_status_bar,
        Some(_) => state.config.audio_status_bar,
    }
}

/// Active status bar height for `state` inside a client area `client_h` pixels tall.
pub fn height(state: &ViewerState, client_h: i32) -> i32 {
    if !enabled(state) {
        return 0;
    }
    let scale = gdi::dpi_scale(state.hwnd);
    if state.media.is_some() {
        media_height_px(scale, client_h)
    } else {
        height_px(scale, client_h)
    }
}

/// Whether client coordinate `y` lies over the visible photo status bar.
pub unsafe fn over(state: &ViewerState, y: i32) -> bool {
    let mut rc = RECT::default();
    if GetClientRect(state.hwnd, &mut rc).is_err() {
        return false;
    }
    let client_h = rc.bottom - rc.top;
    let bar_h = height(state, client_h);
    bar_h > 0 && y >= client_h - bar_h
}

/// Splits a rendered status bar template on unescaped `|` (`||` produces a literal `|`).
/// Line breaks are collapsed to spaces; empty segments are dropped.
pub fn split_segments(rendered: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = rendered.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '|' if chars.peek() == Some(&'|') => {
                chars.next();
                current.push('|');
            }
            '|' => {
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    segments.push(trimmed.to_owned());
                }
                current.clear();
            }
            '\r' | '\n' => current.push(' '),
            _ => current.push(c),
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        segments.push(trimmed.to_owned());
    }
    segments
}

/// Computes `(left, right)` spans for status bar panes inside `bar_width`.
///
/// Shrinking order:
/// 1. Shrink pane 0 down to `min_first`.
/// 2. Shrink panes widest-first down to `min_other`.
/// 3. Drop trailing panes until remaining panes fit (always keeping pane 0 clamped).
pub fn layout_panes(
    bar_width: i32,
    text_widths: &[i32],
    pad_x: i32,
    min_first: i32,
    min_other: i32,
) -> Vec<(i32, i32)> {
    if text_widths.is_empty() {
        return Vec::new();
    }
    let max_w = bar_width.max(0);
    let mut widths: Vec<i32> = text_widths
        .iter()
        .map(|&tw| tw.max(0).saturating_add(pad_x.saturating_mul(2)))
        .collect();
    let mut total: i32 = widths.iter().sum();

    if total > max_w {
        let floor0 = min_first.min(widths[0]);
        let slack0 = widths[0] - floor0;
        let take = (total - max_w).min(slack0);
        widths[0] -= take;
        total -= take;
    }

    if total > max_w {
        let mut excess = total - max_w;
        while excess > 0 {
            let mut widest_idx = None;
            let mut widest_slack = 0;
            for (i, &w) in widths.iter().enumerate() {
                let floor = if i == 0 { min_first } else { min_other }.min(w);
                let slack = w - floor;
                if slack > widest_slack {
                    widest_slack = slack;
                    widest_idx = Some(i);
                }
            }
            let Some(i) = widest_idx else {
                break;
            };
            // Shrink the widest pane by 1px per step so panes with slack share the reduction evenly.
            // (Or take up to `excess` when only the gap to the next widest matters.)
            let next_slack = widths
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != i)
                .map(|(j, &w)| {
                    let floor = if j == 0 { min_first } else { min_other }.min(w);
                    w - floor
                })
                .max()
                .unwrap_or(0);
            let step = (widest_slack - next_slack).max(1).min(excess).min(widest_slack);
            widths[i] -= step;
            total -= step;
            excess -= step;
        }
    }

    while widths.len() > 1 && total > max_w {
        if let Some(removed) = widths.pop() {
            total -= removed;
        }
    }

    if widths.len() == 1 && widths[0] > max_w {
        widths[0] = max_w;
    }

    let mut x = 0;
    widths
        .into_iter()
        .map(|w| {
            let span = (x, x + w);
            x += w;
            span
        })
        .collect()
}

unsafe fn status_font(hwnd_font_slot: &mut Option<(i32, Font)>, scale: f32) -> HFONT {
    let dpi = (scale * 96.0).round() as i32;
    if hwnd_font_slot
        .as_ref()
        .is_none_or(|(made_for, _)| *made_for != dpi)
    {
        let font = gdi::create_font("Segoe UI", -(12.0 * scale).round() as i32, false);
        *hwnd_font_slot = Some((dpi, font));
    }
    hwnd_font_slot
        .as_ref()
        .map_or(HFONT::default(), |(_, font)| font.0)
}

unsafe fn measure_text_width(dc: HDC, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT::default();
    DrawTextW(
        dc,
        &mut wide,
        &mut rc,
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
    );
    (rc.right - rc.left).max(0)
}

pub unsafe fn draw(dc: HDC, state: &mut ViewerState, bar: RECT, rendered: &str) {
    draw_with_font(
        dc,
        state.hwnd,
        state.dark_mode,
        &mut state.status_font,
        bar,
        rendered,
    );
}

pub unsafe fn draw_with_font(
    dc: HDC,
    hwnd: HWND,
    dark_mode: bool,
    font_slot: &mut Option<(i32, Font)>,
    bar: RECT,
    rendered: &str,
) {
    let palette = palette(dark_mode);
    let border = RECT {
        bottom: (bar.top + 1).min(bar.bottom),
        ..bar
    };
    let body = RECT {
        top: border.bottom,
        ..bar
    };
    gdi::fill(dc, border, palette.border);
    gdi::fill(dc, body, palette.bg);

    let segments = split_segments(rendered);
    if segments.is_empty() || body.right <= body.left || body.bottom <= body.top {
        return;
    }

    let scale = gdi::dpi_scale(hwnd);
    let font = status_font(font_slot, scale);
    let old_font = SelectObject(dc, font.into());
    let text_widths: Vec<i32> = segments
        .iter()
        .map(|seg| measure_text_width(dc, seg))
        .collect();
    SelectObject(dc, old_font);

    let pad_x = (10.0 * scale).round() as i32;
    let min_first = (80.0 * scale).round() as i32;
    let min_other = (44.0 * scale).round() as i32;
    let inset_y = (5.0 * scale).round() as i32;
    let spans = layout_panes(bar.right - bar.left, &text_widths, pad_x, min_first, min_other);

    let flags = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX;
    for (i, (left, right)) in spans.into_iter().enumerate() {
        if i > 0 {
            let div_top = (body.top + inset_y).min(body.bottom);
            let div_bottom = (body.bottom - inset_y).max(div_top);
            let div = RECT {
                left: bar.left + left,
                top: div_top,
                right: bar.left + left + 1,
                bottom: div_bottom,
            };
            gdi::fill(dc, div, palette.divider);
        }
        let text_left = bar.left + left + pad_x;
        let text_right = bar.left + right - pad_x;
        if text_right > text_left {
            let rect = RECT {
                left: text_left,
                top: body.top,
                right: text_right,
                bottom: body.bottom,
            };
            gdi::text(dc, rect, &segments[i], Some(font), palette.text, flags);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_segments_and_unescapes_double_pipes() {
        assert_eq!(
            split_segments("a.jpg | 1920 × 1080 | | 100% || ok |\nline2"),
            vec!["a.jpg", "1920 × 1080", "100% | ok", "line2"]
        );
        assert!(split_segments(" |   | ").is_empty());
        assert_eq!(split_segments("only"), vec!["only"]);
        assert_eq!(split_segments("a\r\nb | c"), vec!["a  b", "c"]);
    }

    #[test]
    fn layout_panes_fits_all_when_wide_enough() {
        let spans = layout_panes(500, &[100, 60, 40], 10, 80, 44);
        assert_eq!(spans, vec![(0, 120), (120, 200), (200, 260)]);
    }

    #[test]
    fn layout_panes_shrinks_first_pane_before_others() {
        // Natural widths: 220, 100, 80 (total 400). Bar = 320 -> excess 80 absorbed by pane 0.
        let spans = layout_panes(320, &[200, 80, 60], 10, 80, 44);
        assert_eq!(spans, vec![(0, 140), (140, 240), (240, 320)]);
    }

    #[test]
    fn layout_panes_shrinks_secondary_panes_after_first_hits_min() {
        // Natural widths: 220, 120, 100 (total 440). Bar = 260.
        // Pane 0 shrinks 220 -> 80 (saves 140, remaining excess 40).
        // Pane 1 shrinks 120 -> 90, pane 2 shrinks 100 -> 90 (saves 40).
        let spans = layout_panes(260, &[200, 100, 80], 10, 80, 44);
        assert_eq!(spans, vec![(0, 80), (80, 170), (170, 260)]);
    }

    #[test]
    fn layout_panes_drops_trailing_panes_when_ultra_narrow() {
        // Min widths: 80, 44, 44 (total 168). Bar = 130 -> drops pane 2.
        let spans = layout_panes(130, &[200, 100, 80], 10, 80, 44);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0], (0, 80));
        assert_eq!(spans[1], (80, 124));

        // Even narrower than min_first: keeps clamped pane 0.
        let spans = layout_panes(50, &[200, 100], 10, 80, 44);
        assert_eq!(spans, vec![(0, 50)]);
    }

    #[test]
    fn height_px_hides_in_tiny_windows() {
        assert_eq!(height_px(1.0, 52), 0);
        assert_eq!(height_px(1.0, 53), 26);
        assert_eq!(height_px(1.5, 78), 0);
        assert_eq!(height_px(1.5, 79), 39);
        assert_eq!(media_height_px(1.0, 92), 0);
        assert_eq!(media_height_px(1.0, 93), 26);
    }

    #[test]
    fn palette_follows_tc_dark_mode() {
        let dark = palette(true);
        let light = palette(false);
        assert_eq!(dark.bg, 0x0020_2020);
        assert_eq!(light.bg, 0x00F0_F0F0);
        assert_ne!(dark.text, light.text);
    }
}
