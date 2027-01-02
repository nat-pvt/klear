//! Heuristic detection of common Windows virtual audio cables for v0.1 fallback mode.

use klear_ipc::AudioDeviceInfo;

use crate::config::{VirtualCableKind, VirtualCableMatch};

/// Identifies whether a Windows render endpoint name matches a known virtual audio cable.
#[must_use]
pub fn detect_virtual_cable_kind(device_name: &str) -> Option<VirtualCableKind> {
    let lower = device_name.to_ascii_lowercase();

    if lower.contains("voicemeeter") {
        return Some(VirtualCableKind::VoiceMeeter);
    }
    if lower.contains("vb-audio virtual cable")
        || lower.contains("vb-audio hi-fi cable")
        || lower.contains("cable input")
        || lower.contains("cable-a input")
        || lower.contains("cable-b input")
    {
        return Some(VirtualCableKind::VbCable);
    }
    if lower.contains("virtual audio cable") {
        return Some(VirtualCableKind::VirtualAudioCable);
    }
    if lower.contains("virtual cable") || lower.contains("virtual audio") {
        return Some(VirtualCableKind::GenericVirtual);
    }

    None
}

/// Scans `output_devices` and returns recognized virtual cable endpoints sorted by preference
/// (VB-CABLE first, then `VoiceMeeter`, Virtual Audio Cable, and generic virtual endpoints).
#[must_use]
pub fn detect_virtual_cable_devices(output_devices: &[AudioDeviceInfo]) -> Vec<VirtualCableMatch> {
    let mut matches: Vec<VirtualCableMatch> = output_devices
        .iter()
        .filter_map(|device| {
            detect_virtual_cable_kind(&device.name).map(|kind| VirtualCableMatch {
                device: device.clone(),
                kind,
            })
        })
        .collect();

    matches.sort_by_key(|m| match m.kind {
        VirtualCableKind::VbCable => 0_u8,
        VirtualCableKind::VoiceMeeter => 1,
        VirtualCableKind::VirtualAudioCable => 2,
        VirtualCableKind::GenericVirtual => 3,
    });
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_and_prioritizes_common_virtual_cables() {
        let devices = vec![
            AudioDeviceInfo {
                id: "dev-1".to_owned(),
                name: "Headphones (Realtek High Definition Audio)".to_owned(),
                is_default: true,
            },
            AudioDeviceInfo {
                id: "dev-2".to_owned(),
                name: "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)".to_owned(),
                is_default: false,
            },
            AudioDeviceInfo {
                id: "dev-3".to_owned(),
                name: "CABLE Input (VB-Audio Virtual Cable)".to_owned(),
                is_default: false,
            },
            AudioDeviceInfo {
                id: "dev-4".to_owned(),
                name: "Line 1 (Virtual Audio Cable)".to_owned(),
                is_default: false,
            },
        ];

        let detected = detect_virtual_cable_devices(&devices);
        assert_eq!(detected.len(), 3);
        assert_eq!(detected[0].kind, VirtualCableKind::VbCable);
        assert_eq!(detected[0].device.id, "dev-3");
        assert_eq!(detected[1].kind, VirtualCableKind::VoiceMeeter);
        assert_eq!(detected[2].kind, VirtualCableKind::VirtualAudioCable);
    }
}
