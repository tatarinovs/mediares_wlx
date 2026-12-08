//! Background frame decoding and timer-driven playback for animated GIF and APNG.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

use mediares_core::exif::ExifInfo;
use mediares_core::image::codecs::gif::GifDecoder;
use mediares_core::image::codecs::png::PngDecoder;
use mediares_core::image::codecs::webp::WebPDecoder;
use mediares_core::image::{AnimationDecoder, DynamicImage, Frames, ImageDecoder, Limits, RgbaImage};
use mediares_core::image_decode::{apply_exif_orientation, MAX_DIMENSION};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer, WM_APP};

use crate::image_cache::{self, DecodedImage};

/// Timer ID for advancing animated GIF frames.
pub const GIF_ANIM_TIMER_ID: usize = 0x4D59;
/// Posted to the viewer window when a decoded animation frame is ready after waiting.
pub const WM_GIF_FRAME: u32 = WM_APP + 0x16;

#[cfg(target_pointer_width = "32")]
const MAX_CACHED_BYTES: usize = 32 * 1024 * 1024;
#[cfg(not(target_pointer_width = "32"))]
const MAX_CACHED_BYTES: usize = 64 * 1024 * 1024;

const MAX_FRAME_BYTES: usize = MAX_CACHED_BYTES / 2;
const STREAM_BUFFER_FRAMES: usize = 4;
const HIDDEN_POLL_MS: u32 = 250;

static NEXT_SESSION: AtomicUsize = AtomicUsize::new(1);

#[derive(Clone)]
struct AnimFrame {
    index: usize,
    image: Arc<DecodedImage>,
    delay_ms: u32,
}

pub enum AnimAction {
    None,
    Frame(Arc<DecodedImage>),
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Caching,
    Cached,
    Streaming,
}

enum WorkerMsg {
    Frame(AnimFrame),
    Streaming,
    Complete,
    Error,
}

#[derive(Clone, Copy)]
enum StreamStart {
    Frame(usize),
    Last,
}

/// Normalizes a GIF frame delay numerator/denominator (in milliseconds) to browser conventions.
pub fn normalize_delay_ms(numer_ms: u32, denom: u32) -> u32 {
    let ms = if denom == 0 {
        0
    } else {
        ((u64::from(numer_ms) + u64::from(denom) / 2) / u64::from(denom)) as u32
    };
    if ms <= 10 {
        100
    } else {
        ms.clamp(20, 60_000)
    }
}

pub struct GifAnimation {
    hwnd: HWND,
    session: usize,
    stop: Arc<AtomicBool>,
    waiting: Arc<AtomicBool>,
    rx: Option<Receiver<WorkerMsg>>,
    frames: Vec<AnimFrame>,
    current: usize,
    started_at: Instant,
    first_frame_scheduled: bool,
    timer_armed: bool,
    paused: bool,
    mode: Mode,
    stream_step_pending: bool,
    stream_history: VecDeque<AnimFrame>,
    stream_position: usize,
    path: PathBuf,
    params: DecodeParams,
}

#[derive(Clone)]
struct DecodeParams {
    background: u32,
    checkerboard: bool,
    orientation: u16,
    exif: Option<ExifInfo>,
    max_cached_bytes: usize,
}

impl GifAnimation {
    pub fn start(
        hwnd: HWND,
        path: &Path,
        background: u32,
        checkerboard: bool,
        orientation: u16,
        exif: Option<ExifInfo>,
    ) -> Self {
        Self::start_with_budget(
            hwnd,
            path,
            DecodeParams {
                background,
                checkerboard,
                orientation,
                exif,
                max_cached_bytes: MAX_CACHED_BYTES,
            },
        )
    }

    fn start_with_budget(hwnd: HWND, path: &Path, params: DecodeParams) -> Self {
        let mut animation = Self {
            hwnd,
            session: 0,
            stop: Arc::new(AtomicBool::new(false)),
            waiting: Arc::new(AtomicBool::new(false)),
            rx: None,
            frames: Vec::new(),
            current: 0,
            started_at: Instant::now(),
            first_frame_scheduled: false,
            timer_armed: false,
            paused: false,
            mode: Mode::Caching,
            stream_step_pending: false,
            stream_history: VecDeque::with_capacity(2),
            stream_position: 0,
            path: path.to_path_buf(),
            params,
        };
        animation.start_worker(None);
        animation
    }

