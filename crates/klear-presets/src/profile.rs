//! Serializable Klear user profiles (TOML persistence).

use klear_ai::DenoiserMode;
use klear_dsp::{MicChainConfig, OutputChainConfig};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current configuration schema version.
pub const PROFILE_SCHEMA_VERSION: u32 = 1;

/// Complete Klear audio profile combining mic, AI denoiser, and headphone EQ settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KlearProfile {
    /// Schema version for forward-compatible migrations.
    pub schema_version: u32,
    /// User-visible profile name (e.g., `"Gaming"`, `"Work"`, `"Podcast"`).
    pub name: String,
    /// Selected AI noise suppression backend.
    pub denoiser_mode: DenoiserMode,
    /// Microphone DSP chain settings.
    pub mic: MicChainConfig,
    /// Headphone / output EQ chain settings.
    pub output: OutputChainConfig,
}

impl Default for KlearProfile {
    fn default() -> Self {
        Self {
            schema_version: PROFILE_SCHEMA_VERSION,
            name: "Default".to_owned(),
            denoiser_mode: DenoiserMode::Rnnoise,
            mic: MicChainConfig::default(),
            output: OutputChainConfig::default(),
        }
    }
}

/// Errors encountered while serializing or deserializing a [`KlearProfile`].
#[derive(Debug, Error)]
pub enum ProfileError {
    /// Failed to serialize profile to TOML.
    #[error("failed to serialize profile: {0}")]
    Serialize(#[from] toml::ser::Error),
    /// Failed to deserialize profile from TOML.
    #[error("failed to parse profile: {0}")]
    Deserialize(#[from] toml::de::Error),
}

impl KlearProfile {
    /// Serializes this profile as pretty TOML.
    ///
    /// # Errors
    /// Returns [`ProfileError::Serialize`] if TOML encoding fails.
    pub fn to_toml(&self) -> Result<String, ProfileError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Parses a profile from TOML text.
    ///
    /// # Errors
    /// Returns [`ProfileError::Deserialize`] if the TOML syntax or schema is invalid.
    pub fn from_toml(raw: &str) -> Result<Self, ProfileError> {
        Ok(toml::from_str(raw)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_toml_roundtrip() {
        let profile = KlearProfile::default();
        let encoded = profile.to_toml().expect("default profile should serialize");
        let decoded = KlearProfile::from_toml(&encoded).expect("TOML should deserialize");
        assert_eq!(profile, decoded);
    }
}
