//! Zero-allocation channel extraction (capture) and channel expansion (render) utilities.

use klear_dsp::sanitize_sample;

use crate::config::InputChannelMode;

/// Extracts mono samples from an interleaved capture buffer using `mode` without allocating.
///
/// Returns the number of mono frames written into `out_mono`.
#[inline]
pub fn extract_mono(
    interleaved: &[f32],
    channels: usize,
    mode: InputChannelMode,
    out_mono: &mut [f32],
) -> usize {
    if channels == 0 || interleaved.is_empty() || out_mono.is_empty() {
        return 0;
    }

    if channels == 1 {
        let count = interleaved.len().min(out_mono.len());
        for (dst, &src) in out_mono[..count]
            .iter_mut()
            .zip(interleaved[..count].iter())
        {
            *dst = sanitize_sample(src);
        }
        return count;
    }

    let available_frames = interleaved.len() / channels;
    let count = available_frames.min(out_mono.len());
    let inv_channels = 1.0 / channels as f32;

    match mode {
        InputChannelMode::MonoMix => {
            for (dst, frame) in out_mono[..count]
                .iter_mut()
                .zip(interleaved.chunks_exact(channels))
            {
                let mut sum = 0.0_f32;
                for &s in frame {
                    sum += sanitize_sample(s);
                }
                *dst = sanitize_sample(sum * inv_channels);
            }
        }
        InputChannelMode::LeftOnly => {
            for (dst, frame) in out_mono[..count]
                .iter_mut()
                .zip(interleaved.chunks_exact(channels))
            {
                *dst = sanitize_sample(frame[0]);
            }
        }
        InputChannelMode::RightOnly => {
            let right_idx = usize::from(channels > 1);
            for (dst, frame) in out_mono[..count]
                .iter_mut()
                .zip(interleaved.chunks_exact(channels))
            {
                *dst = sanitize_sample(frame[right_idx]);
            }
        }
    }

    count
}

/// Expands mono samples into an interleaved render buffer (mono, stereo, or multi-channel)
/// applying linear `gain` without allocating.
///
/// For devices with more than 2 channels (e.g., 5.1/7.1 headsets), audio is placed on
/// Front Left / Front Right and remaining channels are zeroed.
#[inline]
pub fn expand_mono_to_interleaved(
    mono: &[f32],
    gain: f32,
    channels: usize,
    out_interleaved: &mut [f32],
) -> usize {
    if channels == 0 || mono.is_empty() || out_interleaved.is_empty() {
        return 0;
    }
    let safe_gain = if gain.is_finite() {
        gain.clamp(0.0, 8.0)
    } else {
        0.0
    };
    let available_frames = out_interleaved.len() / channels;
    let count = mono.len().min(available_frames);

    if channels == 1 {
        for (dst, &src) in out_interleaved[..count]
            .iter_mut()
            .zip(mono[..count].iter())
        {
            *dst = sanitize_sample(src * safe_gain);
        }
        return count;
    }

    if channels == 2 {
        for (frame, &src) in out_interleaved
            .chunks_exact_mut(2)
            .take(count)
            .zip(mono[..count].iter())
        {
            let s = sanitize_sample(src * safe_gain);
            frame[0] = s;
            frame[1] = s;
        }
        return count;
    }

    for (frame, &src) in out_interleaved
        .chunks_exact_mut(channels)
        .take(count)
        .zip(mono[..count].iter())
    {
        let s = sanitize_sample(src * safe_gain);
        frame[0] = s;
        frame[1] = s;
        for extra in &mut frame[2..] {
            *extra = 0.0;
        }
    }

    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_xlr_left_right_and_mono_mix_cleanly() {
        // Stereo XLR interface where mic is plugged into channel 1 (Left) only
        let interleaved = [0.6_f32, 0.0, -0.4, 0.0, f32::NAN, 0.2];
        let mut mono = [0.0_f32; 3];

        let n = extract_mono(&interleaved, 2, InputChannelMode::LeftOnly, &mut mono);
        assert_eq!(n, 3);
        assert!((mono[0] - 0.6).abs() < 1.0e-6);
        assert!((mono[1] - (-0.4)).abs() < 1.0e-6);
        assert!(mono[2].abs() < 1.0e-6);

        let n = extract_mono(&interleaved, 2, InputChannelMode::RightOnly, &mut mono);
        assert_eq!(n, 3);
        assert!(mono[0].abs() < 1.0e-6);
        assert!((mono[2] - 0.2).abs() < 1.0e-6);

        let n = extract_mono(&interleaved, 2, InputChannelMode::MonoMix, &mut mono);
        assert_eq!(n, 3);
        assert!((mono[0] - 0.3).abs() < 1.0e-6);
    }

    #[test]
    fn expands_mono_to_stereo_and_surround() {
        let mono = [0.5_f32, -0.25];
        let mut stereo = [0.0_f32; 4];
        assert_eq!(expand_mono_to_interleaved(&mono, 0.5, 2, &mut stereo), 2);
        let expected_stereo = [0.25_f32, 0.25, -0.125, -0.125];
        for (a, b) in stereo.iter().zip(expected_stereo.iter()) {
            assert!((a - b).abs() < 1.0e-6);
        }

        let mut quad = [9.0_f32; 8];
        assert_eq!(expand_mono_to_interleaved(&mono, 1.0, 4, &mut quad), 2);
        let expected_quad = [0.5_f32, 0.5, 0.0, 0.0, -0.25, -0.25, 0.0, 0.0];
        for (a, b) in quad.iter().zip(expected_quad.iter()) {
            assert!((a - b).abs() < 1.0e-6);
        }
    }
}
