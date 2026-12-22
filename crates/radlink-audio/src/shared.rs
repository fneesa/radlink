//! One open stream per input or output of a sound card, shared by the radios connected to it.
//!
//! Many cards can be opened only once. With `channel = "left"` and `channel = "right"` two radios
//! use one stereo card; each gets a mono stream of its own.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use radlink_config::Channel;

use crate::devices::AudioError;
use crate::stream::{CaptureFn, EventFn, OpenStream, PlaybackFn, StreamBackend, StreamEvent, StreamFormat};

/// One radio's part of a stream. `F` is [`CaptureFn`] or [`PlaybackFn`].
struct Tap<F> {
    key: usize,
    channel: Option<Channel>,
    /// The samples of this radio only.
    own: Vec<f32>,
    data: F,
    event: EventFn,
}

type Taps<F> = Arc<Mutex<Vec<Tap<F>>>>;

fn lock<T>(t: &Mutex<T>) -> MutexGuard<'_, T> {
    t.lock().unwrap_or_else(|p| p.into_inner())
}

struct Shared<F> {
    // Declared first, so the stream has stopped before the rest goes away.
    stream: OpenStream,
    taps: Taps<F>,
    dead: Arc<AtomicBool>,
}

/// By device.
type Streams<F> = RefCell<HashMap<String, Weak<Shared<F>>>>;

struct Inner {
    backend: Box<dyn StreamBackend>,
    inputs: Streams<CaptureFn>,
    outputs: Streams<PlaybackFn>,
    next: Cell<usize>,
}

#[derive(Clone)]
pub struct Hub(Rc<Inner>);

impl Hub {
    pub fn new(backend: Box<dyn StreamBackend>) -> Self {
        Hub(Rc::new(Inner { backend, inputs: Streams::default(), outputs: Streams::default(), next: Cell::new(0) }))
    }

    /// A backend for one radio: the whole input or output, or one channel of it.
    pub fn tap(&self, channel: Option<Channel>) -> Box<dyn StreamBackend> {
        Box::new(HubTap { hub: self.clone(), channel })
    }
}

/// Joins the running stream of a device, or opens one.
fn join<F: Send + 'static>(
    streams: &Streams<F>,
    device: &str,
    mut tap: Tap<F>,
    open: impl FnOnce(Taps<F>, EventFn) -> Result<OpenStream, AudioError>,
) -> Result<OpenStream, AudioError> {
    let running = streams.borrow().get(device).and_then(Weak::upgrade);
    let shared = match running.filter(|s| !s.dead.load(Ordering::Relaxed)) {
        Some(s) => s,
        None => {
            let (taps, dead) = (Taps::<F>::default(), Arc::new(AtomicBool::new(false)));
            let (t, d) = (taps.clone(), dead.clone());
            let event = move |e| {
                if matches!(e, StreamEvent::Fatal(_)) {
                    d.store(true, Ordering::Relaxed);
                }
                for t in lock(&t).iter_mut() {
                    (t.event)(e.clone());
                }
            };
            let s = Rc::new(Shared { stream: open(taps.clone(), Box::new(event))?, taps, dead });
            streams.borrow_mut().insert(device.to_string(), Rc::downgrade(&s));
            s
        }
    };
    let mut format = shared.stream.format;
    if tap.channel.is_some() {
        if format.channels < 2 {
            let why = "this sound card is mono, so it cannot be split into left and right";
            return Err(AudioError::Backend(why.into()));
        }
        format.channels = 1;
    }
    tap.own.clear();
    let key = tap.key;
    lock(&shared.taps).push(tap);
    Ok(OpenStream { handle: Box::new(Leave { shared, key }), format })
}

struct HubTap {
    hub: Hub,
    channel: Option<Channel>,
}

impl HubTap {
    fn part<F>(&self, data: F, event: EventFn) -> Tap<F> {
        let next = &self.hub.0.next;
        next.set(next.get() + 1);
        Tap { key: next.get(), channel: self.channel, own: Vec::new(), data, event }
    }
}

/// Ends one radio's part; the last one closes the stream.
struct Leave<F> {
    shared: Rc<Shared<F>>,
    key: usize,
}

impl<F> Drop for Leave<F> {
    fn drop(&mut self) {
        lock(&self.shared.taps).retain(|t| t.key != self.key);
    }
}

