# Klear

[![CI](https://github.com/nat-pvt/klear/actions/workflows/ci.yml/badge.svg)](https://github.com/nat-pvt/klear/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)

**Klear** is an ultra-lightweight, native, open-source Windows audio hub written in **Rust**.

It replaces heavy proprietary audio suites (**NVIDIA Broadcast**, **SteelSeries GG / Sonar**, **Voicemod**) and dated manual setups (**Equalizer APO + Peace + VSTs**) with one fast, bloat-free application:

* **AI Microphone Chain (0% GPU):** Real-time CPU noise suppression (**RNNoise** built-in + optional 1-click **DeepFilterNet3**), high-pass filter, noise gate with hysteresis, 5-band vocal EQ, compressor, brickwall limiter, 1-click voice presets, and live A/B sidetone preview.
* **System Headphone / Output EQ:** Interactive 10-band parametric EQ with automatic anti-clipping preamp and 1-click **AutoEQ / Equalizer APO (`.txt`)** profile import.
* **Per-App Volume Mixer:** Native WASAPI per-application volume & mute control, quick output device switching, profiles, and global mute hotkeys.
* **Zero Background Bloat:** Two-process design (`klear-tray.exe` + on-demand `klear-ui.exe` built with `iced`) — closing the window exits the UI completely for **0% GPU and 0 MB VRAM** while gaming.

---

## Target Resource Budgets

| Mode | RAM | CPU | GPU / VRAM |
| :--- | :--- | :--- | :--- |
| Tray daemon (window closed) | `< 6 MB` | `~0.0%` | `0.0%` / `0 MB` |
| UI open (`iced`, no WebView2) | `< 25 MB` | `< 1%` | Minimal |
| Mic chain (RNNoise + DSP) | `+2 MB` | `< 1%` (1 core) | `0%` |
| Mic chain (DeepFilterNet3 + DSP) | `+20–30 MB` | `1–3%` (1 core) | `0%` |

---

## Architecture Overview

Klear separates portable real-time DSP from Windows system integration so the audio core is deterministic, allocation-free on the real-time path, and continuously verified in CI on both Linux and Windows:

* `crates/klear-dsp` — Pure Rust, zero-allocation real-time DSP (`Biquad`, `HighPass`, `ParametricEq`, `NoiseGate`, `Compressor`, `Limiter`, `Meter`, `MicChain`, `OutputChain`).
* `crates/klear-ai` — Modular `Denoiser` trait with built-in RNNoise (`nnnoiseless`) and on-demand DeepFilterNet3 integration.
* `crates/klear-presets` — TOML/JSON profile persistence, built-in voice presets, and **AutoEQ / Equalizer APO** `.txt` parser.
* `crates/klear-ipc` — Shared protocol, atomic snapshots, and real-time VU-meter telemetry contracts between `klear-tray`, `klear-ui`, and `klear-win-apo`.
* `crates/klear-win-audio` — Windows WASAPI per-application mixer (grouped by app), `IPolicyConfig` default endpoint switcher, virtual-cable detection, and real-time lock-free microphone engine (Virtual Cable + click-free A/B sidetone + auto-reconnect).
* `apps/klear-bench` — Cross-platform CLI for offline WAV processing and real-time CPU budget benchmarking.

See [docs/architecture.md](docs/architecture.md) and [docs/engineering-workflow.md](docs/engineering-workflow.md) for the full design and CI/CD specification.

---

## Quick Start (Phases 1 & 2 — DSP, Benchmarks & Windows WASAPI)

Requires Rust `1.85+` (Edition 2024):

```bash
# Run all unit, invariant, and zero-allocation real-time tests
cargo test --workspace

# Benchmark 10 seconds of 48 kHz audio through the full Mic Chain (RNNoise + DSP)
cargo run --release -p klear-bench -- --synthetic --seconds 10 --preset radio

# Process a real 48 kHz WAV file with a voice preset and optional AutoEQ profile
cargo run --release -p klear-bench -- --input noisy_mic.wav --output clean_mic.wav --preset discord-clear

# (Windows) List audio endpoints & virtual cables, inspect per-app mixer, or test live mic Sidetone A/B
cargo run --release -p klear-win-audio --example audio_cli -- devices
cargo run --release -p klear-win-audio --example audio_cli -- mixer
cargo run --release -p klear-win-audio --example audio_cli -- mic --preset discord-clear --sidetone-on
```

---

## Roadmap

* [x] **Phase 1 — Portable DSP Core & Bench:** `klear-dsp`, `klear-ai` (RNNoise), `klear-presets` (AutoEQ/Equalizer APO parser + voice presets), `klear-ipc`, `klear-bench`, CI/CD & governance.
* [x] **Phase 2 — Windows WASAPI (`klear-win-audio`):** Per-app mixer, output device switcher, A/B mic sidetone monitor, virtual cable fallback.
* [ ] **Phase 3 — Native 2-Process UI (`klear-tray` + `klear-ui`):** Win32 tray, global hotkeys, Named Pipe IPC, `iced` UI with interactive 10-band EQ canvas.
* [ ] **Phase 4 — On-Demand DeepFilterNet3:** In-app model downloader with SHA-256 verification and real-time `DeepFilterDenoiser` backend.
* [ ] **Phase 5 — User-Mode Windows APO (`klear-win-apo`) & v1.0:** Zero-virtual-cable system processing (`audiodg.exe`), automatic Windows Update recovery, 1-click rollback, Inno Setup installer & Winget.

---

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md), [AGENTS.md](AGENTS.md), and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) before opening a Pull Request.

## Security

Because Klear will include a user-mode Windows APO and elevated install/rollback steps in Phase 5, please report security issues privately following [SECURITY.md](SECURITY.md).

## License

Dual-licensed under either of:

* MIT License ([LICENSE-MIT](LICENSE-MIT))
* Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option.
