//! Per-HWND viewer state for a Total Commander Lister instance.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use mediares_core::image_decode::{header_looks_decodable, may_have_pages};
use mediares_core::probe::{probe_file, probe_file_or_content, MediaGroup, MediaType};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow, DEVMODEW, ENUM_CURRENT_SETTINGS,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer, WM_APP};

use crate::config::{FolderPlaylistVisibility, ViewerConfig};
use crate::gdi::Font;
use crate::i18n;
use crate::image_cache::{self, DecodeOptions, DecodedImage, Request, Ticket, ViewTransform};
use crate::media_view::MediaView;
use crate::overlay::Fullscreen;
use crate::playlist::{self, EndAction, PlaybackMode};
use crate::shortcut::MediaEntry;

pub const IMAGE_LOADING_TIMER_ID: usize = 0x4D58;
const IMAGE_LOADING_DELAY_MS: u32 = 200;
pub const TOAST_TIMER_ID: usize = 0x4D5A;
const TOAST_MS: u32 = 1800;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoomMode {
    Fit,
    Custom(f32),
}

/// Pan in progress: cursor position and image offset at the moment the button was pressed.
#[derive(Clone, Copy)]
pub struct Drag {
    pub start: (i32, i32),
    pub start_offset: (f32, f32),
}

/// Loupe (magnifier while the left button is held): the view to restore on release.
#[derive(Clone, Copy)]
pub struct Loupe {
    pub saved_zoom: ZoomMode,
    pub saved_offset: (f32, f32),
    /// Where the button went down (view coordinates) and the magnified offset shown there.
    pub press: (f32, f32),
    pub press_offset: (f32, f32),
}

pub struct ViewerState {
    defer_initial_video: bool,
    pub hwnd: HWND,
    /// The Lister window that hosts the viewer.
    pub lister: HWND,
    pub file_path: PathBuf,
    pub file_size: u64,
    /// The photo on screen, usually fitted to the screen (see [`DecodedImage::full`]).
    pub image: Option<Arc<DecodedImage>>,
    /// The photo being decoded in the background (then `image` is `None`).
    pub pending: Option<Ticket>,
    loading_deadline: Option<Instant>,
    /// The whole picture of `image` when that is a fitted copy, as decoded (not turned).
    whole_upright: Option<Arc<DecodedImage>>,
    /// `whole_upright` turned like `image`, made when first needed (see [`Self::whole_turned`]):
    /// turning 36 MP takes about 0.1 s, too long for every R / L press.
    whole: Option<Arc<DecodedImage>>,
    /// The whole picture being decoded in the background.
    whole_pending: Option<Ticket>,
    /// The last photo shown, drawn while `pending` so switching doesn't flash an empty window.
    pub previous: Option<Arc<DecodedImage>>,
    /// The current photo could not be decoded.
    pub load_failed: bool,
    /// Page of a multi-page file shown, from 0.
    pub page: u32,
    /// Pages of the file (1 until a page of it is decoded).
    pub pages: u32,
    /// Whether `pages` is known: a TIFF's count comes with its first decoded page.
    pages_known: bool,
    /// View-only rotation and flip made with R / L / H / V (the file is untouched).
    pub transform: ViewTransform,
    /// Short-lived status message shown over a photo.
    pub toast: Option<String>,
    /// Show RGB/luma histogram overlay on photos.
    pub show_histogram: bool,
    /// Cached histogram for the current photo's `DecodedImage::id`.
    pub histogram: Option<crate::histogram::Histogram>,
    /// Interactive pixel color picker mode on photos.
    pub color_picker: bool,
    /// Last client cursor position while `color_picker` is active.
    pub picker_cursor: Option<(i32, i32)>,
    /// Present while a video or audio file is shown (then `image` is `None`).
    pub media: Option<MediaView>,
    /// Background frame playback for an animated GIF or APNG.
    animation: Option<crate::gif_anim::GifAnimation>,
    pub zoom: ZoomMode,
    /// Top-left corner of the image in client coordinates (Custom zoom only).
    pub offset: (f32, f32),
    pub drag: Option<Drag>,
    pub loupe: Option<Loupe>,
    /// Part of a wheel notch turned so far (touchpads send fractions; see `WM_MOUSEWHEEL`).
    pub wheel_rest: i32,
    /// The zoomed-in view to give the photo being decoded ([`ViewerConfig::keep_zoom`]).
    kept_view: Option<crate::image_view::KeptView>,
    /// The photo the one on screen is compared with, side by side.
    pub compare: Option<Compare>,
    /// The files navigated through: the folder's viewable files, or an M3U playlist's entries.
    pub dir_files: Vec<MediaEntry>,
    pub dir_revision: usize,
    pub folder_playlist: crate::window::folder_playlist::Panel,
    playlist_visibility: FolderPlaylistVisibility,
    pub standalone: bool,
    folder_playback_ended: bool,
    pub current_idx: usize,
    /// Direction of the last move through the list (prefetching looks further that way).
    forward: bool,
    /// The M3U file `dir_files` came from.
    pub playlist: Option<PathBuf>,
    playlist_scan: Option<PlaylistScan>,
    /// The file decoded ahead to follow the current one (gapless), as picked by the queue.
    preloaded: Option<usize>,
    /// Finished entries in the current shuffled pass of "Play list once".
    shuffle_played: HashSet<usize>,
    /// The folder being listed in the background; `dir_files` holds just the file meanwhile.
    scan: Option<Arc<DirScan>>,
    probe_extensionless: bool,
    /// Monitor rectangle while fullscreen; the window is pinned to it.
    pub fullscreen: Option<RECT>,
    /// Fullscreen extras (floating panel, idle cursor); present while fullscreen.
    pub overlay: Option<Fullscreen>,
    /// Photos advance on a timer.
    pub slideshow: bool,
    pub config: ViewerConfig,
    /// Last TC show flags (`LCP_*`), to detect which option a `LC_NEWPARAMS` toggled.
    pub show_flags: i32,
    /// Lazily created OSD font and the DPI it was made for; dropped whenever the config changes.
    pub osd_font: Option<(i32, Font)>,
    /// Lazily created photo status bar font and the DPI it was made for.
    pub status_font: Option<(i32, Font)>,
    /// Cached Total Commander dark mode flag (follows TC's `DarkMode` setting).
    pub dark_mode: bool,
    /// Keeps the image cache while this window lives.
    _cache_hold: image_cache::ViewerHold,
}

enum Prepared {
    Media(Box<MediaView>),
    Image(Request),
}

impl ViewerState {
    /// Loads `entry` into the viewer window `hwnd`; `None` if it cannot be displayed.
    pub fn new(
        hwnd: HWND,
        lister: HWND,
        entry: MediaEntry,
        config: ViewerConfig,
        start_fullscreen: bool,
        standalone: bool,
    ) -> Option<Self> {
        i18n::set(config.language.resolve());
        let mut state = Self {
            defer_initial_video: start_fullscreen,
            hwnd,
            lister,
            file_path: PathBuf::new(),
            file_size: 0,
            image: None,
            pending: None,
            loading_deadline: None,
            whole_upright: None,
            whole: None,
            whole_pending: None,
            previous: None,
            load_failed: false,
            page: 0,
            pages: 1,
            pages_known: true,
            transform: ViewTransform::default(),
            toast: None,
            show_histogram: false,
            histogram: None,
            color_picker: false,
            picker_cursor: None,
            media: None,
            animation: None,
            zoom: ZoomMode::Fit,
            offset: (0.0, 0.0),
            drag: None,
            loupe: None,
            wheel_rest: 0,
            kept_view: None,
            compare: None,
            dir_files: Vec::new(),
            dir_revision: 0,
            folder_playlist: Default::default(),
            playlist_visibility: FolderPlaylistVisibility::load(),
            standalone,
            folder_playback_ended: false,
            current_idx: 0,
            forward: true,
            playlist: None,
            playlist_scan: None,
            preloaded: None,
            shuffle_played: HashSet::new(),
            scan: None,
            probe_extensionless: false,
            fullscreen: None,
            overlay: None,
            slideshow: false,
            config,
            show_flags: 0,
            osd_font: None,
            status_font: None,
            dark_mode: crate::dialog::tc_dark_mode(),
            _cache_hold: image_cache::ViewerHold::new(),
        };
        let opened = state.set_entry(entry);
        state.defer_initial_video = false;
        opened.then_some(state)
    }

    /// Switches to `path`, resetting the view. Returns whether it could be displayed. An M3U
    /// playlist replaces the file list with its entries and shows the first one.
    pub fn set_file(&mut self, path: &Path) -> bool {
        let Some(entry) = MediaEntry::resolve_viewer(path.to_path_buf()) else {
            return false;
        };
        self.set_entry(entry)
    }

