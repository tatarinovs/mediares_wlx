MEDIARES — media viewer and duplicate finder for Total Commander
=================================================================

Mediares is a pair of plugins for Total Commander (64-bit and 32-bit):

  * A viewer (Lister, F3): photos, RAW, PSD, video and audio in one window.
  * A content plugin: fields for columns, search and duplicate search
    of photos, videos and music.

Which archive contains what:

  mediares-wlx-*.zip  — the viewer and the fields in one file (recommended).
  mediares-wdx-*.zip  — the fields only, no viewer.

Contents:
  1. Installation
  2. Viewing photos
  3. Playing video and audio
  4. Full screen, OSD, slideshow
  5. Fields and duplicate search
  6. Settings


1. INSTALLATION
---------------

Open the archive in Total Commander (Enter on the zip file) and confirm
the plugin installation.

For the wlx archive, connect the fields afterwards (it is the same
file, no second copy is needed):

  1. Press F3 on any photo or video; in the viewer press S (or choose
     "Settings..." in the right-click menu).
  2. Press "Register WDX" (after updating the plugin, also press "Update
     detect string" on the "General" tab to open newly supported formats
     and extensionless files).
  3. Restart Total Commander.

If the button does not work, add it manually: "Configuration →
Options → Plugins → Content plugins → Configure → Add", choose
"All files" in the file dialog and select mediares.wlx64.

The fields then appear in the "mediares" group.


2. VIEWING PHOTOS
-----------------

