//! `--list-audio` and `--setup-audio`: finds out which sound card belongs to which radio.
//!
//! A computer cannot know what a cable is plugged into. So the setup listens to all inputs while a
//! radio receives something, suggests the loudest one, and lets a person confirm it.

use std::error::Error;
use std::io::{BufRead, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use radlink_audio::devices::{endpoints, scan_devices, selector_for, DeviceInfo, Direction};
use radlink_audio::stream::{CpalBackend, StreamSession, StreamState};
use radlink_config::{AudioSelector, Channel};
use toml_edit::{value, DocumentMut, Item, Table};

type Res<T> = Result<T, Box<dyn Error>>;

const LISTEN: Duration = Duration::from_secs(4);
/// Below this an input only carries noise.
const HEARD_DBFS: f32 = -50.0;

fn line(d: &DeviceInfo) -> String {
    let mut s = format!("{} [{}", d.name.replace('\n', " "), d.bus.name());
    if d.digital {
        s += ", digital";
    }
    if let Some(p) = &d.path {
        s += &format!(", {p}");
    }
    if let Some(n) = &d.serial {
        s += &format!(", serial {n}");
    }
    s + "]"
}

fn show(out: &mut impl Write, title: &str, list: &[DeviceInfo]) -> std::io::Result<()> {
    writeln!(out, "{title}:")?;
    if list.is_empty() {
        writeln!(out, "  none")?;
    }
    for (i, d) in list.iter().enumerate() {
        writeln!(out, "  {}. {}", i + 1, line(d))?;
    }
    Ok(())
}

pub fn list() -> Res<()> {
    let devices = scan_devices().map_err(|e| format!("{e:?}"))?;
    let out = &mut std::io::stdout();
    for (title, dir) in [("Inputs (from a radio)", Direction::Input), ("Outputs (to a radio)", Direction::Output)] {
        let list = endpoints(&devices, dir);
        show(out, title, &list)?;
        for (i, d) in list.iter().enumerate() {
            if let Some(s) = selector_for(&devices, d, dir, None) {
                writeln!(out, "     {}: {}", i + 1, toml::to_string(&s)?.trim().replace('\n', ", "))?;
            }
        }
    }
    if !devices.iter().any(|d| d.usable() && d.supports_input) {
        println!(
            "\nThere is no real sound card with an input, so `auto` finds nothing. In a virtual machine or container, \
             pass a sound card through first: docs/gateway/INSTALL.md."
        );
    }
    Ok(())
}

/// The loudest level of each input within a few seconds, or why it cannot be opened.
fn listen(inputs: &[DeviceInfo]) -> Vec<Result<f32, String>> {
    let mut sessions: Vec<StreamSession> = inputs
        .iter()
        .map(|d| {
            let mut s = StreamSession::capture(Box::new(CpalBackend));
            s.set_device(Some(&d.id));
            s
        })
        .collect();
    let mut result: Vec<Result<f32, String>> = inputs.iter().map(|_| Err("no sound data".into())).collect();
    let end = Instant::now() + LISTEN;
    while Instant::now() < end {
        for (s, r) in sessions.iter_mut().zip(&mut result) {
            if let (StreamState::Failed(e), Err(old)) = (s.poll(Instant::now()), &mut *r) {
                old.clone_from(e);
            }
            if let Some(l) = s.metrics().level {
                *r = Ok(r.as_ref().map_or(l.rms_dbfs, |old| old.max(l.rms_dbfs)));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    result
}

fn ask(input: &mut impl BufRead, out: &mut impl Write, question: &str) -> Res<String> {
    write!(out, "{question}")?;
    out.flush()?;
    let mut s = String::new();
    if input.read_line(&mut s)? == 0 {
        return Err("stopped; nothing was changed".into());
    }
    Ok(s.trim().to_lowercase())
}

/// A choice such as `2`, `2l` or `2r`. An empty answer takes the suggestion.
fn choose(
    input: &mut impl BufRead,
    out: &mut impl Write,
    what: &str,
    count: usize,
    suggestion: Option<(usize, Option<Channel>)>,
) -> Res<(usize, Option<Channel>)> {
    let side = |c| match c {
        Some(Channel::Left) => "l",
        Some(Channel::Right) => "r",
        None => "",
    };
    let hint = suggestion.map(|(i, c)| format!(" [{}{}]", i + 1, side(c))).unwrap_or_default();
    loop {
        let answer = ask(input, out, &format!("  {what}{hint}: "))?;
        if let (true, Some(s)) = (answer.is_empty(), suggestion) {
            return Ok(s);
        }
        let (number, channel) = match answer.as_bytes() {
            [n @ .., b'l'] => (n.len(), Some(Channel::Left)),
            [n @ .., b'r'] => (n.len(), Some(Channel::Right)),
            n => (n.len(), None),
        };
        match answer[..number].trim().parse::<usize>() {
            Ok(n) if (1..=count).contains(&n) => return Ok((n - 1, channel)),
            _ => writeln!(out, "  Enter a number from 1 to {count}, with l or r for one side of a stereo card.")?,
        }
    }
}

fn store(radio: &mut Table, key: &str, s: &AudioSelector) {
    // An existing table is reused, so that it stays where it is in the file.
    if !radio.get(key).is_some_and(Item::is_table) {
        radio.insert(key, Item::Table(Table::new()));
    }
    let Some(t) = radio.get_mut(key).and_then(Item::as_table_mut) else { return };
    t.clear();
    for (k, v) in [("by_path", &s.by_path), ("usb_serial", &s.usb_serial), ("name_contains", &s.name_contains)] {
        if let Some(v) = v {
            t[k] = value(v);
        }
    }
    if let Some(c) = s.channel {
        t["channel"] = value(if c == Channel::Left { "left" } else { "right" });
    }
}

/// Asks for each radio's sound card and returns the new configuration file.
fn interview(
    text: &str,
    devices: &[DeviceInfo],
    mut listen: impl FnMut(&[DeviceInfo]) -> Vec<Result<f32, String>>,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Res<String> {
    let config = radlink_config::parse(text).map_err(|e| format!("the configuration has a mistake: {e:?}"))?;
    let mut doc: DocumentMut = text.parse()?;
    let (inputs, outputs) = (endpoints(devices, Direction::Input), endpoints(devices, Direction::Output));
    show(out, "Inputs (from a radio)", &inputs)?;
    show(out, "Outputs (to a radio)", &outputs)?;
    if inputs.is_empty() || outputs.is_empty() {
        return Err(
            "at least one input and one output are needed; in a VM or container, pass the sound card through".into()
        );
    }
    writeln!(out, "\nTwo radios can share one stereo card: add l or r to the number, for example 1l.")?;
    for (i, r) in config.radios.iter().enumerate() {
        writeln!(out, "\nRadio {} \"{}\"", r.id, r.name)?;
        ask(input, out, "  Let this radio receive something, then press Enter to listen to all inputs. ")?;
        let levels = listen(&inputs);
        let mut best: Option<(usize, f32)> = None;
        for (n, l) in levels.iter().enumerate() {
            match l {
                Ok(l) => {
                    writeln!(out, "    {}. {l:.0} dBFS", n + 1)?;
                    if *l > HEARD_DBFS && best.is_none_or(|(_, b)| *l > b) {
                        best = Some((n, *l));
                    }
                }
                Err(e) => writeln!(out, "    {}. cannot listen: {e}", n + 1)?,
            }
        }
        if best.is_none() {
            writeln!(out, "    No input hears a signal. Check the cable and the volume, or choose by name.")?;
        }
        let (n, channel) = choose(input, out, "Input number", inputs.len(), best.map(|(n, _)| (n, None)))?;
        let same = |o: &DeviceInfo| inputs[n].path.is_some() && o.path == inputs[n].path && !o.digital;
        let near = outputs.iter().position(same).map(|o| (o, channel));
        let (o, out_channel) = choose(input, out, "Output number", outputs.len(), near)?;

        let radio = doc["radios"].as_array_of_tables_mut().and_then(|a| a.get_mut(i));
        let radio = radio.ok_or("write the radios as [[radios]] sections first")?;
        for (key, d, dir, c) in [
            ("audio_in", &inputs[n], Direction::Input, channel),
            ("audio_out", &outputs[o], Direction::Output, out_channel),
        ] {
            let s = selector_for(devices, d, dir, c).ok_or_else(|| format!("{} cannot be selected safely", d.name))?;
            store(radio, key, &s);
        }
    }
    // Otherwise the gateway would only check that the cards exist.
    doc["audio"]["capture"] = value(true);
    let new = doc.to_string();
    radlink_config::parse(&new).map_err(|e| format!("this choice is not possible: {e:?}"))?;
    Ok(new)
}

pub fn setup(path: &Path) -> Res<()> {
    let shown = path.display();
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {shown}: {e}"))?;
    // Tells about missing rights before anyone answers questions.
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| format!("cannot change {shown}: {e}; run this as administrator or root"))?;
    let devices = scan_devices().map_err(|e| format!("{e:?}"))?;
    println!("If the gateway service is running, stop it first: it may be using the sound cards.\n");
    let new = interview(&text, &devices, listen, &mut std::io::stdin().lock(), &mut std::io::stdout())?;
    let mut backup = path.as_os_str().to_owned();
    backup.push(".bak");
    std::fs::copy(path, &backup)?;
    // Written in place: a replaced file would lose its owner and permissions.
    std::fs::write(path, new)?;
    println!("\nSaved in {shown}; the previous file is {}. Restart the gateway now.", Path::new(&backup).display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use radlink_audio::devices::Bus;

    const EXAMPLE: &str = include_str!("../../../configs/gateway.example.toml");

    fn cards() -> Vec<DeviceInfo> {
        let mut v = Vec::new();
        for (id, name, bus, path) in [
            ("PCH", "HDA Intel PCH, Analog", Bus::Internal, "pci-0000:00:1f.3"),
            ("Device", "USB Audio", Bus::Usb, "pci-0000:00:14.0-usb-2"),
        ] {
            for pcm in ["hw", "plughw"] {
                v.push(DeviceInfo {
                    id: format!("alsa:{pcm}:CARD={id},DEV=0"),
                    name: name.into(),
                    bus,
                    path: Some(path.into()),
                    supports_input: true,
                    supports_output: true,
                    ..Default::default()
                });
            }
        }
        v
    }

    fn talk(answers: &str, levels: &[[f32; 2]]) -> (Res<String>, String) {
        let mut levels = levels.iter();
        let mut out = Vec::new();
        let listen = |_: &[DeviceInfo]| levels.next().unwrap().map(Ok).to_vec();
        let r = interview(EXAMPLE, &cards(), listen, &mut answers.as_bytes(), &mut out);
        (r, String::from_utf8(out).unwrap())
    }

    #[test]
    fn the_loudest_input_and_its_own_output_are_suggested() {
        let (text, _) = talk("\n\n\n\n\n\n", &[[-70.0, -20.0], [-18.0, -65.0]]);
        let text = text.unwrap();
        let c = radlink_config::parse(&text).unwrap();
        let usb = AudioSelector { by_path: Some("pci-0000:00:14.0-usb-2".into()), ..Default::default() };
        let pch = AudioSelector { by_path: Some("pci-0000:00:1f.3".into()), ..Default::default() };
        assert_eq!((&c.radios[0].audio_in, &c.radios[0].audio_out), (&usb, &usb));
        assert_eq!((&c.radios[1].audio_in, &c.radios[1].audio_out), (&pch, &pch));
        assert!(c.audio.capture);
        assert!(text.contains("# Tones you KNOW this radio can be set to."), "comments stay");
    }

    #[test]
    fn one_internal_card_serves_two_radios_as_left_and_right() {
        let quiet = [[-90.0, -90.0]; 2];
        let (text, out) = talk("\n1l\n\n\n1r\n\n", &quiet);
        let c = radlink_config::parse(&text.unwrap()).unwrap();
        assert!(out.contains("No input hears a signal"));
        assert_eq!(
            (c.radios[0].audio_in.channel, c.radios[1].audio_in.channel),
            (Some(Channel::Left), Some(Channel::Right))
        );
        assert_eq!(c.radios[1].audio_out.channel, Some(Channel::Right), "the output follows");
    }

    #[test]
    fn a_wrong_answer_is_asked_again_and_a_clash_is_refused() {
        let quiet = [[-90.0, -90.0]; 2];
        let (text, out) = talk("\n9\nx\n\n1\n1\n\n2\n2\n", &quiet);
        assert!(text.is_ok(), "{text:?}");
        assert_eq!(out.matches("Enter a number from 1 to 2").count(), 3);
        assert!(talk("\n1\n1\n\n1\n1\n", &quiet).0.unwrap_err().to_string().contains("not possible"));
        assert!(talk("\n1\n", &quiet).0.unwrap_err().to_string().contains("nothing was changed"));
    }
}
