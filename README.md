<p><img src="FSR4Injector.png" alt="FSR4 Injector: Steam Deck Edition (FSR 4.1.2 Variant Manager)" width="100%"></p>

<div align="center">

[![Release](https://img.shields.io/github/v/release/XenoSlug/FSR4Injector-Deck?label=release&style=flat-square&logoColor=white&logo=github&color=C2410C)](https://github.com/XenoSlug/FSR4Injector-Deck/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/XenoSlug/FSR4Injector-Deck/total?label=downloads&style=flat-square&logoColor=white&color=15803D&logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCIgZmlsbD0iI2ZmZiI%2BPHBhdGggZD0iTTkgMmg2djhoNWwtOCA4LTgtOGg1ek0zIDIwaDE4djJIM3oiLz48L3N2Zz4%3D)](https://github.com/XenoSlug/FSR4Injector-Deck/releases)
[![Last commit](https://img.shields.io/github/last-commit/XenoSlug/FSR4Injector-Deck?label=last%20commit&style=flat-square&logoColor=white&logo=git&color=0969DA)](https://github.com/XenoSlug/FSR4Injector-Deck/commits/main)
[![License](https://img.shields.io/github/license/XenoSlug/FSR4Injector-Deck?label=license&style=flat-square&logoColor=white&logo=opensourceinitiative&color=9A6700)](LICENSE)<br>
[![Hardware](https://img.shields.io/badge/hardware-Steam_Deck_(LCD_%2B_OLED)-6E40C9?style=flat-square&logoColor=white&logo=steam)](#compatibility)
[![Requires](https://img.shields.io/badge/requires-Decky_Loader-0E7490?style=flat-square&logoColor=white&logo=steam)](#requirements)

**Steam Deck (Van Gogh / RDNA 2) FSR 4.1.2 Variant Manager for SteamOS Gaming Mode.** Switch per game between **`zgauthier2000/fsr4-shader-performance-overrides`** (Cyboman's optimized RDNA 2 Lite builds) and **AMD's official unmodified FSR 4.1.2 Lite** baseline directly from the Decky Quick Access Menu—with SHA-256 verified backups, clean rollback, and SteamOS RADV guardrails.

[Features](#features) · [Requirements](#requirements) · [Compatibility](#compatibility) · [Steam Deck timings](#steam-deck-expectations--800p-timings) · [Installation](#installation) · [Quick start](#quick-start) · [Common problems](#common-problems) · [About](#about-this-project)

</div>

> [!NOTE]
> **Using a handheld or GPU other than Steam Deck?** This fork targets **Steam Deck LCD (`0x163F`) and OLED (`0x1435`) only**. For RDNA 3.5 handhelds (such as the Legion Go 2 / Radeon 880M & 890M), use the upstream project instead: **[Rayekkk/FSR4Injector](https://github.com/Rayekkk/FSR4Injector)**.

## Features

| Feature | What you can do |
|---|---|
| **Cyboman RDNA 2 overrides** | Download `4.1.2l-exact` *(recommended)* and `4.1.2l-lossy` Lite variants from `zgauthier2000/fsr4-shader-performance-overrides` (`.7z` ~9 MB via `7zz`/`7z`/`bsdtar`, automatic pure-Rust `.zip` ~100 MB fallback). Full desktop FSR 4.1.2 (`exact` / `lossy`) is intentionally omitted for Van Gogh's 8-CU budget |
| **Official AMD Lite baseline** | Optional unmodified `amdxcffx64.dll` (~43 MB from AMD) + LGPL `amdxc64.dll` shim (`WINEDLLOVERRIDES=amdxc64=n,b`) for native DX12 FSR 3.1+ games without OptiScaler |
| **Variant selector per game** | Switch Steam and non-Steam games between `Off`, `4.1.2 Lite — Exact`, `4.1.2 Lite — Lossy`, and `Official AMD Lite`; switching backends automatically rolls back the previous one first |
| **PE & backup safety** | Checks PE `FileVersion` (`4.1.1.2740` expected, confirmation modal on mismatch), backs up the original DLL to `.fsr4deck.orig` with SHA-256 verification, and refuses to overwrite externally modified DLLs |
| **RADV & online guardrails** | Detects `OptiScaler.ini` / proxy DLLs, warns on `RADV_PERFTEST=cswave32` (+~1.1 ms overhead on RADV), warns on non-AMD-signed DLLs for Official AMD Lite, and flags anti-cheat / online multiplayer games |
| **Session & launch options** | Verifies Official AMD Lite sessions, offers optional in-game active toasts, manages `WINEDLLOVERRIDES` and POSIX-safe `env MLSR-WATERMARK=1` next to your own launch options (including commands before `%command%`), and integrates with [Decky Launch Options](https://github.com/Rayekkk/DeckyLaunchOptions) |
| **Repair & clean rollback** | **Repair FSR4 in all games** re-checks cached DLLs and repairs found configured games (skipping missing/uninstalled ones and flagging modified Cyboman DLLs); turning a game off restores only files whose SHA-256 still matches |
| **Native Rust backend & updates** | Runs a static Rust executable (`bin/backend-x86_64`, `DeckyKit-RS v1.1.0`) with ~25 MB lower RAM usage on Decky Loader 4.0.0, automatic daily update checks, Decky's update badge, and a **Stable / Beta** update channel in **About** |

Everything lives in one panel in the Quick Access Menu. Games you leave on **Off** are never touched.

**Safety:** every file placed or swapped is recorded with its SHA-256 in `manifest.json` (protected by a `.last-good` copy) and restored/removed only while it still matches. Planned writes are recorded before touching disk, failed turn-ons roll back cleanly, and undeletable files stay recorded for retry on the next start. Uninstalling the plugin does **not** restore games automatically: press **Turn off FSR4 and restore all games** first.

> [!CAUTION]
> **Single-player / offline games only for Cyboman variants.** Cyboman DLLs are **modified binaries**. Anti-cheat software can treat replaced upscaler DLLs as tampering and ban your account. Anti-cheat and online multiplayer titles are flagged and excluded from bulk actions.

## Requirements

| Requirement | Details |
|---|---|
| **Hardware** | Steam Deck LCD (`0x163F`, Aerith) or Steam Deck OLED (`0x1435`, Sephiroth) |
| **OS / Loader** | SteamOS Gaming Mode with [Decky Loader](https://decky.xyz) (newest stable recommended) |
| **For Cyboman RDNA 2** | Game configured with **OptiScaler** or modular FidelityFX SDK 2.x providing `amd_fidelityfx_upscaler_dx12.dll` (typically `4.1.1.2740`) |
| **For Official AMD Lite** | DirectX 12 game with native `amd_fidelityfx_dx12.dll`, `amd_fidelityfx_upscaler_dx12.dll`, or `amd_fidelityfx_loader_dx12.dll` (FSR 3.1+) |

## Compatibility

| Hardware | Support |
|---|---|
| **Steam Deck LCD** (`0x163F`, Van Gogh) | ✅ Supported (primary target of this edition) |
| **Steam Deck OLED** (`0x1435`, Van Gogh) | ✅ Supported (primary target of this edition) |
| **RDNA 3.5 handhelds** (Legion Go 2, Radeon 880M/890M, Strix Point) | ❌ Not supported here — use upstream **[Rayekkk/FSR4Injector](https://github.com/Rayekkk/FSR4Injector)** ¹ |
| **RDNA 3 / RDNA 4 / Strix Halo** (RX 7000/9000, Ryzen AI Max) | ❌ Not supported here — see **[Rayekkk/FSR4Injector](https://github.com/Rayekkk/FSR4Injector)** ¹ |
| **Hardware without AMD FSR 4** (e.g. Radeon 780M / Ryzen Z1 Extreme) | ❌ Not supported — try [OptiScaler](https://github.com/optiscaler/OptiScaler) instead |

¹ Upstream [Rayekkk/FSR4Injector](https://github.com/Rayekkk/FSR4Injector) is a separate project maintained by Rayek; it is where non-Steam Deck hardware support lives.

Only DirectX 12 games with FSR 3.1+ (or OptiScaler / FidelityFX SDK 2.x for Cyboman) work. Windows games added to Steam as shortcuts are scanned too, including:
- **Ubisoft Connect** shortcuts from Non Steam Launchers (matched through their Wine prefix registry),
- **Heroic Games Launcher** *(beta)* shortcuts added to Steam (Flatpak `com.heroicgameslauncher.hgl` and native/AppImage across Epic/Legendary, GOG, Amazon/Nile, and Sideloaded Windows games) — DLL overrides and watermarks are written directly to Heroic's `GamesConfig/<appName>.json` (`enviromentOptions`), leaving Steam launch options untouched.

Lutris shortcuts are currently skipped. Close the Heroic desktop window before toggling games if you notice configs being overwritten on exit.

## Steam Deck expectations & 800p timings

- **Hardware budget:** Steam Deck LCD & OLED share an 8-CU RDNA 2 Van Gogh APU under a 15 W SoC envelope, executing INT8 FSR 4 inference via `v_dot4_i32_i8` (DP4A).
- **Target frame rates:** Aim for **30 FPS** (Quality/Balanced) or **40–45 FPS** (Balanced/Performance) depending on base GPU load.
- **800p shader pass timings:**
  - **`4.1.2l-exact` *(recommended)*:** bit-exact to AMD Lite, ~11–16% faster on RDNA 2 with zero visual difference.
  - **`4.1.2l-lossy`:** ~13–22% faster (**~2.1 ms @ 800p**) via an alternating-frame neural pass with motion reprojection in between; may show uneven frame pacing at 30 FPS or minor speckling / exposure lag. Switch back to `4.1.2l-exact` if you notice artifacts.
- **Avoid `RADV_PERFTEST=cswave32`:** On SteamOS RADV, forcing `cswave32` adds **~1.1 ms** overhead to FSR 4 compute passes. The panel flags this with a warning badge.
- **Watermark verification:** Toggle **Show FSR4 watermark** under **Launch options**:
  - Cyboman games receive `env MLSR-WATERMARK=1` (wrapped in `env` because hyphenated names fail in `/bin/sh`) to show strings like `4.1.2l-lossy-igpu-r2-cyboman`.
  - Official AMD Lite games receive `FSR_WATERMARK=1`.

### Measured on Steam Deck OLED (`1002:1435`)

Horizon Zero Dawn Remastered (`v1.5.89.0`, 1280×800, Very Low preset, Ultra Performance, Exclusive Fullscreen, VSync Off, SteamOS):

| Upscaler | Avg FPS | Max / Min FPS | CPU (Avg / 95% / 99%) | GPU (Avg / 95% / 99%) | Frames |
|---|---|---|---|---|---|
| **FSR 3.1.0** | 38 | 83 / 21 | 38 / 29 / 27 | 45 / 36 / 32 | 6800 |
| **FSR 4.1.2\* (Official AMD Lite `INT8_LITE`)** | 37 | 73 / 11 | 37 / 29 / 24 | 41 / 33 / 28 | 6577 |

## Installation

1. Download `FSR4Injector-<version>.zip` from [Releases](https://github.com/XenoSlug/FSR4Injector-Deck/releases/latest).
2. In Gaming Mode, open **Quick Access Menu → Decky → Settings → General** and enable **Developer mode**.
3. Open **Developer → Install Plugin from ZIP** and select the downloaded archive.

*Existing v1.x and v2.0.0 installs upgrade in-place cleanly; configured games, backups, settings, and launch options carry over.*

### Updating and uninstalling

- **Update:** open **About → Check for updates** and choose **Update to &lt;version&gt;** (choose **Stable** or **Beta** under **Update channel**). Nothing is installed without your confirmation, and your games stay configured.
- **Remove a backend cache:** each downloaded backend section (**Cyboman RDNA 2 Overrides** and **Official AMD Lite**) includes a **Remove downloaded files** button. Confirming turns off and restores only the games using that backend first (leaving the other backend and the bundled `bin/amdxc64.dll` shim untouched), then deletes its cached files. Re-downloading Official AMD Lite prompts the AMD Software EULA again.
- **Uninstall:** press **Turn off FSR4 and restore all games** first, then remove the plugin in **Decky Settings → Plugins**.

## Quick start

1. Open **FSR4 Injector** in the Quick Access Menu.
2. Press **Download Cyboman RDNA 2** (for OptiScaler / modular FSR 4.1.1 games) and/or expand **Official AMD Lite** and press **Accept and download** (accepts the [AMD Software EULA](https://www.amd.com/en/legal/eula/amd-software-eula.html)).
3. Pick a variant in the dropdown under any compatible game.
4. Launch the game with **AMD FSR** enabled as the upscaler. For Official AMD Lite, quitting the game updates its status to **✓ FSR4 active** (or explains why it did not run).

## Common problems

| What you see | What to do |
|---|---|
| `RADV cswave32 warning` badge | Remove `cswave32` from `RADV_PERFTEST` in the game's launch options |
| `PE X ≠ 4.1.1.2740` badge / modal | Game ships a different `amd_fidelityfx_upscaler_dx12.dll` version than expected; confirm **Swap anyway** only if you are sure it is compatible |
| "Official AMD Lite probably won't work in this game…" | The game's FidelityFX DLL is not signed by AMD, so AMD's official library refuses it. Use a Cyboman variant (with OptiScaler) if available |
| "FSR not used last session" | Pick **AMD FSR** in the game's graphics settings; if already chosen, try Proton 11 or Proton Experimental |
| "FSR4 Injector's DLL was not loaded in this session" | Ensure the game runs in DirectX 12 mode. After a game update, press **Repair FSR4 in all games** (and check Decky Launch Options if enabled there) |
| "was modified outside FSR4 Injector" | A game or OptiScaler update replaced the DLL; the plugin leaves it untouched rather than overwriting unknown files |

Still stuck? [Open an issue](https://github.com/XenoSlug/FSR4Injector-Deck/issues) with the game, what the panel says, Steam Deck model (LCD/OLED), SteamOS, Proton, and plugin versions.

## About this project

This is a **modified Steam Deck Edition** of [Rayekkk/FSR4Injector](https://github.com/Rayekkk/FSR4Injector) — it is **not made or supported by Rayek**. For the changelog, see [CHANGELOG.md](CHANGELOG.md).

- **Plugin code:** [GPL-3.0-or-later](LICENSE) with [additional terms](ADDITIONAL-TERMS.md) (releases up to v2.0.0 remain BSD 3-Clause).
- **Driver shim (`bin/amdxc64.dll` & `shim/`):** [LGPL-2.1 or later](shim/COPYING.LIB).
- **Third-party binaries are never bundled:** Downloaded Cyboman builds are governed by `zgauthier2000/fsr4-shader-performance-overrides`'s **GPL-2.0** license; optional Official AMD Lite downloads are subject to **AMD's Software EULA**.
- **Artwork:** `FSR4Injector.png` is custom artwork for this fork; upstream artwork is not redistributed here (see [NOTICE](NOTICE)).

### Credits

- [Rayekkk/FSR4Injector](https://github.com/Rayekkk/FSR4Injector) & [DeckyKit-RS](https://github.com/Rayekkk/DeckyKit-RS) — Upstream plugin architecture, Rust backend framework, LZMA2 streaming recipe, safety design, and `amdxc64` shim.
- [zgauthier2000/fsr4-shader-performance-overrides](https://github.com/zgauthier2000/fsr4-shader-performance-overrides) — Cyboman's RDNA 2 / Steam Deck shader performance override builds (`4.1.2l-exact`, `4.1.2l-lossy`).
- **Etaash Mathamsetty** & [GE-Proton](https://github.com/GloriousEggroll/proton-ge-custom) — Original `amdxc64` D3D12 extension implementation.
- [vkd3d-proton](https://github.com/HansKristian-Work/vkd3d-proton) & [Decky Loader](https://github.com/SteamDeckHomebrew/decky-loader).

Not affiliated with AMD or Valve.
