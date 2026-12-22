//! PTT through the RTS or DTR line of a USB serial adapter.
//!
//! The adapter needs a switch of its own between that line and the radio. Which line it uses is in
//! its manual. The port is opened once and stays open: Linux raises both lines for a moment
//! whenever a port is opened, and lowers them when it is closed, also after a crash.

use std::io;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use crate::{Backend, PttError, PttLine};

/// A USB adapter that hangs can block a call for seconds. Nobody waits longer than this.
const ANSWER: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pin {
    Rts,
    Dtr,
}

/// An open port.
trait Lines: Send {
    fn set(&self, pin: Pin, on: bool) -> io::Result<()>;
    /// Nobody else may open the port now, and closing it lowers the lines.
    fn keep(&self) -> io::Result<()>;
}

type Open = Box<dyn FnMut() -> io::Result<Box<dyn Lines>> + Send>;

impl Lines for serial2::SerialPort {
    fn set(&self, pin: Pin, on: bool) -> io::Result<()> {
        match pin {
            Pin::Rts => self.set_rts(on),
            Pin::Dtr => self.set_dtr(on),
        }
    }
    fn keep(&self) -> io::Result<()> {
        protect(self)
    }
}

#[cfg(unix)]
fn open(port: &str) -> io::Result<serial2::SerialPort> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(rustix::fs::open(port, flags, Mode::empty())?.into())
}

#[cfg(unix)]
fn protect(port: &serial2::SerialPort) -> io::Result<()> {
    use rustix::termios::{ioctl_tiocexcl, tcgetattr, tcsetattr, ControlModes, OptionalActions};
    // Opening it once more would raise the lines again.
    ioctl_tiocexcl(port)?;
    // Closing the port lowers the lines. This is the default, but other programs can change it.
    let mut t = tcgetattr(port)?;
    if !t.control_modes.contains(ControlModes::HUPCL) {
        t.control_modes |= ControlModes::HUPCL;
        tcsetattr(port, OptionalActions::Now, &t)?;
    }
    Ok(())
}

/// Windows opens a port only once and lowers the lines when it is closed. Without flow control it
/// also lowers them when it is opened.
#[cfg(not(unix))]
fn open(port: &str) -> io::Result<serial2::SerialPort> {
    serial2::SerialPort::open(port, |mut s: serial2::Settings| {
        s.set_flow_control(serial2::FlowControl::None);
        Ok(s)
    })
}

#[cfg(not(unix))]
fn protect(_: &serial2::SerialPort) -> io::Result<()> {
    Ok(())
}

struct Wire {
    open: Open,
    pin: Pin,
    lines: Option<Box<dyn Lines>>,
}

impl Wire {
    fn set(&mut self, on: bool) -> io::Result<()> {
        let lines = match self.lines.take() {
            Some(l) => l,
            None => {
                let l = (self.open)()?;
                // Opening may have raised both. The PTT first.
                l.set(self.pin, false)?;
                l.set(if self.pin == Pin::Rts { Pin::Dtr } else { Pin::Rts }, false)?;
                l.keep()?;
                l
            }
        };
        // After an error the port is closed, and opened again with the next call.
        lines.set(self.pin, on)?;
        self.lines = Some(lines);
        Ok(())
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        if let Some(l) = &self.lines {
            let _ = l.set(self.pin, false);
        }
    }
}

type Reply = Receiver<io::Result<()>>;

/// The line of one radio. Opens the port on first use, and again after it was unplugged.
pub struct SerialPtt {
    port: String,
    /// To the thread that owns the port. The thread ends, and lowers the line, with this.
    ask: Sender<(bool, Sender<io::Result<()>>)>,
    /// The answer to the last "off", if it did not come in time.
    late: Option<Reply>,
    problem: Option<String>,
}

impl SerialPtt {
    pub fn new(port: &str, pin: Pin) -> Self {
        let name = port.to_string();
        let open = move || Ok(Box::new(open(&name)?) as Box<dyn Lines>);
        Self::with(Box::new(open), port, pin)
    }

    fn with(open: Open, port: &str, pin: Pin) -> Self {
        let (ask, asked) = mpsc::channel::<(bool, Sender<io::Result<()>>)>();
        std::thread::spawn(move || {
            let mut wire = Wire { open, pin, lines: None };
            for (on, reply) in asked {
                let _ = reply.send(wire.set(on));
            }
        });
        Self { port: port.into(), ask, late: None, problem: None }
    }