    fn set_entry(&mut self, entry: MediaEntry) -> bool {
        if entry.kind == MediaType::Unsupported {
            return false;
        }
        if entry.kind == MediaType::Playlist {
            return self.open_playlist(entry);
        }
        let path = entry.source().to_path_buf();
        let probe_extensionless = path.extension().is_none() || entry.target.extension().is_none();
        self.playlist_scan = None;
        let left_playlist = self.playlist.take().is_some();
        if left_playlist {
            self.dir_files.clear();
        }
        match self
            .dir_files
            .iter()
            .position(|e| same_path(e.source(), &path))
        {
            Some(pos) => {
                let changed = left_playlist
                    || self.dir_files[pos].target != entry.target
                    || self.dir_files[pos].kind != entry.kind;
                self.dir_files[pos] = entry;
                self.current_idx = pos;
                self.probe_extensionless |= probe_extensionless;
                if changed {
                    self.dir_revision = self.dir_revision.wrapping_add(1);
                }
            }
            None => {
                self.dir_revision = self.dir_revision.wrapping_add(1);
                self.probe_extensionless = probe_extensionless;
                // The file is shown first; the folder (thousands of files, maybe on a network
                // drive) is listed meanwhile.
                (self.dir_files, self.current_idx) = (vec![entry], 0);
                // Stepping on while the folder is still being listed: that listing will have the
                // new file too, so it is not started over (one full listing per keypress on a
                // slow share otherwise).
                let skip = self.config.skip_raw_twins;
                if !self
                    .scan
                    .as_ref()
                    .is_some_and(|s| s.covers(&path, skip, probe_extensionless))
                {
                    self.scan = Some(DirScan::start(&path, skip, probe_extensionless, self.hwnd));
                }
            }
        }
        self.go_to(self.current_idx)
    }

    fn open_playlist(&mut self, playlist_file: MediaEntry) -> bool {
        const MAX_INITIAL_OPENS: usize = 32;
        let paths = playlist::read_m3u(&playlist_file.target);
        let has_shortcuts = paths.iter().any(|path| crate::shortcut::is_shortcut(path));
        let mut paths = paths.into_iter().filter(|path| {
            crate::shortcut::is_shortcut(path)
                || matches!(probe_file(path), kind if kind.is_image_kind() || kind.is_playable())
        }).peekable();
        let mut allowed = crate::shortcut::same_origin_filter(&playlist_file.target);
        let mut entries = Vec::new();
        let initial = paths.by_ref().take(MAX_INITIAL_OPENS).find_map(|path| {
            let entry = playlist::resolve_entry(path, &mut allowed)?;
            let prepared = self.prepare_playlist_entry(&entry, false);
            entries.push(entry);
            prepared
        });
        let initial_idx = entries.len().saturating_sub(1);
        let searching = matches!(initial, None | Some(Prepared::Image(Request::Pending(_))));
        let scan = if paths.peek().is_none() {
            None
        } else if !searching && !has_shortcuts {
            // Direct paths need no resolution I/O, so the full queue is available immediately.
            entries.extend(paths.filter_map(|path| playlist::resolve_entry(path, &mut allowed)));
            None
        } else {
            scan_playlist_tail(
                paths.collect(),
                playlist_file.target.clone(),
                self.hwnd,
                searching,
            )
        };
        if initial.is_none() && scan.is_none() {
            return false;
        }
        self.dir_revision = self.dir_revision.wrapping_add(1);
        self.dir_files = entries;
        self.shuffle_played.clear();
        self.playlist = Some(playlist_file.source().to_path_buf());
        self.playlist_scan = scan;
        self.scan = None;
        self.compare = None;
        if let Some(prepared) = initial {
            // Any direct entries added above follow the one just prepared.
            return self.show_playlist_entry(initial_idx, prepared);
        }
        self.file_path = playlist_file.target;
        self.current_idx = 0;
        self.page = 0;
        self.pages = 1;
        self.pages_known = true;
        self.show_page_prepared(None);
        true
    }

    fn prepare_playlist_entry(&self, entry: &MediaEntry, checked: bool) -> Option<Prepared> {
        let file = &entry.target;
        let kind = entry.kind;
        if kind.is_playable() {
            return unsafe { MediaView::open(self.hwnd, None, file, kind, self.open_options()) }
                .map(|view| Prepared::Media(Box::new(view)));
        }
        let options = DecodeOptions {
            page: 0,
            ..self.decode_options()
        };
        (checked || header_looks_decodable(file, kind))
            .then(|| image_cache::request(file, kind, options, self.hwnd))
            .flatten()
            .map(Prepared::Image)
    }

    fn show_playlist_entry(&mut self, idx: usize, prepared: Prepared) -> bool {
        let entry = &self.dir_files[idx];
        self.file_path = entry.target.clone();
        self.page = 0;
        self.pages = 1;
        self.pages_known = !may_have_pages(&entry.target, entry.kind);
        self.current_idx = idx;
        self.show_page_prepared(Some(prepared))
    }

    pub fn playlist_scanned(&mut self) -> bool {
        let Some(scan) = &self.playlist_scan else {
            return false;
        };
        let searching = scan.searching.load(Relaxed);
        if searching && self.pending.is_some() {
            return false;
        }
        match scan.batches.try_recv() {
            Ok(batch) => {
                let start = self.dir_files.len();
                self.dir_files
                    .extend(batch.entries.into_iter().filter(|entry| {
                        !scan.deleted.iter().any(|path| {
                            same_path(path, entry.source()) || same_path(path, &entry.target)
                        })
                    }));
                if searching && batch.has_candidate && self.dir_files.len() > start {
                    let idx = self.dir_files.len() - 1;
                    if let Some(prepared) = self.prepare_playlist_entry(&self.dir_files[idx], true)
                    {
                        self.show_playlist_entry(idx, prepared);
                        if self.pending.is_none() {
                            self.stop_playlist_search();
                        }
                    }
                }
                self.update_queue_neighbors();
                // Messages delivered while a photo was decoding may already have been consumed.
                post_playlist_ready(self.hwnd);
                self.dir_files.len() != start
            }
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => {
                let ended = scan.playback_ended;
                self.playlist_scan = None;
                if searching {
                    self.load_failed = true;
                }
                (ended && self.playback_ended()) || searching
            }
        }
    }

    fn stop_playlist_search(&mut self) {
        if let Some(scan) = &mut self.playlist_scan {
            scan.playback_ended = false;
            if scan.searching.swap(false, Relaxed) {
                post_playlist_ready(self.hwnd);
            }
        }
    }

    /// Takes the folder listing that arrived ([`WM_DIR_SCANNED`]). False if it is stale.
    pub fn dir_scanned(&mut self) -> bool {
        let Some(files) = self.scan.as_ref().and_then(|s| s.take()) else {
            return false;
        };
        self.scan = None;
        let Some(current) = self.dir_files.get(self.current_idx) else {
            return false;
        };
        let Some(idx) = files
            .iter()
            .position(|e| same_path(e.source(), current.source()))
        else {
            return false;
        };
        self.preloaded = self.preloaded.and_then(|i| {
            let queued = self.dir_files.get(i)?;
            files.iter().position(|e| {
                same_path(e.source(), queued.source()) && same_path(&e.target, &queued.target)
            })
        });
        (self.dir_files, self.current_idx) = (files, idx);
        self.shuffle_played.clear();
        self.dir_revision = self.dir_revision.wrapping_add(1);
        self.update_queue_neighbors();
        if std::mem::take(&mut self.folder_playback_ended) {
            self.playback_ended();
        }
        true
    }

    fn update_queue_neighbors(&mut self) {
        let can_skip = playlist::step(
            &self.dir_files,
            self.current_idx,
            true,
            true,
            self.active_group(),
        )
        .is_some();
        if let Some(media) = self.media.as_mut() {
            media.set_skip(can_skip);
        }
        image_cache::prefetch(self.prefetch_candidates());
    }

    pub(crate) fn current_kind(&self) -> MediaType {
        self.dir_files
            .get(self.current_idx)
            .filter(|entry| same_path(&entry.target, &self.file_path))
            .map(|entry| entry.kind)
            .unwrap_or_else(|| probe_file_or_content(&self.file_path))
    }

    fn show(&mut self, path: &Path) -> bool {
        self.file_path = path.to_path_buf();
        self.page = 0;
        self.pages = 1;
        self.pages_known = !may_have_pages(path, self.current_kind());
        self.show_page()
    }

