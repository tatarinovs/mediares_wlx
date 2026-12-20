//! Photo decoding shared by WDX hashing and the WLX viewer: the `image` crate for standard
//! formats, WIC for TIFF/HEIC/AVIF/JXL/JXR/DDS (and whatever `image` fails on), Direct2D for SVG, plus
//! embedded previews for RAW/PSD, and an optional external decoder (libmpv in the viewer).
//! All paths go through the same memory limits.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

use crate::probe::MediaType;

/// Largest decoded image we accept (pixels). Bounds memory inside the host process.
#[cfg(target_pointer_width = "32")]
pub const MAX_PIXELS: u64 = 64_000_000;
#[cfg(not(target_pointer_width = "32"))]
pub const MAX_PIXELS: u64 = 200_000_000;
#[cfg(target_pointer_width = "32")]
pub const MAX_DIMENSION: u32 = 16_384;
#[cfg(not(target_pointer_width = "32"))]
pub const MAX_DIMENSION: u32 = 32_768;
#[cfg(target_pointer_width = "32")]
const MAX_DECODER_ALLOC: u64 = 256 * 1024 * 1024;
#[cfg(not(target_pointer_width = "32"))]
const MAX_DECODER_ALLOC: u64 = 1024 * 1024 * 1024;
/// Encoded previews are bounded independently from their decoded dimensions.
pub const MAX_ENCODED_BYTES: usize = 256 * 1024 * 1024;

pub fn valid_dimensions(w: u32, h: u32) -> bool {
    w > 0
        && h > 0
        && w <= MAX_DIMENSION
        && h <= MAX_DIMENSION
        && u64::from(w) * u64::from(h) <= MAX_PIXELS
}

pub(crate) fn zeroed_bytes(len: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    Some(bytes)
}

/// Files and in-memory pictures (RAW/PSD previews, album art) behind one reader type, so `image`
/// compiles each of its decoders once instead of once per source type.
enum Source<'a> {
    File(BufReader<File>),
    Memory(Cursor<&'a [u8]>),
}

impl Read for Source<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Source::File(r) => r.read(buf),
            Source::Memory(r) => r.read(buf),
        }
    }
}

impl BufRead for Source<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        match self {
            Source::File(r) => r.fill_buf(),
            Source::Memory(r) => r.fill_buf(),
        }
    }

    fn consume(&mut self, amount: usize) {
        match self {
            Source::File(r) => r.consume(amount),
            Source::Memory(r) => r.consume(amount),
        }
    }
}

impl Seek for Source<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Source::File(r) => r.seek(pos),
            Source::Memory(r) => r.seek(pos),
        }
    }
}

/// A reader with the format detected from the content (the extension as a fallback) and the
/// shared limits applied.
fn reader<'a>(source: Source<'a>, path: Option<&Path>) -> Option<ImageReader<Source<'a>>> {
    let mut reader = ImageReader::new(source);
    if let Some(format) = path.and_then(|p| ImageFormat::from_path(p).ok()) {
        reader.set_format(format);
    }
    let mut reader = reader.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODER_ALLOC);
    reader.limits(limits);
    Some(reader)
}

fn open(path: &Path) -> Option<ImageReader<Source<'static>>> {
    let file = BufReader::new(File::open(path).ok()?);
    reader(Source::File(file), Some(path))
}

fn decode(reader: ImageReader<Source<'_>>) -> Option<DynamicImage> {
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if !valid_dimensions(w, h) {
        return None;
    }
    let len = usize::try_from(decoder.total_bytes()).ok()?;
    if len as u64 > MAX_DECODER_ALLOC {
        return None;
    }
    // Account for the output before permitting any further decoder allocations.
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODER_ALLOC - len as u64);
    decoder.set_limits(limits).ok()?;
    DynamicImage::from_decoder(decoder)
        .ok()
        .map(to_display_range)
}

/// Floating-point pictures (Radiance HDR, OpenEXR) hold linear light; everything downstream
/// expects 8-bit sRGB, so encode them with the sRGB curve (values above white clip).
fn to_display_range(img: DynamicImage) -> DynamicImage {
    if !matches!(
        img,
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_)
    ) {
        return img;
    }
    let mut rgba = img.into_rgba32f();
    for px in rgba.pixels_mut() {
        for c in &mut px.0[..3] {
            *c = linear_to_srgb(*c);
        }
    }
    DynamicImage::ImageRgba32F(rgba).into_rgba8().into()
}

fn linear_to_srgb(v: f32) -> f32 {
    let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

type ImageSize = (u32, u32);

/// Decodes a picture with the container's transforms applied. Returns the image
/// fitted into the requested bounds, if any, and its size at full resolution.
pub type PictureDecoder = fn(&Path, Option<ImageSize>) -> Option<(DynamicImage, ImageSize)>;

struct ExternalDecoder {
    extensions: &'static [&'static str],
    preferred: &'static [&'static str],
    decode: PictureDecoder,
}

