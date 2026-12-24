//! GDI plumbing shared by the viewer's painting code and the dialogs.

use std::cell::RefCell;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EnumFontFamiliesExW, FillRect, GdiFlush,
    GetDC, IntersectClipRect, Polygon, ReleaseDC, SelectClipRgn, SelectObject, SetBkMode,
    SetDCBrushColor, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS,
    DC_BRUSH, DEFAULT_CHARSET, DEFAULT_QUALITY, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, FW_BOLD,
    FW_NORMAL, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, LOGFONTW, NULL_PEN, OUT_DEFAULT_PRECIS,
    SRCCOPY, TEXTMETRICW, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    LoadCursorW, RegisterClassExW, IDC_ARROW, WNDCLASSEXW, WNDCLASS_STYLES, WNDPROC,
};

use crate::module;

/// Owned GDI object, deleted on drop.
pub struct GdiObject<T: Into<HGDIOBJ> + Copy>(pub T);

impl<T: Into<HGDIOBJ> + Copy> Drop for GdiObject<T> {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

pub type Font = GdiObject<HFONT>;
pub type Brush = GdiObject<HBRUSH>;

/// `height` in logical units (negative: character height, as `CreateFontW` takes it).
pub unsafe fn create_font(face: &str, height: i32, bold: bool) -> Font {
    let weight = if bold { FW_BOLD } else { FW_NORMAL };
    GdiObject(CreateFontW(
        height,
        0,
        0,
        0,
        weight.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        DEFAULT_QUALITY,
        0,
        &HSTRING::from(face),
    ))
}

unsafe extern "system" fn enum_font_proc(
    lpelfe: *const LOGFONTW,
    _lpntme: *const TEXTMETRICW,
    _font_type: u32,
    lparam: LPARAM,
) -> i32 {
    if lpelfe.is_null() || lparam.0 == 0 {
        return 1;
    }
    let fonts = &mut *(lparam.0 as *mut Vec<String>);
    let face = &(*lpelfe).lfFaceName;
    let len = face.iter().position(|&c| c == 0).unwrap_or(face.len());
    let name = String::from_utf16_lossy(&face[..len]);
    let name = name.trim();
    if !name.is_empty() && !name.starts_with('@') {
        fonts.push(name.to_owned());
    }
    1
}

/// Returns all installed horizontal font family names, sorted and deduplicated case-insensitively.
pub unsafe fn installed_fonts() -> Vec<String> {
    let dc = GetDC(None);
    if dc.is_invalid() {
        return Vec::new();
    }
    let lf = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    let mut fonts = Vec::<String>::new();
    EnumFontFamiliesExW(
        dc,
        &lf,
        Some(enum_font_proc),
        LPARAM(&mut fonts as *mut _ as isize),
        0,
    );
    ReleaseDC(None, dc);
    fonts.sort_by(|a, b| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });
    fonts.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    fonts
}

pub unsafe fn solid_brush(color: u32) -> Brush {
    GdiObject(CreateSolidBrush(COLORREF(color)))
}

/// Registers a window class on this DLL; repeated calls fail harmlessly.
pub unsafe fn register_class(
    name: PCWSTR,
    proc: WNDPROC,
    style: WNDCLASS_STYLES,
    background: HBRUSH,
) {
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style,
        lpfnWndProc: proc,
        hInstance: module(),
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        hbrBackground: background,
        lpszClassName: name,
        ..Default::default()
    };
    RegisterClassExW(&wc);
}

/// Scale of the window's DPI relative to 96.
pub fn dpi_scale(hwnd: HWND) -> f32 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 1.0,
        dpi => dpi as f32 / 96.0,
    }
}

/// `(0, 0) - (width, height)`.
pub fn rect(width: i32, height: i32) -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    }
}

/// Width and height of `r`.
pub fn size(r: RECT) -> (f32, f32) {
    ((r.right - r.left) as f32, (r.bottom - r.top) as f32)
}

pub fn contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub unsafe fn fill(dc: HDC, r: RECT, color: u32) {
    let brush = windows::Win32::Graphics::Gdi::GetStockObject(DC_BRUSH);
    let old = SetDCBrushColor(dc, COLORREF(color));
    FillRect(dc, &r, HBRUSH(brush.0));
    if old.0 != 0xFFFF_FFFF {
        let _ = SetDCBrushColor(dc, old);
    }
}

/// A filled polygon without an outline.
pub unsafe fn polygon(dc: HDC, points: &[POINT], color: u32) {
    let old_color = SetDCBrushColor(dc, COLORREF(color));
    let old_brush = SelectObject(dc, windows::Win32::Graphics::Gdi::GetStockObject(DC_BRUSH));
    let old_pen = SelectObject(dc, windows::Win32::Graphics::Gdi::GetStockObject(NULL_PEN));
    let _ = Polygon(dc, points);
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    if old_color.0 != 0xFFFF_FFFF {
        let _ = SetDCBrushColor(dc, old_color);
    }
}

