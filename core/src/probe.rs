//! Media type detection by file extension — the single source of truth for supported formats.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    StandardImage,
    RawImage,
    PsdImage,
    Video,
    Audio,
    /// M3U / M3U8 list of media files (opened by the viewer as a play queue).
    Playlist,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaGroup {
    Photo,
    Video,
    Audio,
}

/// Decoded by the `image` crate.
const STANDARD_IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "thm", "png", "apng", "gif", "webp", "bmp", "ico", "tga", "hdr",
];
/// Decoded by Windows Imaging Component (HEIF/AV1/JPEG XL extensions, built-in TIFF, JPEG XR and
/// DDS). TIFF goes there too: WIC reads every compression TIFF uses (old-style JPEG included), and
/// the `image` crate's decoder would cost about 300 KB of binary.
pub const WIC_IMAGE_EXTS: &[&str] = &[
    "tiff", "tif", "heic", "heif", "hif", "avif", "jxl", "jxr", "wdp", "hdp", "dds",
];
/// Whose further WIC frames are pages to turn. Other formats' frames are not: the sizes of an
/// icon, the mip levels of a DDS texture, the thumbnails and bursts of a HEIF.
pub const MULTI_PAGE_EXTS: &[&str] = &["tiff", "tif"];
/// Rendered by Direct2D.
pub const SVG_EXTS: &[&str] = &["svg", "svgz"];
#[cfg(feature = "exr")]
const EXR_EXTS: &[&str] = &["exr"];
#[cfg(not(feature = "exr"))]
const EXR_EXTS: &[&str] = &[];

/// Every still-image extension shown as `StandardImage`, whatever decodes it.
fn standard_image_exts() -> &'static [&'static str] {
    static ALL: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| [STANDARD_IMAGE_EXTS, WIC_IMAGE_EXTS, SVG_EXTS, EXR_EXTS].concat())
}

/// MPEG transport streams. Media Foundation's source for them flags every frame as a key frame
/// and seeks by a coarse estimate, landing up to a minute before the requested time.
const TRANSPORT_STREAM_EXTS: &[&str] = &["ts", "m2ts", "mts", "m2t", "tts", "trp"];

pub fn is_transport_stream(path: &Path) -> bool {
    has_extension(path, TRANSPORT_STREAM_EXTS)
}

/// Whether the extension of `path` is one of `exts` (ASCII case-insensitive).
pub fn has_extension(path: &Path, exts: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| exts.iter().any(|e| e.eq_ignore_ascii_case(ext)))
}
const RAW_EXTS: &[&str] = &[
    "cr2", "cr3", "crw", "nef", "arw", "orf", "rw2", "dng", "raf", "pef", "raw",
];
const PSD_EXTS: &[&str] = &["psd", "psb"];
const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "qt", "wmv", "asf", "webm", "m4v", "3gp", "3g2", "flv", "ts",
    "mts", "mpg", "mpeg", "vob",
];
const AUDIO_EXTS: &[&str] = &[
    "mp3", "mp2", "flac", "wav", "ogg", "oga", "opus", "m4a", "m4b", "aac", "wma", "aif", "aiff",
    "aifc", "caf", "mka", "ac3",
];
/// Video and audio only libmpv plays (FFmpeg demuxers and decoders); recognized once it is
/// found, see [`enable_mpv_formats`]. Fixed for a full build (shinchiro / zhongfly): asking the
/// DLL itself costs about a second at TC's start, and a build missing a decoder just reports
/// the file as unsupported.
const MPV_VIDEO_EXTS: &[&str] = &[
    "m2ts", "m2t", "rm", "rmvb", "ogv", "divx", "f4v", "mxf", "y4m", "dav", "nut", "dv",
];
const MPV_AUDIO_EXTS: &[&str] = &[
    "ape", "wv", "dsf", "dff", "tta", "mpc", "tak", "dts", "eac3", "thd", "mlp", "spx", "shn",
    "w64", "amr", "au", "ra", // tracker music through libopenmpt:
    "mod", "xm", "it", "s3m", "mptm",
];
const PLAYLIST_EXTS: &[&str] = &["m3u", "m3u8"];

