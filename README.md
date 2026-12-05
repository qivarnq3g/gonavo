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
