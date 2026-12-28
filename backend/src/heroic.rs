// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 XenoSlug

//! Heroic Games Launcher shortcut detection, manifest resolution, and `GamesConfig/<appName>.json` mutation.
//!
//! Covers Flatpak (`com.heroicgameslauncher.hgl`) and native/AppImage installs across:
//! - `legendary` (Epic Games)
//! - `gog` (GOG)
//! - `nile` (Amazon Games)
//! - `sideload` (Sideloaded Windows games)
//!
//! Never modifies Steam `LaunchOptions`; writes exclusively to Heroic's real key `"enviromentOptions"` (without
//! the second `n`) while preserving all existing keys and deduplicating `WINEDLLOVERRIDES`.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use dk::Error;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::launcher::{
    HEROIC, LauncherConfigRecord, LauncherTarget, is_non_windows_platform, is_safe_component,
    percent_decode, write_atomic_text,
};
use crate::{env, paths};

const FLATPAK_ID: &str = "com.heroicgameslauncher.hgl";
const ENV_KEY: &str = "enviromentOptions"; // Heroic's real historical spelling (missing 'n')
const WINEDLLOVERRIDES: &str = "WINEDLLOVERRIDES";
const AMDXC64_ENTRY: &str = "amdxc64=n,b";
const FSR_WATERMARK: &str = "FSR_WATERMARK";
const MLSR_WATERMARK: &str = "MLSR-WATERMARK";

static HEROIC_URI_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)heroic://launch[^\s"']*"#).unwrap());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeroicShortcut {
    pub app_name: String,
    pub runner: Option<String>,
    pub is_flatpak: bool,
}

/// Detect whether a Steam Non-Steam shortcut launches a Heroic game and extract `(appName, runner)`.
pub fn match_shortcut(exe: &str, launch_options: &str) -> Option<HeroicShortcut> {
    let exe_l = exe.to_lowercase();
    let opts_l = launch_options.to_lowercase();
    let is_flatpak =
        exe_l.contains(FLATPAK_ID) || opts_l.contains(FLATPAK_ID) && exe_l.contains("flatpak");
    let has_heroic_uri = exe_l.contains("heroic://launch") || opts_l.contains("heroic://launch");
    if !is_flatpak && !has_heroic_uri {
        return None;
    }
    let uri = HEROIC_URI_RE
        .find(launch_options)
        .or_else(|| HEROIC_URI_RE.find(exe))?
        .as_str();
    let (app_name, runner) = parse_launch_uri(uri)?;
    if !is_safe_component(&app_name) {
        return None;
    }
    Some(HeroicShortcut {
        app_name,
        runner,
        is_flatpak,
    })
}

/// Parse both current (`heroic://launch?appName=X&runner=Y`) and legacy (`heroic://launch/<runner>/<appName>` or
/// `heroic://launch/<appName>`) URIs, decoding percent-escapes and ignoring extra query parameters.
pub fn parse_launch_uri(uri: &str) -> Option<(String, Option<String>)> {
    let trimmed = uri.trim().trim_matches(|c| c == '"' || c == '\'');
    let lower = trimmed.to_ascii_lowercase();
    let rest = trimmed.get(lower.find("heroic://launch")? + "heroic://launch".len()..)?;
    if let Some(after_q) = rest.split_once('?').map(|(_, q)| q) {
        let (mut app_name, mut runner) = (None, None);
        for pair in after_q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let decoded = percent_decode(v);
            if k.eq_ignore_ascii_case("appName") && !decoded.is_empty() {
                app_name = Some(decoded);
            } else if k.eq_ignore_ascii_case("runner") && !decoded.is_empty() {
                runner = Some(decoded.to_ascii_lowercase());
            }
        }
        return app_name.map(|a| (a, runner));
    }
    let path_part = rest.split('#').next().unwrap_or(rest).trim_matches('/');
    if path_part.is_empty() {
        return None;
    }
    let segs: Vec<String> = path_part
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    match segs.as_slice() {
        [app] => Some((app.clone(), None)),
        [runner, app, ..] => Some((app.clone(), Some(runner.to_ascii_lowercase()))),
        _ => None,
    }
}