static MPV_FORMATS: AtomicBool = AtomicBool::new(false);

/// libmpv is installed: the formats only it plays are recognized from now on.
pub fn enable_mpv_formats() {
    MPV_FORMATS.store(true, Ordering::Relaxed);
}

/// One of the formats recognized only because libmpv is installed: Media Foundation either
/// can't open it or (through a third-party source) reports the decoded PCM instead of the codec.
pub fn is_mpv_only(path: &Path) -> bool {
    has_extension(path, MPV_VIDEO_EXTS) || has_extension(path, MPV_AUDIO_EXTS)
}

fn video_exts() -> &'static [&'static str] {
    static WITH_MPV: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    if MPV_FORMATS.load(Ordering::Relaxed) {
        WITH_MPV.get_or_init(|| [VIDEO_EXTS, MPV_VIDEO_EXTS].concat())
    } else {
        VIDEO_EXTS
    }
}

fn audio_exts() -> &'static [&'static str] {
    static WITH_MPV: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    if MPV_FORMATS.load(Ordering::Relaxed) {
        WITH_MPV.get_or_init(|| [AUDIO_EXTS, MPV_AUDIO_EXTS].concat())
    } else {
        AUDIO_EXTS
    }
}

impl MediaType {
    const ALL: [MediaType; 6] = [
        MediaType::StandardImage,
        MediaType::RawImage,
        MediaType::PsdImage,
        MediaType::Video,
        MediaType::Audio,
        MediaType::Playlist,
    ];

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            MediaType::StandardImage => standard_image_exts(),
            MediaType::RawImage => RAW_EXTS,
            MediaType::PsdImage => PSD_EXTS,
            MediaType::Video => video_exts(),
            MediaType::Audio => audio_exts(),
            MediaType::Playlist => PLAYLIST_EXTS,
            MediaType::Unsupported => &[],
        }
    }

    pub fn is_image_kind(self) -> bool {
        matches!(
            self,
            MediaType::StandardImage | MediaType::RawImage | MediaType::PsdImage
        )
    }

    /// Audio or video: something with a timeline that can be played through.
    pub fn is_playable(self) -> bool {
        matches!(self, MediaType::Audio | MediaType::Video)
    }

    pub fn group(self) -> Option<MediaGroup> {
        match self {
            MediaType::StandardImage | MediaType::RawImage | MediaType::PsdImage => {
                Some(MediaGroup::Photo)
            }
            MediaType::Video => Some(MediaGroup::Video),
            MediaType::Audio => Some(MediaGroup::Audio),
            MediaType::Playlist | MediaType::Unsupported => None,
        }
    }
}

pub fn probe_file(path: &Path) -> MediaType {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return MediaType::Unsupported;
    };
    MediaType::ALL
        .into_iter()
        .find(|kind| {
            kind.extensions()
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ext))
        })
        .unwrap_or(MediaType::Unsupported)
}

/// Extension-based detection for named files; falls back to content magic bytes when the file has
/// no extension.
pub fn probe_file_or_content(path: &Path) -> MediaType {
    if path.extension().is_some() {
        return probe_file(path);
    }
    probe_extensionless(path)
}

fn probe_extensionless(path: &Path) -> MediaType {
    let Ok(mut file) = std::fs::File::open(path) else {
        return MediaType::Unsupported;
    };
    let mut buf = [0u8; 512];
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return MediaType::Unsupported,
        }
    }
    if len == 0 {
        return MediaType::Unsupported;
    }
    detect_extensionless_bytes(&buf[..len], MPV_FORMATS.load(Ordering::Relaxed))
}

