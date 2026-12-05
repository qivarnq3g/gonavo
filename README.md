# Gonavo

[![CI](https://github.com/qivarnq3g/gonavo/actions/workflows/ci.yml/badge.svg)](https://github.com/qivarnq3g/gonavo/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/qivarnq3g/gonavo)](https://github.com/qivarnq3g/gonavo/releases/latest)
[![License: PolyForm Noncommercial 1.0.0](https://img.shields.io/badge/License-PolyForm%20Noncommercial%201.0.0-orange.svg)](LICENSE)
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
  - Offline inline calculator (`12+34`, `200 * 15%`, `sqrt(144)`, `2 ^ 10`) with one-key copy to clipboard.
  - Direct URL (`https://...`, `www....`) and absolute local path (`D:\Projects\...`) opening.
  - Windows Actions mode (power/session controls, Settings pages, system tools) and optional Google web search suggestions.
  - Right-click context menu (and `Shift+F10`) with shortcut hints, Open file location, Copy path, Run as administrator, Pin to Quick Access, and Properties.
- **Built-in GitHub updater:** Checks GitHub Releases directly from Settings (About -> Updates) or `gonavo update`, downloads the verified release archive, and runs the installer with UAC.
- **Multi-language interface (9 languages + Auto):** Automatically follows Windows UI language or lets you switch live in Settings between English, Vietnamese (Tiếng Việt), Simplified Chinese (简体中文), Japanese (日本語), Russian (Русский), Korean (한국어), Spanish (Español), French (Français), and German (Deutsch).

## Installation

### Quick install (PowerShell one-liner)

Open PowerShell (standard user is fine; UAC will prompt automatically) and run:

```powershell
irm https://raw.githubusercontent.com/qivarnq3g/gonavo/main/install.ps1 | iex
```

The installer downloads the latest release from GitHub, verifies its SHA-256 checksum, and runs `gonavo.exe install` with UAC.

### Manual install (ZIP)

1. Download the latest `gonavo-v*-x86_64-pc-windows-msvc.zip` from [GitHub Releases](https://github.com/qivarnq3g/gonavo/releases/latest) and extract it.
2. Double-click `Install Gonavo.cmd` (or run `.\gonavo.exe install` in PowerShell as Administrator).

This copies `gonavo.exe` and `gonavo-launcher.exe` to `C:\Program Files\Gonavo`, installs the `Gonavo` Windows service (which indexes fixed NTFS volumes), registers `gonavo-launcher.exe --background` at sign-in, and starts the launcher.

### Uninstall

Run in PowerShell as Administrator:

```powershell
& "C:\Program Files\Gonavo\gonavo.exe" uninstall
```

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Alt+Space` | Show or hide Gonavo (configurable in Settings) |
| `Ctrl+,` | Open Gonavo Settings |
| `Enter` | Open selected item, or copy calculator result |
| `Ctrl+Enter` | Open file location in Explorer (files, folders, desktop apps) |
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

Measured on Windows 11 Pro x64 (Build 26300), Intel Core i5-12450HX, 11.8 GB RAM, NVIDIA GeForce RTX 3050 Laptop GPU, two live NTFS NVMe SSD volumes (`C:` 225.6 GB used and `D:` 192.9 GB used), running Gonavo release binaries (`lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `+crt-static`).

### Gonavo vs Everything 1.4 (Paired 1.04M-Item NTFS Benchmark)

Both tools indexed the same live 1.04M-item NTFS NVMe volume (`D:`) on the same PC, tested across 900 interleaved paired queries (same 15 queries, exact identical results and ordering verified on every pair; Everything 1.4.1.1032 tested via its official SDK with size/date indexing disabled):

![Gonavo vs Everything 1.4 Paired Benchmark](assets/bench-everything.svg)

| Metric | Gonavo | Everything 1.4.1.1032 | Difference |
|---|---|---|---|
| **Query Latency - Median (p50)** | 2.90 ms | 11.82 ms | Gonavo 4.1x faster |
| **Query Latency - p95** | 4.85 ms | 15.89 ms | Gonavo 3.3x faster |
| **Head-to-Head Query Wins** | 899 / 900 (99.9%) | 1 / 900 (0.1%) | Exact result parity on all 900 pairs |
| **Cold Index Ready (1.04M items)** | 1.99 s | 7.47 s | Gonavo 3.75x faster |
| **Process RAM (Working Set)** | 94.7 MiB | 61.9 MiB* | Everything 1.53x leaner (*excludes shared service) |

### Architecture Comparison with Popular Windows Tools

| Capability | Gonavo | Everything 1.4 | PowerToys Run | Flow Launcher |
|---|---|---|---|---|
| **Runtime & Stack** | Native Rust (Win32 + Direct2D + Composition) | Native C (Win32) | .NET / WPF | .NET / WPF |
| **Built-in Real-Time NTFS MFT + USN Indexer** | Yes (zero external plugins) | Yes | No (relies on Windows Search or plugins) | No (relies on Everything plugin) |
| **Keyboard Launcher UI** | Native frosted / Liquid Glass | Classic file list window | Fluent WPF bar | WPF bar |
| **Per-User NTFS ACL Enforcement** | Yes (caller impersonation) | Service-level | User-level | Depends on plugin |
| **Zero External Runtime Required** | Yes (`+crt-static`, ~3 MB total) | Yes | Requires .NET runtime | Requires .NET runtime |
| **Offline Calculator, Web Suggest & Actions** | Built-in | No | Built-in | Built-in / plugins |
| **Multi-Language UI** | 9 languages + Auto | Multilingual | Multilingual | Multilingual |

### Linear Scaling & 1,000,016-Item Engine Stress (`tests/extreme_bench.rs`)

![Gonavo Linear Memory Scaling and 1M Query Latency](assets/bench-scale.svg)

| Benchmark | Workload | Measured Result |
|---|---|---|
| **1,000,016-item mega-catalog** | Full build + 300 queries (15 patterns) + 20,000 USN events | Build 978 ms; p50 2.95 ms, p95 11.23 ms, p99 13.49 ms, max 15.97 ms; 20k USN storm 25 ms |
| **16-thread parallel reads** | 1,600 concurrent queries across 16 OS threads (250,000 items) | 216 ms wall time (7,407 QPS); p50 0.91 ms, p95 6.11 ms, p99 23.49 ms |
| **Binary disk snapshot** | Write + read + exact parity check (250,000 items) | 13.1 MB on disk (~55 bytes/item); write 54 ms (~243 MB/s), read 84 ms (~156 MB/s) |
| **Adversarial fuzzing** | 10,000 randomized inputs across 7 parsers (~70,000 calls) | 37 ms total, 0 panics, 0 hangs |
| **Mutation churn stability** | 50 cycles x 3,000 USN ops (150,000 create/rename/delete ops) | 59 ms total, exact baseline item count preserved (0 slot leaks) |

### Linear Memory Scaling by Catalog Size

| Indexed Items | Index Build Time | Delta Working Set | Delta Private Commit | Bytes per Item |
|---|---|---|---|---|
| **100,000** | 95 ms | 7.4 MB | 7.4 MB | ~77 bytes |
| **300,000** | 373 ms | 22.4 MB | 22.6 MB | ~79 bytes |
| **600,000** | 746 ms | 43.6 MB | 44.3 MB | ~77 bytes |
| **1,000,000** | 1,006 ms | 71.9 MB | 72.4 MB | ~76 bytes |

### Live Service IPC, Real-Time USN & 97% RAM Pressure Resilience

![Gonavo Live Stress and 97% RAM Pressure Test](assets/bench-stress.svg)

| Live System Test | Workload | Measured Result |
|---|---|---|
| **Binary sizes (`+crt-static`)** | `gonavo.exe` + `gonavo-launcher.exe` | 1.61 MB + 1.37 MB (zero `VCRUNTIME140.dll` dependency) |
| **Sustained burst (CLI + IPC + NTFS ACL)** | 300 sequential queries on live C: + D: | 300/300 ok (0 errors); min 20 ms, p50 41 ms, p95 86 ms, p99 119 ms, max 218 ms |
| **High-concurrency IPC storm** | 20 parallel workers x 10 queries (200 concurrent requests) | 200/200 ok (0 errors, 0 broken pipes) |
| **Real-time NTFS USN propagation** | Live create, rename, delete on `D:` + immediate CLI query | Create visible 54 ms, rename updated 71 ms, delete removed 48 ms |
| **Hard OS Job Object memory cap** | `gonavo query` under 4 MB cap; 100k stress binary under 16 MB cap | Both exited 0 cleanly (40 ms and 167 ms) |
| **97% physical RAM + 4-thread CPU load** | 50 live queries while system held at 97% RAM used (356 MB free) + CPU burn | 50/50 ok (0 errors); p50 75 ms, p95 134 ms, max 155 ms (vs 39 ms p50 normal) |

Reproduce the full core engine torture suite locally:

```powershell
cargo test --release --test extreme_bench -- --ignored --nocapture --test-threads=1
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

## License

Licensed under the [PolyForm Noncommercial License 1.0.0](LICENSE) (`PolyForm-Noncommercial-1.0.0`).

- **Allowed:** You may use, study, modify, and share Gonavo or reuse parts of its source code for any noncommercial purpose (personal use, learning, research, hobby projects, noncommercial open projects).
- **Attribution required:** If you reuse or distribute any part of the software, you must keep the license link and include the credit line:
  `Required Notice: Copyright (c) 2026 qivarnq3g - Gonavo (https://github.com/qivarnq3g/gonavo)`
- **No commercial use:** Commercial use or selling products based on this code is not permitted without prior permission from the author.