    fn start_worker(&mut self, start: Option<StreamStart>) {
        self.stop.store(true, Ordering::Relaxed);
        // Disconnect the old worker before starting another decode. Its posted messages
        // carry the old session and cannot advance the newly positioned stream.
        self.rx = None;
        let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let waiting = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::sync_channel(STREAM_BUFFER_FRAMES);

        let path = self.path.clone();
        let params = self.params.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let stop_w = stop.clone();
        let waiting_w = waiting.clone();
        let tx_w = tx.clone();
        let spawn = std::thread::Builder::new()
            .name("mediares-anim".into())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    decode_worker(&path, &params, start, &stop_w, |msg| {
                        let sent = tx_w.send(msg).is_ok();
                        wake_ui(hwnd_raw, session, &waiting_w);
                        sent
                    });
                }));
                if res.is_err() {
                    let _ = tx_w.try_send(WorkerMsg::Error);
                    wake_ui(hwnd_raw, session, &waiting_w);
                }
            });

        if spawn.is_err() {
            let _ = tx.try_send(WorkerMsg::Error);
            wake_ui(hwnd_raw, session, &waiting);
        }

        self.session = session;
        self.stop = stop;
        self.waiting = waiting;
        self.rx = Some(rx);
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn frame_info(&self) -> Option<(usize, usize)> {
        if !self.first_frame_scheduled {
            return None;
        }
        match self.mode {
            Mode::Cached => Some((self.current + 1, self.frames.len())),
            Mode::Caching | Mode::Streaming => Some((self.current + 1, 0)),
        }
    }

    pub fn toggle_pause(&mut self) -> bool {
        self.paused = !self.paused;
        if self.paused {
            self.kill_timer();
        } else if self.first_frame_scheduled && !self.stream_step_pending {
            let delay = self
                .frames
                .get(self.current)
                .or_else(|| self.stream_history.get(self.stream_position))
                .map_or(20, |f| f.delay_ms);
            self.arm_timer(delay);
        }
        self.paused
    }

    pub fn step_frame(&mut self, forward: bool) -> AnimAction {
        self.paused = true;
        self.kill_timer();
        if self.mode == Mode::Caching {
            if let Some(stop) = self.drain_caching() {
                return stop;
            }
        }
        if matches!(self.mode, Mode::Cached | Mode::Caching) && !self.frames.is_empty() {
            let len = self.frames.len();
            self.current = if forward {
                (self.current + 1) % len
            } else {
                (self.current + len - 1) % len
            };
            self.first_frame_scheduled = true;
            return AnimAction::Frame(self.frames[self.current].image.clone());
        }
        if self.mode == Mode::Streaming && !self.stream_step_pending {
            self.stream_step_pending = true;
            if forward {
                return self.advance_stream();
            }
            if self.stream_position > 0 {
                self.stream_position -= 1;
                return self.present_stream(self.stream_history[self.stream_position].clone());
            }
            self.frames.clear();
            self.stream_history.clear();
            let start = self
                .current
                .checked_sub(1)
                .map_or(StreamStart::Last, StreamStart::Frame);
            self.start_worker(Some(start));
        }
        AnimAction::None
    }

    fn arm_timer(&mut self, delay_ms: u32) {
        self.timer_armed = true;
        if !self.hwnd.0.is_null() {
            unsafe {
                SetTimer(Some(self.hwnd), GIF_ANIM_TIMER_ID, delay_ms.max(10), None);
            }
        }
    }

    fn kill_timer(&mut self) {
        if self.timer_armed {
            self.timer_armed = false;
            if !self.hwnd.0.is_null() {
                let _ = unsafe { KillTimer(Some(self.hwnd), GIF_ANIM_TIMER_ID) };
            }
        }
    }

    pub fn defer_hidden_tick(&mut self) {
        self.kill_timer();
        self.arm_timer(HIDDEN_POLL_MS);
    }

    /// Drains buffered frames while in `Mode::Caching`. Returns `Some(AnimAction::Stop)` on fatal error.
    fn drain_caching(&mut self) -> Option<AnimAction> {
        while self.mode == Mode::Caching {
            let Some(rx) = &self.rx else {
                break;
            };
            match rx.try_recv() {
                Ok(WorkerMsg::Frame(frame)) => self.frames.push(frame),
                Ok(WorkerMsg::Complete) => {
                    self.mode = Mode::Cached;
                    self.rx = None;
                    break;
                }
                Ok(WorkerMsg::Streaming) => {
                    self.mode = Mode::Streaming;
                    break;
                }
                Ok(WorkerMsg::Error) | Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    if self.frames.len() >= 2 {
                        self.mode = Mode::Cached;
                        break;
                    }
                    return Some(AnimAction::Stop);
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        None
    }

    pub fn on_frame_ready(&mut self, session: usize) -> AnimAction {
        if session != self.session {
            return AnimAction::None;
        }
        self.waiting.store(false, Ordering::Release);

        if self.stream_step_pending {
            return self.advance_stream();
        }
        if !self.first_frame_scheduled {
            if let Some(stop) = self.drain_caching() {
                return stop;
            }
            if self.mode == Mode::Streaming {
                return self.advance_stream();
            }
            if !self.frames.is_empty() {
                self.first_frame_scheduled = true;
                self.current = 0;
                let elapsed = self.started_at.elapsed().as_millis() as u32;
                let remaining = self.frames[0].delay_ms.saturating_sub(elapsed);
                if remaining == 0 && !self.paused {
                    return self.advance();
                }
                let img = self.frames[0].image.clone();
                if !self.paused {
                    self.arm_timer(remaining);
                }
                return AnimAction::Frame(img);
            }
            // No frame decoded yet: arm `waiting` and re-check once to prevent lost wakeups.
            self.waiting.store(true, Ordering::Release);
            if let Some(stop) = self.drain_caching() {
                self.waiting.store(false, Ordering::Release);
                return stop;
            }
            if !self.frames.is_empty() || self.mode == Mode::Streaming {
                self.waiting.store(false, Ordering::Release);
                return self.on_frame_ready(session);
            }
            return AnimAction::None;
        }

        if !self.timer_armed && !self.paused {
            return self.advance();
        }
        if self.mode == Mode::Caching {
            if let Some(stop) = self.drain_caching() {
                return stop;
            }
        }
        AnimAction::None
    }

    pub fn on_timer(&mut self) -> AnimAction {
        self.kill_timer();
        if self.paused {
            return AnimAction::None;
        }
        self.advance()
    }

    fn advance(&mut self) -> AnimAction {
        for _ in 0..2 {
            match self.mode {
                Mode::Cached => {
                    if self.frames.len() < 2 {
                        return AnimAction::Stop;
                    }
                    self.current = (self.current + 1) % self.frames.len();
                    let image = self.frames[self.current].image.clone();
                    let delay_ms = self.frames[self.current].delay_ms;
                    self.arm_timer(delay_ms);
                    return AnimAction::Frame(image);
                }
                Mode::Caching => {
                    if let Some(stop) = self.drain_caching() {
                        return stop;
                    }
                    if self.mode != Mode::Caching {
                        continue;
                    }
                    if self.current + 1 < self.frames.len() {
                        self.current += 1;
                        let image = self.frames[self.current].image.clone();
                        let delay_ms = self.frames[self.current].delay_ms;
                        self.arm_timer(delay_ms);
                        return AnimAction::Frame(image);
                    }
                    // Outran the decoder: mark waiting and re-check once before yielding.
                    self.waiting.store(true, Ordering::Release);
                    if let Some(stop) = self.drain_caching() {
                        self.waiting.store(false, Ordering::Release);
                        return stop;
                    }
                    if self.mode != Mode::Caching || self.current + 1 < self.frames.len() {
                        self.waiting.store(false, Ordering::Release);
                        continue;
                    }
                    return AnimAction::None;
                }
                Mode::Streaming => return self.advance_stream(),
            }
        }
        AnimAction::None
    }

    fn advance_stream(&mut self) -> AnimAction {
        if let Some(frame) = self.stream_history.get(self.stream_position + 1).cloned() {
            self.stream_position += 1;
            return self.present_stream(frame);
        }
        let next = if self.first_frame_scheduled {
            self.current + 1
        } else {
            0
        };
        let frame = if let Some(frame) = self.frames.get(next) {
            frame.clone()
        } else {
            self.frames.clear();
            let Some(rx) = &self.rx else {
                return AnimAction::Stop;
            };
            // Publish the wait before polling to avoid missing the worker's notification.
            self.waiting.store(true, Ordering::Release);
            let result = rx.try_recv();
            if matches!(result, Err(TryRecvError::Empty)) {
                return AnimAction::None;
            }
            self.waiting.store(false, Ordering::Release);
            let Ok(WorkerMsg::Frame(frame)) = result else {
                self.rx = None;
                return AnimAction::Stop;
            };
            frame
        };
        // Keep one preceding frame for an immediate reverse step after playback.
        // Each frame is limited to half the animation cache budget.
        if self.stream_history.len() == 2 {
            self.stream_history.pop_front();
        }
        self.stream_history.push_back(frame.clone());
        self.stream_position = self.stream_history.len() - 1;
        self.present_stream(frame)
    }

    fn present_stream(&mut self, frame: AnimFrame) -> AnimAction {
        self.current = frame.index;
        self.first_frame_scheduled = true;
        self.stream_step_pending = false;
        if !self.paused {
            self.arm_timer(frame.delay_ms);
        }
        AnimAction::Frame(frame.image)
    }
}

impl Drop for GifAnimation {
    fn drop(&mut self) {
        self.kill_timer();
        self.stop.store(true, Ordering::Relaxed);
        // Dropping the receiver immediately unblocks any worker waiting in `tx.send(...)`.
        self.rx = None;
    }
}

fn wake_ui(hwnd_raw: isize, session: usize, waiting: &AtomicBool) {
    if waiting.swap(false, Ordering::AcqRel) && hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut _)),
                WM_GIF_FRAME,
                WPARAM(session),
                LPARAM(0),
            );
        }
    }
}

