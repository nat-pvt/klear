//! Cross-platform offline WAV processor and real-time CPU benchmark CLI for Klear.

#![forbid(unsafe_code)]

use std::f32::consts::TAU;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, ValueEnum};
use klear_ai::{AI_FRAME_SIZE, AI_SAMPLE_RATE, DenoiserEngine, DenoiserMode};
use klear_dsp::{MicChain, OutputChain, OutputChainConfig, PeakMeter};
use klear_presets::{
    builtin_headphone_presets, builtin_voice_presets, find_headphone_preset, find_voice_preset,
    parse_equalizer_apo,
};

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

    /// Built-in headphone EQ preset ID (e.g. `dt990-pro-250`, `hd560s`, `fps-footsteps`).
    #[arg(long)]
    headphone: Option<String>,

    /// Exit with non-zero status if CPU real-time load exceeds this percentage threshold.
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

    let output_cfg = match resolve_output_config(&args) {
        Ok(cfg) => cfg,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::FAILURE;
        }
    };

    let denoiser_mode: DenoiserMode = args.denoiser.into();

    if args.synthetic || args.input.is_none() {
        run_synthetic(&args, voice_preset.config, output_cfg, denoiser_mode)
    } else if let Some(input_path) = &args.input {
        run_wav(
            input_path,
            args.output.as_ref(),
            voice_preset.config,
            denoiser_mode,
        )
    } else {
        ExitCode::FAILURE
    }
}

fn resolve_output_config(args: &Args) -> Result<OutputChainConfig, String> {
    if let Some(path) = &args.autoeq {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read AutoEQ file '{}': {e}", path.display()))?;
        let parsed = parse_equalizer_apo(&raw).map_err(|e| format!("AutoEQ parse error: {e}"))?;
        return Ok(parsed.to_output_config());
    }

    if let Some(hp_id) = &args.headphone {
        let preset = find_headphone_preset(hp_id)
            .ok_or_else(|| format!("unknown headphone preset '{hp_id}'"))?;
        let parsed = parse_equalizer_apo(preset.equalizer_apo_txt)
            .map_err(|e| format!("built-in preset parse error: {e}"))?;
        return Ok(parsed.to_output_config());
    }

    Ok(OutputChainConfig::default())
}

fn run_synthetic(
    args: &Args,
    mic_cfg: klear_dsp::MicChainConfig,
    output_cfg: OutputChainConfig,
    denoiser_mode: DenoiserMode,
) -> ExitCode {
    let sample_rate = AI_SAMPLE_RATE as f32;
    let total_frames = (args.seconds as usize).max(1) * 100; // 100 frames/sec (10 ms each)
    let mut mic = MicChain::new(sample_rate, mic_cfg);
    let mut denoiser = DenoiserEngine::new(denoiser_mode);
    let mut out_chain = OutputChain::new(sample_rate, output_cfg);

    let mut mono = [0.0_f32; AI_FRAME_SIZE];
    let mut stereo = [0.0_f32; AI_FRAME_SIZE * 2];
    let mut lcg: u32 = 0xDEAD_BEEF;

    let mut noise_only_in_db = 0.0_f64;
    let mut noise_only_out_db = 0.0_f64;
    let mut noise_frames = 0_u64;

    let start = Instant::now();
    for frame_idx in 0..total_frames {
        let speech_active = (frame_idx / 50) % 2 == 1; // Alternate 0.5 s noise / 0.5 s speech+noise
        for (i, sample) in mono.iter_mut().enumerate() {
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

        let telemetry = mic.process_block_with_denoiser(&mut mono, |buf| {
            let _ = denoiser.process_block(buf);
        });

        for (i, &s) in mono.iter().enumerate() {
            stereo[i * 2] = s;
            stereo[i * 2 + 1] = s;
        }
        let _ = out_chain.process_interleaved(&mut stereo);

        if !speech_active && frame_idx >= 50 {
            noise_only_in_db += f64::from(telemetry.input.rms_db);
            noise_only_out_db += f64::from(telemetry.output.rms_db);
            noise_frames += 1;
        }
    }
    let elapsed = start.elapsed();

    let audio_duration_secs = (total_frames * AI_FRAME_SIZE) as f64 / f64::from(AI_SAMPLE_RATE);
    let cpu_pct = (elapsed.as_secs_f64() / audio_duration_secs) * 100.0;
    let avg_frame_us = (elapsed.as_secs_f64() * 1_000_000.0) / total_frames as f64;

    println!("Klear Real-Time DSP Benchmark (48 kHz, 10 ms frames)");
    println!("  Preset        : {}", args.preset);
    println!("  Denoiser      : {denoiser_mode:?}");
    println!("  Audio length  : {audio_duration_secs:.2} s ({total_frames} frames)");
    println!("  Wall time     : {:.2} ms", elapsed.as_secs_f64() * 1000.0);
    println!("  Avg / 10ms    : {avg_frame_us:.1} us");
    println!("  Est. CPU load : {cpu_pct:.2}% of 1 core (0% GPU)");

    if noise_frames > 0 {
        let in_avg = noise_only_in_db / noise_frames as f64;
        let out_avg = noise_only_out_db / noise_frames as f64;
        println!(
            "  Noise floor   : {in_avg:.1} dBFS -> {out_avg:.1} dBFS (reduction: {:.1} dB)",
            in_avg - out_avg
        );
    }

    if args.assert_budget && cpu_pct > args.max_cpu_pct {
        eprintln!(
            "FAIL: CPU load {cpu_pct:.2}% exceeded budget ceiling {:.2}%",
            args.max_cpu_pct
        );
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn run_wav(
    input_path: &PathBuf,
    output_path: Option<&PathBuf>,
    mic_cfg: klear_dsp::MicChainConfig,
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
    if spec.sample_rate != AI_SAMPLE_RATE {
        eprintln!(
            "error: expected 48000 Hz WAV input for Klear mic chain, got {} Hz",
            spec.sample_rate
        );
        return ExitCode::FAILURE;
    }

    let raw_samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let max_val = ((1_i64 << (spec.bits_per_sample.saturating_sub(1))) - 1).max(1) as f32;
            reader
                .samples::<i32>()
                .filter_map(Result::ok)
                .map(|s| s as f32 / max_val)
                .collect()
        }
    };

    // Mix down to mono if stereo mic recording
    let channels = usize::from(spec.channels.max(1));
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
        let _ = mic.process_block_with_denoiser(chunk, |buf| {
            let _ = denoiser.process_block(buf);
        });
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

    if let Some(out_path) = output_path {
        let out_spec = hound::WavSpec {
            channels: 1,
            sample_rate: AI_SAMPLE_RATE,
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
        for &s in &mono {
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
    }

    ExitCode::SUCCESS
}