    fn send(&self, on: bool) -> Reply {
        let (reply, answer) = mpsc::channel();
        let _ = self.ask.send((on, reply));
        answer
    }

    fn try_set(&mut self, on: bool) -> Result<(), (PttError, String)> {
        let silent = || {
            let why = "the serial adapter does not answer".to_string();
            (PttError::Io(why.clone()), why)
        };
        if let Some(late) = &self.late {
            if let Err(TryRecvError::Empty) = late.try_recv() {
                return Err(silent());
            }
            self.late = None;
        }
        let answer = self.send(on);
        match answer.recv_timeout(ANSWER) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err((PttError::Disconnected, e.to_string())),
            Err(_) => {
                // A late "on" must not stay.
                self.late = Some(if on { self.send(false) } else { answer });
                Err(silent())
            }
        }
    }
}

impl PttLine for SerialPtt {
    fn set(&mut self, on: bool) -> Result<(), PttError> {
        let result = self.try_set(on);
        self.problem = result.as_ref().err().map(|(_, why)| format!("{}: {why}", self.port));
        result.map_err(|(e, _)| e)
    }
    fn backend(&self) -> Backend {
        Backend::Hardware
    }
    fn problem(&self) -> Option<String> {
        self.problem.clone()
    }
}

/// The serial ports of this computer: the name for the configuration, and what it is now.
#[cfg(unix)]
pub fn ports() -> Vec<(String, String)> {
    let mut all = Vec::new();
    for dir in ["/dev/serial/by-id", "/dev/serial/by-path"] {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let now = std::fs::canonicalize(e.path()).unwrap_or_default();
            all.push((e.path().display().to_string(), now.display().to_string()));
        }
    }
    all.sort();
    all
}

