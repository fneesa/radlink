//! What a radio receives, as the voice group needs it: packets of 20 ms, and whether somebody
//! speaks. And what the group says, as the radio needs it: after the PTT, and without gaps.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use radlink_audio::analysis::to_dbfs;
use radlink_audio::stream::PlayFn;
use radlink_media::{FRAME, RATE};

use crate::lock;

/// Cuts sound of any rate into packets. Interpolates linearly, which is enough for the narrow band
/// of a radio.
#[derive(Default)]
pub struct Frames {
    rate: u32,
    /// Place of the next output sample; 0 is `last`, 1 the first sample of the next block.
    at: f64,
    last: f32,
    out: Vec<i16>,
}

impl Frames {
    pub fn push(&mut self, samples: &[f32], rate: u32) -> Vec<Vec<i16>> {
        if rate < 8_000 {
            return vec![];
        }
        if rate != self.rate {
            *self = Self { rate, ..Self::default() };
        }
        let step = f64::from(rate) / f64::from(RATE);
        while (self.at as usize) < samples.len() {
            let i = self.at as usize;
            let a = if i == 0 { self.last } else { samples[i - 1] };
            let v = a + (samples[i] - a) * self.at.fract() as f32;
            // Out of range or not a number is no problem for `as`.
            self.out.push((v * f32::from(i16::MAX)) as i16);
            self.at += step;
        }
        self.at -= samples.len() as f64;
        self.last = samples.last().copied().unwrap_or(self.last);
        let whole = self.out.len() / FRAME * FRAME;
        let rest = self.out.split_off(whole);
        std::mem::replace(&mut self.out, rest).chunks(FRAME).map(<[i16]>::to_vec).collect()
    }
}

/// Tells speech from silence by the level, as a radio does not say whether it receives something.
pub struct Gate {
    open_dbfs: f32,
    hang: Duration,
    /// Packets above the level, one after the other.
    loud: u32,
    until: Option<Instant>,
}

impl Gate {
    pub fn new(open_dbfs: i32, hang: Duration) -> Self {
        Self { open_dbfs: open_dbfs as f32, hang, loud: 0, until: None }
    }

    pub fn feed(&mut self, frame: &[i16], now: Instant) -> bool {
        self.loud = if level(frame) >= self.open_dbfs { self.loud + 1 } else { 0 };
        // One packet can be the click of a squelch.
        if self.loud >= 2 || (self.loud == 1 && self.is_open(now)) {
            self.until = Some(now + self.hang);
        }
        self.is_open(now)
    }

    /// Also becomes false when no more sound arrives at all.
    pub fn is_open(&self, now: Instant) -> bool {
        self.until.is_some_and(|t| now < t)
    }
}

/// Without the constant part, which cheap sound cards add.
fn level(frame: &[i16]) -> f32 {
    let n = frame.len().max(1) as f64;
    let mean = frame.iter().map(|s| f64::from(*s)).sum::<f64>() / n;
    let power = frame.iter().map(|s| (f64::from(*s) - mean).powi(2)).sum::<f64>() / n;
    to_dbfs((power.sqrt() / f64::from(i16::MAX)) as f32)
}

/// Longest sound that waits for the radio, besides the lead. Speech that comes later is worth less
/// than a gap.
const LONGEST: usize = RATE as usize;
/// Silence before the sound goes on after a gap, so that the next late packet makes none.
const RESERVE: usize = RATE as usize * 60 / 1_000;
/// Without a request from the sound card for so long, it plays nothing any more.
const CARD: Duration = Duration::from_millis(500);
/// So long after the sound card got the last sound, it is out. Also the time for late packets.
const OUT: Duration = Duration::from_millis(80);

/// What the group says, on its way to the sound card of the radio.
#[derive(Clone)]
pub struct Outlet(Arc<Mutex<Waiting>>);