Formats: JPEG, PNG/APNG, GIF, WEBP, BMP, ICO, TGA, HDR, TIFF, JPEG XR (JXR),
DDS; SVG/SVGZ (Windows 10 1703+, without text, filters or masks);
HEIC/HEIF, AVIF and JPEG XL when the Microsoft Store
extensions are installed ("HEIF Image Extensions" with "HEVC Video
Extensions", "AV1 Video Extension", "JPEG XL Image Extension"); RAW
(CR2, CR3, CRW, NEF, ARW, ORF, RW2, DNG, RAF, PEF, RAW) — the preview
embedded in the file is shown; PSD/PSB.

Neighbouring photos are loaded in advance, so paging is instant.

  Next photo ............... Space, PgDn, N, mouse wheel
  Previous photo ........... PgUp, Backspace, P
                             (also the mouse side buttons)
  First / last file ........ Home / End
  Pan / page with arrows ... arrow keys: pan a zoomed-in photo, or page
                             through photos while one fits the window
  TIFF pages ............... → / ← and the mouse wheel (zoomed in:
                             Ctrl+PgDn / Ctrl+PgUp); past the last
                             page — the next file
  Animation pause / frames . K, , / . (GIF, APNG and animated WebP)
  Zoom in / out ............ + / −, Ctrl+wheel (towards the cursor)
  100% / fit to window ..... Ctrl+1 / Ctrl+0 (fit: also * and / on the
                             numeric keypad)
  200% / 300% .............. Ctrl+2 / Ctrl+3
  Loupe .................... hold the left mouse button on the photo
  Rotate left / right ...... L / R (on screen only, the file is untouched)
  Flip horiz. / vert. ...... H / V (on screen only, the file is untouched)
  Save rotation to JPEG .... Ctrl+R (no re-encoding)
  Keep the zoom ............ Z (the next photo at the same zoom and spot)
  Checkerboard background .. T (for transparent areas)
  Histogram ................ Shift+H (RGB + luminance overlay)
  Color picker ............. I (click copies #RRGGBB, Esc to exit)
  Compare with this photo .. C (two photos side by side, shared zoom)
  Full screen .............. Enter, F, F11, double click; Esc to leave
  Info line (OSD) .......... O
  Slideshow ................ F5
  File info ................ E, Alt+Enter (EXIF/DPI/AI for photos, video & audio specs)
  Where it was taken ....... G (OpenStreetMap; photos with GPS)
  Copy image ............... Ctrl+C
  Save as .................. Ctrl+S
  Print with preview ....... Ctrl+P
  Open in editor ........... F4
  Show in folder ........... Ctrl+Enter
  Move to Recycle Bin ...... Del
  Settings ................. S

The right-click menu also has "Set as desktop background".

Print with preview (Ctrl+P) — for photos and multipage TIFFs:
prints all pages or selected numbers and ranges (e.g. 1-3, 5),
with page navigation in the preview, printer selection, orientation
and margins.

Save as (Ctrl+S) saves the photo as JPEG or PNG. Without quality loss
where possible: a file already in that format is simply copied, and
a RAW is saved to JPEG as is, with all shooting details (date, camera,
lens, exposure, GPS). If the photo was rotated or flipped with
L / R / H / V, the new file is saved transformed.

Save rotation (Ctrl+R) writes the turn made with L / R into the JPEG
file itself: only the EXIF orientation tag changes, the image is not
re-encoded.

The File info window (E) has a "Copy" button, and for photos also
"Open on map" and "Clear EXIF"; the latter removes camera details,
dates, GPS, XMP and comments from a JPEG, keeping orientation and size
without re-encoding. For video and audio it shows codecs, streams and
tags.

Copy (Ctrl+C): the image can be pasted both into an editor and into
a folder as a file.

Shooting RAW+JPEG, RAW files that have a JPEG of the same name can be
skipped (a setting), so each shot comes up once.

Open in editor (F4) uses the program Windows has for editing this file
type. You can choose your own program in the settings.

Windows shortcuts (.lnk): press F3 or Ctrl+Q on a shortcut to view
its target media file. Files and shortcuts are browsed in filename
order in the shortcut's folder (shortcuts to external network shares
are skipped during folder scan). M3U and M3U8 playlists can also
contain shortcuts. Thumbnails come from the target. Del moves the
shortcut to the Recycle Bin, while saving a rotation updates the
original file.

Files without an extension are detected by content: images (JPEG,
PNG/APNG, GIF, WebP, BMP, ICO) and — when libmpv-2.dll is present —
video files open in the viewer (TC thumbnails and WDX fields are not
supported for extensionless files).


Temporary PNGs in %TEMP%\Mediares are cleaned up on viewer startup
or another copy, once at least 24 hours old. The current file
clipboard and files opened by other applications are kept.

3. PLAYING VIDEO AND AUDIO
--------------------------

Video: MP4, MKV, AVI, MOV, WMV, WEBM, M4V, 3GP, FLV, TS, MTS, MPG, VOB
and more — whatever the Windows codecs can play.

Audio: MP3, FLAC, WAV, OGG, M4A, AAC, AIFF, WMA, Opus, AC3 and more.
Album art, title, artist, album and year are shown.

On Windows without Media Foundation, install libmpv to play video with F3.
Match the DLL architecture to Total Commander (32-bit or 64-bit).

For 64-bit Total Commander, put a 64-bit libmpv-2.dll (a full build, e.g. by
shinchiro or zhongfly) next to the plugin (mediares.wlx64) or next to
totalcmd64.exe and restart Total Commander: video then plays through
libmpv, with its own codecs, whatever the Windows codecs are. It adds
video such as M2TS, RM/RMVB, OGV, DIVX, F4V, MXF, audio such as APE,
WavPack, DSD (DSF, DFF), TTA, Musepack, TAK, DTS, AMR, tracker music
(MOD, XM, IT, S3M), and opens HEIC, AVIF and JPEG XL photos without the
Microsoft Store extensions. The plugin's fields cover these formats too
when the fields are connected from mediares.wlx64.

Where to get it: the mpv-dev-x86_64-<date>.7z archive (not
"mpv-x86_64", that is the player without the library) holds
libmpv-2.dll:
  https://github.com/shinchiro/mpv-winbuild-cmake/releases
  https://sourceforge.net/projects/mpv-player-windows/files/libmpv/
The x86_64-v3 variant is faster but needs a CPU no older than Intel
Haswell / AMD Excavator; if unsure, take x86_64.

The files of the folder (or of an opened .m3u playlist) play one after
another. The Repeat submenu and shuffle are in the right-click menu and
in the settings. Choose a subtitle track using CC on the transport bar or
Subtitles in the context menu. On Windows 10 and later, Media Foundation
reads MKV text tracks and same-named .srt and .vtt files next to the video.
The context menu also offers chapters and libmpv deinterlacing.

  Play / pause ............. Space, K, click on the video
  Loupe while paused ....... hold the left mouse button on the video
  Seek ±5 seconds .......... ← / →, click on the progress bar
  Seek to start (0:00) ..... 0, Shift+Home (first / last file — Home / End)
  Total / remaining time ... click on the time counter on the bar
  Next / previous key frame  ↑ / ↓ (audio: ±1 second)
  Previous / next chapter .. Shift+← / Shift+→
  Previous / next frame .... , / .
  Slower / faster .......... [ / ]  (normal speed — \)
  Rotate video (libmpv) .... L / R
  Volume ................... + / −, wheel over the bar, Ctrl+wheel
  Mute ..................... M
  Next / previous file ..... N / P, PgDn / PgUp, Backspace
  Full screen .............. Enter, F, F11, double click; Esc to leave
  Save frame ............... Shift+S (next to the video; PNG or JPEG —
                             chosen in the settings)
  Contact sheet ............ Ctrl+Shift+S (a grid of frames in one
                             picture; 4x4, set in the settings)
  A-B loop ................. A (start, end, off)
  Audio track .............. B (next one)
  Subtitles ................ CC or V (next subtitle track)
  Lyrics ................... Y (embedded or sidecar .lrc/.txt, synced LRC)
  Save cover as ............ Ctrl+S (audio, when cover art is present)
  File info ................ E, Alt+Enter (video, audio streams and tags)
  Copy frame / album art ... Ctrl+C
  Open in editor ........... F4
  Show in folder ........... Ctrl+Enter
  Move to Recycle Bin ...... Del

Videos longer than 5 minutes (the threshold is a setting) resume where
they were closed.

Hovering over the video's progress bar shows the frame of that spot and
the chapter title; chapters show as gaps in the bar.

The tracks of a folder play on without gaps. Loudness can follow the
ReplayGain tags (a setting).

Folder playlist (Ctrl+L or context menu): a side panel listing files of
the current type (audio, video, or photos with thumbnails). Double-click
or Enter opens a file; Tab switches focus between the viewer and the
panel. You can resize the panel by dragging its border; visibility
(shown/hidden) is remembered separately for each media type (shown by
default for audio). In the audio playlist, Ctrl+↑ and Ctrl+↓ reorder
tracks and Del removes them from the queue (files on disk are untouched).
The panel also works in full screen.


4. FULL SCREEN, OSD, SLIDESHOW
------------------------------

Full screen fills the whole monitor; the cursor hides when the mouse
does not move. Videos get the control bar over the picture, photos get
⏮ ⏯ ⏭ buttons at the bottom. The panels can hide and reappear when the
mouse approaches the bottom edge of the screen (a setting). Near the
top edge a ✕ button shows up in the right corner: it closes the Lister.

The OSD is an info line over the photo or video: file name, size,
position in the folder, zoom, for videos the time. What it shows is set
by a template in the settings ("Photos..." and "Videos..." buttons);
"Add field..." inserts a field such as the camera, exposure, ISO or
the video codec.

The slideshow (F5) shows the photos of the folder in a loop, skipping
videos and music. The interval is set in the settings.


5. FIELDS AND DUPLICATE SEARCH
------------------------------

The plugin's fields can be shown in panel columns and used in file
search (Alt+F7) and in multi-rename (Ctrl+M). They are in the
"mediares" group.

Hashes, sharpness, uncached EXIF and stream properties are read in the
background. Header-only image dimensions and RAM-cached metadata remain
available immediately. Video dimensions and duration need no frame analysis.
Audio_Duration_Sec measures the decoded stream; Audio_Length uses metadata.
Audio hashes are withheld on decoding errors or detected truncation.

Image hashes, video/audio fingerprints, PCM hashes, sharpness and metadata survive
Total Commander restarts in a local SQLite database:
  %LOCALAPPDATA%\mediares\content-cache.sqlite3

Metadata includes EXIF, audio/video tags, stream properties, image
dimensions and pixel format, and the TIFF page list. Data is saved on
demand; cover images and lyrics are excluded. A change in file size, modification
time or algorithm version triggers a fresh read. Renamed files are also
read again. Content changes preserving both size and time cannot be detected.

Caching is enabled by default. The main database is limited to 256 MiB.
Background maintenance removes the oldest records to keep the count
around 500,000. Adjacent -wal and -shm files may appear.
If the database is unavailable, corrupt or busy, the
plugin reads the source file. To clear it, close all TC instances and
delete the database. To disable it, set MEDIARES_CONTENT_CACHE=off before
starting TC; an absolute database path on a local drive can be used
instead of off. Media files themselves may reside on a network drive.


Hash, fingerprint and sharpness requests in columns or duplicate search also
prepare the requested family for nearby files in the current folder.
Metadata and duration are read and cached only when TC requests them, without
prefetching neighboring files. Prefetch starts with up to four tasks within the available pool and adjusts concurrency based
on analysis throughput and TC request latency. Measurements carry over between
folders on the same drive when the analysis type and extension match.
The ceiling is the available logical CPU count minus one, capped at 16.
Media types have no separate limits; short scans may not provide enough samples.
Read-ahead is limited to 32 directory entries per family, replenished by further TC requests; no subfolder traversal.
If needed, set the worker count manually in mediares.ini:

[Settings]
PrefetchThreads=4
PrefetchRemote=0
PrefetchRemovable=1

0 disables read-ahead; 1–16 select the worker count (also limited by CPUs;
capped at 4 in the 32-bit build).
PrefetchRemote=0 (default) disables read-ahead on network drives and UNC paths
(1 allows it with 1 thread).
PrefetchRemovable=1 (default) allows single-thread read-ahead on removable
drives (0 disables it).
Without the key, the thread count is determined automatically. Restart TC after
editing. An existing INI beside the DLL takes priority; otherwise mediares.ini
in TC's settings directory is used. Saving through the GUI preserves this key.
Audio_Fingerprint and Audio_PCM_Hash are computed, cached and prefetched
together in a single decoding pass; Audio_Fast_Fingerprint is computed and
prefetched independently. Duration reuses an existing full analysis or counts
decoded frames without hashing.

Read-ahead selects neighbors with the same extension, ignoring case.
Different extensions have separate queues; TC does not expose its search mask.

5.1. Finding duplicates

Total Commander can find duplicates by a plugin field: in file search
(Alt+F7), on the "Advanced" tab, turn on duplicate search and choose one
of the fields below. Files count as duplicates only when the field
values are exactly equal.

Photos:

  Image_pHash       The best choice in most cases. Finds re-saved and
                    downscaled copies (from messengers, clouds, after
                    resizing). Different photos almost never match.
  Image_dHash       Similar to pHash, a little less likely to find
                    heavily compressed or downscaled copies.
  Image_CoarseHash  The most lenient: also finds copies with changed
                    contrast, slightly cropped ones, and a RAW + JPEG
                    pair of the same shot. Sometimes groups neighbouring
                    near-identical shots of a burst — check the results
                    by eye.

  No field finds a copy that is rotated, mirrored or noticeably
  cropped.

  How often a copy is found (measured on real photos):

    Change in the copy            dHash   pHash   CoarseHash
    JPEG re-saved                  ~90%   ~100%      ~90%
    Strong JPEG compression        ~70%    ~90%      ~80%
    Half size                      ~90%    ~90%     ~100%
    Contrast changed               ~30%    ~30%      ~50%
    Edges cropped by 2%            ~10%      0%      ~30%
    Rotated, mirrored                 0%      0%         0%
    RAW and JPEG of one shot       ~40%    ~50%      ~70%
    Neighbouring burst shots (error)  0%      0%       ~3%

Video:

  Video_Fingerprint  Exact copies and the same movie moved into another
                     container without re-encoding (e.g. MKV ↔ MP4).
                     Uses the duration and three frames.
  Video_dHash_Mid    Less strict: compares only the middle frame.

  Re-encoded video (another quality, another codec) is usually
  not found.

Music:

  Audio_Fingerprint      The same recording in different formats and
                         quality: MP3 ↔ FLAC, another bitrate, mono, another
                         volume. Recordings shorter than 3 s fall back to
                         PCM hash. A different master, a live version or
                         a trimmed recording will not match.
  Audio_Fast_Fingerprint Fast spectral fingerprint: for tracks longer than
                         75 s, seeks to edges and three 12 s windows instead
                         of decoding the entire file.
  Audio_PCM_Hash         The same sound with other tags or in another
                         container (a re-tagged MP3, WAV ↔ FLAC).
  Audio_Artist_Title     "artist - title" from the tags, ignoring case
                         and punctuation.

Sizes, aspect ratio and duration (see below) are useful for a rough
first pass.


5.2. All fields

Duplicate detection fields (hashes and fingerprints) are described in section 5.1:
  Image_dHash, Image_pHash, Image_CoarseHash
  Video_Fingerprint, Video_dHash_Mid
  Audio_Fingerprint, Audio_Fast_Fingerprint, Audio_PCM_Hash, Audio_Artist_Title

General:
  Media_Type            File type: Image, Video or Audio
  Plugin_Version        Plugin version

Photos:
  Image_Width, Image_Height      Width and height in pixels
  Image_Megapixels               Pixel count in millions (width x height / 1000000)
  Image_Dimensions               Size as text: 6000x4000
  Image_AspectRatio              Aspect ratio (Ratio 3:2, 16:9 | Decimal 1.500)
  Image_Orientation              Orientation (Text: Landscape/Portrait/Square | Short: H/V/S | Angle | EXIF)
  Image_Bit_Depth                Bits per channel: 8, 16 for 16-bit PNG/TIFF, 10-12 for HDR HEIC/AVIF
  Image_Bits_Per_Pixel           Bits per pixel: e.g. 24 for RGB, 8 for indexed PNG/GIF
  Image_Compression              Compression method when identifiable (LZW, ZIP/Deflate, JPEG)
  Image_Has_Alpha                Whether there is an alpha channel (PNG, WebP, TIFF...)
  Image_Is_Animated              Whether the image is animated (GIF, APNG, WebP)
  Image_Pages                    Number of pages / frames (multipage TIFF or animation)
  Image_Sharpness                Shot sharpness (Laplacian variance): sorting by it finds
                                 blurred and out-of-focus shots of one session (delayed)
  Image_DPI                      Print resolution, DPI (from EXIF, JFIF, PNG pHYs, or BMP)
  Image_JPEG_Quality             Estimated JPEG compression quality (1-100) from DQT quantization tables
  Image_AI_Parameters            AI generation parameters (PNG text or JPEG UserComment/COM).
                                 Otherwise shows the AI source declared by embedded C2PA (signature not checked).
  Photo_Make, Photo_Model        Camera make and model
  Photo_Lens                     Lens
  Photo_Date_Taken               Date and time taken
  Photo_Exposure                 Exposure time: 1/250
  Photo_FNumber                  Aperture: 2.8
  Photo_ISO                      ISO sensitivity
  Photo_Focal_Length_mm          Focal length, mm
  Photo_Focal_Length_35mm        35 mm equivalent focal length
  Photo_Flash                    Whether the flash fired
  Photo_Orientation              Orientation (code 1–8)
  Photo_Software                 Program that saved the file
  Photo_GPS_Latitude             Latitude in degrees
  Photo_GPS_Longitude            Longitude in degrees
  Photo_GPS                      Formatted coordinates (Decimal | DMS | DMM)
  Photo_Has_GPS                  Whether there are coordinates

Video:
  Video_Duration_Sec             Duration in seconds
  Video_Length                   Duration h:mm:ss
  Video_Width, Video_Height      Frame width and height
  Video_Dimensions               Size as text: 1920x1080
  Video_Orientation              Orientation (Text: Landscape/Portrait/Square | Short: H/V/S | Angle)
  Video_Frame_Rate               Frames per second
  Video_Codec                    Video codec: H.264, HEVC, AV1...
  Video_Container                Container format: MP4, Matroska, WebM, AVI, MOV...
  Video_HDR                      Dynamic range: HDR10 (PQ), HLG or SDR
  Video_Rotation                 Clockwise turn applied on playback (phone videos): 0, 90...
  Video_Bitrate_kbps             Total file bitrate, kbps
  Video_Stream_Bitrate_kbps      Video stream bitrate, kbps
  Video_Audio_Codec              Audio codec: AAC, AC-3...
  Video_Audio_Bitrate_kbps       Audio stream bitrate, kbps
  Video_Audio_Channels           Number of audio channels
  Video_Audio_Sample_Rate_Hz     Audio sample rate, Hz
  Video_Audio_Streams            Number of audio tracks
  Video_Audio_Lang               Language of the first audio track
  Video_Subtitle_Streams         Number of subtitle tracks
  Video_Subtitle_Lang            Languages of subtitle tracks
  Video_Summary                  One-line summary of video and audio streams
  Video_Title                    Title
  Video_Artist, Video_Director   Artist, director
  Video_Date, Video_Year         Date and year
  Video_Genre                    Genre
  Video_Comment                  Comment or description

Music:
  Audio_Duration_Sec             Duration in seconds
  Audio_Length                   Duration h:mm:ss
  Audio_Artist, Audio_Title      Artist, title
  Audio_Album                    Album
  Audio_Album_Artist             Album artist
  Audio_Composer                 Composer
  Audio_Genre                    Genre
  Audio_Year                     Year
  Audio_Track, Audio_Track_Total Track number and total tracks
  Audio_Disc, Audio_Disc_Total   Disc number and total discs
  Audio_Comment                  Comment
  Audio_Has_Cover                Whether there is album art
  Audio_Has_Lyrics               Whether tags contain lyrics
  Audio_ReplayGain_dB            Track ReplayGain, dB; empty when absent
  Audio_Codec                    Format: MP3, FLAC, AAC...
  Audio_Lossless                 Lossless (FLAC, WAV, ALAC...)
  Audio_Bitrate_kbps             Bitrate, kbps
  Audio_Sample_Rate_Hz           Sample rate, Hz
  Audio_Channels                 Number of channels
  Audio_Bit_Depth                Bit depth
  Audio_Summary                  One-line summary of audio stream properties


6. SETTINGS
-----------

Open any file in the viewer (F3) and press S or choose "Settings..." in
the right-click menu. You can set:

  * the language (English, Russian or one added in mediares_ui.lng,
    see below): until you choose one, Total Commander's language is
    used, or English if there is no translation for it;
  * separating browsing by media type (photos, videos, or audio only);
  * starting in full screen;
  * auto-rotating photos by the camera data;
  * the loupe zoom, the background color around photos;
  * "Don't enlarge small images";
  * "Smooth enlarged images": enlarged photos and album art look smooth
    instead of made of square pixels (zooming in beyond 400% shows the 
    pixels as they are);
  * keeping the zoom on the next photo, skipping RAW files that have a
    JPEG twin;
  * playlist thumbnail size for photos;
  * the mouse wheel: paging or zooming photos;
  * confirmation before moving to the Recycle Bin;
  * the OSD: where to show it, font size and family, color and contents;
  * full screen: buttons and panels over the picture, hiding them;
  * the slideshow interval;
  * auto-advance to the next file, repeat, shuffle;
  * resuming videos where they stopped, and how long they must be;
  * the frame preview over the progress bar, ReplayGain loudness;
  * showing a placeholder when an audio track has no album cover;
  * the arrow-key seek step;
  * the format of saved frames (PNG or JPEG) and the contact sheet grid;
  * programs for "Open in editor" — separately for photos, video
    and audio;
  * connecting the fields ("Register WDX" button) and updating the
    detect string ("Update detect string" button).

By default, mediares.ini is created next to the plugin file itself (when
its folder is writable; otherwise Total Commander's plugin settings
folder is used).
Video resume positions are stored in mediares.sqlite3 (up to 200 videos),
separately from the disposable content cache.
The history database, wallpaper image and libmpv shader cache belong
to the particular computer and are kept in %LOCALAPPDATA%\mediares;
temporary clipboard exports are kept in %TEMP%\Mediares. Both locations
can be overridden in mediares.ini (environment variables such as
%COMMANDER_PATH% and relative paths are supported):
  [Settings]
  DataLocation=%COMMANDER_PATH%\Temp\
  TempLocation=%COMMANDER_PATH%\Temp\

The interface translations are built into the plugin; a sample comes
in the archive as mediares_ui.lng (UTF-8). Put this file next to the
plugin and its strings replace the built-in ones: this is how to fix a
translation or add a language. A language section is named after the
Total Commander language file: wcmd_rus.lng -> [Rus], wcmd_deu.lng ->
[Deu]. The key is the English text, the value is the translation; keep
{name} placeholders as they are. A new language appears in the
settings list and is used automatically when Total Commander runs in
that language; English is used when there is no match. Restart Total
Commander after editing the file.

mediares.lng holds Russian field names for Total Commander's dialogs;
it does not affect other languages.