#[cfg(not(unix))]
pub fn ports() -> Vec<(String, String)> {
    let all = serial2::SerialPort::available_ports().unwrap_or_default();
    all.into_iter().map(|p| (p.display().to_string(), String::new())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Authorization, Fleet, PttController, PttState, RadioId};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    /// An adapter that notes what happens to it.
    #[derive(Clone, Default)]
    struct Fake {
        log: Arc<Mutex<Vec<String>>>,
        /// Plugged in unless this is set.
        gone: Arc<Mutex<Option<io::ErrorKind>>>,
        /// Every call takes so long.
        slow: Arc<Mutex<Duration>>,
    }

    struct FakeLines(Fake);

    impl Fake {
        fn ptt(&self, pin: Pin) -> SerialPtt {
            let f = self.clone();
            let open = move || {
                f.answer()?;
                f.log.lock().unwrap().push("open".into());
                Ok(Box::new(FakeLines(f.clone())) as Box<dyn Lines>)
            };
            SerialPtt::with(Box::new(open), "/dev/serial/by-id/fake", pin)
        }
        fn answer(&self) -> io::Result<()> {
            let slow = *self.slow.lock().unwrap();
            std::thread::sleep(slow);
            self.gone.lock().unwrap().map_or(Ok(()), |k| Err(k.into()))
        }
        fn log(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.lock().unwrap())
        }
    }

    impl Lines for FakeLines {
        fn set(&self, pin: Pin, on: bool) -> io::Result<()> {
            self.0.answer()?;
            self.0.log.lock().unwrap().push(format!("{pin:?} {}", if on { "on" } else { "off" }));
            Ok(())
        }
        fn keep(&self) -> io::Result<()> {
            self.0.log.lock().unwrap().push("keep".into());
            Ok(())
        }
    }

    impl Drop for FakeLines {
        fn drop(&mut self) {
            self.0.log.lock().unwrap().push("close".into());
        }
    }

    /// The thread of a line ends a moment after the line.
    fn wait_for(f: &Fake, last: &str) -> Vec<String> {
        for _ in 0..100 {
            if f.log.lock().unwrap().last().is_some_and(|l| l == last) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        f.log()
    }

    #[test]
    fn opening_lowers_the_ptt_line_first_and_later_only_that_line_changes() {
        for (pin, first, second, on) in
            [(Pin::Rts, "Rts off", "Dtr off", "Rts on"), (Pin::Dtr, "Dtr off", "Rts off", "Dtr on")]
        {
            let f = Fake::default();
            let mut p = f.ptt(pin);
            assert!(f.log().is_empty(), "nothing is opened before the first use");
            p.set(false).unwrap();
            assert_eq!(f.log(), ["open", first, second, "keep", first]);
            p.set(true).unwrap();
            p.set(false).unwrap();
            assert_eq!(f.log(), [on, first]);
            p.set(true).unwrap();
            drop(p);
            assert_eq!(wait_for(&f, "close"), [on, first, "close"], "released when the line is dropped");
        }
    }

    #[test]
    fn an_unplugged_adapter_is_reported_and_opened_again_later() {
        let f = Fake::default();
        *f.gone.lock().unwrap() = Some(io::ErrorKind::NotFound);
        let mut p = f.ptt(Pin::Rts);
        assert_eq!(p.set(false), Err(PttError::Disconnected));
        assert!(p.problem().unwrap().contains("/dev/serial/by-id/fake"));
        *f.gone.lock().unwrap() = None;
        p.set(true).unwrap();
        assert_eq!(p.problem(), None);
        f.log();

        *f.gone.lock().unwrap() = Some(io::ErrorKind::BrokenPipe);
        assert_eq!(p.set(false), Err(PttError::Disconnected));
        assert_eq!(f.log(), ["close"]);
        *f.gone.lock().unwrap() = None;
        p.set(false).unwrap();
        assert_eq!(f.log(), ["open", "Rts off", "Dtr off", "keep", "Rts off"], "back, and not keyed");
    }

    #[test]
    fn an_adapter_that_hangs_delays_nobody_and_does_not_stay_on() {
        let f = Fake::default();
        let mut p = f.ptt(Pin::Rts);
        p.set(false).unwrap();
        f.log();
        *f.slow.lock().unwrap() = Duration::from_millis(900);
        let start = Instant::now();
        assert!(matches!(p.set(true), Err(PttError::Io(_))));
        assert!(start.elapsed() < Duration::from_millis(700), "{:?}", start.elapsed());
        *f.slow.lock().unwrap() = Duration::ZERO;
        // Asked again and again, as the gateway does. None of it waits.
        let again = Instant::now();
        assert!(matches!(p.set(false), Err(PttError::Io(_))));
        assert!(again.elapsed() < Duration::from_millis(100));
        assert!(p.problem().unwrap().contains("does not answer"));
        // The late "on" is followed by "off" without anybody asking.
        assert_eq!(wait_for(&f, "Rts off"), ["Rts on", "Rts off"]);
        p.set(false).unwrap();
        assert_eq!(p.problem(), None);
    }

    #[test]
    fn a_radio_is_lost_and_found_with_its_adapter() {
        const A: RadioId = RadioId(1);
        const B: RadioId = RadioId(2);
        let (a, b) = (Fake::default(), Fake::default());
        let radio = |id, f: &Fake| PttController::new(id, f.ptt(Pin::Rts), Duration::from_secs(60));
        let mut fleet = Fleet::new(vec![radio(A, &a), radio(B, &b)]);
        let (t, auth) = (Instant::now(), Authorization::new("a").unwrap());

        // Nobody transmits: only this radio is concerned.
        *a.gone.lock().unwrap() = Some(io::ErrorKind::BrokenPipe);
        fleet.check(t);
        assert_eq!((fleet.state(A), fleet.state(B)), (Some(&PttState::Disconnected), Some(&PttState::Idle)));
        assert!(fleet.problem(A).is_some() && fleet.problem(B).is_none());
        fleet.request_tx(B, t, &auth).unwrap();
        fleet.release(B, t, crate::ReleaseReason::Requested);
        *a.gone.lock().unwrap() = None;
        fleet.check(t);
        assert_eq!(fleet.state(A), Some(&PttState::Disconnected), "coming back is decided elsewhere");
        assert!(fleet.reconnect(A, t));

        // While transmitting: nobody knows whether it still does, until its line confirms the release.
        fleet.request_tx(A, t, &auth).unwrap();
        fleet.check(t);
        assert!(fleet.is_tx(A));
        a.log();
        *a.gone.lock().unwrap() = Some(io::ErrorKind::BrokenPipe);
        fleet.check(t);
        assert!(!fleet.is_tx(A));
        fleet.tick(t);
        assert!(fleet.request_tx(B, t, &auth).is_err());
        *a.gone.lock().unwrap() = None;
        fleet.tick(t);
        fleet.request_tx(B, t, &auth).unwrap();
        assert!(!a.log().contains(&"Rts on".to_string()));
    }
}