    /// Shows page `self.page` of `self.file_path`, resetting the view.
    fn show_page(&mut self) -> bool {
        self.show_page_prepared(None)
    }

    fn show_page_prepared(&mut self, prepared: Option<Prepared>) -> bool {
        // Comparing a series: the next photo opens zoomed in on the same place.
        let keep = self.config.keep_zoom || self.compare.is_some();
        let kept = keep
            .then(|| {
                self.loupe
                    .is_none()
                    .then_some(self.image.as_ref())
                    .flatten()
            })
            .flatten()
            .zip(unsafe { crate::image_view::view_size(self) })
            .and_then(|(img, view)| crate::image_view::kept_view(self, img, view));
        self.kept_view = kept;
        self.preloaded = None;
        self.zoom = ZoomMode::Fit;
        self.offset = (0.0, 0.0);
        self.drag = None;
        self.loupe = None;
        self.transform = ViewTransform::default();
        self.load_media_prepared(prepared);
        self.has_content()
    }

    pub fn has_content(&self) -> bool {
        self.shows_photo() || self.media.is_some()
    }

    /// A photo is shown or on its way.
    pub fn shows_photo(&self) -> bool {
        self.image.is_some() || self.pending.is_some()
    }

    /// Where the photo shown was taken, if its EXIF says.
    pub fn photo_gps(&self) -> Option<(f64, f64)> {
        self.image.as_ref()?.exif.as_ref()?.gps()
    }

    fn set_pending(&mut self, ticket: Option<Ticket>) {
        if self.loading_deadline.take().is_some() {
            let _ = unsafe { KillTimer(Some(self.hwnd), IMAGE_LOADING_TIMER_ID) };
        }
        self.pending = ticket;
        if self.pending.is_some() {
            self.loading_deadline =
                Some(Instant::now() + Duration::from_millis(u64::from(IMAGE_LOADING_DELAY_MS)));
            unsafe {
                SetTimer(
                    Some(self.hwnd),
                    IMAGE_LOADING_TIMER_ID,
                    IMAGE_LOADING_DELAY_MS,
                    None,
                )
            };
        }
    }

    pub fn show_loading_indicator(&self) -> bool {
        self.loading_delay_elapsed() && self.pending.as_ref().is_some_and(|t| t.result().is_none())
    }

