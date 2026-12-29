//! Built-in 1-click microphone presets and starter headphone EQ catalog.

use klear_dsp::{BiquadParams, CompressorParams, LimiterParams, MicChainConfig, NoiseGateParams};

/// Built-in 1-click voice preset metadata and DSP configuration.
#[derive(Debug, Clone)]
pub struct VoicePreset {
    /// Stable CLI/config identifier (e.g., `"discord-clear"`).
    pub id: &'static str,
    /// Display name shown in the UI.
    pub display_name: &'static str,
    /// Short description of the vocal character.
    pub description: &'static str,
    /// Complete microphone chain configuration.
    pub config: MicChainConfig,
}

/// Built-in headphone EQ preset entry (`AutoEQ` compatible).
#[derive(Debug, Clone)]
pub struct HeadphonePreset {
    /// Stable identifier (e.g., `"dt990-pro-250"`).
    pub id: &'static str,
    /// Brand and model name.
    pub display_name: &'static str,
    /// Embedded Equalizer APO `.txt` preset definition.
    pub equalizer_apo_txt: &'static str,
}

/// Returns Klear's built-in 1-click voice presets.
#[must_use]
pub fn builtin_voice_presets() -> Vec<VoicePreset> {
    vec![
        neutral_preset(),
        discord_clear_preset(),
        radio_preset(),
        podcast_preset(),
    ]
}

fn neutral_preset() -> VoicePreset {
    VoicePreset {
        id: "neutral",
        display_name: "Neutral",
        description: "Clean capture with 80 Hz rumble filter and safety limiter only.",
        config: MicChainConfig {
            bypass: false,
            muted: false,
            hpf_enabled: true,
            hpf_freq_hz: 80.0,
            gate: NoiseGateParams {
                enabled: false,
                ..NoiseGateParams::default()
            },
            eq_bands: MicChainConfig::default().eq_bands,
            compressor: CompressorParams {
                enabled: false,
                ..CompressorParams::default()
            },
            limiter: LimiterParams::mic_default(),
            output_gain_db: 0.0,
        },
    }
}

fn discord_clear_preset() -> VoicePreset {
    VoicePreset {
        id: "discord-clear",
        display_name: "Discord Clear",
        description: "Crisp speech intelligibility with keyboard-safe noise gate and gentle leveling.",
        config: MicChainConfig {
            bypass: false,
            muted: false,
            hpf_enabled: true,
            hpf_freq_hz: 90.0,
            gate: NoiseGateParams {
                enabled: true,
                open_threshold_db: -40.0,
                close_threshold_db: -46.0,
                attack_ms: 4.0,
                hold_ms: 90.0,
                release_ms: 140.0,
                range_db: -60.0,
            },
            eq_bands: [
                BiquadParams::peak(140.0, 1.0, 1.0),
                BiquadParams::peak(320.0, -2.5, 1.4),
                BiquadParams::flat_peak(1_000.0),
                BiquadParams::peak(3_200.0, 2.5, 1.2),
                BiquadParams::high_shelf(9_000.0, 1.5, 0.7),
            ],
            compressor: CompressorParams {
                enabled: true,
                threshold_db: -18.0,
                ratio: 3.0,
                knee_db: 6.0,
                attack_ms: 8.0,
                release_ms: 100.0,
                makeup_gain_db: 2.5,
            },
            limiter: LimiterParams::mic_default(),
            output_gain_db: 0.0,
        },
    }
}

fn radio_preset() -> VoicePreset {
    VoicePreset {
        id: "radio",
        display_name: "Radio Voice",
        description: "Warm broadcast presence with rich low-end and assertive compression.",
        config: MicChainConfig {
            bypass: false,
            muted: false,
            hpf_enabled: true,
            hpf_freq_hz: 75.0,
            gate: NoiseGateParams {
                enabled: true,
                open_threshold_db: -42.0,
                close_threshold_db: -48.0,
                attack_ms: 3.0,
                hold_ms: 100.0,
                release_ms: 160.0,
                range_db: -70.0,
            },
            eq_bands: [
                BiquadParams::low_shelf(130.0, 3.5, 0.75),
                BiquadParams::peak(380.0, -3.0, 1.5),
                BiquadParams::peak(1_500.0, 1.0, 1.2),
                BiquadParams::peak(4_000.0, 3.0, 1.1),
                BiquadParams::high_shelf(10_000.0, 2.0, 0.7),
            ],
            compressor: CompressorParams {
                enabled: true,
                threshold_db: -22.0,
                ratio: 4.0,
                knee_db: 6.0,
                attack_ms: 5.0,
                release_ms: 90.0,
                makeup_gain_db: 4.0,
            },
            limiter: LimiterParams::mic_default(),
            output_gain_db: 0.0,
        },
    }
}

