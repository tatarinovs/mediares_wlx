//! "Сохранить как" for photos: JPEG or PNG.
//!
//! Losslessly when possible: a file already in the chosen format is copied, and a RAW saved as
//! JPEG gets its embedded preview as is, with the RAW's metadata written into it (the way the
//! camera's own JPEG would have it). Otherwise the file is decoded again at full resolution,
//! turned like on screen and encoded with the main EXIF fields.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use mediares_core::exif::{build_exif, read_exif, ExifInfo};
use mediares_core::image::codecs::jpeg::JpegEncoder;
use mediares_core::image::codecs::png::PngEncoder;
use mediares_core::image::{DynamicImage, ExtendedColorType, ImageEncoder, Rgb, RgbImage};
use mediares_core::image_decode::decode_oriented;
use mediares_core::jpeg::with_exif;
use mediares_core::probe::{probe_file_or_content, MediaType};
use mediares_core::raw_preview::extract_raw_preview;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    LoadCursorW, MessageBoxW, SetCursor, IDC_WAIT, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO,
};

use crate::file_actions::show_error;
use crate::i18n::tr;
use crate::image_cache::{DecodedImage, ViewTransform};
use crate::snapshot::{unique_path, PictureFormat as Format, JPEG_QUALITY};
use crate::state::same_path;

/// The format chosen last time; the dialog offers it again.
static LAST_PNG: AtomicBool = AtomicBool::new(false);

/// Asks for a target and saves the photo `source` (`page`: the page shown of a multi-page file),
/// transformed by `transform` like on screen (`auto_rotate`: EXIF orientation applied, as in the
/// viewer). Animation frames and ICO sheets are already transformed and are saved as displayed.
/// Returns the saved path on success.
pub unsafe fn save_as(
    owner: HWND,
    source: &Path,
    page: Option<u32>,
    transform: ViewTransform,
    auto_rotate: bool,
    displayed_image: Option<&DecodedImage>,
) -> Option<PathBuf> {
    let (target, format) = ask_target(owner, source, page)?;
    LAST_PNG.store(format == Format::Png, Ordering::Relaxed);
    if same_path(&target, source) {
        show_error(owner, tr("Cannot save over the open file."));
        return None;
    }
    let previous = LoadCursorW(None, IDC_WAIT).map(|c| SetCursor(Some(c)));
    let page = page.unwrap_or(0);
    let ok = if let Some(image) = displayed_image {
        crate::snapshot::save_picture(image, &target, format)
    } else {
        write(source, page, &target, format, transform, auto_rotate)
    };
    if let Ok(previous) = previous {
        SetCursor(Some(previous));
    }
    if !ok {
        show_error(
            owner,
            &format!("{}:\n{}", tr("Could not save"), target.display()),
        );
        return None;
    }
    Some(target)
}

/// Asks for a target and saves the album cover (`cover_bytes` if embedded, else `cover_image`).
/// Writes embedded bytes losslessly when the target format matches.
pub unsafe fn save_cover(
    owner: HWND,
    track: &Path,
    cover_bytes: Option<&[u8]>,
    cover_image: &crate::image_cache::DecodedImage,
) -> Option<PathBuf> {
    let cover_source = track.with_file_name(format!(
        "{}_cover",
        track.file_stem().unwrap_or_default().to_string_lossy()
    ));
    let (target, format) = ask_target(owner, &cover_source, None)?;
    LAST_PNG.store(format == Format::Png, Ordering::Relaxed);
    let previous = LoadCursorW(None, IDC_WAIT).map(|c| SetCursor(Some(c)));
    let ok = mediares_core::file_write::replace(&target, |out| {
        if let Some(bytes) = cover_bytes {
            let same = match format {
                Format::Jpeg => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
                Format::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            };
            if same {
                return out.write_all(bytes);
            }
        }
        let img = crate::image_cache::to_dynamic(cover_image)
            .ok_or_else(|| io::Error::other("could not read cover image"))?;
        encode(img, None, out, format)
    })
    .is_ok();
    if let Ok(previous) = previous {
        SetCursor(Some(previous));
    }
    if !ok {
        show_error(
            owner,
            &format!("{}:\n{}", tr("Could not save"), target.display()),
        );
        return None;
    }
    Some(target)
}

/// Writes into a temporary file next to `target` and only then replaces it: a failure leaves an
/// existing file the user chose to overwrite as it was.
fn write(
    source: &Path,
    page: u32,
    target: &Path,
    format: Format,
    transform: ViewTransform,
    auto_rotate: bool,
) -> bool {
    mediares_core::file_write::replace(target, |out| {
        write_to(source, page, out, format, transform, auto_rotate)
    })
    .is_ok()
}

