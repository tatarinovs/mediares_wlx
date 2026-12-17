//! ICO directory entries, including RGB PNGs rejected by strict ICO decoders.

use crate::image_decode::{decode_bytes, MAX_ENCODED_BYTES};
use image::DynamicImage;
use std::io::Read;
use std::path::Path;

pub struct IconFile {
    bytes: Vec<u8>,
    pub entries: Vec<Entry>,
}

pub struct Entry {
    pub width: u32,
    pub height: u32,
    pub bits: u16,
    header: [u8; 16],
    offset: usize,
    len: usize,
}

pub fn handles(path: &Path) -> bool {
    if path.extension().is_some() {
        return crate::probe::has_extension(path, &["ico"]);
    }
    let mut head = [0u8; 6];
    let n = crate::probe::read_head(path, &mut head);
    n >= 6 && head[..4] == [0, 0, 1, 0] && u16::from_le_bytes([head[4], head[5]]) > 0
}

impl IconFile {
    pub fn open(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_ENCODED_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        Self::parse(bytes)
    }

    fn parse(bytes: Vec<u8>) -> Option<Self> {
        if bytes.len() > MAX_ENCODED_BYTES || bytes.get(..4)? != [0, 0, 1, 0] {
            return None;
        }
        let count = u16::from_le_bytes(bytes.get(4..6)?.try_into().ok()?) as usize;
        let directory_end = 6 + count * 16;
        let directory = bytes.get(6..directory_end)?;
        let mut entries = Vec::new();
        for header in directory.as_chunks::<16>().0 {
            let width = if header[0] == 0 {
                256
            } else {
                header[0] as u32
            };
            let height = if header[1] == 0 {
                256
            } else {
                header[1] as u32
            };
            let len = u32::from_le_bytes(header[8..12].try_into().ok()?) as usize;
            let offset = u32::from_le_bytes(header[12..16].try_into().ok()?) as usize;
            if offset < directory_end || len == 0 || offset.checked_add(len)? > bytes.len() {
                continue;
            }
            entries.push(Entry {
                width,
                height,
                bits: u16::from_le_bytes([header[6], header[7]]),
                header: *header,
                offset,
                len,
            });
        }
        (!entries.is_empty()).then_some(Self { bytes, entries })
    }

    pub fn decode(&self, entry: &Entry) -> Option<DynamicImage> {
        let payload = &self.bytes[entry.offset..entry.offset + entry.len];
        let img = if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
            // Validate the PNG size before allocating pixels, even if its directory lies.
            if payload.len() < 24
                || u32::from_be_bytes(payload[16..20].try_into().ok()?) != entry.width
                || u32::from_be_bytes(payload[20..24].try_into().ok()?) != entry.height
            {
                return None;
            }
            decode_bytes(payload)?
        } else {
            // Keep the ICO decoder's palette, alpha and AND-mask handling for DIBs.
            let mut single = vec![0, 0, 1, 0, 1, 0];
            single.extend_from_slice(&entry.header);
            single[18..22].copy_from_slice(&22u32.to_le_bytes());
            single.extend_from_slice(payload);
            decode_bytes(&single)?
        };
        (img.width() == entry.width && img.height() == entry.height).then_some(img)
    }

    pub fn largest(&self) -> Option<DynamicImage> {
        let mut entries: Vec<_> = self.entries.iter().collect();
        entries.sort_by_key(|e| std::cmp::Reverse((e.width * e.height, e.bits)));
        entries.into_iter().find_map(|e| self.decode(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};

    #[test]
    fn decodes_dib_alpha_and_mask() {
        let mut dib = vec![0u8; 48];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&1u32.to_le_bytes());
        dib[8..12].copy_from_slice(&2u32.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[40..44].copy_from_slice(&[0, 0, 255, 128]);
        let mut bytes = vec![0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 0, 32, 0];
        bytes.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&22u32.to_le_bytes());
        bytes.extend_from_slice(&dib);
        let icons = IconFile::parse(bytes.clone()).unwrap();
        assert_eq!(
            icons.largest().unwrap().to_rgba8().get_pixel(0, 0).0,
            [255, 0, 0, 128]
        );
        bytes[66] = 128; // AND-mask makes the only pixel transparent.
        let icons = IconFile::parse(bytes).unwrap();
        assert_eq!(icons.largest().unwrap().to_rgba8().get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn accepts_rgb_png_and_rejects_out_of_bounds_entry() {
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&[255, 0, 0], 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        let mut bytes = vec![0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 0, 0, 32, 0];
        bytes.extend_from_slice(&(png.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&22u32.to_le_bytes());
        bytes.extend_from_slice(&png);
        let icons = IconFile::parse(bytes.clone()).unwrap();
        assert_eq!(
            icons.largest().unwrap().to_rgba8().get_pixel(0, 0).0,
            [255, 0, 0, 255]
        );
        bytes[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(IconFile::parse(bytes).is_none());
    }

    #[test]
    fn handles_extensionless_ico_only() {
        let dir = std::env::temp_dir().join(format!("mediares_ico_extless_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let ico = dir.join("favicon");
        std::fs::write(&ico, [0, 0, 1, 0, 1, 0, 16, 16]).unwrap();
        assert!(handles(&ico));

        let empty_ico = dir.join("empty_ico");
        std::fs::write(&empty_ico, [0, 0, 1, 0, 0, 0]).unwrap();
        assert!(!handles(&empty_ico));

        let text = dir.join("plain");
        std::fs::write(&text, b"hello").unwrap();
        assert!(!handles(&text));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