fn open_anim_frames(path: &Path) -> Option<Frames<'static>> {
    let mut file = File::open(path).ok()?;
    let mut magic = [0u8; 12];
    file.read_exact(&mut magic).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;

    if magic.starts_with(b"GIF87a") || magic.starts_with(b"GIF89a") {
        let mut decoder = GifDecoder::new(BufReader::new(file)).ok()?;
        let (w, h) = decoder.dimensions();
        let frame_bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
        if w == 0 || h == 0 || frame_bytes > MAX_FRAME_BYTES as u64 {
            return None;
        }
        let mut limits = Limits::default();
        limits.max_alloc = Some((MAX_FRAME_BYTES as u64).saturating_mul(3));
        decoder.set_limits(limits).ok()?;
        Some(decoder.into_frames())
    } else if &magic[..8] == b"\x89PNG\r\n\x1a\n" {
        // ApngDecoder holds `previous` + `current` (2x) and temporarily reserves `raw_frame_size` +
        // RGBA8 `source` (2x) simultaneously inside `mix_next_frame`, plus png internal buffers.
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_DIMENSION);
        limits.max_image_height = Some(MAX_DIMENSION);
        limits.max_alloc = Some((MAX_FRAME_BYTES as u64).saturating_mul(5));
        let decoder = PngDecoder::with_limits(BufReader::new(file), limits).ok()?;
        if !decoder.is_apng().ok()? {
            return None;
        }
        let (w, h) = decoder.dimensions();
        let frame_bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
        if w == 0 || h == 0 || frame_bytes > MAX_FRAME_BYTES as u64 {
            return None;
        }
        Some(decoder.apng().ok()?.into_frames())
    } else if &magic[..4] == b"RIFF" && &magic[8..12] == b"WEBP" {
        let mut decoder = WebPDecoder::new(BufReader::new(file)).ok()?;
        if !decoder.has_animation() {
            return None;
        }
        let (w, h) = decoder.dimensions();
        let frame_bytes = u64::from(w).checked_mul(u64::from(h))?.checked_mul(4)?;
        if w == 0 || h == 0 || w > MAX_DIMENSION || h > MAX_DIMENSION || frame_bytes > MAX_FRAME_BYTES as u64 {
            return None;
        }
        let mut limits = Limits::default();
        limits.max_alloc = Some((MAX_FRAME_BYTES as u64).saturating_mul(3));
        decoder.set_limits(limits).ok()?;
        Some(decoder.into_frames())
    } else {
        None
    }
}