impl ExternalDecoder {
    fn decode(&self, path: &Path, fit: Option<ImageSize>) -> Option<(DynamicImage, ImageSize)> {
        let (img, full) = (self.decode)(path, fit)?;
        if !valid_dimensions(full.0, full.1) || !valid_dimensions(img.width(), img.height()) {
            return None;
        }
        let img = match fit {
            Some(fit) => shrunk(img, fit),
            None => img,
        };
        Some((img, full))
    }
}

static EXTERNAL: OnceLock<ExternalDecoder> = OnceLock::new();

/// Registers libmpv when installed. Try it before WIC for `preferred` and after WIC for the
/// other supported extensions. Only the first registration counts.
pub fn set_external_decoder(
    extensions: &'static [&'static str],
    preferred: &'static [&'static str],
    decode: PictureDecoder,
) {
    let _ = EXTERNAL.set(ExternalDecoder {
        extensions,
        preferred,
        decode,
    });
}

fn external_for(path: &Path) -> Option<&'static ExternalDecoder> {
    EXTERNAL
        .get()
        .filter(|f| crate::probe::has_extension(path, f.extensions))
}

fn preferred_for(path: &Path) -> Option<&'static ExternalDecoder> {
    external_for(path).filter(|f| crate::probe::has_extension(path, f.preferred))
}

fn within_wic_limits(path: &Path) -> bool {
    // When the Windows codec is available, check its frame dimensions before starting libmpv.
    crate::wic_decode::dimensions(path).is_none_or(|(w, h)| valid_dimensions(w, h))
}

/// A standard image by whichever decoder owns its format; files the `image` crate cannot read
/// (unusual BMP variants, ...) get a second chance through WIC.
fn decode_standard(path: &Path, fit: Option<ImageSize>) -> Option<(DynamicImage, ImageSize)> {
    if crate::icons::handles(path) {
        let img = crate::icons::IconFile::open(path)?.largest()?;
        let full = (img.width(), img.height());
        let img = match fit {
            Some(fit) => shrunk(img, fit),
            None => img,
        };
        return Some((img, full));
    }
    let (img, full) = if crate::wic_decode::handles(path) {
        if let Some(external) = preferred_for(path) {
            if !within_wic_limits(path) {
                return None;
            }
            if let Some(decoded) = external.decode(path, fit) {
                return Some(decoded);
            }
            with_size(crate::wic_decode::decode(path)?)
        } else if let Some(img) = crate::wic_decode::decode(path) {
            with_size(img)
        } else {
            return external_for(path)?.decode(path, fit);
        }
    } else {
        let img = if crate::svg::handles(path) {
            crate::svg::decode(path)
        } else {
            open(path)
                .and_then(decode)
                .or_else(|| crate::wic_decode::decode(path))
        }?;
        with_size(img)
    };
    let img = match fit {
        Some(fit) => shrunk(img, fit),
        None => img,
    };
    Some((img, full))
}

fn with_size(img: DynamicImage) -> (DynamicImage, ImageSize) {
    let size = (img.width(), img.height());
    (img, size)
}

/// Decodes an in-memory image (format detected from content) under the shared limits.
pub fn decode_bytes(bytes: &[u8]) -> Option<DynamicImage> {
    if bytes.len() > MAX_ENCODED_BYTES {
        return None;
    }
    decode(reader(Source::Memory(Cursor::new(bytes)), None)?)
}

/// Decodes any supported photo kind: standard formats directly, RAW via its embedded JPEG,
/// PSD via the merged composite (or its thumbnail).
pub fn decode_file(path: &Path, kind: MediaType) -> Option<DynamicImage> {
    match kind {
        MediaType::StandardImage => decode_standard(path, None).map(|(img, _)| img),
        #[cfg(feature = "raw-preview")]
        MediaType::RawImage => decode_bytes(&crate::raw_preview::extract_raw_preview(path)?),
        #[cfg(feature = "psd-preview")]
        MediaType::PsdImage => crate::psd_preview::load_psd_image(path),
        _ => None,
    }
}

/// `size` scaled down to fit into `fit` (aspect kept); never enlarged.
pub fn fitted_size((w, h): (u32, u32), (fit_w, fit_h): (u32, u32)) -> (u32, u32) {
    let ratio = (fit_w as f64 / w.max(1) as f64).min(fit_h as f64 / h.max(1) as f64);
    if ratio >= 1.0 {
        return (w, h);
    }
    (
        ((w as f64 * ratio).round() as u32).max(1),
        ((h as f64 * ratio).round() as u32).max(1),
    )
}

/// Like [`decode_file`], but fitted into `fit` (never enlarged), along with the size of the whole
/// picture. JPEG, RAW previews and the WIC formats are reduced while decoding (HEIC about three
/// times faster at a quarter of the size); the rest are decoded whole and then shrunk.
pub fn decode_file_fitted(
    path: &Path,
    kind: MediaType,
    fit: (u32, u32),
) -> Option<(DynamicImage, (u32, u32))> {
    decode_turned_fitted(path, kind, 0, fit, 1).map(|(img, full, _)| (img, full))
}

