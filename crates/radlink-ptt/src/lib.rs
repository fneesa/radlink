//! Gateway PTT control: per-radio state, watchdog, inter-radio interlock, fail-safe, audit.
//!
//! The only hardware is [`serial`]; no radio has been tested with it yet
//! (see docs/gateway/HARDWARE-VERIFICATION.md). The tests are synthetic, not hardware evidence.
//!
//! Safety rules enforced here:
//! - PTT is released when the controller is created (startup) and on `Drop`/`shutdown`;
//! - TX only with an operator `Authorization`; there is no automatic TX;
//! - a TX time limit (watchdog) and emergency release;
//! - the default interlock is exclusive: only one radio may TX. Simultaneous TX only with an explicit
//!   `RfVerification` (written RF verification evidence).

use std::time::{Duration, Instant};

pub mod serial;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RadioId(pub u8);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PttError {
    Disconnected,
    Io(String),
}

/// What really sits behind a [`PttLine`]. Shown to the user so a simulation is never mistaken for hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Simulated,
    Hardware,
}

/// A physical PTT line (or mock). `set(false)` must always be safe to call.
pub trait PttLine: Send {
    fn set(&mut self, on: bool) -> Result<(), PttError>;
    /// Every implementation must state explicitly what it is; there is no default.
    fn backend(&self) -> Backend;
    /// Why the last call failed, for people.
    fn problem(&self) -> Option<String> {
        None
    }
}

