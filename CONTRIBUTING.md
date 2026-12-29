# Contributing to Klear

Thank you for your interest in contributing to **Klear**! We follow standard Rust open-source practices so contributors can get started quickly and safely.

## Prerequisites

* **Rust `1.85+`** (`rustup default stable`, with `rustfmt` and `clippy` components).
* Portable crates (`klear-dsp`, `klear-ai`, `klear-presets`, `klear-ipc`, `klear-bench`) build and test on **Linux, macOS, and Windows**.
* Windows integration crates (Phases 2–5) require **Windows 10 (20H2+) or Windows 11 (`x86_64-pc-windows-msvc`)**.

## Workflow

1. Fork the repository and create a short-lived branch from `main`:
   * `feat/<scope>-<short-description>` (e.g., `feat/dsp-multiband-gate`)
   * `fix/<scope>-<short-description>`
   * `perf/<scope>-<short-description>`
   * `docs/<short-description>`
2. Make focused changes following the real-time audio safety rules in [AGENTS.md](AGENTS.md).
3. Run the full verification suite locally before opening a Pull Request:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

4. Open a Pull Request targeting `main` with a **Conventional Commits** title:
   * `<type>(<scope>): <lowercase imperative summary>`
   * Allowed types: `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `ci`, `build`, `chore`, `revert`
   * Allowed scopes: `dsp`, `ai`, `presets`, `mixer`, `apo`, `ui`, `tray`, `ipc`, `bench`, `packaging`, `deps`, `repo`

All Pull Requests are merged via **Squash & Merge** once CI passes.

## Real-Time Audio Safety Rules

When editing `klear-dsp`, `klear-ai`, or `klear-win-apo`:
* Never allocate on the heap inside `process_block()` / `APOProcess()`.
* Never acquire blocking locks (`Mutex`, `RwLock`) on the audio thread.
* Never use `.unwrap()` or `.expect()` in audio loops; guard against `NaN`/`Inf` and floating-point denormals.
* Always include unit tests covering numeric invariants and zero-allocation execution.

## AI-Assisted Contributions

AI-assisted PRs are welcome, provided you understand, review, and test every line you submit. Please check the AI-assisted disclosure box in the Pull Request template and adhere to [AGENTS.md](AGENTS.md).

## Licensing

By submitting a contribution, you agree that it is dual-licensed under **MIT OR Apache-2.0**. Do not introduce GPL/AGPL dependencies (`deny.toml` enforces compatible licenses in CI).