#[derive(Default)]
struct Waiting {
    /// All lengths are in samples at [`RATE`].
    lead: usize,
    on: bool,
    pcm: VecDeque<i16>,
    /// Silence that comes first.
    silence: usize,
    /// Everything was played, and nothing new has come.
    dry: bool,
    /// The last two samples, and the place between them.
    pair: [f32; 2],
    at: f64,
    /// When the sound card last asked, and when it last got sound.
    asked: Option<Instant>,
    sounded: Option<Instant>,
}

impl Waiting {
    fn next(&mut self) -> f32 {
        if self.silence > 0 {
            self.silence -= 1;
            return 0.0;
        }
        match self.pcm.pop_front() {
            Some(s) => {
                self.sounded = self.asked;
                f32::from(s) / 32_768.0
            }
            None => {
                self.dry = true;
                0.0
            }
        }
    }
}

impl Outlet {
    pub fn new(lead_ms: u32) -> Self {
        Self(Arc::new(Mutex::new(Waiting { lead: (RATE / 1_000 * lead_ms) as usize, ..Waiting::default() })))
    }

    /// For the playback stream of the radio.
    pub fn player(&self) -> PlayFn {
        let waiting = self.0.clone();
        Box::new(move |out, rate| {
            let mut w = lock(&waiting);
            w.asked = Some(Instant::now());
            let step = f64::from(RATE) / f64::from(rate.max(1));
            for o in out {
                w.at += step;
                while w.at >= 1.0 {
                    w.at -= 1.0;
                    w.pair = [w.pair[1], w.next()];
                }
                *o = w.pair[0] + (w.pair[1] - w.pair[0]) * w.at as f32;
            }
        })
    }

    /// The radio transmits from now on.
    pub fn start(&self) {
        let mut w = lock(&self.0);
        *w = Waiting { lead: w.lead, on: true, silence: w.lead, asked: w.asked, ..Waiting::default() };
    }

    /// The radio does not transmit any more: nothing of this may be heard later.
    pub fn stop(&self) {
        let mut w = lock(&self.0);
        *w = Waiting { lead: w.lead, asked: w.asked, ..Waiting::default() };
    }

    pub fn push(&self, pcm: &[i16]) {
        let mut w = lock(&self.0);
        if !w.on {
            return;
        }
        if std::mem::take(&mut w.dry) {
            w.silence = RESERVE;
        }
        w.pcm.extend(pcm);
        let extra = w.pcm.len().saturating_sub(w.lead + LONGEST);
        w.pcm.drain(..extra);
    }

    /// The sound card really plays.
    pub fn alive(&self, now: Instant) -> bool {
        lock(&self.0).asked.is_some_and(|t| now.saturating_duration_since(t) < CARD)
    }

    /// Everything said so far was heard.
    pub fn done(&self, now: Instant) -> bool {
        let w = lock(&self.0);
        w.pcm.is_empty() && w.sounded.is_none_or(|t| now.saturating_duration_since(t) >= OUT)
    }

