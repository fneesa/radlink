//! Who may speak: one floor per group, first come, first served.
//!
//! No I/O and no clock of its own, so every rule can be tested. The app names each press of the
//! button with a new number; a message about an earlier press never affects a later one.

use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// Someone else speaks.
    Busy,
    /// This press was used up, or the device still holds a floor elsewhere.
    PressAgain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Released,
    TimeLimit,
    /// The holder stopped renewing.
    Lost,
    /// The device disconnected or changed its group.
    Left,
    /// The device or the group was removed, or it may no longer speak.
    Removed,
    Admin,
}

#[derive(Debug, Clone)]
pub struct Holder {
    pub device: String,
    pub press: u64,
    pub since: Instant,
    renewed: Instant,
}

#[derive(Debug, Clone)]
pub struct Ended {
    pub group: String,
    pub device: String,
    pub press: u64,
    pub why: Why,
    pub lasted: Duration,
}

pub struct Floors {
    limit: Duration,
    lease: Duration,
    holders: HashMap<String, Holder>,
    /// The press of a device that lost its floor while the button was held.
    used: HashMap<String, u64>,
}

impl Floors {
    pub fn new(limit: Duration, lease: Duration) -> Self {
        Self { limit, lease, holders: HashMap::new(), used: HashMap::new() }
    }

    pub fn holder(&self, group: &str) -> Option<&Holder> {
        self.holders.get(group)
    }

    fn group_of(&self, device: &str) -> Option<String> {
        self.holders.iter().find(|(_, h)| h.device == device).map(|(g, _)| g.clone())
    }

    pub fn request(&mut self, group: &str, device: &str, press: u64, now: Instant) -> Result<(), Denied> {
        match self.holders.get(group) {
            Some(h) if h.device == device && h.press == press => return Ok(()),
            Some(h) if h.device != device => return Err(Denied::Busy),
            _ => {}
        }
        if self.used.get(device) == Some(&press) || self.group_of(device).is_some() {
            return Err(Denied::PressAgain);
        }
        self.holders.insert(group.into(), Holder { device: device.into(), press, since: now, renewed: now });
        Ok(())
    }

    fn expired(&self, h: &Holder, now: Instant) -> Option<Why> {
        if now.saturating_duration_since(h.since) >= self.limit {
            Some(Why::TimeLimit)
        } else if now.saturating_duration_since(h.renewed) >= self.lease {
            Some(Why::Lost)
        } else {
            None
        }
    }

    /// False if the floor is not, or no longer, held for this press.
    pub fn renew(&mut self, device: &str, press: u64, now: Instant) -> bool {
        let Some(group) = self.group_of(device) else { return false };
        let h = &self.holders[&group];
        if h.press != press || self.expired(h, now).is_some() {
            return false;
        }
        self.holders.get_mut(&group).expect("checked above").renewed = now;
        true
    }

    pub fn release(&mut self, device: &str, press: u64, now: Instant) -> Option<Ended> {
        let group = self.group_of(device).filter(|g| self.holders[g].press == press)?;
        self.end_group(&group, Why::Released, now)
    }

    /// Ends what the device holds. If it left, it starts to count its presses anew.
    pub fn end_device(&mut self, device: &str, why: Why, now: Instant) -> Option<Ended> {
        let ended = self.group_of(device).and_then(|g| self.end_group(&g, why, now));
        if matches!(why, Why::Left | Why::Removed) {
            self.used.remove(device);
        }
        ended
    }

    pub fn end_group(&mut self, group: &str, why: Why, now: Instant) -> Option<Ended> {
        let h = self.holders.remove(group)?;
        if why != Why::Released {
            self.used.insert(h.device.clone(), h.press);
        }
        let lasted = now.saturating_duration_since(h.since);
        Some(Ended { group: group.into(), device: h.device, press: h.press, why, lasted })
    }