    fn loading_delay_elapsed(&self) -> bool {
        self.loading_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    pub fn on_loading_timer(&self) -> bool {
        // A message already queued before KillTimer can belong to the previous photo.
        if !self.loading_delay_elapsed() {
            return false;
        }
        let _ = unsafe { KillTimer(Some(self.hwnd), IMAGE_LOADING_TIMER_ID) };
        self.pending.as_ref().is_some_and(|t| t.result().is_none())
    }

    /// Takes the background decode results that have arrived.
    pub fn image_ready(&mut self) -> Arrived {
        let mut arrived = Arrived::Nothing;
        if let Some(result) = self.whole_pending.as_ref().and_then(Ticket::result) {
            self.whole_pending = None;
            if let Some(img) = result {
                self.whole_upright = Some(img);
                self.whole = None;
                arrived = Arrived::Whole;
            }
        }
        if let Some(result) = self.pending.as_ref().and_then(Ticket::result) {
            self.set_pending(None);
            self.previous = None;
            match result {
                Some(img) => {
                    self.stop_playlist_search();
                    self.set_image(img);
                }
                None if self
                    .playlist_scan
                    .as_ref()
                    .is_some_and(|s| s.searching.load(Relaxed)) =>
                {
                    post_playlist_ready(self.hwnd);
                }
                None => self.load_failed = true,
            }
            arrived = Arrived::Photo;
        }
        arrived
    }

    /// Shows `img` (just decoded, so not turned yet). A fitted copy suffices until zoom needs more.
    fn set_image(&mut self, img: Arc<DecodedImage>) {
        self.image = Some(img.clone());
        self.apply_kept_view(&img);
        self.pages_known = true;
        if self.pages != img.pages {
            // A multi-page file just opened: its next page goes ahead of the neighbours.
            self.pages = img.pages;
            image_cache::prefetch(self.prefetch_candidates());
        }
        self.maybe_start_animation();
    }

    pub fn is_animated(&self) -> bool {
        self.animation.is_some()
    }

    pub fn stop_animation(&mut self) {
        self.animation = None;
    }

    pub fn defer_gif_tick(&mut self) {
        if let Some(anim) = &mut self.animation {
            anim.defer_hidden_tick();
        }
    }

    fn maybe_start_animation(&mut self) {
        if self.page != 0 || self.animation.is_some() {
            return;
        }
        let animated = if self.file_path.extension().is_none() {
            mediares_core::image_decode::is_animated_image(&self.file_path)
        } else {
            let is_gif = mediares_core::probe::has_extension(&self.file_path, &["gif"])
                && mediares_core::image_decode::is_animated_gif(&self.file_path);
            let is_apng = mediares_core::probe::has_extension(&self.file_path, &["png", "apng"])
                && mediares_core::image_decode::is_animated_png(&self.file_path);
            let is_webp = mediares_core::probe::has_extension(&self.file_path, &["webp"])
                && mediares_core::image_decode::is_animated_webp(&self.file_path);
            is_gif || is_apng || is_webp
        };
        if animated {
            let exif = self.image.as_ref().and_then(|img| img.exif.clone());
            let orientation = if self.config.auto_rotate_exif {
                exif.as_ref()
                    .and_then(|e| e.orientation)
                    .filter(|o| (1..=8).contains(o))
                    .unwrap_or(1)
            } else {
                1
            };
            self.animation = Some(crate::gif_anim::GifAnimation::start(
                self.hwnd,
                &self.file_path,
                self.config.photo_background,
                self.config.checkerboard,
                orientation,
                exif,
            ));
        }
    }

    pub fn is_anim_paused(&self) -> bool {
        self.animation.as_ref().is_some_and(|a| a.is_paused())
    }

    pub fn toggle_anim_pause(&mut self) -> Option<bool> {
        self.animation.as_mut().map(|a| a.toggle_pause())
    }

    pub fn step_anim_frame(&mut self, forward: bool) -> Option<(usize, usize)> {
        let mut anim = self.animation.take()?;
        let action = anim.step_frame(forward);
        let info = anim.frame_info();
        self.animation = Some(anim);
        if self.apply_anim_action(action) {
            info
        } else {
            None
        }
    }

    pub unsafe fn show_toast(&mut self, text: impl Into<String>) {
        self.toast = Some(text.into());
        if !self.hwnd.is_invalid() {
            SetTimer(Some(self.hwnd), TOAST_TIMER_ID, TOAST_MS, None);
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub unsafe fn clear_toast(&mut self) -> bool {
        if !self.hwnd.is_invalid() {
            let _ = KillTimer(Some(self.hwnd), TOAST_TIMER_ID);
        }
        self.toast.take().is_some()
    }

    pub fn on_gif_frame(&mut self, session: usize) -> bool {
        let Some(mut anim) = self.animation.take() else {
            return false;
        };
        let action = anim.on_frame_ready(session);
        self.animation = Some(anim);
        self.apply_anim_action(action)
    }

    pub fn on_gif_timer(&mut self) -> bool {
        let Some(mut anim) = self.animation.take() else {
            return false;
        };
        let action = anim.on_timer();
        self.animation = Some(anim);
        self.apply_anim_action(action)
    }

    fn apply_anim_action(&mut self, action: crate::gif_anim::AnimAction) -> bool {
        match action {
            crate::gif_anim::AnimAction::Frame(img) => {
                self.image = Some(self.transform.apply_decoded(img));
                self.whole = None;
                self.whole_upright = None;
                self.whole_pending = None;
                true
            }
            crate::gif_anim::AnimAction::Stop => {
                self.animation = None;
                false
            }
            crate::gif_anim::AnimAction::None => false,
        }
    }

    /// Zooms the photo just shown in as the previous one was (see [`Self::kept_view`]).
    fn apply_kept_view(&mut self, img: &DecodedImage) {
        let Some(kept) = self.kept_view.take() else {
            return;
        };
        if let Some(view) = unsafe { crate::image_view::view_size(self) } {
            crate::image_view::restore_view(self, img, view, kept);
        }
    }

    /// Active media-type filter for navigation, playlist advancing, prefetching and list position.
    pub(crate) fn active_group(&self) -> Option<MediaGroup> {
        if self.compare.is_some() {
            return Some(MediaGroup::Photo);
        }
        if let Some(group) = self.enabled_folder_playlist_group() {
            return Some(group);
        }
        if self.config.separate_media_types {
            return self.current_kind().group();
        }
        None
    }

    pub fn folder_playlist_group(&self) -> Option<MediaGroup> {
        if self.standalone && self.playlist.is_none() {
            return self.dir_files.get(self.current_idx)?.group();
        }
        None
    }

    pub fn enabled_folder_playlist_group(&self) -> Option<MediaGroup> {
        self.folder_playlist_group()
            .filter(|&group| self.playlist_visibility.visible(group))
    }

    pub fn toggle_folder_playlist(&mut self) {
        let Some(group) = self.folder_playlist_group() else {
            return;
        };
        self.cancel_preload();
        self.playlist_visibility.toggle(group);
        self.update_queue_neighbors();
    }

    pub fn edit_media_queue(&mut self, index: usize, move_forward: Option<bool>) -> Option<usize> {
        let group = Some(self.enabled_folder_playlist_group()?);
        if self.scan.is_some()
            || self.dir_files.get(index).and_then(MediaEntry::group) != group
        {
            return None;
        }
        let target = move_forward.and_then(|forward| {
            playlist::group_following(&self.dir_files, index, forward, false, group).next()
        });
        if move_forward.is_some() && target.is_none() {
            return None;
        }
        self.cancel_preload();
        let selected = if let Some(target) = target {
            self.dir_files.swap(index, target);
            self.current_idx = if self.current_idx == index {
                target
            } else if self.current_idx == target {
                index
            } else {
                self.current_idx
            };
            target
        } else {
            if self.current_idx == index {
                let n = self.dir_files.len();
                let mut found = false;
                let mut opened = false;
                for k in 1..n {
                    let next = (index + k) % n;
                    if self.dir_files[next].group() == group {
                        found = true;
                        if self.go_to(next) {
                            opened = true;
                            break;
                        }
                    }
                }
                if !found {
                    return None;
                }
                if !opened {
                    self.go_to(index);
                    return None;
                }
            }
            self.dir_files.remove(index);
            self.current_idx -= usize::from(index < self.current_idx);
            index_after_delete(&self.dir_files, index, group).unwrap_or(self.current_idx)
        };
        self.dir_revision = self.dir_revision.wrapping_add(1);
        self.shuffle_played.clear();
        self.update_queue_neighbors();
        Some(selected)
    }

    /// Current `(index, count)` shown in the title and OSD, respecting [`Self::active_group`].
    pub fn list_position(&self) -> Option<(usize, usize)> {
        list_position_in(&self.dir_files, self.current_idx, self.active_group())
    }

    /// Starts comparing other photos with the one on screen (its whole picture decoded now if it
    /// is not there yet: zooming in on the reference needs it), or stops comparing.
    pub fn toggle_compare(&mut self) -> bool {
        if self.compare.take().is_some() {
            image_cache::prefetch(self.prefetch_candidates());
            return true;
        }
        let Some(image) = self.image.clone() else {
            return false;
        };
        let whole = self.whole_image().filter(|w| !Arc::ptr_eq(w, &image));
        self.compare = Some(Compare {
            path: self.file_path.clone(),
            image,
            whole,
        });
        image_cache::prefetch(self.prefetch_candidates());
        true
    }

    /// Queues the whole picture when zoom needs more pixels than the fitted copy provides.
    fn request_whole(&mut self) {
        let fitted = self.image.as_ref().is_some_and(|img| {
            !img.is_whole()
                && mediares_core::image_decode::valid_dimensions(img.full.0, img.full.1)
        });
        if fitted && self.whole_upright.is_none() && self.whole_pending.is_none() {
            let kind = self.current_kind();
            self.whole_pending =
                image_cache::request_whole(&self.file_path, kind, self.decode_options(), self.hwnd);
        }
    }

    /// The whole picture of the photo on screen, as turned on screen; decoded right here when
    /// the background decode is not done yet (printing, copying).
    pub fn whole_image(&mut self) -> Option<Arc<DecodedImage>> {
        let img = self.image.clone()?;
        if img.is_whole() {
            return Some(img);
        }
        if self.whole_upright.is_none() {
            let whole = match self.whole_pending.take() {
                Some(ticket) => ticket.finish()?,
                None => {
                    let kind = self.current_kind();
                    let options = self.decode_options();
                    Arc::new(image_cache::decode_whole(&self.file_path, kind, options)?)
                }
            };
            self.whole_upright = Some(whole);
        }
        self.whole_turned()
    }

    /// The whole picture turned like the one on screen, if it has arrived; drawn when zoomed in
    /// beyond the fitted copy's own pixels.
    pub fn whole_cached(&self) -> Option<&DecodedImage> {
        self.whole.as_deref()
    }

    pub fn whole_turned(&mut self) -> Option<Arc<DecodedImage>> {
        // Called only when the requested zoom needs more pixels than the screen-sized copy.
        self.request_whole();
        if self.whole.is_none() {
            let upright = self.whole_upright.clone()?;
            self.whole = Some(self.transform.apply_decoded(upright));
        }
        self.whole.clone()
    }

    /// Shows the file at `idx` of the list; false if it can't be displayed.
    pub(crate) fn go_to(&mut self, idx: usize) -> bool {
        self.shuffle_played.clear();
        self.show_index(idx)
    }

    fn show_index(&mut self, idx: usize) -> bool {
        let Some(path) = self.dir_files.get(idx).map(|e| e.target.clone()) else {
            return false;
        };
        self.stop_playlist_search();
        self.folder_playback_ended = false;
        self.current_idx = idx;
        self.show(&path)
    }

    /// Slideshow step: the next photo in the list (wrapping). False if there is no other photo.
    pub fn next_photo(&mut self) -> bool {
        let next = playlist::group_following(
            &self.dir_files,
            self.current_idx,
            true,
            true,
            Some(MediaGroup::Photo),
        )
        .next();
        match next {
            Some(idx) => {
                self.forward = true;
                self.go_to(idx)
            }
            None => false,
        }
    }

    /// The bar's previous / next track and media keys: the adjacent audio/video file.
    pub fn skip_track(&mut self, forward: bool) -> bool {
        let start = self.current_idx;
        let group = self.active_group();
        if forward && self.config.queue.shuffle {
            self.shuffle_played.clear();
            return self.show_first(playlist::candidates(
                &self.dir_files,
                start,
                true,
                true,
                true,
                group,
            ));
        }
        for idx in playlist::candidates(&self.dir_files, start, forward, true, false, group) {
            if self.go_to(idx) {
                return true;
            }
        }
        self.current_idx != start
    }

    /// A failed attempt changes the view too: repaint its error if no candidate opens.
    fn show_first(&mut self, candidates: Vec<usize>) -> bool {
        let attempted = !candidates.is_empty();
        for idx in candidates {
            if self.show_index(idx) {
                return true;
            }
        }
        attempted
    }

    /// Near the end of an audio file: has the one the queue plays next decoded ahead.
    pub fn preload_next(&mut self) {
        if self.playlist_scan.is_some() {
            return;
        }
        let EndAction::Play(idx) = playlist::on_end(
            &self.dir_files,
            self.current_idx,
            &self.config.queue,
            self.active_group(),
            &self.shuffle_played,
        ) else {
            return;
        };
        if self.dir_files[idx].kind != MediaType::Audio {
            return;
        }
        let path = self.dir_files[idx].target.clone();
        if self.media.as_mut().is_some_and(|m| m.preload(&path)) {
            self.preloaded = Some(idx);
        }
    }

    /// The current file played to its end. Returns whether another file is now shown.
    pub fn playback_ended(&mut self) -> bool {
        let queue = self.config.queue;
        if queue.mode.advances() {
            if self.enabled_folder_playlist_group().is_some() && self.scan.is_some() {
                self.folder_playback_ended = true;
                return false;
            }
            if let Some(scan) = &mut self.playlist_scan {
                // Queue order and wrapping depend on entries that are still being resolved.
                scan.playback_ended = true;
                return false;
            }
        }
        if queue.shuffle && queue.mode == PlaybackMode::PlayListOnce {
            self.shuffle_played.insert(self.current_idx);
        }
        // Already playing on (the shuffled pick included).
        if let Some(idx) = self.preloaded.take() {
            return self.show_index(idx);
        }
        let group = self.active_group();
        match playlist::on_end(
            &self.dir_files,
            self.current_idx,
            &queue,
            group,
            &self.shuffle_played,
        ) {
            EndAction::Replay => {
                if let Some(media) = &self.media {
                    media.replay();
                }
                false
            }
            EndAction::Play(first) => {
                let start = self.current_idx;
                if self.show_index(first) {
                    return true;
                }
                let wrap = queue.mode == PlaybackMode::RepeatList;
                let mut candidates = playlist::candidates(
                    &self.dir_files,
                    start,
                    true,
                    wrap || queue.shuffle,
                    queue.shuffle,
                    group,
                );
                // "Repeat list" still loops the current track when all other files fail.
                candidates.retain(|&idx| idx != first && !self.shuffle_played.contains(&idx));
                if wrap {
                    candidates.push(start);
                }
                self.show_first(candidates);
                true
            }
            EndAction::Stop => {
                self.shuffle_played.clear();
                false
            }
        }
    }

    /// Moves to the first or last file in the directory matching the active group.
    pub fn navigate_edge(&mut self, first: bool) -> bool {
        let group = self.active_group();
        let matches = |e: &MediaEntry| group.is_none_or(|g| e.group() == Some(g));
        let idx = if first {
            self.dir_files.iter().position(matches)
        } else {
            self.dir_files.iter().rposition(matches)
        };
        let Some(idx) = idx.filter(|&i| i != self.current_idx) else {
            return false;
        };
        self.forward = !first;
        self.go_to(idx);
        true
    }

    /// Moves to the next/previous file in the directory (wrapping around).
    pub fn navigate(&mut self, forward: bool) -> bool {
        let group = self.active_group();
        if self.playlist.is_some() {
            let candidates: Vec<_> =
                playlist::group_following(&self.dir_files, self.current_idx, forward, true, group)
                    .collect();
            if candidates.is_empty() {
                return false;
            }
            self.forward = forward;
            self.shuffle_played.clear();
            return self.show_first(candidates);
        }
        let Some(idx) =
            playlist::group_following(&self.dir_files, self.current_idx, forward, true, group)
                .next()
        else {
            return false;
        };
        self.forward = forward;
        self.go_to(idx);
        true
    }

    /// Turns to the next/previous page of a multi-page file; past its first or last page (and
    /// in a file of one page) moves to the adjacent file, which opens at its first page.
    /// While the first page of a TIFF is still decoding, its page count is unknown and nothing
    /// happens (a held key would skip the whole file otherwise).
    pub fn turn_page(&mut self, forward: bool) -> bool {
        if !self.pages_known && self.pending.is_some() {
            return false;
        }
        let Some(page) = self.adjacent_page(forward) else {
            return self.navigate(forward);
        };
        self.page = page;
        self.forward = forward;
        self.show_page();
        true
    }

    /// The page before or after the one shown, if the file has it.
    fn adjacent_page(&self, forward: bool) -> Option<u32> {
        if forward {
            Some(self.page + 1).filter(|&p| p < self.pages)
        } else {
            self.page.checked_sub(1)
        }
    }

    /// The page shown, when the file has others.
    pub fn shown_page(&self) -> Option<u32> {
        (self.pages > 1).then_some(self.page)
    }

    pub fn set_queue(&mut self, queue: playlist::QueueOptions) {
        if self.config.queue == queue {
            return;
        }
        self.cancel_preload();
        self.shuffle_played.clear();
        self.config.queue = queue;
    }

    fn cancel_preload(&mut self) {
        if self.media.as_mut().is_some_and(|m| !m.cancel_preload()) {
            self.playback_ended();
        }
        self.preloaded = None;
    }

    pub fn apply_config(&mut self, config: ViewerConfig) {
        let old = self.decode_options();
        let separate_changed = config.separate_media_types != self.config.separate_media_types;
        if config.skip_raw_twins != self.config.skip_raw_twins && self.playlist.is_none() {
            self.scan = self.dir_files.get(self.current_idx).map(|e| {
                DirScan::start(
                    e.source(),
                    config.skip_raw_twins,
                    self.probe_extensionless,
                    self.hwnd,
                )
            });
        }
        self.set_queue(config.queue);
        if config.replay_gain != self.config.replay_gain || separate_changed {
            self.cancel_preload();
        }
        i18n::set(config.language.resolve());
        self.config = config;
        self.osd_font = None;
        self.status_font = None;
        self.dark_mode = crate::dialog::tc_dark_mode();
        let options = self.open_options();
        if let Some(media) = self.media.as_mut() {
            media.apply_options(&options);
        }
        if separate_changed {
            self.update_queue_neighbors();
        }
        if old != self.decode_options() && self.shows_photo() {
            self.load_media();
        } else if separate_changed && self.shows_photo() {
            image_cache::prefetch(self.prefetch_candidates());
        }
    }

    /// What opening a video or audio file takes from the config.
    fn open_options(&self) -> crate::media_view::OpenOptions {
        crate::media_view::OpenOptions {
            resume: self.config.resume_video,
            resume_threshold: f64::from(self.config.resume_threshold_sec),
            replay_gain: self.config.replay_gain,
            seek_preview: self.config.seek_preview,
            defer_initial_video: self.defer_initial_video,
            deinterlace: self.config.deinterlace,
            mpv_config: self.config.mpv_config.clone(),
            video_status_bar: self.config.video_status_bar,
            audio_status_bar: self.config.audio_status_bar,
            video_status_bar_live: crate::osd_template::uses_any(
                &self.config.video_status_bar_template,
                crate::osd_template::VIDEO_STATUS_LIVE_KEYS,
            ),
            audio_status_bar_live: crate::osd_template::uses_any(
                &self.config.audio_status_bar_template,
                crate::osd_template::AUDIO_STATUS_LIVE_KEYS,
            ),
        }
    }

    fn decode_options(&self) -> DecodeOptions {
        DecodeOptions {
            auto_rotate: self.config.auto_rotate_exif,
            background: self.config.photo_background,
            checkerboard: self.config.checkerboard,
            fit: screen_size(self.hwnd),
            page: self.page,
        }
    }

    /// Turns the photo on screen by a quarter (for viewing only; the file is untouched).
    pub fn rotate(&mut self, clockwise: bool) -> bool {
        let Some(img) = &self.image else { return false };
        self.image = Some(Arc::new(image_cache::rotated(img, clockwise)));
        // Turned again when needed (zooming in, printing...).
        self.whole = None;
        self.transform.rotate(clockwise);
        self.zoom = ZoomMode::Fit;
        self.loupe = None;
        self.drag = None;
        true
    }

    /// Flips the photo on screen horizontally or vertically (for viewing only; the file is untouched).
    pub fn flip(&mut self, horizontal: bool) -> bool {
        let Some(img) = &self.image else { return false };
        self.image = Some(Arc::new(image_cache::flipped(img, horizontal)));
        self.whole = None;
        if horizontal {
            self.transform.flip_horizontal();
        } else {
            self.transform.flip_vertical();
        }
        self.zoom = ZoomMode::Fit;
        self.loupe = None;
        self.drag = None;
        true
    }

    pub fn deletion_path(&self) -> Option<&Path> {
        if self.current_kind() == MediaType::Playlist {
            return None;
        }
        let entry = self.dir_files.get(self.current_idx)?;
        Some(
            self.playlist
                .as_deref()
                .filter(|p| crate::shortcut::is_shortcut(p))
                .unwrap_or_else(|| entry.source()),
        )
    }

    /// The current file was deleted: drops it from the list and shows the one that took its
    /// place (or the new last one). False if nothing is left; a next file that can't be shown
    /// still keeps the viewer open, so the user can move on from it.
    pub fn remove_deleted(&mut self, path: &Path) -> bool {
        let group = self.active_group();
        self.stop_playlist_search();
        if self.playlist.as_deref().is_some_and(|p| same_path(p, path)) {
            self.dir_files.clear();
            self.playlist_scan = None;
        } else if let Some(scan) = &mut self.playlist_scan {
            scan.deleted.push(path.to_path_buf());
        }
        let survives = |entry: &MediaEntry| {
            !same_path(entry.source(), path) && !same_path(&entry.target, path)
        };
        let next = self
            .dir_files
            .iter()
            .take(self.current_idx)
            .filter(|entry| survives(entry))
            .count();
        self.dir_files.retain(survives);
        self.dir_revision = self.dir_revision.wrapping_add(1);
        self.shuffle_played.clear();
        self.animation = None;
        self.image = None;
        self.whole = None;
        self.whole_upright = None;
        self.previous = None;
        let Some(idx) = index_after_delete(&self.dir_files, next, group) else {
            self.set_pending(None);
            self.media = None;
            return false;
        };
        self.go_to(idx);
        true
    }

    /// Shows the current file again (e.g. after its player was closed to free the file).
    pub fn reload(&mut self) {
        self.show_page();
    }

    fn load_media(&mut self) {
        self.load_media_prepared(None);
    }

    fn load_media_prepared(&mut self, prepared: Option<Prepared>) {
        let options = self.decode_options();
        let kind = self.current_kind();
        self.file_size = std::fs::metadata(&self.file_path)
            .map(|m| m.len())
            .unwrap_or(0);

        self.animation = None;
        let shown = self.image.take();
        self.set_pending(None);
        self.whole = None;
        self.whole_upright = None;
        self.whole_pending = None;
        self.load_failed = false;
        if kind.is_playable() {
            self.compare = None;
            self.previous = None;
            self.color_picker = false;
            self.picker_cursor = None;
            // The player is reused when going from one file of the same kind to the next.
            let options = self.open_options();
            self.media = unsafe {
                if let Some(Prepared::Media(view)) = prepared {
                    self.media = None;
                    view.restart_timer();
                    Some(*view)
                } else {
                    MediaView::open(self.hwnd, self.media.take(), &self.file_path, kind, options)
                }
            };
            // Said in the window: moved onto from another file, the viewer stays open.
            if self.media.is_none() {
                self.load_failed = true;
            }
        } else {
            self.media = None;
            if kind.is_image_kind() {
                // Checked before queueing: a file that fails it would be decoded for nothing.
                let request = if let Some(Prepared::Image(request)) = prepared {
                    Some(request)
                } else {
                    header_looks_decodable(&self.file_path, kind)
                        .then(|| image_cache::request(&self.file_path, kind, options, self.hwnd))
                        .flatten()
                };
                match request {
                    Some(Request::Ready(img)) => {
                        self.image = Some(img.clone());
                        self.pages = img.pages;
                        self.pages_known = true;
                        self.apply_kept_view(&img);
                        self.previous = None;
                        self.maybe_start_animation();
                    }
                    Some(Request::Pending(ticket)) => {
                        self.set_pending(Some(ticket));
                        self.previous = shown.or(self.previous.take());
                    }
                    None => {
                        self.load_failed = true;
                        self.previous = None;
                    }
                }
            } else {
                self.previous = None;
            }
        }

        if kind != MediaType::Playlist {
            self.update_queue_neighbors();
        }
    }

    /// Pictures to warm up, most likely next first: the page that turning on in the direction
    /// of the last move shows, then neighbouring photos, two ahead in that direction and one
    /// behind.
    fn prefetch_candidates(&self) -> Vec<(PathBuf, MediaType, DecodeOptions)> {
        let options = self.decode_options();
        let current_kind = self.current_kind();
        let mut pictures: Vec<_> = self
            .adjacent_page(self.forward)
            .map(|page| {
                (
                    self.file_path.clone(),
                    current_kind,
                    DecodeOptions { page, ..options },
                )
            })
            .into_iter()
            .collect();
        let indices = neighbor_indices(
            &self.dir_files,
            self.current_idx,
            self.forward,
            self.active_group(),
        );
        let first_page = DecodeOptions { page: 0, ..options };
        pictures.extend(
            indices
                .into_iter()
                .filter(|&i| self.dir_files[i].kind.is_image_kind())
                .map(|i| {
                    let entry = &self.dir_files[i];
                    (entry.target.clone(), entry.kind, first_page)
                }),
        );
        pictures
    }
}

fn neighbor_indices(
    files: &[MediaEntry],
    current: usize,
    forward: bool,
    group: Option<MediaGroup>,
) -> Vec<usize> {
    let mut ahead = playlist::group_following(files, current, forward, true, group);
    let mut behind = playlist::group_following(files, current, !forward, true, group);
    let mut indices = Vec::with_capacity(3);
    for idx in [ahead.next(), behind.next(), ahead.next()]
        .into_iter()
        .flatten()
    {
        if idx != current && !indices.contains(&idx) {
            indices.push(idx);
        }
    }
    indices
}

fn list_position_in(
    files: &[MediaEntry],
    current: usize,
    group: Option<MediaGroup>,
) -> Option<(usize, usize)> {
    if files.is_empty() {
        return None;
    }
    let Some(group) = group else {
        return Some((current, files.len()));
    };
    let mut pos = None;
    let mut count = 0;
    for (i, entry) in files.iter().enumerate() {
        if entry.group() == Some(group) {
            if i == current {
                pos = Some(count);
            }
            count += 1;
        }
    }
    Some((pos?, count))
}

fn index_after_delete(
    files: &[MediaEntry],
    next: usize,
    group: Option<MediaGroup>,
) -> Option<usize> {
    if files.is_empty() {
        return None;
    }
    let Some(group) = group else {
        return Some(next.min(files.len() - 1));
    };
    let next = next.min(files.len());
    files[next..]
        .iter()
        .position(|e| e.group() == Some(group))
        .map(|offset| next + offset)
        .or_else(|| files[..next].iter().rposition(|e| e.group() == Some(group)))
}

/// A photo kept on the left for comparison, as it was shown (turned) when picked.
#[derive(Clone)]
pub struct Compare {
    pub path: PathBuf,
    /// The copy fitted to the screen.
    pub image: Arc<DecodedImage>,
    /// The whole picture, when `image` is a fitted copy.
    pub whole: Option<Arc<DecodedImage>>,
}

/// What [`ViewerState::image_ready`] took.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arrived {
    Nothing,
    /// The photo to show (or its failure).
    Photo,
    /// The whole picture of the photo already shown.
    Whole,
}

/// The resolution of the monitor showing `hwnd`, in physical pixels.
fn screen_size(hwnd: HWND) -> Option<(u32, u32)> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
            return None;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if EnumDisplaySettingsW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
        .as_bool()
            && mode.dmPelsWidth > 0
            && mode.dmPelsHeight > 0
        {
            return Some((mode.dmPelsWidth, mode.dmPelsHeight));
        }
        let rc = info.monitorInfo.rcMonitor;
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        (w > 0 && h > 0).then_some((w as u32, h as u32))
    }
}