    /// The rest takes no longer than this, as [`Outlet::push`] keeps no more.
    pub fn rest(&self) -> Duration {
        Duration::from_secs_f64((lock(&self.0).lead + LONGEST) as f64 / f64::from(RATE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One second of a tone at -6 dBFS (peak).
    fn tone(hz: f32, rate: u32) -> Vec<f32> {
        (0..rate).map(|i| (i as f32 / rate as f32 * hz * std::f32::consts::TAU).sin() * 0.5).collect()
    }

    /// Share of the sound that is not the tone, in dB.
    fn noise(pcm: &[i16], hz: f64) -> f64 {
        let (mut s, mut c, mut all) = (0.0, 0.0, 0.0);
        for (i, v) in pcm.iter().enumerate() {
            let (v, w) = (f64::from(*v), i as f64 / f64::from(RATE) * hz * std::f64::consts::TAU);
            (s, c, all) = (s + v * w.sin(), c + v * w.cos(), all + v * v);
        }
        let tone = (s * s + c * c) * 2.0 / pcm.len() as f64;
        10.0 * ((all - tone) / all).max(1e-12).log10()
    }

    fn play(p: &mut PlayFn, ms: usize, rate: u32) -> Vec<f32> {
        let mut out = vec![9.0; rate as usize * ms / 1_000];
        for block in out.chunks_mut(441) {
            p(block, rate);
        }
        out
    }

    fn pcm(ms: usize) -> Vec<i16> {
        tone(1_000.0, RATE).iter().cycle().take(RATE as usize * ms / 1_000).map(|s| (s * 32_767.0) as i16).collect()
    }

    fn silent(s: &[f32]) -> bool {
        s.iter().all(|v| *v == 0.0)
    }

    #[test]
    fn the_radio_gets_the_lead_and_then_exactly_the_sound() {
        let o = Outlet::new(200);
        let mut p = o.player();
        o.push(&pcm(100));
        assert!(silent(&play(&mut p, 200, RATE)), "nothing without a transmission");
        o.start();
        o.push(&pcm(100));
        assert!(silent(&play(&mut p, 200, RATE)));
        let heard = play(&mut p, 200, RATE);
        let expected: Vec<f32> = pcm(100).iter().map(|s| f32::from(*s) / 32_768.0).collect();
        let from = heard.iter().position(|v| *v != 0.0).unwrap();
        assert!(from <= 3, "{from}");
        assert_eq!(heard[from..from + 4_000], expected[1..4_001]);
        assert!(silent(&heard[4_810..]));
        o.push(&pcm(100));
        o.stop();
        assert!(silent(&play(&mut p, 200, RATE)), "stopped");
        o.start();
        assert!(silent(&play(&mut p, 1_000, RATE)), "and nothing old comes back");
    }

    #[test]
    fn after_a_gap_the_sound_gets_a_small_reserve_again() {
        let o = Outlet::new(0);
        let mut p = o.player();
        o.start();
        o.push(&pcm(20));
        play(&mut p, 100, RATE);
        o.push(&pcm(20));
        let heard = play(&mut p, 100, RATE);
        let from = heard.iter().position(|v| *v != 0.0).unwrap() * 1_000 / RATE as usize;
        assert!((55..=65).contains(&from), "{from} ms");
    }

    #[test]
    fn too_much_sound_loses_the_oldest() {
        let o = Outlet::new(100);
        let mut p = o.player();
        o.start();
        o.push(&vec![8_192; RATE as usize * 5]);
        o.push(&vec![16_384; RATE as usize]);
        assert!(silent(&play(&mut p, 100, RATE)));
        let heard = play(&mut p, 3_000, RATE);
        let loud = |level: f32| heard.iter().filter(|v| **v == level).count() * 1_000 / RATE as usize;
        assert_eq!((loud(0.25), loud(0.5)), (100, 1_000), "never more than the lead and one second");
    }

    #[test]
    fn any_card_plays_the_same_sound() {
        for rate in [16_000, 44_100, 48_000, 96_000] {
            let o = Outlet::new(0);
            let mut p = o.player();
            o.start();
            o.push(&pcm(1_000));
            let heard: Vec<i16> = play(&mut p, 900, rate).iter().map(|v| (v * 32_767.0) as i16).collect();
            // `noise` counts in samples of `RATE`.
            let hz = 1_000.0 * f64::from(RATE) / f64::from(rate);
            let heard = &heard[rate as usize / 100..];
            let whole = rate as usize / 1_000 * 800;
            let n = noise(&heard[..whole], hz);
            assert!(n < -38.0, "{rate} Hz: {n:.1} dB");
        }
    }

    #[test]
    fn it_is_known_whether_the_card_plays_and_when_the_rest_is_out() {
        let o = Outlet::new(100);
        let mut p = o.player();
        assert!(!o.alive(Instant::now()));
        play(&mut p, 10, RATE);
        let now = Instant::now();
        assert!(o.alive(now) && !o.alive(now + Duration::from_millis(600)));
        o.start();
        assert!(o.done(now), "nobody has said anything");
        o.push(&pcm(20));
        assert!(!o.done(now + Duration::from_secs(9)), "still waiting for the lead");
        play(&mut p, 130, RATE);
        let now = Instant::now();
        assert!(!o.done(now), "the card has it, but nobody has heard it yet");
        assert!(o.done(now + Duration::from_millis(100)));
    }

    #[test]
    fn any_rate_and_block_size_gives_the_same_sound() {
        for rate in [8_000, 16_000, 44_100, 48_000, 96_000] {
            for block in [1, 7, 441, 1_024, 100_000] {
                let mut f = Frames::default();
                let out: Vec<Vec<i16>> = tone(1_000.0, rate).chunks(block).flat_map(|b| f.push(b, rate)).collect();
                assert!(out.iter().all(|f| f.len() == FRAME));
                assert!((49..=50).contains(&out.len()), "{rate}/{block}: {} packets in a second", out.len());
                // The first sample has no predecessor.
                let pcm = &out.concat()[FRAME..];
                // Interpolating 8 samples per period to 48 is as good as it gets there.
                let limit = if rate < 44_100 { -20.0 } else { -50.0 };
                assert!(noise(pcm, 1_000.0) < limit, "{rate}/{block}: {} dB", noise(pcm, 1_000.0));
            }
        }
    }

    #[test]
    fn broken_samples_and_rates_do_no_harm() {
        let mut f = Frames::default();
        assert!(f.push(&[0.0; 100], 0).is_empty());
        let out = f.push(&[f32::NAN, 9.0, f32::INFINITY, -9.0, 0.0].repeat(400), 48_000);
        assert_eq!(out.len(), 2);
        assert!(f.push(&tone(1_000.0, 44_100), 44_100).len() >= 49, "another card");
        assert!(f.push(&[], 44_100).is_empty());
    }

    struct Clock {
        gate: Gate,
        now: Instant,
    }

    impl Clock {
        /// Feeds packets of a level (peak, 0 to 1) and returns how many left the gate open.
        fn feed(&mut self, peak: f32, packets: usize) -> usize {
            let mut open = 0;
            for _ in 0..packets {
                let f: Vec<i16> =
                    tone(1_000.0, RATE)[..FRAME].iter().map(|s| (s * 2.0 * peak * 32_767.0) as i16).collect();
                open += usize::from(self.gate.feed(&f, self.now));
                self.now += Duration::from_millis(20);
            }
            open
        }
    }

    fn clock() -> Clock {
        Clock { gate: Gate::new(-45, Duration::from_millis(600)), now: Instant::now() }
    }

    #[test]
    fn the_gate_opens_for_speech_and_not_for_a_click() {
        let mut c = clock();
        assert_eq!(c.feed(0.004, 50), 0, "noise of the card, -51 dBFS");
        assert_eq!(c.feed(0.5, 1) + c.feed(0.0, 50), 0, "a click");
        assert_eq!(c.feed(0.012, 10), 9, "quiet speech, -41 dBFS, from the second packet on");
    }

    #[test]
    fn the_gate_stays_open_in_a_pause_and_closes_after_it() {
        let mut c = clock();
        c.feed(0.1, 5);
        assert_eq!(c.feed(0.0, 25), 25, "a pause of 500 ms");
        assert_eq!(c.feed(0.1, 1), 1);
        assert_eq!(c.feed(0.0, 100), 29, "600 ms from the last sound");
    }

    #[test]
    fn the_gate_closes_when_the_sound_card_is_gone() {
        let mut c = clock();
        c.feed(0.1, 5);
        assert!(c.gate.is_open(c.now));
        assert!(!c.gate.is_open(c.now + Duration::from_millis(600)));
    }

    #[test]
    fn a_constant_offset_is_not_a_sound() {
        let mut g = Gate::new(-45, Duration::from_millis(600));
        let now = Instant::now();
        assert!(!(0..10).any(|_| g.feed(&[2_000; FRAME], now)));
    }
}
