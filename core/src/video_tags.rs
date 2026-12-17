//! Descriptive tags of video files (title, artist, date...), parsed here for Matroska/WebM and
//! MP4/MOV. Only the header and tag elements are read, never the frames.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub director: Option<String>,
    /// As written in the file ("2019", "2019-07-10T12:00:00+03:00"...).
    pub date: Option<String>,
    pub genre: Option<String>,
    pub comment: Option<String>,
    /// Transfer characteristics of the video track (ITU-T H.273 code: 16 is PQ, 18 is HLG), where
    /// the container states them (Matroska's Colour element).
    pub transfer: Option<u64>,
    /// Chapters: start in seconds and name (may be empty), in order.
    pub chapters: Vec<(f64, String)>,
    pub audio_streams: Option<u32>,
    pub audio_lang: Option<String>,
    pub subtitle_streams: Option<u32>,
    pub subtitle_lang: Option<String>,
    pub video_bitrate_kbps: Option<u32>,
    pub audio_bitrate_kbps: Option<u32>,
}

impl VideoTags {
    /// The year the date starts with ("2019", "2019-07-10...", "2022:12:31 ...").
    pub fn year(&self) -> Option<u32> {
        let date = self.date.as_deref()?.trim();
        let digits = date
            .get(..4)
            .filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
        let rest_is_separate = !date[4..].starts_with(|c: char| c.is_ascii_digit());
        digits
            .parse()
            .ok()
            .filter(|y| (1800..=2200).contains(y) && rest_is_separate)
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// "HDR10", "HLG" or "SDR" from [`Self::transfer`].
    pub fn dynamic_range(&self) -> Option<&'static str> {
        match self.transfer? {
            // 2: unspecified.
            2 => None,
            16 => Some("HDR10"),
            18 => Some("HLG"),
            _ => Some("SDR"),
        }
    }
}

#[derive(Clone, Copy)]
enum Container {
    Matroska,
    Mp4,
}

fn container(path: &Path) -> Option<Container> {
    use crate::probe::has_extension;
    if path.extension().is_some() {
        return if has_extension(path, &["mkv", "webm", "mka", "mk3d"]) {
            Some(Container::Matroska)
        } else if has_extension(path, &["mp4", "m4v", "mov", "qt", "3gp", "3g2"]) {
            Some(Container::Mp4)
        } else {
            None
        };
    }
    let mut buf = [0u8; 64];
    let n = crate::probe::read_head(path, &mut buf);
    let head = &buf[..n];
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        Some(Container::Matroska)
    } else if crate::probe::is_video_ftyp(head) {
        Some(Container::Mp4)
    } else {
        None
    }
}

/// Whether tags are parsed for this file's container (by extension; nothing is read).
pub fn has_tag_reader(path: &Path) -> bool {
    container(path).is_some()
}

pub(crate) fn is_mp4_container(path: &Path) -> bool {
    matches!(container(path), Some(Container::Mp4))
}

/// Parses an integer bits-per-second string (e.g. Matroska `BPS` tag) into kbit/s.
pub fn parse_bps_str(s: &str) -> Option<u32> {
    s.trim()
        .parse::<u64>()
        .ok()
        .and_then(crate::video_frame::bps_to_kbps)
}

/// Parses a Matroska statistics `DURATION` tag (`HH:MM:SS` or `HH:MM:SS.fffffffff`) into seconds.
pub fn parse_mkv_duration(s: &str) -> Option<f64> {
    let mut parts = s.trim().split(':');
    let (Some(h), Some(m), Some(sec), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if h.is_empty()
        || m.is_empty()
        || sec.is_empty()
        || !h.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
        || !sec.bytes().next().is_some_and(|b| b.is_ascii_digit())
        || !sec.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let h: u64 = h.parse().ok()?;
    let m: u64 = m.parse().ok().filter(|&m| m < 60)?;
    let sec: f64 = sec.parse().ok().filter(|&s: &f64| s.is_finite() && (0.0..60.0).contains(&s))?;
    let total = h as f64 * 3600.0 + m as f64 * 60.0 + sec;
    (total > 0.0 && total.is_finite()).then_some(total)
}

/// Track bitrates computed from MP4 `stsz` and `mdhd` for the first video and audio tracks.
pub(crate) fn mp4_track_bitrates(path: &Path) -> Option<(Option<u32>, Option<u32>)> {
    let file = File::open(path).ok()?;
    let mut r = BufReader::new(file);
    read_mp4_track_bitrates(&mut r)
}

/// Some(empty) means the supported container was read successfully without tags.
pub(crate) fn try_read_video_tags(path: &Path) -> Option<VideoTags> {
    let container = container(path)?;
    let file = File::open(path).ok()?;
    let mut r = BufReader::new(file);
    match container {
        Container::Matroska => read_matroska(&mut r),
        Container::Mp4 => read_mp4(&mut r),
    }
}

fn clean(s: &str) -> Option<String> {
    let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!s.is_empty()).then(|| s.to_string())
}

/// Keeps the first value found for a field.
fn fill(slot: &mut Option<String>, value: Option<String>) {
    if slot.is_none() {
        *slot = value;
    }
}

// ---------------------------------------------------------------------------------------------
// MP4 / QuickTime
// ---------------------------------------------------------------------------------------------

/// Larger `udta` boxes are not read.
const MAX_UDTA: u64 = 4 << 20;

/// More boxes on one level means a damaged or crafted file; `moov`/`udta` come far earlier.
const MAX_BOXES: usize = 4096;

/// Boxes `(type, payload start, payload end)` between `start` and `end` of the file.
fn mp4_boxes<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> Option<Vec<([u8; 4], u64, u64)>> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos + 8 <= end && out.len() < MAX_BOXES {
        let mut hdr = [0u8; 8];
        r.seek(SeekFrom::Start(pos)).ok()?;
        r.read_exact(&mut hdr).ok()?;
        let kind = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (size, header) = match u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) {
            0 => (end - pos, 8),
            1 => {
                let mut big = [0u8; 8];
                r.read_exact(&mut big).ok()?;
                (u64::from_be_bytes(big), 16)
            }
            n => (n as u64, 8),
        };
        if size < header || pos.saturating_add(size) > end {
            return None;
        }
        out.push((kind, pos + header, pos + size));
        pos += size;
    }
    (pos == end).then_some(out)
}

/// Boxes of an in-memory payload.
fn mp4_children(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let kind: [u8; 4] = data.get(4..8)?.try_into().ok()?;
        let size = if size == 0 { data.len() } else { size };
        let payload = data.get(8..size)?;
        data = &data[size..];
        Some((kind, payload))
    })
}