fn write_to(
    source: &Path,
    page: u32,
    out: &mut dyn Write,
    format: Format,
    transform: ViewTransform,
    auto_rotate: bool,
) -> io::Result<()> {
    let kind = probe_file_or_content(source);
    if transform.is_identity() {
        if kind == MediaType::StandardImage && copy_matching(source, format, out)? {
            return Ok(());
        }
        if let Some(bytes) = lossless(source, kind, format) {
            return out.write_all(&bytes);
        }
    }
    let Some((img, exif)) = decode_oriented(source, kind, auto_rotate, page) else {
        return Err(io::Error::other("could not decode the source image"));
    };
    let img = transform.apply_dynamic(img);
    encode(img, exif.as_ref(), out, format)
}

/// Preserve metadata and appended data without loading the whole source into memory.
fn copy_matching(source: &Path, format: Format, out: &mut dyn Write) -> io::Result<bool> {
    let mut file = std::fs::File::open(source)?;
    let mut head = [0u8; 8];
    let read = file.read(&mut head)?;
    let same = match format {
        Format::Jpeg => head[..read].starts_with(&[0xFF, 0xD8, 0xFF]),
        Format::Png => head[..read].starts_with(b"\x89PNG\r\n\x1a\n"),
    };
    if same {
        file.seek(SeekFrom::Start(0))?;
        io::copy(&mut file, out)?;
    }
    Ok(same)
}

/// The file's own bytes, or a RAW's embedded JPEG with the RAW's metadata, when they already are
/// in the requested format.
fn lossless(source: &Path, kind: MediaType, format: Format) -> Option<Vec<u8>> {
    match (kind, format) {
        (MediaType::RawImage, Format::Jpeg) => {
            let preview = extract_raw_preview(source)?;
            let exif = without_size(read_exif(source).unwrap_or_default());
            with_exif(&preview, &build_exif(&exif, exif.orientation.unwrap_or(1)))
        }
        _ => None,
    }
}

/// The source's size does not describe the saved picture (a smaller preview, a turned one).
fn without_size(exif: ExifInfo) -> ExifInfo {
    ExifInfo {
        width: None,
        height: None,
        ..exif
    }
}

/// Pixels are already upright, so the orientation written is 1.
fn encode(
    img: DynamicImage,
    exif: Option<&ExifInfo>,
    out: &mut dyn Write,
    format: Format,
) -> io::Result<()> {
    let exif = exif.map(|e| build_exif(&without_size(e.clone()), 1));
    match format {
        Format::Png => {
            let mut encoder = PngEncoder::new(out);
            if let Some(exif) = exif {
                let _ = encoder.set_exif_metadata(exif);
            }
            img.write_with_encoder(encoder).map_err(io::Error::other)
        }
        Format::Jpeg => {
            let rgb = on_white(img);
            let mut encoder = JpegEncoder::new_with_quality(out, JPEG_QUALITY);
            if let Some(exif) = exif {
                let _ = encoder.set_exif_metadata(exif);
            }
            encoder
                .write_image(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    ExtendedColorType::Rgb8,
                )
                .map_err(io::Error::other)
        }
    }
}

/// JPEG has no transparency: blend it onto white, as image editors do.
fn on_white(img: DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.into_rgb8();
    }
    let rgba = img.into_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let blend = |c: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
        Rgb([blend(r), blend(g), blend(b)])
    })
}

/// "<name>.jpg" next to the source ("<name>_p3.jpg" for page 3 of a multi-page file), " (2)",
/// " (3)"... if taken.
fn free_name(source: &Path, page: Option<u32>, format: Format) -> PathBuf {
    let mut stem = source
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if let Some(page) = page {
        stem.push_str(&format!("_p{}", page + 1));
    }
    unique_path(source, &stem, format)
}

/// The save dialog. The format follows the typed extension, else the selected file type (whose
/// extension is then added).
unsafe fn ask_target(owner: HWND, source: &Path, page: Option<u32>) -> Option<(PathBuf, Format)> {
    let format = if LAST_PNG.load(Ordering::Relaxed) {
        Format::Png
    } else {
        Format::Jpeg
    };
    let initial = free_name(source, page, format);
    let mut file = vec![0u16; 32768];
    let name: Vec<u16> = initial
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .encode_utf16()
        .take(file.len() - 1)
        .collect();
    file[..name.len()].copy_from_slice(&name);
    let dir = HSTRING::from(source.parent().unwrap_or(Path::new("")).as_os_str());
    let title = HSTRING::from(tr("Save as"));
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: w!("JPEG (*.jpg)\0*.jpg;*.jpeg\0PNG (*.png)\0*.png\0"),
        nFilterIndex: if format == Format::Png { 2 } else { 1 },
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrInitialDir: PCWSTR(dir.as_ptr()),
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: PCWSTR::null(),
        Flags: OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if !GetSaveFileNameW(&mut ofn).as_bool() {
        return None;
    }
    let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    let path = PathBuf::from(std::ffi::OsString::from_wide(&file[..len]));
    let selected = if ofn.nFilterIndex == 2 {
        Format::Png
    } else {
        Format::Jpeg
    };
    let (path, format) = resolve_target(path, selected);
    // Confirm the actual output, including the extension we may have appended.
    if path.exists()
        && MessageBoxW(
            Some(owner),
            &HSTRING::from(format!(
                "{}\n\n{}",
                tr("Replace the existing file?"),
                path.display()
            )),
            &title,
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) != IDYES
    {
        return None;
    }
    Some((path, format))
}

