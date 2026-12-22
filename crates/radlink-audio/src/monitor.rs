//! Tracks whether the audio devices selected for each radio are present.
//!
//! Pure logic with injected time. Losses are reported IMMEDIATELY so the gateway can release PTT
//! (fail-safe); a (re)connection is only reported after the device has been stable for
//! `stable_for`, so a flapping USB soundcard does not re-enable a radio.

use std::time::{Duration, Instant};

use radlink_config::AudioSelector;

use crate::devices::{resolve_all, DeviceInfo, Direction, Resolution};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotState {
    Missing,
    Present {
        id: String,
        name: String,
    },
    /// Several devices match the selector; none is chosen.
    Ambiguous {
        count: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioEvent {
    Connected { radio: u8, direction: Direction, name: String },
    Lost { radio: u8, direction: Direction },
    Ambiguous { radio: u8, direction: Direction, count: usize },
}

struct Slot {
    radio: u8,
    direction: Direction,
    selector: AudioSelector,
    reported: SlotState,
    pending: Option<(SlotState, Instant)>,
}

pub struct SelectionTracker {
    stable_for: Duration,
    slots: Vec<Slot>,
}

impl SelectionTracker {
    /// One slot per `(radio, direction)`.
    pub fn new(stable_for: Duration, selectors: Vec<(u8, Direction, AudioSelector)>) -> Self {
        let slots = selectors
            .into_iter()
            .map(|(radio, direction, selector)| Slot {
                radio,
                direction,
                selector,
                reported: SlotState::Missing,
                pending: None,
            })
            .collect();
        Self { stable_for, slots }
    }

    /// The tracked radios, each once.
    pub fn radios(&self) -> Vec<u8> {
        let mut v: Vec<u8> = self.slots.iter().map(|s| s.radio).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn state(&self, radio: u8, direction: Direction) -> Option<&SlotState> {
        self.slots.iter().find(|s| s.radio == radio && s.direction == direction).map(|s| &s.reported)
    }

    /// Processes one device snapshot and returns the events that became reportable.
    pub fn observe(&mut self, now: Instant, devices: &[DeviceInfo]) -> Vec<AudioEvent> {
        let stable_for = self.stable_for;
        let mut events = Vec::new();
        let wanted: Vec<_> = self.slots.iter().map(|s| (s.direction, &s.selector)).collect();
        let found = resolve_all(devices, &wanted);
        for (slot, resolution) in self.slots.iter_mut().zip(found) {
            let current = match resolution {
                Resolution::Found(d) => SlotState::Present { id: d.id, name: d.name },
                Resolution::Ambiguous(v) => SlotState::Ambiguous { count: v.len() },
                Resolution::NotFound => SlotState::Missing,
            };
            if current == slot.reported {
                slot.pending = None;
                continue;
            }
            // Losing a device that was in use is reported at once.
            let lost =
                matches!(slot.reported, SlotState::Present { .. }) && !matches!(current, SlotState::Present { .. });
            let due = lost
                || match &slot.pending {
                    Some((state, since)) if *state == current => now.saturating_duration_since(*since) >= stable_for,
                    _ => false,
                };
            if due {
                if lost && matches!(current, SlotState::Ambiguous { .. }) {
                    // The previously used device is gone; report the loss first.
                    events.push(AudioEvent::Lost { radio: slot.radio, direction: slot.direction });
                }
                let event = match &current {
                    SlotState::Present { name, .. } => {
                        AudioEvent::Connected { radio: slot.radio, direction: slot.direction, name: name.clone() }
                    }
                    SlotState::Missing => AudioEvent::Lost { radio: slot.radio, direction: slot.direction },
                    SlotState::Ambiguous { count } => {
                        AudioEvent::Ambiguous { radio: slot.radio, direction: slot.direction, count: *count }
                    }
                };
                events.push(event);
                slot.reported = current;
                slot.pending = None;
            } else if !matches!(&slot.pending, Some((state, _)) if *state == current) {
                slot.pending = Some((current, now));
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STABLE: Duration = Duration::from_secs(2);

    fn dev(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            supports_input: true,
            supports_output: true,
            default_sample_rate: Some(48_000),
            default_channels: Some(1),
            ..Default::default()
        }
    }

    fn sel(name: &str) -> AudioSelector {
        AudioSelector { name_contains: Some(name.into()), ..Default::default() }
    }

    fn tracker() -> SelectionTracker {
        SelectionTracker::new(
            STABLE,
            vec![
                (1, Direction::Input, sel("VHF")),
                (1, Direction::Output, sel("VHF")),
                (2, Direction::Input, sel("UHF")),
            ],
        )
    }

    #[test]
    fn connection_is_reported_only_after_it_is_stable() {
        let mut t = tracker();
        let t0 = Instant::now();
        let devs = [dev("a", "Card VHF"), dev("b", "Card UHF")];
        assert!(t.observe(t0, &devs).is_empty());
        assert!(t.observe(t0 + Duration::from_secs(1), &devs).is_empty());
        let ev = t.observe(t0 + STABLE, &devs);
        assert_eq!(ev.len(), 3);
        assert!(ev.contains(&AudioEvent::Connected { radio: 2, direction: Direction::Input, name: "Card UHF".into() }));
        assert!(t.observe(t0 + STABLE * 2, &devs).is_empty(), "no repeated events");
    }

    #[test]
    fn loss_is_reported_immediately() {
        let mut t = tracker();
        let t0 = Instant::now();
        let devs = [dev("a", "Card VHF"), dev("b", "Card UHF")];
        t.observe(t0, &devs);
        t.observe(t0 + STABLE, &devs);
        let ev = t.observe(t0 + STABLE + Duration::from_millis(100), &[dev("b", "Card UHF")]);
        assert_eq!(ev.len(), 2);
        assert!(ev.contains(&AudioEvent::Lost { radio: 1, direction: Direction::Input }));
        assert!(ev.contains(&AudioEvent::Lost { radio: 1, direction: Direction::Output }));
        assert_eq!(t.state(1, Direction::Input), Some(&SlotState::Missing));
    }

    #[test]
    fn flapping_does_not_report_a_reconnection() {
        let mut t = tracker();
        let t0 = Instant::now();
        let on = [dev("a", "Card VHF")];
        t.observe(t0, &on);
        t.observe(t0 + STABLE, &on);
        t.observe(t0 + STABLE + Duration::from_secs(1), &[]); // lost
        let base = t0 + STABLE + Duration::from_secs(2);
        // Reappears but vanishes again before it has been stable for `STABLE`.
        assert!(t.observe(base, &on).is_empty());
        assert!(t.observe(base + Duration::from_secs(1), &on).is_empty());
        assert!(t.observe(base + Duration::from_millis(1500), &[]).is_empty());
        assert!(t.observe(base + Duration::from_secs(2), &on).is_empty(), "timer restarted");
        let ev = t.observe(base + Duration::from_secs(4), &on);
        assert_eq!(ev.len(), 2, "reported only after a full stable period: {ev:?}");
    }

    #[test]
    fn ambiguity_is_reported_and_never_resolved_randomly() {
        let mut t = SelectionTracker::new(STABLE, vec![(1, Direction::Input, sel("USB Audio"))]);
        let t0 = Instant::now();
        let devs = [dev("a", "USB Audio 1"), dev("b", "USB Audio 2")];
        t.observe(t0, &devs);
        let ev = t.observe(t0 + STABLE, &devs);
        assert_eq!(ev, vec![AudioEvent::Ambiguous { radio: 1, direction: Direction::Input, count: 2 }]);
    }

    #[test]
    fn a_device_that_never_appears_produces_no_events() {
        let mut t = tracker();
        let t0 = Instant::now();
        for s in 0..10 {
            assert!(t.observe(t0 + Duration::from_secs(s), &[]).is_empty());
        }
    }

    #[test]
    fn present_to_ambiguous_reports_the_loss_first() {
        let mut t = SelectionTracker::new(STABLE, vec![(1, Direction::Input, sel("USB Audio"))]);
        let t0 = Instant::now();
        let one = [dev("a", "USB Audio 1")];
        t.observe(t0, &one);
        t.observe(t0 + STABLE, &one);
        let two = [dev("a", "USB Audio 1"), dev("b", "USB Audio 2")];
        let ev = t.observe(t0 + STABLE + Duration::from_secs(1), &two);
        assert_eq!(ev[0], AudioEvent::Lost { radio: 1, direction: Direction::Input });
        assert!(matches!(ev[1], AudioEvent::Ambiguous { count: 2, .. }));
    }
}
