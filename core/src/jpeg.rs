//! Minimal JPEG stream inspection: embedded previews inside RAW/PSD files, image size.

use std::io::{BufRead, Seek, SeekFrom};

/// What an `Exif` APP1 segment starts with, before its TIFF block.
pub const EXIF_HEADER: &[u8] = b"Exif\0\0";

/// Width and height from the SOF segment of a baseline/extended/progressive JPEG, reading only the
/// header segments: the `image` decoder loads the whole file just to report them.
pub fn read_dimensions(r: &mut (impl BufRead + Seek)) -> Option<(u32, u32)> {
    read_frame_header(r).map(|f| (f.width, f.height))
}

/// The SOF segment of a DCT JPEG: size, bits per sample and number of components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub width: u32,
    pub height: u32,
    pub precision: u8,
    pub components: u8,
}

/// [`read_dimensions`] with the sample precision and the component count.
pub fn read_frame_header(r: &mut (impl BufRead + Seek)) -> Option<FrameHeader> {
    let mut word = [0u8; 2];
    r.read_exact(&mut word).ok()?;
    if word != [0xFF, 0xD8] {
        return None;
    }
    loop {
        let mut byte = [0u8; 1];
        r.read_exact(&mut byte).ok()?;
        if byte[0] != 0xFF {
            return None;
        }
        while byte[0] == 0xFF {
            r.read_exact(&mut byte).ok()?;
        }
        match byte[0] {
            0x01 | 0xD0..=0xD7 => continue,
            0xC0..=0xC2 => {
                // Length, precision, height, width, component count.
                let mut sof = [0u8; 8];
                r.read_exact(&mut sof).ok()?;
                let h = u16::from_be_bytes([sof[3], sof[4]]);
                let w = u16::from_be_bytes([sof[5], sof[6]]);
                // Height 0 means it comes later in a DNL segment.
                return (w > 0 && h > 0).then_some(FrameHeader {
                    width: w.into(),
                    height: h.into(),
                    precision: sof[2],
                    components: sof[7],
                });
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xDA | 0xD9 => return None,
            _ => {
                r.read_exact(&mut word).ok()?;
                let len = u16::from_be_bytes(word);
                if len < 2 {
                    return None;
                }
                r.seek(SeekFrom::Current(i64::from(len) - 2)).ok()?;
            }
        }
    }
}

/// Length of the JPEG stream that starts at `data[0]` (SOI).
///
/// Walks marker segments instead of searching for the first `FF D9`, so EXIF thumbnails
/// nested inside APP1 do not terminate the stream early.
pub fn stream_len(data: &[u8]) -> Option<usize> {
    let mut budget = usize::MAX;
    stream_len_with_budget(data, &mut budget)
}

fn stream_len_with_budget(data: &[u8], budget: &mut usize) -> Option<usize> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2usize;
    loop {
        let end = data.len().min(i.saturating_add(*budget));
        let marker = read_marker(&data[..end], i);
        let Some((marker, next)) = marker else {
            // Charge a truncated run of marker fill bytes as well.
            *budget -= data[i..end]
                .iter()
                .take_while(|&&byte| byte == 0xFF)
                .count();
            return None;
        };
        *budget -= next - i;
        i = next;
        match marker {
            0xD9 => return Some(i),
            0x01 | 0xD0..=0xD7 => {}
            0xDA => {
                i = skip_segment(data, i)?;
                // Entropy-coded data: FF 00 is stuffing, FF D0..D7 are restart markers.
                loop {
                    let end = data.len().min(i.saturating_add(*budget));
                    let scanned = data.get(i..end)?;
                    let Some(marker) = memchr::memchr(0xFF, scanned) else {
                        *budget -= scanned.len();
                        return None;
                    };
                    *budget -= marker + 1;
                    i += marker;
                    match *data.get(i + 1)? {
                        0x00 | 0xD0..=0xD7 => i += 2,
                        0xFF => i += 1,
                        _ => break,
                    }
                }
            }
            _ => i = skip_segment(data, i)?,
        }
    }
}

