//! Background frame decoding and timer-driven playback for animated GIFs.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

use mediares_core::image::codecs::gif::GifDecoder;
use mediares_core::image::{AnimationDecoder, DynamicImage, Frames, ImageDecoder, Limits};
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

pub struct AnimFrame {
    pub image: Arc<DecodedImage>,
    pub delay_ms: u32,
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
    mode: Mode,
}

impl GifAnimation {
    pub fn start(hwnd: HWND, path: &Path, background: u32) -> Self {
        Self::start_with_budget(hwnd, path, background, MAX_CACHED_BYTES)
    }

    fn start_with_budget(hwnd: HWND, path: &Path, background: u32, max_cached_bytes: usize) -> Self {
        let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let waiting = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::sync_channel(STREAM_BUFFER_FRAMES);

        let path = path.to_path_buf();
        let hwnd_raw = hwnd.0 as isize;
        let stop_w = stop.clone();
        let waiting_w = waiting.clone();
        let tx_w = tx.clone();
        let spawn = std::thread::Builder::new()
            .name("mediares-gif".into())
            .spawn(move || {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    decode_worker(
                        &path,
                        background,
                        max_cached_bytes,
                        hwnd_raw,
                        session,
                        &stop_w,
                        &waiting_w,
                        &tx_w,
                    );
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

        Self {
            hwnd,
            session,
            stop,
            waiting,
            rx: Some(rx),
            frames: Vec::new(),
            current: 0,
            started_at: Instant::now(),
            first_frame_scheduled: false,
            timer_armed: false,
            mode: Mode::Caching,
        }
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
                    self.frames.clear();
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

        if !self.first_frame_scheduled {
            if let Some(stop) = self.drain_caching() {
                return stop;
            }
            if matches!(self.mode, Mode::Caching | Mode::Cached) && !self.frames.is_empty() {
                self.first_frame_scheduled = true;
                self.current = 0;
                let elapsed = self.started_at.elapsed().as_millis() as u32;
                let remaining = self.frames[0].delay_ms.saturating_sub(elapsed);
                if remaining == 0 {
                    return self.advance();
                }
                let img = self.frames[0].image.clone();
                self.arm_timer(remaining);
                return AnimAction::Frame(img);
            }
            if self.mode == Mode::Streaming {
                self.first_frame_scheduled = true;
                return self.advance();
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

        if !self.timer_armed {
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
                Mode::Streaming => {
                    loop {
                        let Some(rx) = &self.rx else {
                            return AnimAction::Stop;
                        };
                        match rx.try_recv() {
                            Ok(WorkerMsg::Frame(frame)) => {
                                self.arm_timer(frame.delay_ms);
                                return AnimAction::Frame(frame.image);
                            }
                            Ok(WorkerMsg::Streaming | WorkerMsg::Complete) => continue,
                            Ok(WorkerMsg::Error) | Err(TryRecvError::Disconnected) => {
                                self.rx = None;
                                return AnimAction::Stop;
                            }
                            Err(TryRecvError::Empty) => {
                                self.waiting.store(true, Ordering::Release);
                                match rx.try_recv() {
                                    Ok(WorkerMsg::Frame(frame)) => {
                                        self.waiting.store(false, Ordering::Release);
                                        self.arm_timer(frame.delay_ms);
                                        return AnimAction::Frame(frame.image);
                                    }
                                    Ok(WorkerMsg::Streaming | WorkerMsg::Complete) => {
                                        self.waiting.store(false, Ordering::Release);
                                        continue;
                                    }
                                    Ok(WorkerMsg::Error) | Err(TryRecvError::Disconnected) => {
                                        self.waiting.store(false, Ordering::Release);
                                        self.rx = None;
                                        return AnimAction::Stop;
                                    }
                                    Err(TryRecvError::Empty) => return AnimAction::None,
                                }
                            }
                        }
                    }
                }
            }
        }
        AnimAction::None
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

fn open_gif_frames(path: &Path) -> Option<Frames<'static>> {
    let file = File::open(path).ok()?;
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
}

#[allow(clippy::too_many_arguments)]
fn decode_worker(
    path: &Path,
    background: u32,
    max_cached_bytes: usize,
    hwnd_raw: isize,
    session: usize,
    stop: &AtomicBool,
    waiting: &AtomicBool,
    tx: &SyncSender<WorkerMsg>,
) {
    let Some(frames) = open_gif_frames(path) else {
        let _ = tx.send(WorkerMsg::Error);
        wake_ui(hwnd_raw, session, waiting);
        return;
    };

    let mut frame_count = 0usize;
    let mut cached_bytes = 0usize;
    let mut streaming = false;

    for frame in frames {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(frame) = frame else {
            break;
        };
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let (num, den) = frame.delay().numer_denom_ms();
        let delay_ms = normalize_delay_ms(num, den);
        let rgba = frame.into_buffer();
        let image = Arc::new(image_cache::to_bgra(
            DynamicImage::ImageRgba8(rgba),
            background,
            false,
        ));
        cached_bytes = cached_bytes.saturating_add(image.bgra.len());
        if !streaming && cached_bytes > max_cached_bytes {
            streaming = true;
            if tx.send(WorkerMsg::Streaming).is_err() {
                return;
            }
            wake_ui(hwnd_raw, session, waiting);
        }
        frame_count += 1;
        if tx.send(WorkerMsg::Frame(AnimFrame { image, delay_ms })).is_err() {
            return;
        }
        wake_ui(hwnd_raw, session, waiting);
    }

    if stop.load(Ordering::Relaxed) {
        return;
    }
    if frame_count <= 1 {
        let _ = tx.send(WorkerMsg::Error);
        wake_ui(hwnd_raw, session, waiting);
        return;
    }
    if !streaming {
        let _ = tx.send(WorkerMsg::Complete);
        wake_ui(hwnd_raw, session, waiting);
        return;
    }

    // Over-budget animation: stream frames sequentially forever from reopened decoders.
    while !stop.load(Ordering::Relaxed) {
        let Some(frames) = open_gif_frames(path) else {
            let _ = tx.send(WorkerMsg::Error);
            wake_ui(hwnd_raw, session, waiting);
            return;
        };
        let mut produced = 0usize;
        for frame in frames {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let Ok(frame) = frame else {
                break;
            };
            let (num, den) = frame.delay().numer_denom_ms();
            let delay_ms = normalize_delay_ms(num, den);
            let rgba = frame.into_buffer();
            let image = Arc::new(image_cache::to_bgra(
                DynamicImage::ImageRgba8(rgba),
                background,
                false,
            ));
            produced += 1;
            if tx.send(WorkerMsg::Frame(AnimFrame { image, delay_ms })).is_err() {
                return;
            }
            wake_ui(hwnd_raw, session, waiting);
        }
        if produced == 0 {
            let _ = tx.send(WorkerMsg::Error);
            wake_ui(hwnd_raw, session, waiting);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mediares_core::image::codecs::gif::GifEncoder;
    use mediares_core::image::{Delay, Frame, Rgba, RgbaImage};
    use std::path::PathBuf;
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
            0,
            MAX_CACHED_BYTES,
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
        let path = write_test_gif("streaming.gif", &colors, 40);
        // Each 4x4 frame is 64 bytes; a budget of 96 bytes forces Mode::Streaming on frame 2.
        let mut anim = GifAnimation::start_with_budget(HWND(std::ptr::null_mut()), &path, 0, 96);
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
}
