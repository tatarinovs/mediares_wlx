//! Video metadata and keyframe hashing via Windows Media Foundation (IMFSourceReader); also the
//! playability check for audio that only Media Foundation can decode.

use crate::mf_api;
use std::cell::Cell;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_SHARING_VIOLATION, E_FAIL};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFAttributes, IMFMediaBuffer, IMFMediaSource, IMFMediaType, IMFSample,
    IMFSourceReader, MF2DBuffer_LockFlags_Read, MFMediaType_Audio, MFMediaType_Subtitle,
    MFMediaType_Video, MFVideoFormat_NV12, MFVideoFormat_RGB32,
    MF_E_UNSUPPORTED_BYTESTREAM_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_ROTATION, MF_OBJECT_INVALID,
    MF_PD_AUDIO_ENCODING_BITRATE, MF_PD_DURATION, MF_PD_VIDEO_ENCODING_BITRATE,
    MF_RESOLUTION_MEDIASOURCE, MF_RESOLUTION_READ, MF_SD_LANGUAGE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::VT_I8;

use crate::mf_init::{mf_scope, open_shared_stream, PropVariant};

#[derive(Debug, Clone)]
pub struct VideoAnalysis {
    pub duration_sec: u32,
    pub width: u32,
    pub height: u32,
    /// `None` if the middle frame could not be decoded.
    pub dhash_mid: Option<u64>,
    /// `None` unless all three frames were decoded: a missing hash must not match other files.
    pub fingerprint: Option<String>,
}

impl VideoAnalysis {
    pub fn dhash_mid_hex(&self) -> Option<String> {
        self.dhash_mid.map(|h| format!("{:016x}", h))
    }

    pub fn dimensions_str(&self) -> String {
        format!("{}x{}", self.width, self.height)
    }
}

/// Stream properties for WDX columns: codecs, frame rate, bitrate, the audio track. No decoding.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoMeta {
    pub width: u32,
    pub height: u32,
    pub duration_sec: f64,
    /// Frames per second (0 if the stream doesn't say).
    pub frame_rate: f64,
    /// Short codec name ("H.264", "HEVC", ...) or the FOURCC.
    pub codec: Option<String>,
    /// Whole file (size / duration), kbit/s.
    pub bitrate_kbps: Option<u32>,
    /// First video stream, kbit/s.
    pub video_bitrate_kbps: Option<u32>,
    /// First audio stream, kbit/s (`None` when there is no audio track or it is unknown).
    pub audio_bitrate_kbps: Option<u32>,
    /// `None` when there is no audio track.
    pub audio_codec: Option<String>,
    pub audio_channels: Option<u32>,
    pub audio_sample_rate: Option<u32>,
    /// Clockwise turn the player applies (phone videos are often stored sideways): 90, 180, 270.
    pub rotation: Option<u32>,
    /// "HDR10" (PQ) or "HLG" for high dynamic range video, "SDR" otherwise; `None` if the stream
    /// doesn't say.
    pub dynamic_range: Option<crate::disk_cache::StaticName>,
    pub audio_streams: Option<u32>,
    pub audio_lang: Option<String>,
    pub subtitle_streams: Option<u32>,
    pub subtitle_lang: Option<String>,
}

/// Detects container format from header magic bytes, falling back to uppercase extension.
pub fn detect_video_container(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase());
    let mut buf = [0u8; 256];
    let n = crate::probe::read_head(path, &mut buf);
    if n == 0 {
        return None;
    }
    let head = &buf[..n];

    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        let brand = &head[8..12];
        if brand == b"qt  " {
            return Some("QuickTime".into());
        } else if brand.starts_with(b"3gp") || brand.starts_with(b"3g2") {
            return Some("3GP".into());
        } else if brand == b"M4V " {
            return Some("M4V".into());
        }
        return Some("MP4".into());
    }
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(if ext.as_deref() == Some("WEBM") || head.windows(4).any(|w| w == b"webm") {
            "WebM".into()
        } else {
            "Matroska".into()
        });
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        return Some("AVI".into());
    }
    if head.starts_with(&[0x30, 0x26, 0xB2, 0x75]) {
        return Some(if ext.as_deref() == Some("WMV") {
            "WMV".into()
        } else {
            "ASF".into()
        });
    }
    if head.starts_with(b"FLV") {
        return Some("FLV".into());
    }
    if (head.len() >= 189 && head[0] == 0x47 && head[188] == 0x47)
        || (head.len() >= 197 && head[4] == 0x47 && head[196] == 0x47)
    {
        return Some("MPEG-TS".into());
    }
    if head.starts_with(&[0x00, 0x00, 0x01, 0xBA]) {
        return Some("MPEG-PS".into());
    }
    ext
}

/// The dynamic range named by a stream's transfer function (`MFVideoTransferFunction`).
pub fn dynamic_range_name(transfer: u32) -> Option<&'static str> {
    // MFVideoTransFunc_2084 (SMPTE ST 2084, PQ) and MFVideoTransFunc_HLG.
    match transfer {
        0 => None,
        15 => Some("HDR10"),
        16 => Some("HLG"),
        _ => Some("SDR"),
    }
}

#[derive(Debug)]
pub enum VideoError {
    /// The host asked to stop (`ContentStopGetValue`); the result must not be cached.
    Cancelled,
    Failed(String),
}

impl From<windows::core::Error> for VideoError {
    fn from(e: windows::core::Error) -> Self {
        VideoError::Failed(e.to_string())
    }
}

pub(crate) const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Opens a source reader restricted to the first video stream.
pub(crate) unsafe fn open_reader(
    path: &Path,
    video_processing: bool,
) -> windows::core::Result<IMFSourceReader> {
    open_reader_for(path, STREAM, video_processing)
}

