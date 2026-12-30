# Changelog

All notable changes to FSR4 Injector, newest first.

## [2.2.0-pre.1] - 2026-12-31

Beta pre-release adding Heroic Games Launcher support and per-backend cache removal. *(Lutris shortcuts remain skipped in this build.)*

### ✨ Added

- **Heroic Games Launcher (beta):** Detects Flatpak (`com.heroicgameslauncher.hgl`) and native/AppImage `heroic://launch` shortcuts added to Steam across Epic/Legendary, GOG, Amazon/Nile, and Sideloaded Windows games (skipping native Linux/macOS installs). Manages overrides and watermarks directly inside Heroic's `GamesConfig/<appName>.json` (`enviromentOptions`), seeding new configs from `defaultSettings`, checking `RADV_PERFTEST=cswave32` against effective settings, warning if Heroic's desktop GUI is open, and cleanly rolling back without touching Steam launch options.
- **Cache removal:** Added **Remove downloaded files** buttons inside both the **Cyboman RDNA 2 Overrides** and **Official AMD Lite** sections with confirmation modals. Rolls back only games using the targeted backend first (including Heroic configs), preserves modified/missing game guardrails, leaves the other backend and bundled `bin/amdxc64.dll` shim intact, and re-arms the AMD Software EULA prompt when Official AMD Lite is removed.
- **Security:** Added `SECURITY.md` documenting supported versions, scope, and GitHub Private Vulnerability Reporting.

## [2.1.1] - 2026-12-26

Synced upstream FSR4 Injector `2.0.1` (`DeckyKit-RS v1.1.0`).

### 🔧 Changed

- **Memory:** Uses about 25 MB less RAM on Decky Loader 4.0.0 via `DeckyKit-RS v1.1.0`'s native relay (`dk::plugin::relay_if_asked()`).
- **Panel:** Softened OptiScaler wording across Cyboman hints, PE mismatch prompts, bulk skip messages, and empty-state hints (keeping the `OptiScaler detected` badge), and moved the Cyboman release tag into the status description so tags like `dll-2026-11-22` no longer wrap mid-line.

## [2.1.0] - 2026-12-25

Migrated to upstream FSR4 Injector 2.0.0's native Rust backend (`DeckyKit-RS v1.0.0`) and `GPL-3.0-or-later` license with additional terms, while retaining and porting every Steam Deck FSR 4.1.2 Variant Manager feature (Cyboman RDNA 2 Lite overrides and Official AMD Lite).

### ✨ Added
- **Backend:** Replaced the Python backend with a static native Rust executable (`bin/backend-x86_64`) built on `DeckyKit-RS v1.0.0`, preserving full `manifest.json` compatibility across upstream 1.0–1.4 and Steam Deck v2.0 installs.
- **Updates:** Added **Update channel** (**Stable** / **Beta**) in About so pre-release builds can be opted into before stable release.
- **Panel:** Automatically scans for new and removed games in the background when opening the panel (at most once a minute), keeps bulk operation progress and lock state across Quick Access Menu remounts, and shows Steam's display name for uninstalled/missing configured games.

