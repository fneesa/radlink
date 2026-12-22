//! One open stream per sound card input, shared by the radios connected to it.
//!
//! Many cards can be opened only once. With `channel = "left"` and `channel = "right"` two radios
//! use one stereo input; each gets a mono stream of its own.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use radlink_config::Channel;

use crate::devices::AudioError;
use crate::stream::{CaptureFn, EventFn, OpenStream, PlaybackFn, StreamBackend, StreamEvent, StreamFormat};

struct Tap {
    key: usize,
    channel: Option<Channel>,
    mono: Vec<f32>,
    data: CaptureFn,
    event: EventFn,
}

type Taps = Arc<Mutex<Vec<Tap>>>;

fn lock(t: &Taps) -> MutexGuard<'_, Vec<Tap>> {
    t.lock().unwrap_or_else(|p| p.into_inner())
}

struct Input {
    // Declared first, so the stream has stopped before the rest goes away.
    stream: OpenStream,
    taps: Taps,
    dead: Arc<AtomicBool>,
}

struct Inner {
    backend: Box<dyn StreamBackend>,
    open: RefCell<HashMap<String, Weak<Input>>>,
    next: RefCell<usize>,
}

#[derive(Clone)]
pub struct Hub(Rc<Inner>);

impl Hub {
    pub fn new(backend: Box<dyn StreamBackend>) -> Self {
        Hub(Rc::new(Inner { backend, open: RefCell::default(), next: RefCell::new(0) }))
    }

    /// A backend for one radio: the whole input, or one channel of it.
    pub fn tap(&self, channel: Option<Channel>) -> Box<dyn StreamBackend> {
        Box::new(HubTap { hub: self.clone(), channel })
    }

    fn input(&self, device: &str) -> Result<Rc<Input>, AudioError> {
        let running = self.0.open.borrow().get(device).and_then(Weak::upgrade);
        if let Some(i) = running.filter(|i| !i.dead.load(Ordering::Relaxed)) {
            return Ok(i);
        }
        let (taps, dead) = (Taps::default(), Arc::new(AtomicBool::new(false)));
        let (t1, t2, d) = (taps.clone(), taps.clone(), dead.clone());
        let stream = self.0.backend.open_capture(
            device,
            Box::new(move |samples, format, latency| {
                for t in lock(&t1).iter_mut() {
                    let Some(c) = t.channel else {
                        (t.data)(samples, format, latency);
                        continue;
                    };
                    t.mono.clear();
                    t.mono.extend(samples.chunks_exact(format.channels.max(1) as usize).map(|f| f[c.index()]));
                    (t.data)(&t.mono, StreamFormat { channels: 1, ..format }, latency);
                }
            }),
            Box::new(move |e| {
                if matches!(e, StreamEvent::Fatal(_)) {
                    d.store(true, Ordering::Relaxed);
                }
                for t in lock(&t2).iter_mut() {
                    (t.event)(e.clone());
                }
            }),
        )?;
        let input = Rc::new(Input { stream, taps, dead });
        self.0.open.borrow_mut().insert(device.to_string(), Rc::downgrade(&input));
        Ok(input)
    }
}

struct HubTap {
    hub: Hub,
    channel: Option<Channel>,
}

/// Ends one radio's part; the last one closes the stream.
struct Leave {
    input: Rc<Input>,
    key: usize,
}

impl Drop for Leave {
    fn drop(&mut self) {
        lock(&self.input.taps).retain(|t| t.key != self.key);
    }
}

impl StreamBackend for HubTap {
    fn open_capture(&self, device_id: &str, data: CaptureFn, event: EventFn) -> Result<OpenStream, AudioError> {
        let input = self.hub.input(device_id)?;
        let mut format = input.stream.format;
        if self.channel.is_some() {
            if format.channels < 2 {
                return Err(AudioError::Backend(
                    "this input is mono, so it cannot be split into left and right".into(),
                ));
            }
            format.channels = 1;
        }
        let key = {
            let mut n = self.hub.0.next.borrow_mut();
            *n += 1;
            *n
        };
        lock(&input.taps).push(Tap { key, channel: self.channel, mono: Vec::new(), data, event });
        Ok(OpenStream { handle: Box::new(Leave { input, key }), format })
    }

    fn open_playback(&self, device_id: &str, data: PlaybackFn, event: EventFn) -> Result<OpenStream, AudioError> {
        self.hub.0.backend.open_playback(device_id, data, event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::{StreamSession, StreamState};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct State {
        open: usize,
        opened: usize,
        data: Option<CaptureFn>,
        event: Option<EventFn>,
    }
    #[derive(Clone)]
    struct Fake(Arc<Mutex<State>>, u16);
    struct Handle(Arc<Mutex<State>>);
    impl Drop for Handle {
        fn drop(&mut self) {
            self.0.lock().unwrap().open -= 1;
        }
    }
    impl StreamBackend for Fake {
        fn open_capture(&self, _: &str, data: CaptureFn, event: EventFn) -> Result<OpenStream, AudioError> {
            let mut s = self.0.lock().unwrap();
            if s.open > 0 {
                return Err(AudioError::Backend("busy".into()));
            }
            (s.open, s.opened, s.data, s.event) = (1, s.opened + 1, Some(data), Some(event));
            let format = StreamFormat { sample_rate: 1000, channels: self.1 };
            Ok(OpenStream { handle: Box::new(Handle(self.0.clone())), format })
        }
        fn open_playback(&self, _: &str, _: PlaybackFn, _: EventFn) -> Result<OpenStream, AudioError> {
            unreachable!()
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
        fn counts(&self) -> (usize, usize) {
            let s = self.0.lock().unwrap();
            (s.open, s.opened)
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