pub(crate) unsafe fn open_reader_for(
    path: &Path,
    stream: u32,
    video_processing: bool,
) -> windows::core::Result<IMFSourceReader> {
    open_reader_with_sharing(path, stream, video_processing).map(|(reader, _)| reader)
}

unsafe fn open_reader_with_sharing(
    path: &Path,
    stream: u32,
    video_processing: bool,
) -> windows::core::Result<(IMFSourceReader, bool)> {
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let attributes = mf_api::attributes(1)?;
    if video_processing {
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
    }
    let (reader, write_sharing) =
        match mf_api::reader_from_url(PCWSTR(path_wide.as_ptr()), &attributes) {
            Ok(reader) => (reader, false),
            // The URL resolver can report an unsupported stream when the default file open
            // conflicts with a writer. Retry through a stream we opened with write sharing.
            Err(err)
                if stream == STREAM
                    && (err.code() == ERROR_SHARING_VIOLATION.to_hresult()
                        || err.code() == MF_E_UNSUPPORTED_BYTESTREAM_TYPE) =>
            {
                (open_shared_reader(path, &attributes)?, true)
            }
            Err(err) => return Err(err),
        };
    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader.SetStreamSelection(stream, true)?;
    Ok((reader, write_sharing))
}

unsafe fn open_shared_reader(
    path: &Path,
    attributes: &IMFAttributes,
) -> windows::core::Result<IMFSourceReader> {
    let stream = open_shared_stream(path)?;
    let name = HSTRING::from(path.file_name().unwrap_or(path.as_os_str()));
    let resolver = mf_api::source_resolver()?;
    let mut kind = MF_OBJECT_INVALID;
    let mut object = None;
    resolver.CreateObjectFromByteStream(
        &stream,
        &name,
        (MF_RESOLUTION_MEDIASOURCE | MF_RESOLUTION_READ).0 as u32,
        None,
        &mut kind,
        &mut object,
    )?;
    let source: IMFMediaSource = object
        .ok_or_else(|| windows::core::Error::from(E_FAIL))?
        .cast()?;
    mf_api::reader_from_source(&source, attributes)
}

pub(crate) unsafe fn duration_hns(reader: &IMFSourceReader) -> u64 {
    reader
        .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        .ok()
        .and_then(|v| PropVariant(v).u64())
        .unwrap_or(0)
}

pub(crate) unsafe fn duration_sec(reader: &IMFSourceReader) -> f64 {
    duration_hns(reader) as f64 / HNS_PER_SEC
}

/// Converts bits per second to rounded kbit/s (`None` if zero).
pub fn bps_to_kbps(bps: u64) -> Option<u32> {
    (bps > 0)
        .then(|| ((bps as f64 / 1000.0).round().min(u32::MAX as f64)) as u32)
        .filter(|&k| k > 0)
}

/// Average bitrate from a byte count and duration in seconds, kbit/s.
pub fn bytes_duration_to_kbps(bytes: u64, duration_sec: f64) -> Option<u32> {
    (bytes > 0 && duration_sec.is_finite() && duration_sec >= 0.1)
        .then(|| {
            ((bytes as f64 * 8.0 / 1000.0 / duration_sec)
                .round()
                .min(u32::MAX as f64)) as u32
        })
        .filter(|&k| k > 0)
}

/// Average bitrate of the whole file (size / duration), kbit/s.
pub(crate) fn file_bitrate_kbps(path: &Path, duration_sec: f64) -> Option<u32> {
    let size = crate::cache::scoped_file_size(path).unwrap_or(0);
    (duration_sec >= 1.0 && size > 0)
        .then(|| (size as f64 * 8.0 / 1000.0 / duration_sec).round() as u32)
}

unsafe fn audio_type_bitrate_kbps(mt: &IMFMediaType) -> Option<u32> {
    mt.GetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND)
        .ok()
        .and_then(|b| bps_to_kbps(u64::from(b) * 8))
        .or_else(|| {
            mt.GetUINT32(&MF_MT_AVG_BITRATE)
                .ok()
                .and_then(|b| bps_to_kbps(u64::from(b)))
        })
}

/// Reads [`VideoMeta`] from the native media types of the first video and audio streams.
pub fn probe_video_meta(path: &Path) -> Option<VideoMeta> {
    probe_video_source(path).map(|(meta, _)| meta)
}

