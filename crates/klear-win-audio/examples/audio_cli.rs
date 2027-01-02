//! Interactive Windows audio diagnostic & live testing CLI for `klear-win-audio` (Phase 2).
//!
//! Run with:
//! `cargo run --release -p klear-win-audio --example audio_cli -- <command>`

use std::env;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use klear_ai::DenoiserMode;
use klear_presets::{builtin_voice_presets, find_voice_preset};
use klear_win_audio::{
    AudioRoleScope, InputChannelMode, LiveMicParams, MicEngine, MicEngineConfig, SidetoneSource,
    detect_virtual_cable_devices, list_app_sessions, list_input_devices, list_output_devices,
    set_app_mute, set_app_volume, set_default_device,
};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        print_usage();
        return ExitCode::SUCCESS;
    };

    let res = match cmd {
        "devices" => cmd_devices(),
        "mixer" => cmd_mixer(&args[1..]),
        "watch-mixer" => cmd_watch_mixer(&args[1..]),
        "set-volume" => cmd_set_volume(&args[1..]),
        "set-mute" => cmd_set_mute(&args[1..]),
        "set-default" => cmd_set_default(&args[1..]),
        "mic" => cmd_mic(&args[1..]),
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(())
        }
        other => Err(format!("unknown command '{other}' (run with --help)")),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!("Klear Phase 2 Windows Audio Test CLI (klear-win-audio)");
    println!();
    println!("Commands:");
    println!(
        "  devices                              List input/output endpoints and detected virtual cables"
    );
    println!(
        "  mixer [--device <id>]                List grouped per-app WASAPI sessions with peaks"
    );
    println!(
        "  watch-mixer [--seconds <n>]          Stream live per-app peak meters (default 10s)"
    );
    println!("  set-volume <session_id> <0..100>     Set application group volume percentage");
    println!("  set-mute <session_id> <on|off>       Mute or unmute an application group");
    println!("  set-default <device_id> [--scope all|multimedia|comms]");
    println!("                                       Switch default Windows audio endpoint");
    println!(
        "  mic [options]                        Run live WASAPI mic chain + RNNoise + Sidetone A/B"
    );
    println!("      --preset <id>                    neutral | discord-clear | radio | podcast");
    println!("      --denoiser <mode>                rnnoise | bypass");
    println!("      --channel <mode>                 mono | left | right");
    println!(
        "      --input <device_id>              Input mic ID (default: follow Windows default)"
    );
    println!("      --virtual-cable <device_id>      Optional primary output (e.g. CABLE Input)");
    println!(
        "      --sidetone <device_id>           Sidetone output ID (default: follow Windows default)"
    );
    println!("      --sidetone-on                    Start with headphone sidetone enabled");
    println!("      --raw                            Start sidetone in Raw (A/B) mode");
    println!(
        "      --seconds <n>                    Auto-stop after N seconds (default: interactive until 'q')"
    );
}

fn cmd_devices() -> Result<(), String> {
    let inputs = list_input_devices().map_err(|e| e.to_string())?;
    let outputs = list_output_devices().map_err(|e| e.to_string())?;
    let cables = detect_virtual_cable_devices(&outputs);

    println!("=== Input Devices ({}) ===", inputs.len());
    for d in &inputs {
        let marker = if d.is_default {
            "[DEFAULT]"
        } else {
            "         "
        };
        println!("  {marker} {}\n            id: {}", d.name, d.id);
    }

    println!("\n=== Output Devices ({}) ===", outputs.len());
    for d in &outputs {
        let marker = if d.is_default {
            "[DEFAULT]"
        } else {
            "         "
        };
        println!("  {marker} {}\n            id: {}", d.name, d.id);
    }

    println!("\n=== Detected Virtual Cables ({}) ===", cables.len());
    if cables.is_empty() {
        println!("  (none detected — install VB-CABLE to test virtual cable fallback)");
    } else {
        for m in &cables {
            println!("  [{:?}] {} (id: {})", m.kind, m.device.name, m.device.id);
        }
    }
    Ok(())
}

fn cmd_mixer(args: &[String]) -> Result<(), String> {
    let device = flag_value(args, "--device");
    let sessions = list_app_sessions(device.as_deref()).map_err(|e| e.to_string())?;
    println!("=== Per-App Mixer ({} apps) ===", sessions.len());
    for s in &sessions {
        let mute_tag = if s.muted { "MUTE" } else { "    " };
        let bar = render_bar(s.peak, 16);
        println!(
            "  {:22} {:3.0}% [{mute_tag}] peak [{bar}] pid={:<6} id={}",
            truncate(&s.display_name, 22),
            s.volume * 100.0,
            s.pid,
            s.session_id
        );
    }
    Ok(())
}