/// Resolve Heroic's config root using Flatpak-first or XDG-first preference.
pub fn config_root(is_flatpak: bool, home: &Path, xdg_config: Option<&Path>) -> Option<PathBuf> {
    let flatpak = home
        .join(".var")
        .join("app")
        .join(FLATPAK_ID)
        .join("config")
        .join("heroic");
    let native = xdg_config
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"))
        .join("heroic");
    let order = if is_flatpak {
        [flatpak, native]
    } else {
        [native, flatpak]
    };
    order.into_iter().find(|p| p.is_dir())
}

/// Resolve a Heroic shortcut into `(install_dir, LauncherTarget)`, skipping native Linux/macOS installs.
pub fn resolve_install(
    shortcut: &HeroicShortcut,
    home: &Path,
    xdg_config: Option<&Path>,
) -> Option<(String, LauncherTarget)> {
    let root = config_root(shortcut.is_flatpak, home, xdg_config)?;
    let runners: Vec<&str> = match shortcut.runner.as_deref() {
        Some("legendary") => vec!["legendary"],
        Some("gog") => vec!["gog"],
        Some("nile") => vec!["nile"],
        Some("sideload") => vec!["sideload"],
        Some(_) | None => vec!["legendary", "gog", "nile", "sideload"],
    };
    let native_cfg = xdg_config
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"));
    for runner in runners {
        let dir = match runner {
            "legendary" => resolve_legendary(&root, &native_cfg, &shortcut.app_name),
            "gog" => resolve_gog(&root, &shortcut.app_name),
            "nile" => resolve_nile(&root, &shortcut.app_name),
            "sideload" => resolve_sideload(&root, &shortcut.app_name),
            _ => None,
        };
        if let Some(dir) = dir
            && dir.is_dir()
        {
            let config_path = root
                .join("GamesConfig")
                .join(format!("{}.json", shortcut.app_name));
            return Some((
                paths::text(&dir),
                LauncherTarget::Heroic {
                    config_root: root,
                    app_name: shortcut.app_name.clone(),
                    config_path,
                },
            ));
        }
    }
    None
}

fn read_json(path: &Path) -> Option<Value> {
    let data = std::fs::read(path).ok()?;
    serde_json::from_slice(&data).ok()
}

fn resolve_legendary(root: &Path, xdg_cfg: &Path, app_name: &str) -> Option<PathBuf> {
    let candidates = [
        root.join("legendaryConfig")
            .join("legendary")
            .join("installed.json"),
        xdg_cfg.join("legendary").join("installed.json"),
    ];
    for file in candidates {
        let Some(Value::Object(map)) = read_json(&file) else {
            continue;
        };
        let Some(Value::Object(entry)) = map.get(app_name) else {
            continue;
        };
        if entry
            .get("platform")
            .and_then(Value::as_str)
            .is_some_and(is_non_windows_platform)
        {
            return None;
        }
        if let Some(path) = entry.get("install_path").and_then(Value::as_str)
            && !path.is_empty()
        {
            return Some(paths::path(path));
        }
    }
    None
}

fn resolve_gog(root: &Path, app_name: &str) -> Option<PathBuf> {
    let file = root.join("gog_store").join("installed.json");
    let Value::Object(map) = read_json(&file)? else {
        return None;
    };
    let items = map.get("installed")?.as_array()?;
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.get("appName").and_then(Value::as_str) != Some(app_name) {
            continue;
        }
        if obj
            .get("platform")
            .and_then(Value::as_str)
            .is_some_and(is_non_windows_platform)
        {
            return None;
        }
        if let Some(path) = obj.get("install_path").and_then(Value::as_str)
            && !path.is_empty()
        {
            return Some(paths::path(path));
        }
    }
    None
}

