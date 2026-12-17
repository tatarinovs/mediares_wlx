use mediares_core::tc_api::*;
use mediares_wdx::*;
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;

/// Name and type of the field at `index`; `None` past the end.
fn field_info(index: i32) -> Option<(String, i32)> {
    field_info_with_units(index).map(|(name, kind, _)| (name, kind))
}

fn field_info_with_units(index: i32) -> Option<(String, i32, String)> {
    let mut name = [0 as c_char; 128];
    let mut units = [0 as c_char; 128];
    let kind =
        unsafe { ContentGetSupportedField(index, name.as_mut_ptr(), units.as_mut_ptr(), 128) };
    (kind != FT_NOMOREFIELDS).then(|| {
        let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
        let units = unsafe { std::ffi::CStr::from_ptr(units.as_ptr()) };
        (
            name.to_str().unwrap().to_string(),
            kind,
            units.to_str().unwrap().to_string(),
        )
    })
}

/// Index of a field by name, so the tests don't depend on the order of the list.
fn field(name: &str) -> i32 {
    (0..)
        .map_while(|i| field_info(i).map(|(n, _)| (i, n)))
        .find(|(_, n)| n == name)
        .unwrap_or_else(|| panic!("no field {}", name))
        .0
}

#[test]
fn test_supported_fields_enumeration() {
    let fields: Vec<(String, i32)> = (0..).map_while(field_info).collect();
    assert_eq!(fields.len(), 93);
    let mut names: Vec<&str> = fields.iter().map(|(n, _)| n.as_str()).collect();
    // Hashes for duplicate search come first.
    assert_eq!(
        names[..8],
        [
            "Image_dHash",
            "Image_pHash",
            "Image_CoarseHash",
            "Video_Fingerprint",
            "Video_dHash_Mid",
            "Audio_Fingerprint",
            "Audio_Fast_Fingerprint",
            "Audio_PCM_Hash",
        ]
    );
    assert_eq!(names.last(), Some(&"Plugin_Version"));
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 93, "names are unique");

    for (name, kind) in [
        ("Image_dHash", FT_STRINGW),
        ("Media_Type", FT_STRINGW),
        ("Plugin_Version", FT_STRINGW),
        ("Video_Duration_Sec", FT_NUMERIC_32),
        ("Audio_Duration_Sec", FT_NUMERIC_32),
        ("Audio_Artist_Title", FT_STRINGW),
        ("Image_Width", FT_NUMERIC_32),
        ("Photo_Date_Taken", FT_DATETIME),
        ("Photo_FNumber", FT_NUMERIC_FLOATING),
        ("Photo_Has_GPS", FT_BOOLEAN),
        ("Video_Length", FT_TIME),
        ("Video_Codec", FT_STRINGW),
        ("Video_Audio_Sample_Rate_Hz", FT_NUMERIC_32),
        ("Audio_Codec", FT_STRINGW),
        ("Audio_Lossless", FT_BOOLEAN),
        ("Audio_Length", FT_TIME),
        ("Audio_Track_Total", FT_NUMERIC_32),
        ("Video_Year", FT_NUMERIC_32),
        ("Image_Is_Animated", FT_BOOLEAN),
        ("Image_Pages", FT_NUMERIC_32),
        ("Video_Subtitle_Streams", FT_NUMERIC_32),
        ("Video_Subtitle_Lang", FT_STRINGW),
        ("Video_Stream_Bitrate_kbps", FT_NUMERIC_32),
        ("Video_Audio_Bitrate_kbps", FT_NUMERIC_32),
        ("Audio_Has_Lyrics", FT_BOOLEAN),
    ] {
        assert_eq!(field_info(field(name)).unwrap().1, kind, "{}", name);
    }
}