/// Decodes a photo into 8-bit grayscale fitted into `side x side`, returning the full original
/// dimensions as well. Uses WIC DCT scaling + grayscale conversion where supported, compact RAW
/// previews, and embedded PSD thumbnails.
pub fn decode_for_gray_analysis(
    path: &Path,
    kind: MediaType,
    side: u32,
) -> Option<(image::GrayImage, (u32, u32))> {
    let fit = (side, side);
    match kind {
        MediaType::StandardImage => {
            if by_wic(path, kind) {
                if let Some(res) =
                    crate::wic_decode::decode_gray_fitted(crate::wic_decode::Input::File(path), fit)
                {
                    return Some(res);
                }
            }
            let (img, _) = decode_standard(path, None)?;
            let full = (img.width(), img.height());
            Some((shrunk(img, fit).into_luma8(), full))
        }
        #[cfg(feature = "raw-preview")]
        MediaType::RawImage => {
            let preview = crate::raw_preview::extract_raw_preview_for(path, Some(side))?;
            let (gray, preview_full) = crate::wic_decode::decode_gray_fitted(
                crate::wic_decode::Input::Memory(&preview),
                fit,
            )
            .or_else(|| {
                let img = decode_bytes(&preview)?;
                let full = (img.width(), img.height());
                Some((shrunk(img, fit).into_luma8(), full))
            })?;
            let full = crate::cache::get_exif(path)
                .and_then(|e| e.width.zip(e.height))
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or(preview_full);
            Some((gray, full))
        }
        #[cfg(feature = "psd-preview")]
        MediaType::PsdImage => {
            let (img, full) = crate::psd_preview::load_psd_for_analysis(path)?;
            Some((shrunk(img, fit).into_luma8(), full))
        }
        _ => None,
    }
}

/// [`decode_file_fitted`] of WIC frame `frame` (a page of a TIFF) that also tries to turn the
/// picture by the EXIF `orientation` while decoding. Returns the picture, the size of the whole picture before any
/// turn, and whether the turn was made.
fn decode_turned_fitted(
    path: &Path,
    kind: MediaType,
    frame: u32,
    fit: (u32, u32),
    orientation: u16,
) -> Option<(DynamicImage, (u32, u32), bool)> {
    use crate::wic_decode::{decode_turned, Input};
    let unturned_fit = if (5..=8).contains(&orientation) {
        (fit.1, fit.0)
    } else {
        fit
    };
    if by_wic(path, kind) {
        if frame == 0 {
            if let Some(external) = preferred_for(path) {
                if !within_wic_limits(path) {
                    return None;
                }
                if let Some((img, full)) = external.decode(path, Some(unturned_fit)) {
                    return Some((img, full, false));
                }
                return decode_turned(Input::File(path), frame, Some(fit), orientation)
                    .map(|(img, full)| (img, full, true))
                    .or_else(|| {
                        let (img, full) = with_size(crate::wic_decode::decode(path)?);
                        Some((shrunk(img, unturned_fit), full, false))
                    });
            }
        }
        if let Some((img, full)) = decode_turned(Input::File(path), frame, Some(fit), orientation) {
            return Some((img, full, true));
        }
    }
    // Only WIC reads the further frames: the decoders below would show the first one instead.
    if frame > 0 {
        return None;
    }
    if kind == MediaType::StandardImage {
        return decode_standard(path, Some(unturned_fit)).map(|(img, full)| (img, full, false));
    }
    #[cfg(feature = "raw-preview")]
    if kind == MediaType::RawImage {
        let preview = crate::raw_preview::extract_raw_preview_for(path, Some(fit.0.max(fit.1)))?;
        if let Some((img, full)) = decode_turned(Input::Memory(&preview), 0, Some(fit), orientation)
        {
            return Some((img, full, true));
        }
        let img = decode_bytes(&preview)?;
        let full = (img.width(), img.height());
        return Some((shrunk(img, unturned_fit), full, false));
    }
    let img = decode_file(path, kind)?;
    let full = (img.width(), img.height());
    Some((shrunk(img, unturned_fit), full, false))
}

/// `img` fitted into `fit` (never enlarged).
fn shrunk(img: DynamicImage, fit: (u32, u32)) -> DynamicImage {
    let full = (img.width(), img.height());
    let (w, h) = fitted_size(full, fit);
    if (w, h) == full {
        img
    } else {
        thumbnail(&img, w, h)
    }
}

