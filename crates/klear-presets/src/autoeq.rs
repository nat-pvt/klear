//! Parser and serializer for `AutoEQ` and Equalizer APO `ParametricEQ` `.txt` files.
//!
//! Supports standard formats such as:
//! ```text
//! Preamp: -6.2 dB
//! Filter 1: ON PK Fc 105 Hz Gain 5.5 dB Q 0.70
//! Filter 2: ON LSC Fc 105 Hz Gain 4.0 dB Q 0.71
//! Filter 3: OFF HSC Fc 8000 Hz Gain -2.5 dB Q 0.71
//! ```

use std::fmt::Write as _;

use klear_dsp::{BiquadParams, FilterType, OutputChainConfig};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum number of parametric bands supported by Klear's headphone EQ.
pub const MAX_EQ_BANDS: usize = 10;

/// Parsed `AutoEQ` / Equalizer APO parametric EQ profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoEqProfile {
    /// Preamp gain in dB (typically negative to prevent clipping).
    pub preamp_db: f32,
    /// Parsed filter bands (at most [`MAX_EQ_BANDS`]).
    pub bands: Vec<BiquadParams>,
    /// Number of extra filters skipped if the source file exceeded 10 bands.
    pub truncated_bands: usize,
}

impl AutoEqProfile {
    /// Converts this `AutoEQ` profile into a Klear 10-band [`OutputChainConfig`].
    #[must_use]
    pub fn to_output_config(&self) -> OutputChainConfig {
        let mut eq_bands = OutputChainConfig::default().eq_bands;
        for (dst, src) in eq_bands.iter_mut().zip(self.bands.iter().copied()) {
            *dst = src;
        }
        OutputChainConfig {
            auto_preamp: false,
            preamp_db: self.preamp_db.clamp(-24.0, 12.0),
            eq_bands,
            ..OutputChainConfig::default()
        }
    }
}

/// Errors encountered while parsing an `AutoEQ` / Equalizer APO `.txt` file.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    /// Input contained no valid `Preamp:` or `Filter:` directives.
    #[error("no Equalizer APO Preamp or Filter directives found")]
    EmptyProfile,
    /// A directive line had invalid syntax.
    #[error("invalid syntax on line {line}: {reason}")]
    InvalidLine { line: usize, reason: String },
}

/// Parses an Equalizer APO / `AutoEQ` `.txt` profile into [`AutoEqProfile`].
///
/// # Errors
/// Returns [`ParseError::EmptyProfile`] if no directives were found, or [`ParseError::InvalidLine`]
/// if a recognized directive contains malformed numeric values.
pub fn parse_equalizer_apo(input: &str) -> Result<AutoEqProfile, ParseError> {
    let mut preamp_db = 0.0_f32;
    let mut saw_preamp = false;
    let mut bands = Vec::new();
    let mut truncated_bands = 0_usize;

    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = strip_prefix_ignore_ascii_case(line, "Preamp:") {
            let value_token =
                rest.split_whitespace()
                    .next()
                    .ok_or_else(|| ParseError::InvalidLine {
                        line: line_no,
                        reason: "missing Preamp dB value".to_owned(),
                    })?;
            preamp_db = parse_f32(value_token, line_no, "Preamp value")?.clamp(-30.0, 24.0);
            saw_preamp = true;
            continue;
        }

        if strip_prefix_ignore_ascii_case(line, "Filter").is_some() {
            let Some((_, rhs)) = line.split_once(':') else {
                return Err(ParseError::InvalidLine {
                    line: line_no,
                    reason: "expected ':' after Filter directive".to_owned(),
                });
            };
            let parsed = parse_filter_rhs(rhs.trim(), line_no)?;
            if bands.len() < MAX_EQ_BANDS {
                bands.push(parsed);
            } else {
                truncated_bands += 1;
            }
        }
    }

    if !saw_preamp && bands.is_empty() {
        return Err(ParseError::EmptyProfile);
    }

    Ok(AutoEqProfile {
        preamp_db,
        bands,
        truncated_bands,
    })
}

/// Formats an [`OutputChainConfig`] as an Equalizer APO / `AutoEQ` compatible `.txt` string.
#[must_use]
pub fn format_equalizer_apo(config: &OutputChainConfig) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Preamp: {:.2} dB", config.preamp_db);

    for (idx, band) in config.eq_bands.iter().enumerate() {
        let state = if band.enabled { "ON" } else { "OFF" };
        let ftype = match band.filter_type {
            FilterType::Peak => "PK",
            FilterType::LowShelf => "LSC",
            FilterType::HighShelf => "HSC",
            FilterType::LowPass => "LPQ",
            FilterType::HighPass => "HPQ",
        };
        let _ = writeln!(
            out,
            "Filter {}: {state} {ftype} Fc {:.1} Hz Gain {:.2} dB Q {:.2}",
            idx + 1,
            band.freq_hz,
            band.gain_db,
            band.q
        );
    }
    out
}

