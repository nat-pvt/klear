//! Cross-platform offline WAV processor and real-time CPU benchmark CLI for Klear.

#![forbid(unsafe_code)]

use std::f32::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, ValueEnum};
use klear_ai::{AI_FRAME_SIZE, AI_SAMPLE_RATE, DenoiserEngine, DenoiserMode};
use klear_dsp::{MicChain, OutputChain, OutputChainConfig, PeakMeter};
use klear_presets::{
    builtin_headphone_presets, builtin_voice_presets, find_headphone_preset, find_voice_preset,
    parse_equalizer_apo,
};

/// Default realistic active headphone EQ preset used in `--synthetic` benchmarks when none is specified.
const DEFAULT_BENCH_HEADPHONE: &str = "dt990-pro-250";

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliDenoiser {
    Bypass,
    Rnnoise,
}

impl From<CliDenoiser> for DenoiserMode {
    fn from(value: CliDenoiser) -> Self {
        match value {
            CliDenoiser::Bypass => Self::Bypass,
            CliDenoiser::Rnnoise => Self::Rnnoise,
        }
    }
}

#[derive(Debug, Parser)]
#[allow(clippy::struct_excessive_bools)]
#[command(
    name = "klear-bench",
    about = "Offline WAV processor and real-time CPU budget benchmark for Klear DSP"
)]
struct Args {
    /// Run a synthetic 48 kHz voice+noise benchmark instead of reading a WAV file.
    #[arg(long)]
    synthetic: bool,

    /// Duration in seconds for `--synthetic` benchmark mode.
    #[arg(long, default_value_t = 10)]
    seconds: u32,

    /// Input mono/stereo 48 kHz WAV file path.
    #[arg(long, short = 'i')]
    input: Option<PathBuf>,

    /// Output WAV file path.
    #[arg(long, short = 'o')]
    output: Option<PathBuf>,

    /// Built-in microphone preset (`neutral`, `discord-clear`, `radio`, `podcast`).
    #[arg(long, default_value = "discord-clear")]
    preset: String,

    /// AI denoiser backend (`bypass`, `rnnoise`).
    #[arg(long, value_enum, default_value_t = CliDenoiser::Rnnoise)]
    denoiser: CliDenoiser,

    /// Optional Equalizer APO / `AutoEQ` `.txt` file to benchmark/apply on the stereo output chain.
    #[arg(long)]
    autoeq: Option<PathBuf>,

    /// Built-in headphone EQ preset ID (e.g. `dt990-pro-250`, `hd560s`, `fps-footsteps`, `flat`).
    #[arg(long)]
    headphone: Option<String>,

    /// In WAV mode, skip the microphone chain and apply only the stereo headphone/output EQ.
    #[arg(long)]
    output_only: bool,

    /// Exit with non-zero status if CPU real-time load exceeds `--max-cpu-pct`.
    #[arg(long)]
    assert_budget: bool,

    /// Maximum allowed CPU percentage of real-time when `--assert-budget` is set.
    #[arg(long, default_value_t = 15.0)]
    max_cpu_pct: f64,

    /// List built-in voice and headphone presets and exit.
    #[arg(long)]
    list_presets: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();

    if args.list_presets {
        println!("Voice presets:");
        for p in builtin_voice_presets() {
            println!("  {:16} - {} ({})", p.id, p.display_name, p.description);
        }
        println!("\nHeadphone EQ presets:");
        for p in builtin_headphone_presets() {
            println!("  {:16} - {}", p.id, p.display_name);
        }
        return ExitCode::SUCCESS;
    }

    let Some(voice_preset) = find_voice_preset(&args.preset) else {
        eprintln!(
            "error: unknown voice preset '{}' (use --list-presets to inspect available presets)",
            args.preset
        );
        return ExitCode::FAILURE;
    };

    let is_synthetic = args.synthetic || args.input.is_none();
    let (output_cfg, output_label) = match resolve_output_config(&args, is_synthetic) {
        Ok(res) => res,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };

    let denoiser_mode: DenoiserMode = args.denoiser.into();

    if is_synthetic {
        run_synthetic(
            &args,
            voice_preset.config,
            output_cfg,
            &output_label,
            denoiser_mode,
        )
    } else if let Some(input_path) = &args.input {
        let apply_output_eq = args.output_only || args.autoeq.is_some() || args.headphone.is_some();
        run_wav(
            input_path,
            args.output.as_ref(),
            voice_preset.config,
            apply_output_eq.then_some((output_cfg, output_label)),
            args.output_only,
            denoiser_mode,
        )
    } else {
        ExitCode::FAILURE
    }
}