fn resolve_nile(root: &Path, app_name: &str) -> Option<PathBuf> {
    let file = root.join("nile_config").join("nile").join("installed.json");
    let Value::Array(items) = read_json(&file)? else {
        return None;
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let id = obj
            .get("id")
            .or_else(|| obj.get("appName"))
            .and_then(Value::as_str);
        if id != Some(app_name) {
            continue;
        }
        if obj
            .get("platform")
            .and_then(Value::as_str)
            .is_some_and(is_non_windows_platform)
        {
            return None;
        }
        let install = obj
            .get("path")
            .or_else(|| obj.get("install_path"))
            .and_then(Value::as_str);
        if let Some(path) = install
            && !path.is_empty()
        {
            return Some(paths::path(path));
        }
    }
    None
}

fn resolve_sideload(root: &Path, app_name: &str) -> Option<PathBuf> {
    let file = root.join("sideload_apps").join("library.json");
    let Value::Object(map) = read_json(&file)? else {
        return None;
    };
    let games = map.get("games")?.as_array()?;
    for item in games {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.get("app_name").and_then(Value::as_str) != Some(app_name) {
            continue;
        }
        let install = obj.get("install").and_then(Value::as_object);
        if install
            .and_then(|i| i.get("platform"))
            .and_then(Value::as_str)
            .is_some_and(is_non_windows_platform)
        {
            return None;
        }
        if let Some(exe) = install
            .and_then(|i| i.get("executable"))
            .and_then(Value::as_str)
            && !exe.is_empty()
        {
            let exe_path = paths::path(exe);
            if let Some(parent) = exe_path.parent()
                && parent.is_dir()
            {
                return Some(parent.to_path_buf());
            }
        }
        if let Some(folder) = obj.get("folder_name").and_then(Value::as_str)
            && !folder.is_empty()
        {
            return Some(paths::path(folder));
        }
    }
    None
}

/// Inspect `RADV_PERFTEST` in Heroic's effective `enviromentOptions`.
/// Heroic's per-game `enviromentOptions` replaces `defaultSettings.enviromentOptions` (does not merge), so global
/// defaults are consulted only when the per-game config does not define its own `enviromentOptions` array.
pub fn has_radv_cswave32(config_root: &Path, app_name: &str) -> bool {
    let game_cfg = config_root
        .join("GamesConfig")
        .join(format!("{app_name}.json"));
    if let Some(arr) =
        read_json(&game_cfg).and_then(|v| v.get(app_name)?.get(ENV_KEY)?.as_array().cloned())
    {
        return env_list_has_radv_cswave32(&arr);
    }
    let global_cfg = config_root.join("config.json");
    read_json(&global_cfg)
        .and_then(|v| v.get("defaultSettings")?.get(ENV_KEY)?.as_array().cloned())
        .is_some_and(|arr| env_list_has_radv_cswave32(&arr))
}

fn env_list_has_radv_cswave32(arr: &[Value]) -> bool {
    arr.iter().any(|entry| {
        let Some(obj) = entry.as_object() else {
            return false;
        };
        obj.get("key")
            .and_then(Value::as_str)
            .is_some_and(|k| k == "RADV_PERFTEST")
            && obj
                .get("value")
                .and_then(Value::as_str)
                .is_some_and(env::has_radv_cswave32_value)
    })
}