impl<T: PttLine + ?Sized> PttLine for Box<T> {
    fn set(&mut self, on: bool) -> Result<(), PttError> {
        (**self).set(on)
    }
    fn backend(&self) -> Backend {
        (**self).backend()
    }
    fn problem(&self) -> Option<String> {
        (**self).problem()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PttState {
    Idle,
    Tx { since: Instant },
    Fault(String),
    Disconnected,
}

/// Operator authorisation for TX. It cannot be created with an empty name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorization(String);

impl Authorization {
    pub fn new(operator: &str) -> Option<Self> {
        let t = operator.trim();
        (!t.is_empty()).then(|| Self(t.to_string()))
    }
    pub fn operator(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseReason {
    Requested,
    Timeout,
    Emergency,
    Shutdown,
    Disconnected,
    Fault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenyReason {
    NotIdle,
    Interlock(RadioId),
    UnknownRadio,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditEvent {
    Asserted {
        operator: String,
    },
    Released(ReleaseReason),
    Denied(DenyReason),
    Fault(String),
    /// A fault or disconnect was cleared after the line confirmed a release.
    Recovered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub radio: RadioId,
    pub at: Instant,
    pub event: AuditEvent,
}

pub struct PttController<L: PttLine> {
    id: RadioId,
    line: L,
    state: PttState,
    max_tx: Duration,
    /// A release failed and no later release succeeded: the radio may still be transmitting.
    release_unconfirmed: bool,
}

impl<L: PttLine> PttController<L> {
    /// Creates the controller and makes sure PTT is released. If releasing fails, the state is `Fault`.
    pub fn new(id: RadioId, mut line: L, max_tx: Duration) -> Self {
        let (state, release_unconfirmed) = match line.set(false) {
            Ok(()) => (PttState::Idle, false),
            // An absent line was never keyed by us.
            Err(PttError::Disconnected) => (PttState::Disconnected, false),
            Err(e) => (PttState::Fault(format!("failed to release at startup: {e:?}")), true),
        };
        Self { id, line, state, max_tx, release_unconfirmed }
    }

    pub fn id(&self) -> RadioId {
        self.id
    }
    pub fn state(&self) -> &PttState {
        &self.state
    }
    pub fn is_tx(&self) -> bool {
        matches!(self.state, PttState::Tx { .. })
    }
    /// True while transmitting, or while a failed release leaves the real state unknown.
    pub fn may_be_keyed(&self) -> bool {
        self.is_tx() || self.release_unconfirmed
    }

    fn assert_ptt(&mut self, now: Instant) -> Result<(), AuditEvent> {
        if !matches!(self.state, PttState::Idle) {
            return Err(AuditEvent::Denied(DenyReason::NotIdle));
        }
        match self.line.set(true) {
            Ok(()) => {
                self.state = PttState::Tx { since: now };
                Ok(())
            }
            Err(e) => {
                // Failed midway: try to release, mark a fault.
                self.release_unconfirmed = self.line.set(false).is_err();
                let msg = format!("failed to assert: {e:?}");
                self.state = PttState::Fault(msg.clone());
                Err(AuditEvent::Fault(msg))
            }
        }
    }

    /// Releases PTT. Always tries to write `false`, whatever the state.
    fn release_ptt(&mut self) -> Result<(), AuditEvent> {
        let was_keyed = self.may_be_keyed();
        match self.line.set(false) {
            Ok(()) => {
                self.release_unconfirmed = false;
                if self.is_tx() {
                    self.state = PttState::Idle;
                }
                Ok(())
            }
            Err(PttError::Disconnected) => {
                self.release_unconfirmed = was_keyed;
                if !matches!(self.state, PttState::Fault(_)) {
                    self.state = PttState::Disconnected;
                }
                Err(AuditEvent::Fault("disconnected while releasing PTT".into()))
            }
            Err(e) => {
                self.release_unconfirmed = true;
                let msg = format!("PTT may be stuck, failed to release: {e:?}");
                self.state = PttState::Fault(msg.clone());
                Err(AuditEvent::Fault(msg))
            }
        }
    }

    /// Recovers from Fault/Disconnected only if the release succeeds. Refused during TX.
    fn recover(&mut self) -> bool {
        if self.is_tx() {
            return false;
        }
        if self.line.set(false).is_ok() {
            self.release_unconfirmed = false;
            self.state = PttState::Idle;
            true
        } else {
            false
        }
    }
}

impl<L: PttLine> Drop for PttController<L> {
    fn drop(&mut self) {
        let _ = self.line.set(false);
    }
}

/// Written evidence that simultaneous TX has been verified (RF path, radios, installation).
#[derive(Debug, Clone)]
pub struct RfVerification {
    pub evidence: String,
}

#[derive(Debug, Clone)]
pub enum InterlockPolicy {
    /// Pilot default: only one radio may TX.
    Exclusive,
    Simultaneous(RfVerification),
}

impl InterlockPolicy {
    /// `None` if the evidence is empty: simultaneous TX cannot be enabled without evidence.
    pub fn simultaneous(evidence: &str) -> Option<Self> {
        let e = evidence.trim();
        (!e.is_empty()).then(|| Self::Simultaneous(RfVerification { evidence: e.to_string() }))
    }
}

/// A set of radios with interlock and audit. One radio never disturbs another radio's PTT.
pub struct Fleet<L: PttLine> {
    radios: Vec<PttController<L>>,
    policy: InterlockPolicy,
    audit: Vec<AuditEntry>,
}

impl<L: PttLine> Fleet<L> {
    pub fn new(radios: Vec<PttController<L>>) -> Self {
        Self { radios, policy: InterlockPolicy::Exclusive, audit: Vec::new() }
    }

    pub fn set_policy(&mut self, policy: InterlockPolicy) {
        self.policy = policy;
    }

    pub fn audit(&self) -> &[AuditEntry] {
        &self.audit
    }

    pub fn state(&self, id: RadioId) -> Option<&PttState> {
        self.radios.iter().find(|r| r.id == id).map(|r| &r.state)
    }

    pub fn backend(&self, id: RadioId) -> Option<Backend> {
        self.radios.iter().find(|r| r.id == id).map(|r| r.line.backend())
    }

    pub fn problem(&self, id: RadioId) -> Option<String> {
        self.radios.iter().find(|r| r.id == id).and_then(|r| r.line.problem())
    }

    /// Drops the oldest audit entries so at most `keep` remain. Returns how many were dropped.
    /// The caller must persist entries first if they matter.
    pub fn trim_audit(&mut self, keep: usize) -> usize {
        let n = self.audit.len().saturating_sub(keep);
        self.audit.drain(..n);
        n
    }

    pub fn is_tx(&self, id: RadioId) -> bool {
        self.radios.iter().any(|r| r.id == id && r.is_tx())
    }

    fn log(&mut self, radio: RadioId, at: Instant, event: AuditEvent) {
        self.audit.push(AuditEntry { radio, at, event });
    }

    pub fn request_tx(&mut self, id: RadioId, now: Instant, auth: &Authorization) -> Result<(), DenyReason> {
        if !self.radios.iter().any(|r| r.id == id) {
            self.log(id, now, AuditEvent::Denied(DenyReason::UnknownRadio));
            return Err(DenyReason::UnknownRadio);
        }
        if matches!(self.policy, InterlockPolicy::Exclusive) {
            if let Some(other) = self.radios.iter().find(|r| r.id != id && r.may_be_keyed()).map(|r| r.id) {
                let deny = DenyReason::Interlock(other);
                self.log(id, now, AuditEvent::Denied(deny.clone()));
                return Err(deny);
            }
        }
        let radio = self.radios.iter_mut().find(|r| r.id == id).expect("checked above");
        match radio.assert_ptt(now) {
            Ok(()) => {
                self.log(id, now, AuditEvent::Asserted { operator: auth.operator().to_string() });
                Ok(())
            }
            Err(ev) => {
                let deny = if let AuditEvent::Denied(d) = &ev { d.clone() } else { DenyReason::NotIdle };
                self.log(id, now, ev);
                Err(deny)
            }
        }
    }

    pub fn release(&mut self, id: RadioId, now: Instant, reason: ReleaseReason) {
        let mut events = Vec::new();
        if let Some(r) = self.radios.iter_mut().find(|r| r.id == id) {
            let was_tx = r.is_tx();
            let was_absent = r.state == PttState::Disconnected && !r.release_unconfirmed;
            match r.release_ptt() {
                Ok(()) if was_tx || reason == ReleaseReason::Emergency || reason == ReleaseReason::Shutdown => {
                    events.push(AuditEvent::Released(reason))
                }
                Ok(()) => {}
                // Still absent, and it was not keyed: nothing that somebody has to check.
                Err(_) if was_absent && r.state == PttState::Disconnected => {}
                Err(f) => events.push(f),
            }
        }
        for e in events {
            self.log(id, now, e);
        }
    }

    /// Watchdog: releases radios that TX beyond the time limit, and keeps retrying releases that failed.
    pub fn tick(&mut self, now: Instant) {
        let expired: Vec<RadioId> = self
            .radios
            .iter()
            .filter(|r| matches!(r.state, PttState::Tx { since } if now.saturating_duration_since(since) >= r.max_tx))
            .map(|r| r.id)
            .collect();
        for id in expired {
            self.release(id, now, ReleaseReason::Timeout);
        }
        // A retry that fails again is not logged: the original fault already is.
        let mut confirmed = Vec::new();
        for r in self.radios.iter_mut().filter(|r| r.release_unconfirmed) {
            if r.line.set(false).is_ok() {
                r.release_unconfirmed = false;
                confirmed.push(r.id);
            }
        }
        for id in confirmed {
            self.log(id, now, AuditEvent::Released(ReleaseReason::Fault));
        }
    }

    /// Writes the wanted state again, to find lines that were lost without anybody using them.
    /// Call it about once a second.
    pub fn check(&mut self, now: Instant) {
        let (mut lost, mut idle) = (Vec::new(), Vec::new());
        for r in &mut self.radios {
            match r.state {
                PttState::Tx { .. } if r.line.set(true).is_err() => lost.push(r.id),
                // It was not keyed, so this is not a stuck PTT.
                PttState::Idle => {
                    if let Err(e) = r.line.set(false) {
                        r.state = PttState::Disconnected;
                        idle.push((r.id, format!("the PTT line was lost: {e:?}")));
                    }
                }
                _ => {}
            }
        }
        for id in lost {
            self.on_disconnect(id, now);
        }
        for (id, why) in idle {
            self.log(id, now, AuditEvent::Fault(why));
        }
    }

    pub fn emergency_release_all(&mut self, now: Instant) {
        let ids: Vec<RadioId> = self.radios.iter().map(|r| r.id).collect();
        for id in ids {
            self.release(id, now, ReleaseReason::Emergency);
        }
    }

    /// Called when the adapter reports the device disconnected. A failed release is recorded as a
    /// fault, never as a release, and an existing fault is not hidden.
    pub fn on_disconnect(&mut self, id: RadioId, now: Instant) {
        let Some(r) = self.radios.iter_mut().find(|r| r.id == id) else { return };
        let event = match r.release_ptt() {
            Ok(()) => AuditEvent::Released(ReleaseReason::Disconnected),
            Err(fault) => fault,
        };
        if !matches!(r.state, PttState::Fault(_)) {
            r.state = PttState::Disconnected;
        }
        self.log(id, now, event);
    }

    /// The device is back: returns a `Disconnected` radio to Idle if its line releases successfully.
    /// A `Fault` is left alone; only [`Fleet::recover`] (an operator decision) clears it.
    pub fn reconnect(&mut self, id: RadioId, now: Instant) -> bool {
        matches!(self.state(id), Some(PttState::Disconnected)) && self.recover(id, now)
    }

    /// Returns a Disconnected/Fault radio to Idle, only if its line releases successfully.
    /// Never asserts PTT and never interrupts an active TX.
    pub fn recover(&mut self, id: RadioId, now: Instant) -> bool {
        let Some(r) = self.radios.iter_mut().find(|r| r.id == id) else { return false };
        let was_idle = matches!(r.state, PttState::Idle);
        let ok = r.recover();
        if ok && !was_idle {
            self.log(id, now, AuditEvent::Recovered);
        }
        ok
    }

    pub fn shutdown(&mut self, now: Instant) {
        let ids: Vec<RadioId> = self.radios.iter().map(|r| r.id).collect();
        for id in ids {
            self.release(id, now, ReleaseReason::Shutdown);
        }
    }
}

/// Mock PTT: records every change. Synthetic, not hardware evidence.
pub mod mock {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    pub struct MockPtt {
        pub history: Arc<Mutex<Vec<bool>>>,
        pub fail_on: Arc<Mutex<Option<PttError>>>,
    }

    impl MockPtt {
        pub fn last(&self) -> Option<bool> {
            self.history.lock().unwrap().last().copied()
        }
        pub fn fail_with(&self, e: Option<PttError>) {
            *self.fail_on.lock().unwrap() = e;
        }
    }

    impl PttLine for MockPtt {
        fn set(&mut self, on: bool) -> Result<(), PttError> {
            if let Some(e) = self.fail_on.lock().unwrap().clone() {
                return Err(e);
            }
            self.history.lock().unwrap().push(on);
            Ok(())
        }
        fn backend(&self) -> Backend {
            Backend::Simulated
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockPtt;
    use super::*;

    const VHF: RadioId = RadioId(1);
    const UHF: RadioId = RadioId(2);

    fn auth() -> Authorization {
        Authorization::new("operator1").unwrap()
    }

    fn fleet() -> (Fleet<MockPtt>, MockPtt, MockPtt) {
        let (a, b) = (MockPtt::default(), MockPtt::default());
        let f = Fleet::new(vec![
            PttController::new(VHF, a.clone(), Duration::from_secs(10)),
            PttController::new(UHF, b.clone(), Duration::from_secs(10)),
        ]);
        (f, a, b)
    }

    #[test]
    fn startup_releases_ptt_and_never_asserts() {
        let (f, a, b) = fleet();
        assert_eq!(a.history.lock().unwrap().as_slice(), &[false]);
        assert_eq!(b.history.lock().unwrap().as_slice(), &[false]);
        assert_eq!(f.state(VHF), Some(&PttState::Idle));
    }

    #[test]
    fn authorization_needs_operator_name() {
        assert!(Authorization::new("  ").is_none());
    }

    #[test]
    fn exclusive_interlock_blocks_second_radio() {
        let (mut f, _a, b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        assert_eq!(f.request_tx(UHF, t, &auth()), Err(DenyReason::Interlock(VHF)));
        assert!(!f.is_tx(UHF));
        assert_eq!(b.last(), Some(false), "the second radio's PTT is never touched");
    }

    #[test]
    fn simultaneous_needs_written_evidence() {
        assert!(InterlockPolicy::simultaneous("").is_none());
        let (mut f, _a, _b) = fleet();
        f.set_policy(InterlockPolicy::simultaneous("RF test report #1").unwrap());
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        f.request_tx(UHF, t, &auth()).unwrap();
    }

    #[test]
    fn an_idle_radio_whose_line_fails_is_out_of_use_but_locks_nobody() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        a.fail_with(Some(PttError::Io("no answer".into())));
        f.check(t);
        assert_eq!(f.state(VHF), Some(&PttState::Disconnected), "it was not keyed, so it is not a fault");
        f.request_tx(UHF, t, &auth()).unwrap();
        let faults = f.audit().iter().filter(|e| matches!(e.event, AuditEvent::Fault(_))).count();
        f.check(t);
        assert_eq!((faults, f.audit().len()), (1, 2), "told once");
        a.fail_with(None);
        assert!(f.reconnect(VHF, t));
    }

    #[test]
    fn watchdog_releases_after_timeout() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        f.tick(t + Duration::from_secs(9));
        assert!(f.is_tx(VHF));
        f.tick(t + Duration::from_secs(10));
        assert!(!f.is_tx(VHF));
        assert_eq!(a.last(), Some(false));
        assert!(f.audit().iter().any(|e| e.event == AuditEvent::Released(ReleaseReason::Timeout)));
    }

    #[test]
    fn emergency_release_clears_all() {
        let (mut f, a, b) = fleet();
        f.set_policy(InterlockPolicy::simultaneous("evidence").unwrap());
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        f.request_tx(UHF, t, &auth()).unwrap();
        f.emergency_release_all(t);
        assert_eq!((a.last(), b.last()), (Some(false), Some(false)));
        assert!(!f.is_tx(VHF) && !f.is_tx(UHF));
    }

    #[test]
    fn stuck_ptt_becomes_fault_and_is_audited() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        a.fail_with(Some(PttError::Io("stuck".into())));
        f.release(VHF, t, ReleaseReason::Requested);
        assert!(matches!(f.state(VHF), Some(PttState::Fault(_))));
        assert!(f.audit().iter().any(|e| matches!(e.event, AuditEvent::Fault(_))));
        // Cannot TX again while in Fault.
        assert_eq!(f.request_tx(VHF, t, &auth()), Err(DenyReason::NotIdle));
    }

    #[test]
    fn disconnect_releases_and_blocks_tx() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        f.on_disconnect(VHF, t);
        assert_eq!(f.state(VHF), Some(&PttState::Disconnected));
        assert_eq!(a.last(), Some(false));
        assert!(f.request_tx(VHF, t, &auth()).is_err());
    }

    #[test]
    fn drop_releases_ptt() {
        let (f, a, _b) = fleet();
        let mut f = f;
        f.request_tx(VHF, Instant::now(), &auth()).unwrap();
        assert_eq!(a.last(), Some(true));
        drop(f);
        assert_eq!(a.last(), Some(false));
    }

    #[test]
    fn unknown_radio_is_denied_and_audited() {
        let (mut f, _a, _b) = fleet();
        assert_eq!(f.request_tx(RadioId(9), Instant::now(), &auth()), Err(DenyReason::UnknownRadio));
        assert!(f.audit().iter().any(|e| e.event == AuditEvent::Denied(DenyReason::UnknownRadio)));
    }

    #[test]
    fn stuck_radio_blocks_other_radios_under_exclusive_interlock() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        a.fail_with(Some(PttError::Io("stuck".into())));
        f.release(VHF, t, ReleaseReason::Requested);
        assert_eq!(f.request_tx(UHF, t, &auth()), Err(DenyReason::Interlock(VHF)), "VHF may still be transmitting");
    }

    #[test]
    fn watchdog_keeps_retrying_a_failed_release_but_stays_in_fault() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        a.fail_with(Some(PttError::Io("stuck".into())));
        f.release(VHF, t, ReleaseReason::Requested);
        let before = f.audit().len();
        f.tick(t + Duration::from_secs(1));
        assert_eq!(f.audit().len(), before, "failed retries must not flood the audit");
        a.fail_with(None);
        f.tick(t + Duration::from_secs(2));
        assert_eq!(a.last(), Some(false));
        assert_eq!(f.audit().last().unwrap().event, AuditEvent::Released(ReleaseReason::Fault));
        assert!(matches!(f.state(VHF), Some(PttState::Fault(_))), "an operator must clear the fault");
        f.request_tx(UHF, t, &auth()).expect("the line is confirmed released");
    }

    #[test]
    fn disconnect_with_failed_release_is_a_fault_not_a_release() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        a.fail_with(Some(PttError::Io("stuck".into())));
        f.on_disconnect(VHF, t);
        assert!(matches!(f.state(VHF), Some(PttState::Fault(_))));
        assert!(!f.audit().iter().any(|e| matches!(e.event, AuditEvent::Released(_))));
    }

    #[test]
    fn disconnect_does_not_hide_an_existing_fault() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        a.fail_with(Some(PttError::Io("stuck".into())));
        f.release(VHF, t, ReleaseReason::Requested);
        a.fail_with(None);
        f.on_disconnect(VHF, t);
        assert!(matches!(f.state(VHF), Some(PttState::Fault(_))));
        assert!(!f.reconnect(VHF, t), "a reconnect must not clear a fault");
        assert!(f.recover(VHF, t));
        assert_eq!(f.state(VHF), Some(&PttState::Idle));
        assert_eq!(f.audit().last().unwrap().event, AuditEvent::Recovered);
    }

    #[test]
    fn recover_never_interrupts_an_active_tx() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        assert!(!f.recover(VHF, t));
        assert!(f.is_tx(VHF));
        assert_eq!(a.last(), Some(true));
    }