fn detect_extensionless_bytes(head: &[u8], allow_video: bool) -> MediaType {
    if let Ok(fmt) = image::guess_format(head) {
        if fmt.reading_enabled() && valid_extensionless_image_header(fmt, head) {
            return MediaType::StandardImage;
        }
    }
    if allow_video && looks_like_video_container(head) {
        return MediaType::Video;
    }
    MediaType::Unsupported
}

fn valid_extensionless_image_header(fmt: image::ImageFormat, head: &[u8]) -> bool {
    match fmt {
        // `guess_format` matches `"BM"` alone; validate pixel offset and DIB header size so plain
        // text starting with `"BM"` is never opened as a bitmap.
        image::ImageFormat::Bmp => {
            if head.len() < 26 {
                return false;
            }
            let pixel_offset = u32::from_le_bytes([head[10], head[11], head[12], head[13]]);
            let dib_size = u32::from_le_bytes([head[14], head[15], head[16], head[17]]);
            pixel_offset >= 26 && matches!(dib_size, 12 | 40 | 52 | 56 | 64 | 108 | 124)
        }
        image::ImageFormat::Ico => {
            head.len() >= 22 && u16::from_le_bytes([head[4], head[5]]) > 0
        }
        _ => true,
    }
}

fn looks_like_video_container(head: &[u8]) -> bool {
    // ISO BMFF (`ftyp`): allowlist video/MP4 brands and reject audio-only / image brands.
    if head.len() >= 16 && &head[4..8] == b"ftyp" {
        let box_size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if box_size < 16 {
            return false;
        }
        let major = &head[8..12];
        let is_video_major = matches!(
            major,
            b"isom"
                | b"iso2"
                | b"iso3"
                | b"iso4"
                | b"iso5"
                | b"iso6"
                | b"mp41"
                | b"mp42"
                | b"avc1"
                | b"M4V "
                | b"M4VH"
                | b"M4VP"
                | b"qt  "
                | b"f4v "
                | b"dash"
                | b"MSNV"
                | b"mp4v"
                | b"mmp4"
        ) || major.starts_with(b"3gp")
            || major.starts_with(b"3g2");
        if !is_video_major {
            return false;
        }
        let is_generic_iso = matches!(
            major,
            b"isom" | b"iso2" | b"iso3" | b"iso4" | b"iso5" | b"iso6" | b"mp41" | b"mp42"
        );
        if is_generic_iso {
            let end = box_size.min(head.len());
            let mut has_non_video_compat = false;
            let mut has_explicit_video_compat = false;
            for brand in head[16..end].as_chunks::<4>().0 {
                if matches!(
                    brand,
                    b"mif1"
                        | b"msf1"
                        | b"heic"
                        | b"heix"
                        | b"avif"
                        | b"avis"
                        | b"M4A "
                        | b"M4B "
                        | b"M4P "
                        | b"mp4a"
                        | b"crx "
                ) {
                    has_non_video_compat = true;
                } else if matches!(
                    brand,
                    b"avc1" | b"M4V " | b"mp4v" | b"hvc1" | b"hev1" | b"vp09" | b"av01"
                ) {
                    has_explicit_video_compat = true;
                }
            }
            if has_non_video_compat && !has_explicit_video_compat {
                return false;
            }
        }
        return true;
    }
    // Matroska / WebM (`EBML`).
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        && (head.windows(8).any(|w| w == b"matroska") || head.windows(4).any(|w| w == b"webm"))
    {
        return true;
    }
    // AVI (`RIFF....AVI `).
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        return true;
    }
    // FLV.
    if head.len() >= 9 && &head[0..4] == b"FLV\x01" {
        return true;
    }
    // ASF / WMV.
    if head.starts_with(&[
        0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE,
        0x6C,
    ]) {
        return true;
    }
    // MPEG-PS.
    if head.len() >= 5
        && head.starts_with(&[0x00, 0x00, 0x01, 0xBA])
        && ((head[4] & 0xC0) == 0x40 || (head[4] & 0xF0) == 0x20)
    {
        return true;
    }
    // MPEG-TS (sync byte 0x47 at 188-byte or 192-byte packet stride).
    (head.len() >= 377 && head[0] == 0x47 && head[188] == 0x47 && head[376] == 0x47)
        || (head.len() >= 389 && head[4] == 0x47 && head[196] == 0x47 && head[388] == 0x47)
}