fn finish_frame(rgba: RgbaImage, params: &DecodeParams) -> Arc<DecodedImage> {
    let mut img = DynamicImage::ImageRgba8(rgba);
    if params.orientation != 1 {
        apply_exif_orientation(&mut img, params.orientation);
    }
    let mut decoded = image_cache::to_bgra_ex(img, params.background, params.checkerboard, false);
    decoded.exif = params.exif.clone();
    Arc::new(decoded)
}

fn decode_worker(
    path: &Path,
    params: &DecodeParams,
    start: Option<StreamStart>,
    stop: &AtomicBool,
    send: impl Fn(WorkerMsg) -> bool,
) {
    let mut streaming = start.is_some();
    let mut start = start;
    let mut cached_bytes = 0usize;
    while !stop.load(Ordering::Relaxed) {
        let Some(frames) = open_anim_frames(path) else {
            send(WorkerMsg::Error);
            return;
        };
        let start = start.take();
        let mut count = 0;
        let mut last = None;
        for frame in frames {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let Ok(frame) = frame else { break };
            let index = count;
            count += 1;
            match start {
                Some(StreamStart::Frame(first)) if index < first => continue,
                Some(StreamStart::Last) => {
                    last = Some((index, frame));
                    continue;
                }
                _ => {}
            }
            let frame = prepare_frame(index, frame, params);
            if !streaming {
                cached_bytes += frame.image.bgra.len();
                if cached_bytes > params.max_cached_bytes {
                    streaming = true;
                    if !send(WorkerMsg::Streaming) {
                        return;
                    }
                }
            }
            if !send(WorkerMsg::Frame(frame)) {
                return;
            }
        }
        if count < 2 || matches!(start, Some(StreamStart::Frame(first)) if first >= count) {
            send(WorkerMsg::Error);
            return;
        }
        if let Some((index, frame)) = last {
            if !send(WorkerMsg::Frame(prepare_frame(index, frame, params))) {
                return;
            }
        }
        if !streaming {
            send(WorkerMsg::Complete);
            return;
        }
    }
}