fn cmd_watch_mixer(args: &[String]) -> Result<(), String> {
    let seconds: u64 = flag_value(args, "--seconds")
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let device = flag_value(args, "--device");
    let deadline = Instant::now() + Duration::from_secs(seconds);

    while Instant::now() < deadline {
        let sessions = list_app_sessions(device.as_deref()).map_err(|e| e.to_string())?;
        print!("\x1B[2J\x1B[1;1H");
        println!(
            "Klear Live Per-App Mixer ({seconds}s sample) — {} apps:",
            sessions.len()
        );
        for s in &sessions {
            let mute_tag = if s.muted { "MUTE" } else { "    " };
            let bar = render_bar(s.peak, 24);
            println!(
                "  {:24} {:3.0}% [{mute_tag}] [{bar}]",
                truncate(&s.display_name, 24),
                s.volume * 100.0
            );
        }
        let _ = io::stdout().flush();
        thread::sleep(Duration::from_millis(120));
    }
    Ok(())
}

fn cmd_set_volume(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: set-volume <session_id> <0..100>".to_owned());
    }
    let pct: f32 = args[1]
        .parse()
        .map_err(|_| format!("invalid percentage '{}'", args[1]))?;
    set_app_volume(&args[0], (pct / 100.0).clamp(0.0, 1.0), None).map_err(|e| e.to_string())?;
    println!(
        "Updated volume of '{}' to {:.0}%",
        args[0],
        pct.clamp(0.0, 100.0)
    );
    Ok(())
}

fn cmd_set_mute(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: set-mute <session_id> <on|off>".to_owned());
    }
    let muted = match args[1].to_ascii_lowercase().as_str() {
        "on" | "true" | "1" => true,
        "off" | "false" | "0" => false,
        other => return Err(format!("expected on|off, got '{other}'")),
    };
    set_app_mute(&args[0], muted, None).map_err(|e| e.to_string())?;
    println!("Set mute of '{}' to {muted}", args[0]);
    Ok(())
}

fn cmd_set_default(args: &[String]) -> Result<(), String> {
    let Some(device_id) = args.first() else {
        return Err("usage: set-default <device_id> [--scope all|multimedia|comms]".to_owned());
    };
    let scope = match flag_value(&args[1..], "--scope")
        .unwrap_or_else(|| "all".to_owned())
        .to_ascii_lowercase()
        .as_str()
    {
        "all" => AudioRoleScope::All,
        "multimedia" => AudioRoleScope::MultimediaOnly,
        "comms" | "communications" => AudioRoleScope::CommunicationsOnly,
        other => return Err(format!("unknown scope '{other}'")),
    };
    set_default_device(device_id, scope).map_err(|e| e.to_string())?;
    println!("Switched default device to '{device_id}' ({scope:?})");
    Ok(())
}

fn cmd_mic(args: &[String]) -> Result<(), String> {
    let preset_id = flag_value(args, "--preset").unwrap_or_else(|| "discord-clear".to_owned());
    let voice_preset =
        find_voice_preset(&preset_id).ok_or_else(|| format!("unknown preset '{preset_id}'"))?;

    let denoiser_mode = match flag_value(args, "--denoiser")
        .unwrap_or_else(|| "rnnoise".to_owned())
        .to_ascii_lowercase()
        .as_str()
    {
        "rnnoise" => DenoiserMode::Rnnoise,
        "bypass" => DenoiserMode::Bypass,
        other => return Err(format!("unknown denoiser '{other}'")),
    };

    let channel_mode = match flag_value(args, "--channel")
        .unwrap_or_else(|| "mono".to_owned())
        .to_ascii_lowercase()
        .as_str()
    {
        "mono" => InputChannelMode::MonoMix,
        "left" => InputChannelMode::LeftOnly,
        "right" => InputChannelMode::RightOnly,
        other => return Err(format!("unknown channel mode '{other}'")),
    };

    let sidetone_enabled = args.iter().any(|a| a == "--sidetone-on");
    let sidetone_source = if args.iter().any(|a| a == "--raw") {
        SidetoneSource::Raw
    } else {
        SidetoneSource::Processed
    };
    let timed_seconds: Option<u64> = flag_value(args, "--seconds").and_then(|v| v.parse().ok());

    let cfg = MicEngineConfig {
        input_device_id: flag_value(args, "--input"),
        virtual_cable_device_id: flag_value(args, "--virtual-cable"),
        sidetone_device_id: flag_value(args, "--sidetone"),
        initial_params: LiveMicParams {
            mic: voice_preset.config,
            denoiser_mode,
            input_channel_mode: channel_mode,
            sidetone_enabled,
            sidetone_source,
            sidetone_gain_db: 0.0,
        },
    };

    let mut engine = MicEngine::start(cfg).map_err(|e| e.to_string())?;
    println!(
        "Started Klear WASAPI MicEngine | preset='{}' denoiser={denoiser_mode:?} channel={channel_mode:?} sidetone={sidetone_enabled} ({sidetone_source:?})",
        voice_preset.id
    );

    if let Some(secs) = timed_seconds {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            print_telemetry_line(&engine);
            thread::sleep(Duration::from_millis(250));
        }
        println!();
        engine.stop();
        return Ok(());
    }

    run_mic_interactive(&mut engine);
    Ok(())
}

