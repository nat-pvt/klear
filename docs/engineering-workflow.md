# Engineering Workflow & CI/CD

Klear follows modern Rust open-source standards (modeled after Zed, Ruff, Tauri, and Alacritty) so contributors and AI agents share a clear, low-friction workflow.

## 1. Git & Branching

* **Branching model:** GitHub Flow on a single permanent protected branch (`main`).
* **Short-lived branches:** `feat/<scope>-<desc>`, `fix/<scope>-<desc>`, `perf/<scope>-<desc>`, `docs/<desc>`, `ci/<desc>`, `chore/<desc>`.
* **Merge strategy:** **Squash & Merge only** (linear history on `main`, head branch deleted automatically).
* **Commits:** Conventional Commits enforced in CI on PR titles (`<type>(<scope>): <lowercase summary>`).
  * Types: `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `ci`, `build`, `chore`, `revert`
  * Scopes: `dsp`, `ai`, `presets`, `mixer`, `apo`, `ui`, `tray`, `ipc`, `bench`, `packaging`, `deps`, `repo`

## 2. CI / CD Pipelines

* **`ci.yml`** (every PR & push to `main`):
  * `linux-fast`: `cargo fmt --check`, `cargo clippy -- -D warnings`, portable crate tests (including zero-allocation RT and numeric invariant tests), and a 5-second `klear-bench` CPU budget check.
  * `windows-full`: `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` on `windows-latest` (MSVC).
  * `security-licenses`: `cargo-deny check` enforcing MIT/Apache-2.0-compatible licenses and RustSec advisories.
* **`pr-title.yml`**: Enforces Conventional Commit PR titles.
* **`release.yml`** (on SemVer tag `v*.*.*`): Verifies tag matches `Cargo.toml`, builds Windows release binaries (`panic = "unwind"` for APO safety), packages portable `.zip` + Inno Setup installer (Phase 5) + `SHA256SUMS.txt` + `git-cliff` notes, and opens a **Draft GitHub Release** for 1-click human publishing.
* **`winget.yml`**: Automatically opens a `microsoft/winget-pkgs` PR when a stable release (`>= v1.0.0`) is published.
* **`labels-sync.yml`**: Keeps GitHub repository labels synchronized with `.github/labels.yml`.
* **`security-audit.yml`**: Weekly scheduled RustSec check.

## 3. Dependency Automation

`.github/dependabot.yml` opens weekly grouped PRs for Cargo minor/patch updates (`chore(deps)`) and GitHub Actions (`ci(deps)`), tagged with `type: deps`.

## 4. Testing Pyramid

1. **Deterministic DSP & parser unit tests** (biquad math, zero NaN/Inf, brickwall limiting, AutoEQ/Equalizer APO parser).
2. **Real-time invariants** (counting allocator verifying zero heap allocations inside `process_block()`, real-time CPU budget enforcement in `klear-bench`).
3. **Windows integration & pre-release VM smoke checklist** (Named Pipe IPC, atomic state file swap, APO `catch_unwind` bypass fuse, Task Manager RAM/GPU verification on Windows 10 & Windows 11).
