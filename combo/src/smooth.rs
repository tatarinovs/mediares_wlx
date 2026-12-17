//! Bicubic enlarging into the GDI paint buffer: WIC for fitted images and Direct2D for zooming.

use std::cell::RefCell;

use mediares_core::mf_init::ComScope;
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1DCRenderTarget, ID2D1DeviceContext, ID2D1Factory,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    SetStretchBltMode, StretchDIBits, COLORONCOLOR, DIB_RGB_COLORS, HDC, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGR, IWICImagingFactory,
    WICBitmapInterpolationModeHighQualityCubic,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::image_cache::DecodedImage;

/// Pictures are opaque BGRA (transparency is already flattened onto the background).
const FORMAT: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_IGNORE,
};
/// 96 DPI: one Direct2D unit is one pixel of the buffer.
const DPI: f32 = 96.0;
const MAX_CACHED_SIDE: u32 = 4096;
const MAX_FITTED_BYTES: u32 = 32 * 1024 * 1024;

thread_local! {
    /// Painting happens on the window's thread; the target is reused between paints.
    static TARGET: RefCell<Target> = const { RefCell::new(Target(None)) };
    static FITTED: RefCell<Option<FittedBitmap>> = const { RefCell::new(None) };
    static WIC: RefCell<WicFactory> = const { RefCell::new(WicFactory(None)) };
}

struct WicFactory(Option<(IWICImagingFactory, ComScope)>);

impl Drop for WicFactory {
    /// Release under loader lock risks deadlock, matching [`Target::drop`].
    fn drop(&mut self) {
        if let Some((factory, com)) = self.0.take() {
            std::mem::forget(factory);
            std::mem::forget(com);
        }
    }
}

struct FittedBitmap {
    image_id: u64,
    size: (u32, u32),
    pixels: Vec<u8>,
}

impl FittedBitmap {
    fn new(img: &DecodedImage, size: (u32, u32)) -> Option<Self> {
        let pitch = size.0.checked_mul(4)?;
        let bytes = pitch.checked_mul(size.1)?;
        if bytes == 0 || bytes > MAX_FITTED_BYTES {
            return None;
        }
        let scaler = WIC.with_borrow_mut(|WicFactory(slot)| -> Option<_> {
            if slot.is_none() {
                let com = ComScope::new();
                let factory: IWICImagingFactory = unsafe {
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?
                };
                *slot = Some((factory, com));
            }
            let factory = &slot.as_ref()?.0;
            unsafe {
                let source = factory
                    .CreateBitmapFromMemory(
                        img.width,
                        img.height,
                        &GUID_WICPixelFormat32bppBGR,
                        img.width.checked_mul(4)?,
                        &img.bgra,
                    )
                    .ok()?;
                let scaler = factory.CreateBitmapScaler().ok()?;
                // This filter is available from Windows 10. The caller can fall back to Direct2D.
                scaler
                    .Initialize(
                        &source,
                        size.0,
                        size.1,
                        WICBitmapInterpolationModeHighQualityCubic,
                    )
                    .ok()?;
                Some(scaler)
            }
        })?;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(bytes as usize).ok()?;
        pixels.resize(bytes as usize, 0);
        unsafe {
            scaler
                .CopyPixels(std::ptr::null(), pitch, &mut pixels)
                .ok()?
        };
        Some(Self {
            image_id: img.id,
            size,
            pixels,
        })
    }
}

/// Blits a whole fitted image. The GDI paint buffer already clips to the dirty rectangle.
pub unsafe fn draw_fitted(dc: HDC, img: &DecodedImage, dest: RECT) -> bool {
    let (width, height) = (dest.right - dest.left, dest.bottom - dest.top);
    let size = (width as u32, height as u32);
    FITTED.with_borrow_mut(|cache| {
        if !cache
            .as_ref()
            .is_some_and(|b| b.image_id == img.id && b.size == size)
        {
            // Drop the old buffer before resizing so only one fitted bitmap occupies memory.
            *cache = None;
            *cache = FittedBitmap::new(img, size);
        }
        let Some(bitmap) = cache.as_ref() else {
            return false;
        };
        let info = crate::gdi::bitmap_info(size.0, -height);
        SetStretchBltMode(dc, COLORONCOLOR);
        StretchDIBits(
            dc,
            dest.left,
            dest.top,
            width,
            height,
            0,
            0,
            width,
            height,
            Some(bitmap.pixels.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        ) > 0
    })
}

struct CachedBitmap {
    image_id: u64,
    bitmap: ID2D1Bitmap,
}

struct CachedTarget {
    bitmaps: [Option<CachedBitmap>; 2],
    context: Option<ID2D1DeviceContext>,
    rt: ID2D1DCRenderTarget,
}

struct Target(Option<CachedTarget>);

impl Drop for Target {
    /// Thread-local destructors run when TC unloads the DLL, under the loader lock: releasing
    /// Direct2D there calls into the graphics driver, which waits for its own threads, which wait
    /// for the loader lock — TC hangs on exit. [`release`] frees the target before that; whatever
    /// is left at unload is leaked.
    fn drop(&mut self) {
        if let Some(cached) = self.0.take() {
            for slot in cached.bitmaps {
                std::mem::forget(slot);
            }
            std::mem::forget(cached.context);
            std::mem::forget(cached.rt);
        }
    }
}

/// Frees this thread's smoothing buffers; called when a viewer window closes.
pub fn release() {
    let _ = TARGET.try_with(|target| target.borrow_mut().0 = None);
    let _ = FITTED.try_with(|cache| cache.borrow_mut().take());
    let _ = WIC.try_with(|wic| wic.borrow_mut().0 = None);
}

fn create_target() -> Option<CachedTarget> {
    unsafe {
        let factory: ID2D1Factory =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
        let rt = factory
            .CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: FORMAT,
                dpiX: DPI,
                dpiY: DPI,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            })
            .ok()?;
        let context = rt.cast::<ID2D1DeviceContext>().ok();
        Some(CachedTarget {
            bitmaps: [None, None],
            context,
            rt,
        })
    }
}