fn resolve_output_config(
    args: &Args,
    default_active_for_bench: bool,
) -> Result<(OutputChainConfig, String), String> {
    if let Some(path) = &args.autoeq {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read AutoEQ file '{}': {e}", path.display()))?;
        let parsed = parse_equalizer_apo(&raw).map_err(|e| format!("AutoEQ parse error: {e}"))?;
        return Ok((parsed.to_output_config(), path.display().to_string()));
    }

    let selected_id = args
        .headphone
        .as_deref()
        .or(default_active_for_bench.then_some(DEFAULT_BENCH_HEADPHONE));

    if let Some(hp_id) = selected_id {
        let preset = find_headphone_preset(hp_id)
            .ok_or_else(|| format!("unknown headphone preset '{hp_id}'"))?;
        let parsed = parse_equalizer_apo(preset.equalizer_apo_txt)
            .map_err(|e| format!("built-in preset parse error: {e}"))?;
        return Ok((parsed.to_output_config(), preset.id.to_owned()));
    }

    Ok((OutputChainConfig::default(), "flat".to_owned()))
}

fn run_synthetic(
    args: &Args,
    mic_cfg: klear_dsp::MicChainConfig,
    output_cfg: OutputChainConfig,
    output_label: &str,
    denoiser_mode: DenoiserMode,
) -> ExitCode {
    let sample_rate = AI_SAMPLE_RATE as f32;
    let total_frames = (args.seconds as usize).max(1) * 100; // 100 frames/sec (10 ms each)
    let mut mic = MicChain::new(sample_rate, mic_cfg);
    let mut denoiser = DenoiserEngine::new(denoiser_mode);
    let mut out_chain = OutputChain::new(sample_rate, output_cfg);

    // Pre-generate all synthetic frames OUTSIDE the timed DSP measurement loop so reported CPU
    // reflects pure Klear DSP + AI cost rather than sin() oscillator generation.
    let mut signal = vec![0.0_f32; total_frames * AI_FRAME_SIZE];
    let mut lcg: u32 = 0xDEAD_BEEF;
    for (frame_idx, frame) in signal.chunks_exact_mut(AI_FRAME_SIZE).enumerate() {
        let speech_active = (frame_idx / 50) % 2 == 1; // Alternate 0.5 s noise / 0.5 s speech+noise
        for (i, sample) in frame.iter_mut().enumerate() {
            lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (((lcg >> 8) as f32 / 16_777_216.0) * 2.0 - 1.0) * 0.025;
            let t = ((frame_idx * AI_FRAME_SIZE) + i) as f32 / sample_rate;
            let voice = if speech_active {
                (TAU * 150.0 * t).sin() * 0.16
                    + (TAU * 300.0 * t).sin() * 0.10
                    + (TAU * 620.0 * t).sin() * 0.05
            } else {
                0.0
            };
            *sample = voice + noise;
        }
    }

    let mut stereo = [0.0_f32; AI_FRAME_SIZE * 2];
    let mut mic_elapsed = Duration::ZERO;
    let mut out_elapsed = Duration::ZERO;
    let mut noise_only_in_db = 0.0_f64;
    let mut noise_only_out_db = 0.0_f64;
    let mut noise_frames = 0_u64;

    for (frame_idx, mono) in signal.chunks_exact_mut(AI_FRAME_SIZE).enumerate() {
        let speech_active = (frame_idx / 50) % 2 == 1;

        let t0 = Instant::now();
        let telemetry = mic.process_block_with_denoiser(mono, |buf| {
            let _ = denoiser.process_block(buf);
        });
        mic_elapsed += t0.elapsed();

        for (pair, &s) in stereo.chunks_exact_mut(2).zip(mono.iter()) {
            pair[0] = s;
            pair[1] = s;
        }

        let t1 = Instant::now();
        let _ = out_chain.process_interleaved(&mut stereo);
        out_elapsed += t1.elapsed();

        if !speech_active && frame_idx >= 50 {
            noise_only_in_db += f64::from(telemetry.input.rms_db);
            noise_only_out_db += f64::from(telemetry.output.rms_db);
            noise_frames += 1;
        }
    }

    let total_elapsed = mic_elapsed + out_elapsed;
    let audio_duration_secs = (total_frames * AI_FRAME_SIZE) as f64 / f64::from(AI_SAMPLE_RATE);
    let mic_cpu_pct = (mic_elapsed.as_secs_f64() / audio_duration_secs) * 100.0;
    let out_cpu_pct = (out_elapsed.as_secs_f64() / audio_duration_secs) * 100.0;
    let total_cpu_pct = (total_elapsed.as_secs_f64() / audio_duration_secs) * 100.0;

    let mic_frame_us = (mic_elapsed.as_secs_f64() * 1_000_000.0) / total_frames as f64;
    let out_frame_us = (out_elapsed.as_secs_f64() * 1_000_000.0) / total_frames as f64;
    let total_frame_us = (total_elapsed.as_secs_f64() * 1_000_000.0) / total_frames as f64;

    println!("Klear Real-Time DSP Benchmark (48 kHz, 10 ms frames, signal pre-generated)");
    println!("  Voice preset  : {}", args.preset);
    println!("  Denoiser      : {denoiser_mode:?}");
    println!("  Headphone EQ  : {output_label}");
    println!("  Audio length  : {audio_duration_secs:.2} s ({total_frames} frames)");
    println!("  Mic chain     : {mic_frame_us:.1} us / 10ms ({mic_cpu_pct:.2}% of 1 core)");
    println!("  Output EQ     : {out_frame_us:.1} us / 10ms ({out_cpu_pct:.2}% of 1 core)");
    println!(
        "  Combined      : {total_frame_us:.1} us / 10ms ({total_cpu_pct:.2}% of 1 core, 0% GPU)"
    );

    if noise_frames > 0 {
        let in_avg = noise_only_in_db / noise_frames as f64;
        let out_avg = noise_only_out_db / noise_frames as f64;
        println!(
            "  Noise floor   : {in_avg:.1} dBFS -> {out_avg:.1} dBFS (reduction: {:.1} dB)",
            in_avg - out_avg
        );
    }

    if args.assert_budget && total_cpu_pct > args.max_cpu_pct {
        eprintln!(
            "FAIL: combined CPU load {total_cpu_pct:.2}% exceeded budget ceiling {:.2}%",
            args.max_cpu_pct
        );
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn run_wav(
    input_path: &Path,
    output_path: Option<&PathBuf>,
    mic_cfg: klear_dsp::MicChainConfig,
    output_eq: Option<(OutputChainConfig, String)>,
    output_only: bool,
    denoiser_mode: DenoiserMode,
) -> ExitCode {
    let mut reader = match hound::WavReader::open(input_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: failed to open '{}': {e}", input_path.display());
            return ExitCode::FAILURE;
        }
    };
    let spec = reader.spec();
    if !output_only && spec.sample_rate != AI_SAMPLE_RATE {
        eprintln!(
            "error: expected 48000 Hz WAV input for Klear mic chain, got {} Hz (use --output-only for arbitrary-rate headphone EQ)",
            spec.sample_rate
        );
        return ExitCode::FAILURE;
    }

    let raw_samples = match read_wav_samples(&mut reader, spec) {
        Ok(samples) => samples,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };

    let channels = usize::from(spec.channels.max(1));
    let sample_rate = spec.sample_rate;

    if output_only {
        return run_wav_output_only(
            input_path,
            output_path,
            &raw_samples,
            channels,
            sample_rate,
            output_eq,
        );
    }

    // Mix down to mono for microphone chain
    let mut mono: Vec<f32> = if channels == 1 {
        raw_samples
    } else {
        raw_samples
            .chunks_exact(channels)
            .map(|c| c.iter().sum::<f32>() / channels as f32)
            .collect()
    };

    let in_meter = PeakMeter::measure(&mono);
    let mut mic = MicChain::new(AI_SAMPLE_RATE as f32, mic_cfg);
    let mut denoiser = DenoiserEngine::new(denoiser_mode);

    let start = Instant::now();
    for chunk in mono.chunks_mut(AI_FRAME_SIZE) {
        if chunk.len() == AI_FRAME_SIZE {
            let _ = mic.process_block_with_denoiser(chunk, |buf| {
                let _ = denoiser.process_block(buf);
            });
        } else {
            let _ = mic.process_block_with_denoiser(chunk, |buf| {
                let _ = denoiser.process_final_tail(buf);
            });
        }
    }

    if let Some((out_cfg, label)) = output_eq {
        let mut stereo = to_interleaved_stereo(&mono, 1);
        let mut out_chain = OutputChain::new(AI_SAMPLE_RATE as f32, out_cfg);
        for chunk in stereo.chunks_mut(AI_FRAME_SIZE * 2) {
            let _ = out_chain.process_interleaved(chunk);
        }
        let elapsed = start.elapsed();
        let out_meter = PeakMeter::measure(&stereo);

        println!(
            "Processed '{}' + headphone EQ '{label}' ({:.2} s) in {:.2} ms | Input RMS {:.1} dBFS -> Output RMS {:.1} dBFS (Peak {:.1} dBFS)",
            input_path.display(),
            mono.len() as f64 / f64::from(AI_SAMPLE_RATE),
            elapsed.as_secs_f64() * 1000.0,
            in_meter.rms_db,
            out_meter.rms_db,
            out_meter.peak_db,
        );
        return write_wav_if_requested(output_path, &stereo, 2, AI_SAMPLE_RATE);
    }

    let elapsed = start.elapsed();
    let out_meter = PeakMeter::measure(&mono);

    println!(
        "Processed '{}' ({:.2} s) in {:.2} ms | Input RMS {:.1} dBFS -> Output RMS {:.1} dBFS (Peak {:.1} dBFS)",
        input_path.display(),
        mono.len() as f64 / f64::from(AI_SAMPLE_RATE),
        elapsed.as_secs_f64() * 1000.0,
        in_meter.rms_db,
        out_meter.rms_db,
        out_meter.peak_db,
    );

    write_wav_if_requested(output_path, &mono, 1, AI_SAMPLE_RATE)
}

fn run_wav_output_only(
    input_path: &Path,
    output_path: Option<&PathBuf>,
    raw_samples: &[f32],
    channels: usize,
    sample_rate: u32,
    output_eq: Option<(OutputChainConfig, String)>,
) -> ExitCode {
    let Some((out_cfg, label)) = output_eq else {
        eprintln!("error: --output-only requires --autoeq or --headphone");
        return ExitCode::FAILURE;
    };
    let mut stereo = to_interleaved_stereo(raw_samples, channels);
    let in_meter = PeakMeter::measure(&stereo);
    let mut out_chain = OutputChain::new(sample_rate as f32, out_cfg);

    let start = Instant::now();
    for chunk in stereo.chunks_mut(AI_FRAME_SIZE * 2) {
        let _ = out_chain.process_interleaved(chunk);
    }
    let elapsed = start.elapsed();
    let out_meter = PeakMeter::measure(&stereo);

    println!(
        "Applied headphone EQ '{label}' to '{}' ({:.2} s @ {sample_rate} Hz) in {:.2} ms | RMS {:.1} -> {:.1} dBFS (Peak {:.1} dBFS)",
        input_path.display(),
        (stereo.len() / 2) as f64 / f64::from(sample_rate),
        elapsed.as_secs_f64() * 1000.0,
        in_meter.rms_db,
        out_meter.rms_db,
        out_meter.peak_db,
    );

    write_wav_if_requested(output_path, &stereo, 2, sample_rate)
}

fn read_wav_samples(
    reader: &mut hound::WavReader<std::io::BufReader<fs::File>>,
    spec: hound::WavSpec,
) -> Result<Vec<f32>, String> {
    match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("failed reading float WAV samples: {e}")),
        hound::SampleFormat::Int => {
            let max_val = ((1_i64 << (spec.bits_per_sample.saturating_sub(1))) - 1).max(1) as f32;
            reader
                .samples::<i32>()
                .map(|r| r.map(|s| s as f32 / max_val))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("failed reading integer WAV samples: {e}"))
        }
    }
}