fn read_mp4<R: Read + Seek>(r: &mut R) -> Option<VideoTags> {
    let len = r.seek(SeekFrom::End(0)).ok()?;
    let top = mp4_boxes(r, 0, len)?;
    if !top
        .first()
        .is_some_and(|(kind, _, _)| matches!(kind, b"ftyp" | b"moov" | b"wide" | b"free" | b"mdat"))
    {
        return None;
    }
    let (_, moov_start, moov_end) = *top.iter().find(|(kind, _, _)| kind == b"moov")?;
    let mut tags = VideoTags::default();
    let moov_children = mp4_boxes(r, moov_start, moov_end)?;
    let mut audio_streams = 0u32;
    let mut audio_lang = None;
    let mut saw_track = false;
    for (_, trak_start, trak_end) in moov_children
        .iter()
        .copied()
        .filter(|(kind, _, _)| kind == b"trak")
    {
        saw_track = true;
        let Some(trak_boxes) = mp4_boxes(r, trak_start, trak_end) else {
            continue;
        };
        let Some((_, mdia_start, mdia_end)) =
            trak_boxes.into_iter().find(|(kind, _, _)| kind == b"mdia")
        else {
            continue;
        };
        let Some(mdia_boxes) = mp4_boxes(r, mdia_start, mdia_end) else {
            continue;
        };
        let mut handler = None;
        let mut mdhd_lang = None;
        for (kind, s, e) in mdia_boxes {
            if kind == *b"hdlr" && e - s <= 4096 {
                let mut hdlr = vec![0u8; (e - s) as usize];
                if r.seek(SeekFrom::Start(s)).is_ok() && r.read_exact(&mut hdlr).is_ok() {
                    handler = hdlr
                        .get(8..12)
                        .and_then(|code| <[u8; 4]>::try_from(code).ok());
                }
            } else if kind == *b"mdhd" && e - s <= 256 {
                let mut mdhd = vec![0u8; (e - s) as usize];
                if r.seek(SeekFrom::Start(s)).is_ok() && r.read_exact(&mut mdhd).is_ok() {
                    mdhd_lang = parse_mp4_mdhd_lang(&mdhd);
                }
            }
        }
        match handler.as_ref() {
            Some(b"soun") => {
                audio_streams += 1;
                if audio_streams == 1 {
                    audio_lang = mdhd_lang;
                }
            }
            Some(b"sbtl" | b"subt") => {
                add_subtitle(&mut tags, || mdhd_lang);
            }
            _ => {}
        }
    }
    if saw_track {
        tags.audio_streams = Some(audio_streams);
        tags.subtitle_streams.get_or_insert(0);
    }
    tags.audio_lang = audio_lang;
    // Only the movie's own udta; tracks may have theirs, about the track.
    for (_, start, end) in moov_children
        .into_iter()
        .filter(|(kind, _, _)| kind == b"udta")
    {
        if end - start > MAX_UDTA {
            return None; // Not read, so do not cache this as an absence of tags.
        }
        let mut udta = vec![0u8; (end - start) as usize];
        r.seek(SeekFrom::Start(start)).ok()?;
        r.read_exact(&mut udta).ok()?;
        parse_udta(&udta, &mut tags);
    }
    Some(tags)
}

fn parse_mp4_mdhd_lang(mdhd: &[u8]) -> Option<String> {
    let version = *mdhd.first()?;
    let off = match version {
        0 => 20,
        1 => 32,
        _ => return None,
    };
    let packed = u16::from_be_bytes(mdhd.get(off..off + 2)?.try_into().ok()?);
    let c1 = ((packed >> 10) & 0x1F) as u8;
    let c2 = ((packed >> 5) & 0x1F) as u8;
    let c3 = (packed & 0x1F) as u8;
    if !(1..=26).contains(&c1) || !(1..=26).contains(&c2) || !(1..=26).contains(&c3) {
        return None;
    }
    let s = String::from_utf8(vec![c1 + 0x60, c2 + 0x60, c3 + 0x60]).ok()?;
    (s != "und").then_some(s)
}

fn parse_mp4_mdhd_duration(mdhd: &[u8]) -> Option<f64> {
    let version = *mdhd.first()?;
    let (timescale, duration) = match version {
        0 => {
            let ts = u32::from_be_bytes(mdhd.get(12..16)?.try_into().ok()?);
            let dur = u32::from_be_bytes(mdhd.get(16..20)?.try_into().ok()?);
            (ts, u64::from(dur))
        }
        1 => {
            let ts = u32::from_be_bytes(mdhd.get(20..24)?.try_into().ok()?);
            let dur = u64::from_be_bytes(mdhd.get(24..32)?.try_into().ok()?);
            (ts, dur)
        }
        _ => return None,
    };
    (timescale > 0 && duration > 0).then(|| duration as f64 / f64::from(timescale))
}

fn parse_mp4_stsz_bytes<R: Read + Seek>(
    r: &mut R,
    start: u64,
    end: u64,
    is_audio: bool,
) -> Option<u64> {
    let len = end.checked_sub(start)?;
    if len < 12 {
        return None;
    }
    let mut hdr = [0u8; 12];
    r.seek(SeekFrom::Start(start)).ok()?;
    r.read_exact(&mut hdr).ok()?;
    let sample_size = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let sample_count = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    if sample_size > 0 {
        if is_audio && sample_size <= 4 {
            return None;
        }
        return u64::from(sample_size)
            .checked_mul(u64::from(sample_count))
            .filter(|&b| b > 0);
    }
    if sample_count == 0 || sample_count > 4_000_000 || u64::from(sample_count) * 4 > len - 12 {
        return None;
    }
    let mut total = 0u64;
    let mut remaining = sample_count as usize * 4;
    let mut buf = [0u8; 16384];
    while remaining > 0 {
        let chunk = remaining.min(buf.len());
        let aligned = chunk & !3;
        r.read_exact(&mut buf[..aligned]).ok()?;
        for entry in buf[..aligned].as_chunks::<4>().0 {
            total = total.checked_add(u64::from(u32::from_be_bytes(*entry)))?;
        }
        remaining -= aligned;
    }
    (total > 0).then_some(total)
}

fn read_mp4_track_bitrates<R: Read + Seek>(r: &mut R) -> Option<(Option<u32>, Option<u32>)> {
    let len = r.seek(SeekFrom::End(0)).ok()?;
    let top = mp4_boxes(r, 0, len)?;
    if !top
        .first()
        .is_some_and(|(kind, _, _)| matches!(kind, b"ftyp" | b"moov" | b"wide" | b"free" | b"mdat"))
    {
        return None;
    }
    let (_, moov_start, moov_end) = *top.iter().find(|(kind, _, _)| kind == b"moov")?;
    let moov_children = mp4_boxes(r, moov_start, moov_end)?;
    let mut seen_video = false;
    let mut seen_audio = false;
    let mut video_kbps = None;
    let mut audio_kbps = None;
    for (_, trak_start, trak_end) in moov_children
        .into_iter()
        .filter(|(kind, _, _)| kind == b"trak")
    {
        if seen_video && seen_audio {
            break;
        }
        let Some(trak_boxes) = mp4_boxes(r, trak_start, trak_end) else {
            continue;
        };
        let Some((_, mdia_start, mdia_end)) =
            trak_boxes.into_iter().find(|(kind, _, _)| kind == b"mdia")
        else {
            continue;
        };
        let Some(mdia_boxes) = mp4_boxes(r, mdia_start, mdia_end) else {
            continue;
        };
        let mut handler = None;
        let mut duration_sec = None;
        let mut minf_span = None;
        for (kind, s, e) in mdia_boxes {
            if kind == *b"hdlr" && e - s <= 4096 {
                let mut hdlr = vec![0u8; (e - s) as usize];
                if r.seek(SeekFrom::Start(s)).is_ok() && r.read_exact(&mut hdlr).is_ok() {
                    handler = hdlr
                        .get(8..12)
                        .and_then(|code| <[u8; 4]>::try_from(code).ok());
                }
            } else if kind == *b"mdhd" && e - s <= 256 {
                let mut mdhd = vec![0u8; (e - s) as usize];
                if r.seek(SeekFrom::Start(s)).is_ok() && r.read_exact(&mut mdhd).is_ok() {
                    duration_sec = parse_mp4_mdhd_duration(&mdhd);
                }
            } else if kind == *b"minf" {
                minf_span = Some((s, e));
            }
        }
        let is_video = matches!(handler.as_ref(), Some(b"vide")) && !seen_video;
        let is_audio = matches!(handler.as_ref(), Some(b"soun")) && !seen_audio;
        if !is_video && !is_audio {
            continue;
        }
        if is_video {
            seen_video = true;
        } else {
            seen_audio = true;
        }
        let (Some(dur), Some((minf_s, minf_e))) = (duration_sec, minf_span) else {
            continue;
        };
        let Some(minf_boxes) = mp4_boxes(r, minf_s, minf_e) else {
            continue;
        };
        let Some((_, stbl_s, stbl_e)) = minf_boxes.into_iter().find(|(kind, _, _)| kind == b"stbl")
        else {
            continue;
        };
        let Some(stbl_boxes) = mp4_boxes(r, stbl_s, stbl_e) else {
            continue;
        };
        let Some((_, stsz_s, stsz_e)) = stbl_boxes.into_iter().find(|(kind, _, _)| kind == b"stsz")
        else {
            continue;
        };
        let kbps = parse_mp4_stsz_bytes(r, stsz_s, stsz_e, is_audio)
            .and_then(|bytes| crate::video_frame::bytes_duration_to_kbps(bytes, dur));
        if is_video {
            video_kbps = kbps;
        } else {
            audio_kbps = kbps;
        }
    }
    Some((video_kbps, audio_kbps))
}

