//! Configuration profiles, built-in voice/headphone presets, and `AutoEQ` / Equalizer APO `.txt` parser.

#![forbid(unsafe_code)]

pub mod autoeq;
pub mod builtins;
pub mod profile;

pub use autoeq::{AutoEqProfile, ParseError, format_equalizer_apo, parse_equalizer_apo};
pub use builtins::{
    HeadphonePreset, VoicePreset, builtin_headphone_presets, builtin_voice_presets,
    find_headphone_preset, find_voice_preset,
};
pub use profile::{KlearProfile, ProfileError};