### 🔧 Changed
- **License:** Changed plugin license from BSD 3-Clause to `GPL-3.0-or-later` with `ADDITIONAL-TERMS.md` (previous versions remain BSD 3-Clause; `amdxc64.dll` stays LGPL-2.1+; Cyboman downloads remain GPL-2.0; AMD downloads remain under AMD's EULA).
- **Performance:** Cached AMD library SHA-256 by device/inode/size/mtime so toggling games no longer re-hashes 85 MB every time.
- **Panel:** Uses `DeckyKit-RS` shared `Switch` (reverts visually on failed toggles), `useKeptState`, `UpdateController` (with channels), keeps **Show FSR4 watermark** toggleable whenever a configured found game still has a watermark (even with auto launch options off), skips missing/uninstalled games in **Repair FSR4 in all games** and rescan counts, and hides download prompts on unsupported GPUs.
- **Messages:** Added Decky Launch Options (`.dlo/run`), Proton 11 / Experimental, and Repair guidance to session verdicts; changed active verdict phrasing to "ran when FSR was last used".

### 🐛 Fixed

**Games & rollback**

- Handles quotation marks in game titles, `appid_<number>` fallback names (e.g., Dead Cells), non-UTF-8 folder paths, dangling symlinks in place of FidelityFX DLLs, Ubisoft `\xXXXX` registry escapes, shared-folder reference counting across games, moved game folders (for both Cyboman and Official AMD Lite), and leftover `.fsr4i-tmp` / `.cyboman-*` temp files on startup.
- Records planned files before writing, rolls back failed turn-ons safely (removing only newly created files), keeps unreadable/undeletable files recorded as `pending` for retry on restart, and handles full-disk / manifest-save errors cleanly without losing track of files.

**Launch options**

- Shell-accurate parsing for quotes, multiple `WINEDLLOVERRIDES`, commands before `%command%`, user edits made after Repair or watermark changes, and exact restoration of original launch options (plus read-back verification after turn-off).

**Downloads & panel**

- Allows cancelling AMD library unpacking cleanly without reporting a failure, and clears "running" state if the backend stops mid-download.
- Reports refresh failures explicitly instead of silently showing stale data, leaves game launch options untouched if saving the watermark setting fails, and clears stale error lines when closing an idle panel.

## [2.0.1] - 2026-12-17

### ✨ Added
- **Games:** Detect non-AMD-signed FidelityFX DLLs before launch and warn when Official AMD Lite will likely be refused.
- **Updater:** Automatic daily update checks, main-page update banner, Decky update badge, release notes preview, and one-click handoff to Decky's plugin installer.

### 🔧 Changed
- **Dependencies:** Align frontend dependencies with TypeScript 6, `@decky/ui` 5, `@decky/api` 1.2, and package bundled npm licenses automatically.
- **Shared:** Sync DeckyKit shared modules (`dk_fs`, `dk_net`, `dk_process`, `dk_rpc`) with stricter child-process environment isolation and TLS error reporting.

### 🐛 Fixed
- **Games:** Clean up temporary hard-link files when re-applying DLLs, track moved game folders cleanly across Repair for both Cyboman and Official AMD Lite, and avoid running concurrent startup library scans.
- **Shim:** Cache `UpdateFfxApiProvider` / `UpdateFfxApiProviderEx` lookups once instead of per frame, and rebuild `bin/amdxc64.dll` with Steam Deck GPU fallbacks.
- **Status:** Report non-AMD-signed FidelityFX `0x80070057` refusals clearly, keep stale sessions started before plugin load unjudged, and prevent Decky 3.3.1 RPC EOF spin/SIGKILL on unload.
- **Panel:** Ensure toggling the watermark finishes updating remaining games even if Steam fails to answer for one game.

## [2.0.0] - 2026-11-25

Refactored into a dual-backend Steam Deck (Van Gogh / RDNA 2) FSR 4.1.2 Variant Manager integrating `zgauthier2000/fsr4-shader-performance-overrides` while keeping Official AMD Lite as a baseline option.

### ✨ Added
- **Backends:** Integrated Cyboman RDNA 2 iGPU Lite overrides (`4.1.2l-exact`, `4.1.2l-lossy`) from `zgauthier2000/fsr4-shader-performance-overrides` with automatic `.7z` (`7zz`/`7z`/`bsdtar`) extraction and `.zip` fallback; full desktop FSR 4.1.2 (`exact` / `lossy`) is intentionally omitted on Steam Deck due to Van Gogh's 8-CU frame-time budget.
- **Safety:** Added PE FileVersion inspection (`4.1.1.2740` warning + confirmation modal), SHA-256 verified `.fsr4deck.orig` backup/rollback for `amd_fidelityfx_upscaler_dx12.dll`, and clean switching between Cyboman and Official AMD Lite.
- **Discovery:** Added OptiScaler marker detection (`OptiScaler.ini` / proxy DLLs) and `RADV_PERFTEST=cswave32` launch option guardrail warnings.
- **Launch options:** Added POSIX-safe `env MLSR-WATERMARK=1` watermark injection and cleanup for Cyboman variants.

### 🔧 Changed
- **Panel:** Updated the Quick Access Menu with Cyboman RDNA 2 release controls, streamlined 4-option variant dropdowns (`Off`, `4.1.2 Lite — Exact (Recommended)`, `4.1.2 Lite — Lossy`, `Official AMD Lite`), inline `4.1.2 Lite — Lossy` trade-off disclaimers, and a collapsible Official AMD Lite baseline section.
- **Schema:** Extended `manifest.json` for dual backends while preserving full backwards compatibility and clean rollback for v1.x installs.

## [1.2.1] - 2026-11-05

Ubisoft games from Non Steam Launchers are listed under their own names, which 1.2.0 did not do.

### 🐛 Fixed
- **Games:** A shortcut that starts Ubisoft Connect with a game's id (`uplay://launch/…`, as Non Steam
  Launchers creates them) now gets that game, found through the Windows registry of its Proton prefix. If
  FSR 4 is on for the **Ubisoft Connect** entry, turn it off, press **Rescan library** and turn it on for
  the game.

## [1.2.0] - 2026-11-03

A notification during the game when FSR 4 runs, as a lighter check than AMD's watermark.

### ✨ Added
- **Status:** **Tell me when FSR4 runs** (under **All games**, off by default) shows a short notification
  during the game as soon as AMD's library runs FSR 4, with its model. Problems are still told when the
  game ends.