/// Checks that Media Foundation can open the video and reports whether it needed write sharing.
pub fn probe_video_source(path: &Path) -> Option<(VideoMeta, bool)> {
    let _com = mf_scope()?;
    let (
        mut meta,
        write_sharing,
        has_audio,
        video_streams,
        audio_streams,
        mut all_audio_bitrates_known,
        mut audio_bitrates_sum_kbps,
    ) = unsafe {
        let (reader, write_sharing) = open_reader_with_sharing(path, STREAM, false).ok()?;
        let video = reader.GetNativeMediaType(STREAM, 0).ok()?;
        let frame_size = video.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        // Packed as numerator << 32 | denominator.
        let rate = video.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
        let (num, den) = ((rate >> 32) as u32, rate as u32);
        let duration_sec = duration_sec(&reader);
        let audio = reader
            .GetNativeMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, 0)
            .ok();
        let mut video_streams = 0u32;
        let mut audio_streams = 0u32;
        let mut first_audio_idx = None;
        let mut audio_bitrates_sum_kbps = 0u64;
        let mut all_audio_bitrates_known = true;
        let mut subtitle_streams = 0u32;
        let mut first_sub_idx = None;
        for idx in 0u32..64 {
            let Ok(mt) = reader.GetNativeMediaType(idx, 0) else {
                break;
            };
            match mt.GetGUID(&MF_MT_MAJOR_TYPE).ok() {
                Some(g) if g == MFMediaType_Video => {
                    video_streams += 1;
                }
                Some(g) if g == MFMediaType_Audio => {
                    if first_audio_idx.is_none() {
                        first_audio_idx = Some(idx);
                    }
                    audio_streams += 1;
                    match audio_type_bitrate_kbps(&mt) {
                        Some(kbps) => audio_bitrates_sum_kbps += u64::from(kbps),
                        None => all_audio_bitrates_known = false,
                    }
                }
                Some(g) if g == MFMediaType_Subtitle => {
                    if first_sub_idx.is_none() {
                        first_sub_idx = Some(idx);
                    }
                    subtitle_streams += 1;
                }
                _ => {}
            }
        }
        let stream_lang = |idx: Option<u32>| {
            idx.and_then(|idx| {
                let pv = reader
                    .GetPresentationAttribute(idx, &MF_SD_LANGUAGE)
                    .ok()
                    .map(PropVariant)?;
                let s = pv.string()?;
                let trimmed = s.trim();
                (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("und"))
                    .then(|| trimmed.to_string())
            })
        };
        let audio_lang = stream_lang(first_audio_idx);
        let subtitle_lang = stream_lang(first_sub_idx);
        let positive = |v: windows::core::Result<u32>| v.ok().filter(|&v| v > 0);
        let pd_u32 = |key: &GUID| {
            reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, key)
                .ok()
                .and_then(|v| PropVariant(v).u32())
        };
        let video_bitrate_kbps = video
            .GetUINT32(&MF_MT_AVG_BITRATE)
            .ok()
            .and_then(|b| bps_to_kbps(u64::from(b)))
            .or_else(|| {
                (video_streams <= 1)
                    .then(|| {
                        pd_u32(&MF_PD_VIDEO_ENCODING_BITRATE)
                            .and_then(|b| bps_to_kbps(u64::from(b)))
                    })
                    .flatten()
            });
        let has_audio = audio.is_some();
        let audio_bitrate_kbps = audio.as_ref().and_then(|a| {
            audio_type_bitrate_kbps(a).or_else(|| {
                (audio_streams <= 1)
                    .then(|| {
                        pd_u32(&MF_PD_AUDIO_ENCODING_BITRATE)
                            .and_then(|b| bps_to_kbps(u64::from(b)))
                    })
                    .flatten()
            })
        });
        if audio_streams == 1 && !all_audio_bitrates_known {
            if let Some(kbps) = audio_bitrate_kbps {
                all_audio_bitrates_known = true;
                audio_bitrates_sum_kbps = u64::from(kbps);
            }
        }
        let meta = VideoMeta {
            width: (frame_size >> 32) as u32,
            height: frame_size as u32,
            duration_sec,
            frame_rate: if den > 0 {
                num as f64 / den as f64
            } else {
                0.0
            },
            codec: video
                .GetGUID(&MF_MT_SUBTYPE)
                .ok()
                .and_then(|g| video_codec_name(&g)),
            bitrate_kbps: file_bitrate_kbps(path, duration_sec),
            video_bitrate_kbps,
            audio_bitrate_kbps,
            audio_codec: audio
                .as_ref()
                .and_then(|a| a.GetGUID(&MF_MT_SUBTYPE).ok())
                .and_then(|g| audio_codec_name(&g)),
            audio_channels: audio
                .as_ref()
                .and_then(|a| positive(a.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS))),
            audio_sample_rate: audio
                .as_ref()
                .and_then(|a| positive(a.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND))),
            rotation: video.GetUINT32(&MF_MT_VIDEO_ROTATION).ok(),
            dynamic_range: video
                .GetUINT32(&MF_MT_TRANSFER_FUNCTION)
                .ok()
                .and_then(dynamic_range_name),
            audio_streams: Some(audio_streams),
            audio_lang,
            subtitle_streams: Some(subtitle_streams),
            subtitle_lang,
        };
        (
            meta,
            write_sharing,
            has_audio,
            video_streams,
            audio_streams,
            all_audio_bitrates_known,
            audio_bitrates_sum_kbps,
        )
    };

    let mut tags_audio_streams = None;
    if (meta.video_bitrate_kbps.is_none() || (has_audio && meta.audio_bitrate_kbps.is_none()))
        && crate::video_tags::has_tag_reader(path)
    {
        if let Some(tags) = crate::cache::get_video_tags(path) {
            tags_audio_streams = tags.audio_streams;
            meta.video_bitrate_kbps = meta.video_bitrate_kbps.or(tags.video_bitrate_kbps);
            if has_audio {
                meta.audio_bitrate_kbps = meta.audio_bitrate_kbps.or(tags.audio_bitrate_kbps);
            }
        }
        if (meta.video_bitrate_kbps.is_none() || (has_audio && meta.audio_bitrate_kbps.is_none()))
            && crate::video_tags::is_mp4_container(path)
        {
            if let Some((vb, ab)) = crate::video_tags::mp4_track_bitrates(path) {
                meta.video_bitrate_kbps = meta.video_bitrate_kbps.or(vb);
                if has_audio {
                    meta.audio_bitrate_kbps = meta.audio_bitrate_kbps.or(ab);
                }
            }
        }
    }
    if audio_streams == 1 && !all_audio_bitrates_known {
        if let Some(kbps) = meta.audio_bitrate_kbps {
            all_audio_bitrates_known = true;
            audio_bitrates_sum_kbps = u64::from(kbps);
        }
    }
    if meta.video_bitrate_kbps.is_none()
        && video_streams == 1
        && all_audio_bitrates_known
        && tags_audio_streams.is_none_or(|n| n == audio_streams)
    {
        if let Some(total) = meta.bitrate_kbps {
            if u64::from(total) > audio_bitrates_sum_kbps {
                meta.video_bitrate_kbps = Some((u64::from(total) - audio_bitrates_sum_kbps) as u32);
            }
        }
    }
    Some((meta, write_sharing))
}

