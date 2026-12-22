//! Audio device enumeration and stable selection (independent of index).

use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::path::Path;

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::InterfaceType;
use radlink_config::{AudioSelector, Channel};

#[cfg(target_os = "linux")]
use crate::hardware::{Card, SYSFS};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Input,
    Output,
}

/// How a sound card is connected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Bus {
    Internal,
    Usb,
    Bluetooth,
    /// Emulated: a VM's own card or a test driver. No cable can be plugged into it.
    Virtual,
    #[default]
    Unknown,
}

impl Bus {
    pub fn name(self) -> &'static str {
        match self {
            Bus::Internal => "internal",
            Bus::Usb => "USB",
            Bus::Bluetooth => "Bluetooth",
            Bus::Virtual => "virtual",
            Bus::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Stable ID from CPAL (can be stored and re-read). Empty if the backend does not provide one.
    pub id: String,
    pub name: String,
    pub bus: Bus,
    /// Where the card is connected (Linux only). Unlike the ID it does not depend on the order in
    /// which cards are found.
    pub path: Option<String>,
    pub serial: Option<String>,
    /// HDMI, DisplayPort or S/PDIF: no radio is connected to those.
    pub digital: bool,
    pub supports_input: bool,
    pub supports_output: bool,
    pub default_sample_rate: Option<u32>,
    pub default_channels: Option<u16>,
}

/// ALSA lists one card as many PCMs. These open the card's input/output directly; surround and
/// plugin PCMs are never chosen automatically. Best first.
const PREFERRED_PCMS: [&str; 4] = ["plughw", "hw", "sysdefault", "front"];

impl DeviceInfo {
    /// The physical ALSA card this endpoint belongs to, if its ID says so (`alsa:hw:CARD=x,DEV=0`).
    /// WASAPI endpoint IDs do not name the card.
    pub fn card(&self) -> Option<&str> {
        let rest = self.id.strip_prefix("alsa:")?.split_once("CARD=")?.1;
        rest.split(',').next().filter(|c| !c.is_empty())
    }

    /// ALSA's number of the subdevice, if the ID names one.
    fn subdevice(&self) -> Option<u32> {
        self.id.split_once("DEV=")?.1.split(',').next()?.parse().ok()
    }

    fn pcm(&self) -> &str {
        self.id.split(':').nth(1).unwrap_or("")
    }

    fn pcm_rank(&self) -> usize {
        PREFERRED_PCMS.iter().position(|p| *p == self.pcm()).unwrap_or(PREFERRED_PCMS.len())
    }

    /// Different IDs with the same source deliver the same sound.
    fn source(&self) -> (&str, u32) {
        (self.card().unwrap_or(&self.id), self.subdevice().unwrap_or(0))
    }

    pub fn supports(&self, dir: Direction) -> bool {
        match dir {
            Direction::Input => self.supports_input,
            Direction::Output => self.supports_output,
        }
    }