/// The whole picture of WIC frame `frame` (a page of a TIFF) for display: through WIC where it can stop part way (as fast
/// as the `image` crate on JPEG), else as [`decode_file`] does.
fn decode_whole(
    path: &Path,
    kind: MediaType,
    frame: u32,
    cancelled: &dyn Fn() -> bool,
) -> Option<DynamicImage> {
    use crate::wic_decode::{decode_whole_cancellable, Input};
    // A decode given up is not tried again another way.
    let tried = |img: Option<DynamicImage>| match img {
        Some(img) => Some(Some(img)),
        None if cancelled() => Some(None),
        None => None,
    };
    if by_wic(path, kind) {
        if frame == 0 {
            if let Some(external) = preferred_for(path) {
                if cancelled() || !within_wic_limits(path) {
                    return None;
                }
                let decoded = external.decode(path, None).map(|(img, _)| img);
                if decoded.is_some() || cancelled() {
                    return decoded;
                }
                return decode_whole_cancellable(Input::File(path), frame, cancelled);
            }
        }
        if let Some(result) = tried(decode_whole_cancellable(
            Input::File(path),
            frame,
            cancelled,
        )) {
            return result;
        }
    }
    // See `decode_turned_fitted`.
    if frame > 0 {
        return None;
    }
    #[cfg(feature = "raw-preview")]
    if kind == MediaType::RawImage {
        let preview = crate::raw_preview::extract_raw_preview(path)?;
        if let Some(result) = tried(decode_whole_cancellable(
            Input::Memory(&preview),
            0,
            cancelled,
        )) {
            return result;
        }
        return decode_bytes(&preview);
    }
    decode_file(path, kind)
}

/// Decoded through WIC for display: its formats, and JPEG, whose decoder there scales while
/// decoding and can stop part way.
fn by_wic(path: &Path, kind: MediaType) -> bool {
    kind == MediaType::StandardImage
        && !crate::svg::handles(path)
        && (crate::wic_decode::handles(path) || is_jpeg(path))
}

/// Number of pages of a photo: the pages of a multi-page TIFF, 1 for everything else.
pub fn page_count(path: &Path, kind: MediaType) -> u32 {
    tiff_pages(path, kind).map_or(1, |pages| pages.len().max(1) as u32)
}

/// Whether the file may have several pages (a TIFF); how many is known once it is read.
pub fn may_have_pages(path: &Path, kind: MediaType) -> bool {
    kind == MediaType::StandardImage
        && crate::probe::has_extension(path, crate::probe::MULTI_PAGE_EXTS)
}

/// The pages of a TIFF, read once per file version; `None` for other files.
fn tiff_pages(
    path: &Path,
    kind: MediaType,
) -> Option<std::sync::Arc<Vec<crate::wic_decode::TiffPage>>> {
    may_have_pages(path, kind)
        .then(|| crate::cache::get_tiff_pages(path))
        .flatten()
}

/// The file starts like a JPEG stream, whatever its extension.
pub fn is_jpeg(path: &Path) -> bool {
    let mut magic = [0u8; 3];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok_and(|_| magic == [0xFF, 0xD8, 0xFF])
}

/// Cheap pre-check reading only the header: whether a standard image is likely decodable within
/// the limits. Formats whose header only a codec reads (SVG is parsed whole, under a lock the
/// decoder holds while rendering), RAW and PSD are accepted as is: the decode itself tells.
pub fn header_looks_decodable(path: &Path, kind: MediaType) -> bool {
    match kind {
        MediaType::StandardImage if header_needs_codec(path) => path.is_file(),
        MediaType::StandardImage => header_dimensions(path).is_some_and(|(w, h)| {
            w <= MAX_DIMENSION && h <= MAX_DIMENSION && (w as u64) * (h as u64) <= MAX_PIXELS
        }),
        MediaType::RawImage | MediaType::PsdImage => path.is_file(),
        _ => false,
    }
}

/// Whether the header of this standard image is read through Direct2D / WIC rather than parsed
/// directly: slower, so the WDX defers it like RAW.
pub fn header_needs_codec(path: &Path) -> bool {
    crate::svg::handles(path) || crate::wic_decode::handles(path)
}

/// Width and height of a standard image from its header, without decoding (EXIF rotation not
/// applied — the same sizes the analysis reports).
pub fn header_dimensions(path: &Path) -> Option<(u32, u32)> {
    if crate::icons::handles(path) {
        let icons = crate::icons::IconFile::open(path)?;
        let entry = icons
            .entries
            .iter()
            .max_by_key(|e| (e.width * e.height, e.bits))?;
        return Some((entry.width, entry.height));
    }
    if crate::svg::handles(path) {
        return crate::svg::dimensions(path);
    }
    if crate::wic_decode::handles(path) {
        return crate::wic_decode::dimensions(path);
    }
    let mut file = BufReader::new(File::open(path).ok()?);
    if let Some(size) = crate::jpeg::read_dimensions(&mut file) {
        return Some(size);
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    reader(Source::File(file), Some(path))?
        .into_dimensions()
        .ok()
        .or_else(|| crate::wic_decode::dimensions(path))
}

/// How a standard image stores its pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelFormat {
    /// 8 for most pictures; 16 for 16-bit PNG/TIFF, 10-12 for HDR HEIC/AVIF, 32 for float.
    pub bits_per_channel: u32,
    /// Stored pixel width. This differs from bits per channel for indexed images and packed pixels.
    pub bits_per_pixel: u32,
    pub channels: u32,
    /// Has an alpha channel (it may still be fully opaque).
    pub alpha: bool,
    /// Compression method when it can be identified from the container header.
    pub compression: Option<String>,
}