/// Most MF subtypes are `XXXXXXXX-0000-0010-8000-00AA00389B71`, with a FOURCC (video) or a WAVE
/// format tag (audio) in the first field.
fn fourcc_base(guid: &GUID) -> Option<u32> {
    (guid.data2 == 0x0000
        && guid.data3 == 0x0010
        && guid.data4 == [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71])
    .then_some(guid.data1)
}

/// Subtypes outside the FOURCC family (MPEG-1/2 video and Dolby audio from DirectShow).
const MPEG1_VIDEO: GUID = GUID::from_u128(0xe436eb81_524f_11ce_9f53_0020af0ba770);
const MPEG2_VIDEO: GUID = GUID::from_u128(0xe06d8026_db46_11cf_b4d1_00805f6cbbea);
/// `MFVideoFormat_H264_ES`: H.264 from the MPEG transport stream source.
const H264_ES: GUID = GUID::from_u128(0x3f40f4f0_5622_4ff8_b6d8_a17a584bee5e);
const DOLBY_AC3: GUID = GUID::from_u128(0xe06d802c_db46_11cf_b4d1_00805f6cbbea);
const DOLBY_DDPLUS: GUID = GUID::from_u128(0xa7fb87af_2d02_42fb_a4d4_05cd93843bdd);

pub(crate) fn video_codec_name(guid: &GUID) -> Option<String> {
    if *guid == MPEG2_VIDEO {
        return Some("MPEG-2".into());
    }
    if *guid == MPEG1_VIDEO {
        return Some("MPEG-1".into());
    }
    if *guid == H264_ES {
        return Some("H.264".into());
    }
    let fourcc = fourcc_base(guid)?.to_le_bytes();
    let name = match &fourcc.map(|b| b.to_ascii_uppercase()) {
        b"H264" | b"AVC1" | b"X264" => "H.264",
        b"HEVC" | b"HEVS" | b"H265" | b"HVC1" | b"HEV1" => "HEVC",
        b"AV01" => "AV1",
        b"VP90" => "VP9",
        b"VP80" => "VP8",
        b"MP4V" | b"M4S2" | b"MP4S" => "MPEG-4",
        b"XVID" => "Xvid",
        b"DIVX" | b"DX50" | b"DIV3" => "DivX",
        b"MPG1" => "MPEG-1",
        b"MP2V" | b"MPG2" => "MPEG-2",
        b"MJPG" => "MJPEG",
        b"WMV1" | b"WMV2" | b"WMV3" => "WMV",
        b"WVC1" => "VC-1",
        b"H263" => "H.263",
        b"DVSD" | b"DV25" | b"DV50" => "DV",
        _ => {
            return fourcc
                .iter()
                .all(|b| b.is_ascii_graphic())
                .then(|| String::from_utf8_lossy(&fourcc).trim().to_string())
        }
    };
    Some(name.into())
}

pub fn audio_codec_name(guid: &GUID) -> Option<String> {
    if *guid == DOLBY_AC3 {
        return Some("AC-3".into());
    }
    if *guid == DOLBY_DDPLUS {
        return Some("E-AC-3".into());
    }
    let tag = fourcc_base(guid)?;
    let name = match tag {
        0x0001 => "PCM",
        0x0003 => "PCM float",
        0x0050 => "MPEG Audio",
        0x0055 => "MP3",
        0x0092 | 0x2000 => "AC-3",
        0x0160 | 0x0161 => "WMA",
        0x0162 => "WMA Pro",
        0x0163 => "WMA Lossless",
        0x1600 | 0x1610 => "AAC",
        0x2001 => "DTS",
        0x6C61 => "ALAC",
        0x704F => "Opus",
        0xF1AC => "FLAC",
        0x674F | 0x6750 | 0x6751 | 0x676F | 0x6770 | 0x6771 => "Vorbis",
        _ => return Some(format!("0x{:04X}", tag)),
    };
    Some(name.into())
}

