//! Pure-Rust WASAPI session normalization and application-level grouping.
//!
//! Windows applications (especially Chromium browsers, Electron apps like Discord, and
//! multi-process games) frequently open multiple concurrent WASAPI audio sessions.
//! This module groups them into one clean mixer strip per application (plus `System Sounds`),
//! mirroring the Windows 11 volume mixer and `EarTrumpet` UX.

use std::collections::BTreeMap;

use klear_ipc::AppAudioSession;

/// Stable session group identifier used for Windows System Sounds.
pub const SYSTEM_SOUNDS_SESSION_ID: &str = "system-sounds";

/// Friendly label displayed for Windows System Sounds.
pub const SYSTEM_SOUNDS_DISPLAY_NAME: &str = "System Sounds";

/// Raw per-session data sampled from `IAudioSessionControl2` / `ISimpleAudioVolume`.
#[derive(Debug, Clone, PartialEq)]
pub struct RawSessionSample {
    /// Underlying Windows session instance identifier.
    pub raw_id: String,
    /// Owning process ID (`0` for System Sounds).
    pub pid: u32,
    /// Whether `IAudioSessionControl2::IsSystemSoundsSession()` returned `S_OK`.
    pub is_system_sounds: bool,
    /// Raw WASAPI display name (may be empty or an indirect `@dll,-id` string).
    pub display_name: String,
    /// Optional resolved executable path (e.g. `C:\Program Files\Discord\Discord.exe`).
    pub process_path: Option<String>,
    /// Linear session volume (`0.0..=1.0`).
    pub volume: f32,
    /// Whether the session is currently muted.
    pub muted: bool,
    /// Instantaneous peak meter reading (`0.0..=1.0`).
    pub peak: f32,
    /// `true` when `AudioSessionStateActive`, `false` when `AudioSessionStateInactive`.
    pub is_active: bool,
}

/// Computes a deterministic application group key for a raw WASAPI session.
#[must_use]
pub fn group_key_for_session(
    is_system_sounds: bool,
    process_path: Option<&str>,
    pid: u32,
    raw_id: &str,
) -> String {
    if is_system_sounds || pid == 0 {
        return SYSTEM_SOUNDS_SESSION_ID.to_owned();
    }
    if let Some(path) = process_path {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return format!("app:{}", trimmed.to_ascii_lowercase());
        }
    }
    if pid > 0 {
        return format!("pid:{pid}");
    }
    format!("session:{raw_id}")
}

/// Resolves a clean human-readable application name from WASAPI metadata and executable path.
#[must_use]
pub fn friendly_name_for_session(
    is_system_sounds: bool,
    display_name: &str,
    process_path: Option<&str>,
    pid: u32,
) -> String {
    if is_system_sounds || pid == 0 {
        return SYSTEM_SOUNDS_DISPLAY_NAME.to_owned();
    }

    let trimmed = display_name.trim();
    // Ignore unresolved Windows indirect resource strings such as "@%SystemRoot%\System32\AudioSrv.Dll,-202"
    if !trimmed.is_empty() && !trimmed.starts_with('@') {
        return trimmed.to_owned();
    }

    if let Some(path) = process_path {
        if let Some(stem) = extract_exe_stem(path) {
            return prettify_exe_name(stem);
        }
    }

    format!("App (PID {pid})")
}