fn run_mic_interactive(engine: &mut MicEngine) {
    println!("Interactive controls (type command + Enter):");
    println!("  s = toggle sidetone | a = toggle A/B (Processed/Raw) | b = toggle mic bypass");
    println!("  d = toggle RNNoise/Bypass | 1..4 = switch preset | q = quit");

    let running = Arc::new(AtomicBool::new(true));
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<String>();
    let input_running = Arc::clone(&running);
    thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            let trimmed = line.trim().to_ascii_lowercase();
            let quit = trimmed == "q" || trimmed == "quit";
            let _ = cmd_tx.send(trimmed);
            if quit || !input_running.load(Ordering::Relaxed) {
                break;
            }
        }
    });

    let presets = builtin_voice_presets();
    while running.load(Ordering::Relaxed) {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd.as_str() {
                "q" | "quit" => {
                    running.store(false, Ordering::Relaxed);
                }
                "s" => {
                    let next = !engine.current_params().sidetone_enabled;
                    engine.set_sidetone_enabled(next);
                    println!("\n-> sidetone = {next}");
                }
                "a" => {
                    let next = match engine.current_params().sidetone_source {
                        SidetoneSource::Processed => SidetoneSource::Raw,
                        SidetoneSource::Raw => SidetoneSource::Processed,
                    };
                    engine.set_sidetone_source(next);
                    println!("\n-> sidetone A/B = {next:?}");
                }
                "b" => {
                    let next = !engine.current_params().mic.bypass;
                    engine.set_mic_bypass(next);
                    println!("\n-> mic master bypass = {next}");
                }
                "d" => {
                    let next = match engine.current_params().denoiser_mode {
                        DenoiserMode::Bypass => DenoiserMode::Rnnoise,
                        DenoiserMode::Rnnoise | DenoiserMode::DeepFilter3 => DenoiserMode::Bypass,
                    };
                    engine.set_denoiser_mode(next);
                    println!("\n-> denoiser = {next:?}");
                }
                "1" | "2" | "3" | "4" => {
                    if let Ok(idx) = cmd.parse::<usize>() {
                        if let Some(p) = presets.get(idx - 1) {
                            engine.set_mic_config(p.config.clone());
                            println!("\n-> preset = {}", p.display_name);
                        }
                    }
                }
                _ => {}
            }
        }
        print_telemetry_line(engine);
        thread::sleep(Duration::from_millis(200));
    }

    println!("\nStopping MicEngine...");
    engine.stop();
}

fn print_telemetry_line(engine: &MicEngine) {
    let snap = engine.telemetry();
    let status = engine.status();
    print!(
        "\r[{:?}] frames={:<5} IN {:5.1}dB -> OUT {:5.1}dB | Gate {:5.1}dB Comp {:5.1}dB | VAD {:.2} | CPU {:4.2}% | xrun={}/{}   ",
        status,
        snap.frames_processed,
        snap.frame.mic.input.rms_db,
        snap.frame.mic.output.rms_db,
        snap.frame.mic.gate_reduction_db,
        snap.frame.mic.comp_reduction_db,
        snap.frame.vad_probability,
        snap.frame.dsp_cpu_pct,
        snap.render_underruns,
        snap.render_drift_drops,
    );
    let _ = io::stdout().flush();
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn render_bar(level: f32, width: usize) -> String {
    let clamped = level.clamp(0.0, 1.0);
    let filled = (clamped * width as f32).round() as usize;
    let mut s = String::with_capacity(width);
    for i in 0..width {
        s.push(if i < filled { '#' } else { '-' });
    }
    s
}

fn truncate(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