pub fn analyze_video(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<VideoAnalysis, VideoError> {
    let _com =
        mf_scope().ok_or_else(|| VideoError::Failed("Media Foundation is unavailable".into()))?;
    let check = || {
        if cancelled() {
            Err(VideoError::Cancelled)
        } else {
            Ok(())
        }
    };
    check()?;

    unsafe {
        let reader = open_reader(path, true)?;

        let format = if set_output_format(&reader, &MFVideoFormat_NV12).is_ok() {
            PixelFormat::Nv12
        } else {
            set_output_format(&reader, &MFVideoFormat_RGB32)?;
            PixelFormat::Rgb32
        };

        let mut geometry = FrameGeometry::current(&reader, format)
            .ok_or_else(|| VideoError::Failed("no output media type".into()))?;

        let duration_hns = duration_hns(&reader);

        let mut hashes = [None; 3];
        for (hash, quarter) in hashes.iter_mut().zip([1u64, 2, 3]) {
            check()?;
            *hash = grab_frame_dhash(
                &reader,
                duration_hns / 4 * quarter + duration_hns % 4 * quarter / 4,
                &mut geometry,
            );
        }
        let [dhash_25, dhash_mid, dhash_75] = hashes;
        let fingerprint = match (dhash_25, dhash_mid, dhash_75) {
            // Whole seconds cut down, as the fingerprints already in use were made.
            (Some(a), Some(b), Some(c)) => Some(format!(
                "{}s_{:016x}_{:016x}_{:016x}",
                duration_hns / 10_000_000,
                a,
                b,
                c
            )),
            _ => None,
        };

        Ok(VideoAnalysis {
            // Rounded like `Video_Duration` shows it.
            duration_sec: u32::try_from(
                duration_hns / 10_000_000 + u64::from(duration_hns % 10_000_000 >= 5_000_000),
            )
            .unwrap_or(u32::MAX),
            width: geometry.width,
            height: geometry.height,
            dhash_mid,
            fingerprint,
        })
    }
}

/// Decodes the frame at `fraction` (0..1) of the duration as RGBA — for thumbnails. The source
/// reader lands on the key frame before that position, which is fine for a preview.
pub fn video_frame_rgba(path: &Path, fraction: f64) -> Option<image::RgbaImage> {
    video_frame_rgba_fitted(path, fraction, None)
}

pub fn video_frame_rgba_fitted(
    path: &Path,
    fraction: f64,
    fit: Option<(u32, u32)>,
) -> Option<image::RgbaImage> {
    let grabber = FrameGrabber::open(path)?;
    grabber
        .frame_at(grabber.duration_sec() * fraction.clamp(0.0, 1.0), fit)
        .map(|(frame, _)| frame)
}

/// A video kept open to take frames from one after another (previews along the timeline): each
/// is the key frame at or before the time asked for, so it costs one seek and one decoded frame.
/// Frames come as the player shows them: pixel aspect applied and turned upright.
/// COM objects inside: used on the thread that opened it.
pub struct FrameGrabber {
    reader: IMFSourceReader,
    geo: Cell<FrameGeometry>,
    /// Pixel aspect ratio (width : height of a pixel); 1:1 when the stream doesn't say.
    pixel_aspect: (u32, u32),
    /// Clockwise quarter turn the player applies: 0, 90, 180 or 270.
    rotation: u32,
    duration_hns: u64,
    _com: crate::mf_init::ComScope,
}

/// The size a `size` frame of pixels `pixel_aspect` (width : height) is shown at: one side is
/// shrunk, never enlarged (a 720x576 frame of 16:9 DVD video becomes 720x405).
pub(crate) fn shown_size((w, h): (u32, u32), (num, den): (u32, u32)) -> (u32, u32) {
    let scaled = |len: u32, num: u32, den: u32| {
        ((u64::from(len) * u64::from(num) + u64::from(den) / 2) / u64::from(den)).max(1) as u32
    };
    if num == 0 || den == 0 || num == den {
        (w, h)
    } else if num > den {
        (w, scaled(h, den, num))
    } else {
        (scaled(w, num, den), h)
    }
}

/// `size` after a turn of `rotation` degrees (sides swap for a quarter turn).
fn turned_size((w, h): (u32, u32), rotation: u32) -> (u32, u32) {
    if rotation % 180 == 90 {
        (h, w)
    } else {
        (w, h)
    }
}

/// `MF_MT_PIXEL_ASPECT_RATIO` of a media type (numerator << 32 | denominator); 1:1 if absent.
pub(crate) unsafe fn pixel_aspect(media_type: &IMFMediaType) -> (u32, u32) {
    match media_type.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO) {
        Ok(packed) if packed >> 32 != 0 && packed as u32 != 0 => {
            ((packed >> 32) as u32, packed as u32)
        }
        _ => (1, 1),
    }
}

impl FrameGrabber {
    pub fn open(path: &Path) -> Option<Self> {
        let com = mf_scope()?;
        unsafe {
            let reader = open_reader(path, true).ok()?;
            set_output_format(&reader, &MFVideoFormat_RGB32).ok()?;
            let geo = FrameGeometry::current(&reader, PixelFormat::Rgb32)?;
            let pixels = u64::from(geo.width) * u64::from(geo.height);
            if pixels == 0 || pixels > crate::image_decode::MAX_PIXELS {
                return None;
            }
            // The output type carries both over from the stream (the source's own type may
            // lack the turn, as a transport stream's does).
            let current = reader.GetCurrentMediaType(STREAM).ok()?;
            let rotation = current
                .GetUINT32(&MF_MT_VIDEO_ROTATION)
                .ok()
                .filter(|r| matches!(r, 90 | 180 | 270))
                .unwrap_or(0);
            let duration_hns = duration_hns(&reader);
            Some(Self {
                reader,
                geo: Cell::new(geo),
                pixel_aspect: pixel_aspect(&current),
                rotation,
                duration_hns,
                _com: com,
            })
        }
    }

    pub fn duration_sec(&self) -> f64 {
        self.duration_hns as f64 / HNS_PER_SEC
    }

    /// The frame shown at `seconds` (the key frame at or before it) as RGBA, fitted into `fit`
    /// (never enlarged) when given, with its own time in seconds.
    pub fn frame_at(
        &self,
        seconds: f64,
        fit: Option<(u32, u32)>,
    ) -> Option<(image::RgbaImage, f64)> {
        let mut geo = self.geo.get();
        let (frame, time) = unsafe {
            set_position(&self.reader, (seconds.max(0.0) * HNS_PER_SEC) as i64).ok()?;
            let (sample, format_changed) = next_sample_checked(&self.reader)?;
            if format_changed {
                if let Some(updated) = FrameGeometry::current(&self.reader, geo.format) {
                    geo = updated;
                    self.geo.set(geo);
                }
            }
            let (width, height) = (geo.width, geo.height);
            let upright = turned_size(
                shown_size((width, height), self.pixel_aspect),
                self.rotation,
            );
            let target = fit.map_or(upright, |fit| {
                crate::image_decode::fitted_size(upright, fit)
            });
            let (w, h) = turned_size(target, self.rotation);
            let time = sample
                .GetSampleTime()
                .map_or(seconds, |t| t as f64 / HNS_PER_SEC);
            let buffer = sample.ConvertToContiguousBuffer().ok()?;
            let frame = with_linear_frame(&buffer, &geo, |frame| {
                frame.row(0)?;
                frame.row(height - 1)?;
                if (w, h) != (width, height) {
                    return Some(image::imageops::thumbnail(&BgraView(frame), w, h));
                }
                let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
                for y in 0..height {
                    rgba.extend(
                        frame
                            .row(y)?
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .flat_map(|px| [px[2], px[1], px[0], 255]),
                    );
                }
                image::RgbaImage::from_raw(width, height, rgba)
            })?;
            (frame, time)
        };
        let frame = match self.rotation {
            90 => image::imageops::rotate90(&frame),
            180 => image::imageops::rotate180(&frame),
            270 => image::imageops::rotate270(&frame),
            _ => frame,
        };
        Some((frame, time))
    }
}