fn load_or_seed_config(
    config_root: &Path,
    app_name: &str,
    config_path: &Path,
) -> Result<(Map<String, Value>, bool), Error> {
    if config_path.exists() {
        let raw = std::fs::read(config_path)?;
        let value: Value = serde_json::from_slice(&raw).map_err(|e| {
            Error::refusal(format!(
                "Heroic config {} is not valid JSON ({e})",
                config_path.display()
            ))
        })?;
        let Value::Object(map) = value else {
            return Err(Error::refusal(format!(
                "Heroic config {} is not a JSON object",
                config_path.display()
            )));
        };
        return Ok((map, false));
    }
    let mut base_settings = Map::new();
    if let Some(Value::Object(global)) = read_json(&config_root.join("config.json"))
        && let Some(Value::Object(defaults)) = global.get("defaultSettings")
    {
        base_settings = defaults.clone();
    }
    base_settings
        .entry(ENV_KEY.to_owned())
        .or_insert_with(|| json!([]));
    let mut root = Map::new();
    root.insert(app_name.to_owned(), Value::Object(base_settings));
    root.insert("version".to_owned(), json!("v0"));
    root.insert("explicit".to_owned(), json!(true));
    Ok((root, true))
}

fn env_array_mut<'a>(
    root: &'a mut Map<String, Value>,
    app_name: &str,
) -> Result<&'a mut Vec<Value>, Error> {
    let game_obj = root
        .entry(app_name.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(game_map) = game_obj else {
        return Err(Error::refusal(format!(
            "Heroic config entry {app_name:?} is not an object"
        )));
    };
    let env_val = game_map
        .entry(ENV_KEY.to_owned())
        .or_insert_with(|| json!([]));
    let Value::Array(arr) = env_val else {
        return Err(Error::refusal(format!(
            "Heroic {ENV_KEY} for {app_name:?} is not an array"
        )));
    };
    Ok(arr)
}