    #[test]
    fn absent_line_at_startup_does_not_block_the_other_radio() {
        let (a, b) = (MockPtt::default(), MockPtt::default());
        a.fail_with(Some(PttError::Disconnected));
        let mut f = Fleet::new(vec![
            PttController::new(VHF, a, Duration::from_secs(10)),
            PttController::new(UHF, b, Duration::from_secs(10)),
        ]);
        f.request_tx(UHF, Instant::now(), &auth()).unwrap();
    }

    #[test]
    fn releasing_an_absent_line_that_was_not_keyed_is_no_fault() {
        let a = MockPtt::default();
        a.fail_with(Some(PttError::Disconnected));
        let mut f = Fleet::new(vec![PttController::new(VHF, a.clone(), Duration::from_secs(10))]);
        let t = Instant::now();
        f.release(VHF, t, ReleaseReason::Requested);
        f.shutdown(t);
        assert!(f.audit().is_empty(), "{:?}", f.audit());
        // Whether it answers at all is news.
        a.fail_with(Some(PttError::Io("hangs".into())));
        f.shutdown(t);
        assert!(matches!(f.audit().last().unwrap().event, AuditEvent::Fault(_)));
    }

    #[test]
    fn losing_the_line_while_transmitting_stays_a_fault_until_it_is_back() {
        let (mut f, a, _b) = fleet();
        let t = Instant::now();
        f.request_tx(VHF, t, &auth()).unwrap();
        a.fail_with(Some(PttError::Disconnected));
        f.release(VHF, t, ReleaseReason::Requested);
        f.shutdown(t);
        let faults = f.audit().iter().filter(|e| matches!(e.event, AuditEvent::Fault(_))).count();
        assert_eq!(faults, 2, "it may still be transmitting at the end, too");
    }

    #[test]
    fn trimming_the_audit_keeps_the_newest_entries() {
        let (mut f, _a, _b) = fleet();
        let t = Instant::now();
        for _ in 0..5 {
            let _ = f.request_tx(RadioId(9), t, &auth());
        }
        f.request_tx(VHF, t, &auth()).unwrap();
        assert_eq!(f.trim_audit(2), 4);
        assert_eq!(f.audit().len(), 2);
        assert!(matches!(f.audit()[1].event, AuditEvent::Asserted { .. }));
    }

    #[test]
    fn mock_line_reports_itself_as_simulated_even_when_boxed() {
        let boxed: Box<dyn PttLine> = Box::new(MockPtt::default());
        assert_eq!(boxed.backend(), Backend::Simulated);
        let f = Fleet::new(vec![PttController::new(VHF, boxed, Duration::from_secs(1))]);
        assert_eq!(f.backend(VHF), Some(Backend::Simulated));
    }
}