#[test]
fn test_detect_string() {
    // TC passes a 2 KB buffer; a longer string would be cut mid-expression.
    let mut buf = [0 as c_char; 2048];
    unsafe {
        ContentGetDetectString(buf.as_mut_ptr(), 2048);
    }
    let detect = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()).to_str().unwrap() };
    assert!(
        detect.len() < 2047 && detect.ends_with('"'),
        "detect string truncated: {} bytes",
        detect.len()
    );
    assert!(detect.contains(r#"EXT="JPG""#));
    assert!(detect.contains(r#"EXT="PNG""#));
    assert!(detect.contains(r#"EXT="MP4""#));
    assert!(detect.contains(r#"EXT="MKV""#));
    assert!(detect.contains(r#"EXT="CR2""#));
    assert!(detect.contains(r#"EXT="PSD""#));
    // Every RAW/PSD extension the core can decode must be advertised.
    assert!(detect.contains(r#"EXT="CR3""#));
    assert!(detect.contains(r#"EXT="PSB""#));
    assert!(detect.contains(r#"EXT="MP3""#));
    assert!(detect.contains(r#"EXT="FLAC""#));
    assert!(
        !detect.contains(r#"EXT="M3U""#),
        "playlists have no content fields"
    );
}

#[test]
fn test_image_hashes_and_duplicate_matching() {
    use mediares_core::image::{self, DynamicImage, Rgb, RgbImage};
    use std::fs;

    let test_dir = PathBuf::from("target/test_images");
    let _ = fs::create_dir_all(&test_dir);

    let img1_path = test_dir.join("orig.png");
    let img2_path = test_dir.join("scaled.png");
    let img3_path = test_dir.join("different.png");

    let mut img1 = RgbImage::new(120, 120);
    for (x, y, pixel) in img1.enumerate_pixels_mut() {
        let dist = (((x as i32 - 60).pow(2) + (y as i32 - 60).pow(2)) as f64).sqrt();
        if dist < 40.0 {
            *pixel = Rgb([200, 50, 50]);
        } else {
            *pixel = Rgb([50, 50, 200]);
        }
    }
    img1.save(&img1_path).unwrap();

    let dyn1 = DynamicImage::ImageRgb8(img1);
    let dyn2 = dyn1.resize_exact(60, 60, image::imageops::FilterType::Triangle);
    dyn2.save(&img2_path).unwrap();

    let mut img3 = RgbImage::new(120, 120);
    for (x, _y, pixel) in img3.enumerate_pixels_mut() {
        if x < 60 {
            *pixel = Rgb([0, 255, 0]);
        } else {
            *pixel = Rgb([255, 255, 0]);
        }
    }
    img3.save(&img3_path).unwrap();

    let read_field = |path: &std::path::Path, field: i32| -> (i32, String) {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buf = [0u16; 256];
        let res = unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field,
                0,
                buf.as_mut_ptr() as *mut c_void,
                512,
                0,
            )
        };
        let s = String::from_utf16_lossy(&buf);
        let s = s.trim_matches('\0').to_string();
        (res, s)
    };

    let (res1, dhash1) = read_field(&img1_path, field("Image_dHash"));
    let (res2, dhash2) = read_field(&img2_path, field("Image_dHash"));
    let (res3, dhash3) = read_field(&img3_path, field("Image_dHash"));

    assert_eq!(res1, FT_STRINGW);
    assert_eq!(res2, FT_STRINGW);
    assert_eq!(res3, FT_STRINGW);

    assert_eq!(
        dhash1, dhash2,
        "Original and scaled image should match dHash"
    );
    assert_ne!(dhash1, dhash3, "Different images must not match dHash");

    let (_, dim1) = read_field(&img1_path, field("Image_Dimensions"));
    assert_eq!(dim1, "120x120");

    let (_, dim2) = read_field(&img2_path, field("Image_Dimensions"));
    assert_eq!(dim2, "60x60");

    let (_, asp1) = read_field(&img1_path, field("Image_AspectRatio"));
    assert_eq!(asp1, "1:1");

    let (_, mtype) = read_field(&img1_path, field("Media_Type"));
    assert_eq!(mtype, "Image");

    let _ = fs::remove_dir_all(&test_dir);
}

#[test]
fn test_delay_if_slow_for_uncached_video_raw_and_psd() {
    use std::os::windows::ffi::OsStrExt;
    for (filename, field_name) in [
        ("target/test_dummy.mp4", "Video_Fingerprint"),
        ("target/test_dummy.cr2", "Image_dHash"),
        ("target/test_dummy.psd", "Image_dHash"),
    ] {
        let path = PathBuf::from(filename);
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();

        let mut buf = [0u16; 128];
        let res = unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field(field_name),
                0,
                buf.as_mut_ptr() as *mut c_void,
                256,
                CONTENT_DELAYIFSLOW,
            )
        };

        assert_eq!(
            res, FT_DELAYED,
            "Uncached file {} with CONTENT_DELAYIFSLOW must return FT_DELAYED",
            filename
        );
    }
}

#[test]
fn test_corrupt_and_invalid_files_safety() {
    use std::os::windows::ffi::OsStrExt;
    let non_existent = PathBuf::from("target/definitely_not_a_file.xyz");
    let wide: Vec<u16> = non_existent
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();

    let mut buf = [0u16; 128];
    let res = unsafe {
        ContentGetValueW(
            wide.as_ptr(),
            field("Image_dHash"),
            0,
            buf.as_mut_ptr() as *mut c_void,
            256,
            0,
        )
    };

    assert!(res == FT_FIELDEMPTY || res == FT_FILEERROR);
}

/// 16-bit PCM WAV: a chord whose pitch changes every second, after `lead_silence` seconds.
fn write_wav(path: &std::path::Path, rate: u32, seconds: u32, lead_silence: u32, pitch_shift: f32) {
    write_wav_tagged(path, rate, seconds, lead_silence, pitch_shift, &[]);
}

/// Same, with a RIFF `LIST/INFO` chunk of (id, text) tags.
fn write_wav_tagged(
    path: &std::path::Path,
    rate: u32,
    seconds: u32,
    lead_silence: u32,
    pitch_shift: f32,
    info: &[(&[u8; 4], &str)],
) {
    let total = rate * (seconds + lead_silence);
    let mut data = Vec::with_capacity(total as usize * 2);
    for i in 0..total {
        let v = if i < lead_silence * rate {
            0.0
        } else {
            // Time from the start of the sound (exact), so padding doesn't change the samples.
            let t = (i - lead_silence * rate) as f32 / rate as f32;
            let f = (220.0 + 55.0 * (t as u32 % 7) as f32 + 8.0 * t) * pitch_shift;
            0.3 * (2.0 * std::f32::consts::PI * f * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * f * 2.5 * t).sin()
                + 0.1 * (2.0 * std::f32::consts::PI * f * 6.0 * t).sin()
        };
        data.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
    }
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    for v in [
        16u32.to_le_bytes().to_vec(),
        1u16.to_le_bytes().to_vec(),
        1u16.to_le_bytes().to_vec(),
    ] {
        b.extend_from_slice(&v);
    }
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend_from_slice(&data);
    if !info.is_empty() {
        let mut list = b"INFO".to_vec();
        for (id, text) in info {
            let mut value = text.as_bytes().to_vec();
            value.push(0);
            list.extend_from_slice(*id);
            list.extend_from_slice(&(value.len() as u32).to_le_bytes());
            if value.len() % 2 == 1 {
                value.push(0);
            }
            list.extend_from_slice(&value);
        }
        b.extend_from_slice(b"LIST");
        b.extend_from_slice(&(list.len() as u32).to_le_bytes());
        b.extend_from_slice(&list);
    }
    let riff_len = (b.len() - 8) as u32;
    b[4..8].copy_from_slice(&riff_len.to_le_bytes());
    std::fs::write(path, b).unwrap();
}

#[test]
fn test_audio_fields() {
    use std::os::windows::ffi::OsStrExt;
    let dir = std::env::temp_dir().join(format!("mediares_wdx_test_audio_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let (a, padded, other) = (
        dir.join("a.wav"),
        dir.join("a_padded.wav"),
        dir.join("other.wav"),
    );
    write_wav(&a, 22050, 40, 0, 1.0);
    write_wav(&padded, 22050, 40, 1, 1.0);
    write_wav(&other, 22050, 40, 0, 1.5);

    let read = |path: &std::path::Path, field: i32| -> (i32, String) {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buf = [0u16; 256];
        let res = unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field,
                0,
                buf.as_mut_ptr() as *mut c_void,
                512,
                0,
            )
        };
        if res == FT_NUMERIC_32 {
            return (
                res,
                i32::from_le_bytes([
                    buf[0] as u8,
                    (buf[0] >> 8) as u8,
                    buf[1] as u8,
                    (buf[1] >> 8) as u8,
                ])
                .to_string(),
            );
        }
        (
            res,
            String::from_utf16_lossy(&buf)
                .trim_matches('\0')
                .to_string(),
        )
    };

    let (res, fp) = read(&a, field("Audio_Fingerprint"));
    assert_eq!(res, FT_STRINGW);
    assert!(fp.starts_with("40s_"), "{}", fp);
    let (fast_res, fast_fp) = read(&a, field("Audio_Fast_Fingerprint"));
    assert_eq!(fast_res, FT_STRINGW);
    assert!(fast_fp.starts_with("40s_"), "{}", fast_fp);
    assert_eq!(
        read(&a, field("Audio_Duration_Sec")),
        (FT_NUMERIC_32, "40".to_string())
    );
    assert_eq!(read(&a, field("Media_Type")).1, "Audio");
    // Leading silence changes neither the PCM hash nor either fingerprint.
    assert_eq!(
        read(&padded, field("Audio_Fingerprint")),
        (FT_STRINGW, fp.clone())
    );
    assert_eq!(
        read(&padded, field("Audio_Fast_Fingerprint")),
        (FT_STRINGW, fast_fp.clone())
    );
    assert_eq!(
        read(&a, field("Audio_PCM_Hash")),
        read(&padded, field("Audio_PCM_Hash"))
    );
    assert_ne!(
        read(&a, field("Audio_PCM_Hash")),
        read(&other, field("Audio_PCM_Hash"))
    );
    assert_ne!(fp, read(&other, field("Audio_Fingerprint")).1);
    assert_ne!(fast_fp, read(&other, field("Audio_Fast_Fingerprint")).1);
    // Untagged: no artist/title.
    assert_eq!(read(&a, field("Audio_Artist_Title")).0, FT_FIELDEMPTY);
    for file in [a, padded, other] {
        let _ = std::fs::remove_file(file);
    }
    let _ = std::fs::remove_dir(dir);
}

#[test]
fn test_audio_tag_fields() {
    use std::os::windows::ffi::OsStrExt;
    let dir = std::env::temp_dir().join(format!("mediares_wdx_test_tags_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("tagged.wav");
    let info: &[(&[u8; 4], &str)] = &[
        (b"IART", "Пикник"),
        (b"INAM", "Остров"),
        (b"IPRD", "Иероглиф"),
        (b"IGNR", "Rock"),
        (b"ICRD", "1986"),
    ];
    write_wav_tagged(&path, 22050, 75, 0, 1.0, info);

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let raw = |field: i32, flags: i32| -> (i32, [u16; 256]) {
        let mut buf = [0u16; 256];
        let res = unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field,
                0,
                buf.as_mut_ptr() as *mut c_void,
                512,
                flags,
            )
        };
        (res, buf)
    };
    let text = |field: i32| {
        let (res, buf) = raw(field, 0);
        (
            res,
            String::from_utf16_lossy(&buf).trim_matches(' ').to_string(),
        )
    };
    // Tags are delayed until read once (a disk seek per file on a cold folder), then served
    // from the cache at once; the decoding-based fields stay delayed until analyzed.
    assert_eq!(
        raw(field("Audio_Artist"), CONTENT_DELAYIFSLOW).0,
        FT_DELAYED
    );
    assert_eq!(raw(field("Audio_Artist"), 0).0, FT_STRINGW);
    assert_eq!(raw(field("Audio_Title"), CONTENT_DELAYIFSLOW).0, FT_STRINGW);
    assert_eq!(
        raw(field("Audio_Fingerprint"), CONTENT_DELAYIFSLOW).0,
        FT_DELAYED
    );

    assert_eq!(
        text(field("Audio_Artist")),
        (FT_STRINGW, "Пикник".to_string())
    );
    assert_eq!(
        text(field("Audio_Title")),
        (FT_STRINGW, "Остров".to_string())
    );
    assert_eq!(
        text(field("Audio_Album")),
        (FT_STRINGW, "Иероглиф".to_string())
    );
    assert_eq!(text(field("Audio_Genre")), (FT_STRINGW, "Rock".to_string()));
    assert_eq!(
        text(field("Audio_Artist_Title")),
        (FT_STRINGW, "пикник - остров".to_string())
    );
    let (res, buf) = raw(field("Audio_Year"), 0);
    assert_eq!(
        (res, buf[0] as u32 | (buf[1] as u32) << 16),
        (FT_NUMERIC_32, 1986)
    );
    // Length 75 s as ttimeformat (h, m, s).
    let (res, buf) = raw(field("Audio_Length"), 0);
    assert_eq!((res, &buf[..3]), (FT_TIME, &[0u16, 1, 15][..]));
    let (res, buf) = raw(field("Audio_Sample_Rate_Hz"), 0);
    assert_eq!(
        (res, buf[0] as u32 | (buf[1] as u32) << 16),
        (FT_NUMERIC_32, 22050)
    );
    assert_eq!(raw(field("Audio_Has_Cover"), 0).0, FT_BOOLEAN);
    assert_eq!(raw(field("Audio_Has_Cover"), 0).1[0], 0, "no cover");
    assert_eq!(
        raw(field("Audio_Track"), 0).0,
        FT_FIELDEMPTY,
        "no track number"
    );
    let (res, buf) = raw(field("Audio_Codec"), CONTENT_DELAYIFSLOW);
    assert_eq!(
        (res, String::from_utf16_lossy(&buf[..3])),
        (FT_STRINGW, "PCM".to_string())
    );
    assert_eq!(buf[3], 0);
    assert_eq!(
        (
            raw(field("Audio_Lossless"), 0).0,
            raw(field("Audio_Lossless"), 0).1[0]
        ),
        (FT_BOOLEAN, 1),
        "PCM is lossless"
    );
    assert_eq!(
        raw(field("Audio_Composer"), 0).0,
        FT_FIELDEMPTY,
        "no composer"
    );
    assert_eq!(
        raw(field("Audio_Track_Total"), 0).0,
        FT_FIELDEMPTY,
        "no track total"
    );
    // Not audio: tag fields are empty.
    let img: Vec<u16> = std::path::Path::new("Cargo.toml")
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut buf = [0u16; 64];
    assert_eq!(
        unsafe {
            ContentGetValueW(
                img.as_ptr(),
                field("Audio_Artist"),
                0,
                buf.as_mut_ptr() as *mut c_void,
                128,
                0,
            )
        },
        FT_FIELDEMPTY
    );
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_dir(dir);
}

/// Little-endian TIFF from IFDs of (tag, type, value bytes). IFD0 is written first; tag 0x8769
/// points to the second IFD (Exif), 0x8825 to the third (GPS).
fn tiff_le(ifds: &[Vec<(u16, u16, Vec<u8>)>]) -> Vec<u8> {
    let unit = |typ: u16| match typ {
        3 => 2,
        4 => 4,
        5 => 8,
        _ => 1,
    };
    let data_len = |ifd: &Vec<(u16, u16, Vec<u8>)>| {
        ifd.iter()
            .map(|e| {
                if e.2.len() > 4 {
                    (e.2.len() + 1) & !1
                } else {
                    0
                }
            })
            .sum::<usize>()
    };
    let mut starts = vec![8usize];
    for ifd in ifds {
        starts.push(starts.last().unwrap() + 2 + ifd.len() * 12 + 4 + data_len(ifd));
    }
    let mut t = b"II*\0".to_vec();
    t.extend_from_slice(&8u32.to_le_bytes());
    for (i, ifd) in ifds.iter().enumerate() {
        let mut data_at = starts[i] + 2 + ifd.len() * 12 + 4;
        let mut data = Vec::new();
        t.extend_from_slice(&(ifd.len() as u16).to_le_bytes());
        for (tag, typ, value) in ifd {
            let value = match tag {
                0x8769 => (starts[1] as u32).to_le_bytes().to_vec(),
                0x8825 => (starts[2] as u32).to_le_bytes().to_vec(),
                _ => value.clone(),
            };
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&typ.to_le_bytes());
            t.extend_from_slice(&((value.len() / unit(*typ)) as u32).to_le_bytes());
            if value.len() > 4 {
                t.extend_from_slice(&(data_at as u32).to_le_bytes());
                data.extend_from_slice(&value);
                if value.len() % 2 == 1 {
                    data.push(0);
                }
                data_at += (value.len() + 1) & !1;
            } else {
                let mut inline = value.clone();
                inline.resize(4, 0);
                t.extend_from_slice(&inline);
            }
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(&data);
    }
    t
}

fn ascii(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}

fn rationals(parts: &[(u32, u32)]) -> Vec<u8> {
    parts
        .iter()
        .flat_map(|(n, d)| n.to_le_bytes().into_iter().chain(d.to_le_bytes()))
        .collect()
}

/// Days from 1601-01-01 (the FILETIME epoch) to a civil date.
fn days_since_1601(y: i64, m: i64, d: i64) -> i64 {
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era_days = |y: i64| y * 365 + y / 4 - y / 100 + y / 400;
    era_days(y) + (153 * m + 2) / 5 + d - 1 - (era_days(1600) + 306)
}

#[test]
fn test_photo_exif_fields() {
    use mediares_core::image::{codecs::jpeg::JpegEncoder, Rgb, RgbImage};
    use std::os::windows::ffi::OsStrExt;

    let dir = std::env::temp_dir().join("mediares_wdx_test_photo");
    let _ = std::fs::create_dir_all(&dir);
    let (jpg, png) = (dir.join("exif.jpg"), dir.join("plain.png"));

    let img = RgbImage::from_fn(64, 48, |x, y| Rgb([(x * 4) as u8, (y * 5) as u8, 128]));
    img.save(&png).unwrap();
    let mut encoded = Vec::new();
    JpegEncoder::new(&mut encoded).encode_image(&img).unwrap();
    let tiff = tiff_le(&[
        vec![
            (0x010F, 2, ascii("Canon")),
            (0x0110, 2, ascii("EOS R5")),
            (0x0112, 3, 6u16.to_le_bytes().to_vec()),
            (0x8769, 4, vec![0; 4]),
            (0x8825, 4, vec![0; 4]),
        ],
        vec![
            (0x829A, 5, rationals(&[(1, 250)])),
            (0x829D, 5, rationals(&[(28, 10)])),
            (0x8827, 3, 400u16.to_le_bytes().to_vec()),
            (0x9003, 2, ascii("2024:05:01 12:34:56")),
            (0x920A, 5, rationals(&[(50, 1)])),
        ],
        vec![
            (0x0001, 2, ascii("S")),
            (0x0002, 5, rationals(&[(33, 1), (51, 1), (359, 10)])),
            (0x0003, 2, ascii("E")),
            (0x0004, 5, rationals(&[(151, 1), (12, 1), (40, 1)])),
        ],
    ]);
    let mut file = encoded[..2].to_vec();
    file.extend_from_slice(&[0xFF, 0xE1]);
    file.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
    file.extend_from_slice(b"Exif\0\0");
    file.extend_from_slice(&tiff);
    file.extend_from_slice(&encoded[2..]);
    std::fs::write(&jpg, file).unwrap();

    let raw = |path: &std::path::Path, field: i32, flags: i32| -> (i32, [u8; 512]) {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buf = [0u8; 512];
        let res = unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field,
                0,
                buf.as_mut_ptr() as *mut c_void,
                512,
                flags,
            )
        };
        (res, buf)
    };
    let text = |field: i32| {
        let (res, buf) = raw(&jpg, field, 0);
        let wide: Vec<u16> = buf
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        (res, String::from_utf16_lossy(&wide))
    };
    let int = |path: &std::path::Path, field: i32| {
        let (res, buf) = raw(path, field, 0);
        (res, i32::from_le_bytes(buf[..4].try_into().unwrap()))
    };
    let float = |field: i32| {
        let (res, buf) = raw(&jpg, field, 0);
        (res, f64::from_le_bytes(buf[..8].try_into().unwrap()))
    };

    // Uncached EXIF can require seeks on a NAS; header-only JPEG size stays immediate.
    assert_eq!(
        raw(&jpg, field("Photo_Make"), CONTENT_DELAYIFSLOW).0,
        FT_DELAYED
    );
    assert_eq!(
        raw(&jpg, field("Image_Width"), CONTENT_DELAYIFSLOW).0,
        FT_NUMERIC_32
    );

    assert_eq!(int(&jpg, field("Image_Width")), (FT_NUMERIC_32, 64));
    assert_eq!(int(&jpg, field("Image_Height")), (FT_NUMERIC_32, 48));
    assert_eq!(int(&png, field("Image_Width")), (FT_NUMERIC_32, 64));
    assert_eq!(text(field("Photo_Make")), (FT_STRINGW, "Canon".to_string()));
    assert_eq!(
        raw(&jpg, field("Photo_Make"), CONTENT_DELAYIFSLOW).0,
        FT_STRINGW
    );
    assert_eq!(
        text(field("Photo_Model")),
        (FT_STRINGW, "EOS R5".to_string())
    );
    assert_eq!(text(field("Photo_Lens")).0, FT_FIELDEMPTY, "no lens");
    assert_eq!(
        text(field("Photo_Exposure")),
        (FT_STRINGW, "1/250".to_string())
    );
    assert_eq!(float(field("Photo_FNumber")), (FT_NUMERIC_FLOATING, 2.8));
    assert_eq!(int(&jpg, field("Photo_ISO")), (FT_NUMERIC_32, 400));
    assert_eq!(
        float(field("Photo_Focal_Length_mm")),
        (FT_NUMERIC_FLOATING, 50.0)
    );
    assert_eq!(
        raw(&jpg, field("Photo_Flash"), 0).0,
        FT_FIELDEMPTY,
        "flash not recorded"
    );
    assert_eq!(int(&jpg, field("Photo_Orientation")), (FT_NUMERIC_32, 6));

    let (res, lat) = float(field("Photo_GPS_Latitude"));
    assert_eq!(res, FT_NUMERIC_FLOATING);
    assert!(
        (lat - -(33.0 + 51.0 / 60.0 + 35.9 / 3600.0)).abs() < 1e-9,
        "{}",
        lat
    );
    let (_, lon) = float(field("Photo_GPS_Longitude"));
    assert!(
        (lon - (151.0 + 12.0 / 60.0 + 40.0 / 3600.0)).abs() < 1e-9,
        "{}",
        lon
    );
    assert_eq!(int(&jpg, field("Photo_Has_GPS")), (FT_BOOLEAN, 1));
    assert_eq!(
        int(&png, field("Photo_Has_GPS")),
        (FT_BOOLEAN, 0),
        "no EXIF means no GPS"
    );
    assert_eq!(raw(&png, field("Photo_Make"), 0).0, FT_FIELDEMPTY);

    // Camera local time converted to UTC: within a day of the naive value.
    let (res, buf) = raw(&jpg, field("Photo_Date_Taken"), 0);
    assert_eq!(res, FT_DATETIME);
    let filetime = u64::from_le_bytes(buf[..8].try_into().unwrap()) as i64;
    let naive = ((days_since_1601(2024, 5, 1) * 86_400) + 12 * 3600 + 34 * 60 + 56) * 10_000_000;
    assert!(
        (filetime - naive).abs() <= 14 * 3600 * 10_000_000,
        "{} vs {}",
        filetime,
        naive
    );
    assert_eq!(filetime % 10_000_000, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_video_meta_fields_delay_and_scope() {
    use std::os::windows::ffi::OsStrExt;
    let call = |name: &str, field: i32, flags: i32| {
        let wide: Vec<u16> = std::path::Path::new(name)
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut buf = [0u8; 256];
        unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field,
                0,
                buf.as_mut_ptr() as *mut c_void,
                256,
                flags,
            )
        }
    };
    for name in [
        "Video_Width",
        "Video_Height",
        "Video_Length",
        "Video_Frame_Rate",
        "Video_Codec",
        "Video_Bitrate_kbps",
        "Video_Stream_Bitrate_kbps",
        "Video_Audio_Codec",
        "Video_Audio_Bitrate_kbps",
        "Video_Audio_Channels",
        "Video_Audio_Sample_Rate_Hz",
    ] {
        let field = field(name);
        assert_eq!(
            call("target/test_dummy_meta.mp4", field, CONTENT_DELAYIFSLOW),
            FT_DELAYED,
            "field {}",
            name
        );
        assert_eq!(
            call("Cargo.toml", field, 0),
            FT_FIELDEMPTY,
            "field {}",
            name
        );
    }
}

/// The user guides shipped in the archives describe every field.
#[test]
fn test_readmes_list_every_field() {
    let docs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../docs");
    let fields: Vec<String> = (0..).map_while(field_info).map(|(n, _)| n).collect();
    for readme in ["readme_rus.txt", "readme_eng.txt"] {
        let text = std::fs::read_to_string(docs.join(readme)).unwrap();
        // A whole word: "Audio_Track" must not count as found inside "Audio_Track_Total".
        let mentions = |name: &str| {
            text.match_indices(name).any(|(i, _)| {
                let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
                !text[..i].ends_with(word) && !text[i + name.len()..].starts_with(word)
            })
        };
        let missing: Vec<&String> = fields.iter().filter(|f| !mentions(f)).collect();
        assert!(missing.is_empty(), "{} lacks {:?}", readme, missing);
    }
}

/// TC tells "no such field", "file error" and "empty" apart by these raw codes (`contplug.h`).
#[test]
fn test_return_codes_reach_tc_as_in_the_sdk() {
    use std::os::windows::ffi::OsStrExt;
    let path = std::env::temp_dir().join(format!("mediares_codes_{}.wav", std::process::id()));
    write_wav(&path, 8000, 2, 0, 1.0);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let get = |field: i32| {
        let mut buf = [0u16; 256];
        unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field,
                0,
                buf.as_mut_ptr() as *mut c_void,
                512,
                0,
            )
        }
    };
    let empty = get(field("Audio_Artist_Title"));
    let no_such = get(10_000);
    let no_file = unsafe { ContentGetValueW(std::ptr::null(), 0, 0, std::ptr::null_mut(), 0, 0) };
    let _ = std::fs::remove_file(&path);
    assert_eq!(empty, -3, "ft_fieldempty for an untagged file");
    assert_eq!(no_such, -1, "ft_nosuchfield");
    assert_eq!(no_file, -2, "ft_fileerror");
}

/// `mediares.lng` (Windows-1251, like TC's own Russian files) names every field for TC's
/// dialogs: a field missing there would show up in English among the translated ones.
#[test]
fn test_every_field_has_a_russian_name() {
    let lng = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../pluginst/mediares.lng"
    ))
    .expect("pluginst/mediares.lng");
    assert!(!lng.starts_with(&[0xEF, 0xBB, 0xBF]), "ANSI, no UTF-8 BOM");
    let mut section = Vec::new();
    let mut in_rus = false;
    for line in lng.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(b"[") {
            in_rus = line == b"[Rus]";
        } else if in_rus && !line.starts_with(b";") && !line.is_empty() {
            let eq = line.iter().position(|&b| b == b'=').expect("key=value");
            section.push((line[..eq].to_vec(), line[eq + 1..].to_vec()));
        }
    }
    let fields: Vec<String> = (0..).map_while(field_info).map(|(n, _)| n).collect();
    let mut keys: Vec<&[u8]> = section.iter().map(|(k, _)| k.as_slice()).collect();
    keys.sort();
    let mut expected: Vec<&[u8]> = fields.iter().map(|f| f.as_bytes()).collect();
    expected.sort();
    assert_eq!(keys, expected, "one translation per field, no strays");
    let mut names: Vec<&[u8]> = section.iter().map(|(_, v)| v.as_slice()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), section.len(), "translations are unique");
    // TC rejects names with `.`, `|` or `:` ("Invalid character in Plugin field"), and
    // `[]` would clash with field references ([=plugin.Field.Unit]).
    assert!(names
        .iter()
        .all(|n| !n.is_empty() && !n.iter().any(|b| b".|:[]".contains(b))));
}

#[test]
fn fields_are_scoped_before_any_analysis_and_full_image_hashes_are_delayed() {
    use std::os::windows::ffi::OsStrExt;
    let path = std::env::temp_dir().join(format!("mediares-wdx-scope-{}.png", std::process::id()));
    mediares_core::image::RgbImage::from_pixel(240, 160, mediares_core::image::Rgb([30, 60, 90]))
        .save(&path)
        .unwrap();
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let read = |name: &str, flags| {
        let mut bytes = [0u64; 64];
        let code = unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field(name),
                0,
                bytes.as_mut_ptr().cast(),
                512,
                flags,
            )
        };
        (code, bytes)
    };
    for name in [
        "Audio_PCM_Hash",
        "Audio_Duration_Sec",
        "Video_Fingerprint",
        "Video_Dimensions",
    ] {
        assert_eq!(read(name, CONTENT_DELAYIFSLOW).0, FT_FIELDEMPTY, "{name}");
        assert_eq!(read(name, 0).0, FT_FIELDEMPTY, "{name}");
        assert!(!mediares_core::cache::get_cache().is_cached(&path));
    }
    let (code, bytes) = read("Image_Megapixels", CONTENT_DELAYIFSLOW);
    assert_eq!(code, FT_NUMERIC_FLOATING);
    assert_eq!(f64::from_bits(bytes[0]), 0.0384);
    assert!(!mediares_core::cache::get_cache().is_cached(&path));
    assert_eq!(read("Image_pHash", CONTENT_DELAYIFSLOW).0, FT_DELAYED);
    assert_eq!(read("Image_pHash", 0).0, FT_STRINGW);
    assert_eq!(read("Image_pHash", CONTENT_DELAYIFSLOW).0, FT_STRINGW);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn replay_gain_is_a_numeric_tag_and_absent_tags_are_empty() {
    use std::os::windows::ffi::OsStrExt;
    let path = std::env::temp_dir().join(format!("mediares-wdx-gain-{}.wav", std::process::id()));
    write_wav(&path, 8000, 1, 0, 1.0);
    let read = || {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut bytes = [0u64; 16];
        let code = unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field("Audio_ReplayGain_dB"),
                0,
                bytes.as_mut_ptr().cast(),
                128,
                0,
            )
        };
        (code, f64::from_bits(bytes[0]))
    };
    assert_eq!(read().0, FT_FIELDEMPTY);
    let wave = std::fs::read(&path).unwrap();
    let value = b"\0REPLAYGAIN_TRACK_GAIN\0-6.25 dB";
    let mut frame = b"TXXX".to_vec();
    frame.extend_from_slice(&(value.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(value);
    let mut tagged = b"ID3\x03\0\0".to_vec();
    let n = frame.len() as u32;
    tagged.extend_from_slice(&[
        ((n >> 21) & 127) as u8,
        ((n >> 14) & 127) as u8,
        ((n >> 7) & 127) as u8,
        (n & 127) as u8,
    ]);
    tagged.extend(frame);
    tagged.extend(wave);
    std::fs::write(&path, tagged).unwrap();
    assert_eq!(read(), (FT_NUMERIC_FLOATING, -6.25));
    assert!(!mediares_core::cache::get_cache().is_cached(&path));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn test_units_image_extra_and_summaries() {
    use std::os::windows::ffi::OsStrExt;
    let dir = std::env::temp_dir().join(format!("mediares-wdx-new-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    let units_of = |name: &str| field_info_with_units(field(name)).unwrap().2;
    assert_eq!(units_of("Image_AspectRatio"), "Ratio|Decimal");
    assert_eq!(units_of("Image_Orientation"), "Text|Short|Angle|EXIF");
    assert_eq!(units_of("Video_Orientation"), "Text|Short|Angle");
    assert_eq!(units_of("Photo_GPS"), "Decimal|DMS|DMM");

    let read_w = |path: &std::path::Path, name: &str, unit: i32| -> (i32, String, i32) {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut buf = [0u16; 256];
        let code = unsafe {
            ContentGetValueW(
                wide.as_ptr(),
                field(name),
                unit,
                buf.as_mut_ptr().cast(),
                512,
                0,
            )
        };
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let text = String::from_utf16_lossy(&buf[..end]);
        let num = i32::from_le_bytes([
            (buf[0] & 0xFF) as u8,
            (buf[0] >> 8) as u8,
            (buf[1] & 0xFF) as u8,
            (buf[1] >> 8) as u8,
        ]);
        (code, text, num)
    };

    // Build a 160x90 PNG with pHYs (300 DPI) and tEXt parameters
    let png_path = dir.join("ai.png");
    {
        let img = mediares_core::image::RgbImage::from_pixel(
            160,
            90,
            mediares_core::image::Rgb([10, 20, 30]),
        );
        img.save(&png_path).unwrap();
        let mut bytes = std::fs::read(&png_path).unwrap();
        let insert_at = bytes.len() - 12; // before IEND
        let mut extra = Vec::new();
        let chunk = |tag: &[u8; 4], body: &[u8]| {
            let mut c = Vec::new();
            c.extend_from_slice(&(body.len() as u32).to_be_bytes());
            c.extend_from_slice(tag);
            c.extend_from_slice(body);
            c.extend_from_slice(&[0; 4]);
            c
        };
        let mut phys = Vec::new();
        phys.extend_from_slice(&11811u32.to_be_bytes());
        phys.extend_from_slice(&11811u32.to_be_bytes());
        phys.push(1);
        extra.extend_from_slice(&chunk(b"pHYs", &phys));
        extra.extend_from_slice(&chunk(b"tEXt", b"parameters\0best quality, Steps: 25"));
        bytes.splice(insert_at..insert_at, extra);
        std::fs::write(&png_path, &bytes).unwrap();
    }

    assert_eq!(
        read_w(&png_path, "Image_AspectRatio", 0).1,
        "16:9"
    );
    assert_eq!(
        read_w(&png_path, "Image_AspectRatio", 1).1,
        "1.778"
    );
    assert_eq!(
        read_w(&png_path, "Image_Orientation", 0).1,
        "Landscape"
    );
    assert_eq!(read_w(&png_path, "Image_Orientation", 1).1, "H");
    assert_eq!(read_w(&png_path, "Image_Orientation", 2).1, "0");
    assert_eq!(read_w(&png_path, "Image_Orientation", 3).0, FT_FIELDEMPTY);
    let (dpi_code, _, dpi_val) = read_w(&png_path, "Image_DPI", 0);
    assert_eq!((dpi_code, dpi_val), (FT_NUMERIC_32, 300));
    assert_eq!(
        read_w(&png_path, "Image_AI_Parameters", 0).1,
        "best quality, Steps: 25"
    );

    // WAV -> Audio_Summary
    let wav_path = dir.join("tone.wav");
    write_wav(&wav_path, 44100, 2, 0, 0.5);
    let (sum_code, sum_text, _) = read_w(&wav_path, "Audio_Summary", 0);
    assert_eq!(sum_code, FT_STRINGW);
    assert!(
        sum_text.contains("PCM") && sum_text.contains("44.1 kHz") && sum_text.contains("1ch"),
        "unexpected Audio_Summary: {sum_text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
