//! Audio device enumeration and stable selection (independent of index).

use std::collections::HashSet;

use cpal::traits::{DeviceTrait, HostTrait};
use radlink_config::AudioSelector;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Stable ID from CPAL (can be stored and re-read). Empty if the backend does not provide one.
    pub id: String,
    pub name: String,
    pub manufacturer: Option<String>,
    pub address: Option<String>,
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

    fn pcm_rank(&self) -> usize {
        let pcm = self.id.split(':').nth(1).unwrap_or("");
        PREFERRED_PCMS.iter().position(|p| *p == pcm).unwrap_or(PREFERRED_PCMS.len())
    }
}

/// Several endpoints of ONE card are the same soundcard: returns the single best PCM.
/// `None` if more than one card, or more than one equally good endpoint, matches.
fn pick_endpoint(hits: &[DeviceInfo]) -> Option<&DeviceInfo> {
    let mut hits: Vec<&DeviceInfo> = hits.iter().collect();
    // CPAL lists ALSA cards by name and again by index. Ignore the index aliases, unless there are
    // more of them than named cards: then one of them is a card we have no name for.
    let by_index = |d: &DeviceInfo| d.card().is_some_and(|c| c.bytes().all(|b| b.is_ascii_digit()));
    let cards = |index: bool| {
        hits.iter().filter(|d| by_index(d) == index).filter_map(|d| d.card()).collect::<HashSet<_>>().len()
    };
    if cards(false) > 0 && cards(true) <= cards(false) {
        hits.retain(|d| !by_index(d));
    }
    let card = hits.first()?.card()?;
    if hits.iter().any(|d| d.card() != Some(card)) {
        return None;
    }
    let best = hits.iter().map(|d| d.pcm_rank()).min().filter(|r| *r < PREFERRED_PCMS.len())?;
    let mut it = hits.iter().copied().filter(|d| d.pcm_rank() == best);
    let first = it.next();
    if it.next().is_some() {
        None
    } else {
        first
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
        let supports_input = dev.supports_input();
        let supports_output = dev.supports_output();
        let cfg = match (probe_format, supports_input) {
            (false, _) => None,
            (true, true) => dev.default_input_config().ok(),
            (true, false) => dev.default_output_config().ok(),
        };
        out.push(DeviceInfo {
            name: desc.as_ref().map(|d| d.name().to_string()).unwrap_or_else(|| id.clone()),
            manufacturer: desc.as_ref().and_then(|d| d.manufacturer().map(str::to_string)),
            address: desc.as_ref().and_then(|d| d.address().map(str::to_string)),
            id,
            supports_input,
            supports_output,
            default_sample_rate: cfg.as_ref().map(|c| c.sample_rate()),
            default_channels: cfg.as_ref().map(|c| c.channels()),
        });
    }
    Ok(out)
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

/// Selects a device according to `AudioSelector`. Every selector that is set must match (AND).
/// `by_path`/`usb_serial` are matched against the ID and address reported by the backend.
pub fn resolve(devices: &[DeviceInfo], sel: &AudioSelector, dir: Direction) -> Resolution {
    let given = |o: &Option<String>| o.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (by_path, serial, name) = (given(&sel.by_path), given(&sel.usb_serial), given(&sel.name_contains));
    if by_path.is_none() && serial.is_none() && name.is_none() {
        return Resolution::NotFound;
    }
    let hits: Vec<DeviceInfo> = devices
        .iter()
        .filter(|d| match dir {
            Direction::Input => d.supports_input,
            Direction::Output => d.supports_output,
        })
        .filter(|d| {
            let ident = format!("{} {}", d.id, d.address.as_deref().unwrap_or(""));
            by_path.as_deref().is_none_or(|p| contains_ci(&ident, p))
                && serial.as_deref().is_none_or(|s| contains_ci(&ident, s))
                && name.as_deref().is_none_or(|n| contains_ci(&d.name, n))
        })
        .cloned()
        .collect();
    match hits.len() {
        0 => Resolution::NotFound,
        1 => Resolution::Found(hits.into_iter().next().expect("exactly one element")),
        _ => match pick_endpoint(&hits) {
            Some(d) => Resolution::Found(d.clone()),
            None => Resolution::Ambiguous(hits),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str, input: bool, output: bool) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            manufacturer: None,
            address: Some(format!("usb-{id}")),
            supports_input: input,
            supports_output: output,
            default_sample_rate: Some(48_000),
            default_channels: Some(1),
        }
    }

    fn sel(name: Option<&str>, path: Option<&str>) -> AudioSelector {
        AudioSelector { by_path: path.map(Into::into), usb_serial: None, name_contains: name.map(Into::into) }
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
}