impl Drop for ViewerState {
    fn drop(&mut self) {
        if self.fullscreen.is_some() {
            unsafe { crate::fullscreen::set_lister_transitions(self.lister, true) };
        }
        unsafe {
            let _ = self.clear_toast();
        }
        // Stop playback before the surface window goes away.
        self.overlay = None;
        self.animation = None;
        self.media = None;
    }
}

/// Case-insensitive, separator-agnostic (`/` vs `\`) path equality, as on NTFS.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let (mut x, mut y) = (a.components(), b.components());
    loop {
        match (x.next(), y.next()) {
            (None, None) => return true,
            (Some(p), Some(q)) if same_name(p.as_os_str(), q.as_os_str()) => {}
            _ => return false,
        }
    }
}

/// Case-insensitive name comparison, Unicode included (NTFS ignores the case of Cyrillic too).
pub(crate) fn same_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    // Valid names are borrowed, not copied: no allocation per compared file.
    a.eq_ignore_ascii_case(b)
        || (!a.is_ascii() && {
            let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
            a.chars()
                .flat_map(char::to_lowercase)
                .eq(b.chars().flat_map(char::to_lowercase))
        })
}

/// Posted to the viewer when its folder listing is ready (see [`ViewerState::dir_scanned`]).
pub const WM_DIR_SCANNED: u32 = WM_APP + 0x13;

