//! Engine bridging VHF <-> UHF (simulasi). Meneruskan aktivitas RX satu radio menjadi permintaan
//! TX pada radio lain lewat `Fleet` (interlock, watchdog, audit tetap berlaku).
//!
//! Mode:
//! - `MonitorOnly`: tidak pernah meminta PTT.
//! - `SimulatedBridge`: meminta PTT; pemanggil wajib memakai `PttLine` tiruan.
//! - `ControlledBridge`: hanya dapat dibuat dengan `SafetyChecks` lengkap dan izin operator.
//!
//! Anti-loop: radio yang sedang dipancarkan oleh bridge tidak boleh menjadi sumber (menolak
//! gema/umpan balik), dan sumber yang tujuannya kena timeout dikunci sampai RX-nya berhenti.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use radlink_ptt::{Authorization, DenyReason, Fleet, PttLine, RadioId, ReleaseReason};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub from: RadioId,
    pub to: RadioId,
    pub enabled: bool,
}

/// Pemeriksaan keselamatan yang wajib lulus untuk `ControlledBridge`.
#[derive(Debug, Clone)]
pub struct SafetyChecks {
    pub config_validated: bool,
    pub interlock_enabled: bool,
    pub watchdog_enabled: bool,
    pub operator_confirmed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyError {
    ConfigNotValidated,
    InterlockDisabled,
    WatchdogDisabled,
    NoOperator,
}

#[derive(Debug, Clone)]
pub enum Mode {
    MonitorOnly,
    SimulatedBridge,
    ControlledBridge(Authorization),
}

impl Mode {
    pub fn controlled(c: &SafetyChecks) -> Result<Self, SafetyError> {
        if !c.config_validated {
            return Err(SafetyError::ConfigNotValidated);
        }
        if !c.interlock_enabled {
            return Err(SafetyError::InterlockDisabled);
        }
        if !c.watchdog_enabled {
            return Err(SafetyError::WatchdogDisabled);
        }
        let auth = c
            .operator_confirmed
            .as_deref()
            .and_then(Authorization::new)
            .ok_or(SafetyError::NoOperator)?;
        Ok(Self::ControlledBridge(auth))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeEvent {
    Monitored { from: RadioId },
    Forwarding { from: RadioId, to: RadioId },
    Stopped { from: RadioId, to: RadioId },
    Blocked { from: RadioId, to: RadioId, reason: BlockReason },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockReason {
    Loop,
    Denied(DenyReason),
    LockedOut,
}

pub struct Bridge {
    mode: Mode,
    rules: Vec<Rule>,
    /// tujuan -> sumber yang sedang diteruskan
    active: HashMap<RadioId, RadioId>,
    locked_out: HashSet<RadioId>,
}

impl Bridge {
    pub fn new(mode: Mode, rules: Vec<Rule>) -> Self {
        Self { mode, rules, active: HashMap::new(), locked_out: HashSet::new() }
    }

    /// Rule dua arah = dua rule satu arah.
    pub fn bidirectional(a: RadioId, b: RadioId) -> Vec<Rule> {
        vec![Rule { from: a, to: b, enabled: true }, Rule { from: b, to: a, enabled: true }]
    }

    fn auth(&self) -> Option<Authorization> {
        match &self.mode {
            Mode::ControlledBridge(a) => Some(a.clone()),
            Mode::SimulatedBridge => Authorization::new("simulated-bridge"),
            Mode::MonitorOnly => None,
        }
    }

    /// Dipanggil saat status squelch/RX sebuah radio berubah.
    pub fn on_rx<L: PttLine>(
        &mut self,
        fleet: &mut Fleet<L>,
        radio: RadioId,
        rx_active: bool,
        now: Instant,
    ) -> Vec<BridgeEvent> {
        let mut out = Vec::new();
        if !rx_active {
            self.locked_out.remove(&radio);
            let dests: Vec<RadioId> =
                self.active.iter().filter(|(_, src)| **src == radio).map(|(d, _)| *d).collect();
            for d in dests {
                self.active.remove(&d);
                fleet.release(d, now, ReleaseReason::Requested);
                out.push(BridgeEvent::Stopped { from: radio, to: d });
            }
            return out;
        }

        let targets: Vec<RadioId> =
            self.rules.iter().filter(|r| r.enabled && r.from == radio).map(|r| r.to).collect();
        let Some(auth) = self.auth() else {
            out.push(BridgeEvent::Monitored { from: radio });
            return out;
        };
        for to in targets {
            // Anti-loop: radio yang dipancarkan bridge tidak boleh jadi sumber.
            if self.active.contains_key(&radio) {
                out.push(BridgeEvent::Blocked { from: radio, to, reason: BlockReason::Loop });
                continue;
            }
            if self.locked_out.contains(&radio) {
                out.push(BridgeEvent::Blocked { from: radio, to, reason: BlockReason::LockedOut });
                continue;
            }
            match fleet.request_tx(to, now, &auth) {
                Ok(()) => {
                    self.active.insert(to, radio);
                    out.push(BridgeEvent::Forwarding { from: radio, to });
                }
                Err(d) => out.push(BridgeEvent::Blocked { from: radio, to, reason: BlockReason::Denied(d) }),
            }
        }
        out
    }

    /// Dipanggil berkala setelah `fleet.tick`: tujuan yang dilepas watchdog mengunci sumbernya.
    pub fn sync<L: PttLine>(&mut self, fleet: &Fleet<L>) -> Vec<BridgeEvent> {
        let dropped: Vec<(RadioId, RadioId)> = self
            .active
            .iter()
            .filter(|(dest, _)| !fleet.is_tx(**dest))
            .map(|(d, s)| (*d, *s))
            .collect();
        let mut out = Vec::new();
        for (dest, src) in dropped {
            self.active.remove(&dest);
            self.locked_out.insert(src);
            out.push(BridgeEvent::Stopped { from: src, to: dest });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radlink_ptt::{mock::MockPtt, PttController};
    use std::time::Duration;

    const VHF: RadioId = RadioId(1);
    const UHF: RadioId = RadioId(2);

    fn fleet() -> (Fleet<MockPtt>, MockPtt, MockPtt) {
        let (a, b) = (MockPtt::default(), MockPtt::default());
        let f = Fleet::new(vec![
            PttController::new(VHF, a.clone(), Duration::from_secs(5)),
            PttController::new(UHF, b.clone(), Duration::from_secs(5)),
        ]);
        (f, a, b)
    }

    fn safe() -> SafetyChecks {
        SafetyChecks {
            config_validated: true,
            interlock_enabled: true,
            watchdog_enabled: true,
            operator_confirmed: Some("op1".into()),
        }
    }

    #[test]
    fn monitor_only_never_touches_ptt() {
        let (mut f, a, b) = fleet();
        let mut br = Bridge::new(Mode::MonitorOnly, Bridge::bidirectional(VHF, UHF));
        let ev = br.on_rx(&mut f, VHF, true, Instant::now());
        assert_eq!(ev, vec![BridgeEvent::Monitored { from: VHF }]);
        assert_eq!((a.history.lock().unwrap().len(), b.history.lock().unwrap().len()), (1, 1)); // hanya lepas saat startup
        assert!(!f.is_tx(UHF));
    }

    #[test]
    fn simulated_forwards_vhf_to_uhf_and_stops() {
        let (mut f, _a, b) = fleet();
        let mut br = Bridge::new(Mode::SimulatedBridge, Bridge::bidirectional(VHF, UHF));
        let t = Instant::now();
        assert_eq!(br.on_rx(&mut f, VHF, true, t), vec![BridgeEvent::Forwarding { from: VHF, to: UHF }]);
        assert_eq!(b.last(), Some(true));
        assert_eq!(br.on_rx(&mut f, VHF, false, t), vec![BridgeEvent::Stopped { from: VHF, to: UHF }]);
        assert_eq!(b.last(), Some(false));
    }

    #[test]
    fn one_way_rule_does_not_forward_backwards() {
        let (mut f, ..) = fleet();
        let rules = vec![Rule { from: VHF, to: UHF, enabled: true }];
        let mut br = Bridge::new(Mode::SimulatedBridge, rules);
        assert!(br.on_rx(&mut f, UHF, true, Instant::now()).is_empty());
        assert!(!f.is_tx(VHF));
    }

    #[test]
    fn disabled_rule_does_nothing() {
        let (mut f, ..) = fleet();
        let mut br = Bridge::new(Mode::SimulatedBridge, vec![Rule { from: VHF, to: UHF, enabled: false }]);
        assert!(br.on_rx(&mut f, VHF, true, Instant::now()).is_empty());
    }

    #[test]
    fn echo_from_bridged_radio_is_blocked_as_loop() {
        let (mut f, a, _b) = fleet();
        let mut br = Bridge::new(Mode::SimulatedBridge, Bridge::bidirectional(VHF, UHF));
        let t = Instant::now();
        br.on_rx(&mut f, VHF, true, t);
        // UHF (sedang TX karena bridge) tiba-tiba melaporkan RX: tidak boleh memicu VHF.
        let ev = br.on_rx(&mut f, UHF, true, t);
        assert_eq!(ev, vec![BridgeEvent::Blocked { from: UHF, to: VHF, reason: BlockReason::Loop }]);
        assert!(!f.is_tx(VHF));
        assert_eq!(a.last(), Some(false));
    }

    #[test]
    fn interlock_denial_is_reported_not_forced() {
        let (mut f, ..) = fleet();
        let op = Authorization::new("manual").unwrap();
        f.request_tx(UHF, Instant::now(), &op).unwrap(); // UHF sudah TX manual
        let mut br = Bridge::new(Mode::SimulatedBridge, vec![Rule { from: UHF, to: VHF, enabled: true }]);
        let ev = br.on_rx(&mut f, UHF, true, Instant::now());
        assert_eq!(
            ev,
            vec![BridgeEvent::Blocked { from: UHF, to: VHF, reason: BlockReason::Denied(DenyReason::Interlock(UHF)) }]
        );
    }

    #[test]
    fn watchdog_timeout_locks_out_source_until_rx_ends() {
        let (mut f, _a, b) = fleet();
        let mut br = Bridge::new(Mode::SimulatedBridge, Bridge::bidirectional(VHF, UHF));
        let t = Instant::now();
        br.on_rx(&mut f, VHF, true, t);
        f.tick(t + Duration::from_secs(5));
        assert_eq!(b.last(), Some(false));
        assert_eq!(br.sync(&f), vec![BridgeEvent::Stopped { from: VHF, to: UHF }]);
        // RX VHF masih aktif: percobaan ulang ditolak.
        let ev = br.on_rx(&mut f, VHF, true, t + Duration::from_secs(6));
        assert_eq!(ev, vec![BridgeEvent::Blocked { from: VHF, to: UHF, reason: BlockReason::LockedOut }]);
        // RX berhenti membuka kunci.
        br.on_rx(&mut f, VHF, false, t + Duration::from_secs(7));
        assert_eq!(br.on_rx(&mut f, VHF, true, t + Duration::from_secs(8)).len(), 1);
    }

    #[test]
    fn controlled_mode_requires_every_safety_check() {
        let mut c = safe();
        assert!(Mode::controlled(&c).is_ok());
        c.config_validated = false;
        assert_eq!(Mode::controlled(&c).unwrap_err(), SafetyError::ConfigNotValidated);
        let mut c = safe();
        c.interlock_enabled = false;
        assert_eq!(Mode::controlled(&c).unwrap_err(), SafetyError::InterlockDisabled);
        let mut c = safe();
        c.watchdog_enabled = false;
        assert_eq!(Mode::controlled(&c).unwrap_err(), SafetyError::WatchdogDisabled);
        let mut c = safe();
        c.operator_confirmed = Some("  ".into());
        assert_eq!(Mode::controlled(&c).unwrap_err(), SafetyError::NoOperator);
    }

    #[test]
    fn controlled_audit_records_operator() {
        let (mut f, ..) = fleet();
        let mut br = Bridge::new(Mode::controlled(&safe()).unwrap(), Bridge::bidirectional(VHF, UHF));
        br.on_rx(&mut f, VHF, true, Instant::now());
        assert!(f.audit().iter().any(|e| matches!(&e.event, radlink_ptt::AuditEvent::Asserted { operator } if operator == "op1")));
    }
}