/// Aggregates raw WASAPI sessions into one [`AppAudioSession`] entry per application.
///
/// * `peak` is the maximum peak across all sessions in the group.
/// * `volume` prefers active child sessions' max volume (falling back to inactive max volume).
/// * `muted` is `true` only when every session in the group is muted.
/// * Output is deterministically sorted with `System Sounds` first, then case-insensitively by name.
#[must_use]
pub fn group_sessions(samples: &[RawSessionSample]) -> Vec<AppAudioSession> {
    struct Acc {
        session_id: String,
        pid: u32,
        display_name: String,
        active_volume: Option<f32>,
        fallback_volume: f32,
        all_muted: bool,
        max_peak: f32,
    }

    let mut groups: BTreeMap<String, Acc> = BTreeMap::new();

    for sample in samples {
        let key = group_key_for_session(
            sample.is_system_sounds,
            sample.process_path.as_deref(),
            sample.pid,
            &sample.raw_id,
        );
        let name = friendly_name_for_session(
            sample.is_system_sounds,
            &sample.display_name,
            sample.process_path.as_deref(),
            sample.pid,
        );
        let vol = if sample.volume.is_finite() {
            sample.volume.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let peak = if sample.peak.is_finite() {
            sample.peak.clamp(0.0, 1.0)
        } else {
            0.0
        };

        groups
            .entry(key.clone())
            .and_modify(|acc| {
                if sample.is_active {
                    acc.active_volume = Some(acc.active_volume.map_or(vol, |prev| prev.max(vol)));
                }
                acc.fallback_volume = acc.fallback_volume.max(vol);
                acc.all_muted &= sample.muted;
                acc.max_peak = acc.max_peak.max(peak);
                // Prefer a non-generic display name if a sibling session provided one
                if acc.display_name.starts_with("App (PID ") && !name.starts_with("App (PID ") {
                    acc.display_name.clone_from(&name);
                }
            })
            .or_insert_with(|| Acc {
                session_id: key,
                pid: sample.pid,
                display_name: name,
                active_volume: sample.is_active.then_some(vol),
                fallback_volume: vol,
                all_muted: sample.muted,
                max_peak: peak,
            });
    }

    let mut out: Vec<AppAudioSession> = groups
        .into_values()
        .map(|acc| AppAudioSession {
            session_id: acc.session_id,
            pid: acc.pid,
            display_name: acc.display_name,
            volume: acc.active_volume.unwrap_or(acc.fallback_volume),
            muted: acc.all_muted,
            peak: acc.max_peak,
        })
        .collect();

    out.sort_by(|a, b| {
        let a_sys = a.session_id == SYSTEM_SOUNDS_SESSION_ID;
        let b_sys = b.session_id == SYSTEM_SOUNDS_SESSION_ID;
        b_sys
            .cmp(&a_sys)
            .then_with(|| {
                a.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.display_name.to_ascii_lowercase())
            })
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    out
}

fn extract_exe_stem(path: &str) -> Option<&str> {
    let file_name = path.rsplit(['\\', '/']).next()?.trim();
    if file_name.is_empty() {
        return None;
    }
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .unwrap_or(file_name);
    (!stem.is_empty()).then_some(stem)
}

fn prettify_exe_name(stem: &str) -> String {
    match stem.to_ascii_lowercase().as_str() {
        "chrome" => "Google Chrome".to_owned(),
        "msedge" => "Microsoft Edge".to_owned(),
        "firefox" => "Mozilla Firefox".to_owned(),
        "brave" => "Brave".to_owned(),
        "opera" => "Opera".to_owned(),
        "discord" | "discordptb" | "discordcanary" => "Discord".to_owned(),
        "spotify" => "Spotify".to_owned(),
        "obs64" | "obs32" => "OBS Studio".to_owned(),
        "vlc" => "VLC".to_owned(),
        "steamwebhelper" => "Steam".to_owned(),
        _ => {
            let mut chars = stem.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => stem.to_owned(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_multi_process_browser_sessions_and_pins_system_sounds_first() {
        let samples = vec![
            RawSessionSample {
                raw_id: "chrome-1".to_owned(),
                pid: 4201,
                is_system_sounds: false,
                display_name: String::new(),
                process_path: Some(
                    r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_owned(),
                ),
                volume: 0.75,
                muted: false,
                peak: 0.35,
                is_active: true,
            },
            RawSessionSample {
                raw_id: "chrome-2".to_owned(),
                pid: 4208,
                is_system_sounds: false,
                display_name: String::new(),
                process_path: Some(
                    r"c:\program files\google\chrome\application\chrome.exe".to_owned(),
                ),
                volume: 0.50,
                muted: true,
                peak: 0.62,
                is_active: false,
            },
            RawSessionSample {
                raw_id: "sys-0".to_owned(),
                pid: 0,
                is_system_sounds: true,
                display_name: r"@%SystemRoot%\System32\AudioSrv.Dll,-202".to_owned(),
                process_path: None,
                volume: 0.80,
                muted: false,
                peak: 0.0,
                is_active: false,
            },
            RawSessionSample {
                raw_id: "discord-1".to_owned(),
                pid: 9001,
                is_system_sounds: false,
                display_name: "Discord".to_owned(),
                process_path: Some(r"C:\Users\Nat\AppData\Local\Discord\Discord.exe".to_owned()),
                volume: 1.0,
                muted: false,
                peak: 0.40,
                is_active: true,
            },
        ];

        let grouped = group_sessions(&samples);
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[0].session_id, SYSTEM_SOUNDS_SESSION_ID);
        assert_eq!(grouped[0].display_name, SYSTEM_SOUNDS_DISPLAY_NAME);
        assert_eq!(grouped[1].display_name, "Discord");
        assert_eq!(grouped[2].display_name, "Google Chrome");
        assert!((grouped[2].volume - 0.75).abs() < 1.0e-6);
        assert!(!grouped[2].muted);
        assert!((grouped[2].peak - 0.62).abs() < 1.0e-6);
    }

    #[test]
    fn suppresses_indirect_windows_resource_strings() {
        let name = friendly_name_for_session(
            false,
            r"@%SystemRoot%\System32\AudioSrv.Dll,-202",
            Some(r"C:\Apps\Spotify\Spotify.exe"),
            1234,
        );
        assert_eq!(name, "Spotify");
    }
}