    /// Call this several times a second.
    pub fn tick(&mut self, now: Instant) -> Vec<Ended> {
        let over: Vec<(String, Why)> =
            self.holders.iter().filter_map(|(g, h)| Some((g.clone(), self.expired(h, now)?))).collect();
        over.into_iter().filter_map(|(g, why)| self.end_group(&g, why, now)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floors() -> Floors {
        Floors::new(Duration::from_secs(60), Duration::from_secs(3))
    }
    fn at(t: Instant, ms: u64) -> Instant {
        t + Duration::from_millis(ms)
    }
    /// Renews every second from `from` to `to`, checking the floors in between.
    fn hold(f: &mut Floors, t: Instant, device: &str, press: u64, from: u64, to: u64) -> Vec<Ended> {
        (from..=to)
            .flat_map(|s| {
                f.renew(device, press, at(t, s * 1000));
                f.tick(at(t, s * 1000))
            })
            .collect()
    }

    #[test]
    fn the_first_request_wins() {
        let (mut f, t) = (floors(), Instant::now());
        assert_eq!(f.request("ops", "a", 1, t), Ok(()));
        assert_eq!(f.request("ops", "b", 1, t), Err(Denied::Busy));
        assert_eq!(f.holder("ops").unwrap().device, "a");
        let end = f.release("a", 1, at(t, 1500)).unwrap();
        assert_eq!((end.group.as_str(), end.device.as_str(), end.why), ("ops", "a", Why::Released));
        assert_eq!(end.lasted, Duration::from_millis(1500));
        assert_eq!(f.request("ops", "b", 2, at(t, 1500)), Ok(()));
    }

    #[test]
    fn a_repeated_request_of_the_holder_changes_nothing() {
        let (mut f, t) = (floors(), Instant::now());
        f.request("ops", "a", 1, t).unwrap();
        assert_eq!(f.request("ops", "a", 1, at(t, 1000)), Ok(()));
        assert_eq!(f.holder("ops").unwrap().since, t, "the limit does not start again");
    }

    #[test]
    fn the_floor_ends_at_the_limit_and_the_same_press_cannot_go_on() {
        let (mut f, t) = (floors(), Instant::now());
        f.request("ops", "a", 7, t).unwrap();
        assert!(hold(&mut f, t, "a", 7, 1, 59).is_empty());
        let end = hold(&mut f, t, "a", 7, 60, 60);
        assert_eq!(end.iter().map(|e| e.why).collect::<Vec<_>>(), [Why::TimeLimit]);
        assert!(!f.renew("a", 7, at(t, 60_100)));
        assert_eq!(f.request("ops", "a", 7, at(t, 60_100)), Err(Denied::PressAgain));
        assert_eq!(f.request("ops", "a", 8, at(t, 60_100)), Ok(()));
    }

    #[test]
    fn three_seconds_without_renewal_free_the_floor() {
        let (mut f, t) = (floors(), Instant::now());
        f.request("ops", "a", 1, t).unwrap();
        assert!(f.renew("a", 1, at(t, 1000)));
        assert!(f.tick(at(t, 3999)).is_empty());
        assert_eq!(f.tick(at(t, 4000)).iter().map(|e| e.why).collect::<Vec<_>>(), [Why::Lost]);
        assert!(f.holder("ops").is_none());
    }

    #[test]
    fn an_expired_floor_does_not_wait_for_the_next_tick() {
        let (mut f, t) = (floors(), Instant::now());
        f.request("ops", "a", 1, t).unwrap();
        assert!(!f.renew("a", 1, at(t, 3000)), "too late");
    }

    #[test]
    fn an_old_release_does_not_end_a_new_press() {
        let (mut f, t) = (floors(), Instant::now());
        f.request("ops", "a", 1, t).unwrap();
        f.release("a", 1, t).unwrap();
        f.request("ops", "a", 2, t).unwrap();
        assert!(f.release("a", 1, t).is_none());
        assert!(f.release("b", 2, t).is_none(), "nobody releases the floor of someone else");
        assert_eq!(f.holder("ops").unwrap().press, 2);
    }

    #[test]
    fn a_device_holds_one_floor_at_most() {
        let (mut f, t) = (floors(), Instant::now());
        f.request("ops", "a", 1, t).unwrap();
        assert_eq!(f.request("guard", "a", 2, t), Err(Denied::PressAgain));
        assert!(f.holder("guard").is_none());
    }

    #[test]
    fn groups_do_not_influence_each_other() {
        let (mut f, t) = (floors(), Instant::now());
        f.request("ops", "a", 1, t).unwrap();
        f.request("guard", "b", 1, t).unwrap();
        assert_eq!(f.end_group("ops", Why::Admin, t).unwrap().device, "a");
        assert_eq!(f.holder("guard").unwrap().device, "b");
        assert_eq!(f.end_device("b", Why::Removed, t).unwrap().why, Why::Removed);
        assert!(f.end_device("b", Why::Removed, t).is_none());
    }
}