    /// May be chosen without anyone naming it.
    pub fn usable(&self) -> bool {
        !self.digital
            && !matches!(self.bus, Bus::Virtual | Bus::Bluetooth)
            && (self.card().is_some() || !self.id.starts_with("alsa:"))
    }
}

/// CPAL lists ALSA cards by name and again by index. Drops the index aliases, unless there are more
/// of them than named cards: then one of them is a card we have no name for.
fn drop_index_aliases(hits: &mut Vec<&DeviceInfo>) {
    let by_index = |d: &DeviceInfo| d.card().is_some_and(|c| c.bytes().all(|b| b.is_ascii_digit()));
    let cards = |index: bool| {
        hits.iter().filter(|d| by_index(d) == index).filter_map(|d| d.card()).collect::<HashSet<_>>().len()
    };
    if cards(false) > 0 && cards(true) <= cards(false) {
        hits.retain(|d| !by_index(d));
    }
}

/// How [`pick_endpoint`] treats what is left to decide.
#[derive(Clone, Copy, Default)]
struct Pick {
    /// ALSA's `plughw` turns a mono input into two equal channels, so splitting needs the real one.
    raw: bool,
    /// Take the first subdevice, which is a card's main input or output, instead of giving up.
    first: bool,
}

/// Several endpoints of ONE card are the same soundcard: returns the single best PCM.
/// `None` if more than one card, or more than one equally good endpoint, matches.
fn pick_endpoint(hits: &[DeviceInfo], pick: Pick) -> Option<&DeviceInfo> {
    let mut hits: Vec<&DeviceInfo> = hits.iter().collect();
    // An internal card also lists its HDMI outputs. They count only if nothing else matches.
    if hits.iter().any(|d| !d.digital) {
        hits.retain(|d| !d.digital);
    }
    drop_index_aliases(&mut hits);
    if pick.raw {
        hits.retain(|d| d.card().is_none() || d.pcm() == "hw");
    }
    if let [one] = hits[..] {
        return Some(one);
    }
    let card = hits.first()?.card()?;
    if hits.iter().any(|d| d.card() != Some(card)) {
        return None;
    }
    let best = hits.iter().map(|d| d.pcm_rank()).min().filter(|r| *r < PREFERRED_PCMS.len())?;
    hits.retain(|d| d.pcm_rank() == best);
    if pick.first {
        return hits.into_iter().min_by_key(|d| d.subdevice());
    }
    match hits[..] {
        [one] => Some(one),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioError {
    Backend(String),
}

/// All devices reported by the backend, without opening any of them. Use this for monitoring.
pub fn scan_devices() -> Result<Vec<DeviceInfo>, AudioError> {
    enumerate(false)
}

/// Like [`scan_devices`], plus the default format. This briefly opens each idle device to ask it.
pub fn list_devices() -> Result<Vec<DeviceInfo>, AudioError> {
    enumerate(true)
}

fn enumerate(probe_format: bool) -> Result<Vec<DeviceInfo>, AudioError> {
    let host = cpal::default_host();
    let devices = host.devices().map_err(|e| AudioError::Backend(e.to_string()))?;
    let mut out = Vec::new();
    for dev in devices {
        let id = dev.id().map(|i| i.to_string()).unwrap_or_default();
        let desc = dev.description().ok();
        let interface = desc.as_ref().map(|d| d.interface_type()).unwrap_or_default();
        let mut d = DeviceInfo {
            name: desc.map(|d| d.name().to_string()).unwrap_or_else(|| id.clone()),
            id,
            bus: match interface {
                InterfaceType::BuiltIn | InterfaceType::Pci => Bus::Internal,
                InterfaceType::Usb => Bus::Usb,
                InterfaceType::Bluetooth => Bus::Bluetooth,
                InterfaceType::Virtual => Bus::Virtual,
                _ => Bus::Unknown,
            },
            digital: matches!(interface, InterfaceType::Hdmi | InterfaceType::DisplayPort | InterfaceType::Spdif),
            supports_input: dev.supports_input(),
            supports_output: dev.supports_output(),
            ..Default::default()
        };
        d.digital |= names_a_digital_output(&d.name);
        #[cfg(target_os = "linux")]
        if let Some(c) = d.card().and_then(|c| Card::find(Path::new(SYSFS), c)) {
            // ALSA's list says "both" when it does not know.
            d.supports_input &= c.has(d.subdevice(), Direction::Input);
            d.supports_output &= c.has(d.subdevice(), Direction::Output);
            (d.bus, d.path, d.serial) = (c.bus, c.path, c.serial);
        }
        let cfg = match (probe_format, d.supports_input) {
            (false, _) => None,
            (true, true) => dev.default_input_config().ok(),
            (true, false) => dev.default_output_config().ok(),
        };
        d.default_sample_rate = cfg.as_ref().map(|c| c.sample_rate());
        d.default_channels = cfg.as_ref().map(|c| c.channels());
        out.push(d);
    }
    Ok(out)
}

/// ALSA only says it in the name: `HDA Intel PCH, HDMI 0` or `HDA Intel PCH, ALC897 Digital`. What
/// comes before the comma is the card, which may well be called "USB Digital Audio".
fn names_a_digital_output(name: &str) -> bool {
    let pcm = name.rsplit(", ").next().unwrap_or(name).to_lowercase();
    ["hdmi", "displayport", "s/pdif", "spdif", "iec958"].iter().any(|w| pcm.contains(w))
        || (name.contains(", ") && pcm.contains("digital"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Found(DeviceInfo),
    /// More than one candidate: not picked at random.
    Ambiguous(Vec<DeviceInfo>),
    NotFound,
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_lowercase().contains(&needle.to_lowercase())
}

/// `by_path` is a physical path, which must match exactly (port 2 is not port 2.1), or part of an ID.
/// `/1` after the path names a card's second input or output.
fn at(d: &DeviceInfo, path: &str) -> bool {
    if ["pci-", "usb-", "platform-"].iter().any(|p| path.starts_with(p)) {
        let (place, subdevice) = match path.split_once('/') {
            Some((p, n)) => (p, Some(n)),
            None => (path, None),
        };
        d.path.as_deref() == Some(place) && subdevice.is_none_or(|n| d.subdevice().is_some_and(|d| d.to_string() == n))
    } else {
        contains_ci(&d.id, path)
    }
}

fn settle(hits: Vec<DeviceInfo>, pick: Pick) -> Resolution {
    if hits.is_empty() {
        return Resolution::NotFound;
    }
    match pick_endpoint(&hits, pick) {
        Some(d) => Resolution::Found(d.clone()),
        None => Resolution::Ambiguous(hits),
    }
}

/// Selects a device according to `AudioSelector`. Every selector that is set must match (AND).
/// `auto` depends on the other radios; see [`resolve_all`].
pub fn resolve(devices: &[DeviceInfo], sel: &AudioSelector, dir: Direction) -> Resolution {
    fn given(o: &Option<String>) -> Option<&str> {
        o.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    let (by_path, serial, name) = (given(&sel.by_path), given(&sel.usb_serial), given(&sel.name_contains));
    if by_path.is_none() && serial.is_none() && name.is_none() {
        return Resolution::NotFound;
    }
    let hits = devices
        .iter()
        .filter(|d| d.supports(dir))
        .filter(|d| {
            by_path.is_none_or(|p| at(d, p))
                && serial.is_none_or(|s| d.serial.as_deref() == Some(s))
                && name.is_none_or(|n| contains_ci(&d.name, n))
        })
        .cloned()
        .collect();
    settle(hits, Pick { raw: sel.channel.is_some(), first: false })
}

/// Selects the devices of all radios together.
///
/// `auto` takes the only real sound card, for a single radio or for a left/right pair. In every
/// other case it chooses nothing, because the wrong card could belong to another radio. Two radios
/// that end up with the same sound are both refused, however they were configured.
pub fn resolve_all(devices: &[DeviceInfo], slots: &[(Direction, &AudioSelector)]) -> Vec<Resolution> {
    let mut out: Vec<Resolution> = slots.iter().map(|(dir, sel)| resolve(devices, sel, *dir)).collect();
    for dir in [Direction::Input, Direction::Output] {
        let mine: Vec<usize> = (0..slots.len()).filter(|i| slots[*i].0 == dir).collect();
        let apart = |a: &usize, b: &usize| a == b || !Channel::overlap(slots[*a].1.channel, slots[*b].1.channel);
        let certain = mine.iter().all(|i| slots[*i].1.auto && mine.iter().all(|o| apart(i, o)));
        for &i in mine.iter().filter(|i| slots[**i].1.auto) {
            let hits: Vec<DeviceInfo> = devices.iter().filter(|d| d.supports(dir) && d.usable()).cloned().collect();
            out[i] = match settle(hits, Pick { raw: slots[i].1.channel.is_some(), first: true }) {
                Resolution::Found(d) if !certain => Resolution::Ambiguous(vec![d]),
                r => r,
            };
        }
        let mut shared = Vec::new();
        for (n, i) in mine.iter().enumerate() {
            for o in &mine[..n] {
                if let (Resolution::Found(a), Resolution::Found(b)) = (&out[*i], &out[*o]) {
                    if a.source() == b.source() && !apart(i, o) {
                        shared.extend([*i, *o]);
                    }
                }
            }
        }
        for i in shared {
            if let Resolution::Found(d) = out[i].clone() {
                out[i] = Resolution::Ambiguous(vec![d]);
            }
        }
    }
    out
}

/// One entry per thing a cable can be plugged into, for people to choose from.
pub fn endpoints(devices: &[DeviceInfo], dir: Direction) -> Vec<DeviceInfo> {
    let mut hits: Vec<&DeviceInfo> = devices
        .iter()
        .filter(|d| d.supports(dir) && (!d.id.starts_with("alsa:") || matches!(d.pcm(), "plughw" | "hw")))
        .collect();
    drop_index_aliases(&mut hits);
    hits.sort_by_key(|d| d.pcm_rank());
    let mut seen = HashSet::new();
    hits.retain(|d| seen.insert(d.source()));
    hits.into_iter().cloned().collect()
}

/// The most durable selector that finds exactly this device again.
pub fn selector_for(
    devices: &[DeviceInfo],
    d: &DeviceInfo,
    dir: Direction,
    channel: Option<Channel>,
) -> Option<AudioSelector> {
    let by = |path: String| AudioSelector { by_path: Some(path), channel, ..Default::default() };
    let candidates = [
        d.path.clone(),
        d.path.as_ref().zip(d.subdevice()).map(|(p, n)| format!("{p}/{n}")),
        Some(if channel.is_some() { d.id.replace(":plughw:", ":hw:") } else { d.id.clone() }),
    ]
    .map(|p| p.map(by));
    let found =
        |s: &AudioSelector| matches!(resolve(devices, s, dir), Resolution::Found(f) if f.source() == d.source());
    candidates.into_iter().flatten().find(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str, input: bool, output: bool) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            supports_input: input,
            supports_output: output,
            default_sample_rate: Some(48_000),
            default_channels: Some(1),
            ..Default::default()
        }
    }

    fn sel(name: Option<&str>, path: Option<&str>) -> AudioSelector {
        AudioSelector { by_path: path.map(Into::into), name_contains: name.map(Into::into), ..Default::default() }
    }

    /// Synthetic data; not a real device.
    fn fake() -> Vec<DeviceInfo> {
        vec![
            dev("alsa:hw:A", "USB Audio Card VHF", true, true),
            dev("alsa:hw:B", "USB Audio Card UHF", true, true),
            dev("alsa:hw:C", "HDA Intel", false, true),
        ]
    }

    #[test]
    fn finds_single_device_by_name_case_insensitive() {
        match resolve(&fake(), &sel(Some("card vhf"), None), Direction::Input) {
            Resolution::Found(d) => assert_eq!(d.id, "alsa:hw:A"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ambiguous_name_is_not_resolved_randomly() {
        assert!(
            matches!(resolve(&fake(), &sel(Some("USB Audio"), None), Direction::Input), Resolution::Ambiguous(v) if v.len() == 2)
        );
    }

    #[test]
    fn selectors_combine_with_and() {
        match resolve(&fake(), &sel(Some("USB Audio"), Some("hw:B")), Direction::Output) {
            Resolution::Found(d) => assert_eq!(d.id, "alsa:hw:B"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn direction_filters_devices() {
        assert_eq!(resolve(&fake(), &sel(Some("HDA"), None), Direction::Input), Resolution::NotFound);
        assert!(matches!(resolve(&fake(), &sel(Some("HDA"), None), Direction::Output), Resolution::Found(_)));
    }

    #[test]
    fn empty_selector_never_matches() {
        assert_eq!(resolve(&fake(), &AudioSelector::default(), Direction::Input), Resolution::NotFound);
        assert_eq!(resolve(&fake(), &sel(Some("  "), None), Direction::Input), Resolution::NotFound);
    }

    #[test]
    fn reorder_does_not_change_selection() {
        let mut v = fake();
        v.reverse();
        match resolve(&v, &sel(Some("UHF"), None), Direction::Input) {
            Resolution::Found(d) => assert_eq!(d.id, "alsa:hw:B"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn live_enumeration_does_not_panic() {
        // The result depends on the machine (a VM may have no devices); only make sure it does not crash.
        let _ = list_devices();
    }

    /// The endpoint list ALSA reports for one card, as seen on the audit machine.
    fn alsa_card(card: &str) -> Vec<DeviceInfo> {
        ["front", "surround51", "hw", "plughw", "sysdefault"]
            .iter()
            .map(|pcm| dev(&format!("alsa:{pcm}:CARD={card},DEV=0"), &format!("{card} {pcm}"), true, true))
            .collect()
    }

    #[test]
    fn endpoints_of_one_card_resolve_to_the_preferred_pcm() {
        let mut v = alsa_card("VHF");
        v.extend(alsa_card("UHF"));
        for _ in 0..2 {
            match resolve(&v, &sel(None, Some("CARD=VHF")), Direction::Input) {
                Resolution::Found(d) => assert_eq!(d.id, "alsa:plughw:CARD=VHF,DEV=0"),
                other => panic!("{other:?}"),
            }
            v.reverse();
        }
    }

    #[test]
    fn matches_on_two_cards_stay_ambiguous() {
        let mut v = alsa_card("Device");
        v.extend(alsa_card("Device_1"));
        assert!(matches!(resolve(&v, &sel(None, Some("CARD=Device")), Direction::Input), Resolution::Ambiguous(_)));
    }

    #[test]
    fn two_subdevices_of_one_card_stay_ambiguous() {
        let v = [dev("alsa:plughw:CARD=X,DEV=0", "a", true, true), dev("alsa:plughw:CARD=X,DEV=1", "b", true, true)];
        assert!(matches!(resolve(&v, &sel(None, Some("CARD=X")), Direction::Input), Resolution::Ambiguous(_)));
    }

    #[test]
    fn physical_card_is_only_reported_when_the_id_names_it() {
        assert_eq!(dev("alsa:hw:CARD=Intel,DEV=0", "x", true, true).card(), Some("Intel"));
        assert_eq!(dev("alsa:front:CARD=Intel", "x", true, true).card(), Some("Intel"));
        assert_eq!(dev("alsa:default", "x", true, true).card(), None);
        assert_eq!(dev("wasapi:{0.0.1}.{abc}", "x", true, true).card(), None);
    }

    #[test]
    fn numeric_aliases_of_the_same_card_do_not_make_it_ambiguous() {
        // CPAL lists each ALSA card by name and again by its (unstable) index.
        let v = [
            dev("alsa:plughw:CARD=0,DEV=0", "USB Audio", true, true),
            dev("alsa:plughw:CARD=Device,DEV=0", "USB Audio", true, true),
        ];
        match resolve(&v, &sel(Some("USB Audio"), None), Direction::Input) {
            Resolution::Found(d) => assert_eq!(d.id, "alsa:plughw:CARD=Device,DEV=0"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_second_card_known_only_by_index_stays_ambiguous() {
        let v = [
            dev("alsa:plughw:CARD=0,DEV=0", "USB Audio", true, true),
            dev("alsa:plughw:CARD=1,DEV=0", "USB Audio", true, true),
            dev("alsa:plughw:CARD=Device,DEV=0", "USB Audio", true, true),
        ];
        assert!(matches!(resolve(&v, &sel(Some("USB Audio"), None), Direction::Input), Resolution::Ambiguous(_)));
    }

    #[test]
    fn scanning_does_not_probe_formats() {
        // Probing opens the PCM, which would disturb a running stream once per second.
        if let Ok(v) = scan_devices() {
            assert!(v.iter().all(|d| d.default_sample_rate.is_none()));
        }
    }

    /// A card as ALSA lists it, with its real place.
    fn card(id: &str, name: &str, bus: Bus, path: &str, dirs: (bool, bool)) -> Vec<DeviceInfo> {
        ["hw", "plughw", "sysdefault", "surround51"]
            .iter()
            .map(|pcm| DeviceInfo {
                bus,
                path: Some(path.into()),
                ..dev(&format!("alsa:{pcm}:CARD={id},DEV=0"), name, dirs.0, dirs.1)
            })
            .collect()
    }
    fn dongles() -> Vec<DeviceInfo> {
        let mut v = card("Device", "USB PnP Sound Device, USB Audio", Bus::Usb, "pci-0000:00:14.0-usb-2", (true, true));
        v.extend(card(
            "Device_1",
            "USB PnP Sound Device, USB Audio",
            Bus::Usb,
            "pci-0000:00:14.0-usb-2.1",
            (true, true),
        ));
        v
    }
    fn internal() -> Vec<DeviceInfo> {
        let mut v = card("PCH", "HDA Intel PCH, ALC897 Analog", Bus::Internal, "pci-0000:00:1f.3", (true, true));
        for (pcm, n) in [("hw", 3), ("plughw", 3), ("hw", 7), ("plughw", 7)] {
            v.push(DeviceInfo {
                bus: Bus::Internal,
                path: Some("pci-0000:00:1f.3".into()),
                digital: true,
                ..dev(&format!("alsa:{pcm}:CARD=PCH,DEV={n}"), "HDA Intel PCH, HDMI 0", false, true)
            });
        }
        v
    }
    fn auto(channel: Option<Channel>) -> AudioSelector {
        AudioSelector { auto: true, channel, ..Default::default() }
    }
    fn ids(v: Vec<Resolution>) -> Vec<Option<String>> {
        v.into_iter().map(|r| if let Resolution::Found(d) = r { Some(d.id) } else { None }).collect()
    }
    const IN: Direction = Direction::Input;
    const OUT: Direction = Direction::Output;

    #[test]
    fn an_internal_card_is_found_despite_its_hdmi_outputs() {
        match resolve(&internal(), &sel(Some("PCH"), None), OUT) {
            Resolution::Found(d) => assert_eq!(d.id, "alsa:plughw:CARD=PCH,DEV=0"),
            r => panic!("{r:?}"),
        }
        assert!(matches!(resolve(&internal(), &sel(Some("HDMI"), None), OUT), Resolution::Ambiguous(_)));
    }

    #[test]
    fn equal_usb_cards_are_told_apart_by_their_port() {
        let v = dongles();
        assert!(matches!(resolve(&v, &sel(Some("USB PnP"), None), IN), Resolution::Ambiguous(_)));
        let port = |p: &str| ids(vec![resolve(&v, &sel(None, Some(p)), IN)]).remove(0);
        assert_eq!(port("pci-0000:00:14.0-usb-2").as_deref(), Some("alsa:plughw:CARD=Device,DEV=0"));
        assert_eq!(port("pci-0000:00:14.0-usb-2.1").as_deref(), Some("alsa:plughw:CARD=Device_1,DEV=0"));
        assert_eq!(port("pci-0000:00:14.0-usb-3"), None);
    }

    #[test]
    fn auto_takes_the_only_real_card_whatever_kind_it_is() {
        for (devices, id) in [(internal(), "PCH"), (dongles()[..4].to_vec(), "Device")] {
            let mut devices = devices;
            devices.extend(card("Intel", "HDA Intel", Bus::Virtual, "pci-0000:00:1b.0", (true, true)));
            devices.push(dev("alsa:default", "Default", true, true));
            let a = auto(None);
            let got = ids(resolve_all(&devices, &[(IN, &a), (OUT, &a)]));
            let want = Some(format!("alsa:plughw:CARD={id},DEV=0"));
            assert_eq!(got, [want.clone(), want]);
        }
        // Windows: one microphone, one loudspeaker, one HDMI screen.
        let mut w = vec![
            dev("wasapi:{0.0.1}.{a}", "Microphone (Realtek)", true, false),
            dev("wasapi:{0.0.0}.{b}", "Speakers (Realtek)", false, true),
            dev("wasapi:{0.0.0}.{c}", "SCREEN (NVIDIA)", false, true),
        ];
        w[2].digital = true;
        let got = ids(resolve_all(&w, &[(IN, &auto(None)), (OUT, &auto(None))]));
        assert_eq!(got, [Some("wasapi:{0.0.1}.{a}".into()), Some("wasapi:{0.0.0}.{b}".into())]);
    }

    #[test]
    fn auto_never_guesses() {
        let (a, l, r) = (auto(None), auto(Some(Channel::Left)), auto(Some(Channel::Right)));
        assert_eq!(ids(resolve_all(&dongles(), &[(IN, &a)])), [None], "two cards");
        assert_eq!(ids(resolve_all(&internal(), &[(IN, &a), (IN, &a)])), [None, None], "two radios, one card");
        let other = sel(Some("something else"), None);
        assert_eq!(ids(resolve_all(&internal(), &[(IN, &a), (IN, &other)])), [None, None], "a radio without its card");
        // The left/right pair of a single card is certain, and needs the unconverted device.
        let raw = Some("alsa:hw:CARD=PCH,DEV=0".to_string());
        assert_eq!(ids(resolve_all(&internal(), &[(IN, &l), (IN, &r)])), [raw.clone(), raw]);
        assert_eq!(resolve_all(&[], &[(IN, &a)]), [Resolution::NotFound]);
    }

    #[test]
    fn two_radios_never_get_the_same_sound_through_different_selectors() {
        let (by_name, by_path) = (sel(Some("ALC897"), None), sel(None, Some("pci-0000:00:1f.3")));
        assert_eq!(ids(resolve_all(&internal(), &[(IN, &by_name), (IN, &by_path)])), [None, None]);
        assert!(ids(resolve_all(&internal(), &[(IN, &by_name), (OUT, &by_path)])).iter().all(Option::is_some));
        let half = AudioSelector { channel: Some(Channel::Left), ..by_path.clone() };
        assert_eq!(
            ids(resolve_all(&internal(), &[(IN, &by_name), (IN, &half)])),
            [None, None],
            "half of the same card"
        );
    }

    #[test]
    fn people_choose_from_one_entry_per_socket_and_the_choice_is_durable() {
        let mut v = internal();
        v.extend(dongles());
        v.push(dev("alsa:plughw:CARD=0,DEV=0", "HDA Intel PCH, ALC897 Analog", true, true));
        let list = endpoints(&v, IN);
        let found: Vec<&str> = list.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            found,
            ["alsa:plughw:CARD=PCH,DEV=0", "alsa:plughw:CARD=Device,DEV=0", "alsa:plughw:CARD=Device_1,DEV=0"]
        );
        let s = selector_for(&v, &list[2], IN, None).unwrap();
        assert_eq!(s, sel(None, Some("pci-0000:00:14.0-usb-2.1")));
        // The second HDMI output needs more than the card's place; it is still found again.
        let hdmi = endpoints(&v, OUT).into_iter().find(|d| d.id.ends_with("DEV=7")).unwrap();
        let s = selector_for(&v, &hdmi, OUT, None).unwrap();
        assert_eq!(s, sel(None, Some("pci-0000:00:1f.3/7")));
        assert!(matches!(resolve(&v, &s, OUT), Resolution::Found(d) if d.id.ends_with("DEV=7")));
    }

    #[test]
    fn a_split_card_is_never_opened_through_the_converter() {
        // Without a known place only the ID is left.
        let v: Vec<DeviceInfo> = internal().into_iter().map(|d| DeviceInfo { path: None, ..d }).collect();
        let s = selector_for(&v, &endpoints(&v, IN)[0], IN, Some(Channel::Left)).unwrap();
        assert_eq!(ids(vec![resolve(&v, &s, IN)]), [Some("alsa:hw:CARD=PCH,DEV=0".into())]);
        let converted = AudioSelector { channel: Some(Channel::Left), ..sel(None, Some("alsa:plughw:CARD=PCH,DEV=0")) };
        assert_eq!(ids(vec![resolve(&v, &converted, IN)]), [None]);
    }

    #[test]
    fn digital_outputs_are_recognised_by_name() {
        for n in ["HDA NVidia, HDMI 0", "HDA Intel PCH, ALC897 Digital", "Digital Output (S/PDIF)"] {
            assert!(names_a_digital_output(n), "{n}");
        }
        for n in ["USB Digital Audio, USB Audio", "HDA Intel PCH, ALC897 Analog", "Digital Mic Array (Realtek)"] {
            assert!(!names_a_digital_output(n), "{n}");
        }
    }
}