### 🐛 Fixed
- **Games:** A game with its own non-Steam shortcut is no longer listed under its launcher's shortcut (for
  example Ubisoft Connect, whose games sit in its folder), so FSR 4 works when you start the game's
  shortcut. A launcher shortcut that already has FSR 4 on keeps its game until you turn it off.

## [1.1.0] - 2026-10-30

Non-Steam games, a Repair button and an About page. Updating from 1.0.0 keeps your games set up: **Check
for updates** downloads the new ZIP, which you install the same way as before.

### ✨ Added
**Games**
- Windows games added to Steam with "Add a Non-Steam Game" and run with Proton are found too, from the
  folder of the shortcut's `.exe`. They have their own list, **Non-Steam games**, under **Steam games**.

**Repair**
- Re-checks AMD's library and puts the plugin's files and launch option back in every game that has
  FSR 4 on, for example after a game update or Steam's file check.
- If AMD's library itself is damaged or missing, it tells you to download it again first.

**Decky Launch Options**
- With [Decky Launch Options](https://github.com/Rayekkk/DeckyLaunchOptions) installed, **Add to Decky
  Launch Options** offers the FSR4 launch option and AMD's watermark to it, to switch per game there.

**About**
- **Use Rayek's store** makes Rayek's store Decky's store channel after you confirm, so Decky's Store
  tab lists Rayek's plugins and offers their updates.

### 🔧 Changed

**Panel**
- The About and Updates sections moved to an About page, opened from the last row of the panel; Updates
  is at the bottom of that page.
- When the plugin cannot start, the panel says "FSR4 Injector unavailable" with a Try again button, and
  you can still check for updates below it.
- When turning FSR 4 on or off, a setting or a rescan fails, the reason now also stays under that control
  until it next succeeds, not only in a message.
- An untested GPU gets its own "Beta" row; download sizes are in MB; an empty game list says what to do.

**Updates**
- A downloaded update shows its folder as `~/Downloads/…`, and the update texts match the other plugins
  (for example "Checking GitHub…").

**Launch options**
- Games that already set `WINEDLLOVERRIDES` (your own overrides, or another tool such as ReShade
  or OptiScaler) no longer refuse FSR 4; the plugin adds `amdxc64=n,b` to that variable.
- Turning FSR 4 off takes out only the plugin's own entry from `WINEDLLOVERRIDES`.

**Games**
- Games on the same drive share one copy of AMD's library instead of 82 MB each.

**Status**
- "DLL was not loaded" is shown only when it happens in two sessions in a row, so closing a game in its
  launcher no longer raises a warning.

### 🐛 Fixed

**AMD download**
- An unexpected error no longer leaves the panel stuck on "Downloading from AMD"; you can try
  again at once.
- It fetches exactly the part of AMD's package it needs (about 43 MB, which the progress now
  counts) and checks it before decoding.
- A slow connection gets up to 30 minutes, and Cancel stops the download at once.

**Launch options**
- After turning a game on, the plugin checks what Steam actually kept. If Steam did not keep the
  new launch options you are told, and turning FSR 4 off still restores your own options exactly.

**Settings**
- A switch that cannot be saved (for example on a full disk) stays as it was and says why, instead of
  looking changed until the next restart.
- Two switches changed in quick succession are both kept; before, the second could undo the first.

**Watermark**
- A game whose launch options could not be updated for the watermark is named in a message instead
  of being skipped silently.

**Game list**
- A damaged list of games set up is restored from its backup copy. If that is impossible, the panel
  says so and no game can be changed, instead of forgetting which files are the plugin's.

**Updates**
- "Check for updates" says when no release has been published yet instead of "Up to date", and a
  second download at the same time is refused.
- Updates are saved to your Downloads folder as the desktop names it in your language (for example
  `~/Pobrane`), instead of always `~/Downloads`.

**Files**
- Files written to game folders and the plugin's settings are flushed to disk, so a power loss cannot
  leave half a file.

**Errors**
- Error messages no longer show file paths.

**Status**
- The plugin's status file is written as UTF-8 whatever the system language, so a Proton folder with
  non-English letters no longer confuses the check after a Proton update.

## [1.0.0] - 2026-10-25

### ✨ Added

**Plugin**
- First release.

**Install**
- Install from the release ZIP: in Decky Settings turn on **Developer mode**, then choose
  **Developer → Install Plugin from ZIP** and select `FSR4Injector-1.0.0.zip`.

**AMD download**
- **Accept and download** fetches AMD's FSR 4 library from AMD's official driver package (about
  43 MB).

**Games**
- Turn FSR 4 on per game under **Games with FSR 3.1+**; in the game, choose **AMD FSR** as the upscaler.

**Status**
- After you quit the game, the panel shows "FSR4 active", or a notification says what went wrong.