impl StreamBackend for HubTap {
    fn open_capture(&self, device_id: &str, data: CaptureFn, event: EventFn) -> Result<OpenStream, AudioError> {
        let inner = &self.hub.0;
        join(&inner.inputs, device_id, self.part(data, event), |taps, event| {
            let share = move |samples: &[f32], format: StreamFormat, latency| {
                for t in lock(&taps).iter_mut() {
                    let Some(c) = t.channel else {
                        (t.data)(samples, format, latency);
                        continue;
                    };
                    t.own.clear();
                    t.own.extend(samples.chunks_exact(format.channels.max(1) as usize).map(|f| f[c.index()]));
                    (t.data)(&t.own, StreamFormat { channels: 1, ..format }, latency);
                }
            };
            inner.backend.open_capture(device_id, Box::new(share), event)
        })
    }

    fn open_playback(&self, device_id: &str, data: PlaybackFn, event: EventFn) -> Result<OpenStream, AudioError> {
        let inner = &self.hub.0;
        join(&inner.outputs, device_id, self.part(data, event), |taps, event| {
            let share = move |out: &mut [f32], format: StreamFormat, latency| {
                out.fill(0.0);
                let channels = format.channels.max(1) as usize;
                for t in lock(&taps).iter_mut() {
                    let Some(c) = t.channel else {
                        (t.data)(out, format, latency);
                        continue;
                    };
                    t.own.resize(out.len() / channels, 0.0);
                    (t.data)(&mut t.own, StreamFormat { channels: 1, ..format }, latency);
                    for (frame, s) in out.chunks_exact_mut(channels).zip(&t.own) {
                        frame[c.index()] = *s;
                    }
                }
            };
            inner.backend.open_playback(device_id, Box::new(share), event)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{StreamSession, StreamState};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct State {
        /// Input and output.
        open: [usize; 2],
        opened: usize,
        data: Option<CaptureFn>,
        play: Option<PlaybackFn>,
        event: Option<EventFn>,
    }
    #[derive(Clone)]
    struct Fake(Arc<Mutex<State>>, u16);
    struct Handle(Arc<Mutex<State>>, usize);
    impl Drop for Handle {
        fn drop(&mut self) {
            self.0.lock().unwrap().open[self.1] -= 1;
        }
    }
    impl StreamBackend for Fake {
        fn open_capture(&self, _: &str, data: CaptureFn, event: EventFn) -> Result<OpenStream, AudioError> {
            let mut s = self.0.lock().unwrap();
            if s.open[0] > 0 {
                return Err(AudioError::Backend("busy".into()));
            }
            (s.open[0], s.opened, s.data, s.event) = (1, s.opened + 1, Some(data), Some(event));
            let format = StreamFormat { sample_rate: 1000, channels: self.1 };
            Ok(OpenStream { handle: Box::new(Handle(self.0.clone(), 0)), format })
        }
        fn open_playback(&self, _: &str, play: PlaybackFn, event: EventFn) -> Result<OpenStream, AudioError> {
            let mut s = self.0.lock().unwrap();
            if s.open[1] > 0 {
                return Err(AudioError::Backend("busy".into()));
            }
            (s.open[1], s.opened, s.play, s.event) = (1, s.opened + 1, Some(play), Some(event));
            let format = StreamFormat { sample_rate: 1000, channels: self.1 };
            Ok(OpenStream { handle: Box::new(Handle(self.0.clone(), 1)), format })
        }
    }
    impl Fake {
        fn new(channels: u16) -> Self {
            Fake(Arc::default(), channels)
        }
        fn send(&self, samples: &[f32]) {
            let f = StreamFormat { sample_rate: 1000, channels: self.1 };
            (self.0.lock().unwrap().data.as_mut().unwrap())(samples, f, None);
        }
        fn play(&self, samples: usize) -> Vec<f32> {
            let f = StreamFormat { sample_rate: 1000, channels: self.1 };
            let mut out = vec![9.0; samples];
            (self.0.lock().unwrap().play.as_mut().unwrap())(&mut out, f, None);
            out
        }
        fn counts(&self) -> (usize, usize) {
            let s = self.0.lock().unwrap();
            (s.open[0] + s.open[1], s.opened)
        }
    }

    fn session(hub: &Hub, c: Option<Channel>) -> StreamSession {
        let mut s = StreamSession::capture(hub.tap(c)).keep_recent(Duration::from_secs(1));
        s.set_device(Some("card"));
        s
    }

    #[test]
    fn two_radios_hear_only_their_own_channel_of_one_card() {
        let f = Fake::new(2);
        let hub = Hub::new(Box::new(f.clone()));
        let (mut l, mut r) = (session(&hub, Some(Channel::Left)), session(&hub, Some(Channel::Right)));
        let t = Instant::now();
        l.poll(t);
        r.poll(t);
        assert_eq!(f.counts(), (1, 1), "the card is opened once");
        f.send(&[0.5, 0.0, 0.5, 0.0]);
        assert_eq!(*l.poll(t), StreamState::Active);
        r.poll(t);
        assert_eq!(l.recent().unwrap().samples, [0.5, 0.5]);
        assert_eq!(r.recent().unwrap().samples, [0.0, 0.0], "nothing leaks into the other radio");
        l.set_device(None);
        l.poll(t);
        assert_eq!(f.counts().0, 1, "still used by the other radio");
        r.set_device(None);
        r.poll(t);
        assert_eq!(f.counts().0, 0);
    }

    fn player(hub: &Hub, c: Option<Channel>, level: f32) -> StreamSession {
        let source = move |out: &mut [f32], _: u32| out.fill(level);
        let mut s = StreamSession::playback(hub.tap(c)).play(Box::new(source));
        s.set_device(Some("card"));
        s
    }

    #[test]
    fn two_radios_are_played_to_only_on_their_own_side_of_one_card() {
        let f = Fake::new(2);
        let hub = Hub::new(Box::new(f.clone()));
        let (mut l, mut r) = (player(&hub, Some(Channel::Left), 0.5), player(&hub, Some(Channel::Right), 0.25));
        let t = Instant::now();
        l.poll(t);
        assert_eq!(f.play(4), [0.5, 0.0, 0.5, 0.0], "nothing leaks to the other radio");
        r.poll(t);
        assert_eq!(f.counts(), (1, 1), "the card is opened once");
        assert_eq!(f.play(4), [0.5, 0.25, 0.5, 0.25]);
        assert_eq!((l.poll(t).clone(), r.poll(t).clone()), (StreamState::Active, StreamState::Active));
        l.set_device(None);
        assert_eq!(f.play(4), [0.0, 0.25, 0.0, 0.25]);
        // The input of the same card is a stream of its own.
        let mut heard = session(&hub, Some(Channel::Right));
        heard.poll(t);
        assert_eq!(f.counts(), (2, 2), "{:?}", heard.metrics());
        r.set_device(None);
        assert_eq!(f.counts().0, 1);
    }

    #[test]
    fn a_whole_output_is_filled_and_a_mono_one_cannot_be_split() {
        let f = Fake::new(1);
        let hub = Hub::new(Box::new(f.clone()));
        let mut l = player(&hub, Some(Channel::Left), 0.5);
        assert!(matches!(l.poll(Instant::now()), StreamState::Failed(m) if m.contains("mono")));
        assert_eq!(f.counts().0, 0);
        let f = Fake::new(2);
        let hub = Hub::new(Box::new(f.clone()));
        let mut whole = player(&hub, None, 0.5);
        whole.poll(Instant::now());
        assert_eq!(f.play(4), [0.5; 4]);
    }

    #[test]
    fn a_mono_input_cannot_be_split() {
        let f = Fake::new(1);
        let hub = Hub::new(Box::new(f.clone()));
        let mut l = session(&hub, Some(Channel::Left));
        assert!(matches!(l.poll(Instant::now()), StreamState::Failed(m) if m.contains("mono")));
        assert_eq!(f.counts().0, 0, "and is not left open");
    }

    #[test]
    fn after_an_unplug_both_radios_get_one_new_stream() {
        let f = Fake::new(2);
        let hub = Hub::new(Box::new(f.clone()));
        let (mut l, mut r) = (session(&hub, Some(Channel::Left)), session(&hub, Some(Channel::Right)));
        let t = Instant::now();
        l.poll(t);
        r.poll(t);
        let mut event = f.0.lock().unwrap().event.take().unwrap();
        event(StreamEvent::Fatal("unplugged".into()));
        let mut now = t;
        for _ in 0..20 {
            now += Duration::from_secs(1);
            l.poll(now);
            r.poll(now);
            if f.counts().0 == 1 {
                f.send(&[0.0, 0.0]);
            }
        }
        assert_eq!(f.counts().0, 1);
        f.send(&[0.5, 0.25]);
        l.poll(now);
        r.poll(now);
        let last = |s: &StreamSession| s.recent().unwrap().samples.last().copied();
        assert_eq!((last(&l), last(&r)), (Some(0.5), Some(0.25)));
    }

    #[test]
    fn a_listener_gets_only_its_own_side() {
        let f = Fake::new(2);
        let hub = Hub::new(Box::new(f.clone()));
        let (tx, rx) = std::sync::mpsc::channel();
        let listener = move |s: &[f32], _: u32| tx.send(s.to_vec()).unwrap();
        let mut r = StreamSession::capture(hub.tap(Some(Channel::Right))).listen(Box::new(listener));
        r.set_device(Some("card"));
        r.poll(Instant::now());
        f.send(&[0.5, 0.1, 0.5, 0.2]);
        assert_eq!(rx.recv().unwrap(), [0.1, 0.2]);
    }
}
