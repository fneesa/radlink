//! Enumerasi perangkat USB Windows lewat SetupAPI dan Configuration Manager.
//!
//! Seluruh fungsi di sini hanya membaca registry dan status perangkat. Tidak ada
//! pemanggilan yang membuka port serial atau mengirim data ke perangkat.

use std::mem::size_of;

use radlink_domain::UsbDeviceInfo;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CONFIGRET, CM_DEVNODE_STATUS_FLAGS, CM_PROB, DIGCF_PRESENT, DN_HAS_PROBLEM, HDEVINFO, SP_DEVINFO_DATA,
    SPDRP_DEVICEDESC, SPDRP_FRIENDLYNAME, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceRegistryPropertyW,
    SETUP_DI_REGISTRY_PROPERTY, CM_Get_DevNode_Status,
};
use windows::Win32::Foundation::ERROR_NO_MORE_ITEMS;
use windows::core::w;

use super::{parse_com_port, parse_serial, parse_vid_pid};
use crate::SourceError;

/// Kode sukses Configuration Manager (CR_SUCCESS).
const CR_SUCCESS: CONFIGRET = CONFIGRET(0);

/// Membebaskan HDEVINFO saat keluar dari scope, termasuk saat terjadi error.
struct DeviceInfoSet(HDEVINFO);

impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

pub fn enumerate_usb() -> Result<Vec<UsbDeviceInfo>, SourceError> {
    let set = unsafe { SetupDiGetClassDevsW(None, w!("USB"), None, DIGCF_PRESENT) }
        .map_err(|e| SourceError::Failed(format!("SetupDiGetClassDevsW gagal: {e}")))?;
    let set = DeviceInfoSet(set);

    let mut devices = Vec::new();
    let mut index: u32 = 0;
    loop {
        let mut data = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        match unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() => break,
            Err(e) => return Err(SourceError::Failed(format!("SetupDiEnumDeviceInfo gagal: {e}"))),
        }
        index += 1;

        // Perangkat yang gagal dibaca dilewati, bukan menggagalkan seluruh snapshot.
        if let Some(device) = read_device(&set, &data) {
            devices.push(device);
        }
    }
    Ok(devices)
}

fn read_device(set: &DeviceInfoSet, data: &SP_DEVINFO_DATA) -> Option<UsbDeviceInfo> {
    let instance_id = instance_id(set, data)?;
    let (vid, pid) = parse_vid_pid(&instance_id)?;

    let friendly = property_string(set, data, SPDRP_FRIENDLYNAME);
    let description = friendly
        .clone()
        .or_else(|| property_string(set, data, SPDRP_DEVICEDESC))
        .unwrap_or_else(|| "Perangkat USB".into());
    let com_port = friendly.as_deref().and_then(parse_com_port);

    Some(UsbDeviceInfo {
        serial: parse_serial(&instance_id),
        problem_code: problem_code(data),
        instance_id,
        vid,
        pid,
        description,
        com_port,
    })
}

fn instance_id(set: &DeviceInfoSet, data: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buf = vec![0u16; 512];
    let mut required = 0u32;
    unsafe {
        SetupDiGetDeviceInstanceIdW(set.0, data, Some(&mut buf), Some(&mut required)).ok()?;
    }
    Some(utf16_until_nul(&buf))
}

/// Membaca properti registry perangkat sebagai string. Mengembalikan `None` jika tidak ada.
fn property_string(set: &DeviceInfoSet, data: &SP_DEVINFO_DATA, prop: SETUP_DI_REGISTRY_PROPERTY) -> Option<String> {
    let mut reg_type = 0u32;
    let mut required = 0u32;
    // Panggilan pertama hanya untuk mengetahui ukuran buffer.
    let _ = unsafe {
        SetupDiGetDeviceRegistryPropertyW(set.0, data, prop, Some(&mut reg_type), None, Some(&mut required))
    };
    if required == 0 {
        return None;
    }

    let mut buf = vec![0u8; required as usize];
    unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            set.0,
            data,
            prop,
            Some(&mut reg_type),
            Some(buf.as_mut_slice()),
            Some(&mut required),
        )
        .ok()?;
    }

    let units: Vec<u16> = buf
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    let text = utf16_until_nul(&units);
    (!text.is_empty()).then_some(text)
}

/// Mengembalikan kode masalah Configuration Manager bila perangkat melaporkan masalah.
fn problem_code(data: &SP_DEVINFO_DATA) -> Option<u32> {
    let mut status = CM_DEVNODE_STATUS_FLAGS(0);
    let mut problem = CM_PROB(0);
    let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, data.DevInst, 0) };
    if result != CR_SUCCESS {
        return None;
    }
    (status.0 & DN_HAS_PROBLEM.0 != 0).then_some(problem.0)
}

fn utf16_until_nul(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}