/// The next decoded sample of the video stream. The first reads after a seek may carry no
/// sample (stream tick, format change); `None` at the end of the stream or on an error. The flags
/// argument is mandatory: a synchronous reader fails with `E_POINTER` without it.
pub(crate) unsafe fn next_sample(reader: &IMFSourceReader) -> Option<IMFSample> {
    next_sample_checked(reader).map(|(sample, _)| sample)
}

unsafe fn next_sample_checked(reader: &IMFSourceReader) -> Option<(IMFSample, bool)> {
    let mut format_changed = false;
    for _ in 0..16 {
        let (mut flags, mut sample) = (0u32, None);
        reader
            .ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))
            .ok()?;
        format_changed |= (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0;
        if let Some(sample) = sample {
            return Some((sample, format_changed));
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return None;
        }
    }
    None
}

unsafe fn set_output_format(reader: &IMFSourceReader, subtype: &GUID) -> windows::core::Result<()> {
    let media_type = mf_api::media_type()?;
    media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    media_type.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    reader.SetCurrentMediaType(STREAM, None, &media_type)
}

#[derive(Clone, Copy, PartialEq)]
enum PixelFormat {
    Rgb32,
    /// Only the Y plane (1 byte per pixel) is sampled.
    Nv12,
}

impl PixelFormat {
    fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Rgb32 => 4,
            PixelFormat::Nv12 => 1,
        }
    }
}

#[derive(Clone, Copy)]
struct FrameGeometry {
    width: u32,
    height: u32,
    default_stride: i32,
    format: PixelFormat,
}

impl FrameGeometry {
    /// Size and stride of the reader's current output type.
    unsafe fn current(reader: &IMFSourceReader, format: PixelFormat) -> Option<Self> {
        let current = reader.GetCurrentMediaType(STREAM).ok()?;
        let frame_size = current.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let (width, height) = ((frame_size >> 32) as u32, frame_size as u32);
        if !crate::image_decode::valid_dimensions(width, height) {
            return None;
        }
        Some(Self {
            width,
            height,
            // MF_MT_DEFAULT_STRIDE is a signed value stored as UINT32; negative means bottom-up.
            default_stride: current
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|s| s as i32)
                .unwrap_or(0),
            format,
        })
    }
}

unsafe fn grab_frame_dhash(
    reader: &IMFSourceReader,
    timestamp_hns: u64,
    geo: &mut FrameGeometry,
) -> Option<u64> {
    if geo.width < 9 || geo.height < 8 {
        return None;
    }

    set_position(reader, timestamp_hns as i64).ok()?;
    let (sample, format_changed) = next_sample_checked(reader)?;
    if format_changed {
        if let Some(updated) = FrameGeometry::current(reader, geo.format) {
            *geo = updated;
            if geo.width < 9 || geo.height < 8 {
                return None;
            }
        }
    }
    let buffer = sample.ConvertToContiguousBuffer().ok()?;

    if let Ok(buf2d) = buffer.cast::<IMF2DBuffer2>() {
        let (mut scanline0, mut pitch) = (std::ptr::null_mut(), 0i32);
        let (mut start, mut len) = (std::ptr::null_mut(), 0u32);
        if buf2d
            .Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut scanline0,
                &mut pitch,
                &mut start,
                &mut len,
            )
            .is_ok()
        {
            let hash = if start.is_null() || scanline0 < start {
                None
            } else {
                let data = std::slice::from_raw_parts(start, len as usize);
                let top = scanline0 as usize - start as usize;
                FrameView {
                    data,
                    top,
                    pitch: pitch as isize,
                    geo,
                }
                .dhash()
            };
            let _ = buf2d.Unlock2D();
            return hash;
        }
    }
    with_linear_frame(&buffer, geo, |frame| frame.dhash())
}

/// Locks a buffer without 2D access and hands its frame to `f`; rows are laid out by the
/// default stride (the tightly packed row size if the type has none).
unsafe fn with_linear_frame<T>(
    buffer: &IMFMediaBuffer,
    geo: &FrameGeometry,
    f: impl FnOnce(&FrameView) -> Option<T>,
) -> Option<T> {
    let mut ptr = std::ptr::null_mut();
    let mut cur_len = 0u32;
    buffer.Lock(&mut ptr, None, Some(&mut cur_len)).ok()?;
    let result = if ptr.is_null() {
        None
    } else {
        let data = std::slice::from_raw_parts(ptr, cur_len as usize);
        let row = geo.width as usize * geo.format.bytes_per_pixel();
        let pitch = if geo.default_stride != 0 {
            geo.default_stride as isize
        } else {
            row as isize
        };
        // Bottom-up images start with the last row in memory.
        let top = if pitch < 0 {
            (geo.height as usize - 1) * pitch.unsigned_abs()
        } else {
            0
        };
        f(&FrameView {
            data,
            top,
            pitch,
            geo,
        })
    };
    let _ = buffer.Unlock();
    result
}

/// A locked frame: `data` is the whole buffer, `top` the offset of the top row, `pitch` the
/// signed distance between rows. Every sample is bounds-checked against `data`.
struct FrameView<'a> {
    data: &'a [u8],
    top: usize,
    pitch: isize,
    geo: &'a FrameGeometry,
}

