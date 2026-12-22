//! `--list-serial` and `--test-ptt`: for connecting the PTT of a radio the first time.

use std::error::Error;
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use radlink_config::{PttMethod, RadioConfig};
use radlink_ptt::mock::MockPtt;
use radlink_ptt::{PttState, RadioId};
use radlink_service::audit_sink::{JsonlFileSink, Rotation, SinkMeta};
use radlink_service::http::boot_id;

use crate::Core;

type Res<T> = Result<T, Box<dyn Error>>;

const TEST: Duration = Duration::from_secs(1);
const WORD: &str = "transmit";

pub fn list() {
    let ports = radlink_ptt::serial::ports();
    if ports.is_empty() {
        println!("There is no serial port. Is the adapter plugged in, and passed through to this virtual machine?");
        return;
    }
    println!("Serial ports, for `port` in [radios.ptt]:");
    for (name, now) in ports {
        println!("  {name}{}", if now.is_empty() { now } else { format!("   (now {now})") });
    }
    if cfg!(unix) {
        println!("Prefer by-id. Use by-path only if two adapters have the same name there; it means the USB socket.");
    }
}

/// Keys one radio for a second, by the rules of the gateway and with a record in its audit log.
pub fn test(config: &Path, audit: &Path, radio: &str) -> Res<()> {
    let text = std::fs::read_to_string(config).map_err(|e| format!("cannot read {}: {e}", config.display()))?;
    let cfg = radlink_config::parse(&text).map_err(|e| format!("{e:?}"))?;
    let r = cfg.radios.iter().find(|r| r.id.to_string() == radio).ok_or("there is no radio with this number")?;
    if !r.ptt.is_physical() {
        return Err(format!("radio {radio} has no [radios.ptt] yet; see docs/gateway/PTT.md").into());
    }
    #[cfg(unix)]
    let owner = owner_of_nearest(audit);
    let meta = SinkMeta { gateway: cfg.gateway_id.clone(), boot: boot_id().into() };
    let sink = JsonlFileSink::open(audit, meta, Rotation::default())
        .map_err(|e| format!("cannot open the audit log {}: {e}. Stop the gateway for this test", audit.display()))?;
    #[cfg(unix)]
    hand_over(audit, owner);
    // The other radios are left alone.
    let mut core =
        Core::with_lines(&cfg, |o| if o.id == r.id { crate::ptt_line(o) } else { Ok(Box::new(MockPtt::default())) })?;
    core.sink = Some(Box::new(sink));
    ask_and_key(&mut core, r, TEST, &mut std::io::stdin().lock(), &mut std::io::stdout())
}

fn ask_and_key(
    core: &mut Core,
    r: &RadioConfig,
    how_long: Duration,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Res<()> {
    let id = RadioId(r.id);
    if core.fleet.state(id) != Some(&PttState::Idle) {
        return Err(core.fleet.problem(id).unwrap_or_else(|| "the PTT cannot be used".into()).into());
    }
    let through = match &r.ptt {
        PttMethod::Serial { port, line, .. } => format!(" through {} of {port}", format!("{line:?}").to_uppercase()),
        _ => String::new(),
    };
    writeln!(out, "{} (radio {}) will transmit for {} s{through}.", r.name, r.id, how_long.as_secs_f32())?;
    writeln!(out, "Connect a dummy load or an antenna, choose the lowest power and a frequency you may use.")?;
    write!(out, "Type {WORD} to go on: ")?;
    out.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    if answer.trim() != WORD {
        writeln!(out, "Nothing was transmitted.")?;
        return Ok(());
    }
    let start = Instant::now();
    core.tick(start);
    core.key(r.id, "PTT test at the gateway", start)?;
    writeln!(out, "Transmitting ...")?;
    while start.elapsed() < how_long && core.fleet.is_tx(id) {
        std::thread::sleep(Duration::from_millis(20));
        core.tick(Instant::now());
    }
    let whole = core.fleet.is_tx(id);
    core.voice_unkey(r.id, start, Instant::now());
    if core.fleet.state(id) != Some(&PttState::Idle) {
        let why = core.fleet.problem(id).unwrap_or_else(|| "the PTT could not be released".into());
        return Err(format!("the radio may still transmit, switch it off: {why}").into());
    }
    if !whole {
        return Err("the PTT was released too early, see the audit log".into());
    }
    writeln!(
        out,
        "Released. If the radio did not transmit, look up the line (rts or dtr) in the manual of the adapter. If it \
         still transmits, unplug the adapter."
    )?;
    Ok(())
}

/// Root may run the test before the service ever ran. The service must be able to go on with the log.
#[cfg(unix)]
fn owner_of_nearest(audit: &Path) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    let m = audit.ancestors().skip(1).find_map(|d| std::fs::metadata(d).ok())?;
    Some((m.uid(), m.gid()))
}

