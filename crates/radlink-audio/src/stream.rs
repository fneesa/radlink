//! Capture and playback streams with an honest state: `Active` only while samples really flow.
//!
//! Capture and playback are separate [`StreamSession`]s. A session owns at most one open stream,
//! is driven by [`StreamSession::poll`] (from its own thread, never from an HTTP handler) and
//! reconnects with a bounded backoff. Opening a device can block, so do not poll while holding a
//! lock that PTT needs.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};

use crate::analysis::{analyze, LevelReading, RingBuffer, SilenceDetector};
use crate::devices::AudioError;

/// No samples for this long means the stream is dead, whatever the driver says.
pub const STALL: Duration = Duration::from_secs(2);
/// Longest audio the playback queue holds; also its worst-case added latency.
pub const MAX_QUEUE_MS: u32 = 500;
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const SILENCE_DBFS: f32 = -60.0;
const SILENCE_HOLD_MS: u32 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Samples were lost, the stream continues.
    Xrun,
    /// The stream is unusable and must be reopened.
    Fatal(String),
}

/// Interleaved samples, their format, and the device latency if the backend knows it.
pub type CaptureFn = Box<dyn FnMut(&[f32], StreamFormat, Option<Duration>) + Send>;
pub type PlaybackFn = Box<dyn FnMut(&mut [f32], StreamFormat, Option<Duration>) + Send>;
/// Mono samples and their rate. Called where the samples arrive, so it must not wait.
pub type ListenFn = Box<dyn FnMut(&[f32], u32) + Send>;
pub type EventFn = Box<dyn FnMut(StreamEvent) + Send>;

/// An open, running stream. Dropping the handle closes it.
pub struct OpenStream {
    pub handle: Box<dyn Any>,
    pub format: StreamFormat,
}

