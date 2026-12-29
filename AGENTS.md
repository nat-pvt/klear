# AGENTS.md — Engineering Rules & Guardrails for Klear

This file is the authoritative engineering contract for AI coding agents and human contributors working on **Klear**. Every change MUST comply with the architecture, real-time audio invariants, and GitHub workflow rules below.

---

## 1. Project Mission & Non-Negotiable Resource Budgets

**Klear** is a native, ultra-lightweight, open-source (**MIT OR Apache-2.0**) Windows 10 (20H2+) & Windows 11 (`x86_64`) audio hub written in Rust. It replaces bloated proprietary suites (NVIDIA Broadcast, SteelSeries GG/Sonar, Voicemod) and outdated configurators (Equalizer APO + Peace) with:

1. **AI Microphone Chain** (CPU-only denoising via RNNoise / on-demand DeepFilterNet3 + HPF + Noise Gate + 5-band EQ + Compressor + Brickwall Limiter + A/B sidetone monitoring + 1-click presets).
2. **System Headphone / Output EQ** (10-band parametric EQ + automatic anti-clipping preamp + AutoEQ / Equalizer APO `.txt` import).
3. **Per-App Mixer** (WASAPI session volume/mute, quick output switching, global hotkeys, profiles).

### Target Resource Budgets (Do Not Regress)

| Mode | RAM Budget | CPU Budget | GPU / VRAM |
| :--- | :--- | :--- | :--- |
| Tray daemon idle (UI closed) | `< 6 MB` | `~0.0%` | `0.0%` / `0 MB` |
| UI window open (`iced`) | `< 25 MB` | `< 1%` (idle) | Minimal (event-driven) |
| Active mic chain (RNNoise + DSP) | `+2 MB` | `< 1%` of 1 core | `0%` |
| Active mic chain (DeepFilterNet3 + DSP) | `+20–30 MB` | `1–3%` of 1 core | `0%` |
| Added mic chain latency | — | `10 ms` (RNNoise) / `~20–30 ms` (DF3) | — |

---

## 2. Architecture & Strict Crate Boundaries

Klear uses a **two-process architecture + in-process user-mode APO** (with a WASAPI / virtual cable mode for v0.1 testing and fallback):

* **`klear-tray.exe`** (user session, no admin rights): Win32 system tray, global hotkeys, WASAPI session mixer, Named Pipe IPC server, APO health watchdog, DeepFilterNet3 model downloader.
* **`klear-ui.exe`** (`iced`, user session, no admin rights): pure native Rust UI spawned on demand by `klear-tray.exe`. **Closing the window (`X`) MUST exit the process completely** so background GPU/VRAM usage is literally `0`.
* **`klear_apo.dll`** (Phase 5, COM user-mode APO in `audiodg.exe` Session 0): executes `klear-dsp` + `klear-ai` **in-process** for zero added IPC latency. Configuration updates flow from `klear-tray.exe` via an atomic, versioned file/mapping in `%ProgramData%\Klear\` (with explicit read ACL for `LOCAL SERVICE`), swapped lock-free out of the audio hot path. Never route live audio samples over cross-session IPC.

### Workspace Layout & Dependency Rules

| Crate / App | Platform | Allowed Dependencies & Strict Prohibitions |
| :--- | :--- | :--- |
| `crates/klear-dsp` | Portable (Linux + Win) | **Pure Rust, zero OS/Win32 deps, `#![forbid(unsafe_code)]`.** DSP blocks only. |
| `crates/klear-ai` | Portable (Linux + Win) | **Zero OS/Win32 deps, `#![forbid(unsafe_code)]`.** `Denoiser` trait, `nnnoiseless` (RNNoise), on-demand DeepFilterNet3 loader. |
| `crates/klear-presets` | Portable (Linux + Win) | **Zero OS/Win32 deps, `#![forbid(unsafe_code)]`.** Profiles, AutoEQ / Equalizer APO `.txt` parser, built-in presets. |
| `crates/klear-ipc` | Portable (Linux + Win) | **Zero OS/Win32 deps, `#![forbid(unsafe_code)]`.** Shared commands, state snapshots, telemetry structs. |
| `apps/klear-bench` | Portable (Linux + Win) | Offline WAV runner & CPU/latency benchmark CLI. |
| `crates/klear-win-audio` *(Phase 2)* | Windows only | WASAPI sessions, device switching, sidetone monitor, virtual cable fallback. |
| `crates/klear-win-apo` *(Phase 5)* | Windows only (`cdylib`) | COM `IAudioProcessingObject` + `IAudioProcessingObjectRT`, registry installer/rollback. |
| `apps/klear-tray` *(Phase 3)* | Windows only | **NEVER depend on `iced` or any GPU/WebView crate.** |
| `apps/klear-ui` *(Phase 3)* | Windows only | `iced` only. **NEVER use Electron, Tauri, or WebView2.** |

---

## 3. Real-Time Audio Safety Invariants (NON-NEGOTIABLE)

In `klear-dsp`, `klear-ai`, and `klear-win-apo`, any function called on the real-time audio thread (`process_block`, `process_frame`, `APOProcess`) MUST obey ALL of the following:

1. **Zero heap allocations:** No `Vec::push`, `String`, `Box::new`, `format!`, or `to_vec()` on the audio path. Pre-allocate all scratch buffers in `prepare(sample_rate, max_block_size)`.
2. **Zero blocking locks:** Never use `std::sync::Mutex`, `RwLock`, file I/O, logging syscalls, or channel sends that block on the audio thread. Use atomics, lock-free ring buffers, or pre-allocated triple buffers.
3. **Zero panics / unwraps:** Never call `.unwrap()`, `.expect()`, or unchecked slice indexing (`buf[i]` without bounds guarantees) in audio processing loops.
4. **Numeric stability:** Every filter and dynamics stage MUST guard against `NaN`/`Inf` propagation and x86 floating-point denormals (flush-to-zero / anti-denormal offset on IIR biquad states).
5. **Glitch-free updates:** Smooth real-time gain/EQ transitions (~5–10 ms) to avoid zipper noise.
6. **COM FFI safety fuse (Phase 5):** Every COM entry point in `klear_apo.dll` MUST wrap execution in `std::panic::catch_unwind`. On panic, trip an `AtomicBool` bypass fuse to switch immediately to raw input-to-output pass-through so Windows audio never goes silent.
7. **Keep `panic = "unwind"` in `[profile.release]`:** Never switch the workspace release profile to `panic = "abort"`, as that silently breaks `catch_unwind` in `klear_apo.dll`.

---

## 4. `unsafe` Code & Licensing Policy

* The workspace enables `unsafe_code = "deny"` by default, and all portable crates enforce crate-level `#![forbid(unsafe_code)]`.
* Only `crates/klear-win-audio` and `crates/klear-win-apo` may opt out via crate-level `#![allow(unsafe_code)]`, and **every single `unsafe` block MUST carry a `// SAFETY: ...` comment** explaining the exact invariant upheld.
* **License hygiene:** All workspace code is dual-licensed `MIT OR Apache-2.0`. Do NOT add GPL, AGPL, or copyleft Rust crates (`deny.toml` enforces this in CI).
* **AI model weights:**
  * `nnnoiseless` (RNNoise, BSD-3-Clause) is compiled in and enabled by default.
  * **DeepFilterNet3 weights MUST NEVER be committed to Git or bundled inside installers.** They are downloaded on demand by the user into `%ProgramData%\Klear\models\` (with read-only ACL for `LOCAL SERVICE` so Phase 5 `klear_apo.dll` in Session 0 `audiodg.exe` can load them) from pinned upstream URLs with mandatory **SHA-256 verification** on download and before APO loading, plus clear upstream license attribution.
* **Privacy & zero bloat:** Zero accounts, zero telemetry, zero ads, zero background network calls except user-triggered model downloads.

---

## 5. Git, Language & Pull Request Conventions

* **Language:** 100% **English** across code, comments, commit messages, PRs, issues, labels, and repository documentation.
* **Branching (GitHub Flow):**
  * `main` is always green and protected. Never force-push to `main`.
  * Create short-lived branches: `feat/<scope>-<desc>`, `fix/<scope>-<desc>`, `perf/<scope>-<desc>`, `docs/<desc>`, `ci/<desc>`, `chore/<desc>`.
  * Merge strategy is **Squash & Merge only**.
* **Conventional Commits (enforced in CI on PR titles):**
  * Format: `<type>(<scope>): <imperative lowercase summary without trailing period>`
  * Allowed types: `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `ci`, `build`, `chore`, `revert`.
  * Allowed scopes: `dsp`, `ai`, `presets`, `mixer`, `apo`, `ui`, `tray`, `ipc`, `bench`, `packaging`, `deps`, `repo`.
* **Changelogs & Releases:** Automated via `git-cliff` (`cliff.toml`) and GitHub Actions Draft Releases on SemVer tags (`v*.*.*`).

---

## 6. Mandatory Verification Checklist (Definition of Done)

Before concluding ANY code change or opening a PR, you MUST run and pass:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Additionally:
* When modifying `klear-dsp` or `klear-ai`:
  * Ensure zero-allocation real-time tests and NaN/Inf/limiter invariant tests pass.
  * Run `cargo run --release -p klear-bench -- --synthetic --seconds 10` to verify CPU real-time budget remains well below target.
* When modifying `Cargo.toml` dependencies: verify license/advisory compatibility against `deny.toml` (`cargo deny check` if installed).

---

## 7. Phased Roadmap Scope (Avoid Scope Creep)

* **Phase 1 (Current):** `klear-dsp`, `klear-ai` (RNNoise + `Denoiser` trait), `klear-presets` (TOML profiles + AutoEQ/Equalizer APO parser + mic presets), `klear-ipc`, `klear-bench` CLI.
* **Phase 2:** `klear-win-audio` (WASAPI per-app mixer, device switcher, A/B sidetone monitor, virtual cable fallback).
* **Phase 3:** `klear-tray` + `klear-ui` (`iced` 4-tab UI, interactive 10-band EQ Canvas, 2-process lifecycle).
* **Phase 4:** On-demand DeepFilterNet3 downloader (SHA-256) + real-time `DeepFilterDenoiser` backend.
* **Phase 5:** `klear-win-apo` COM DLL (`audiodg.exe`), registry backup/rollback/auto-repair, Inno Setup installer, Winget.