fn to_interleaved_stereo(samples: &[f32], channels: usize) -> Vec<f32> {
    if channels == 2 {
        return samples.to_vec();
    }
    if channels == 1 {
        let mut stereo = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            stereo.push(s);
            stereo.push(s);
        }
        return stereo;
    }
    let mut stereo = Vec::with_capacity((samples.len() / channels) * 2);
    for frame in samples.chunks_exact(channels) {
        stereo.push(frame[0]);
        stereo.push(frame[1]);
    }
    stereo
}

fn write_wav_if_requested(
    output_path: Option<&PathBuf>,
    samples: &[f32],
    channels: u16,
    sample_rate: u32,
) -> ExitCode {
    let Some(out_path) = output_path else {
        return ExitCode::SUCCESS;
    };

    let out_spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = match hound::WavWriter::create(out_path, out_spec) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("error: failed to create '{}': {e}", out_path.display());
            return ExitCode::FAILURE;
        }
    };
    for &s in samples {
        if let Err(e) = writer.write_sample(s) {
            eprintln!("error: failed writing sample: {e}");
            return ExitCode::FAILURE;
        }
    }
    if let Err(e) = writer.finalize() {
        eprintln!("error: failed finalizing WAV: {e}");
        return ExitCode::FAILURE;
    }
    println!("Wrote processed WAV to '{}'", out_path.display());
    ExitCode::SUCCESS
}
