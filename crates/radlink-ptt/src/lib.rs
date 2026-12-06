//! Gateway PTT control: per-radio state, watchdog, inter-radio interlock, fail-safe, audit.
//!
//! Logic and the `PttLine` interface only. The hardware implementation (GPIO/serial/HID) does not exist yet
//! because the FC10 PRO PTT method is unverified (see docs/gateway/HARDWARE-VERIFICATION.md).
//! All tests use `MockPtt` (synthetic, not hardware evidence).
//!
//! Safety rules enforced here:
//! - PTT is released when the controller is created (startup) and on `Drop`/`shutdown`;
//! - TX only with an operator `Authorization`; there is no automatic TX;
//! - a TX time limit (watchdog) and emergency release;
//! - the default interlock is exclusive: only one radio may TX. Simultaneous TX only with an explicit
//!   `RfVerification` (written RF verification evidence).

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RadioId(pub u8);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PttError {
    Disconnected,
    Io(String),
}

/// A physical PTT line (or mock). `set(false)` must always be safe to call.
pub trait PttLine: Send {
    fn set(&mut self, on: bool) -> Result<(), PttError>;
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
    Asserted { operator: String },
    Released(ReleaseReason),
    Denied(DenyReason),
    Fault(String),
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
}

impl<L: PttLine> PttController<L> {
    /// Creates the controller and makes sure PTT is released. If releasing fails, the state is `Fault`.
    pub fn new(id: RadioId, mut line: L, max_tx: Duration) -> Self {
        let state = match line.set(false) {
            Ok(()) => PttState::Idle,
            Err(PttError::Disconnected) => PttState::Disconnected,
            Err(e) => PttState::Fault(format!("failed to release at startup: {e:?}")),
        };
        Self { id, line, state, max_tx }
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
                let _ = self.line.set(false);
                let msg = format!("failed to assert: {e:?}");
                self.state = PttState::Fault(msg.clone());
                Err(AuditEvent::Fault(msg))
            }
        }
    }

    /// Releases PTT. Always tries to write `false`, whatever the state.
    fn release_ptt(&mut self) -> Result<(), AuditEvent> {
        match self.line.set(false) {
            Ok(()) => {
                if matches!(self.state, PttState::Tx { .. }) {
                    self.state = PttState::Idle;
                }
                Ok(())
            }
            Err(PttError::Disconnected) => {
                self.state = PttState::Disconnected;
                Err(AuditEvent::Fault("disconnected while releasing PTT".into()))
            }
            Err(e) => {
                let msg = format!("PTT may be stuck, failed to release: {e:?}");
                self.state = PttState::Fault(msg.clone());
                Err(AuditEvent::Fault(msg))
            }
        }
    }

    /// Recovers from Fault/Disconnected only if the release succeeds.
    pub fn recover(&mut self) -> bool {
        if self.line.set(false).is_ok() {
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
            if let Some(other) = self.radios.iter().find(|r| r.id != id && r.is_tx()).map(|r| r.id) {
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
            match r.release_ptt() {
                Ok(()) if was_tx || reason == ReleaseReason::Emergency || reason == ReleaseReason::Shutdown => {
                    events.push(AuditEvent::Released(reason))
                }
                Ok(()) => {}
                Err(f) => events.push(f),
            }
        }
        for e in events {
            self.log(id, now, e);
        }
    }

    /// Watchdog: releases radios that TX beyond the time limit.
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
    }

    pub fn emergency_release_all(&mut self, now: Instant) {
        let ids: Vec<RadioId> = self.radios.iter().map(|r| r.id).collect();
        for id in ids {
            self.release(id, now, ReleaseReason::Emergency);
        }
    }

    /// Called when the adapter reports the device disconnected.
    pub fn on_disconnect(&mut self, id: RadioId, now: Instant) {
        if let Some(r) = self.radios.iter_mut().find(|r| r.id == id) {
            let _ = r.line.set(false);
            r.state = PttState::Disconnected;
        }
        self.log(id, now, AuditEvent::Released(ReleaseReason::Disconnected));
    }

    /// Returns a Disconnected/Fault radio to Idle, only if its line releases successfully.
    /// Does not assert PTT.
    pub fn recover(&mut self, id: RadioId) -> bool {
        self.radios.iter_mut().find(|r| r.id == id).map_or(false, |r| r.recover())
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
}