/// [`PixelFormat`] of a standard image from its header, without decoding. SVG has none.
pub fn header_pixel_format(path: &Path) -> Option<PixelFormat> {
    use image::ImageDecoder;
    if crate::svg::handles(path) {
        return None;
    }
    if crate::wic_decode::handles(path) {
        return crate::wic_decode::pixel_format(path);
    }
    let mut file = BufReader::new(File::open(path).ok()?);
    if let Some(sof) = crate::jpeg::read_frame_header(&mut file) {
        return Some(PixelFormat {
            bits_per_channel: sof.precision.into(),
            bits_per_pixel: u32::from(sof.precision) * u32::from(sof.components),
            channels: sof.components.into(),
            alpha: false,
            compression: header_compression(path),
        });
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let decoder = reader(Source::File(file), Some(path))?
        .into_decoder()
        .ok()?;
    let original = decoder.original_color_type();
    let channels = u32::from(original.channel_count());
    (channels > 0).then(|| PixelFormat {
        bits_per_channel: u32::from(original.bits_per_pixel()) / channels,
        bits_per_pixel: stored_bits_per_pixel(path)
            .unwrap_or_else(|| u32::from(original.bits_per_pixel())),
        channels,
        alpha: decoder.color_type().has_alpha(),
        compression: header_compression(path),
    })
}

/// Compression name from common image headers. It reads only a bounded prefix of the file.
pub(crate) fn header_compression(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut data = vec![0; 64 * 1024];
    let len = file.read(&mut data).ok()?;
    data.truncate(len);
    let d = data.as_slice();
    if d.starts_with(b"GIF87a") || d.starts_with(b"GIF89a") {
        return Some("LZW".into());
    }
    if d.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("ZIP (Deflate)".into());
    }
    if d.starts_with(&[0xff, 0xd8]) {
        let mut i = 2;
        while i + 4 <= d.len() {
            if d[i] != 0xff {
                return None;
            }
            while i < d.len() && d[i] == 0xff {
                i += 1;
            }
            let marker = *d.get(i)?;
            i += 1;
            if marker == 0xc2 {
                return Some("Progressive JPEG".into());
            }
            if matches!(marker, 0xc0 | 0xc1 | 0xc3..=0xcf | 0xd9 | 0xda) {
                return Some("JPEG".into());
            }
            if matches!(marker, 0x01 | 0xd0..=0xd7) {
                continue;
            }
            let size = usize::from(u16::from_be_bytes([*d.get(i)?, *d.get(i + 1)?]));
            if size < 2 {
                return None;
            }
            i = i.checked_add(size)?;
        }
        return None;
    }
    if d.starts_with(b"II*\0") || d.starts_with(b"MM\0*") {
        return tiff_compression(d).map(|value| {
            match value {
                1 => "None",
                2 => "CCITT RLE",
                3 => "CCITT Group 3",
                4 => "CCITT Group 4",
                5 => "LZW",
                6 | 7 => "JPEG",
                8 | 32946 => "ZIP (Deflate)",
                32773 => "PackBits",
                _ => return value.to_string(),
            }
            .to_string()
        });
    }
    None
}

fn stored_bits_per_pixel(path: &Path) -> Option<u32> {
    let mut file = File::open(path).ok()?;
    let mut h = [0; 29];
    let len = file.read(&mut h).ok()?;
    let h = &h[..len];
    if h.starts_with(b"\x89PNG\r\n\x1a\n") && h.len() >= 26 && &h[12..16] == b"IHDR" {
        let depth = u32::from(h[24]);
        let channels = match h[25] {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            6 => 4,
            _ => return None,
        };
        return depth.checked_mul(channels);
    }
    if (h.starts_with(b"GIF87a") || h.starts_with(b"GIF89a")) && h.len() >= 11 {
        let flags = h[10];
        if flags & 0x80 != 0 {
            return Some(u32::from((flags & 7) + 1));
        }
        return None;
    }
    None
}

