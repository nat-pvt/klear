# Security Policy

## Supported Versions

Security fixes are applied to the latest release on `main`.

| Version | Supported |
| :--- | :--- |
| `0.1.x` (active development) | Yes |

## Scope of Security Concerns

Because Klear integrates with Windows audio pipelines (and in Phase 5 registers a user-mode COM Audio Processing Object loaded by `audiodg.exe`, downloads optional AI models, and uses UAC elevation during install/repair/rollback), we take the following classes of vulnerabilities seriously:

* Privilege escalation via installer, registry ACLs, or Session 0 / `ProgramData` shared state files.
* DLL hijacking / search-order issues in `klear_apo.dll`, `klear-tray.exe`, or `klear-ui.exe`.
* Model download tampering (bypassing pinned HTTPS URLs or SHA-256 verification).
* Memory safety issues inside `unsafe` Win32/COM boundaries (`klear-win-audio`, `klear-win-apo`).
* Malicious preset files (AutoEQ / Equalizer APO `.txt` or TOML profiles) causing crashes or DoS.

## Reporting a Vulnerability

**Please do not open a public GitHub issue for security vulnerabilities.**

Instead, report vulnerabilities privately using **GitHub Private Vulnerability Reporting**:

1. Go to the **Security** tab of `https://github.com/nat-pvt/klear`.
2. Click **Report a vulnerability** to open a private Security Advisory.
3. Include reproduction steps, Windows version, Klear version, and any relevant proof of concept or logs.

We aim to acknowledge reports within **72 hours** and provide a fix timeline after triage.
