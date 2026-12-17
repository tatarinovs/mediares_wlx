//! RGB + luminance histogram computed from a `DecodedImage` and drawn with GDI.

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreatePen, DeleteObject, SelectObject, SetStretchBltMode, StretchDIBits, COLORONCOLOR,
    DIB_RGB_COLORS, HDC, PS_SOLID, SRCCOPY,
};

use crate::gdi;
use crate::image_cache::DecodedImage;

const CHART_W: usize = 256;
const CHART_H: usize = 96;
const PAD: i32 = 4;
const MARGIN: i32 = 12;

pub struct Histogram {
    pub image_id: u64,
    #[cfg(test)]
    pub r: [u32; 256],
    #[cfg(test)]
    pub g: [u32; 256],
    #[cfg(test)]
    pub b: [u32; 256],
    #[cfg(test)]
    pub luma: [u32; 256],
    #[cfg(test)]
    pub peak: u32,
    chart: Vec<u8>,
}

impl Histogram {
    pub fn compute(img: &DecodedImage) -> Self {
        let mut r = [0u32; 256];
        let mut g = [0u32; 256];
        let mut b = [0u32; 256];
        let mut luma = [0u32; 256];
        for px in img.bgra.as_chunks::<4>().0 {
            let (pb, pg, pr) = (px[0] as usize, px[1] as usize, px[2] as usize);
            b[pb] += 1;
            g[pg] += 1;
            r[pr] += 1;
            let y = (54 * pr + 183 * pg + 19 * pb) >> 8;
            luma[y.min(255)] += 1;
        }
        let interior_peak = (1..255)
            .map(|i| r[i].max(g[i]).max(b[i]).max(luma[i]))
            .max()
            .unwrap_or(0);
        let peak = if interior_peak > 0 {
            interior_peak
        } else {
            (0..256)
                .map(|i| r[i].max(g[i]).max(b[i]).max(luma[i]))
                .max()
                .unwrap_or(1)
                .max(1)
        };
        let chart = render_chart(&r, &g, &b, &luma, peak);
        Self {
            image_id: img.id,
            #[cfg(test)]
            r,
            #[cfg(test)]
            g,
            #[cfg(test)]
            b,
            #[cfg(test)]
            luma,
            #[cfg(test)]
            peak,
            chart,
        }
    }
}

/// Pre-renders the 256x96 top-down BGRA chart bitmap once per image decode instead of every paint.
fn render_chart(
    r: &[u32; 256],
    g: &[u32; 256],
    b: &[u32; 256],
    luma: &[u32; 256],
    peak: u32,
) -> Vec<u8> {
    let mut bgra = vec![0x18u8; CHART_W * CHART_H * 4];
    for px in bgra.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    // Vertical quarter guide lines at 25%, 50%, 75%.
    for gx in [64usize, 128, 192] {
        for y in 0..CHART_H {
            let i = (y * CHART_W + gx) * 4;
            bgra[i] = 0x28;
            bgra[i + 1] = 0x28;
            bgra[i + 2] = 0x28;
        }
    }

    let peak = f64::from(peak.max(1));
    let bar_h = |count: u32| -> usize {
        ((f64::from(count) / peak).min(1.0) * (CHART_H as f64 - 1.0)).round() as usize
    };
    let mut prev_luma_y: Option<usize> = None;
    for x in 0..CHART_W {
        let rh = bar_h(r[x]);
        let gh = bar_h(g[x]);
        let bh = bar_h(b[x]);
        for dy in 0..rh.max(gh).max(bh) {
            let y = CHART_H - 1 - dy;
            let i = (y * CHART_W + x) * 4;
            if dy < bh {
                bgra[i] = bgra[i].saturating_add(0xA0);
            }
            if dy < gh {
                bgra[i + 1] = bgra[i + 1].saturating_add(0xA0);
            }
            if dy < rh {
                bgra[i + 2] = bgra[i + 2].saturating_add(0xA0);
            }
        }
        let lh = bar_h(luma[x]);
        let ly = CHART_H - 1 - lh;
        let (y0, y1) = match prev_luma_y {
            Some(py) => (py.min(ly), py.max(ly)),
            None => (ly, ly),
        };
        for y in y0..=y1 {
            let i = (y * CHART_W + x) * 4;
            bgra[i] = 0xF0;
            bgra[i + 1] = 0xF0;
            bgra[i + 2] = 0xF0;
        }
        prev_luma_y = Some(ly);
    }
    bgra
}

