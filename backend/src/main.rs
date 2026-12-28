// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek
// Steam Deck Edition modifications Copyright (c) 2026 XenoSlug

//! FSR4Injector (Steam Deck Edition) - Dual-backend FSR 4.1.2 Variant Manager under Proton.
//!
//! Supports two isolated injection backends under one per-game manifest:
//! - Cyboman RDNA 2 Overrides (`zgauthier2000/fsr4-shader-performance-overrides`): swaps
//!   `amd_fidelityfx_upscaler_dx12.dll` (with `.fsr4deck.orig` SHA-256 backup + PE `4.1.1.2740` guard) across
//!   the `4.1.2l-exact` and `4.1.2l-lossy` Steam Deck Lite variants.
//! - Official AMD Lite (baseline): pairs `amdxcffx64.dll` (fetched from AMD, see `dll.rs`) with `bin/amdxc64.dll`
//!   (LGPL shim) and `WINEDLLOVERRIDES=amdxc64=n,b`.
//!
//! Every RPC answers `{ok, error?, state?}` (DeckyKit D2, `dk::rpc`).

mod cyboman;
mod dll;
mod env;
mod games;
#[cfg(test)]
mod golden;
mod gpu;
mod heroic;
mod install;
mod launcher;
mod manifest;
mod paths;
mod service;

use std::path::PathBuf;
use std::rc::Rc;

use dk::json;
use dk::plugin::{Plugin, info};
use dk::rpc::{Boundary, Ready, TypedMethods, on};

use service::{Fsr4, Paths};

fn plugin(fsr4: Rc<Fsr4>, ready: Ready) -> Plugin {
    let rpc = Boundary::new(Some(ready.clone()));
    let (boot, end) = (fsr4.clone(), fsr4.clone());
    Plugin::new()
        .rpc(&rpc, "get_state", &[], &[], on(&fsr4, Fsr4::get_state))
        .rpc(
            &rpc,
            "set_setting",
            &["key", "value"],
            &[],
            on(&fsr4, Fsr4::set_setting),
        )
        .rpc(
            &rpc,
            "apply_watermark",
            &["appid", "launch_options"],
            &[],
            on(&fsr4, Fsr4::apply_watermark),
        )
        .rpc(
            &rpc,
            "check_for_updates",
            &[],
            &[("channel", json!("stable"))],
            on(&fsr4, Fsr4::check_for_updates),
        )
        .rpc(
            &rpc,
            "perform_update",
            &["expected_version"],
            &[("channel", json!("stable"))],
            on(&fsr4, Fsr4::perform_update),
        )
        .rpc(&rpc, "scan_games", &[], &[], on(&fsr4, Fsr4::scan_games))
        .rpc(
            &rpc,
            "startup_notice",
            &[],
            &[],
            on(&fsr4, Fsr4::startup_notice),
        )
        .rpc(
            &rpc,
            "download_dll",
            &[],
            &[],
            on(&fsr4, Fsr4::download_dll),
        )
        .rpc(
            &rpc,
            "download_progress",
            &[],
            &[],
            on(&fsr4, Fsr4::download_progress),
        )
        .rpc(
            &rpc,
            "verify_library",
            &[],
            &[],
            on(&fsr4, Fsr4::verify_library),
        )
        .rpc(
            &rpc,
            "cancel_download",
            &[],
            &[],
            on(&fsr4, Fsr4::cancel_download),
        )
        .rpc(
            &rpc,
            "check_cyboman_release",
            &[],
            &[],
            on(&fsr4, Fsr4::check_cyboman_release),
        )
        .rpc(
            &rpc,
            "download_cyboman",
            &[],
            &[],
            on(&fsr4, Fsr4::download_cyboman),
        )
        .rpc(
            &rpc,
            "cyboman_progress",
            &[],
            &[],
            on(&fsr4, Fsr4::cyboman_progress),
        )
        .rpc(
            &rpc,
            "cancel_cyboman_download",
            &[],
            &[],
            on(&fsr4, Fsr4::cancel_cyboman_download),
        )
        .rpc(
            &rpc,
            "remove_backend_cache",
            &["backend"],
            &[],
            on(&fsr4, Fsr4::remove_backend_cache),
        )
        .rpc(
            &rpc,
            "enable_game",
            &["appid", "launch_options"],
            &[
                ("variant", json!(install::VARIANT_OFFICIAL_LITE)),
                ("force_pe_mismatch", json!(false)),
            ],
            on(&fsr4, Fsr4::enable_game),
        )
        .rpc(
            &rpc,
            "disable_game",
            &["appid", "launch_options"],
            &[],
            on(&fsr4, Fsr4::disable_game),
        )
        .rpc(
            &rpc,
            "launch_options_saved",
            &["appid", "saved"],
            &[],
            on(&fsr4, Fsr4::launch_options_saved),
        )
        .rpc(
            &rpc,
            "session_started",
            &["appid"],
            &[],
            on(&fsr4, Fsr4::session_started),
        )
        .rpc(
            &rpc,
            "session_check",
            &["appid"],
            &[],
            on(&fsr4, Fsr4::session_check),
        )
        .rpc(
            &rpc,
            "session_ended",
            &["appid"],
            &[("launch_options", json!(""))],
            on(&fsr4, Fsr4::session_ended),
        )
        .on_main(move || async move {
            boot.start().await;
            boot.start_scan();
            ready.set();
        })
        .on_unload(move || async move { end.unload() })
        // Decky runs this on every plugin *update* too (an update is uninstall + install), so tearing games down here
        // would switch FSR4 off everywhere on each update. Games stay as they are and the manifest survives in the
        // settings folder; "Turn off FSR4 and restore all games" in the panel is the full cleanup before an uninstall.
        .on_uninstall(move || async move {
            info!(
                "uninstall/update: leaving {} game(s) configured",
                fsr4.games_set_up()
            );
        })
}

fn main() {
    dk::plugin::relay_if_asked(); // first: under Decky Loader main runs twice
    // without these folders every path would be relative to wherever the process was started
    let folders = (
        dk::user_home(),
        dk::plugin::plugin_dir(),
        dk::plugin::settings_dir(),
        dk::plugin::runtime_dir(),
    );
    let (Ok(home), Some(plugin_dir), Some(settings_dir), Some(data_dir)) = folders else {
        eprintln!(
            "FSR4 Injector cannot start: Decky did not say where the home, plugin, settings and data folders are"
        );
        std::process::exit(1);
    };
    let paths = Paths {
        home,
        plugin_dir,
        settings_dir,
        data_dir,
        os_release: PathBuf::from(env::OS_RELEASE),
        dri: PathBuf::from(gpu::DRI),
        sysfs: PathBuf::from(gpu::SYSFS),
    };
    plugin(Rc::new(Fsr4::new(paths)), Ready::new()).run()
}