fn tiff_compression(d: &[u8]) -> Option<u16> {
    let little = d.starts_with(b"II");
    let u16_at = |i: usize| -> Option<u16> {
        let b: [u8; 2] = d.get(i..i + 2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let b: [u8; 4] = d.get(4..8)?.try_into().ok()?;
    let ifd = usize::try_from(if little {
        u32::from_le_bytes(b)
    } else {
        u32::from_be_bytes(b)
    })
    .ok()?;
    let count = usize::try_from(u16_at(ifd)?).ok()?;
    for n in 0..count {
        let i = ifd.checked_add(2)?.checked_add(n.checked_mul(12)?)?;
        if u16_at(i)? == 0x0103 {
            return u16_at(i + 8);
        }
    }
    None
}

/// `img` fitted into `max_w` x `max_h` (aspect kept) by averaging, like
/// [`DynamicImage::thumbnail`], but only for the buffer types the decoders produce: that method
/// compiles its filter for every pixel type (about 45 KB). Rarer types go through RGBA8.
pub fn thumbnail(img: &DynamicImage, max_w: u32, max_h: u32) -> DynamicImage {
    use image::imageops;
    let (w, h) = (img.width().max(1) as f64, img.height().max(1) as f64);
    let ratio = (max_w as f64 / w).min(max_h as f64 / h);
    let (tw, th) = (
        ((w * ratio).round() as u32).max(1),
        ((h * ratio).round() as u32).max(1),
    );
    match img {
        DynamicImage::ImageRgb8(b) => imageops::thumbnail(b, tw, th).into(),
        DynamicImage::ImageRgba8(b) => imageops::thumbnail(b, tw, th).into(),
        DynamicImage::ImageLuma8(b) => imageops::thumbnail(b, tw, th).into(),
        other => imageops::thumbnail(&other.to_rgba8(), tw, th).into(),
    }
}

/// Applies an EXIF orientation code (1..=8); other values leave the image untouched.
pub fn apply_exif_orientation(img: &mut DynamicImage, orientation: u16) {
    if let Some(o) = u8::try_from(orientation)
        .ok()
        .and_then(Orientation::from_exif)
    {
        img.apply_orientation(o);
    }
}

/// Decodes page `page` of a photo (see [`page_count`]) turned upright by its EXIF orientation
/// (when `auto_rotate`); the EXIF block is returned along with it, since reading the orientation
/// needs it anyway.
pub fn decode_oriented(
    path: &Path,
    kind: MediaType,
    auto_rotate: bool,
    page: u32,
) -> Option<(DynamicImage, Option<crate::exif::ExifInfo>)> {
    decode_oriented_cancellable(path, kind, auto_rotate, page, None, &|| false)
        .map(|(img, _, exif)| (img, exif))
}

/// [`decode_oriented`] of the first page, fitted into `fit` when given (see
/// [`decode_file_fitted`]); also returns the size of the whole upright picture.
pub fn decode_oriented_fitted(
    path: &Path,
    kind: MediaType,
    auto_rotate: bool,
    fit: Option<(u32, u32)>,
) -> Option<(DynamicImage, (u32, u32), Option<crate::exif::ExifInfo>)> {
    decode_oriented_cancellable(path, kind, auto_rotate, 0, fit, &|| false)
}

/// [`decode_oriented_fitted`] of page `page`; a whole picture (`fit` = `None`) of JPEG, RAW and
/// the WIC formats is decoded a strip at a time and given up (`None`) as soon as `cancelled`
/// says so.
pub fn decode_oriented_cancellable(
    path: &Path,
    kind: MediaType,
    auto_rotate: bool,
    page: u32,
    fit: Option<(u32, u32)>,
    cancelled: &dyn Fn() -> bool,
) -> Option<(DynamicImage, (u32, u32), Option<crate::exif::ExifInfo>)> {
    // A TIFF's pages are frames, each with an orientation of its own. The EXIF block (camera,
    // dates, GPS) describes the first page only.
    let (frame, own_orientation) = match tiff_pages(path, kind) {
        Some(pages) => {
            let page = pages.get(page as usize)?;
            (page.frame, Some(page.orientation))
        }
        None if page == 0 => (0, None),
        None => return None,
    };
    // Read first: the decoders that can turn the picture on the way get the orientation.
    let exif = (page == 0)
        .then(|| {
            crate::cache::get_exif(path)
                .filter(|e| **e != crate::exif::ExifInfo::default())
                .map(|e| (*e).clone())
        })
        .flatten();
    let orientation = own_orientation
        .unwrap_or_else(|| exif.as_ref().and_then(|e| e.orientation))
        .filter(|o| auto_rotate && (1..=8).contains(o))
        .unwrap_or(1);
    let (mut img, (mut w, mut h), turned) = match fit {
        Some(fit) => decode_turned_fitted(path, kind, frame, fit, orientation)?,
        None => decode_whole(path, kind, frame, cancelled).map(|img| {
            let size = (img.width(), img.height());
            (img, size, false)
        })?,
    };
    if !turned {
        apply_exif_orientation(&mut img, orientation);
    }
    if (5..=8).contains(&orientation) {
        (w, h) = (h, w);
    }
    Some((img, (w, h), exif))
}

/// Returns `true` when `path` is a valid GIF containing at least two image frames.
/// Scans block headers without LZW decompression.
pub fn is_animated_gif(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    gif_has_multiple_frames(BufReader::new(file))
}

fn gif_has_multiple_frames<R: std::io::Read + Seek>(mut r: R) -> bool {
    fn skip_sub_blocks<R: std::io::Read + Seek>(r: &mut R) -> bool {
        let mut len = [0u8; 1];
        loop {
            if r.read_exact(&mut len).is_err() {
                return false;
            }
            if len[0] == 0 {
                return true;
            }
            if r.seek(SeekFrom::Current(i64::from(len[0]))).is_err() {
                return false;
            }
        }
    }

    let mut header = [0u8; 13];
    if r.read_exact(&mut header).is_err() {
        return false;
    }
    if &header[..6] != b"GIF87a" && &header[..6] != b"GIF89a" {
        return false;
    }
    if (header[10] & 0x80) != 0 {
        let gct_bytes = 3i64 * (1i64 << ((header[10] & 0x07) + 1));
        if r.seek(SeekFrom::Current(gct_bytes)).is_err() {
            return false;
        }
    }

    let mut frames = 0u32;
    let mut tag = [0u8; 1];
    loop {
        if r.read_exact(&mut tag).is_err() {
            return false;
        }
        match tag[0] {
            0x3B => return false,
            0x2C => {
                frames += 1;
                if frames >= 2 {
                    return true;
                }
                let mut desc = [0u8; 9];
                if r.read_exact(&mut desc).is_err() {
                    return false;
                }
                if (desc[8] & 0x80) != 0 {
                    let lct_bytes = 3i64 * (1i64 << ((desc[8] & 0x07) + 1));
                    if r.seek(SeekFrom::Current(lct_bytes)).is_err() {
                        return false;
                    }
                }
                let mut lzw_min = [0u8; 1];
                if r.read_exact(&mut lzw_min).is_err() || !skip_sub_blocks(&mut r) {
                    return false;
                }
            }
            0x21 => {
                let mut label = [0u8; 1];
                if r.read_exact(&mut label).is_err() || !skip_sub_blocks(&mut r) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// Returns `true` when `path` is a valid APNG containing at least two animation frames.
/// Scans PNG chunk headers up to `IDAT` without decompressing image data.
pub fn is_animated_png(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    png_is_animated(BufReader::new(file))
}

/// Returns `true` when `path` is an animated WebP containing at least two `ANMF` frame chunks.
pub fn is_animated_webp(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    webp_is_animated(BufReader::new(file))
}

/// Returns `true` when `path` is a multi-frame animated GIF, APNG, or WebP.
pub fn is_animated_image(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 12];
    let Ok(n) = file.read(&mut head) else {
        return false;
    };
    if n >= 6 && (&head[..6] == b"GIF87a" || &head[..6] == b"GIF89a") {
        let _ = file.seek(SeekFrom::Start(0));
        gif_has_multiple_frames(BufReader::new(file))
    } else if n >= 8 && &head[..8] == b"\x89PNG\r\n\x1a\n" {
        let _ = file.seek(SeekFrom::Start(0));
        png_is_animated(BufReader::new(file))
    } else if n >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        let _ = file.seek(SeekFrom::Start(0));
        webp_is_animated(BufReader::new(file))
    } else {
        false
    }
}

fn webp_is_animated<R: std::io::Read + Seek>(mut r: R) -> bool {
    const MAX_CHUNKS: usize = 128;

    let mut head = [0u8; 12];
    if r.read_exact(&mut head).is_err() || &head[..4] != b"RIFF" || &head[8..12] != b"WEBP" {
        return false;
    }

    let mut anmf_count = 0u32;
    for _ in 0..MAX_CHUNKS {
        let mut hdr = [0u8; 8];
        if r.read_exact(&mut hdr).is_err() {
            break;
        }
        let fourcc = &hdr[0..4];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        if fourcc == b"ANMF" {
            anmf_count += 1;
            if anmf_count >= 2 {
                return true;
            }
        }
        let padded = i64::from(size) + i64::from(size & 1);
        if r.seek(SeekFrom::Current(padded)).is_err() {
            break;
        }
    }
    false
}

fn png_is_animated<R: std::io::Read + Seek>(mut r: R) -> bool {
    const MAX_CHUNKS: usize = 1024;

    let mut sig = [0u8; 8];
    if r.read_exact(&mut sig).is_err() || &sig != b"\x89PNG\r\n\x1a\n" {
        return false;
    }

    for _ in 0..MAX_CHUNKS {
        let mut hdr = [0u8; 8];
        if r.read_exact(&mut hdr).is_err() {
            return false;
        }
        let len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let kind = &hdr[4..8];
        if kind == b"acTL" {
            if len != 8 {
                return false;
            }
            let mut body = [0u8; 8];
            if r.read_exact(&mut body).is_err() {
                return false;
            }
            let num_frames = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
            return num_frames >= 2;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        let skip = i64::from(len) + 4;
        if r.seek(SeekFrom::Current(skip)).is_err() {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod gif_tests {
    use super::{
        decode_file, gif_has_multiple_frames, header_dimensions, png_is_animated, webp_is_animated,
    };
    use crate::probe::MediaType;
    use std::io::Cursor;

    #[test]
    fn static_and_animated_gif_detection() {
        // Minimal 1-frame GIF89a with 2-color GCT.
        let one_frame = [
            b'G', b'I', b'F', b'8', b'9', b'a', // header
            1, 0, 1, 0, 0x80, 0, 0, // LSD: 1x1, GCT flag + 2 colors (6 bytes)
            0, 0, 0, 255, 255, 255, // GCT
            0x21, 0xF9, 4, 0, 0, 0, 0, 0, // GCE extension
            0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, // Image Descriptor #1
            2, 2, 0x44, 0x01, 0,    // LZW min=2, 2-byte sub-block, terminator
            0x3B, // Trailer
        ];
        assert!(!gif_has_multiple_frames(Cursor::new(&one_frame)));

        // Insert a second Image Descriptor before Trailer.
        let mut two_frames = one_frame[..one_frame.len() - 1].to_vec();
        two_frames.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 0, 0x3B]);
        assert!(gif_has_multiple_frames(Cursor::new(&two_frames)));

        assert!(!gif_has_multiple_frames(Cursor::new(b"not a gif")));
    }

    fn png_chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&[0; 4]); // CRC not checked by png_is_animated
        out
    }

    #[test]
    fn static_and_animated_png_detection() {
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&1u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&1u32.to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = 6; // RGBA

        let mut static_png = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        static_png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        static_png.extend_from_slice(&png_chunk(b"IDAT", &[0]));
        static_png.extend_from_slice(&png_chunk(b"IEND", &[]));
        assert!(!png_is_animated(Cursor::new(&static_png)));

        let mut single_frame_apng = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        single_frame_apng.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        single_frame_apng.extend_from_slice(&png_chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]));
        single_frame_apng.extend_from_slice(&png_chunk(b"IDAT", &[0]));
        single_frame_apng.extend_from_slice(&png_chunk(b"IEND", &[]));
        assert!(!png_is_animated(Cursor::new(&single_frame_apng)));

        let mut late_actl = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        late_actl.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        late_actl.extend_from_slice(&png_chunk(b"IDAT", &[0]));
        late_actl.extend_from_slice(&png_chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
        late_actl.extend_from_slice(&png_chunk(b"IEND", &[]));
        assert!(!png_is_animated(Cursor::new(&late_actl)));

        let mut bad_actl_len = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        bad_actl_len.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        bad_actl_len.extend_from_slice(&png_chunk(b"acTL", &[0, 0, 0, 2]));
        bad_actl_len.extend_from_slice(&png_chunk(b"IEND", &[]));
        assert!(!png_is_animated(Cursor::new(&bad_actl_len)));

        let mut animated_png = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        animated_png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        animated_png.extend_from_slice(&png_chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]));
        animated_png.extend_from_slice(&png_chunk(b"IDAT", &[0]));
        animated_png.extend_from_slice(&png_chunk(b"IEND", &[]));
        assert!(png_is_animated(Cursor::new(&animated_png)));

        assert!(!png_is_animated(Cursor::new(b"not a png")));
    }

    #[test]
    fn apng_extension_decodes_dimensions_and_first_frame() {
        use image::ImageEncoder;
        let dir = std::env::temp_dir().join(format!("mediares_apng_probe_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sample.apng");
        let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 255]));
        let mut png_bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png_bytes)
            .write_image(img.as_raw(), 3, 2, image::ExtendedColorType::Rgba8)
            .unwrap();
        std::fs::write(&path, png_bytes).unwrap();

        assert_eq!(header_dimensions(&path), Some((3, 2)));
        let decoded = decode_file(&path, MediaType::StandardImage).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (3, 2));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn webp_chunk(fourcc: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len() + (body.len() & 1));
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if body.len() & 1 != 0 {
            out.push(0);
        }
        out
    }

    fn wrap_webp(chunks: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + chunks.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(chunks);
        out
    }

    #[test]
    fn static_and_animated_webp_detection() {
        let static_webp = wrap_webp(&webp_chunk(b"VP8L", &[0x2F, 0, 0, 0, 0]));
        assert!(!webp_is_animated(Cursor::new(&static_webp)));

        // Odd-sized chunk before ANMF verifies RIFF 2-byte padding handling.
        let mut one_frame = webp_chunk(b"VP8X", &[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        one_frame.extend_from_slice(&webp_chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]));
        one_frame.extend_from_slice(&webp_chunk(b"ANMF", &[0; 17]));
        assert!(!webp_is_animated(Cursor::new(&wrap_webp(&one_frame))));

        let mut two_frames = one_frame.clone();
        two_frames.extend_from_slice(&webp_chunk(b"ANMF", &[0; 16]));
        assert!(webp_is_animated(Cursor::new(&wrap_webp(&two_frames))));

        assert!(!webp_is_animated(Cursor::new(b"not a webp")));
    }
}