/// `udta` holds iTunes-style `meta/ilst` items, QuickTime `©xxx` text atoms, or 3GPP `titl`/`auth`...
fn parse_udta(udta: &[u8], tags: &mut VideoTags) {
    for (kind, payload) in mp4_children(udta) {
        match &kind {
            b"meta" => {
                // A full box (version + flags) in MP4; QuickTime writes it without them.
                let body = if payload.get(4..8) == Some(b"hdlr") {
                    payload
                } else {
                    payload.get(4..).unwrap_or_default()
                };
                for (_, ilst) in mp4_children(body).filter(|(k, _)| k == b"ilst") {
                    for (item, data) in mp4_children(ilst) {
                        apply_mp4(&item, ilst_text(data), tags);
                    }
                }
            }
            [0xA9, ..] => apply_mp4(&kind, quicktime_text(payload), tags),
            b"titl" | b"auth" | b"perf" | b"dscp" | b"gnre" | b"yrrc" => {
                apply_mp4(&kind, threegpp_text(&kind, payload), tags)
            }
            b"chpl" if tags.chapters.is_empty() => tags.chapters = nero_chapters(payload),
            _ => {}
        }
    }
}

/// Nero `chpl` chapters (ffmpeg writes them into MP4): version and flags, 4 reserved bytes, the
/// count, then per chapter its start (100 ns units, 64 bits) and a length-prefixed UTF-8 title.
fn nero_chapters(payload: &[u8]) -> Vec<(f64, String)> {
    let Some((&count, mut rest)) = payload.get(8..).and_then(<[u8]>::split_first) else {
        return Vec::new();
    };
    let mut chapters = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let Some(start) = rest
            .get(..8)
            .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
        else {
            break;
        };
        let Some(&len) = rest.get(8) else { break };
        let Some(title) = rest.get(9..9 + len as usize) else {
            break;
        };
        chapters.push((start as f64 / 1e7, utf8_title(title)));
        rest = &rest[9 + len as usize..];
    }
    chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
    chapters
}

fn utf8_title(bytes: &[u8]) -> String {
    clean(&String::from_utf8_lossy(bytes)).unwrap_or_default()
}

fn apply_mp4(kind: &[u8; 4], value: Option<String>, tags: &mut VideoTags) {
    let slot = match kind {
        b"\xA9nam" | b"titl" => &mut tags.title,
        b"\xA9ART" | b"\xA9aut" | b"auth" | b"perf" => &mut tags.artist,
        b"\xA9dir" => &mut tags.director,
        b"\xA9day" | b"yrrc" => &mut tags.date,
        b"\xA9gen" | b"gnre" => &mut tags.genre,
        b"\xA9cmt" | b"\xA9des" | b"desc" | b"ldes" | b"dscp" | b"\xA9inf" => &mut tags.comment,
        _ => return,
    };
    fill(slot, value);
}

/// Value of an `ilst` item: its `data` box, if it is text (type 1, UTF-8).
fn ilst_text(item: &[u8]) -> Option<String> {
    let (_, data) = mp4_children(item).find(|(k, _)| k == b"data")?;
    let kind = u32::from_be_bytes(data.get(..4)?.try_into().ok()?);
    (kind == 1)
        .then(|| clean(&String::from_utf8_lossy(data.get(8..)?)))
        .flatten()
}

/// QuickTime text atom: 16-bit length, 16-bit language, text (the first of possibly several).
fn quicktime_text(payload: &[u8]) -> Option<String> {
    if payload.get(4..8) == Some(b"data") {
        // Some muxers put an ilst-style `data` box here instead.
        return ilst_text(payload);
    }
    let len = u16::from_be_bytes(payload.get(..2)?.try_into().ok()?) as usize;
    clean(&String::from_utf8_lossy(payload.get(4..4 + len)?))
}

/// 3GPP asset box: version/flags, then a 16-bit language and UTF-8 or UTF-16 (BOM) text;
/// `yrrc` holds a 16-bit year instead.
fn threegpp_text(kind: &[u8; 4], payload: &[u8]) -> Option<String> {
    if kind == b"yrrc" {
        let year = u16::from_be_bytes(payload.get(4..6)?.try_into().ok()?);
        return (year > 0).then(|| year.to_string());
    }
    let text = payload.get(6..)?;
    if let Some(utf16) = text.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = utf16
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return clean(&String::from_utf16_lossy(&units));
    }
    clean(&String::from_utf8_lossy(text))
}

// ---------------------------------------------------------------------------------------------
// Matroska (EBML)
// ---------------------------------------------------------------------------------------------

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TITLE: u32 = 0x7BA9;
const TAGS: u32 = 0x1254_C367;
const TAG: u32 = 0x7373;
const TARGETS: u32 = 0x63C0;
const TAG_TRACK_UID: u32 = 0x63C5;
/// Targets aimed at an edition, chapter or attachment — not global and not per-track statistics.
const OTHER_TARGET_UIDS: [u32; 3] = [0x63C9, 0x63C4, 0x63C6];
const SIMPLE_TAG: u32 = 0x67C8;
const TAG_NAME: u32 = 0x45A3;
const TAG_STRING: u32 = 0x4487;
const CLUSTER: u32 = 0x1F43_B675;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_UID: u32 = 0x73C5;
const TRACK_TYPE: u32 = 0x83;
const VIDEO_TRACK: u64 = 1;
const AUDIO_TRACK: u64 = 2;
const SUBTITLE_TRACK: u64 = 0x11;
const MKV_LANGUAGE: u32 = 0x22_B59C;
const MKV_LANGUAGE_IETF: u32 = 0x22_B59D;
const VIDEO: u32 = 0xE0;
const COLOUR: u32 = 0x55B0;
const TRANSFER_CHARACTERISTICS: u32 = 0x55BA;
const CHAPTERS: u32 = 0x1043_A770;
const EDITION_ENTRY: u32 = 0x45B9;
const EDITION_FLAG_HIDDEN: u32 = 0x45BD;
const CHAPTER_ATOM: u32 = 0xB6;
const CHAPTER_TIME_START: u32 = 0x91;
const CHAPTER_FLAG_HIDDEN: u32 = 0x98;
const CHAPTER_DISPLAY: u32 = 0x80;
const CHAP_STRING: u32 = 0x85;

/// Larger Info / Tags / SeekHead elements are not read.
const MAX_ELEMENT: u64 = 4 << 20;

/// Size of an element whose end isn't known (live recordings).
const UNKNOWN_SIZE: u64 = u64::MAX;

/// Reads an element ID (its length marker kept, as the spec writes IDs).
fn read_id(r: &mut impl Read) -> Option<u32> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first).ok()?;
    let len = first[0].leading_zeros() as usize + 1;
    if len > 4 {
        return None;
    }
    let mut id = first[0] as u32;
    let mut rest = [0u8; 3];
    r.read_exact(&mut rest[..len - 1]).ok()?;
    for &b in &rest[..len - 1] {
        id = id << 8 | b as u32;
    }
    Some(id)
}

