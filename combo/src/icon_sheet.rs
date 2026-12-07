//! All ICO variants at native size, with dimensions in a grid.
use crate::{
    gdi,
    image_cache::{self, DecodeOptions, DecodedImage},
};
use mediares_core::icons::IconFile;
use std::path::Path;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;

pub fn decode(
    path: &Path,
    options: DecodeOptions,
    cancelled: &dyn Fn() -> bool,
) -> Option<DecodedImage> {
    let icons = IconFile::open(path)?;
    let columns = icons.entries.len().min(4) as u32;
    let rows = (icons.entries.len() as u32).div_ceil(columns);
    let cell_w = icons.entries.iter().map(|e| e.width).max()?.max(120) + 24;
    let cell_h = icons.entries.iter().map(|e| e.height).max()? + 52;
    // Reserve the outer right and bottom lines. Neighbors share a one-pixel border.
    let (width, height) = (columns * cell_w + 1, rows * cell_h + 1);
    if !mediares_core::image_decode::valid_dimensions(width, height) {
        return None;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(
            Some(dc),
            &gdi::bitmap_info(width, -(height as i32)),
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        );
        let Ok(bitmap) = bitmap else {
            let _ = DeleteDC(dc);
            return None;
        };
        let old = SelectObject(dc, bitmap.into());
        gdi::fill(
            dc,
            gdi::rect(width as i32, height as i32),
            options.background,
        );
        let font = gdi::create_font("Segoe UI", -14, false);
        let r = options.background & 255;
        let g = (options.background >> 8) & 255;
        let b = (options.background >> 16) & 255;
        let text = if r + g + b > 384 { 0x202020 } else { 0xe0e0e0 };
        let border = if text == 0x202020 { 0xc0c0c0 } else { 0x404040 };
        let mut decoded = 0;
        for (index, entry) in icons.entries.iter().enumerate() {
            if cancelled() {
                break;
            }
            let x = index as u32 % columns * cell_w;
            let y = index as u32 / columns * cell_h;
            let interior = RECT {
                left: x as i32 + 1,
                top: y as i32 + 1,
                right: (x + cell_w) as i32,
                bottom: (y + cell_h) as i32,
            };
            gdi::fill(
                dc,
                RECT {
                    left: interior.left - 1,
                    top: interior.top - 1,
                    right: interior.right + 1,
                    bottom: interior.bottom + 1,
                },
                border,
            );
            gdi::fill(dc, interior, options.background);
            let label = match icons.decode(entry) {
                Some(img) => {
                    let frame = image_cache::to_bgra_ex(
                        img,
                        options.background,
                        options.checkerboard,
                        false,
                    );
                    let at = RECT {
                        left: (x + (cell_w - entry.width) / 2) as i32,
                        top: (y + (cell_h - 28 - entry.height) / 2) as i32,
                        right: (x + (cell_w + entry.width) / 2) as i32,
                        bottom: (y + (cell_h - 28 + entry.height) / 2) as i32,
                    };
                    crate::image_view::draw_fitted(dc, &frame, at, false);
                    decoded += 1;
                    format!("{} × {}", entry.width, entry.height)
                }
                None => format!("{} × {} · ?", entry.width, entry.height),
            };
            gdi::text(
                dc,
                RECT {
                    left: x as i32,
                    top: (y + cell_h - 26) as i32,
                    right: (x + cell_w) as i32,
                    bottom: (y + cell_h) as i32,
                },
                &label,
                Some(font.0),
                text,
                DT_CENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        let len = width as usize * height as usize * 4;
        let mut pixels = Vec::new();
        if decoded > 0
            && !cancelled()
            && !bits.is_null()
            && GdiFlush().as_bool()
            && pixels.try_reserve_exact(len).is_ok()
        {
            pixels.extend_from_slice(std::slice::from_raw_parts(bits.cast::<u8>(), len));
        }
        SelectObject(dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        if pixels.is_empty() {
            return None;
        }
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Some(DecodedImage {
            id: DecodedImage::next_id(),
            width,
            height,
            full: (width, height),
            bgra: pixels,
            is_preview: false,
            pages: 1,
            exif: None,
        })
    }
}