fn resolve_target(path: PathBuf, selected: Format) -> (PathBuf, Format) {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => (path, Format::Png),
        "jpg" | "jpeg" => (path, Format::Jpeg),
        _ => {
            let format = selected;
            let mut name = path.into_os_string();
            name.push(".");
            name.push(format.extension());
            (PathBuf::from(name), format)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediares_core::image::RgbaImage;

    #[test]
    fn final_target_uses_typed_format_or_selected_format_before_confirmation() {
        assert_eq!(
            resolve_target("photo.backup".into(), Format::Jpeg),
            ("photo.backup.jpg".into(), Format::Jpeg)
        );
        assert_eq!(
            resolve_target("photo".into(), Format::Png),
            ("photo.png".into(), Format::Png)
        );
        assert_eq!(
            resolve_target("photo.PNG".into(), Format::Jpeg),
            ("photo.PNG".into(), Format::Png)
        );
    }

    #[test]
    fn transparency_goes_onto_white() {
        let img = RgbaImage::from_pixel(1, 1, mediares_core::image::Rgba([0, 0, 0, 0]));
        assert_eq!(on_white(img.into()).get_pixel(0, 0).0, [255, 255, 255]);
        let img = RgbaImage::from_pixel(1, 1, mediares_core::image::Rgba([10, 20, 30, 255]));
        assert_eq!(on_white(img.into()).get_pixel(0, 0).0, [10, 20, 30]);
    }

    #[test]
    fn standard_file_in_the_same_format_is_copied() {
        let dir = std::env::temp_dir().join(format!("mediares_saveas_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("a.png");
        RgbaImage::from_pixel(2, 1, mediares_core::image::Rgba([1, 2, 3, 128]))
            .save(&png)
            .unwrap();
        let original = std::fs::read(&png).unwrap();
        let mut copied = Vec::new();
        assert!(copy_matching(&png, Format::Png, &mut copied).unwrap());
        assert_eq!(copied, original);
        assert_eq!(lossless(&png, MediaType::StandardImage, Format::Jpeg), None);
        assert_eq!(
            free_name(&png, None, Format::Png).file_name().unwrap(),
            "a (2).png"
        );
        assert_eq!(
            free_name(&png, None, Format::Jpeg).file_name().unwrap(),
            "a.jpg"
        );
        assert_eq!(
            free_name(&png, Some(2), Format::Jpeg).file_name().unwrap(),
            "a_p3.jpg"
        );

        // Turned: re-encoded; the JPEG gets the pixels turned and no alpha.
        let jpg = dir.join("b.jpg");
        let rot90 = ViewTransform {
            quarter_turns: 1,
            flip_h: false,
        };
        assert!(write(&png, 0, &jpg, Format::Jpeg, rot90, true));
        let back = mediares_core::image::open(&jpg).unwrap();
        assert_eq!((back.width(), back.height()), (1, 2));
        assert!(!back.color().has_alpha());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Regression: a failed save deleted the file the user had chosen to overwrite.
    #[test]
    fn failed_save_keeps_the_existing_target() {
        let dir = std::env::temp_dir().join(format!("mediares_keep_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (broken, target) = (dir.join("broken.jpg"), dir.join("target.png"));
        std::fs::write(&broken, [0xFF, 0xD8, 0xFF, 0x00, 0x13, 0x37]).unwrap();
        std::fs::write(&target, b"precious").unwrap();

        let rot90 = ViewTransform {
            quarter_turns: 1,
            flip_h: false,
        };
        assert!(!write(&broken, 0, &target, Format::Png, rot90, true));
        assert_eq!(std::fs::read(&target).unwrap(), b"precious");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(left.len(), 2, "no temporary file left behind");

        // A successful save replaces it.
        let png = dir.join("ok.png");
        RgbaImage::from_pixel(2, 1, mediares_core::image::Rgba([1, 2, 3, 255]))
            .save(&png)
            .unwrap();
        assert!(write(&png, 0, &target, Format::Png, rot90, true));
        assert_eq!(mediares_core::image::open(&target).unwrap().width(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
