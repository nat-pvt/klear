# Klear Architecture Specification

## 1. Product Vision

**Klear** is an open-source (**MIT OR Apache-2.0**), native Windows 10 (20H2+) & Windows 11 (`x86_64`) audio hub written in Rust. It replaces resource-heavy proprietary suites (NVIDIA Broadcast, SteelSeries GG/Sonar, Voicemod) and dated manual setups (Equalizer APO + Peace + external VSTs) with:

1. **AI Microphone Chain (0% GPU):** Built-in RNNoise (`nnnoiseless`) + optional 1-click on-demand DeepFilterNet3, high-pass filter (80 Hz), noise gate with hysteresis, 5-band vocal EQ, compressor, brickwall limiter (-1 dBFS), 1-click presets, and A/B sidetone monitoring.
2. **System Headphone / Output EQ:** 10-band interactive parametric EQ with automatic anti-clipping preamp and 1-click **AutoEQ / Equalizer APO (`.txt`)** profile import.
3. **Per-App Mixer:** Native WASAPI session volume/mute control, quick output device switching, global mute hotkeys, and profiles.

## 2. Two-Process + User-Mode APO Architecture

```mermaid
flowchart LR
    subgraph UserSession["Windows User Session (No Admin Rights)"]
        UI["klear-ui.exe (iced)\nOn-demand UI\nExits to 0 MB / 0% GPU on close"]
        Tray["klear-tray.exe (< 6 MB RAM)\nTray + Hotkeys + WASAPI Mixer\nAPO Watchdog + DF3 Downloader"]
        UI <-->|"Named Pipe IPC"| Tray
        Tray -.->|"Read Meters"| Shm["Shared Telemetry"]
    end

    subgraph RealtimeAudio["Real-Time Audio Layer"]
        subgraph APO["Primary Mode v1.0 (Zero Virtual Cable)"]
            AudioDG["audiodg.exe (Session 0)"]
            ApoDLL["klear_apo.dll (COM User-Mode)\nLock-free + catch_unwind bypass"]
            Dsp1["klear-dsp + klear-ai\n(in-process, 0 RT allocs)"]
            AudioDG --> ApoDLL --> Dsp1
        end

        subgraph Fallback["v0.1 & Fallback Mode (WASAPI)"]
            Wasapi["klear-win-audio (WASAPI / Virtual Cable)"]
            Dsp2["klear-dsp + klear-ai"]
            Wasapi --> Dsp2
        end
    end

    Tray -->|"Atomic versioned state\n(%ProgramData%\\Klear\\state.bin)"| ApoDLL
    ApoDLL -->|"Atomic meter levels"| Shm
```

### Key Design Principles

* **True 0% GPU & 0 MB VRAM in games:** Closing the UI exits `klear-ui.exe` completely; only `klear-tray.exe` stays in memory. (Phase 3 UI will also evaluate `iced`'s `tiny-skia` software backend to minimize open-window RAM and GPU driver overhead.)
* **In-process real-time DSP inside `audiodg.exe`:** Zero extra IPC latency on audio buffers. Configuration changes are propagated via an atomic, CRC-32 checksummed versioned envelope (`%ProgramData%\Klear\state.bin`) with explicit read ACL for `LOCAL SERVICE`, reloaded lock-free outside the hot path.
* **Fail-safe audio pass-through:** All COM FFI boundaries wrap processing in `std::panic::catch_unwind` (preserving `panic = "unwind"` in `[profile.release]`) and trip an `AtomicBool` bypass fuse on error so system audio never cuts out.
* **Clean model distribution & Session 0 access:** RNNoise (`nnnoiseless`, BSD-3) ships built-in. DeepFilterNet3 weights are downloaded on demand by the user into `%ProgramData%\Klear\models\` (with read-only ACL for `LOCAL SERVICE` so Session 0 `klear_apo.dll` can read them) with mandatory SHA-256 verification both on download and before APO loading.
* **Sample-rate & Windows integration boundaries:** Phase 2 (`klear-win-audio`) uses WASAPI shared-mode automatic conversion (`AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`) for non-48 kHz devices and isolates default-device switching (`IPolicyConfig`) behind a documented `unsafe` wrapper; Phase 5 APO adds real-time resampling when the Windows mix format differs from 48 kHz and chains cleanly into Windows 11 CompositeFX (`SFX`/`MFX`/`EFX`) pipelines.

## 3. DSP Signal Chains

### Microphone Chain (48 kHz, 10 ms frames = 480 samples)
`Input` -> `HPF (80 Hz)` -> `AI Denoiser (Bypass / RNNoise / DeepFilterNet3)` -> `Noise Gate (threshold, hysteresis, attack/hold/release)` -> `5-Band Vocal EQ (RBJ Biquads)` -> `Compressor (threshold, ratio, knee, attack/release, makeup)` -> `Output Gain & Mute` -> `Brickwall Limiter (-1.0 dBFS)`.

### Headphone / Output Chain (Stereo, 44.1 / 48 / 96 kHz)
`Input` -> `Auto Anti-Clipping Preamp` -> `10-Band Parametric EQ (Peak / LowShelf / HighShelf / LowPass / HighPass)` -> `Soft Limiter (-0.3 dBFS)` -> `Output`.

## 4. Phased Delivery Roadmap

1. **Phase 1:** Portable `klear-dsp`, `klear-ai` (RNNoise), `klear-presets` (TOML + AutoEQ/Equalizer APO parser + presets), `klear-ipc`, `klear-bench` CLI.
2. **Phase 2:** `klear-win-audio` (WASAPI per-app mixer, device switching, A/B sidetone monitor, virtual cable fallback).
3. **Phase 3:** `klear-tray` + `klear-ui` (`iced` 4-tab UI, interactive 10-band EQ canvas, 2-process lifecycle).
4. **Phase 4:** On-demand DeepFilterNet3 downloader (SHA-256) + real-time `DeepFilterDenoiser` backend.
5. **Phase 5:** `klear-win-apo` COM DLL, registry backup/rollback/Windows Update auto-repair, Inno Setup installer, Winget, SignPath code signing.