/// Borrow the decoder's rows while reducing a thumbnail: no full-resolution RGBA copy.
struct BgraView<'a, 'b>(&'a FrameView<'b>);
impl image::GenericImageView for BgraView<'_, '_> {
    type Pixel = image::Rgba<u8>;
    fn dimensions(&self) -> (u32, u32) {
        (self.0.geo.width, self.0.geo.height)
    }
    fn get_pixel(&self, x: u32, y: u32) -> Self::Pixel {
        let row = self
            .0
            .row(y)
            .expect("frame extent was checked before thumbnailing");
        let at = x as usize * 4;
        image::Rgba([row[at + 2], row[at + 1], row[at], 255])
    }
}

impl FrameView<'_> {
    /// Row `y` (0 = top) of `width` pixels.
    fn row(&self, y: u32) -> Option<&[u8]> {
        let start = self
            .top
            .checked_add_signed(isize::try_from(y).ok()?.checked_mul(self.pitch)?)?;
        let len = (self.geo.width as usize).checked_mul(self.geo.format.bytes_per_pixel())?;
        self.data.get(start..start.checked_add(len)?)
    }

    fn luma(&self, x: u32, y: u32) -> Option<u8> {
        let bpp = self.geo.format.bytes_per_pixel();
        let px = self.row(y)?.get(x as usize * bpp..(x as usize + 1) * bpp)?;
        Some(match self.geo.format {
            PixelFormat::Rgb32 => {
                let (b, g, r) = (px[0] as f32, px[1] as f32, px[2] as f32);
                (0.299 * r + 0.587 * g + 0.114 * b) as u8
            }
            PixelFormat::Nv12 => px[0],
        })
    }

    /// dHash over a 9x8 grid of point samples.
    fn dhash(&self) -> Option<u64> {
        let (w, h) = (self.geo.width, self.geo.height);
        let mut grid = [[0u8; 9]; 8];
        for (gy, row) in grid.iter_mut().enumerate() {
            let y = ((gy as u32 * 2 + 1) * h / 16).min(h - 1);
            for (gx, cell) in row.iter_mut().enumerate() {
                let x = ((gx as u32 * 2 + 1) * w / 18).min(w - 1);
                *cell = self.luma(x, y)?;
            }
        }
        Some(
            grid.iter()
                .flat_map(|row| row.windows(2))
                .fold(0u64, |hash, pair| (hash << 1) | (pair[0] > pair[1]) as u64),
        )
    }
}

pub(crate) unsafe fn set_position(reader: &IMFSourceReader, hns: i64) -> windows::core::Result<()> {
    let mut position = PROPVARIANT::default();
    {
        let inner = &mut *position.Anonymous.Anonymous;
        inner.vt = VT_I8;
        inner.Anonymous.hVal = hns.max(0);
    }
    reader.SetCurrentPosition(&GUID::zeroed(), &position)
}

pub(crate) const HNS_PER_SEC: f64 = 10_000_000.0;

#[cfg(test)]
mod tests {
    use super::*;

    /// 6 s of 8x8 gray blocks whose layout changes every second; `seed` makes another video.
    fn blocks_video(name: &str, seed: u32) -> std::path::PathBuf {
        crate::test_util::gray_avi(name, (64, 48), 10, 60, |frame, x, y| {
            let second = frame / 10;
            ((x / 8 * 7 + y / 8 * 13 + second * 29 + seed * 53) * 37 % 256) as u8
        })
    }

    /// 6 s of per-pixel noise that changes every second; `seed` makes another video.
    fn noise_video(name: &str, seed: u32) -> std::path::PathBuf {
        crate::test_util::gray_avi(name, (64, 48), 10, 60, |frame, x, y| {
            // murmur3's finalizer over (x, y, second, seed).
            let mut h = x | y << 8 | (frame / 10) << 16 | seed << 24;
            h ^= h >> 16;
            h = h.wrapping_mul(0x85eb_ca6b);
            h ^= h >> 13;
            h = h.wrapping_mul(0xc2b2_ae35);
            (h ^ h >> 16) as u8
        })
    }

    /// Regression: the frames were read with a null flags pointer, which a synchronous source
    /// reader rejects (`E_POINTER`), so every video hashed to zeros and all videos of the same
    /// length looked like duplicates.
    #[test]
    fn videos_get_real_distinct_hashes() {
        let (a, b) = (noise_video("hash_a", 0), noise_video("hash_b", 1));
        let analyze = |p: &Path| analyze_video(p, &|| false).expect("analysis");
        let (first, again, other) = (analyze(&a), analyze(&a), analyze(&b));
        let _ = (std::fs::remove_file(&a), std::fs::remove_file(&b));

        assert_eq!((first.duration_sec, first.width, first.height), (6, 64, 48));
        let fingerprint = first.fingerprint.clone().expect("all three frames decoded");
        let parts: Vec<&str> = fingerprint.split('_').collect();
        assert_eq!(parts.len(), 4, "{fingerprint}");
        assert_eq!(parts[0], "6s");
        // The frames at 25 / 50 / 75 % come from different seconds, so they differ.
        assert!(
            parts[1] != parts[2] && parts[2] != parts[3] && parts[1] != parts[3],
            "{fingerprint}"
        );
        assert!(
            parts[1..].iter().all(|h| *h != "0000000000000000"),
            "{fingerprint}"
        );
        assert_eq!(first.dhash_mid_hex().as_deref(), Some(parts[2]));

        assert_eq!(
            again.fingerprint.as_deref(),
            Some(fingerprint.as_str()),
            "stable"
        );
        let other = other.fingerprint.expect("other video decoded");
        assert!(other.starts_with("6s_"));
        assert_ne!(other, fingerprint, "a different video of the same length");
    }

