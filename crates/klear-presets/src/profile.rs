//! Serializable Klear user profiles (TOML persistence).

use klear_ai::DenoiserMode;
use klear_dsp::{MicChainConfig, OutputChainConfig};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current configuration schema version.
pub const PROFILE_SCHEMA_VERSION: u32 = 1;

/// Hard upper bound on TOML profile size (`256 KiB`) to protect against `DoS`.
pub const MAX_PROFILE_BYTES: usize = 256 * 1024;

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
    /// Input exceeds [`MAX_PROFILE_BYTES`].
    #[error("profile size {bytes} bytes exceeds maximum allowed {MAX_PROFILE_BYTES} bytes")]
    InputTooLarge { bytes: usize },
    /// Profile declares an unsupported schema version.
    #[error("unsupported profile schema_version {found} (supported: 1..={supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },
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

    /// Parses a profile from TOML text and validates schema version and size limits.
    ///
    /// # Errors
    /// Returns [`ProfileError`] if the payload exceeds [`MAX_PROFILE_BYTES`], has invalid TOML,
    /// or uses an unsupported `schema_version`.
    pub fn from_toml(raw: &str) -> Result<Self, ProfileError> {
        if raw.len() > MAX_PROFILE_BYTES {
            return Err(ProfileError::InputTooLarge { bytes: raw.len() });
        }
        let profile: Self = toml::from_str(raw)?;
        if profile.schema_version == 0 || profile.schema_version > PROFILE_SCHEMA_VERSION {
            return Err(ProfileError::UnsupportedSchemaVersion {
                found: profile.schema_version,
                supported: PROFILE_SCHEMA_VERSION,
            });
        }
        Ok(profile)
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

    #[test]
    fn rejects_unsupported_schema_version_and_oversized_payload() {
        let future_profile = KlearProfile {
            schema_version: PROFILE_SCHEMA_VERSION + 1,
            ..KlearProfile::default()
        };
        let encoded = future_profile.to_toml().expect("serialize");
        assert!(matches!(
            KlearProfile::from_toml(&encoded),
            Err(ProfileError::UnsupportedSchemaVersion { .. })
        ));

        let huge = "x".repeat(MAX_PROFILE_BYTES + 1);
        assert!(matches!(
            KlearProfile::from_toml(&huge),
            Err(ProfileError::InputTooLarge { .. })
        ));
    }
}