/// True if the stream is baseline/extended/progressive DCT — i.e. something `image` can decode
/// (lossless JPEG used for DNG/CR2 raw data is rejected).
pub fn is_decodable(data: &[u8]) -> bool {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    let mut i = 2;
    while let Some((marker, next)) = read_marker(data, i) {
        match marker {
            0xC0..=0xC2 => return true,
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xDA | 0xD9 => return false,
            0x01 | 0xD0..=0xD7 => i = next,
            _ => match skip_segment(data, next) {
                Some(n) => i = n,
                None => return false,
            },
        }
    }
    false
}

/// Finds the largest complete, decodable JPEG stream (at least `min_len` bytes) inside `data`.
pub fn find_largest(data: &[u8], min_len: usize) -> Option<&[u8]> {
    let mut best: Option<&[u8]> = None;
    let mut pos = 0;
    // A failed candidate can overlap later ones. Bound the total work spent parsing them.
    let mut budget = data.len().saturating_mul(4);
    while budget != 0 {
        let Some(found) = memchr::memmem::find(&data[pos..], &[0xFF, 0xD8, 0xFF]) else {
            break;
        };
        let start = pos + found;
        match stream_len_with_budget(&data[start..], &mut budget) {
            Some(len) => {
                let jpeg = &data[start..start + len];
                if len >= min_len && best.is_none_or(|b| len > b.len()) && is_decodable(jpeg) {
                    best = Some(jpeg);
                }
                pos = start + len;
            }
            None => pos = start + 3,
        }
    }
    best
}

/// The JPEG with its `Exif` APP1 segments replaced by one holding `tiff`, placed right after SOI
/// as the EXIF standard wants. The image data is copied untouched. `None` if the stream is not a
/// JPEG or `tiff` does not fit into one segment.
pub fn with_exif(jpeg: &[u8], tiff: &[u8]) -> Option<Vec<u8>> {
    replace_metadata(jpeg, tiff, |marker, payload| {
        marker == 0xE1 && payload.starts_with(EXIF_HEADER)
    })
}

/// [`with_exif`] that also drops the other descriptive metadata: XMP and any other APP1, IPTC /
/// Photoshop (APP13), Ducky (APP12), C2PA (APP11) and comments. What decoding needs stays: JFIF, the ICC
/// profile, the Adobe color transform, MPF and the like.
pub fn with_only_exif(jpeg: &[u8], tiff: &[u8]) -> Option<Vec<u8>> {
    use crate::image_meta::c2pa::{jpeg_fragment, jpeg_manifest_start};
    let mut manifest_entities = std::collections::HashSet::new();
    replace_metadata(jpeg, tiff, |marker, payload| {
        if marker == 0xEB {
            let Some((entity, sequence, part)) = jpeg_fragment(payload) else {
                return false;
            };
            if sequence == 1 {
                if jpeg_manifest_start(part) {
                    manifest_entities.insert(entity);
                    return true;
                }
                manifest_entities.remove(&entity);
                return false;
            }
            manifest_entities.contains(&entity)
        } else {
            matches!(marker, 0xE1 | 0xEC | 0xED | 0xFE)
        }
    })
}

/// The JPEG with a new `Exif` segment holding `tiff` and without the header segments `drop`
/// (marker, payload) picks.
fn replace_metadata(
    jpeg: &[u8],
    tiff: &[u8],
    mut drop: impl FnMut(u8, &[u8]) -> bool,
) -> Option<Vec<u8>> {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let segment_len = u16::try_from(2 + EXIF_HEADER.len() + tiff.len()).ok()?;
    let mut out = Vec::with_capacity(jpeg.len() + tiff.len() + 10);
    out.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE1]);
    out.extend_from_slice(&segment_len.to_be_bytes());
    out.extend_from_slice(EXIF_HEADER);
    out.extend_from_slice(tiff);

    // Header segments up to the first scan; everything from there on is copied as is.
    let mut i = 2;
    loop {
        let (marker, next) = read_marker(jpeg, i)?;
        match marker {
            0x01 | 0xD0..=0xD7 => out.extend_from_slice(&jpeg[i..next]),
            0xDA | 0xD9 => {
                out.extend_from_slice(&jpeg[i..]);
                return Some(out);
            }
            _ => {
                let end = skip_segment(jpeg, next)?;
                if !drop(marker, &jpeg[next + 2..end]) {
                    out.extend_from_slice(&jpeg[i..end]);
                }
                i = end;
                continue;
            }
        }
        i = next;
    }
}