fn split_dll_overrides(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn entry_has_amdxc64_nb(entry: &str) -> bool {
    let (dlls, mode) = entry.split_once('=').unwrap_or((entry, ""));
    mode.trim() == "n,b"
        && dlls
            .split(',')
            .any(|d| d.trim().eq_ignore_ascii_case("amdxc64"))
}

fn strip_amdxc64_nb(value: &str) -> Vec<String> {
    let mut kept = Vec::new();
    for entry in split_dll_overrides(value) {
        let (dlls, sep, mode) = match entry.split_once('=') {
            Some((d, m)) => (d, "=", m),
            None => (entry.as_str(), "", ""),
        };
        if mode.trim() != "n,b" {
            kept.push(entry);
            continue;
        }
        let rest: Vec<&str> = dlls
            .split(',')
            .map(str::trim)
            .filter(|d| !d.is_empty() && !d.eq_ignore_ascii_case("amdxc64"))
            .collect();
        if !rest.is_empty() {
            kept.push(format!("{}{sep}{}", rest.join(","), mode.trim()));
        }
    }
    kept
}

/// Update (and deduplicate) the single `WINEDLLOVERRIDES` entry in `enviromentOptions`.
/// Returns `true` if we added `amdxc64=n,b`.
fn add_amdxc64_override(arr: &mut Vec<Value>) -> bool {
    let mut existing_vals = Vec::new();
    let mut first_idx = None;
    let mut idx = 0;
    while idx < arr.len() {
        let is_match = arr[idx]
            .as_object()
            .and_then(|o| o.get("key"))
            .and_then(Value::as_str)
            == Some(WINEDLLOVERRIDES);
        if is_match {
            if let Some(v) = arr[idx]
                .as_object()
                .and_then(|o| o.get("value"))
                .and_then(Value::as_str)
            {
                existing_vals.push(v.to_owned());
            }
            if first_idx.is_none() {
                first_idx = Some(idx);
                idx += 1;
            } else {
                arr.remove(idx);
            }
        } else {
            idx += 1;
        }
    }
    let mut merged: Vec<String> = Vec::new();
    for v in existing_vals {
        for part in split_dll_overrides(&v) {
            if !merged.contains(&part) {
                merged.push(part);
            }
        }
    }
    let already_present = merged.iter().any(|e| entry_has_amdxc64_nb(e));
    if !already_present {
        merged.push(AMDXC64_ENTRY.into());
    }
    let joined = merged.join(";");
    match first_idx {
        Some(i) => {
            if let Some(obj) = arr[i].as_object_mut() {
                obj.insert("value".into(), json!(joined));
            }
        }
        None => arr.push(json!({"key": WINEDLLOVERRIDES, "value": joined})),
    }
    !already_present
}

fn remove_amdxc64_override(arr: &mut Vec<Value>) {
    let mut idx = 0;
    while idx < arr.len() {
        let is_match = arr[idx]
            .as_object()
            .and_then(|o| o.get("key"))
            .and_then(Value::as_str)
            == Some(WINEDLLOVERRIDES);
        if !is_match {
            idx += 1;
            continue;
        }
        let val = arr[idx]
            .as_object()
            .and_then(|o| o.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let kept = strip_amdxc64_nb(&val);
        if kept.is_empty() {
            arr.remove(idx);
        } else {
            if let Some(obj) = arr[idx].as_object_mut() {
                obj.insert("value".into(), json!(kept.join(";")));
            }
            idx += 1;
        }
    }
}

fn set_env_entry(arr: &mut Vec<Value>, key: &str, value: &str) -> bool {
    let mut found = None;
    let mut idx = 0;
    while idx < arr.len() {
        let is_match = arr[idx]
            .as_object()
            .and_then(|o| o.get("key"))
            .and_then(Value::as_str)
            == Some(key);
        if is_match {
            if found.is_none() {
                found = Some(idx);
                idx += 1;
            } else {
                arr.remove(idx);
            }
        } else {
            idx += 1;
        }
    }
    match found {
        Some(i) => {
            let cur = arr[i]
                .as_object()
                .and_then(|o| o.get("value"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if cur == value {
                return false;
            }
            if let Some(obj) = arr[i].as_object_mut() {
                obj.insert("value".into(), json!(value));
            }
            true
        }
        None => {
            arr.push(json!({"key": key, "value": value}));
            true
        }
    }
}

fn remove_env_entry(arr: &mut Vec<Value>, key: &str) {
    arr.retain(|entry| {
        entry
            .as_object()
            .and_then(|o| o.get("key"))
            .and_then(Value::as_str)
            != Some(key)
    });
}

fn save_config(config_path: &Path, root: &Map<String, Value>) -> Result<(), Error> {
    let serialized = serde_json::to_string_pretty(root)
        .map_err(|e| Error::refusal(format!("could not serialize Heroic config ({e})")))?;
    write_atomic_text(config_path, &format!("{serialized}\n"))
}

pub fn apply_config(
    config_root: &Path,
    app_name: &str,
    config_path: &Path,
    existing: Option<&LauncherConfigRecord>,
    is_cyboman: bool,
    watermark: bool,
) -> Result<LauncherConfigRecord, Error> {
    let (mut root, created_now) = load_or_seed_config(config_root, app_name, config_path)?;
    let arr = env_array_mut(&mut root, app_name)?;

    let mut rec = LauncherConfigRecord {
        launcher: HEROIC.into(),
        config_path: paths::text(config_path),
        app_name: app_name.to_owned(),
        created_file: created_now || existing.is_some_and(|e| e.created_file),
        added_amdxc64: existing.is_some_and(|e| e.added_amdxc64),
        added_fsr_watermark: existing.is_some_and(|e| e.added_fsr_watermark),
        added_mlsr_watermark: existing.is_some_and(|e| e.added_mlsr_watermark),
        managed: true,
    };

    if is_cyboman {
        if rec.added_amdxc64 {
            remove_amdxc64_override(arr);
            rec.added_amdxc64 = false;
        }
        if rec.added_fsr_watermark {
            remove_env_entry(arr, FSR_WATERMARK);
            rec.added_fsr_watermark = false;
        }
        if watermark {
            if set_env_entry(arr, MLSR_WATERMARK, "1") {
                rec.added_mlsr_watermark = true;
            }
        } else if rec.added_mlsr_watermark {
            remove_env_entry(arr, MLSR_WATERMARK);
            rec.added_mlsr_watermark = false;
        }
    } else {
        if rec.added_mlsr_watermark {
            remove_env_entry(arr, MLSR_WATERMARK);
            rec.added_mlsr_watermark = false;
        }
        if add_amdxc64_override(arr) {
            rec.added_amdxc64 = true;
        }
        if watermark {
            if set_env_entry(arr, FSR_WATERMARK, "1") {
                rec.added_fsr_watermark = true;
            }
        } else if rec.added_fsr_watermark {
            remove_env_entry(arr, FSR_WATERMARK);
            rec.added_fsr_watermark = false;
        }
    }

    save_config(config_path, &root)?;
    Ok(rec)
}

pub fn set_watermark(
    record: &LauncherConfigRecord,
    is_cyboman: bool,
    on: bool,
) -> Result<LauncherConfigRecord, Error> {
    let config_path = paths::path(&record.config_path);
    if !config_path.exists() {
        return Ok(record.clone());
    }
    let raw = std::fs::read(&config_path)?;
    let Value::Object(mut root) = serde_json::from_slice(&raw)
        .map_err(|e| Error::refusal(format!("Heroic config is not valid JSON ({e})")))?
    else {
        return Err(Error::refusal("Heroic config is not a JSON object"));
    };
    let arr = env_array_mut(&mut root, &record.app_name)?;
    let mut updated = record.clone();
    if is_cyboman {
        if on {
            if set_env_entry(arr, MLSR_WATERMARK, "1") {
                updated.added_mlsr_watermark = true;
            }
        } else if updated.added_mlsr_watermark {
            remove_env_entry(arr, MLSR_WATERMARK);
            updated.added_mlsr_watermark = false;
        }
    } else if on {
        if set_env_entry(arr, FSR_WATERMARK, "1") {
            updated.added_fsr_watermark = true;
        }
    } else if updated.added_fsr_watermark {
        remove_env_entry(arr, FSR_WATERMARK);
        updated.added_fsr_watermark = false;
    }
    save_config(&config_path, &root)?;
    Ok(updated)
}

/// Remove ONLY the exact tokens/entries we recorded adding. Never deletes the file so user edits made later
/// in Heroic are never lost.
pub fn rollback_config(record: &LauncherConfigRecord) -> Result<(), Error> {
    let config_path = paths::path(&record.config_path);
    if !config_path.exists() {
        return Ok(());
    }
    let raw = std::fs::read(&config_path)?;
    let Value::Object(mut root) = serde_json::from_slice(&raw)
        .map_err(|e| Error::refusal(format!("Heroic config is not valid JSON ({e})")))?
    else {
        return Err(Error::refusal("Heroic config is not a JSON object"));
    };
    let arr = env_array_mut(&mut root, &record.app_name)?;
    if record.added_amdxc64 {
        remove_amdxc64_override(arr);
    }
    if record.added_fsr_watermark {
        remove_env_entry(arr, FSR_WATERMARK);
    }
    if record.added_mlsr_watermark {
        remove_env_entry(arr, MLSR_WATERMARK);
    }
    save_config(&config_path, &root)
}

pub fn has_amdxc64_override(record: &LauncherConfigRecord) -> bool {
    let config_path = paths::path(&record.config_path);
    read_json(&config_path)
        .and_then(|v| v.get(&record.app_name)?.get(ENV_KEY)?.as_array().cloned())
        .is_some_and(|arr| {
            arr.iter().any(|entry| {
                let Some(obj) = entry.as_object() else {
                    return false;
                };
                obj.get("key").and_then(Value::as_str) == Some(WINEDLLOVERRIDES)
                    && obj.get("value").and_then(Value::as_str).is_some_and(|v| {
                        split_dll_overrides(v)
                            .iter()
                            .any(|e| entry_has_amdxc64_nb(e))
                    })
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tests::TempDir;

    #[test]
    fn parses_flatpak_and_native_shortcuts_and_uris() {
        let s1 = match_shortcut(
            "/usr/bin/flatpak",
            r#"run com.heroicgameslauncher.hgl --no-gui "heroic://launch?runner=gog&appName=12345&arg=--skip""#,
        )
        .unwrap();
        assert_eq!(s1.app_name, "12345");
        assert_eq!(s1.runner.as_deref(), Some("gog"));
        assert!(s1.is_flatpak);

        let s2 = match_shortcut(
            "/var/lib/flatpak/exports/bin/com.heroicgameslauncher.hgl",
            "heroic://launch?appName=My%20App&runner=legendary",
        )
        .unwrap();
        assert_eq!(s2.app_name, "My App");
        assert_eq!(s2.runner.as_deref(), Some("legendary"));
        assert!(s2.is_flatpak);

        let s3 = match_shortcut(
            "/home/deck/Applications/Heroic.AppImage",
            "heroic://launch/nile/amzn-uuid-1",
        )
        .unwrap();
        assert_eq!(s3.app_name, "amzn-uuid-1");
        assert_eq!(s3.runner.as_deref(), Some("nile"));
        assert!(!s3.is_flatpak);

        let s4 = match_shortcut("/opt/heroic/heroic", "heroic://launch/only-app-name").unwrap();
        assert_eq!(s4.app_name, "only-app-name");
        assert_eq!(s4.runner, None);
        assert!(match_shortcut("/home/deck/Games/Game.exe", "").is_none());
    }

    #[test]
    fn resolves_all_four_runners_and_skips_linux() {
        let dir = TempDir::new();
        let home = dir.join("home");
        let root = home.join(".var/app/com.heroicgameslauncher.hgl/config/heroic");
        let make_dir = |rel: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let epic = make_dir("epic");
        let gog = make_dir("gog");
        let nile = make_dir("nile");
        let side = make_dir("side");
        let side_exe = side.join("Game.exe");
        std::fs::write(&side_exe, b"x").unwrap();
        let linux_game = make_dir("linux");

        std::fs::create_dir_all(root.join("legendaryConfig/legendary")).unwrap();
        std::fs::write(
            root.join("legendaryConfig/legendary/installed.json"),
            serde_json::to_vec(&json!({
                "EpicApp": { "install_path": epic, "platform": "Windows" },
                "LinuxEpic": { "install_path": linux_game, "platform": "Linux" }
            }))
            .unwrap(),
        )
        .unwrap();

        std::fs::create_dir_all(root.join("gog_store")).unwrap();
        std::fs::write(
            root.join("gog_store/installed.json"),
            serde_json::to_vec(&json!({
                "installed": [
                    { "appName": "GogApp", "install_path": gog, "platform": "windows" },
                    { "appName": "GogLin", "install_path": linux_game, "platform": "linux" }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        std::fs::create_dir_all(root.join("nile_config/nile")).unwrap();
        std::fs::write(
            root.join("nile_config/nile/installed.json"),
            serde_json::to_vec(&json!([
                { "id": "nile-1", "path": nile }
            ]))
            .unwrap(),
        )
        .unwrap();

        std::fs::create_dir_all(root.join("sideload_apps")).unwrap();
        std::fs::write(
            root.join("sideload_apps/library.json"),
            serde_json::to_vec(&json!({
                "games": [
                    { "app_name": "Side1", "install": { "executable": side_exe, "platform": "windows" } },
                    { "app_name": "SideMac", "install": { "executable": side_exe, "platform": "Mac" } }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let check = |app: &str, runner: Option<&str>| {
            resolve_install(
                &HeroicShortcut {
                    app_name: app.into(),
                    runner: runner.map(str::to_owned),
                    is_flatpak: true,
                },
                &home,
                None,
            )
            .map(|(p, _)| PathBuf::from(p))
        };
        assert_eq!(check("EpicApp", Some("legendary")), Some(epic));
        assert_eq!(check("LinuxEpic", Some("legendary")), None);
        assert_eq!(check("GogApp", Some("gog")), Some(gog));
        assert_eq!(check("GogLin", Some("gog")), None);
        assert_eq!(check("nile-1", None), Some(nile));
        assert_eq!(check("Side1", Some("sideload")), Some(side));
        assert_eq!(check("SideMac", Some("sideload")), None);
    }

    #[test]
    fn seeds_deduplicates_switches_rolls_back_and_checks_radv() {
        let dir = TempDir::new();
        let root = dir.join("heroic");
        std::fs::create_dir_all(root.join("GamesConfig")).unwrap();
        std::fs::write(
            root.join("config.json"),
            serde_json::to_vec(&json!({
                "defaultSettings": {
                    "wineVersion": { "name": "GE-Proton" },
                    "winePrefix": "/home/deck/Games/Heroic/Prefixes/default",
                    "enviromentOptions": [
                        { "key": "RADV_PERFTEST", "value": "gpl,cswave32" }
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(has_radv_cswave32(&root, "NewGame"));

        let cfg = root.join("GamesConfig/NewGame.json");
        let rec = apply_config(&root, "NewGame", &cfg, None, false, true).unwrap();
        assert!(rec.created_file && rec.added_amdxc64 && rec.added_fsr_watermark);
        assert!(has_amdxc64_override(&rec));
        let v: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
        assert_eq!(v["version"], "v0");
        assert_eq!(v["explicit"], true);
        assert_eq!(v["NewGame"]["wineVersion"]["name"], "GE-Proton");
        assert_eq!(
            v["NewGame"]["winePrefix"],
            "/home/deck/Games/Heroic/Prefixes/default"
        );

        // Pre-existing duplicate WINEDLLOVERRIDES entries merge cleanly into one.
        let mut custom = v.clone();
        custom["NewGame"]["enviromentOptions"] = json!([
            { "key": "MANGOHUD", "value": "1" },
            { "key": "WINEDLLOVERRIDES", "value": "dxgi=n,b" },
            { "key": "WINEDLLOVERRIDES", "value": "version=n,b" }
        ]);
        std::fs::write(&cfg, serde_json::to_vec_pretty(&custom).unwrap()).unwrap();
        let rec = apply_config(&root, "NewGame", &cfg, None, false, false).unwrap();
        let v2: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
        let envs = v2["NewGame"]["enviromentOptions"].as_array().unwrap();
        assert_eq!(
            envs.iter()
                .filter(|e| e["key"] == "WINEDLLOVERRIDES")
                .count(),
            1
        );
        assert_eq!(
            envs.iter()
                .find(|e| e["key"] == "WINEDLLOVERRIDES")
                .unwrap()["value"],
            "dxgi=n,b;version=n,b;amdxc64=n,b"
        );

        // Switch to Cyboman with watermark: strips amdxc64=n,b, adds MLSR-WATERMARK=1.
        let rec = apply_config(&root, "NewGame", &cfg, Some(&rec), true, true).unwrap();
        assert!(!rec.added_amdxc64 && rec.added_mlsr_watermark);
        assert!(!has_amdxc64_override(&rec));

        // Per-game enviromentOptions replaces global defaultSettings: no false-positive cswave32 warning.
        assert!(!has_radv_cswave32(&root, "NewGame"));

        // Rollback preserves MANGOHUD and dxgi=n,b;version=n,b.
        rollback_config(&rec).unwrap();
        let v3: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
        let envs = v3["NewGame"]["enviromentOptions"].as_array().unwrap();
        assert!(envs.iter().any(|e| e["key"] == "MANGOHUD"));
        assert!(!envs.iter().any(|e| e["key"] == "MLSR-WATERMARK"));
        assert_eq!(
            envs.iter()
                .find(|e| e["key"] == "WINEDLLOVERRIDES")
                .unwrap()["value"],
            "dxgi=n,b;version=n,b"
        );
    }
}