/// Builds a TC detect-string fragment `EXT="JPG" | EXT="JPEG" | ...` for the given kinds.
pub fn detect_extensions(kinds: &[MediaType]) -> String {
    kinds
        .iter()
        .flat_map(|k| k.extensions())
        .map(|e| format!("EXT=\"{}\"", e.to_ascii_uppercase()))
        .collect::<Vec<_>>()
        .join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_is_case_insensitive() {
        assert_eq!(probe_file(Path::new("a/B.JpG")), MediaType::StandardImage);
        assert_eq!(probe_file(Path::new("x.PSB")), MediaType::PsdImage);
        assert_eq!(probe_file(Path::new("x.cr3")), MediaType::RawImage);
        assert_eq!(probe_file(Path::new("noext")), MediaType::Unsupported);
        assert_eq!(probe_file(Path::new("x.FLAC")), MediaType::Audio);
        assert_eq!(probe_file(Path::new("list.m3u8")), MediaType::Playlist);
        assert_eq!(
            probe_file(Path::new("IMG_1.HEIC")),
            MediaType::StandardImage
        );
        assert_eq!(probe_file(Path::new("t.tga")), MediaType::StandardImage);
        assert_eq!(probe_file(Path::new("anim.APNG")), MediaType::StandardImage);
    }

    #[test]
    fn detect_string_lists_every_extension() {
        let s = detect_extensions(&[MediaType::RawImage, MediaType::PsdImage]);
        for ext in RAW_EXTS.iter().chain(PSD_EXTS) {
            assert!(s.contains(&format!("EXT=\"{}\"", ext.to_ascii_uppercase())));
        }
    }

    #[test]
    fn media_type_group_maps_all_variants() {
        assert_eq!(MediaType::StandardImage.group(), Some(MediaGroup::Photo));
        assert_eq!(MediaType::RawImage.group(), Some(MediaGroup::Photo));
        assert_eq!(MediaType::PsdImage.group(), Some(MediaGroup::Photo));
        assert_eq!(MediaType::Video.group(), Some(MediaGroup::Video));
        assert_eq!(MediaType::Audio.group(), Some(MediaGroup::Audio));
        assert_eq!(MediaType::Playlist.group(), None);
        assert_eq!(MediaType::Unsupported.group(), None);
    }

    #[test]
    fn detect_extensionless_images_accepts_compiled_formats_and_rejects_noise() {
        // JPEG, PNG, GIF, WebP
        assert_eq!(
            detect_extensionless_bytes(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F'], false),
            MediaType::StandardImage
        );
        assert_eq!(
            detect_extensionless_bytes(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR", false),
            MediaType::StandardImage
        );
        assert_eq!(
            detect_extensionless_bytes(b"GIF89a\x01\x00\x01\x00", false),
            MediaType::StandardImage
        );
        assert_eq!(
            detect_extensionless_bytes(b"RIFF\x24\x00\x00\x00WEBPVP8 ", false),
            MediaType::StandardImage
        );

        // Valid BMP (header 14 bytes + 40-byte BITMAPINFOHEADER, pixel offset 54)
        let mut bmp = [0u8; 26];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        assert_eq!(
            detect_extensionless_bytes(&bmp, false),
            MediaType::StandardImage
        );

        // Plain text starting with "BM" must not be treated as BMP
        assert_eq!(
            detect_extensionless_bytes(b"BM hello world this is plain text!!", false),
            MediaType::Unsupported
        );

        // Valid ICO (count = 1) vs zero-count ICO
        let mut ico = [0u8; 22];
        ico[2..4].copy_from_slice(&1u16.to_le_bytes());
        ico[4..6].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(
            detect_extensionless_bytes(&ico, false),
            MediaType::StandardImage
        );
        ico[4..6].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            detect_extensionless_bytes(&ico, false),
            MediaType::Unsupported
        );

        // TIFF, HEIC, AVIF, plain text, empty
        assert_eq!(
            detect_extensionless_bytes(b"II*\x00\x08\x00\x00\x00", false),
            MediaType::Unsupported
        );
        assert_eq!(
            detect_extensionless_bytes(b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic", true),
            MediaType::Unsupported
        );
        assert_eq!(
            detect_extensionless_bytes(b"\x00\x00\x00\x18ftypavif\x00\x00\x00\x00mif1avif", true),
            MediaType::Unsupported
        );
        assert_eq!(
            detect_extensionless_bytes(b"# Makefile\nall:\n\techo hi\n", true),
            MediaType::Unsupported
        );
        assert_eq!(detect_extensionless_bytes(&[], true), MediaType::Unsupported);
    }

    #[test]
    fn detect_extensionless_videos_respects_allow_video_and_excludes_audio() {
        let mp4_isom = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomavc1";
        let mp4_mp42 = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";
        let mkv = b"\x1A\x45\xDF\xA3\x9F\x42\x86\x81\x01\x42\x82\x88matroska";
        let webm = b"\x1A\x45\xDF\xA3\x9F\x42\x82\x84webm";
        let avi = b"RIFF\x24\x00\x00\x00AVI LIST";
        let flv = b"FLV\x01\x05\x00\x00\x00\x09";
        let asf = [
            0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62,
            0xCE, 0x6C,
        ];
        let mpeg_ps = [0x00, 0x00, 0x01, 0xBA, 0x44];
        let mut mpeg_ts = [0u8; 377];
        mpeg_ts[0] = 0x47;
        mpeg_ts[188] = 0x47;
        mpeg_ts[376] = 0x47;

        for sample in [
            &mp4_isom[..],
            &mp4_mp42[..],
            &mkv[..],
            &webm[..],
            &avi[..],
            &flv[..],
            &asf[..],
            &mpeg_ps[..],
            &mpeg_ts[..],
        ] {
            assert_eq!(detect_extensionless_bytes(sample, false), MediaType::Unsupported);
            assert_eq!(detect_extensionless_bytes(sample, true), MediaType::Video);
        }

        // Audio-only or image ftyp / audio formats stay Unsupported even with allow_video=true.
        assert_eq!(
            detect_extensionless_bytes(b"\x00\x00\x00\x18ftypM4A \x00\x00\x00\x00M4A isom", true),
            MediaType::Unsupported
        );
        assert_eq!(
            detect_extensionless_bytes(b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomM4A ", true),
            MediaType::Unsupported
        );
        assert_eq!(
            detect_extensionless_bytes(b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomheic", true),
            MediaType::Unsupported
        );
        assert_eq!(
            detect_extensionless_bytes(b"ID3\x04\x00\x00\x00\x00\x00\x00", true),
            MediaType::Unsupported
        );
        assert_eq!(
            detect_extensionless_bytes(b"fLaC\x00\x00\x00\x22", true),
            MediaType::Unsupported
        );
    }

    #[test]
    fn probe_file_or_content_only_sniffs_when_extension_is_absent() {
        let dir = std::env::temp_dir().join(format!("mediares_probe_extless_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let noext = dir.join("cached_image");
        let with_ext = dir.join("cached_image.txt");
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00";
        std::fs::write(&noext, png).unwrap();
        std::fs::write(&with_ext, png).unwrap();

        assert_eq!(probe_file(&noext), MediaType::Unsupported);
        assert_eq!(probe_file_or_content(&noext), MediaType::StandardImage);
        assert_eq!(probe_file_or_content(&with_ext), MediaType::Unsupported);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
