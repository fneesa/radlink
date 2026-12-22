//! Audio device enumeration and stable selection (independent of index).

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioError {
    Backend(String),
}

/// List of all devices reported by the backend. Does not open a stream.
pub fn list_devices() -> Result<Vec<DeviceInfo>, AudioError> {
    let host = cpal::default_host();
    let devices = host.devices().map_err(|e| AudioError::Backend(e.to_string()))?;
    let mut out = Vec::new();
    for dev in devices {
        let id = dev.id().map(|i| i.to_string()).unwrap_or_default();
        let desc = dev.description().ok();
        let supports_input = dev.supports_input();
        let supports_output = dev.supports_output();
        let cfg = if supports_input { dev.default_input_config() } else { dev.default_output_config() }.ok();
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
            by_path.as_deref().map_or(true, |p| contains_ci(&ident, p))
                && serial.as_deref().map_or(true, |s| contains_ci(&ident, s))
                && name.as_deref().map_or(true, |n| contains_ci(&d.name, n))
        })
        .cloned()
        .collect();
    match hits.len() {
        0 => Resolution::NotFound,
        1 => Resolution::Found(hits.into_iter().next().expect("exactly one element")),
        _ => Resolution::Ambiguous(hits),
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
}