/// Text in `r` with a transparent background; `font` (if any) is selected for the call only.
pub unsafe fn text(
    dc: HDC,
    r: RECT,
    s: &str,
    font: Option<HFONT>,
    color: u32,
    flags: DRAW_TEXT_FORMAT,
) {
    // An empty Vec's pointer is dangling, and DrawTextW reads the first char even at length 0.
    if s.is_empty() {
        return;
    }
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    let mut rc = r;
    let old = font.map(|f| SelectObject(dc, f.into()));
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(color));
    DrawTextW(dc, &mut wide, &mut rc, flags);
    if let Some(old) = old {
        SelectObject(dc, old);
    }
}

/// Renders into a top-down 32bpp DIB section and returns an opaque BGRA image if `draw` returns
/// `true`.
pub unsafe fn render_to_dib(
    width: u32,
    height: u32,
    draw: impl FnOnce(HDC) -> bool,
) -> Option<crate::image_cache::DecodedImage> {
    let h = i32::try_from(height).ok().filter(|&h| h > 0)?;
    i32::try_from(width).ok().filter(|&w| w > 0)?;
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let mut bits = std::ptr::null_mut();
    let Ok(bitmap) = CreateDIBSection(
        Some(dc),
        &bitmap_info(width, -h),
        DIB_RGB_COLORS,
        &mut bits,
        None,
        0,
    ) else {
        let _ = DeleteDC(dc);
        return None;
    };
    let old = SelectObject(dc, bitmap.into());
    let keep = draw(dc);
    let len = width as usize * height as usize * 4;
    let mut pixels = Vec::new();
    if keep && !bits.is_null() && GdiFlush().as_bool() && pixels.try_reserve_exact(len).is_ok() {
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
    Some(crate::image_cache::DecodedImage {
        id: crate::image_cache::DecodedImage::next_id(),
        width,
        height,
        full: (width, height),
        bgra: pixels,
        is_preview: false,
        pages: 1,
        exif: None,
    })
}

/// Header of a 32-bit BGRA DIB; negative `height` means top-down rows.
pub fn bitmap_info(width: u32, height: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A memory DC with a bitmap of `size` selected into it.
struct BackBuffer {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    size: (i32, i32),
}

impl BackBuffer {
    unsafe fn new(hdc: HDC, width: i32, height: i32) -> Option<Self> {
        let dc = CreateCompatibleDC(Some(hdc));
        if dc.is_invalid() {
            return None;
        }
        let bitmap = CreateCompatibleBitmap(hdc, width, height);
        if bitmap.is_invalid() {
            let _ = DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, bitmap.into());
        Some(Self {
            dc,
            bitmap,
            old,
            size: (width, height),
        })
    }
}

impl Drop for BackBuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The last few back buffers of this thread, most recently used last.
struct BackBuffers(Vec<BackBuffer>);

impl Drop for BackBuffers {
    /// Thread-local destructors run when TC unloads the DLL, under the loader lock: whatever
    /// [`release_buffers`] didn't free is left to the process.
    fn drop(&mut self) {
        std::mem::forget(std::mem::take(&mut self.0));
    }
}

/// The viewer, its panel and a dialog may paint in turn, each at its own size.
const KEPT_BUFFERS: usize = 3;

thread_local! {
    static BUFFERS: RefCell<BackBuffers> = const { RefCell::new(BackBuffers(Vec::new())) };
}

/// Frees this thread's back buffers; called when a viewer window closes.
pub fn release_buffers() {
    let _ = BUFFERS.try_with(|b| b.borrow_mut().0.clear());
}

/// Double-buffered painting of a `width` x `height` surface: `paint` draws into a memory DC
/// clipped to `dirty`, and that part is copied to `hdc`. The buffer is kept for the next paint
/// of the same size: panning repaints on every mouse move, and a window-sized bitmap (33 MB at
/// 4K) made and freed each time costs more than the drawing.
pub unsafe fn with_buffer(hdc: HDC, width: i32, height: i32, dirty: RECT, paint: impl FnOnce(HDC)) {
    if width <= 0 || height <= 0 {
        return;
    }
    let kept = BUFFERS
        .try_with(|b| {
            let list = &mut b.borrow_mut().0;
            let pos = list.iter().position(|buf| buf.size == (width, height))?;
            Some(list.remove(pos))
        })
        .ok()
        .flatten();
    let Some(buffer) = kept.or_else(|| BackBuffer::new(hdc, width, height)) else {
        return;
    };
    let mem = buffer.dc;
    IntersectClipRect(mem, dirty.left, dirty.top, dirty.right, dirty.bottom);
    paint(mem);
    let _ = BitBlt(
        hdc,
        dirty.left,
        dirty.top,
        dirty.right - dirty.left,
        dirty.bottom - dirty.top,
        Some(mem),
        dirty.left,
        dirty.top,
        SRCCOPY,
    );
    SelectClipRgn(mem, None);
    let _ = BUFFERS.try_with(|b| {
        let list = &mut b.borrow_mut().0;
        list.push(buffer);
        if list.len() > KEPT_BUFFERS {
            list.remove(0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_fonts_are_non_empty_sorted_unique_and_horizontal() {
        let fonts = unsafe { installed_fonts() };
        assert!(!fonts.is_empty());
        assert!(fonts.iter().all(|f| !f.is_empty() && !f.starts_with('@')));
        for pair in fonts.windows(2) {
            let a = pair[0].to_ascii_lowercase();
            let b = pair[1].to_ascii_lowercase();
            assert!(a < b, "expected sorted unique fonts: {pair:?}");
        }
    }
}