pub trait StreamBackend {
    fn open_capture(&self, device_id: &str, data: CaptureFn, event: EventFn) -> Result<OpenStream, AudioError>;
    fn open_playback(&self, device_id: &str, data: PlaybackFn, event: EventFn) -> Result<OpenStream, AudioError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamState {
    /// No device selected.
    Stopped,
    /// Opened, but no samples yet.
    Starting,
    Active,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamMetrics {
    pub state: StreamState,
    /// Level of the newest block; `None` until samples arrive.
    pub level: Option<LevelReading>,
    pub silent: bool,
    pub clipped_blocks: u64,
    /// Interleaved samples divided by channels, since the session was created.
    pub frames: u64,
    pub overruns: u64,
    pub underruns: u64,
    /// Capture: device latency. Playback: queued audio plus device latency.
    pub latency_ms: Option<f32>,
    pub reconnects: u64,
    pub last_error: Option<String>,
}

/// The newest captured audio, mixed down to mono and without gaps.
#[derive(Debug, Clone, PartialEq)]
pub struct RecentAudio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

/// Totals that survive a reconnect. Atomic so the audio callback never waits for a reader.
#[derive(Default)]
struct Counters {
    frames: AtomicU64,
    clipped: AtomicU64,
    overruns: AtomicU64,
    underruns: AtomicU64,
}

/// State of one opened stream. A reopened stream gets a new one, so late callbacks of the old
/// stream cannot touch it.
struct Live {
    level: Option<LevelReading>,
    silence: SilenceDetector,
    silent: bool,
    device_latency: Option<Duration>,
    queue: Option<RingBuffer>,
    /// Queued audio is being played; running dry now is an underrun.
    playing: bool,
    fatal: Option<String>,
    recent: VecDeque<f32>,
    recent_rate: u32,
}

impl Live {
    fn remember(&mut self, samples: &[f32], f: StreamFormat, keep: Duration) {
        self.recent_rate = f.sample_rate;
        self.recent.extend(mix(samples, f));
        let max = (keep.as_secs_f64() * f.sample_rate as f64) as usize;
        let extra = self.recent.len().saturating_sub(max);
        self.recent.drain(..extra);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Interleaved samples to mono.
fn mix(samples: &[f32], f: StreamFormat) -> impl Iterator<Item = f32> + '_ {
    let channels = f.channels.max(1) as usize;
    samples.chunks_exact(channels).map(move |c| c.iter().sum::<f32>() / channels as f32)
}

fn block_ms(samples: usize, f: StreamFormat) -> u32 {
    (samples as u64 * 1000 / (f.sample_rate.max(1) as u64 * f.channels.max(1) as u64)) as u32
}

struct Opened {
    /// Closes the stream when dropped.
    _handle: Box<dyn Any>,
    live: Arc<Mutex<Live>>,
    counters: Arc<Counters>,
    last_frames: u64,
    last_progress: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Capture,
    Playback,
}

pub struct StreamSession {
    backend: Box<dyn StreamBackend>,
    kind: Kind,
    /// How much recent audio to keep; zero keeps none.
    keep: Duration,
    /// Shared by the streams that are opened one after the other.
    listener: Option<Arc<Mutex<ListenFn>>>,
    device: Option<String>,
    state: StreamState,
    open: Option<Opened>,
    /// Totals of streams that are already closed.
    past: [u64; 4],
    failures: u32,
    retry_at: Option<Instant>,
    was_active: bool,
    reconnects: u64,
    last_error: Option<String>,
}

impl StreamSession {
    pub fn capture(backend: Box<dyn StreamBackend>) -> Self {
        Self::new(backend, Kind::Capture)
    }
    pub fn playback(backend: Box<dyn StreamBackend>) -> Self {
        Self::new(backend, Kind::Playback)
    }
    fn new(backend: Box<dyn StreamBackend>, kind: Kind) -> Self {
        Self {
            backend,
            kind,
            keep: Duration::ZERO,
            listener: None,
            device: None,
            state: StreamState::Stopped,
            open: None,
            past: [0; 4],
            failures: 0,
            retry_at: None,
            was_active: false,
            reconnects: 0,
            last_error: None,
        }
    }

    /// Also keeps the newest `window` of captured audio for [`StreamSession::recent`].
    pub fn keep_recent(mut self, window: Duration) -> Self {
        self.keep = window;
        self
    }

    /// Hands over all captured audio, mixed down to mono.
    pub fn listen(mut self, f: ListenFn) -> Self {
        self.listener = Some(Arc::new(Mutex::new(f)));
        self
    }

    /// The kept audio, or `None` if there is none or the stream is not active.
    pub fn recent(&self) -> Option<RecentAudio> {
        let o = self.open.as_ref().filter(|_| self.state == StreamState::Active)?;
        let g = lock(&o.live);
        (!g.recent.is_empty())
            .then(|| RecentAudio { samples: g.recent.iter().copied().collect(), sample_rate: g.recent_rate })
    }

    /// Forgets the kept audio, so that later readings contain nothing older than this call.
    pub fn clear_recent(&mut self) {
        if let Some(o) = &self.open {
            lock(&o.live).recent.clear();
        }
    }

    /// Selects the device by its backend ID. A change closes the current stream at once.
    pub fn set_device(&mut self, id: Option<&str>) {
        if self.device.as_deref() == id {
            return;
        }
        self.close();
        self.device = id.map(str::to_string);
        self.state = StreamState::Stopped;
        self.failures = 0;
        self.retry_at = None;
        self.was_active = false;
    }

    /// Time until the next reconnect attempt, if one is scheduled.
    pub fn retry_in(&self, now: Instant) -> Option<Duration> {
        self.retry_at.map(|t| t.saturating_duration_since(now))
    }

    fn close(&mut self) {
        if let Some(o) = self.open.take() {
            for (sum, n) in self.past.iter_mut().zip(totals(&o.counters)) {
                *sum += n;
            }
        }
    }

    fn fail(&mut self, now: Instant, message: String) {
        // Closed before any retry, so two streams never overlap.
        self.close();
        let wait = Duration::from_secs(1 << self.failures.min(5)).min(MAX_BACKOFF);
        self.failures += 1;
        self.retry_at = Some(now + wait);
        self.last_error = Some(message.clone());
        self.state = StreamState::Failed(message);
    }

    /// Opens, checks or reopens the stream. Call it a few times per second.
    pub fn poll(&mut self, now: Instant) -> &StreamState {
        let Some(device) = self.device.clone() else {
            return &self.state;
        };
        if let Some(o) = &mut self.open {
            let frames = o.counters.frames.load(Ordering::Relaxed);
            let fatal = lock(&o.live).fatal.take();
            if let Some(m) = fatal {
                self.fail(now, m);
            } else if frames != o.last_frames {
                o.last_frames = frames;
                o.last_progress = now;
                if self.state != StreamState::Active {
                    self.reconnects += self.was_active as u64;
                    self.was_active = true;
                    self.failures = 0;
                    self.state = StreamState::Active;
                }
            } else if now.saturating_duration_since(o.last_progress) >= STALL {
                self.fail(now, format!("no samples for {} s", STALL.as_secs()));
            }
        } else if self.retry_at.is_none_or(|t| now >= t) {
            match self.open_stream(&device, now) {
                Ok(o) => {
                    self.open = Some(o);
                    self.retry_at = None;
                    self.state = StreamState::Starting;
                }
                Err(AudioError::Backend(m)) => self.fail(now, m),
            }
        }
        &self.state
    }

    fn open_stream(&self, device: &str, now: Instant) -> Result<Opened, AudioError> {
        let live = Arc::new(Mutex::new(Live {
            level: None,
            silence: SilenceDetector::new(SILENCE_DBFS, SILENCE_HOLD_MS),
            silent: false,
            device_latency: None,
            queue: None,
            playing: false,
            fatal: None,
            recent: VecDeque::new(),
            recent_rate: 0,
        }));
        let counters = Arc::new(Counters::default());
        // Samples are missing since the last kept block.
        let gap = Arc::new(AtomicBool::new(false));
        let keep = self.keep;
        let (listener, mut mono) = (self.listener.clone(), Vec::new());
        let (l, c) = (live.clone(), counters.clone());
        let event: EventFn = {
            let (l, c, gap, kind) = (live.clone(), counters.clone(), gap.clone(), self.kind);
            Box::new(move |e| match e {
                StreamEvent::Xrun if kind == Kind::Capture => {
                    gap.store(true, Ordering::Relaxed);
                    c.overruns.fetch_add(1, Ordering::Relaxed);
                }
                StreamEvent::Xrun => {
                    c.underruns.fetch_add(1, Ordering::Relaxed);
                }
                StreamEvent::Fatal(m) => lock(&l).fatal = Some(m),
            })
        };
        let opened = match self.kind {
            Kind::Capture => self.backend.open_capture(
                device,
                Box::new(move |samples, format, latency| {
                    if let Some(f) = &listener {
                        mono.clear();
                        mono.extend(mix(samples, format));
                        lock(f)(&mono, format.sample_rate);
                    }
                    let reading = analyze(samples);
                    c.clipped.fetch_add(reading.clipped as u64, Ordering::Relaxed);
                    // If a reader holds the lock, this block's level is skipped and the kept
                    // audio restarts.
                    if let Ok(mut g) = l.try_lock() {
                        g.silent = g.silence.feed(&reading, block_ms(samples.len(), format));
                        g.level = Some(reading);
                        g.device_latency = latency;
                        if !keep.is_zero() {
                            if gap.swap(false, Ordering::Relaxed) {
                                g.recent.clear();
                            }
                            g.remember(samples, format, keep);
                        }
                    } else {
                        gap.store(true, Ordering::Relaxed);
                    }
                    c.frames.fetch_add((samples.len() / format.channels.max(1) as usize) as u64, Ordering::Relaxed);
                }),
                event,
            )?,
            Kind::Playback => self.backend.open_playback(
                device,
                Box::new(move |out, format, latency| {
                    out.fill(0.0);
                    match l.try_lock() {
                        Ok(mut g) => {
                            g.device_latency = latency;
                            let g = &mut *g;
                            if let Some(q) = &mut g.queue {
                                g.playing |= !q.is_empty();
                                if g.playing {
                                    let before = q.underruns;
                                    q.pop_into(out);
                                    if q.underruns != before {
                                        g.playing = false;
                                        c.underruns.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                            g.level = Some(analyze(out));
                        }
                        Err(_) => {
                            c.underruns.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    c.frames.fetch_add((out.len() / format.channels.max(1) as usize) as u64, Ordering::Relaxed);
                }),
                event,
            )?,
        };
        if self.kind == Kind::Playback {
            let f = opened.format;
            let capacity = f.sample_rate as usize * f.channels as usize * MAX_QUEUE_MS as usize / 1000;
            lock(&live).queue = Some(RingBuffer::new(capacity, f.sample_rate, f.channels));
        }
        Ok(Opened { _handle: opened.handle, live, counters, last_frames: 0, last_progress: now })
    }

    /// Queues interleaved samples for playback and returns how many fit. The rest is dropped and
    /// counted as one overrun. Always 0 for capture sessions or while no stream is open.
    pub fn queue(&mut self, samples: &[f32]) -> usize {
        let Some(o) = &self.open else { return 0 };
        let mut g = lock(&o.live);
        let Some(q) = &mut g.queue else { return 0 };
        let before = q.overruns;
        q.push(samples);
        let dropped = (q.overruns - before) as usize;
        if dropped > 0 {
            o.counters.overruns.fetch_add(1, Ordering::Relaxed);
        }
        samples.len() - dropped
    }

    pub fn metrics(&self) -> StreamMetrics {
        let mut t = self.past;
        let (mut level, mut silent, mut latency_ms) = (None, false, None);
        if let Some(o) = &self.open {
            for (sum, n) in t.iter_mut().zip(totals(&o.counters)) {
                *sum += n;
            }
            let g = lock(&o.live);
            level = g.level;
            silent = g.silent;
            let device = g.device_latency.map(|d| d.as_secs_f32() * 1000.0);
            latency_ms = match &g.queue {
                Some(q) => Some(q.latency_ms() + device.unwrap_or(0.0)),
                None => device,
            };
        }
        StreamMetrics {
            state: self.state.clone(),
            level,
            silent,
            frames: t[0],
            clipped_blocks: t[1],
            overruns: t[2],
            underruns: t[3],
            latency_ms,
            reconnects: self.reconnects,
            last_error: self.last_error.clone(),
        }
    }
}

fn totals(c: &Counters) -> [u64; 4] {
    [&c.frames, &c.clipped, &c.overruns, &c.underruns].map(|a| a.load(Ordering::Relaxed))
}

/// Real devices through CPAL (ALSA on Linux, WASAPI on Windows), using the device's default format.
pub struct CpalBackend;

fn backend_err(e: impl std::fmt::Display) -> AudioError {
    AudioError::Backend(e.to_string())
}

fn cpal_event(mut event: EventFn) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e| match e.kind() {
        ErrorKind::Xrun => event(StreamEvent::Xrun),
        // Informational: the stream keeps running.
        ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged => {}
        _ => event(StreamEvent::Fatal(e.to_string())),
    }
}

/// Never falls back to a default device: the wrong soundcard could belong to another radio.
fn find_device(id: &str) -> Result<cpal::Device, AudioError> {
    let id = id.parse::<cpal::DeviceId>().map_err(|e| AudioError::Backend(format!("bad device id {id:?}: {e}")))?;
    cpal::default_host().device_by_id(&id).ok_or_else(|| AudioError::Backend(format!("device {id} not found")))
}

/// CPAL's default on ALSA is the driver's smallest usual buffer, often 2 x 5 ms. That loses most of
/// the audio in a virtual machine or on a busy computer. Windows chooses a sound size by itself.
fn with_buffer(supported: &cpal::SupportedStreamConfig) -> cpal::StreamConfig {
    let mut c = supported.config();
    if let (true, cpal::SupportedBufferSize::Range { min, max }) = (cfg!(target_os = "linux"), supported.buffer_size())
    {
        c.buffer_size = cpal::BufferSize::Fixed(period_frames(c.sample_rate, *min, *max));
    }
    c
}

/// 20 ms per block; the driver keeps two of them.
fn period_frames(sample_rate: u32, min: u32, max: u32) -> u32 {
    (sample_rate / 50).min(max).max(min)
}

/// Calls a generic function with the Rust type of a CPAL sample format.
macro_rules! with_sample_type {
    ($format:expr, $f:ident ( $($arg:expr),* )) => {
        match $format {
            SampleFormat::I8 => $f::<i8>($($arg),*),
            SampleFormat::I16 => $f::<i16>($($arg),*),
            SampleFormat::I24 => $f::<cpal::I24>($($arg),*),
            SampleFormat::I32 => $f::<i32>($($arg),*),
            SampleFormat::U8 => $f::<u8>($($arg),*),
            SampleFormat::U16 => $f::<u16>($($arg),*),
            SampleFormat::U32 => $f::<u32>($($arg),*),
            SampleFormat::F32 => $f::<f32>($($arg),*),
            SampleFormat::F64 => $f::<f64>($($arg),*),
            other => Err(AudioError::Backend(format!("unsupported sample format {other}"))),
        }
    };
}

fn open_input<T>(
    dev: &cpal::Device,
    cfg: cpal::StreamConfig,
    f: StreamFormat,
    mut data: CaptureFn,
    event: EventFn,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut buf = Vec::new();
    dev.build_input_stream::<T, _, _>(
        cfg,
        move |samples, info| {
            buf.clear();
            buf.extend(samples.iter().map(|s| f32::from_sample_(*s)));
            let ts = info.timestamp();
            data(&buf, f, ts.callback.checked_duration_since(ts.capture));
        },
        cpal_event(event),
        None,
    )
    .map_err(backend_err)
}

fn open_output<T>(
    dev: &cpal::Device,
    cfg: cpal::StreamConfig,
    f: StreamFormat,
    mut data: PlaybackFn,
    event: EventFn,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    let mut buf = Vec::new();
    dev.build_output_stream::<T, _, _>(
        cfg,
        move |out, info| {
            buf.resize(out.len(), 0.0);
            let ts = info.timestamp();
            data(&mut buf, f, ts.playback.checked_duration_since(ts.callback));
            for (o, s) in out.iter_mut().zip(&buf) {
                *o = T::from_sample_(*s);
            }
        },
        cpal_event(event),
        None,
    )
    .map_err(backend_err)
}

impl StreamBackend for CpalBackend {
    fn open_capture(&self, device_id: &str, data: CaptureFn, event: EventFn) -> Result<OpenStream, AudioError> {
        let dev = find_device(device_id)?;
        let supported = dev.default_input_config().map_err(backend_err)?;
        let format = StreamFormat { sample_rate: supported.sample_rate(), channels: supported.channels() };
        let stream = with_sample_type!(
            supported.sample_format(),
            open_input(&dev, with_buffer(&supported), format, data, event)
        )?;
        stream.play().map_err(backend_err)?;
        Ok(OpenStream { handle: Box::new(stream), format })
    }

    fn open_playback(&self, device_id: &str, data: PlaybackFn, event: EventFn) -> Result<OpenStream, AudioError> {
        let dev = find_device(device_id)?;
        let supported = dev.default_output_config().map_err(backend_err)?;
        let format = StreamFormat { sample_rate: supported.sample_rate(), channels: supported.channels() };
        let stream = with_sample_type!(
            supported.sample_format(),
            open_output(&dev, with_buffer(&supported), format, data, event)
        )?;
        stream.play().map_err(backend_err)?;
        Ok(OpenStream { handle: Box::new(stream), format })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const FMT: StreamFormat = StreamFormat { sample_rate: 48_000, channels: 1 };

    #[derive(Default)]
    struct FakeState {
        open_now: usize,
        max_open: usize,
        opened: usize,
        refuse: Option<String>,
        capture: Option<CaptureFn>,
        playback: Option<PlaybackFn>,
        event: Option<EventFn>,
    }
    /// Synthetic backend: the test drives the callbacks. Not hardware evidence.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<FakeState>>);
    struct FakeHandle(Arc<Mutex<FakeState>>);
    impl Drop for FakeHandle {
        fn drop(&mut self) {
            self.0.lock().unwrap().open_now -= 1;
        }
    }
    impl Fake {
        fn open(&self) -> Result<OpenStream, AudioError> {
            let mut s = self.0.lock().unwrap();
            if let Some(m) = &s.refuse {
                return Err(AudioError::Backend(m.clone()));
            }
            s.open_now += 1;
            s.opened += 1;
            s.max_open = s.max_open.max(s.open_now);
            Ok(OpenStream { handle: Box::new(FakeHandle(self.0.clone())), format: FMT })
        }
        fn capture(&self, samples: &[f32]) {
            (self.0.lock().unwrap().capture.as_mut().unwrap())(samples, FMT, Some(Duration::from_millis(7)));
        }
        fn play(&self, n: usize) -> Vec<f32> {
            let mut out = vec![9.0; n];
            (self.0.lock().unwrap().playback.as_mut().unwrap())(&mut out, FMT, None);
            out
        }
        fn emit(&self, e: StreamEvent) {
            (self.0.lock().unwrap().event.as_mut().unwrap())(e);
        }
        fn counts(&self) -> (usize, usize, usize) {
            let s = self.0.lock().unwrap();
            (s.open_now, s.max_open, s.opened)
        }
    }
    impl StreamBackend for Fake {
        fn open_capture(&self, _id: &str, data: CaptureFn, event: EventFn) -> Result<OpenStream, AudioError> {
            let o = self.open()?;
            let mut s = self.0.lock().unwrap();
            (s.capture, s.event) = (Some(data), Some(event));
            Ok(o)
        }
        fn open_playback(&self, _id: &str, data: PlaybackFn, event: EventFn) -> Result<OpenStream, AudioError> {
            let o = self.open()?;
            let mut s = self.0.lock().unwrap();
            (s.playback, s.event) = (Some(data), Some(event));
            Ok(o)
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }
    fn capture() -> (Fake, StreamSession, Instant) {
        let f = Fake::default();
        let s = StreamSession::capture(Box::new(f.clone()));
        (f, s, Instant::now())
    }

    #[test]
    fn an_opened_stream_is_not_active_until_samples_arrive() {
        let (f, mut s, t) = capture();
        assert_eq!(s.poll(t), &StreamState::Stopped);
        s.set_device(Some("a"));
        assert_eq!(s.poll(t), &StreamState::Starting);
        f.capture(&[0.5; 480]);
        assert_eq!(s.poll(t), &StreamState::Active);
    }

    #[test]
    fn a_stream_that_never_delivers_or_stalls_becomes_failed() {
        let (f, mut s, t) = capture();
        s.set_device(Some("a"));
        s.poll(t);
        assert!(matches!(s.poll(t + STALL), StreamState::Failed(_)));
        assert_eq!(f.counts().0, 0, "a failed stream is closed");
        let t = t + secs(60);
        s.poll(t);
        f.capture(&[0.1; 480]);
        s.poll(t);
        assert_eq!(s.poll(t + STALL / 2), &StreamState::Active);
        assert!(matches!(s.poll(t + STALL), StreamState::Failed(_)));
    }

    #[test]
    fn a_fatal_error_closes_the_stream_and_reconnects_without_a_duplicate() {
        let (f, mut s, t) = capture();
        s.set_device(Some("a"));
        s.poll(t);
        f.capture(&[0.1; 480]);
        s.poll(t);
        f.emit(StreamEvent::Fatal("unplugged".into()));
        assert_eq!(s.poll(t), &StreamState::Failed("unplugged".into()));
        s.poll(t + Duration::from_millis(500));
        assert_eq!(f.counts().2, 1, "waits for the backoff");
        assert_eq!(s.poll(t + secs(1)), &StreamState::Starting);
        f.capture(&[0.1; 480]);
        assert_eq!(s.poll(t + secs(1)), &StreamState::Active);
        assert_eq!(f.counts(), (1, 1, 2), "never two streams at once");
        let m = s.metrics();
        assert_eq!((m.reconnects, m.last_error.as_deref()), (1, Some("unplugged")));
    }

    #[test]
    fn retry_backoff_grows_and_is_bounded() {
        let (f, mut s, mut t) = capture();
        f.0.lock().unwrap().refuse = Some("busy".into());
        s.set_device(Some("a"));
        let mut waits = Vec::new();
        for _ in 0..8 {
            assert!(matches!(s.poll(t), StreamState::Failed(_)));
            let w = s.retry_in(t).unwrap();
            waits.push(w.as_secs());
            t += w;
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn late_callbacks_of_a_closed_stream_are_ignored() {
        let (f, mut s, t) = capture();
        s.set_device(Some("a"));
        s.poll(t);
        let mut old = f.0.lock().unwrap().capture.take().unwrap();
        s.set_device(Some("b"));
        s.poll(t);
        old(&[0.5; 480], FMT, None);
        assert_eq!(s.poll(t), &StreamState::Starting);
    }

    #[test]
    fn clearing_the_device_stops_the_stream() {
        let (f, mut s, t) = capture();
        s.set_device(Some("a"));
        s.poll(t);
        s.set_device(None);
        assert_eq!(s.poll(t), &StreamState::Stopped);
        assert_eq!(f.counts().0, 0);
        assert!(s.metrics().level.is_none(), "no stale level from a stopped stream");
    }

    #[test]
    fn capture_measures_level_clipping_silence_and_latency() {
        let (f, mut s, t) = capture();
        s.set_device(Some("a"));
        s.poll(t);
        f.capture(&[1.0; 480]);
        let m = s.metrics();
        assert!(m.level.unwrap().peak_dbfs.abs() < 0.01);
        assert_eq!((m.clipped_blocks, m.silent, m.frames), (1, false, 480));
        assert_eq!(m.latency_ms, Some(7.0));
        f.capture(&vec![0.0; 48_000 * 3]);
        assert!(s.metrics().silent);
    }

    #[test]
    fn xruns_are_counted_and_do_not_stop_the_stream() {
        let (f, mut s, t) = capture();
        s.set_device(Some("a"));
        s.poll(t);
        f.capture(&[0.1; 480]);
        f.emit(StreamEvent::Xrun);
        assert_eq!(s.poll(t), &StreamState::Active);
        assert_eq!(s.metrics().overruns, 1);
    }

    #[test]
    fn playback_plays_queued_samples_then_silence_and_counts_one_underrun() {
        let f = Fake::default();
        let mut s = StreamSession::playback(Box::new(f.clone()));
        let t = Instant::now();
        assert_eq!(s.queue(&[0.5; 4]), 0, "nothing is queued while no stream is open");
        s.set_device(Some("a"));
        s.poll(t);
        assert_eq!(f.play(4), [0.0; 4]);
        assert_eq!(s.metrics().underruns, 0, "idle silence is not an underrun");
        assert_eq!(s.queue(&[0.5; 6]), 6);
        assert_eq!(f.play(4), [0.5; 4]);
        assert_eq!(f.play(4), [0.5, 0.5, 0.0, 0.0]);
        f.play(4);
        assert_eq!(s.metrics().underruns, 1);
        assert_eq!(s.poll(t), &StreamState::Active);
    }

    #[test]
    fn playback_queue_is_bounded_and_reports_what_did_not_fit() {
        let f = Fake::default();
        let mut s = StreamSession::playback(Box::new(f.clone()));
        s.set_device(Some("a"));
        s.poll(Instant::now());
        let cap = 48_000 / 1000 * MAX_QUEUE_MS as usize;
        assert_eq!(s.queue(&vec![0.1; cap + 10]), cap);
        assert_eq!(s.metrics().overruns, 1);
        assert_eq!(s.metrics().latency_ms, Some(MAX_QUEUE_MS as f32));
    }

    #[test]
    fn blocks_last_20_ms_within_what_the_device_allows() {
        assert_eq!(period_frames(48_000, 32, 8192), 960);
        assert_eq!(period_frames(8_000, 32, 8192), 160);
        assert_eq!(period_frames(48_000, 1024, 8192), 1024);
        assert_eq!(period_frames(192_000, 32, 2048), 2048);
    }

    #[test]
    fn unknown_device_id_is_an_error_not_a_fallback() {
        let r = CpalBackend.open_capture("alsa:does-not-exist", Box::new(|_, _, _| {}), Box::new(|_| {}));
        assert!(r.is_err());
        assert!(CpalBackend.open_capture("garbage", Box::new(|_, _, _| {}), Box::new(|_| {})).is_err());
    }

    /// Runs the real CPAL/ALSA code path against ALSA's `null` PCM: no sound, no hardware evidence.
    #[cfg(target_os = "linux")]
    #[test]
    fn cpal_streams_run_on_the_alsa_null_device() {
        let known = crate::devices::list_devices().unwrap_or_default();
        if !known.iter().any(|d| d.id == "alsa:null") {
            eprintln!("skipped: no alsa:null device");
            return;
        }
        for mut s in [StreamSession::capture(Box::new(CpalBackend)), StreamSession::playback(Box::new(CpalBackend))] {
            s.set_device(Some("alsa:null"));
            let end = Instant::now() + secs(5);
            while s.poll(Instant::now()) != &StreamState::Active {
                assert!(Instant::now() < end, "{:?}", s.metrics());
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(s.metrics().frames > 0);
        }
    }

    fn recording() -> (Fake, StreamSession, Instant) {
        let (f, s, t) = capture();
        let mut s = s.keep_recent(Duration::from_millis(10));
        s.set_device(Some("a"));
        s.poll(t);
        (f, s, t)
    }

    #[test]
    fn recent_audio_is_the_newest_window_and_only_from_an_active_stream() {
        let (f, mut s, t) = recording();
        f.capture(&[0.1; 480]);
        assert!(s.recent().is_none(), "not active yet");
        s.poll(t);
        f.capture(&[0.2; 240]);
        let r = s.recent().unwrap();
        assert_eq!((r.samples.len(), r.sample_rate), (480, 48_000));
        assert_eq!((r.samples[0], r.samples[479]), (0.1, 0.2));
        f.emit(StreamEvent::Fatal("unplugged".into()));
        s.poll(t);
        assert!(s.recent().is_none());
    }

    #[test]
    fn a_gap_or_a_reset_restarts_the_window_so_it_is_always_contiguous() {
        let (f, mut s, t) = recording();
        f.capture(&[0.1; 480]);
        s.poll(t);
        f.emit(StreamEvent::Xrun);
        f.capture(&[0.2; 48]);
        assert_eq!(s.recent().unwrap().samples, vec![0.2; 48]);
        s.clear_recent();
        f.capture(&[0.3; 48]);
        assert_eq!(s.recent().unwrap().samples, vec![0.3; 48]);
    }

    #[test]
    fn channels_are_mixed_down_and_nothing_is_kept_unless_asked() {
        let (f, mut s, t) = recording();
        let stereo = StreamFormat { sample_rate: 48_000, channels: 2 };
        (f.0.lock().unwrap().capture.as_mut().unwrap())(&[0.5, 0.0, 0.5, 0.0], stereo, None);
        s.poll(t);
        assert_eq!(s.recent().unwrap().samples, vec![0.25; 2]);
        let (f, mut s, t) = capture();
        s.set_device(Some("a"));
        s.poll(t);
        f.capture(&[0.1; 480]);
        s.poll(t);
        assert!(s.recent().is_none());
    }

    #[test]
    fn a_listener_gets_everything_and_survives_a_reconnect() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let (f, h) = (Fake::default(), heard.clone());
        let listener = move |s: &[f32], rate: u32| h.lock().unwrap().push((s.to_vec(), rate));
        let mut s = StreamSession::capture(Box::new(f.clone())).listen(Box::new(listener));
        s.set_device(Some("a"));
        let t = Instant::now();
        s.poll(t);
        f.capture(&[0.1, 0.2]);
        f.emit(StreamEvent::Fatal("gone".into()));
        s.poll(t);
        s.poll(t + secs(2));
        f.capture(&[0.3]);
        assert_eq!(*heard.lock().unwrap(), [(vec![0.1, 0.2], 48_000), (vec![0.3], 48_000)]);
    }
}