/// Where the TIFF payload of the first `Exif` APP1 segment lies in `jpeg` (header segments only).
pub fn exif_range(jpeg: &[u8]) -> Option<std::ops::Range<usize>> {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    loop {
        let (marker, next) = read_marker(jpeg, i)?;
        match marker {
            0x01 | 0xD0..=0xD7 => i = next,
            0xDA | 0xD9 => return None,
            _ => {
                let end = skip_segment(jpeg, next)?;
                let payload = next + 2..end;
                if marker == 0xE1 && jpeg[payload.clone()].starts_with(EXIF_HEADER) {
                    return Some(payload.start + EXIF_HEADER.len()..end);
                }
                i = end;
            }
        }
    }
}

/// Maps zigzag scan index `0..64` to natural 8x8 row-major index.
const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

/// Standard JPEG Annex K luminance quantization table (row-major).
const STD_LUMA: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61,
    12, 12, 14, 19, 26, 58, 60, 55,
    14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62,
    18, 22, 37, 56, 68, 109, 103, 77,
    24, 35, 55, 64, 81, 104, 113, 92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103, 99,
];

/// Collects JPEG DQT (`0xFFDB`) quantization tables and estimates the IJG quality factor (1..=100).
#[derive(Default)]
pub struct DqtCollector {
    luma: Option<([u16; 64], bool)>,
    first: Option<([u16; 64], bool)>,
}

impl DqtCollector {
    pub fn push_segment(&mut self, payload: &[u8]) {
        let mut offset = 0;
        while offset < payload.len() {
            let pq_tq = payload[offset];
            let pq = pq_tq >> 4;
            let tq = pq_tq & 0x0F;
            offset += 1;
            if pq > 1 || tq > 3 {
                break;
            }
            let is_16bit = pq == 1;
            let entry_size = if is_16bit { 2 } else { 1 };
            let Some(bytes) = payload.get(offset..offset + 64 * entry_size) else {
                break;
            };
            let mut table = [0u16; 64];
            if is_16bit {
                for (dst, chunk) in table.iter_mut().zip(bytes.as_chunks::<2>().0) {
                    *dst = u16::from_be_bytes([chunk[0], chunk[1]]);
                }
            } else {
                for (dst, &b) in table.iter_mut().zip(bytes) {
                    *dst = u16::from(b);
                }
            }
            offset += 64 * entry_size;
            if tq == 0 && self.luma.is_none() {
                self.luma = Some((table, is_16bit));
            }
            if self.first.is_none() {
                self.first = Some((table, is_16bit));
            }
        }
    }

    pub fn estimate_quality(&self) -> Option<u32> {
        let (table, is_16bit) = self.luma.or(self.first)?;
        if table.iter().all(|&v| v <= 1) {
            return Some(100);
        }
        let max_val = if is_16bit { 65535u32 } else { 255u32 };
        let mut best_q = 100u32;
        let mut best_dist = u64::MAX;
        for q in 1u32..=100 {
            let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
            let dist: u64 = (0..64)
                .map(|k| {
                    let expected =
                        ((u32::from(STD_LUMA[ZIGZAG[k]]) * scale + 50) / 100).clamp(1, max_val);
                    i64::from(table[k]).abs_diff(i64::from(expected))
                })
                .sum();
            if dist < best_dist || (dist == best_dist && q > best_q) {
                best_dist = dist;
                best_q = q;
            }
        }
        Some(best_q)
    }
}