/// Reads an element size (length marker dropped); all-ones means [`UNKNOWN_SIZE`].
fn read_size(r: &mut impl Read) -> Option<u64> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first).ok()?;
    let len = first[0].leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    let mut value = (first[0] as u64) & (0xFF >> len);
    let mut all_ones = value == 0xFF >> len;
    let mut rest = [0u8; 7];
    r.read_exact(&mut rest[..len - 1]).ok()?;
    for &b in &rest[..len - 1] {
        value = value << 8 | b as u64;
        all_ones &= b == 0xFF;
    }
    Some(if all_ones { UNKNOWN_SIZE } else { value })
}

/// Child elements `(id, payload)` of an element already in memory; stops at the first malformed one.
fn children(mut data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let mut r = data;
        let id = read_id(&mut r)?;
        let size = read_size(&mut r)?;
        let size = usize::try_from(size).ok().filter(|&s| s <= r.len())?;
        let (payload, rest) = r.split_at(size);
        data = rest;
        Some((id, payload))
    })
}

fn uint(data: &[u8]) -> u64 {
    data.iter().take(8).fold(0, |v, &b| v << 8 | b as u64)
}

fn utf8(data: &[u8]) -> Option<String> {
    clean(&String::from_utf8_lossy(data))
}

#[derive(Default)]
struct MkvTrackStats {
    video_uid: Option<u64>,
    audio_uid: Option<u64>,
    track_bitrates: Vec<(u64, u32)>,
}

fn read_matroska<R: Read + Seek>(r: &mut R) -> Option<VideoTags> {
    if read_id(r)? != EBML {
        return None;
    }
    let header = read_size(r)?;
    r.seek(SeekFrom::Current(i64::try_from(header).ok()?))
        .ok()?;
    if read_id(r)? != SEGMENT {
        return None;
    }
    let segment_size = read_size(r)?;
    let segment_start = r.stream_position().ok()?;
    let file_end = r.seek(SeekFrom::End(0)).ok()?;
    let segment_end = if segment_size == UNKNOWN_SIZE {
        file_end
    } else {
        segment_start
            .checked_add(segment_size)
            .filter(|&end| end <= file_end)?
    };
    r.seek(SeekFrom::Start(segment_start)).ok()?;

    let mut tags = VideoTags::default();
    let mut stats = MkvTrackStats::default();
    // Read in place or found through the SeekHead, for Info, Tags, Tracks and Chapters.
    const WANTED: [u32; 4] = [INFO, TAGS, TRACKS, CHAPTERS];
    let mut seen = [false; 4];
    let mut at: [Option<u64>; 4] = [None; 4];
    let slot = |id: u32| WANTED.iter().position(|&w| w == id);

    // Top-level elements in order, up to the first cluster (the frames); Info and Tags usually
    // come before it, and SeekHead says where they are if not.
    loop {
        let pos = r.stream_position().ok()?;
        if pos >= segment_end {
            break;
        }
        let (id, size) = (read_id(r)?, read_size(r)?);
        if id == CLUSTER || size == UNKNOWN_SIZE {
            break;
        }
        if r.stream_position().ok()?.checked_add(size)? > segment_end {
            return None;
        }
        if WANTED.contains(&id) && size > MAX_ELEMENT {
            return None;
        }
        match id {
            SEEK_HEAD | INFO | TAGS | TRACKS | CHAPTERS if size <= MAX_ELEMENT => {
                let mut data = vec![0u8; size as usize];
                r.read_exact(&mut data).ok()?;
                if id == SEEK_HEAD {
                    for (seek_id, seek_pos) in seek_entries(&data) {
                        if let Some(i) = slot(seek_id) {
                            at[i] = at[i].or(segment_start.checked_add(seek_pos));
                        }
                    }
                } else if let Some(i) = slot(id) {
                    seen[i] = true;
                    parse_element(id, &data, &mut tags, &mut stats);
                }
            }
            _ => {
                r.seek(SeekFrom::Current(i64::try_from(size).ok()?)).ok()?;
            }
        }
    }

    for (i, want) in WANTED.into_iter().enumerate() {
        if seen[i] {
            continue;
        }
        if let Some(at) = at[i] {
            let data = read_element_at(r, at, want)?;
            parse_element(want, &data, &mut tags, &mut stats);
        }
    }
    if let Some(uid) = stats.video_uid {
        tags.video_bitrate_kbps = stats
            .track_bitrates
            .iter()
            .find(|&&(u, _)| u == uid)
            .map(|&(_, kbps)| kbps);
    }
    if let Some(uid) = stats.audio_uid {
        tags.audio_bitrate_kbps = stats
            .track_bitrates
            .iter()
            .find(|&&(u, _)| u == uid)
            .map(|&(_, kbps)| kbps);
    }
    Some(tags)
}

fn parse_element(id: u32, data: &[u8], tags: &mut VideoTags, stats: &mut MkvTrackStats) {
    match id {
        INFO => parse_info(data, tags),
        TAGS => parse_tags(data, tags, stats),
        TRACKS => parse_tracks(data, tags, stats),
        CHAPTERS => parse_chapters(data, tags),
        _ => {}
    }
}

fn add_subtitle(tags: &mut VideoTags, language: impl FnOnce() -> Option<String>) {
    let count = tags.subtitle_streams.get_or_insert(0);
    *count += 1;
    if *count == 1 {
        tags.subtitle_lang = language();
    }
}

/// Transfer characteristics, and counts and first languages of audio and subtitle tracks.
fn parse_tracks(data: &[u8], tags: &mut VideoTags, stats: &mut MkvTrackStats) {
    let video = children(data)
        .filter(|(id, _)| *id == TRACK_ENTRY)
        .find(|(_, entry)| {
            children(entry).any(|(id, v)| id == TRACK_TYPE && uint(v) == VIDEO_TRACK)
        });
    tags.transfer = video
        .into_iter()
        .flat_map(|(_, entry)| children(entry))
        .filter(|(id, _)| *id == VIDEO)
        .flat_map(|(_, video)| children(video))
        .filter(|(id, _)| *id == COLOUR)
        .flat_map(|(_, colour)| children(colour))
        .find(|(id, _)| *id == TRANSFER_CHARACTERISTICS)
        .map(|(_, v)| uint(v));

    let mut video_seen = false;
    let mut saw_track = false;
    let mut audio_streams = 0u32;
    let mut audio_lang = None;
    tags.subtitle_streams = None;
    tags.subtitle_lang = None;
    for (_, entry) in children(data).filter(|(id, _)| *id == TRACK_ENTRY) {
        saw_track = true;
        let track_type = children(entry)
            .find(|(id, _)| *id == TRACK_TYPE)
            .map(|(_, v)| uint(v));
        let track_uid = || {
            children(entry)
                .find(|(id, _)| *id == TRACK_UID)
                .map(|(_, v)| uint(v))
                .filter(|&uid| uid != 0)
        };
        let language = || {
            let lang = children(entry)
                .find(|(id, _)| *id == MKV_LANGUAGE_IETF)
                .and_then(|(_, d)| utf8(d))
                .or_else(|| {
                    children(entry)
                        .find(|(id, _)| *id == MKV_LANGUAGE)
                        .and_then(|(_, d)| utf8(d))
                });
            lang.filter(|l| !l.eq_ignore_ascii_case("und"))
        };
        match track_type {
            Some(VIDEO_TRACK) => {
                if !video_seen {
                    video_seen = true;
                    stats.video_uid = track_uid();
                }
            }
            Some(AUDIO_TRACK) => {
                audio_streams += 1;
                if audio_streams == 1 {
                    audio_lang = language();
                    stats.audio_uid = track_uid();
                }
            }
            Some(SUBTITLE_TRACK) => add_subtitle(tags, language),
            _ => {}
        }
    }
    if saw_track {
        tags.audio_streams = Some(audio_streams);
        tags.subtitle_streams.get_or_insert(0);
    }
    tags.audio_lang = audio_lang;
}

