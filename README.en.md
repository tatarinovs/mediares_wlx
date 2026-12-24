# Mediares for Total Commander

[Русский](README.md) | **English**

[![Platform](https://img.shields.io/badge/Platform-Windows%20x64%20%2F%20x32-0078D6?logo=windows&logoColor=white)](https://www.microsoft.com/windows)
[![Total Commander](https://img.shields.io/badge/Total%20Commander-WLX%20%2B%20WDX-1f6feb)](https://www.ghisler.com/)
[![Release](https://img.shields.io/github/v/release/tatarinovs/mediares_wlx)](https://github.com/tatarinovs/mediares_wlx/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-stable-DE6E39?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

Mediares opens photos, video and audio with **F3**, displays metadata in Total Commander columns and helps find duplicates.

Two versions are available (for 64-bit and 32-bit Total Commander):

- **WLX + WDX** — viewer and content plugin in a single file (`mediares.wlx64` / `mediares.wlx`).
- **WDX** — metadata and duplicate search only, without the viewer (`mediares.wdx64` / `mediares.wdx`).

## Contents

- [System requirements](#system-requirements)
- [Installation](#installation)
- [Viewer](#viewer)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Metadata and columns](#metadata-and-columns)
- [Ready-made column sets](#ready-made-column-sets)
- [Duplicate search](#duplicate-search)
- [Settings](#settings)
- [Building](#building)
- [License](#license)

## System requirements

- Windows 10 (1607) or later (64-bit or 32-bit). SVG requires Windows 10 (1703) or later.
- Total Commander (64-bit or 32-bit).
- In Windows N / KN, **Media Feature Pack** is required for video and some audio formats if [libmpv](#additional-codecs-libmpv) is not used.

HEIC, AVIF and JPEG XL may require codec extensions from Microsoft Store or [libmpv](#additional-codecs-libmpv).

## Installation

1. Download an archive from [Releases](https://github.com/tatarinovs/mediares_wlx/releases/latest): `mediares-wlx-*.zip` for the viewer or `mediares-wdx-*.zip` for content features only (archives with the `-x32` suffix are for 32-bit TC).
2. Open the archive in Total Commander and confirm installation.
3. Select a media file and press **F3** to view it.

In the WLX version, content features need separate registration: open a media file with F3, press **S**, click **“Register WDX”** and restart Total Commander. After updating the plugin, also click **“Update detect string”** on the **General** tab so Total Commander opens newly supported formats and extensionless files with F3.

You can also register them manually: **Configuration → Options → Plugins → Content plugins → Configure → Add**. Select “All files” and choose the installed `mediares.wlx64` (or `mediares.wlx`).

## Viewer

The viewer (**F3** / **Ctrl+Q**) also provides thumbnails for Total Commander (photos, video frames or audio cover art) and supports Windows shortcuts (`.lnk`). Files without an extension are detected by content: images (JPEG, PNG/APNG, GIF, WebP, BMP, ICO) and, when [libmpv](#additional-codecs-libmpv) is present, video files (TC thumbnails and WDX fields are not supported for extensionless files).

### Photos

![Photo view](docs/screenshots/photo.png)

**Formats:** JPEG, PNG/APNG, GIF, WebP, BMP, ICO, TGA, HDR, TIFF, JPEG XR, DDS, PSD/PSB, SVG/SVGZ and RAW from popular cameras.

- **RAW** files use their embedded JPEG preview; **PSD/PSB** files use the saved composite image.
- All pages of multipage **TIFF** files are available.
- **HEIC/HEIF, AVIF and JPEG XL** open when the corresponding Windows codecs or [libmpv](#additional-codecs-libmpv) are available.
- **SVG/SVGZ** are supported without text, filters or masks.

Features:

- Zoom, magnifier, rotation, horizontal/vertical flip, two-photo comparison and slideshow.
- Animated GIF, APNG and animated WebP with pause, frame stepping and checkerboard transparency.
- RGB / luminance histogram overlay and pixel color picker (click copies HEX).
- File info dialog (EXIF, DPI, AI parameters, plus video and audio streams) with clipboard copy and shooting location on a map.
- Save as JPEG/PNG, copy, print and open in an external editor.
- Print multipage TIFFs: all pages or selected numbers and ranges (e.g. `1-3, 5`), with page navigation in the preview.
- Lossless JPEG rotation and metadata removal.
- Skip RAW files when a matching JPEG exists.

![Print preview](docs/screenshots/print.png)

### Video and audio

![Video playback](docs/screenshots/video.png)

**Video:** MP4, MKV, AVI, MOV, WMV, WebM, M4V, 3GP, FLV, TS, MTS, MPEG, VOB and other formats when codecs are available.

**Audio:** MP3, MP2, FLAC, WAV, OGG, M4A/M4B, AAC, AIFF, CAF, MKA, WMA, Opus and AC3. Displays tags, cover art (can be saved) and lyrics (embedded or sidecar `.lrc`/`.txt` with synced highlight).

![Audio playback](docs/screenshots/audio.png)

In the **F3** viewer, press **Ctrl+L** or select **Folder playlist** in the context menu to show or hide the side panel. The list shows files of the current type (audio, video or photos) and includes photo thumbnails (their size can be adjusted on the **Photo** tab). Double-click a row or press **Enter** on a selected row to open the file, and press **Tab** to switch focus between the viewer and the panel. You can resize the panel by dragging its border; its visibility (shown/hidden) is remembered separately for each media type (shown by default for audio). The panel also works in full screen.

![Folder playlist](docs/screenshots/audio+pl.png)

Select an item in the playlist and press **Ctrl+↑** or **Ctrl+↓** to move it, or **Del** to remove it from the queue. Edits apply to the current viewer window and leave the files on disk. The video and audio settings also let you hide the placeholder for tracks without a cover.

Features:

- Playlist from the current folder or an M3U/M3U8 file. Choose Playback mode to stop after the current file, play the list once, repeat the list, or repeat the current file. Shuffle is a separate option.
- Seeking, chapter navigation, frame stepping, video playback speed, video rotation (libmpv), audio track and subtitle selection.
- Select subtitles with **CC** on the transport bar or in the context menu. On Windows 10 and later, Media Foundation reads MKV text tracks and same-named `.srt` and `.vtt` files next to the video. The context menu also lists chapters and offers deinterlacing with libmpv.
- Video timeline previews, chapters and A–B repeat.
- Save a frame or create a contact sheet.
- Resume video from the last position.
- Gapless audio between compatible tracks and ReplayGain volume adjustment.

### Windows shortcuts (.lnk)

Pressing **F3** or **Ctrl+Q** on a Windows shortcut plays or displays its target media file. Files and shortcuts are browsed in filename order within the shortcut's folder; shortcuts are also supported in M3U/M3U8 playlists. Thumbnails come from the target file, saved rotations update the original file, and **Del** moves the shortcut itself to the Recycle Bin.

### Additional codecs: libmpv

To play video with F3 on Windows without Media Foundation, or for broader format support, place **`libmpv-2.dll`** next to the plugin or the Total Commander executable and restart Total Commander. Use the DLL that matches your Total Commander architecture (32-bit or 64-bit). The library is not included.

Download the compact x64 version for Mediares from the [releases page](https://github.com/tatarinovs/mediares_wlx/releases/latest). Other builds are available from [shinchiro releases](https://github.com/shinchiro/mpv-winbuild-cmake/releases) — archive **`mpv-dev-x86_64-<date>.7z`** — or [SourceForge](https://sourceforge.net/projects/mpv-player-windows/files/libmpv/). The `x86_64-v3` variant requires Intel Haswell / AMD Excavator or later.

## Keyboard shortcuts

### General

| Action | Keys |
|---|---|
| Next file | `PgDn`, `N`, `Space` (photos) |
| Previous file | `PgUp`, `P`, `Backspace` |
| First / last file | `Home` / `End` |
| File info | `E`, `Alt+Enter` |
| Fullscreen | `Enter`, `F`, `F11` or double-click; `Esc` — exit |
| On-screen information (OSD) | `O` |
| Settings | `S` |
| Copy image, frame or cover art | `Ctrl+C` |
| Print preview and printing | `Ctrl+P` |
| Open in editor / show in folder | `F4` / `Ctrl+Enter` |
| Move to Recycle Bin | `Del` |

### Photos

| Action | Keys / mouse |
|---|---|
| Zoom | `+` / `−`, `Ctrl+wheel` |
| 100% / fit to window | `Ctrl+1` / `Ctrl+0` (fit: also `*` and `/` on numpad) |
| 200% / 300% | `Ctrl+2` / `Ctrl+3` |
| Pan a zoomed photo | Arrow keys or drag |
| Magnifier in fit mode | Hold the left mouse button |
| TIFF pages | `←` / `→`; when zoomed — `Ctrl+PgUp` / `Ctrl+PgDn` |
| Animation pause / frames | `K` / `,` / `.` (GIF, APNG, WebP) |
| Rotate left / right | `L` / `R` |
| Flip horizontally / vertically | `H` / `V` |
| Save JPEG rotation losslessly | `Ctrl+R` |
| Keep zoom when browsing | `Z` |
| Checkerboard transparency | `T` |
| Histogram / pixel color picker | `Shift+H` / `I` (`Esc` to exit) |
| Compare two photos | `C`; press again to exit |
| Slideshow | `F5` |
| Shooting location on map | `G` |
| Save as JPEG or PNG | `Ctrl+S` |

By default, the mouse wheel browses photos and `Ctrl+wheel` zooms. You can swap this behavior in settings. In multipage TIFF files, the wheel browses pages first.

### Video and audio

| Action | Keys / mouse |
|---|---|
| Pause / play | `Space`, `K`, click video or cover art |
| Seek / jump to start (0:00) | `←` / `→` or timeline / `0`, `Shift+Home` |
| Total / remaining time | Click time counter on transport bar |
| Next / previous keyframe (±1 s in audio) | `↑` / `↓` |
| Previous / next chapter | `Shift+←` / `Shift+→` |
| Previous / next frame | `,` / `.` (forward only for MPG/MPEG/VOB) |
| Video speed / reset | `[` / `]` / `\` |
| Rotate video (libmpv) | `L` / `R` |
| Volume / mute | `+` / `−`, `Ctrl+wheel` / `M` |
| Save frame / create contact sheet | `Shift+S` / `Ctrl+Shift+S` |
| Save audio cover art | `Ctrl+S` |
| A–B repeat: start, end, disable | Press `A` in sequence |
| Next audio track / subtitle track | `B` / `V` |
| Lyrics / cover art | `Y` |

## Metadata and columns

Both versions provide fields in the **`mediares`** group for columns, tooltips, search and multi-rename.

| Type | Available information |
|---|---|
| Photos | Dimensions, aspect ratio, sharpness, camera, lens, shooting date, exposure, aperture, ISO, GPS |
| Video | Duration, dimensions, frame rate, codecs, bitrate, HDR, rotation, audio track and tags |
| Audio | Artist, title, album, year, genre, track number, duration, codec and audio properties |

Video dimensions and duration are read from metadata without decoding frames. Use `Audio_Length` for a normal audio duration column (`Audio_Duration_Sec` measures the decoded stream). For the full field list, see the [user guide](docs/readme_eng.txt).

### Ready-made column sets

Three sets for **Show → Custom columns mode → Configure custom columns → New**. Paste the lines into `Headers` and `Contents` in the set editor, or add them directly to `wincmd.ini` (in sections such as `[Columns0]`, `[Columns1]`, with `Headers0`/`Contents0`, etc.; adjust the numbers to match your sets).

`mediares` is the plugin's registered name in Total Commander (by default, its filename); if you chose another name during installation, replace the prefix. `tc.size` is a built-in Total Commander field.

**Photos** (EXIF):

```
Headers=Dimensions\nMake\nModel\nExposure\nAperture\nISO\nGPS Latitude\nGPS Longitude\nDate taken\nSize
Contents=[=mediares.Image_Dimensions]\n[=mediares.Photo_Make]\n[=mediares.Photo_Model]\n[=mediares.Photo_Exposure]\n[=mediares.Photo_FNumber]\n[=mediares.Photo_ISO]\n[=mediares.Photo_GPS_Latitude]\n[=mediares.Photo_GPS_Longitude]\n[=mediares.Photo_Date_Taken]\n[=tc.size]
```

**Audio** (tags and stream properties):

```
Headers=Artist\nTitle\nAlbum\nYear\nGenre\nTrack\nBitrate\nSample rate\nChannels\nCodec\nDuration\nSize
Contents=[=mediares.Audio_Artist]\n[=mediares.Audio_Title]\n[=mediares.Audio_Album]\n[=mediares.Audio_Year]\n[=mediares.Audio_Genre]\n[=mediares.Audio_Track]\n[=mediares.Audio_Bitrate_kbps]\n[=mediares.Audio_Sample_Rate_Hz]\n[=mediares.Audio_Channels]\n[=mediares.Audio_Codec]\n[=mediares.Audio_Length]\n[=tc.size]
```

**Video** (stream properties):

```
Headers=Title\nWidth\nHeight\nBitrate\nFrame rate\nCodec\nDuration\nSize
Contents=[=mediares.Video_Title]\n[=mediares.Video_Width]\n[=mediares.Video_Height]\n[=mediares.Video_Bitrate_kbps]\n[=mediares.Video_Frame_Rate]\n[=mediares.Video_Codec]\n[=mediares.Video_Length]\n[=tc.size]
```

## Duplicate search

In Total Commander's duplicate search, choose comparison by plugin fields and select a suitable field:

| Field | Use |
|---|---|
| `Image_pHash` | Re-saved and resized photo copies |
| `Image_dHash` | Photo copies with minor changes |
| `Image_CoarseHash` | Photos with contrast changes, slight cropping, RAW + JPEG pairs; more prone to false matches |
| `Video_Fingerprint` | Video copies and container changes without re-encoding |
| `Video_dHash_Mid` | Compare videos by a frame in the middle |
| `Audio_Fingerprint` | Audio copies with a different bitrate or codec (full scan; `< 3` s falls back to PCM hash) |
| `Audio_Fast_Fingerprint` | Fast audio fingerprint: on tracks `> 75` s, seeks to edges and three windows |
| `Audio_PCM_Hash` | Identical decoded audio, such as WAV and FLAC |
| `Audio_Artist_Title` | Match artist and title tags |

Behavior notes:

- Total Commander compares values exactly, so photo rotation, cropping, video edits or different audio mastering can change the result and leave some modified copies unmatched.
- `Audio_Fingerprint` and `Audio_PCM_Hash` read the entire file in one pass; `Audio_Fast_Fingerprint` skips the bulk of tracks longer than 75 s and decodes only short slices.
- Audio hashes and fingerprints are withheld on a decoding error or detected truncation.

**Check matches before deleting files.**

## Settings

Press **S** in the viewer or choose **“Settings...”** from the context menu. Options include language, separating browsing by media type (photo, video, audio), background, zoom, slideshow, fullscreen, playback, external editors and on-screen information (OSD).

| Photos | Video and audio |
|:---:|:---:|
| ![Settings — Photos](docs/screenshots/opt1.png) | ![Settings — Video and audio](docs/screenshots/opt2.png) |
| **Display** | **General** |
| ![Settings — Display](docs/screenshots/opt3.png) | ![Settings — General](docs/screenshots/opt4.png) |

The interface is available in Russian and English; additional translations can be added through `mediares_ui.lng`.

By default, `mediares.ini` is created next to the plugin (when the folder is writable; otherwise Total Commander's plugin settings folder is used).

### Data storage and cache

- **Video resume positions:** stored in `%LOCALAPPDATA%\mediares\mediares.sqlite3` (up to 200 recent videos), separately from the clearable metadata cache.
- **Metadata and hash cache:** EXIF, tags, stream properties, dimensions, sharpness, hashes and fingerprints are stored in `%LOCALAPPDATA%\mediares\content-cache.sqlite3`.
  - Capped at 256 MiB or ~500,000 records (oldest entries are evicted in the background).
  - Values are reread when file size, modification time or algorithm version changes.
- **Cache management:** to clear it, close all TC instances and delete `content-cache.sqlite3`. For diagnostics, set `MEDIARES_CONTENT_CACHE=off` before starting TC (or specify an absolute path on a local drive).
- **Temporary files:** PNGs of copied frames and cover art in `%TEMP%\Mediares` are cleaned up on viewer startup or another copy once at least 24 hours old; the current clipboard image and files open in other apps are kept.
- **Custom locations:** `%LOCALAPPDATA%\mediares` and `%TEMP%\Mediares` can be overridden in `mediares.ini` (environment variables such as `%COMMANDER_PATH%` and paths relative to `mediares.ini` are supported):

```ini
[Settings]
DataLocation=%COMMANDER_PATH%\Temp\
TempLocation=%COMMANDER_PATH%\Temp\
```

### Background prefetch (WDX)

- Hash, fingerprint and sharpness requests automatically prefetch neighboring files with the same extension in the current folder (subfolders are not traversed; metadata and duration are not prefetched).
- `Audio_Fingerprint` and `Audio_PCM_Hash` are computed and cached together in a single decoding pass; `Audio_Fast_Fingerprint` is computed independently. Requesting duration does not start hashing.
- The worker count is tuned automatically (ceiling is `CPU − 1`, capped at 16 for x64 and 4 for x32). You can override it and configure removable/network drives in `mediares.ini` (restart TC after editing; see the [user guide](docs/readme_eng.txt) for details):

```ini
[Settings]
PrefetchThreads=4   ; 0 disables read-ahead, 1–16 sets a fixed worker count
```

## Building

To build x64 with `build_release.bat`, add the w64devkit `bin` directory containing `dlltool.exe` and `as.exe` to `PATH`. The script installs `1.100.1-x86_64-pc-windows-gnu` via rustup if needed. The x32 build requires MSVC build tools.

```powershell
cargo test --workspace --locked  # tests for the entire workspace
.\build_release.bat              # release DLLs and installation archives in dist/
```

Internal and integration checks (requires Python 3):

```powershell
python scripts/test_content_cache.py --dll dist/mediares_wdx_only.wdx64
python scripts/test_prefetch.py --dll dist/mediares_wdx_only.wdx64
python scripts/test_content_cache.py --dll dist/mediares_wdx_only.wdx64 --viewer-dll dist/mediares.wlx64 --stress
cargo build -p mediares_combo --example lister_harness --locked
python scripts/test_save_as.py
```

### Building libmpv

To build the compact x64 DLL for Mediares, run `build_compact_mpv.bat d3d11-lto`. The profile uses MSYS2 CLANG64 and D3D11 through `gpu-next`. The archive appears in `dist/`. Other profiles:

- `build_compact_mpv.bat d3d11-lto-gcc` — GCC D3D11 variant (written to `dist/d3d11-lto-gcc/`).
- `build_compact_mpv.bat` (no arguments, `d3d11` profile) — builds with both D3D11 and OpenGL support.
- `build_compact_mpv.bat opengl-lto` — compact OpenGL-only build.

Install the CLANG64 dependencies in an MSYS2 terminal with the command below. The build also needs `make`, `diffutils`, and Git (Git for Windows works).

```bash
pacman -S --needed mingw-w64-clang-x86_64-{clang,lld,llvm-tools,cmake,meson,ninja,nasm,pkgconf,highway,brotli,dav1d,libjxl,libunibreak,fribidi,zlib}
```

## License

[MIT](LICENSE).