    #[test]
    fn thumbnail_frame_is_decoded() {
        let path = blocks_video("thumb", 2);
        let frame = video_frame_rgba(&path, 0.5);
        let _ = std::fs::remove_file(&path);
        let frame = frame.expect("frame");
        assert_eq!(frame.dimensions(), (64, 48));
        // Second 3, block (0, 0): (3 * 29 + 2 * 53) * 37 % 256.
        let expected = ((3 * 29 + 2 * 53) * 37 % 256) as u8;
        let px = frame.get_pixel(3, 3).0;
        assert!(
            px[..3].iter().all(|&c| c.abs_diff(expected) <= 2),
            "{px:?} vs {expected}"
        );
    }

    #[test]
    fn codec_names() {
        use windows::Win32::Media::MediaFoundation::{
            MFAudioFormat_AAC, MFVideoFormat_H264, MFVideoFormat_HEVC,
        };
        assert_eq!(
            video_codec_name(&MFVideoFormat_H264).as_deref(),
            Some("H.264")
        );
        assert_eq!(
            video_codec_name(&MFVideoFormat_HEVC).as_deref(),
            Some("HEVC")
        );
        assert_eq!(video_codec_name(&MPEG2_VIDEO).as_deref(), Some("MPEG-2"));
        assert_eq!(
            video_codec_name(&GUID::from_u128(0x5a5a5a5a_0000_0010_8000_00aa00389b71)).as_deref(),
            Some("ZZZZ")
        );
        assert_eq!(video_codec_name(&GUID::zeroed()), None);
        assert_eq!(audio_codec_name(&MFAudioFormat_AAC).as_deref(), Some("AAC"));
        assert_eq!(audio_codec_name(&DOLBY_AC3).as_deref(), Some("AC-3"));
        assert_eq!(
            audio_codec_name(&GUID::from_u128(0x00001234_0000_0010_8000_00aa00389b71)).as_deref(),
            Some("0x1234")
        );
    }

    #[test]
    fn frames_are_shown_with_their_pixel_aspect_and_turn() {
        // 16:9 PAL DVD (64:45), 4:3 PAL (16:15), anamorphic HDV (4:3), tall pixels.
        assert_eq!(shown_size((720, 576), (64, 45)), (720, 405));
        assert_eq!(shown_size((720, 576), (16, 15)), (720, 540));
        assert_eq!(shown_size((1440, 1080), (4, 3)), (1440, 810));
        assert_eq!(shown_size((720, 480), (8, 9)), (640, 480));
        assert_eq!(shown_size((1920, 1080), (1, 1)), (1920, 1080));
        assert_eq!(shown_size((1920, 1080), (0, 1)), (1920, 1080));
        assert_eq!(turned_size((1280, 720), 270), (720, 1280));
        assert_eq!(turned_size((1280, 720), 180), (1280, 720));
    }

    fn geo(stride: i32) -> FrameGeometry {
        FrameGeometry {
            width: 18,
            height: 16,
            default_stride: stride,
            format: PixelFormat::Nv12,
        }
    }

    #[test]
    fn bottom_up_frame_matches_top_down() {
        let g = geo(18);
        let top_down: Vec<u8> = (0..18 * 16).map(|i| ((i * 37) % 251) as u8).collect();
        let bottom_up: Vec<u8> = top_down.chunks(18).rev().flatten().copied().collect();

        let a = FrameView {
            data: &top_down,
            top: 0,
            pitch: 18,
            geo: &g,
        }
        .dhash();
        let b = FrameView {
            data: &bottom_up,
            top: 15 * 18,
            pitch: -18,
            geo: &g,
        }
        .dhash();
        assert!(a.is_some());
        assert_eq!(a, b);
    }

    #[test]
    fn short_buffer_is_rejected() {
        let g = geo(18);
        let data = vec![0u8; 18 * 4];
        assert_eq!(
            FrameView {
                data: &data,
                top: 0,
                pitch: 18,
                geo: &g
            }
            .dhash(),
            None
        );
    }

    #[test]
    fn bitrate_conversions_and_avi_probe() {
        assert_eq!(bps_to_kbps(0), None);
        assert_eq!(bps_to_kbps(400), None);
        assert_eq!(bps_to_kbps(500), Some(1));
        assert_eq!(bps_to_kbps(11_498_750), Some(11_499));
        assert_eq!(bps_to_kbps(u64::MAX), Some(u32::MAX));

        assert_eq!(bytes_duration_to_kbps(0, 10.0), None);
        assert_eq!(bytes_duration_to_kbps(1000, 0.05), None);
        assert_eq!(bytes_duration_to_kbps(1000, f64::NAN), None);
        assert_eq!(bytes_duration_to_kbps(125_000, 1.0), Some(1000));

        let path = blocks_video("bitrate_probe", 5);
        let meta = probe_video_meta(&path).expect("probe avi");
        let _ = std::fs::remove_file(&path);
        assert!(meta.bitrate_kbps.is_some());
        assert!(meta.video_bitrate_kbps.is_some());
        assert_eq!(meta.audio_bitrate_kbps, None);
    }

    #[test]
    fn detect_video_container_distinguishes_extensionless_webm_and_mkv() {
        let dir = std::env::temp_dir().join(format!("mediares_vcont_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let webm = dir.join("stream_webm");
        let mkv = dir.join("stream_mkv");
        std::fs::write(&webm, b"\x1A\x45\xDF\xA3\x9F\x42\x82\x84webm").unwrap();
        std::fs::write(&mkv, b"\x1A\x45\xDF\xA3\x9F\x42\x82\x88matroska").unwrap();

        assert_eq!(detect_video_container(&webm).as_deref(), Some("WebM"));
        assert_eq!(detect_video_container(&mkv).as_deref(), Some("Matroska"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