pub unsafe fn draw(dc: HDC, hist: &Histogram, client: RECT, scale: f32, loading_visible: bool) {
    let pad = (PAD as f32 * scale).round() as i32;
    let margin = (MARGIN as f32 * scale).round() as i32;
    let cw = (CHART_W as f32 * scale).round() as i32;
    let ch = (CHART_H as f32 * scale).round() as i32;
    let box_w = cw + pad * 2;
    let box_h = ch + pad * 2;
    let bottom_offset = if loading_visible {
        margin + (36.0 * scale).round() as i32
    } else {
        margin
    };
    let box_rect = RECT {
        left: (client.right - margin - box_w).max(margin),
        top: (client.bottom - bottom_offset - box_h).max(margin),
        right: (client.right - margin).max(margin + 1),
        bottom: (client.bottom - bottom_offset).max(margin + 1),
    };
    if box_rect.right - box_rect.left < pad * 2 + 8 || box_rect.bottom - box_rect.top < pad * 2 + 8
    {
        return;
    }

    gdi::fill(dc, box_rect, 0x0018_1818);
    let pen = CreatePen(PS_SOLID, 1, COLORREF(0x0050_5050));
    let old_pen = SelectObject(dc, pen.into());
    let old_brush = SelectObject(
        dc,
        windows::Win32::Graphics::Gdi::GetStockObject(
            windows::Win32::Graphics::Gdi::NULL_BRUSH,
        ),
    );
    let _ = windows::Win32::Graphics::Gdi::Rectangle(
        dc,
        box_rect.left,
        box_rect.top,
        box_rect.right,
        box_rect.bottom,
    );
    SelectObject(dc, old_brush);
    SelectObject(dc, old_pen);
    let _ = DeleteObject(pen.into());

    let dst_w = box_rect.right - box_rect.left - pad * 2;
    let dst_h = box_rect.bottom - box_rect.top - pad * 2;
    let bmi = gdi::bitmap_info(CHART_W as u32, -(CHART_H as i32));
    SetStretchBltMode(dc, COLORONCOLOR);
    StretchDIBits(
        dc,
        box_rect.left + pad,
        box_rect.top + pad,
        dst_w,
        dst_h,
        0,
        0,
        CHART_W as i32,
        CHART_H as i32,
        Some(hist.chart.as_ptr() as *const _),
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img_with(bgra: Vec<u8>, w: u32, h: u32) -> DecodedImage {
        DecodedImage {
            id: 42,
            width: w,
            height: h,
            full: (w, h),
            bgra,
            is_preview: false,
            pages: 1,
            exif: None,
        }
    }

    #[test]
    fn computes_rgb_luma_and_ignores_clipped_peaks() {
        // 4 pixels at bin 255 (clipped) and 2 pixels at RGB(100, 150, 200).
        let mut bgra = Vec::new();
        for _ in 0..4 {
            bgra.extend_from_slice(&[255, 255, 255, 255]);
        }
        for _ in 0..2 {
            bgra.extend_from_slice(&[200, 150, 100, 255]);
        }
        let hist = Histogram::compute(&img_with(bgra, 6, 1));
        assert_eq!(hist.image_id, 42);
        assert_eq!(hist.r[100], 2);
        assert_eq!(hist.g[150], 2);
        assert_eq!(hist.b[200], 2);
        assert_eq!(hist.r[255], 4);
        // Interior peak is 2 (clipped 255 bin of 4 does not crush the middle bins).
        assert_eq!(hist.peak, 2);
        let expected_luma = (54 * 100 + 183 * 150 + 19 * 200) >> 8;
        assert_eq!(hist.luma[expected_luma], 2);
    }

    #[test]
    fn pure_white_falls_back_to_edge_peak() {
        let bgra = vec![255, 255, 255, 255, 255, 255, 255, 255];
        let hist = Histogram::compute(&img_with(bgra, 2, 1));
        assert_eq!(hist.peak, 2);
    }
}