pub const WM_PLAYLIST_READY: u32 = WM_APP + 0x19;

struct PlaylistScan {
    batches: mpsc::Receiver<PlaylistBatch>,
    searching: Arc<AtomicBool>,
    deleted: Vec<PathBuf>,
    playback_ended: bool,
    _alive: Arc<()>,
}

struct PlaylistBatch {
    entries: Vec<MediaEntry>,
    // When starting the playlist, send a playable entry at the end of its batch.
    has_candidate: bool,
}

fn post_playlist_ready(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_PLAYLIST_READY, WPARAM(0), LPARAM(0));
    }
}

fn scan_playlist_tail(
    paths: Vec<PathBuf>,
    playlist_path: PathBuf,
    hwnd: HWND,
    searching: bool,
) -> Option<PlaylistScan> {
    let (send, batches) = mpsc::sync_channel(2);
    let searching = Arc::new(AtomicBool::new(searching));
    let find_first = searching.clone();
    let alive = Arc::new(());
    let viewer = Arc::downgrade(&alive);
    let hwnd = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("mediares-playlist".into())
        .spawn(move || {
            let notify = || post_playlist_ready(HWND(hwnd as *mut _));
            let mut allowed = crate::shortcut::same_origin_filter(&playlist_path);
            let mut entries = Vec::new();
            for path in paths {
                if viewer.strong_count() == 0 {
                    return;
                }
                let Some(entry) = playlist::resolve_entry(path, &mut allowed) else {
                    continue;
                };
                let has_candidate = find_first.load(Relaxed)
                    && if entry.kind.is_playable() {
                        entry.target.is_file()
                    } else {
                        header_looks_decodable(&entry.target, entry.kind)
                    };
                entries.push(entry);
                if has_candidate || entries.len() == 64 {
                    let batch = PlaylistBatch {
                        entries: std::mem::take(&mut entries),
                        has_candidate,
                    };
                    if send.send(batch).is_err() {
                        return;
                    }
                    notify();
                }
            }
            if !entries.is_empty()
                && send
                    .send(PlaylistBatch {
                        entries,
                        has_candidate: false,
                    })
                    .is_err()
            {
                return;
            }
            drop(send);
            if viewer.strong_count() != 0 {
                notify();
            }
        })
        .ok()?;
    Some(PlaylistScan {
        batches,
        searching,
        deleted: Vec::new(),
        playback_ended: false,
        _alive: alive,
    })
}