/// Reads the marker at `i` (skipping fill bytes); returns the marker code and the index after it.
fn read_marker(data: &[u8], mut i: usize) -> Option<(u8, usize)> {
    if *data.get(i)? != 0xFF {
        return None;
    }
    while *data.get(i)? == 0xFF {
        i += 1;
    }
    Some((data[i], i + 1))
}

/// Skips a length-prefixed segment whose length field starts at `i`.
fn skip_segment(data: &[u8], i: usize) -> Option<usize> {
    let len = u16::from_be_bytes([*data.get(i)?, *data.get(i + 1)?]) as usize;
    if len < 2 || i + len > data.len() {
        return None;
    }
    Some(i + len)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SOI, APP1 with a nested tiny "thumbnail" SOI..EOI, SOF0, SOS, scan data, EOI.
    fn sample_jpeg() -> Vec<u8> {
        let mut j = vec![0xFF, 0xD8];
        let thumb = [0xFF, 0xD8, 0xFF, 0xD9];
        j.extend_from_slice(&[0xFF, 0xE1, 0x00, (2 + thumb.len()) as u8]);
        j.extend_from_slice(&thumb);
        j.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x03, 0x08]);
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02]);
        j.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]);
        j.extend_from_slice(&[0xFF, 0xD9]);
        j
    }

    #[test]
    fn nested_thumbnail_does_not_truncate_stream() {
        let j = sample_jpeg();
        assert_eq!(stream_len(&j), Some(j.len()));
        assert!(is_decodable(&j));
    }

    #[test]
    fn finds_embedded_stream() {
        let j = sample_jpeg();
        let mut blob = vec![0u8; 100];
        blob.extend_from_slice(&j);
        blob.extend_from_slice(&[1, 2, 3]);
        assert_eq!(find_largest(&blob, 1), Some(&j[..]));
    }

    #[test]
    fn dimensions_from_sof_past_app_segments() {
        let mut j = vec![0xFF, 0xD8];
        j.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x06, 0xFF, 0xC0, 0x00, 0x00]); // APP1, fake SOF inside
        j.extend_from_slice(&[0xFF, 0xFF, 0xC2, 0x00, 0x0B, 0x08, 0x0F, 0xA0, 0x17, 0x70]);
        j.extend_from_slice(&[0x03, 0x01, 0x22, 0x00]);
        assert_eq!(
            read_dimensions(&mut std::io::Cursor::new(&j)),
            Some((6000, 4000))
        );

        let lossless = [
            0xFF, 0xD8, 0xFF, 0xC3, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00, 0x10,
        ];
        assert_eq!(read_dimensions(&mut std::io::Cursor::new(&lossless)), None);
        assert_eq!(read_dimensions(&mut std::io::Cursor::new(b"GIF89a")), None);
    }

    #[test]
    fn lossless_jpeg_is_rejected() {
        let j = [0xFF, 0xD8, 0xFF, 0xC3, 0x00, 0x02, 0xFF, 0xD9];
        assert!(!is_decodable(&j));
    }

    #[test]
    fn exif_is_replaced_and_image_data_kept() {
        let mut j = vec![0xFF, 0xD8];
        j.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB]); // APP0
        j.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x0A]); // old Exif
        j.extend_from_slice(b"Exif\0\0MM");
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0x12, 0x34, 0xFF, 0xD9]);

        let out = with_exif(&j, b"II*\0TIFF").unwrap();
        let mut expected = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x10];
        expected.extend_from_slice(b"Exif\0\0II*\0TIFF");
        expected.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB]);
        expected.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0x12, 0x34, 0xFF, 0xD9]);
        assert_eq!(out, expected);
        assert_eq!(with_exif(b"not a jpeg", b""), None);
    }

    #[test]
    fn only_exif_drops_xmp_iptc_and_comments() {
        let mut j = vec![0xFF, 0xD8];
        j.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB]); // APP0 kept
        j.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x06, b'h', b't', b't', b'p']); // XMP
        j.extend_from_slice(&[0xFF, 0xE2, 0x00, 0x04, 0xCC, 0xDD]); // ICC kept
        j.extend_from_slice(&[0xFF, 0xED, 0x00, 0x03, 0x01]); // IPTC
        j.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x03, b'c']); // comment
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0x12, 0x34, 0xFF, 0xD9]);
        let out = with_only_exif(&j, b"II*\0TIFF").unwrap();
        let mut expected = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x10];
        expected.extend_from_slice(b"Exif\0\0II*\0TIFF");
        expected.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0xAA, 0xBB]);
        expected.extend_from_slice(&[0xFF, 0xE2, 0x00, 0x04, 0xCC, 0xDD]);
        expected.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0x12, 0x34, 0xFF, 0xD9]);
        assert_eq!(out, expected);
    }

    fn collect_dqt(jpeg: &[u8]) -> DqtCollector {
        let mut dqt = DqtCollector::default();
        let mut i = 2;
        while let Some((marker, next)) = read_marker(jpeg, i) {
            if matches!(marker, 0xDA | 0xD9) {
                break;
            }
            if matches!(marker, 0x01 | 0xD0..=0xD7) {
                i = next;
                continue;
            }
            let Some(end) = skip_segment(jpeg, next) else {
                break;
            };
            if marker == 0xDB {
                dqt.push_segment(&jpeg[next + 2..end]);
            }
            i = end;
        }
        dqt
    }

    fn ijg_table(q: u32, is_16bit: bool) -> [u16; 64] {
        let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
        let max_val = if is_16bit { 65535u32 } else { 255u32 };
        let mut out = [0u16; 64];
        for k in 0..64 {
            out[k] = ((u32::from(STD_LUMA[ZIGZAG[k]]) * scale + 50) / 100).clamp(1, max_val) as u16;
        }
        out
    }

    #[test]
    fn dqt_estimates_ijg_quality_from_encoded_jpegs() {
        use image::codecs::jpeg::JpegEncoder;
        use image::{ExtendedColorType, ImageEncoder};

        let pixels = vec![128u8; 8 * 8 * 3];
        for q in [10u8, 25, 50, 75, 85, 92, 95, 100] {
            let mut buf = Vec::new();
            let enc = JpegEncoder::new_with_quality(&mut buf, q);
            enc.write_image(&pixels, 8, 8, ExtendedColorType::Rgb8)
                .unwrap();
            assert_eq!(
                collect_dqt(&buf).estimate_quality(),
                Some(u32::from(q)),
                "quality {q}"
            );
        }
    }

    #[test]
    fn dqt_handles_multi_table_16bit_and_invalid_segments() {
        // Multi-table segment: table 1 (fake q=10) followed by table 0 (q=85) -> prefers tq=0.
        let mut multi = Vec::with_capacity(2 * 65);
        multi.push(0x01); // 8-bit, tq=1
        multi.extend(ijg_table(10, false).into_iter().map(|v| v as u8));
        multi.push(0x00); // 8-bit, tq=0
        multi.extend(ijg_table(85, false).into_iter().map(|v| v as u8));
        let mut dqt = DqtCollector::default();
        dqt.push_segment(&multi);
        assert_eq!(dqt.estimate_quality(), Some(85));

        // 16-bit table (tq=2, no tq=0 fallback).
        let mut seg16 = Vec::with_capacity(1 + 128);
        seg16.push(0x12); // 16-bit, tq=2
        for v in ijg_table(20, true) {
            seg16.extend_from_slice(&v.to_be_bytes());
        }
        let mut dqt16 = DqtCollector::default();
        dqt16.push_segment(&seg16);
        assert_eq!(dqt16.estimate_quality(), Some(20));

        // Invalid pq/tq and truncated segments return None safely.
        let mut bad = DqtCollector::default();
        bad.push_segment(&[0x20, 1, 2, 3]);
        bad.push_segment(&[0x04, 1, 2, 3]);
        bad.push_segment(&[0x00; 10]);
        assert_eq!(bad.estimate_quality(), None);
    }
}