/// The chapters of the first edition that isn't hidden (top-level atoms only).
fn parse_chapters(data: &[u8], tags: &mut VideoTags) {
    let hidden =
        |element: &[u8], flag: u32| children(element).any(|(id, v)| id == flag && uint(v) != 0);
    let Some((_, edition)) = children(data)
        .filter(|(id, _)| *id == EDITION_ENTRY)
        .find(|(_, e)| !hidden(e, EDITION_FLAG_HIDDEN))
    else {
        return;
    };
    let mut chapters: Vec<(f64, String)> = children(edition)
        .filter(|(id, atom)| *id == CHAPTER_ATOM && !hidden(atom, CHAPTER_FLAG_HIDDEN))
        .filter_map(|(_, atom)| {
            let start = children(atom).find(|(id, _)| *id == CHAPTER_TIME_START)?.1;
            let name = children(atom)
                .filter(|(id, _)| *id == CHAPTER_DISPLAY)
                .flat_map(|(_, display)| children(display))
                .find(|(id, _)| *id == CHAP_STRING)
                .and_then(|(_, s)| utf8(s))
                .unwrap_or_default();
            // Nanoseconds.
            Some((uint(start) as f64 / 1e9, name))
        })
        .collect();
    chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
    tags.chapters = chapters;
}