#[cfg(unix)]
fn hand_over(audit: &Path, owner: Option<(u32, u32)>) {
    let Some((uid, gid)) = owner else { return };
    let lock = audit.with_extension("jsonl.lock");
    for p in [audit.parent(), Some(audit), Some(&*lock)].into_iter().flatten() {
        // Not through links: the service may write there, and must not get any other file this way.
        // Without the right to do this, the files belong to the right person already.
        let _ = std::os::unix::fs::lchown(p, Some(uid), Some(gid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radlink_ptt::mock::MockPtt;
    use radlink_ptt::{PttError, PttLine};
    use radlink_service::testing::MemSink;

    /// What was keyed, what the audit log says, what the person read, and how it ended.
    fn talk(answer: &str, line: &MockPtt, sink: &MemSink) -> (Vec<bool>, Vec<String>, String, Result<(), String>) {
        let cfg = radlink_config::parse(include_str!("../../../configs/gateway.example.toml")).unwrap();
        let mut core = Core::with_lines(&cfg, |_| Ok(Box::new(line.clone()) as Box<dyn PttLine>)).unwrap();
        core.sink = Some(Box::new(sink.clone()));
        line.history.lock().unwrap().clear();
        let mut out = Vec::new();
        let r = ask_and_key(&mut core, &cfg.radios[0], Duration::from_millis(50), &mut answer.as_bytes(), &mut out);
        let keyed = line.history.lock().unwrap().clone();
        let rows = sink.rows.lock().unwrap().clone();
        (keyed, rows, String::from_utf8(out).unwrap(), r.map_err(|e| e.to_string()))
    }

    /// Only root can give files away, as in the workflow.
    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_audit_log_gives_no_other_file_away() {
        use std::os::unix::fs::{chown, symlink, MetadataExt};
        let d = std::env::temp_dir().join(format!("radlink-hand-over-{}", std::process::id()));
        std::fs::create_dir_all(d.join("audit")).unwrap();
        let (secret, log) = (d.join("secret"), d.join("audit/a.jsonl"));
        std::fs::write(&secret, "").unwrap();
        if chown(&secret, Some(0), Some(0)).is_ok() {
            symlink(&secret, &log).unwrap();
            std::fs::write(log.with_extension("jsonl.lock"), "").unwrap();
            hand_over(&log, Some((12_345, 12_345)));
            let uid = |p: &Path| std::fs::symlink_metadata(p).unwrap().uid();
            assert_eq!((uid(&log.with_extension("jsonl.lock")), uid(&secret)), (12_345, 0));
        } else {
            eprintln!("skipped: not root");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn nothing_is_keyed_without_the_typed_word() {
        for answer in ["", "\n", "y\n", "transmit now\n"] {
            let (keyed, rows, text, r) = talk(answer, &MockPtt::default(), &MemSink::default());
            assert!(!keyed.contains(&true) && rows.is_empty() && r.is_ok(), "{answer:?}: {keyed:?} {rows:?}");
            assert!(text.contains("Radio VHF") && text.contains("Nothing was transmitted"), "{text}");
        }
    }

    #[test]
    fn the_radio_is_keyed_once_and_both_changes_are_in_the_audit_log() {
        let (keyed, rows, text, r) = talk("transmit\n", &MockPtt::default(), &MemSink::default());
        r.unwrap();
        assert_eq!(keyed.iter().filter(|on| **on).count(), 1, "{keyed:?}");
        assert_eq!(keyed.last(), Some(&false));
        assert_eq!(rows, ["TX by PTT test at the gateway", "released (Requested)"]);
        assert!(text.contains("Released"), "{text}");
    }

    #[test]
    fn a_test_that_cannot_be_recorded_or_released_is_reported() {
        let sink = MemSink::default();
        *sink.fail.lock().unwrap() = true;
        let (keyed, _, _, r) = talk("transmit\n", &MockPtt::default(), &sink);
        assert!(r.unwrap_err().contains("audit"));
        assert_ne!(keyed.last(), Some(&true));

        // Lost while transmitting.
        let line = MockPtt::default();
        let broken = line.clone();
        std::thread::spawn(move || {
            while broken.last() != Some(true) {
                std::thread::yield_now();
            }
            broken.fail_with(Some(PttError::Disconnected));
        });
        let (_, _, _, r) = talk("transmit\n", &line, &MemSink::default());
        assert!(r.unwrap_err().contains("may still transmit"));

        let line = MockPtt::default();
        line.fail_with(Some(PttError::Disconnected));
        let (_, _, text, r) = talk("transmit\n", &line, &MemSink::default());
        assert!(r.is_err() && text.is_empty(), "no question about a radio that cannot be keyed: {text}");
    }
}
