# Gonavo

[![CI](https://github.com/qivarnq3g/gonavo/actions/workflows/ci.yml/badge.svg)](https://github.com/qivarnq3g/gonavo/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/qivarnq3g/gonavo)](https://github.com/qivarnq3g/gonavo/releases/latest)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-blue.svg)](LICENSE)
[![Platform: Windows 10/11 x64](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6.svg)](https://github.com/qivarnq3g/gonavo/releases)

A fast, lightweight Windows 10 (1809+) and Windows 11 x64 keyboard launcher and real-time NTFS file indexer written in Rust.

Gonavo reads the NTFS Master File Table (MFT) and tracks changes live through the USN Journal in a lightweight Windows service, paired with a native Direct2D / Windows.UI.Composition frosted-glass launcher that stays out of your way until you press `Alt+Space`. Release binaries statically link the C runtime (no Visual C++ Redistributable required) and fall back cleanly to translucent color and software WARP rendering when backdrop blur or hardware GPU acceleration is unavailable.

## Preview

| Modes (`Ctrl+1` to `Ctrl+4`) | Offline Calculator | Direct URL & Web Search |
|---|---|---|
| ![Gonavo Modes](assets/modes.png) | ![Gonavo Calculator](assets/calculator.png) | ![Gonavo Web Search](assets/web.png) |

## Features

- **Real-time NTFS indexing:** Reads the NTFS MFT directly (including all hard links) and updates incrementally via the USN Journal with millisecond query latency and strict per-user ACL visibility checks.
- **Smart relevance and fuzzy search:** fzf-style subsequence matching (`vsc` -> Visual Studio Code, `ae` -> Adobe After Effects), accent-insensitive matching, extension filters (`report .pdf`, `.docx`), noise demotion for build/crash/cache directories, and per-query choice learning.
- **Native frosted-glass UI with 4 styles:** Built directly on Win32, Direct2D, DirectWrite, and Windows.UI.Composition with smooth animations, high-DPI support, and high-contrast fallback. Defaults to Liquid Glass (deep fast blur, rich vibrance, top glass sheen, specular edge highlights) and lets you switch live in Settings to Standard Glass, Light Glass, or Lite (no blur for maximum battery and low-GPU machines).
- **Built-in everyday tools:**
  - On-demand file content search (`in: keyword`, `content: keyword`, or `nd: keyword`, plus optional `.docx` / `.txt` / `.rs` extension filters) covering plain text, UTF-16, source code, and Office OpenXML (`.docx`, `.xlsx`, `.pptx`) with live matching snippets and zero idle RAM overhead.
  - Offline inline calculator (`12+34`, `200 * 15%`, `sqrt(144)`, `2 ^ 10`), unit converter (`2.5 gb to mb`, `37 c to f`, `10 km to mi`, `70 kg to lb`), and number-base converter (`0xff`, `255 to hex`, `42 to bin`) with one-key copy to clipboard.
  - Direct URL (`https://...`, `www....`) and local path opening, including environment variables and the home folder (`D:\Projects\...`, `%appdata%`, `%temp%\logs`, `~\Downloads`).
  - Windows Actions mode (power/session controls, Settings pages, system tools) and optional Google web search suggestions.
  - Site search keywords: `yt <query>` searches YouTube, `maps <query>` Google Maps, `wiki <query>` Wikipedia in the interface language, and `gh <query>` GitHub.
  - Browser bookmarks from Microsoft Edge, Google Chrome, Cốc Cốc, Brave and Vivaldi (every profile) show up in search results, matched by title or address. They are read from the local profile folders when the window opens, never sent anywhere, and dropped from memory 15 seconds after the window closes.
  - Right-click context menu (and `Shift+F10`) with shortcut hints, Open file location, Copy (the file or folder itself), Copy path, Run as administrator, Pin to Quick Access, and Properties.
- **Built-in GitHub updater:** Checks GitHub Releases once a day in the background, remembers a newer release across restarts, and announces each new version once with a Windows notification and a tray menu item. The Updates page in Settings shows the result, the last check time and a What's new summary with the list of changes for the pending or installed version, in the interface language. After an update, Gonavo opens that page once to show what changed, and update notifications carry a one-line summary. `gonavo update` works from the command line and prints the same notes. Release notes come from `CHANGELOG.md`, which the release workflow also publishes on GitHub Releases. The download is checked against the release's `SHA256SUMS.txt` before the installer starts; the installer asks for UAC itself and reopens Gonavo without administrator rights. The portable edition replaces its own `Gonavo.exe`.
- **Multi-language interface (9 languages + Auto):** Automatically follows Windows UI language or lets you switch live in Settings between English, Vietnamese (Tiếng Việt), Simplified Chinese (简体中文), Japanese (日本語), Russian (Русский), Korean (한국어), Spanish (Español), French (Français), and German (Deutsch).

## Installation

Download from [GitHub Releases](https://github.com/qivarnq3g/gonavo/releases/latest):

### Option 1: Windows Installer (Recommended)

1. Download `Gonavo-Setup-v*-x64.exe` and double-click to install.
2. Gonavo installs cleanly to `C:\Program Files\Gonavo`, registers the background `Gonavo` NTFS indexing service, adds a Start Menu shortcut, and integrates with Windows Settings -> Apps for one-click uninstall.

> **Windows SmartScreen note:** Release binaries are built publicly from source via GitHub Actions and published with `SHA256SUMS.txt` checksums. While our free open-source code signing certificate application with the SignPath Foundation is in progress, Windows SmartScreen or your browser may display an "Unknown publisher" warning on newly published releases. You can verify the SHA-256 hash against `SHA256SUMS.txt` and choose `More info -> Run anyway` to proceed.

You can also install automatically via PowerShell (downloads the latest Setup, verifies SHA-256, and installs with UAC):

```powershell
irm https://raw.githubusercontent.com/qivarnq3g/gonavo/main/install.ps1 | iex
```

### Option 2: Portable Edition (No Install)

1. Download `Gonavo-Portable-v*-x64.zip`, extract anywhere, and double-click `Gonavo.exe`.
2. All settings and usage history stay in the local `data\` folder next to `Gonavo.exe` (zero `%APPDATA%` footprint).
3. Apps, Actions, Calculator, Clipboard, and Web Search work immediately as a standard user. For instant NTFS file search without installing the Windows service, right-click `Gonavo.exe` and choose `Run as administrator`.

### Uninstall

- **Installer edition:** Uninstall normally from `Windows Settings -> Apps -> Installed apps -> Gonavo` (or run `& "C:\Program Files\Gonavo\gonavo.exe" uninstall` in PowerShell as Administrator).
- **Portable edition:** Quit Gonavo and delete the extracted folder.

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Alt+Space` | Show or hide Gonavo (configurable in Settings) |
| `Ctrl+,` | Open Gonavo Settings |
| `Enter` | Open selected item, or copy calculator result |
| `Ctrl+Enter` | Open file location in Explorer (files, folders, desktop apps) |
| `Ctrl+C` | Copy the selected file or folder itself, ready to paste into Explorer, email or chat apps (web rows copy the URL, calculator rows the result). With text selected in the search box, copies that text as usual |
| `Ctrl+Shift+C` | Copy full file path or web URL |
| `Ctrl+Shift+Enter` | Run selected app or executable as Administrator |
| `Shift+F10` / `Menu` | Open item action menu (same as right-click) |
| `Tab` | Accept inline autocomplete suggestion |
| `Ctrl+Backspace` | Delete previous word |
| `Ctrl+1` | Applications grid (empty search box) |
| `Ctrl+2` | Recent files (empty search box) |
| `Ctrl+3` | System Actions (empty search box) |
| `Ctrl+4` | Windows Clipboard History (empty search box) |
| `Esc` | Clear query, return to mode list, or hide |

## CLI Commands

```powershell
gonavo query "report .pdf"   # Query the running Gonavo service as a standard user
gonavo launch [Ctrl+Shift+J] # Run the launcher directly with a custom hotkey
gonavo install               # Install service and launcher (Administrator)
gonavo uninstall             # Remove service, files and autostart (Administrator)
gonavo update                # Check GitHub Releases and install the latest version
gonavo index D:              # Build or refresh an index cache (Administrator)
gonavo search D: "report"    # Diagnostic direct NTFS search (Administrator)
```

## Benchmarks & Resource Footprint

All measurements were recorded on Windows 11 Pro x64 (Build 26300), Intel Core i5-12450HX, 11.8 GB RAM, NVIDIA GeForce RTX 3050 Laptop GPU, and two NVMe SSD NTFS volumes (`C:` 225.6 GB used and `D:` 192.9 GB used). Release binaries use `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, and `+crt-static`.

Measurements below are separated strictly by experimental scope so in-process engine numbers, client-server IPC numbers, and full CLI process-spawn numbers are never conflated.

### 1. Paired NTFS Benchmark: Gonavo vs Everything 1.4.1.1032

Recorded on 2026-12-04 and published with `v0.2.10`; not re-run since. Controlled head-to-head comparison on the same live 1.04M-item NTFS volume (`D:`), running 3 runs x 300 interleaved paired queries (`n = 900`, 15 queries shuffled per round). Both tools ran concurrently; query timing covers client IPC to result retrieval (no CLI spawn, no UI paint). Everything 1.4.1.1032 ran via its official SDK with size/date indexing disabled; Gonavo enforced per-user NTFS ACL impersonation. Percentiles use nearest-rank `sorted[ceil(p * n) - 1]`.

![Gonavo vs Everything 1.4 Paired Benchmark](assets/bench-everything.svg)

| Metric | Scope / Sample Size | Gonavo | Everything 1.4.1.1032 | Notes |
|---|---|---|---|---|
| **Query latency (p50)** | 3-run median of `n = 900` paired queries | 2.90 ms | 11.82 ms | Exact path and order parity on 900/900 pairs |
| **Query latency (p95)** | 3-run median of `n = 900` paired queries | 4.85 ms | 15.89 ms | Gonavo faster on 899/900 pairs |
| **Cold index ready** | Single observation (`n = 1`, warm OS cache) | 1.99 s | 7.47 s | Fresh MFT scan of ~1.04M items |
| **Process RAM (Working Set)** | Median of 10 idle samples | 94.7 MiB | 61.9 MiB | Everything figure counts client process only (excludes shared service) |

### 2. Core Engine Scaling & Stress (`tests/extreme_bench.rs`)

In-process `Catalog + SearchIndex` benchmarks on synthetic corpora containing realistic system and build noise directories (`WinSxS`, `node_modules`, `.cargo`, `target/.fingerprint`), excluding IPC and ACL checks. Percentiles use nearest-rank `sorted[floor(p * n)]`. Each figure is the median of three release runs.

![Gonavo Linear Memory Scaling and 1M Query Latency](assets/bench-scale.svg)

| Benchmark | Sample / Workload | Measured Result |
|---|---|---|
| **Memory scaling (`100k` to `1.0M` items)** | `100k`, `300k`, `600k`, `1.0M` items | 4.5 MB (84 ms), 14.5 MB (316 ms), 29.1 MB (631 ms), 47.3 MB (1,090 ms); OLS fit 49.8 B/item (`R^2 = 0.9995`) |
| **1,000,016-item query distribution** | `n = 300` (20 rounds x 15 patterns) | p50 1.16 ms, p95 5.53 ms, p99 6.44 ms, max 6.81 ms (all < 16.67 ms 60 Hz frame) |
| **USN incremental update storm** | 20,000 events (8k create, 6k rename, 6k delete) | 12 ms including `SearchIndex::update` |
| **16-thread parallel read throughput** | `n = 1,600` concurrent queries on 250k items | 131 ms wall time (12,213 QPS); p50 0.54 ms, p95 3.78 ms, p99 5.38 ms |
| **Binary disk snapshot round-trip** | 250,000 items write + read + count parity | 13.1 MB (~55 B/item); write 54 ms (~243 MB/s), read 69 ms (~190 MB/s) |
| **Adversarial input fuzzing** | 10,000 randomized inputs x 7 parsers (~70k calls) | 31 ms total, 0 panics, 0 hangs |
| **Repeated churn leak check** | 50 cycles x 3,000 USN ops (150,000 mutations) | 44 ms total, exact baseline `(50004, 12)` preserved (0 slot leaks) |

### 3. Live Windows Service, Real-Time USN & 97% RAM Pressure

`v0.2.18` measurements against the installed `Gonavo` Windows service indexing live `C:` + `D:` drives (1.64M items). Query timings use a persistent Named Pipe client (no process spawn) and include per-user NTFS ACL validation; 24 query patterns are shuffled per round and percentiles use nearest-rank `sorted[ceil(p * n) - 1]`.

| Live Test | Sample / Condition | Measured Result |
|---|---|---|
| **Service query latency** | `n = 1,440` (3 runs x 20 rounds x 24 patterns) | 1,440/1,440 ok; p50 5.0 ms, p95 14.9 ms |
| **Same index build before the scheduling fix** | `n = 1,440`, same day and machine | p50 17.6 ms, p95 55.6 ms; Windows ran the service threads on efficiency cores until the service requested HighQoS |
| **Service memory after index build** | Idle service after startup | Private 100.5 MiB (`v0.2.17`: 190.6 MiB), Working Set 68.5 MiB |
| **Static binary sizes** | Release `+crt-static` builds | `gonavo.exe` 2.15 MB, `gonavo-launcher.exe` 2.03 MB |

Earlier end-to-end tests against `v0.2.9`, where each CLI query timing includes cold `gonavo.exe` process startup, Named Pipe IPC, and per-user NTFS ACL validation:

![Gonavo Live Stress and 97% RAM Pressure Test](assets/bench-stress.svg)

| Live Test | Sample / Condition | Measured Result |
|---|---|---|
| **Static binary sizes** | Release `+crt-static` builds | `gonavo.exe` 1.61 MB, `gonavo-launcher.exe` 1.37 MB (0 `VCRUNTIME140.dll` imports) |
| **Baseline query latency** | `n = 30`, normal load (~86% RAM) | 30/30 ok (0 errors); p50 39 ms, p95 87 ms, max 88 ms |
| **Sustained sequential burst** | `n = 300`, 20 mixed patterns | 300/300 ok (0 errors); p50 41 ms, p95 86 ms, p99 119 ms, max 218 ms |
| **High-concurrency IPC storm** | 20 parallel workers x 10 queries (`n = 200`) | 200/200 ok (0 errors, 0 broken pipes) |
| **97% RAM + 4-thread CPU starvation** | `n = 50` at 97% physical RAM (356 MB free) | 50/50 ok (0 errors); p50 75 ms, p95 134 ms, max 155 ms |
| **Repeat-burst memory stability** | Repeat `n = 100` burst on warm service | Working Set 142.8 -> 142.8 MB (+0.0 MB), Private 208.6 -> 208.6 MB (+0.0 MB), Handles 135 -> 135 |
| **Windows Job Object hard memory cap** | OS `JOB_OBJECT_LIMIT_PROCESS_MEMORY` | `gonavo query` passes at 4 MB cap (40 ms); 100k stress suite passes at 16 MB cap (167 ms) |
| **Live NTFS USN propagation (`D:`)** | Single-probe create, rename, delete + CLI query | Delete 48 ms, create 54 ms, rename 71 ms |

### 4. Architectural Comparison (Factual Capabilities Only)

| Capability | Gonavo | Everything 1.4 | PowerToys Run | Flow Launcher |
|---|---|---|---|---|
| **Implementation stack** | Rust (Win32 + Direct2D + Composition) | C (Win32) | .NET / WPF | .NET / WPF |
| **Built-in NTFS MFT + USN indexer** | Yes | Yes | No (Windows Search / plugins) | No (requires Everything plugin) |
| **Per-user NTFS ACL enforcement** | Yes (caller impersonation) | Service-level | User-level | Depends on plugin |
| **External runtime required** | None (`+crt-static`) | None | .NET runtime | .NET runtime |
| **Launcher UI, calculator & web suggest** | Built-in (4 glass styles, 9 languages) | Classic file list | Built-in | Built-in / plugins |

Reproduce the core engine torture suite and regenerate all benchmark figures locally:

```powershell
cargo test --release --test extreme_bench -- --ignored --nocapture --test-threads=1
python scripts/plot_benchmarks.py
```

## Building from Source

Requires Windows 10 (1809+) or Windows 11 x64 and the Rust MSVC toolchain (`x86_64-pc-windows-msvc`, Rust edition 2024). Windows 7, 8, and 8.1 are not supported because Rust 1.76+ and the WinRT Composition / Per-Monitor DPI v2 APIs require Windows 10+.

```powershell
git clone https://github.com/qivarnq3g/gonavo.git
cd gonavo
cargo test
cargo build --release
```

Built binaries are written to `target\release\gonavo.exe` and `target\release\gonavo-launcher.exe`.

## Architecture

- `src/ntfs.rs` & `src/catalog.rs` - Direct NTFS MFT scanner, USN Journal incremental updater, and compact in-memory search index.
- `src/service.rs`, `src/broker.rs`, `src/pipe.rs`, `src/visibility.rs` - Windows service serving queries over a named pipe while impersonating the caller to enforce NTFS permissions.
- `src/fuzzy.rs`, `src/usage.rs`, `src/launcher.rs` - fzf-style scoring, usage/learned ranking, Start Menu / AppsFolder discovery, and file location resolution.
- `src/calc.rs`, `src/actions.rs`, `src/web.rs`, `src/update.rs`, `src/i18n.rs` - Offline math evaluator, localized Windows system actions, direct URL handling, Google Suggest WinHTTP client, GitHub Releases updater, and 9-language localization.
- `src/launcher_window.rs`, `src/glass.rs`, `src/icons.rs`, `src/settings_window.rs` - Native Win32 + Direct2D + Windows.UI.Composition UI and Settings app.

## Feedback & Contact

- **Author:** [Hoàng Việt Quang (@qivarnq3g)](https://github.com/qivarnq3g)
- **GitHub Issues:** Report bugs or request features at [github.com/qivarnq3g/gonavo/issues](https://github.com/qivarnq3g/gonavo/issues).
- **Facebook:** If you do not use GitHub, you can send feedback directly via [facebook.com/qivarn](https://www.facebook.com/qivarn).
- **Email:** [qivarnq3g@gmail.com](mailto:qivarnq3g@gmail.com)

## Privacy Policy

Gonavo runs locally on your PC and does not collect, store, or transmit telemetry, analytics, or personal user data. Optional Google web search suggestions can be toggled off at any time in `Settings -> Search`. Update checks query only the public GitHub Releases API: once a day in the background (a failed attempt is retried later the same day) and whenever you click Check for Updates; turn off `Check for updates automatically` in `Settings -> Updates` to stop the background check. The time of the last check, the newest release found with its release notes, and the last version that ran are stored in `update.ini` next to `settings.ini`.

## Code Signing Policy

Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/) (application submitted for public GitHub Actions releases). All release binaries are built exclusively by automated GitHub Actions workflows from this public repository with reproducible SHA-256 checksums.

## License

Licensed under the [GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).

- **Allowed:** You may freely use, study, modify, and share Gonavo under the terms of GPL-3.0.
- **Copyleft & attribution:** Any distributed modifications or derivative works must remain open source under GPL-3.0 and preserve the copyright notice (`Copyright (c) 2026 Hoàng Việt Quang (qivarnq3g)`).