/// A folder listed on another thread. The thread holds it weakly: once the viewer drops it
/// (another folder, window closed), the listing stops.
struct DirScan {
    file: PathBuf,
    skip_raw_twins: bool,
    probe_extensionless: bool,
    files: Mutex<Option<Vec<MediaEntry>>>,
}

impl DirScan {
    fn start(
        file: &Path,
        skip_raw_twins: bool,
        probe_extensionless: bool,
        notify: HWND,
    ) -> Arc<Self> {
        let scan = Arc::new(DirScan {
            file: file.to_path_buf(),
            skip_raw_twins,
            probe_extensionless,
            files: Mutex::new(None),
        });
        let hwnd = notify.0 as isize;
        let list = {
            let (result, file) = (Arc::downgrade(&scan), file.to_path_buf());
            move || {
                let cancelled = || result.strong_count() == 0;
                let files =
                    scan_directory_media(&file, skip_raw_twins, probe_extensionless, &cancelled);
                let Some(result) = result.upgrade() else {
                    return;
                };
                *result.files.lock().unwrap_or_else(|e| e.into_inner()) = Some(files);
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd as *mut _)),
                        WM_DIR_SCANNED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        };
        let thread = std::thread::Builder::new().name("mediares-dir-scan".into());
        if thread.spawn(list.clone()).is_err() {
            list();
        }
        scan
    }

    /// Whether this listing has `file`'s folder, as listed with `skip_raw_twins` and
    /// `probe_extensionless`.
    fn covers(&self, file: &Path, skip_raw_twins: bool, probe_extensionless: bool) -> bool {
        self.skip_raw_twins == skip_raw_twins
            && self.probe_extensionless == probe_extensionless
            && match (self.file.parent(), file.parent()) {
                (Some(a), Some(b)) => same_path(a, b),
                _ => false,
            }
    }

    fn take(&self) -> Option<Vec<MediaEntry>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Lists the viewable files (images, videos, audio) in the file's directory in natural ("file2" < "file10") order.
/// `skip_raw_twins`: RAW files with a standard image of the same name are left out (shot as
/// RAW+JPEG, each picture comes once); `current_file` is always kept. Once `cancelled`, the
/// listing stops early and its result is meaningless.
fn scan_directory_media(
    current_file: &Path,
    skip_raw_twins: bool,
    probe_extensionless: bool,
    cancelled: &dyn Fn() -> bool,
) -> Vec<MediaEntry> {
    let Some(entries) = current_file
        .parent()
        .and_then(|p| std::fs::read_dir(p).ok())
    else {
        return Vec::new();
    };

    let mut allowed = crate::shortcut::same_origin_filter(current_file);
    let mut resolver = crate::shortcut::LinkResolver::default();
    let mut files: Vec<MediaEntry> = entries
        .take_while(|_| !cancelled())
        .flatten()
        .filter(|e| {
            e.file_type()
                .is_ok_and(|t| t.is_file() || t.is_symlink() && e.path().is_file())
        })
        .filter_map(|e| {
            MediaEntry::resolve_allowed_content_with(
                e.path(),
                &mut allowed,
                probe_extensionless,
                &mut resolver,
            )
        })
        .filter(|e| is_viewable(e.kind))
        .collect();
    if cancelled() {
        return Vec::new();
    }
    if skip_raw_twins {
        drop_raw_twins(&mut files, current_file);
    }

    files.sort_by_cached_key(|p| {
        natural_key(&p.source().file_name().unwrap_or_default().to_string_lossy())
    });
    files
}

/// Removes the RAW files whose name (without extension, any case) a standard image shares.
fn drop_raw_twins(files: &mut Vec<MediaEntry>, keep: &Path) {
    let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().to_lowercase());
    let developed: std::collections::HashSet<String> = files
        .iter()
        .filter(|p| p.kind == MediaType::StandardImage)
        .filter_map(|p| stem(p.source()))
        .collect();
    files.retain(|entry| {
        let p = entry.source();
        entry.kind != MediaType::RawImage
            || same_path(p, keep)
            || !stem(p).is_some_and(|s| developed.contains(&s))
    });
}

fn is_viewable(kind: MediaType) -> bool {
    kind.is_image_kind() || kind.is_playable()
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Chunk {
    Num(u64, usize),
    Text(String),
}

/// Sort key splitting a name into case-insensitive text and numeric runs.
fn natural_key(name: &str) -> Vec<Chunk> {
    let mut chunks = Vec::with_capacity(4);
    let mut chars = name.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut val = 0u64;
            let mut len = 0usize;
            while let Some(c) = chars.next_if(char::is_ascii_digit) {
                val = val
                    .saturating_mul(10)
                    .saturating_add(u64::from(c as u8 - b'0'));
                len += 1;
            }
            // Leading zeros break ties so "01" and "1" still have a stable order.
            chunks.push(Chunk::Num(val, len));
        } else {
            let mut run = String::with_capacity(16);
            while let Some(c) = chars.next_if(|c| !c.is_ascii_digit()) {
                for lc in c.to_lowercase() {
                    run.push(lc);
                }
            }
            chunks.push(Chunk::Text(run));
        }
    }
    chunks
}