fn parse_filter_rhs(rhs: &str, line_no: usize) -> Result<BiquadParams, ParseError> {
    let tokens: Vec<&str> = rhs.split_whitespace().collect();
    if tokens.len() < 4 {
        return Err(ParseError::InvalidLine {
            line: line_no,
            reason: "incomplete Filter directive".to_owned(),
        });
    }

    let enabled = match tokens[0].to_ascii_uppercase().as_str() {
        "ON" => true,
        "OFF" => false,
        other => {
            return Err(ParseError::InvalidLine {
                line: line_no,
                reason: format!("expected ON or OFF, got '{other}'"),
            });
        }
    };

    let filter_type = match tokens[1].to_ascii_uppercase().as_str() {
        "PK" | "PEQ" => FilterType::Peak,
        "LS" | "LSC" | "LSQ" => FilterType::LowShelf,
        "HS" | "HSC" | "HSQ" => FilterType::HighShelf,
        "LP" | "LPQ" => FilterType::LowPass,
        "HP" | "HPQ" => FilterType::HighPass,
        other => {
            return Err(ParseError::InvalidLine {
                line: line_no,
                reason: format!("unsupported filter type '{other}'"),
            });
        }
    };

    let mut freq_hz: Option<f32> = None;
    let mut gain_db: f32 = 0.0;
    let mut q: f32 = 0.707;

    let mut i = 2;
    while i < tokens.len() {
        match tokens[i].to_ascii_uppercase().as_str() {
            "FC" => {
                let raw = tokens.get(i + 1).ok_or_else(|| ParseError::InvalidLine {
                    line: line_no,
                    reason: "missing frequency after Fc".to_owned(),
                })?;
                freq_hz = Some(parse_f32(raw, line_no, "Fc")?.clamp(10.0, 24_000.0));
                i += 2;
            }
            "GAIN" => {
                let raw = tokens.get(i + 1).ok_or_else(|| ParseError::InvalidLine {
                    line: line_no,
                    reason: "missing value after Gain".to_owned(),
                })?;
                gain_db = parse_f32(raw, line_no, "Gain")?.clamp(-30.0, 30.0);
                i += 2;
            }
            "Q" => {
                let raw = tokens.get(i + 1).ok_or_else(|| ParseError::InvalidLine {
                    line: line_no,
                    reason: "missing value after Q".to_owned(),
                })?;
                q = parse_f32(raw, line_no, "Q")?.clamp(0.1, 24.0);
                i += 2;
            }
            _ => {
                i += 1;
            }
        }
    }

    let freq_hz = freq_hz.ok_or_else(|| ParseError::InvalidLine {
        line: line_no,
        reason: "missing Fc frequency".to_owned(),
    })?;

    Ok(BiquadParams {
        enabled,
        filter_type,
        freq_hz,
        gain_db,
        q,
    })
}

fn parse_f32(raw: &str, line_no: usize, field: &str) -> Result<f32, ParseError> {
    let normalized = raw.replace(',', ".");
    let parsed = normalized
        .parse::<f32>()
        .map_err(|_| ParseError::InvalidLine {
            line: line_no,
            reason: format!("invalid number for {field}: '{raw}'"),
        })?;
    if !parsed.is_finite() {
        return Err(ParseError::InvalidLine {
            line: line_no,
            reason: format!("non-finite number for {field}: '{raw}'"),
        });
    }
    Ok(parsed)
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_AUTOEQ: &str = "\
# Oratory1990 style AutoEQ profile
Preamp: -6.2 dB
Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.71
Filter 2: ON PK Fc 210 Hz Gain -2.4 dB Q 1.40
Filter 3: ON PK Fc 3200 Hz Gain 3.1 dB Q 2.10
Filter 4: OFF HSC Fc 10000 Hz Gain -1.8 dB Q 0.70
";

    #[test]
    fn parses_real_autoeq_profile_and_roundtrips() {
        let parsed = parse_equalizer_apo(SAMPLE_AUTOEQ).expect("valid AutoEQ text should parse");
        assert!((parsed.preamp_db - (-6.2)).abs() < 1.0e-4);
        assert_eq!(parsed.bands.len(), 4);
        assert_eq!(parsed.truncated_bands, 0);
        assert_eq!(parsed.bands[0].filter_type, FilterType::LowShelf);
        assert!(parsed.bands[0].enabled);
        assert_eq!(parsed.bands[3].filter_type, FilterType::HighShelf);
        assert!(!parsed.bands[3].enabled);

        let cfg = parsed.to_output_config();
        let exported = format_equalizer_apo(&cfg);
        let reparsed = parse_equalizer_apo(&exported).expect("exported profile should re-parse");
        assert!((reparsed.preamp_db - parsed.preamp_db).abs() < 0.02);
        assert_eq!(reparsed.bands[0].filter_type, FilterType::LowShelf);
    }

    #[test]
    fn rejects_empty_or_malformed_inputs_gracefully() {
        assert_eq!(
            parse_equalizer_apo("# only comments\n\n"),
            Err(ParseError::EmptyProfile)
        );
        assert!(parse_equalizer_apo("Filter 1: MAYBE PK Fc 100 Hz Gain 2 dB Q 1").is_err());
        assert!(parse_equalizer_apo("Preamp: NaN dB").is_err());
    }
}