fn prepare_frame(
    index: usize,
    frame: mediares_core::image::Frame,
    params: &DecodeParams,
) -> AnimFrame {
    let (num, den) = frame.delay().numer_denom_ms();
    AnimFrame {
        index,
        image: finish_frame(frame.into_buffer(), params),
        delay_ms: normalize_delay_ms(num, den),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediares_core::image::codecs::gif::GifEncoder;
    use mediares_core::image::codecs::png::PngEncoder;
    use mediares_core::image::{Delay, ExtendedColorType, Frame, ImageEncoder, Rgba, RgbaImage};
    use std::time::Duration;

    fn write_test_gif(name: &str, colors: &[[u8; 4]], delay_ms: u32) -> PathBuf {
        let dir = std::env::temp_dir().join("mediares_gif_anim_tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);
        let file = File::create(&path).expect("create test gif");
        let mut encoder = GifEncoder::new(file);
        for &rgba in colors {
            let img = RgbaImage::from_pixel(4, 4, Rgba(rgba));
            let frame = Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1));
            encoder.encode_frame(frame).expect("encode gif frame");
        }
        path
    }

    fn png_crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in kind.iter().chain(data.iter()) {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&png_crc32(kind, data).to_be_bytes());
    }

    fn extract_ihdr_and_idat(png_bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut pos = 8usize;
        let mut ihdr = Vec::new();
        let mut idat = Vec::new();
        while pos + 12 <= png_bytes.len() {
            let len = u32::from_be_bytes(png_bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &png_bytes[pos + 4..pos + 8];
            let data = &png_bytes[pos + 8..pos + 8 + len];
            match kind {
                b"IHDR" => ihdr = data.to_vec(),
                b"IDAT" => idat.extend_from_slice(data),
                b"IEND" => break,
                _ => {}
            }
            pos += 12 + len;
        }
        (ihdr, idat)
    }

    fn push_fctl(out: &mut Vec<u8>, seq: u32, w: u32, h: u32, delay_ms: u16) {
        let mut body = Vec::with_capacity(26);
        body.extend_from_slice(&seq.to_be_bytes());
        body.extend_from_slice(&w.to_be_bytes());
        body.extend_from_slice(&h.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes()); // x_offset
        body.extend_from_slice(&0u32.to_be_bytes()); // y_offset
        body.extend_from_slice(&delay_ms.to_be_bytes());
        body.extend_from_slice(&1000u16.to_be_bytes()); // delay_den
        body.push(0); // dispose_op: None
        body.push(0); // blend_op: Source
        push_png_chunk(out, b"fcTL", &body);
    }

    fn write_test_apng(name: &str, colors: &[[u8; 4]], delay_ms: u16) -> PathBuf {
        let dir = std::env::temp_dir().join("mediares_gif_anim_tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);

        let mut ihdr = Vec::new();
        let mut idats = Vec::with_capacity(colors.len());
        for &rgba in colors {
            let img = RgbaImage::from_pixel(4, 4, Rgba(rgba));
            let mut png_bytes = Vec::new();
            PngEncoder::new(&mut png_bytes)
                .write_image(img.as_raw(), 4, 4, ExtendedColorType::Rgba8)
                .expect("encode png frame");
            let (frame_ihdr, frame_idat) = extract_ihdr_and_idat(&png_bytes);
            if ihdr.is_empty() {
                ihdr = frame_ihdr;
            }
            idats.push(frame_idat);
        }

        let mut apng = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
        push_png_chunk(&mut apng, b"IHDR", &ihdr);
        let mut actl = Vec::with_capacity(8);
        actl.extend_from_slice(&(colors.len() as u32).to_be_bytes());
        actl.extend_from_slice(&0u32.to_be_bytes()); // loop infinitely
        push_png_chunk(&mut apng, b"acTL", &actl);

        let mut seq = 0u32;
        for (idx, idat) in idats.iter().enumerate() {
            push_fctl(&mut apng, seq, 4, 4, delay_ms);
            seq += 1;
            if idx == 0 {
                push_png_chunk(&mut apng, b"IDAT", idat);
            } else {
                let mut fdat = Vec::with_capacity(4 + idat.len());
                fdat.extend_from_slice(&seq.to_be_bytes());
                seq += 1;
                fdat.extend_from_slice(idat);
                push_png_chunk(&mut apng, b"fdAT", &fdat);
            }
        }
        push_png_chunk(&mut apng, b"IEND", &[]);
        std::fs::write(&path, apng).expect("write test apng");
        path
    }

    fn wait_for_frame(mut step: impl FnMut() -> AnimAction) -> Arc<DecodedImage> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match step() {
                AnimAction::Frame(img) => return img,
                AnimAction::Stop => panic!("unexpected Stop from animation"),
                AnimAction::None => {
                    assert!(Instant::now() < deadline, "timed out waiting for gif frame");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    #[test]
    fn delay_normalization() {
        assert_eq!(normalize_delay_ms(0, 1), 100);
        assert_eq!(normalize_delay_ms(10, 1), 100);
        assert_eq!(normalize_delay_ms(10, 0), 100);
        assert_eq!(normalize_delay_ms(15, 1), 20);
        assert_eq!(normalize_delay_ms(50, 1), 50);
        assert_eq!(normalize_delay_ms(120_000, 1), 60_000);
    }

    #[test]
    fn cached_gif_animation_loops_frames() {
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
        ];
        let path = write_test_gif("cached.gif", &colors, 500);
        let mut anim = GifAnimation::start_with_budget(
            HWND(std::ptr::null_mut()),
            &path,
            DecodeParams {
                background: 0,
                checkerboard: false,
                orientation: 1,
                exif: None,
                max_cached_bytes: MAX_CACHED_BYTES,
            },
        );
        let session = anim.session;

        let wakeup_deadline = Instant::now() + Duration::from_secs(5);
        while anim.waiting.load(Ordering::Acquire) {
            assert!(
                Instant::now() < wakeup_deadline,
                "worker never triggered initial UI wakeup"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // First frame ready (with 500 ms frame 0 delay, frame 0 is returned first).
        let f0 = wait_for_frame(|| anim.on_frame_ready(session));
        // Advance through frames 1, 2, then wrap to 0.
        let f1 = wait_for_frame(|| anim.on_timer());
        let f2 = wait_for_frame(|| anim.on_timer());
        let f3 = wait_for_frame(|| anim.on_timer());

        assert_eq!(anim.mode, Mode::Cached);
        assert_eq!(anim.frames.len(), 3);
        assert_eq!(&f0.bgra[..4], &[0, 0, 255, 255]); // red in BGRA
        assert_eq!(&f1.bgra[..4], &[0, 255, 0, 255]); // green in BGRA
        assert_eq!(&f2.bgra[..4], &[255, 0, 0, 255]); // blue in BGRA
        assert_eq!(&f3.bgra[..4], &f0.bgra[..4]);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn streaming_gif_animation_loops_when_over_budget() {
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
        ];
        let path = write_test_gif("streaming.gif", &colors, 500);
        // Each 4x4 frame is 64 bytes; a budget of 96 bytes forces Mode::Streaming on frame 2.
        let mut anim = GifAnimation::start_with_budget(
            HWND(std::ptr::null_mut()),
            &path,
            DecodeParams {
                background: 0,
                checkerboard: false,
                orientation: 1,
                exif: None,
                max_cached_bytes: 96,
            },
        );
        let session = anim.session;

        let f0 = wait_for_frame(|| anim.on_frame_ready(session));
        let mut seen = vec![f0.bgra[..4].to_vec()];
        for _ in 0..5 {
            let f = wait_for_frame(|| anim.on_timer());
            seen.push(f.bgra[..4].to_vec());
        }

        assert_eq!(anim.mode, Mode::Streaming);
        assert!(anim.frames.is_empty());
        let red = [0, 0, 255, 255];
        let green = [0, 255, 0, 255];
        let blue = [255, 0, 0, 255];
        assert_eq!(seen, [red, green, blue, red, green, blue]);
        assert_eq!(anim.frame_info(), Some((3, 0)));

        for expected in [green, red, blue] {
            let old_session = anim.session;
            let action = anim.step_frame(false);
            assert!(anim.is_paused());
            let frame = if expected == green {
                let AnimAction::Frame(frame) = action else {
                    panic!("previous frame should be available immediately");
                };
                frame
            } else {
                assert!(matches!(action, AnimAction::None));
                assert!(matches!(anim.on_frame_ready(old_session), AnimAction::None));
                let new_session = anim.session;
                wait_for_frame(|| anim.on_frame_ready(new_session))
            };
            assert_eq!(&frame.bgra[..4], &expected);
            assert!(matches!(anim.on_timer(), AnimAction::None));
        }
        let session = anim.session;
        let frame = match anim.step_frame(true) {
            AnimAction::Frame(frame) => frame,
            AnimAction::None => wait_for_frame(|| anim.on_frame_ready(session)),
            AnimAction::Stop => panic!("unexpected Stop when stepping forward"),
        };
        assert_eq!(&frame.bgra[..4], &red);
        assert_eq!(anim.frame_info(), Some((1, 0)));
        assert!(!anim.toggle_pause());
        assert_eq!(&wait_for_frame(|| anim.on_timer()).bgra[..4], &green);

        drop(anim);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn cached_apng_animation_loops_frames() {
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
        ];
        let path = write_test_apng("cached.apng", &colors, 500);
        let mut anim = GifAnimation::start_with_budget(
            HWND(std::ptr::null_mut()),
            &path,
            DecodeParams {
                background: 0,
                checkerboard: false,
                orientation: 1,
                exif: None,
                max_cached_bytes: MAX_CACHED_BYTES,
            },
        );
        let session = anim.session;

        let wakeup_deadline = Instant::now() + Duration::from_secs(5);
        while anim.waiting.load(Ordering::Acquire) {
            assert!(
                Instant::now() < wakeup_deadline,
                "worker never triggered initial UI wakeup"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        let f0 = wait_for_frame(|| anim.on_frame_ready(session));
        let f1 = wait_for_frame(|| anim.on_timer());
        let f2 = wait_for_frame(|| anim.on_timer());
        let f3 = wait_for_frame(|| anim.on_timer());

        assert_eq!(anim.mode, Mode::Cached);
        assert_eq!(anim.frames.len(), 3);
        assert_eq!(&f0.bgra[..4], &[0, 0, 255, 255]); // red in BGRA
        assert_eq!(&f1.bgra[..4], &[0, 255, 0, 255]); // green in BGRA
        assert_eq!(&f2.bgra[..4], &[255, 0, 0, 255]); // blue in BGRA
        assert_eq!(&f3.bgra[..4], &f0.bgra[..4]);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn streaming_apng_animation_loops_when_over_budget() {
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
        ];
        let path = write_test_apng("streaming.png", &colors, 40);
        let mut anim = GifAnimation::start_with_budget(
            HWND(std::ptr::null_mut()),
            &path,
            DecodeParams {
                background: 0,
                checkerboard: false,
                orientation: 1,
                exif: None,
                max_cached_bytes: 96,
            },
        );
        let session = anim.session;

        let f0 = wait_for_frame(|| anim.on_frame_ready(session));
        let mut seen = vec![f0.bgra[..4].to_vec()];
        for _ in 0..5 {
            let f = wait_for_frame(|| anim.on_timer());
            seen.push(f.bgra[..4].to_vec());
        }

        assert_eq!(anim.mode, Mode::Streaming);
        assert!(anim.frames.is_empty());
        assert!(seen.iter().any(|px| px == &[0, 0, 255, 255]));
        assert!(seen.iter().any(|px| px == &[0, 255, 0, 255]));
        assert!(seen.iter().any(|px| px == &[255, 0, 0, 255]));

        drop(anim);
        let _ = std::fs::remove_file(path);
    }

    fn write_test_webp(name: &str, colors: &[[u8; 4]], delay_ms: u32) -> PathBuf {
        use mediares_core::image::codecs::webp::WebPEncoder;

        let dir = std::env::temp_dir().join("mediares_gif_anim_tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(name);

        let push_chunk = |out: &mut Vec<u8>, fourcc: &[u8; 4], body: &[u8]| {
            out.extend_from_slice(fourcc);
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(body);
            if body.len() & 1 != 0 {
                out.push(0);
            }
        };

        let mut chunks = Vec::new();
        // VP8X: flags = animation (0x02), 4x4 canvas (stored as value - 1 = 3).
        let mut vp8x = [0u8; 10];
        vp8x[0] = 0x02;
        vp8x[4..7].copy_from_slice(&3u32.to_le_bytes()[..3]);
        vp8x[7..10].copy_from_slice(&3u32.to_le_bytes()[..3]);
        push_chunk(&mut chunks, b"VP8X", &vp8x);
        push_chunk(&mut chunks, b"ANIM", &[0, 0, 0, 0, 0, 0]);

        for &rgba in colors {
            let img = RgbaImage::from_pixel(4, 4, Rgba(rgba));
            let mut single = Vec::new();
            WebPEncoder::new_lossless(&mut single)
                .write_image(img.as_raw(), 4, 4, ExtendedColorType::Rgba8)
                .expect("encode webp frame");
            let mut anmf = Vec::new();
            anmf.extend_from_slice(&[0; 6]); // x/2, y/2 = 0
            anmf.extend_from_slice(&3u32.to_le_bytes()[..3]); // w-1
            anmf.extend_from_slice(&3u32.to_le_bytes()[..3]); // h-1
            anmf.extend_from_slice(&delay_ms.to_le_bytes()[..3]);
            anmf.push(0x02); // blend=none, dispose=none
            anmf.extend_from_slice(&single[12..]); // inner VP8L chunk
            push_chunk(&mut chunks, b"ANMF", &anmf);
        }

        let mut webp = Vec::with_capacity(12 + chunks.len());
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(&chunks);
        std::fs::write(&path, webp).expect("write test webp");
        path
    }

    #[test]
    fn cached_webp_animation_and_pause_stepping() {
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
        ];
        let path = write_test_webp("cached.webp", &colors, 500);
        let mut anim = GifAnimation::start_with_budget(
            HWND(std::ptr::null_mut()),
            &path,
            DecodeParams {
                background: 0,
                checkerboard: false,
                orientation: 1,
                exif: None,
                max_cached_bytes: MAX_CACHED_BYTES,
            },
        );
        let session = anim.session;

        let wakeup_deadline = Instant::now() + Duration::from_secs(5);
        while anim.waiting.load(Ordering::Acquire) {
            assert!(Instant::now() < wakeup_deadline);
            std::thread::sleep(Duration::from_millis(5));
        }

        let f0 = wait_for_frame(|| anim.on_frame_ready(session));
        assert_eq!(&f0.bgra[..4], &[0, 0, 255, 255]); // red in BGRA

        // Wait briefly for caching to complete so step_frame sees all 3 frames.
        let cache_deadline = Instant::now() + Duration::from_secs(5);
        while anim.mode == Mode::Caching && Instant::now() < cache_deadline {
            let _ = anim.drain_caching();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(anim.mode, Mode::Cached);

        assert!(anim.toggle_pause());
        assert!(matches!(anim.on_timer(), AnimAction::None));

        let AnimAction::Frame(f1) = anim.step_frame(true) else {
            panic!("expected next frame");
        };
        assert_eq!(&f1.bgra[..4], &[0, 255, 0, 255]); // green
        assert_eq!(anim.frame_info(), Some((2, 3)));

        let AnimAction::Frame(f0_back) = anim.step_frame(false) else {
            panic!("expected previous frame");
        };
        assert_eq!(&f0_back.bgra[..4], &[0, 0, 255, 255]); // red
        assert_eq!(anim.frame_info(), Some((1, 3)));

        assert!(!anim.toggle_pause());
        let _ = std::fs::remove_file(path);
    }
}