fn read_element_at<R: Read + Seek>(r: &mut R, at: u64, want: u32) -> Option<Vec<u8>> {
    r.seek(SeekFrom::Start(at)).ok()?;
    if read_id(r)? != want {
        return None;
    }
    let size = read_size(r)?;
    if size > MAX_ELEMENT {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    r.read_exact(&mut data).ok()?;
    Some(data)
}

fn seek_entries(seek_head: &[u8]) -> Vec<(u32, u64)> {
    children(seek_head)
        .filter(|(id, _)| *id == SEEK)
        .filter_map(|(_, seek)| {
            let mut id = None;
            let mut pos = None;
            for (child, data) in children(seek) {
                match child {
                    SEEK_ID => id = Some(uint(data) as u32),
                    SEEK_POSITION => pos = Some(uint(data)),
                    _ => {}
                }
            }
            id.zip(pos)
        })
        .collect()
}

fn parse_info(info: &[u8], tags: &mut VideoTags) {
    if let Some((_, title)) = children(info).find(|(id, _)| *id == TITLE) {
        tags.title = tags.title.take().or_else(|| utf8(title));
    }
}

fn parse_tags(data: &[u8], tags: &mut VideoTags, stats: &mut MkvTrackStats) {
    for (_, tag) in children(data).filter(|(id, _)| *id == TAG) {
        let mut track_uids = Vec::new();
        let mut other_target = false;
        for (_, targets) in children(tag).filter(|(id, _)| *id == TARGETS) {
            for (id, uid) in children(targets) {
                if id == TAG_TRACK_UID {
                    let uid = uint(uid);
                    if uid != 0 && !track_uids.contains(&uid) {
                        track_uids.push(uid);
                    }
                } else if OTHER_TARGET_UIDS.contains(&id) && uint(uid) != 0 {
                    other_target = true;
                }
            }
        }
        if other_target {
            continue;
        }
        if track_uids.is_empty() {
            for (_, simple) in children(tag).filter(|(id, _)| *id == SIMPLE_TAG) {
                let mut name = None;
                let mut value = None;
                for (id, data) in children(simple) {
                    match id {
                        TAG_NAME => name = utf8(data),
                        TAG_STRING => value = utf8(data),
                        _ => {}
                    }
                }
                let (Some(name), Some(value)) = (name, value) else {
                    continue;
                };
                let slot = match name.to_ascii_uppercase().as_str() {
                    "TITLE" => &mut tags.title,
                    "ARTIST" | "LEAD_PERFORMER" => &mut tags.artist,
                    "DIRECTOR" => &mut tags.director,
                    "DATE_RELEASED" | "DATE_RECORDED" | "DATE" => &mut tags.date,
                    "GENRE" => &mut tags.genre,
                    "COMMENT" | "DESCRIPTION" | "SUMMARY" | "SYNOPSIS" => &mut tags.comment,
                    _ => continue,
                };
                fill(slot, Some(value));
            }
            continue;
        }
        let mut exact_bps = None;
        let mut lang_bps = None;
        let mut exact_bytes = None;
        let mut lang_bytes = None;
        let mut exact_duration = None;
        let mut lang_duration = None;
        for (_, simple) in children(tag).filter(|(id, _)| *id == SIMPLE_TAG) {
            let mut name = None;
            let mut value = None;
            for (id, data) in children(simple) {
                match id {
                    TAG_NAME => name = utf8(data),
                    TAG_STRING => value = utf8(data),
                    _ => {}
                }
            }
            let (Some(name), Some(value)) = (name, value) else {
                continue;
            };
            let upper = name.to_ascii_uppercase();
            if upper == "BPS" {
                exact_bps = exact_bps.or_else(|| parse_bps_str(&value));
            } else if upper.starts_with("BPS-") {
                lang_bps = lang_bps.or_else(|| parse_bps_str(&value));
            } else if upper == "NUMBER_OF_BYTES" {
                exact_bytes =
                    exact_bytes.or_else(|| value.trim().parse::<u64>().ok().filter(|&b| b > 0));
            } else if upper.starts_with("NUMBER_OF_BYTES-") {
                lang_bytes =
                    lang_bytes.or_else(|| value.trim().parse::<u64>().ok().filter(|&b| b > 0));
            } else if upper == "DURATION" {
                exact_duration = exact_duration.or_else(|| parse_mkv_duration(&value));
            } else if upper.starts_with("DURATION-") {
                lang_duration = lang_duration.or_else(|| parse_mkv_duration(&value));
            }
        }
        let bytes = exact_bytes.or(lang_bytes);
        let duration = exact_duration.or(lang_duration);
        let kbps = exact_bps.or(lang_bps).or_else(|| {
            bytes
                .zip(duration)
                .and_then(|(b, d)| crate::video_frame::bytes_duration_to_kbps(b, d))
        });
        if let Some(kbps) = kbps {
            for uid in track_uids {
                if !stats.track_bitrates.iter().any(|&(u, _)| u == uid) {
                    stats.track_bitrates.push((uid, kbps));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// An element with an 8-byte size (as muxers write for patchable sizes).
    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = id
            .to_be_bytes()
            .iter()
            .copied()
            .skip_while(|&b| b == 0)
            .collect();
        out.push(0x01);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes()[1..]);
        out.extend_from_slice(payload);
        out
    }

    fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    fn simple(name: &str, value: &str) -> Vec<u8> {
        el(
            SIMPLE_TAG,
            &cat(&[
                el(TAG_NAME, name.as_bytes()),
                el(TAG_STRING, value.as_bytes()),
            ]),
        )
    }

    fn file(segment: &[u8]) -> Vec<u8> {
        cat(&[el(EBML, &el(0x4282, b"matroska")), el(SEGMENT, segment)])
    }

    #[test]
    fn sizes_and_ids() {
        assert_eq!(read_size(&mut &[0x81][..]), Some(1));
        assert_eq!(read_size(&mut &[0x40, 0x02][..]), Some(2));
        assert_eq!(
            read_size(&mut &[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF][..]),
            Some(UNKNOWN_SIZE)
        );
        assert_eq!(read_id(&mut &[0x1A, 0x45, 0xDF, 0xA3][..]), Some(EBML));
        assert_eq!(read_id(&mut &[0x00][..]), None);
    }

    #[test]
    fn title_and_global_tags() {
        let info = el(INFO, &el(TITLE, "Мой фильм".as_bytes()));
        let global = el(
            TAG,
            &cat(&[
                el(TARGETS, &el(0x68CA, &[50])),
                simple("ARTIST", "Кто-то"),
                simple("DATE_RELEASED", "2019"),
            ]),
        );
        let per_track = el(
            TAG,
            &cat(&[el(TARGETS, &el(0x63C5, &[7])), simple("GENRE", "не то")]),
        );
        let data = file(&cat(&[
            info,
            el(TAGS, &cat(&[global, per_track])),
            el(CLUSTER, &[0; 16]),
        ]));

        let tags = read_matroska(&mut Cursor::new(data)).unwrap();
        assert_eq!(tags.title.as_deref(), Some("Мой фильм"));
        assert_eq!(tags.artist.as_deref(), Some("Кто-то"));
        assert_eq!(tags.date.as_deref(), Some("2019"));
        assert_eq!(tags.genre, None);
    }

    #[test]
    fn nero_chapters_in_mp4() {
        let mut chpl = vec![1, 0, 0, 0, 0, 0, 0, 0, 2];
        for (start, title) in [(600_000_000u64, "Второй"), (0, "Intro")] {
            chpl.extend(start.to_be_bytes());
            chpl.push(title.len() as u8);
            chpl.extend(title.as_bytes());
        }
        assert_eq!(
            nero_chapters(&chpl),
            vec![(0.0, "Intro".to_string()), (60.0, "Второй".to_string())]
        );
        // Cut short: what is complete stays.
        assert_eq!(nero_chapters(&chpl[..chpl.len() - 3]).len(), 1);
        assert!(nero_chapters(&[1, 0, 0]).is_empty());
    }

    #[test]
    fn video_colour_and_chapters() {
        let track = |kind: u8, transfer: u8| {
            el(
                TRACK_ENTRY,
                &cat(&[
                    el(TRACK_TYPE, &[kind]),
                    el(
                        VIDEO,
                        &el(COLOUR, &el(TRANSFER_CHARACTERISTICS, &[transfer])),
                    ),
                ]),
            )
        };
        // An audio track listed first must not count.
        let tracks = el(TRACKS, &cat(&[track(2, 1), track(1, 16)]));
        let atom = |start_ns: u64, name: &str, hidden: bool| {
            el(
                CHAPTER_ATOM,
                &cat(&[
                    el(CHAPTER_TIME_START, &start_ns.to_be_bytes()),
                    el(CHAPTER_FLAG_HIDDEN, &[hidden as u8]),
                    el(CHAPTER_DISPLAY, &el(CHAP_STRING, name.as_bytes())),
                ]),
            )
        };
        let edition = el(
            EDITION_ENTRY,
            &cat(&[
                atom(90_000_000_000, "Вторая", false),
                atom(0, "Первая", false),
                atom(5_000_000_000, "Скрытая", true),
            ]),
        );
        let data = file(&cat(&[
            tracks,
            el(CHAPTERS, &edition),
            el(CLUSTER, &[0; 8]),
        ]));

        let tags = read_matroska(&mut Cursor::new(data)).unwrap();
        assert_eq!(tags.transfer, Some(16));
        assert_eq!(tags.dynamic_range(), Some("HDR10"));
        assert_eq!(
            tags.chapters,
            vec![(0.0, "Первая".to_string()), (90.0, "Вторая".to_string())]
        );
    }

    #[test]
    fn tags_after_clusters_found_via_seek_head() {
        let tags_el = el(TAGS, &el(TAG, &simple("TITLE", "В конце")));
        // SeekHead with a fixed-width position, filled in once the offset is known.
        let seek_head = |pos: u64| {
            el(
                SEEK_HEAD,
                &el(
                    SEEK,
                    &cat(&[
                        el(SEEK_ID, &TAGS.to_be_bytes()),
                        el(SEEK_POSITION, &pos.to_be_bytes()),
                    ]),
                ),
            )
        };
        let cluster = el(CLUSTER, &[0; 64]);
        let pos = (seek_head(0).len() + cluster.len()) as u64;
        let data = file(&cat(&[seek_head(pos), cluster, tags_el]));

        let tags = read_matroska(&mut Cursor::new(data)).unwrap();
        assert_eq!(tags.title.as_deref(), Some("В конце"));
    }

    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        cat(&[
            ((payload.len() + 8) as u32).to_be_bytes().to_vec(),
            kind.to_vec(),
            payload.to_vec(),
        ])
    }

    #[test]
    fn mp4_ilst_and_quicktime_atoms() {
        let data = |text: &str| {
            mp4_box(
                b"data",
                &cat(&[
                    1u32.to_be_bytes().to_vec(),
                    vec![0; 4],
                    text.as_bytes().to_vec(),
                ]),
            )
        };
        let ilst = mp4_box(
            b"ilst",
            &cat(&[
                mp4_box(b"\xA9nam", &data("Фильм")),
                mp4_box(b"\xA9day", &data("2015-04-16")),
            ]),
        );
        let meta = mp4_box(
            b"meta",
            &cat(&[vec![0; 4], mp4_box(b"hdlr", &[0; 25]), ilst]),
        );
        let qt = |text: &str| {
            cat(&[
                (text.len() as u16).to_be_bytes().to_vec(),
                vec![0x15, 0xC7],
                text.as_bytes().to_vec(),
            ])
        };
        let udta = mp4_box(
            b"udta",
            &cat(&[
                meta,
                mp4_box(b"\xA9ART", &qt("NIP")),
                mp4_box(b"\xA9des", &qt("Описание")),
            ]),
        );
        let trak = mp4_box(
            b"trak",
            &mp4_box(b"udta", &mp4_box(b"\xA9gen", &qt("не то"))),
        );
        let file = cat(&[
            mp4_box(b"ftyp", b"mp42"),
            mp4_box(b"mdat", &[0; 32]),
            mp4_box(b"moov", &cat(&[trak, udta])),
        ]);

        let tags = read_mp4(&mut Cursor::new(file)).unwrap();
        assert_eq!(tags.title.as_deref(), Some("Фильм"));
        assert_eq!(tags.date.as_deref(), Some("2015-04-16"));
        assert_eq!(tags.artist.as_deref(), Some("NIP"));
        assert_eq!(tags.comment.as_deref(), Some("Описание"));
        assert_eq!(tags.genre, None);

        // QuickTime ©xxx atom inside udta carrying an ilst-style `data` child box.
        let qt_ilst_udta = mp4_box(b"udta", &mp4_box(b"\xA9nam", &data("QT-ilst")));
        let qt_ilst_file = cat(&[
            mp4_box(b"ftyp", b"qt  "),
            mp4_box(b"moov", &qt_ilst_udta),
        ]);
        let qt_tags = read_mp4(&mut Cursor::new(qt_ilst_file)).unwrap();
        assert_eq!(qt_tags.title.as_deref(), Some("QT-ilst"));
    }

    #[test]
    fn extensionless_mp4_and_mkv_read_tags_and_report_zero_tracks() {
        let dir = std::env::temp_dir().join(format!("mediares_vtags_extless_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut hdlr = vec![0u8; 12];
        hdlr[8..12].copy_from_slice(b"vide");
        let vide_trak = mp4_box(b"trak", &mp4_box(b"mdia", &mp4_box(b"hdlr", &hdlr)));
        let data = mp4_box(
            b"data",
            &cat(&[1u32.to_be_bytes().to_vec(), vec![0; 4], b"Clip".to_vec()]),
        );
        let ilst = mp4_box(b"ilst", &mp4_box(b"\xA9nam", &data));
        let meta = mp4_box(b"meta", &cat(&[vec![0; 4], mp4_box(b"hdlr", &[0; 25]), ilst]));
        let mp4 = cat(&[
            mp4_box(b"ftyp", b"isom\0\0\0\0isomavc1"),
            mp4_box(b"moov", &cat(&[vide_trak, mp4_box(b"udta", &meta)])),
        ]);
        let mp4_path = dir.join("video_blob");
        std::fs::write(&mp4_path, mp4).unwrap();
        assert!(has_tag_reader(&mp4_path));
        assert!(is_mp4_container(&mp4_path));
        let mp4_tags = try_read_video_tags(&mp4_path).unwrap();
        assert_eq!(mp4_tags.title.as_deref(), Some("Clip"));
        assert_eq!(mp4_tags.audio_streams, Some(0));
        assert_eq!(mp4_tags.subtitle_streams, Some(0));

        let mkv = file(&cat(&[
            el(INFO, &el(TITLE, b"MkvTitle")),
            el(TRACKS, &el(TRACK_ENTRY, &el(TRACK_TYPE, &[1]))),
            el(CLUSTER, &[0; 8]),
        ]));
        let mkv_path = dir.join("mkv_blob");
        std::fs::write(&mkv_path, mkv).unwrap();
        assert!(has_tag_reader(&mkv_path));
        assert!(!is_mp4_container(&mkv_path));
        let mkv_tags = try_read_video_tags(&mkv_path).unwrap();
        assert_eq!(mkv_tags.title.as_deref(), Some("MkvTitle"));
        assert_eq!(mkv_tags.audio_streams, Some(0));
        assert_eq!(mkv_tags.subtitle_streams, Some(0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn year_from_date() {
        let year = |d: &str| {
            VideoTags {
                date: Some(d.into()),
                ..Default::default()
            }
            .year()
        };
        assert_eq!(year("2019"), Some(2019));
        assert_eq!(year("2023-02-17T02:42:42+10:00"), Some(2023));
        assert_eq!(year("2022:12:31 03:00:00"), Some(2022));
        assert_eq!(year("20190710"), None);
        assert_eq!(year("весна"), None);
    }

    #[test]
    fn empty_containers_are_distinct_from_truncated_metadata() {
        let plain = cat(&[mp4_box(b"ftyp", b"isom"), mp4_box(b"moov", &[])]);
        assert_eq!(
            read_mp4(&mut Cursor::new(&plain)),
            Some(VideoTags::default())
        );
        let mut broken = cat(&[
            mp4_box(b"ftyp", b"isom"),
            mp4_box(b"moov", &mp4_box(b"udta", &[1, 2, 3, 4])),
        ]);
        broken.pop();
        assert_eq!(read_mp4(&mut Cursor::new(broken)), None);
        assert_eq!(
            read_matroska(&mut Cursor::new(file(&[]))),
            Some(VideoTags::default())
        );
        let mut broken = file(&el(INFO, &el(TITLE, b"title")));
        broken.pop();
        assert_eq!(read_matroska(&mut Cursor::new(broken)), None);
    }

    #[test]
    fn not_matroska() {
        assert_eq!(
            read_matroska(&mut Cursor::new(b"RIFF....AVI ".to_vec())),
            None
        );
        assert_eq!(read_matroska(&mut Cursor::new(Vec::new())), None);
        assert_eq!(read_mp4(&mut Cursor::new(b"RIFF....AVI ".to_vec())), None);
    }

    #[test]
    fn matroska_and_mp4_track_counts_and_languages() {
        let mkv = |first_lang: &[u8]| {
            file(&cat(&[
                el(
                    TRACKS,
                    &cat(&[
                        el(TRACK_ENTRY, &el(TRACK_TYPE, &[1])),
                        el(
                            TRACK_ENTRY,
                            &cat(&[el(TRACK_TYPE, &[2]), el(MKV_LANGUAGE, first_lang)]),
                        ),
                        el(
                            TRACK_ENTRY,
                            &cat(&[el(TRACK_TYPE, &[2]), el(MKV_LANGUAGE, b"eng")]),
                        ),
                        el(
                            TRACK_ENTRY,
                            &cat(&[
                                el(TRACK_TYPE, &[0x11]),
                                el(MKV_LANGUAGE, b"eng"),
                                el(MKV_LANGUAGE_IETF, b"pt-BR"),
                            ]),
                        ),
                        el(TRACK_ENTRY, &el(TRACK_TYPE, &[0x11])),
                    ]),
                ),
                el(CLUSTER, &[0; 8]),
            ]))
        };
        let mkv_tags = read_matroska(&mut Cursor::new(mkv(b"rus"))).unwrap();
        assert_eq!(mkv_tags.audio_streams, Some(2));
        assert_eq!(mkv_tags.audio_lang.as_deref(), Some("rus"));
        assert_eq!(mkv_tags.subtitle_streams, Some(2));
        assert_eq!(mkv_tags.subtitle_lang.as_deref(), Some("pt-BR"));
        let mkv_tags = read_matroska(&mut Cursor::new(mkv(b"und"))).unwrap();
        assert_eq!(mkv_tags.audio_streams, Some(2));
        assert_eq!(mkv_tags.audio_lang, None);

        // MP4 with two audio tracks: first "eng" (0x15c7), second "jpn"
        let track = |handler: &[u8; 4], lang_bits: u16| {
            let mut mdhd = vec![0u8; 24];
            mdhd[20..22].copy_from_slice(&lang_bits.to_be_bytes());
            let mut hdlr = vec![0u8; 12];
            hdlr[8..12].copy_from_slice(handler);
            mp4_box(
                b"trak",
                &mp4_box(
                    b"mdia",
                    &cat(&[mp4_box(b"mdhd", &mdhd), mp4_box(b"hdlr", &hdlr)]),
                ),
            )
        };
        let eng_bits: u16 =
            ((b'e' - 0x60) as u16) << 10 | ((b'n' - 0x60) as u16) << 5 | ((b'g' - 0x60) as u16);
        let jpn_bits: u16 =
            ((b'j' - 0x60) as u16) << 10 | ((b'p' - 0x60) as u16) << 5 | ((b'n' - 0x60) as u16);
        let mp4 = |first_lang| {
            cat(&[
                mp4_box(b"ftyp", b"isom"),
                mp4_box(
                    b"moov",
                    &cat(&[
                        track(b"soun", first_lang),
                        track(b"soun", jpn_bits),
                        track(b"text", eng_bits),
                        track(b"sbtl", jpn_bits),
                        track(b"subt", eng_bits),
                    ]),
                ),
            ])
        };
        let mp4_tags = read_mp4(&mut Cursor::new(mp4(eng_bits))).unwrap();
        assert_eq!(mp4_tags.audio_streams, Some(2));
        assert_eq!(mp4_tags.audio_lang.as_deref(), Some("eng"));
        assert_eq!(mp4_tags.subtitle_streams, Some(2));
        assert_eq!(mp4_tags.subtitle_lang.as_deref(), Some("jpn"));
        let mp4_tags = read_mp4(&mut Cursor::new(mp4(0))).unwrap();
        assert_eq!(mp4_tags.audio_streams, Some(2));
        assert_eq!(mp4_tags.audio_lang, None);
    }

    #[test]
    fn matroska_track_bitrates_and_duration_parsing() {
        assert_eq!(parse_mkv_duration("00:00:10"), Some(10.0));
        assert_eq!(parse_mkv_duration("01:02:03.500000000"), Some(3723.5));
        assert_eq!(parse_mkv_duration("00:00:00.000000000"), None);
        assert_eq!(parse_mkv_duration("00:60:00"), None);
        assert_eq!(parse_mkv_duration("00:01:60"), None);
        assert_eq!(parse_mkv_duration("01:02"), None);
        assert_eq!(parse_mkv_duration("+00:00:10"), None);

        let seek_head = |id: u32, pos: u64| {
            el(
                SEEK_HEAD,
                &el(
                    SEEK,
                    &cat(&[
                        el(SEEK_ID, &id.to_be_bytes()),
                        el(SEEK_POSITION, &pos.to_be_bytes()),
                    ]),
                ),
            )
        };
        let tracks = el(
            TRACKS,
            &cat(&[
                el(
                    TRACK_ENTRY,
                    &cat(&[el(TRACK_TYPE, &[1]), el(TRACK_UID, &101u64.to_be_bytes())]),
                ),
                el(
                    TRACK_ENTRY,
                    &cat(&[el(TRACK_TYPE, &[2]), el(TRACK_UID, &202u64.to_be_bytes())]),
                ),
                el(
                    TRACK_ENTRY,
                    &cat(&[el(TRACK_TYPE, &[2]), el(TRACK_UID, &203u64.to_be_bytes())]),
                ),
            ]),
        );
        // Tags before Tracks: video uses BPS-eng + BPS (BPS wins), first audio uses
        // NUMBER_OF_BYTES + DURATION fallback; track GENRE must not leak to global tags.
        let tags_before = el(
            TAGS,
            &cat(&[
                el(
                    TAG,
                    &cat(&[
                        el(TARGETS, &el(TAG_TRACK_UID, &101u64.to_be_bytes())),
                        simple("BPS-eng", "999000"),
                        simple("BPS", "4500000"),
                        simple("GENRE", "не то"),
                    ]),
                ),
                el(
                    TAG,
                    &cat(&[
                        el(TARGETS, &el(TAG_TRACK_UID, &202u64.to_be_bytes())),
                        simple("NUMBER_OF_BYTES", "250000"),
                        simple("DURATION", "00:00:10.000000000"),
                    ]),
                ),
                el(
                    TAG,
                    &cat(&[
                        el(TARGETS, &el(TAG_TRACK_UID, &203u64.to_be_bytes())),
                        simple("BPS-rus", "384000"),
                    ]),
                ),
            ]),
        );
        let mkv = file(&cat(&[tags_before, tracks, el(CLUSTER, &[0; 8])]));
        let parsed = read_matroska(&mut Cursor::new(mkv)).unwrap();
        assert_eq!(parsed.video_bitrate_kbps, Some(4500));
        assert_eq!(parsed.audio_bitrate_kbps, Some(200));
        assert_eq!(parsed.genre, None);

        // Tags located after Clusters via SeekHead.
        let tracks_only = el(
            TRACKS,
            &cat(&[
                el(
                    TRACK_ENTRY,
                    &cat(&[el(TRACK_TYPE, &[1]), el(TRACK_UID, &11u64.to_be_bytes())]),
                ),
                el(
                    TRACK_ENTRY,
                    &cat(&[el(TRACK_TYPE, &[2]), el(TRACK_UID, &22u64.to_be_bytes())]),
                ),
            ]),
        );
        let tags_after = el(
            TAGS,
            &cat(&[
                el(
                    TAG,
                    &cat(&[
                        el(TARGETS, &el(TAG_TRACK_UID, &11u64.to_be_bytes())),
                        simple("BPS-eng", "8200000"),
                    ]),
                ),
                el(
                    TAG,
                    &cat(&[
                        el(TARGETS, &el(TAG_TRACK_UID, &22u64.to_be_bytes())),
                        simple("BPS", "192000"),
                    ]),
                ),
            ]),
        );
        let cluster = el(CLUSTER, &[0; 32]);
        let pos = (seek_head(TAGS, 0).len() + tracks_only.len() + cluster.len()) as u64;
        let mkv_seek = file(&cat(&[
            seek_head(TAGS, pos),
            tracks_only,
            cluster,
            tags_after,
        ]));
        let parsed_seek = read_matroska(&mut Cursor::new(mkv_seek)).unwrap();
        assert_eq!(parsed_seek.video_bitrate_kbps, Some(8200));
        assert_eq!(parsed_seek.audio_bitrate_kbps, Some(192));
    }

    #[test]
    fn mp4_stsz_track_bitrates() {
        let mdhd_v0 = |ts: u32, dur: u32| {
            let mut buf = vec![0u8; 24];
            buf[12..16].copy_from_slice(&ts.to_be_bytes());
            buf[16..20].copy_from_slice(&dur.to_be_bytes());
            mp4_box(b"mdhd", &buf)
        };
        let mdhd_v1 = |ts: u32, dur: u64| {
            let mut buf = vec![0u8; 32];
            buf[0] = 1;
            buf[20..24].copy_from_slice(&ts.to_be_bytes());
            buf[24..32].copy_from_slice(&dur.to_be_bytes());
            mp4_box(b"mdhd", &buf)
        };
        let hdlr = |kind: &[u8; 4]| {
            let mut buf = vec![0u8; 12];
            buf[8..12].copy_from_slice(kind);
            mp4_box(b"hdlr", &buf)
        };
        let stsz_var = |sizes: &[u32]| {
            let mut buf = vec![0u8; 12 + sizes.len() * 4];
            buf[8..12].copy_from_slice(&(sizes.len() as u32).to_be_bytes());
            for (i, s) in sizes.iter().enumerate() {
                buf[12 + i * 4..16 + i * 4].copy_from_slice(&s.to_be_bytes());
            }
            mp4_box(b"stsz", &buf)
        };
        let stsz_fixed = |size: u32, count: u32| {
            let mut buf = vec![0u8; 12];
            buf[4..8].copy_from_slice(&size.to_be_bytes());
            buf[8..12].copy_from_slice(&count.to_be_bytes());
            mp4_box(b"stsz", &buf)
        };
        let trak = |mdhd: Vec<u8>, kind: &[u8; 4], stsz: Vec<u8>| {
            mp4_box(
                b"trak",
                &mp4_box(
                    b"mdia",
                    &cat(&[mdhd, hdlr(kind), mp4_box(b"minf", &mp4_box(b"stbl", &stsz))]),
                ),
            )
        };

        // Video: v1 mdhd (10s), 2_500_000 bytes -> 2000 kbps.
        // Audio: v0 mdhd (10s), fixed sample_size=512 * 312 = 159_744 bytes -> 128 kbps.
        let mp4 = cat(&[
            mp4_box(b"ftyp", b"isom"),
            mp4_box(
                b"moov",
                &cat(&[
                    trak(
                        mdhd_v1(1000, 10_000),
                        b"vide",
                        stsz_var(&[1_000_000, 1_500_000]),
                    ),
                    trak(mdhd_v0(48_000, 480_000), b"soun", stsz_fixed(512, 312)),
                ]),
            ),
        ]);
        assert_eq!(
            read_mp4_track_bitrates(&mut Cursor::new(mp4)),
            Some((Some(2000), Some(128)))
        );

        // QuickTime PCM audio with sample_size == 1 is skipped.
        let qt_pcm = cat(&[
            mp4_box(b"ftyp", b"qt  "),
            mp4_box(
                b"moov",
                &cat(&[
                    trak(mdhd_v0(1000, 10_000), b"vide", stsz_fixed(100_000, 10)),
                    trak(mdhd_v0(48_000, 480_000), b"soun", stsz_fixed(1, 480_000)),
                ]),
            ),
        ]);
        assert_eq!(
            read_mp4_track_bitrates(&mut Cursor::new(qt_pcm)),
            Some((Some(800), None))
        );
    }
}