fn podcast_preset() -> VoicePreset {
    VoicePreset {
        id: "podcast",
        display_name: "Podcast Studio",
        description: "Balanced studio vocal tone with smooth dynamics and controlled sibilance.",
        config: MicChainConfig {
            bypass: false,
            muted: false,
            hpf_enabled: true,
            hpf_freq_hz: 80.0,
            gate: NoiseGateParams {
                enabled: true,
                open_threshold_db: -44.0,
                close_threshold_db: -50.0,
                attack_ms: 5.0,
                hold_ms: 120.0,
                release_ms: 180.0,
                range_db: -50.0,
            },
            eq_bands: [
                BiquadParams::low_shelf(120.0, 2.0, 0.7),
                BiquadParams::peak(280.0, -2.0, 1.3),
                BiquadParams::peak(2_800.0, 2.0, 1.2),
                BiquadParams::peak(6_500.0, -1.5, 2.5),
                BiquadParams::high_shelf(11_000.0, 1.5, 0.7),
            ],
            compressor: CompressorParams {
                enabled: true,
                threshold_db: -20.0,
                ratio: 3.2,
                knee_db: 8.0,
                attack_ms: 10.0,
                release_ms: 120.0,
                makeup_gain_db: 3.0,
            },
            limiter: LimiterParams::mic_default(),
            output_gain_db: 0.0,
        },
    }
}

/// Finds a built-in voice preset by identifier (case-insensitive).
#[must_use]
pub fn find_voice_preset(id: &str) -> Option<VoicePreset> {
    builtin_voice_presets()
        .into_iter()
        .find(|p| p.id.eq_ignore_ascii_case(id))
}

/// Returns a starter catalog of popular headphone EQ profiles (expandable via `.txt` import).
#[must_use]
pub fn builtin_headphone_presets() -> Vec<HeadphonePreset> {
    vec![
        HeadphonePreset {
            id: "flat",
            display_name: "Flat (Bypass EQ)",
            equalizer_apo_txt: "Preamp: 0.0 dB\nFilter 1: OFF PK Fc 1000 Hz Gain 0.0 dB Q 1.0\n",
        },
        HeadphonePreset {
            id: "fps-footsteps",
            display_name: "FPS Footsteps Focus",
            equalizer_apo_txt: "\
Preamp: -4.2 dB
Filter 1: ON LSC Fc 110 Hz Gain -3.0 dB Q 0.71
Filter 2: ON PK Fc 250 Hz Gain -2.0 dB Q 1.20
Filter 3: ON PK Fc 2200 Hz Gain 3.0 dB Q 1.10
Filter 4: ON PK Fc 4500 Hz Gain 3.5 dB Q 1.40
Filter 5: ON HSC Fc 9500 Hz Gain -1.5 dB Q 0.71
",
        },
        HeadphonePreset {
            id: "dt990-pro-250",
            display_name: "Beyerdynamic DT 990 Pro (250 Ohm — Smooth Treble)",
            equalizer_apo_txt: "\
Preamp: -4.8 dB
Filter 1: ON LSC Fc 105 Hz Gain 4.5 dB Q 0.71
Filter 2: ON PK Fc 190 Hz Gain -3.2 dB Q 0.90
Filter 3: ON PK Fc 2400 Hz Gain 2.5 dB Q 1.60
Filter 4: ON PK Fc 5800 Hz Gain -3.8 dB Q 3.00
Filter 5: ON PK Fc 8400 Hz Gain -6.0 dB Q 3.50
",
        },
        HeadphonePreset {
            id: "hd560s",
            display_name: "Sennheiser HD 560S (Harman Warmth)",
            equalizer_apo_txt: "\
Preamp: -5.2 dB
Filter 1: ON LSC Fc 105 Hz Gain 5.0 dB Q 0.71
Filter 2: ON PK Fc 1800 Hz Gain 1.5 dB Q 1.40
Filter 3: ON PK Fc 4400 Hz Gain -2.5 dB Q 2.20
Filter 4: ON HSC Fc 10000 Hz Gain -1.0 dB Q 0.71
",
        },
        HeadphonePreset {
            id: "hyperx-cloud-ii",
            display_name: "HyperX Cloud II (Balanced)",
            equalizer_apo_txt: "\
Preamp: -4.0 dB
Filter 1: ON LSC Fc 100 Hz Gain -2.0 dB Q 0.71
Filter 2: ON PK Fc 220 Hz Gain -2.5 dB Q 1.20
Filter 3: ON PK Fc 1600 Hz Gain 2.5 dB Q 1.30
Filter 4: ON PK Fc 3800 Hz Gain 3.8 dB Q 1.60
Filter 5: ON PK Fc 8000 Hz Gain -2.8 dB Q 2.80
",
        },
    ]
}

/// Finds a built-in headphone preset by identifier (case-insensitive).
#[must_use]
pub fn find_headphone_preset(id: &str) -> Option<HeadphonePreset> {
    builtin_headphone_presets()
        .into_iter()
        .find(|p| p.id.eq_ignore_ascii_case(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autoeq::parse_equalizer_apo;

    #[test]
    fn all_builtin_headphone_presets_parse_cleanly() {
        for preset in builtin_headphone_presets() {
            let parsed = parse_equalizer_apo(preset.equalizer_apo_txt)
                .unwrap_or_else(|e| panic!("preset '{}' failed to parse: {e}", preset.id));
            assert_ne!(parsed.bands.len(), 0);
        }
    }

    #[test]
    fn voice_preset_lookup_is_case_insensitive() {
        assert!(find_voice_preset("DISCORD-CLEAR").is_some());
        assert!(find_voice_preset("radio").is_some());
        assert!(find_voice_preset("nonexistent").is_none());
    }
}