#[cfg(test)]
impl ViewerState {
    pub(crate) fn test_stub(file_path: PathBuf) -> Self {
        Self {
            defer_initial_video: false,
            hwnd: HWND::default(),
            lister: HWND::default(),
            file_path,
            file_size: 0,
            image: None,
            pending: None,
            loading_deadline: None,
            whole_upright: None,
            whole: None,
            whole_pending: None,
            previous: None,
            load_failed: false,
            page: 0,
            pages: 1,
            pages_known: true,
            transform: ViewTransform::default(),
            toast: None,
            show_histogram: false,
            histogram: None,
            color_picker: false,
            picker_cursor: None,
            media: None,
            animation: None,
            zoom: ZoomMode::Fit,
            offset: (0.0, 0.0),
            drag: None,
            loupe: None,
            wheel_rest: 0,
            kept_view: None,
            compare: None,
            dir_files: Vec::new(),
            dir_revision: 0,
            folder_playlist: Default::default(),
            playlist_visibility: crate::config::FolderPlaylistVisibility::test_all(),
            standalone: true,
            folder_playback_ended: false,
            current_idx: 0,
            forward: true,
            playlist: None,
            playlist_scan: None,
            preloaded: None,
            shuffle_played: HashSet::new(),
            scan: None,
            probe_extensionless: false,
            fullscreen: None,
            overlay: None,
            slideshow: false,
            config: ViewerConfig::default(),
            show_flags: 0,
            osd_font: None,
            status_font: None,
            dark_mode: false,
            _cache_hold: image_cache::ViewerHold::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_compare_like_the_file_system() {
        assert!(same_path(
            Path::new(r"C:\Media\Clip.MP4"),
            Path::new("c:/media/clip.mp4")
        ));
        assert!(!same_path(
            Path::new(r"C:\Media\a.mp4"),
            Path::new(r"C:\Media\b.mp4")
        ));
        assert!(!same_path(
            Path::new(r"C:\Media"),
            Path::new(r"C:\Media\a.mp4")
        ));
        assert!(same_path(
            Path::new(r"D:\Видео\Фильм.mkv"),
            Path::new(r"d:\видео\фильм.MKV")
        ));
    }

    #[test]
    fn raw_twins_are_skipped_but_not_the_file_opened() {
        let paths = |names: &[&str]| {
            names
                .iter()
                .filter_map(|p| MediaEntry::resolve(PathBuf::from(p)))
                .collect::<Vec<_>>()
        };
        let mut files = paths(&["a.ARW", "A.jpg", "b.arw", "c.cr2", "c.heic", "d.mp4"]);
        drop_raw_twins(&mut files, Path::new("c.cr2"));
        assert_eq!(
            files,
            paths(&["A.jpg", "b.arw", "c.cr2", "c.heic", "d.mp4"])
        );
    }

    #[test]
    fn natural_order() {
        let mut names = vec!["img10.jpg", "IMG2.jpg", "img1.jpg", "a.png", "img02.jpg"];
        names.sort_by_key(|n| natural_key(n));
        assert_eq!(
            names,
            ["a.png", "img1.jpg", "IMG2.jpg", "img02.jpg", "img10.jpg"]
        );
    }

    #[test]
    fn navigable_and_neighbors_respect_active_group() {
        let entries: Vec<MediaEntry> = [
            "p1.jpg", "v1.mp4", "a1.mp3", "p2.cr2", "v2.mkv", "p3.png", "a2.flac",
        ]
        .iter()
        .filter_map(|p| MediaEntry::resolve(PathBuf::from(p)))
        .collect();

        assert_eq!(
            playlist::group_following(&entries, 0, true, true, Some(MediaGroup::Photo))
                .collect::<Vec<_>>(),
            [3, 5]
        );
        assert_eq!(
            playlist::group_following(&entries, 0, false, true, Some(MediaGroup::Photo))
                .collect::<Vec<_>>(),
            [5, 3]
        );
        assert_eq!(
            playlist::group_following(&entries, 1, true, true, Some(MediaGroup::Video))
                .collect::<Vec<_>>(),
            [4]
        );
        assert_eq!(
            playlist::group_following(&entries, 2, true, true, Some(MediaGroup::Audio))
                .collect::<Vec<_>>(),
            [6]
        );
        assert_eq!(
            playlist::group_following(&entries, 0, true, true, None).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6]
        );

        assert_eq!(
            neighbor_indices(&entries, 0, true, Some(MediaGroup::Photo)),
            [3, 5]
        );
        assert_eq!(neighbor_indices(&entries, 0, true, None), [1, 6, 2]);
    }

    #[test]
    fn list_position_and_delete_follow_active_group() {
        let entries: Vec<MediaEntry> = ["p1.jpg", "v1.mp4", "a1.mp3", "p2.png"]
            .iter()
            .filter_map(|p| MediaEntry::resolve(PathBuf::from(p)))
            .collect();

        assert_eq!(list_position_in(&entries, 3, None), Some((3, 4)));
        assert_eq!(
            list_position_in(&entries, 3, Some(MediaGroup::Photo)),
            Some((1, 2))
        );
        assert_eq!(
            list_position_in(&entries, 1, Some(MediaGroup::Video)),
            Some((0, 1))
        );

        assert_eq!(
            index_after_delete(&entries, 1, Some(MediaGroup::Photo)),
            Some(3)
        );
        assert_eq!(
            index_after_delete(&entries, 4, Some(MediaGroup::Photo)),
            Some(3)
        );
        let no_more_videos: Vec<MediaEntry> = ["p1.jpg", "a1.mp3"]
            .iter()
            .filter_map(|p| MediaEntry::resolve(PathBuf::from(p)))
            .collect();
        assert_eq!(
            index_after_delete(&no_more_videos, 1, Some(MediaGroup::Video)),
            None
        );
    }

    #[test]
    fn scan_directory_media_probes_extensionless_only_when_requested() {
        let dir =
            std::env::temp_dir().join(format!("mediares_dir_scan_extless_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let named = dir.join("photo.png");
        let extless_png = dir.join("cached_photo");
        let extless_txt = dir.join("README");
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00";
        std::fs::write(&named, png).unwrap();
        std::fs::write(&extless_png, png).unwrap();
        std::fs::write(&extless_txt, b"plain readme text").unwrap();

        let without_extless = scan_directory_media(&named, false, false, &|| false);
        assert_eq!(without_extless.len(), 1);
        assert_eq!(without_extless[0].source(), named);

        let with_extless = scan_directory_media(&extless_png, false, true, &|| false);
        let found: Vec<_> = with_extless
            .iter()
            .map(|e| e.source().to_path_buf())
            .collect();
        assert_eq!(found, vec![extless_png.clone(), named.clone()]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn natural_key_orders_leading_zeros_and_large_numbers() {
        let mut names = vec![
            "img10.png",
            "img2.png",
            "img01.png",
            "img1.png",
            "img999999999999999999999999.png",
        ];
        names.sort_by_key(|n| natural_key(n));
        assert_eq!(
            names,
            vec![
                "img1.png",
                "img01.png",
                "img2.png",
                "img10.png",
                "img999999999999999999999999.png",
            ]
        );
    }

    #[test]
    fn set_entry_in_known_list_preserves_dir_revision_and_extensionless_flag() {
        let dir = std::env::temp_dir().join(format!("mediares_set_entry_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("a.png");
        let p2 = dir.join("b.png");
        let tiny = mediares_core::image::DynamicImage::new_rgba8(1, 1);
        tiny.save(&p1).unwrap();
        tiny.save(&p2).unwrap();

        let e1 = MediaEntry::resolve(p1.clone()).unwrap();
        let e2 = MediaEntry::resolve(p2.clone()).unwrap();
        let mut state = ViewerState::test_stub(p1);
        state.dir_files = vec![e1, e2.clone()];
        let rev = state.dir_revision;
        assert!(state.set_entry(e2));
        assert_eq!(state.dir_revision, rev);
        assert_eq!(state.current_idx, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_non_current_audio_queue_entry_keeps_neighbor_selection() {
        let entries: Vec<_> = ["a.mp3", "b.mp3", "c.mp3"]
            .into_iter()
            .filter_map(|p| MediaEntry::resolve(PathBuf::from(p)))
            .collect();
        let mut state = ViewerState::test_stub(PathBuf::from("a.mp3"));
        state.dir_files = entries;
        state.current_idx = 0;

        // Removing index 1 (b.mp3) while index 0 is playing should select the new index 1 (c.mp3),
        // not jump back to current_idx (0).
        assert_eq!(state.edit_media_queue(1, None), Some(1));
        assert_eq!(state.dir_files.len(), 2);
        // Removing the last entry (index 1) should select the previous audio entry (index 0).
        assert_eq!(state.edit_media_queue(1, None), Some(0));
    }

    #[test]
    fn queue_editing_works_uniformly_for_audio_video_and_photo() {
        let dir =
            std::env::temp_dir().join(format!("mediares_photo_queue_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tiny = mediares_core::image::DynamicImage::new_rgba8(1, 1);
        let p1 = dir.join("1.png");
        let p2 = dir.join("2.png");
        let p3 = dir.join("3.png");
        for p in [&p1, &p2, &p3] {
            tiny.save(p).unwrap();
        }

        let entries: Vec<_> = ["a.mp4", "b.mkv", "c.avi"]
            .into_iter()
            .filter_map(|p| MediaEntry::resolve(PathBuf::from(p)))
            .collect();
        let mut state = ViewerState::test_stub(PathBuf::from("a.mp4"));
        state.dir_files = entries;
        state.current_idx = 0;

        assert_eq!(state.edit_media_queue(2, Some(false)), Some(1));
        assert_eq!(state.dir_files[1].source(), Path::new("c.avi"));
        assert_eq!(state.edit_media_queue(1, Some(true)), Some(2));
        assert_eq!(state.dir_files[2].source(), Path::new("c.avi"));
        assert_eq!(state.edit_media_queue(1, None), Some(1));
        assert_eq!(state.dir_files.len(), 2);

        let photos: Vec<_> = [p1.clone(), p2.clone(), p3.clone()]
            .into_iter()
            .filter_map(MediaEntry::resolve)
            .collect();
        let mut photo_state = ViewerState::test_stub(p1.clone());
        photo_state.dir_files = photos;
        photo_state.current_idx = 0;
        // Move 3.png up and down, and move the current photo (1.png) down.
        assert_eq!(photo_state.edit_media_queue(2, Some(false)), Some(1));
        assert_eq!(photo_state.dir_files[1].source(), p3);
        assert_eq!(photo_state.edit_media_queue(0, Some(true)), Some(1));
        assert_eq!(photo_state.current_idx, 1);
        assert_eq!(photo_state.dir_files[1].source(), p1);
        // Remove non-current photo, then remove the currently viewed photo.
        assert_eq!(photo_state.edit_media_queue(0, None), Some(0));
        assert_eq!(photo_state.current_idx, 0);
        assert_eq!(photo_state.dir_files.len(), 2);
        assert_eq!(photo_state.edit_media_queue(0, None), Some(0));
        assert_eq!(photo_state.dir_files.len(), 1);
        assert_eq!(photo_state.dir_files[0].source(), p2);
        // Cannot remove the only remaining photo.
        assert_eq!(photo_state.edit_media_queue(0, None), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