/// Draws source columns / rows `(start, len)` of `img` onto destination `(start, len)` spans of
/// `dc`, clipped to `bounds`. Returns false if Direct2D failed; the caller then draws with GDI.
pub unsafe fn draw(
    dc: HDC,
    img: &DecodedImage,
    (sx, sw, dx, dw): (i32, i32, i32, i32),
    (sy, sh, dy, dh): (i32, i32, i32, i32),
    bounds: RECT,
) -> bool {
    // Bind only the part the picture covers: Direct2D writes back the whole bound rectangle.
    let bound = RECT {
        left: dx.max(bounds.left),
        top: dy.max(bounds.top),
        right: (dx + dw).min(bounds.right),
        bottom: (dy + dh).min(bounds.bottom),
    };
    if bound.right <= bound.left || bound.bottom <= bound.top || sw <= 0 || sh <= 0 {
        return true;
    }
    let ok = TARGET.with_borrow_mut(|Target(target)| {
        if target.is_none() {
            *target = create_target();
        }
        let Some(cached) = target.as_mut() else {
            return false;
        };
        let ok = render(cached, dc, img, (sx, sy, sw, sh), bound, (dx, dy, dw, dh));
        if !ok {
            // A lost device (or anything else): start afresh next time.
            *target = None;
        }
        ok
    });
    ok
}

unsafe fn render(
    cached: &mut CachedTarget,
    dc: HDC,
    img: &DecodedImage,
    (sx, sy, sw, sh): (i32, i32, i32, i32),
    bound: RECT,
    (dx, dy, dw, dh): (i32, i32, i32, i32),
) -> bool {
    if cached.rt.BindDC(dc, &bound).is_err() {
        return false;
    }
    let pitch = img.width as usize * 4;
    let start = sy as usize * pitch + sx as usize * 4;
    let needed = start + (sh as usize - 1) * pitch + sw as usize * 4;
    if needed > img.bgra.len() {
        return false;
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: FORMAT,
        dpiX: DPI,
        dpiY: DPI,
    };
    let can_cache = img.width <= MAX_CACHED_SIDE
        && img.height <= MAX_CACHED_SIDE
        && img.bgra.len() >= img.height as usize * pitch;
    cached.rt.BeginDraw();
    let temp;
    let (bitmap, src_rect): (Option<&ID2D1Bitmap>, Option<D2D_RECT_F>) = if can_cache {
        if cached.bitmaps[1].as_ref().is_some_and(|b| b.image_id == img.id) {
            cached.bitmaps.swap(0, 1);
        } else if !cached.bitmaps[0].as_ref().is_some_and(|b| b.image_id == img.id) {
            cached.bitmaps[1] = cached.bitmaps[0].take();
            cached.bitmaps[0] = cached
                .rt
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: img.width,
                        height: img.height,
                    },
                    Some(img.bgra.as_ptr() as *const _),
                    pitch as u32,
                    &props,
                )
                .ok()
                .map(|bitmap| CachedBitmap {
                    image_id: img.id,
                    bitmap,
                });
        }
        let src = D2D_RECT_F {
            left: sx as f32,
            top: sy as f32,
            right: (sx + sw) as f32,
            bottom: (sy + sh) as f32,
        };
        (cached.bitmaps[0].as_ref().map(|b| &b.bitmap), Some(src))
    } else {
        temp = cached
            .rt
            .CreateBitmap(
                D2D_SIZE_U {
                    width: sw as u32,
                    height: sh as u32,
                },
                Some(img.bgra[start..].as_ptr() as *const _),
                pitch as u32,
                &props,
            )
            .ok();
        (temp.as_ref(), None)
    };
    let had_bitmap = bitmap.is_some();
    if let Some(bitmap) = bitmap {
        // Relative to the bound rectangle, which is the target's origin.
        let dest = D2D_RECT_F {
            left: (dx - bound.left) as f32,
            top: (dy - bound.top) as f32,
            right: (dx + dw - bound.left) as f32,
            bottom: (dy + dh - bound.top) as f32,
        };
        let src = src_rect.as_ref().map(|r| r as *const D2D_RECT_F);
        match cached.context.as_ref() {
            Some(context) => context.DrawBitmap(
                bitmap,
                Some(&dest),
                1.0,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                src,
                None,
            ),
            // Windows 7 without the platform update: bilinear.
            None => cached.rt.DrawBitmap(
                bitmap,
                Some(&dest),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                src,
            ),
        }
    }
    cached.rt.EndDraw(None, None).is_ok() && had_bitmap
}
