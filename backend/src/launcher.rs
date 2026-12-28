// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 XenoSlug

//! Shared types and safety helpers for external launchers (currently Heroic Games Launcher).

use std::path::{Path, PathBuf};

use dk::Error;
use dk::fs::{Content, WriteOptions};
use serde_json::{Value, json};

use crate::{heroic, paths};

pub const HEROIC: &str = "heroic";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherKind {
    Heroic,
}

impl LauncherKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Heroic => HEROIC,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Heroic => "Heroic",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            HEROIC => Some(Self::Heroic),
            _ => None,
        }
    }
}

/// Internal target metadata attached to a scanned external-launcher game so backend mutations route to the
/// launcher's own config file rather than Steam's `LaunchOptions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LauncherTarget {
    Heroic {
        config_root: PathBuf,
        app_name: String,
        config_path: PathBuf,
    },
}

impl LauncherTarget {
    pub fn kind(&self) -> LauncherKind {
        match self {
            Self::Heroic { .. } => LauncherKind::Heroic,
        }
    }

    pub fn config_path(&self) -> &Path {
        match self {
            Self::Heroic { config_path, .. } => config_path,
        }
    }
}

/// Persisted record in `manifest.json` describing only the exact launcher config keys/tokens the plugin added.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LauncherConfigRecord {
    pub launcher: String,
    pub config_path: String,
    pub app_name: String,
    pub created_file: bool,
    pub added_amdxc64: bool,
    pub added_fsr_watermark: bool,
    pub added_mlsr_watermark: bool,
    pub managed: bool,
}

impl LauncherConfigRecord {
    pub fn kind(&self) -> Option<LauncherKind> {
        LauncherKind::from_str(&self.launcher)
    }

    pub fn read(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let launcher = obj.get("launcher")?.as_str()?.to_owned();
        LauncherKind::from_str(&launcher)?;
        let config_path = obj.get("config_path")?.as_str()?.to_owned();
        let app_name = obj
            .get("app_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Some(Self {
            launcher,
            config_path,
            app_name,
            created_file: obj
                .get("created_file")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            added_amdxc64: obj
                .get("added_amdxc64")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            added_fsr_watermark: obj
                .get("added_fsr_watermark")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            added_mlsr_watermark: obj
                .get("added_mlsr_watermark")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            managed: obj.get("managed").and_then(Value::as_bool).unwrap_or(true),
        })
    }

    pub fn write(&self) -> Value {
        json!({
            "launcher": self.launcher,
            "config_path": self.config_path,
            "app_name": self.app_name,
            "created_file": self.created_file,
            "added_amdxc64": self.added_amdxc64,
            "added_fsr_watermark": self.added_fsr_watermark,
            "added_mlsr_watermark": self.added_mlsr_watermark,
            "managed": self.managed,
        })
    }

    pub fn has_watermark(&self) -> bool {
        self.added_fsr_watermark || self.added_mlsr_watermark
    }
}

pub fn write_atomic_text(path: &Path, content: &str) -> Result<(), Error> {
    let parent = path.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(parent)?;
    let real_parent =
        dk::fs::realpath(&std::path::absolute(parent).unwrap_or_else(|_| parent.to_owned()));
    let dst = real_parent.join(path.file_name().unwrap_or_default());
    let opts = WriteOptions {
        mode: None,
        no_links: Some(true),
        strict_sync: false,
        folder_mode: None,
        owner: None,
        commit: None,
    };
    dk::fs::write_atomic(&dst, Content::Bytes(content.as_bytes()), &opts)?;
    Ok(())
}

/// Apply env vars / DLL overrides for `variant` to the external launcher config.
/// Returns `(updated_record, optional_non_blocking_warning)`.
pub fn apply_for_variant(
    target: &LauncherTarget,
    existing: Option<&LauncherConfigRecord>,
    is_cyboman: bool,
    manage: bool,
    watermark: bool,
) -> Result<(LauncherConfigRecord, Option<String>), Error> {
    let warning = is_gui_running(target.kind()).then(|| {
        format!(
            "{} appears to be running; close it if changes are overwritten on exit.",
            target.kind().display_name()
        )
    });
    let record = if !manage {
        if let Some(prev) = existing {
            rollback(prev)?;
        }
        LauncherConfigRecord {
            launcher: target.kind().as_str().to_owned(),
            config_path: paths::text(target.config_path()),
            app_name: match target {
                LauncherTarget::Heroic { app_name, .. } => app_name.clone(),
            },
            managed: false,
            ..LauncherConfigRecord::default()
        }
    } else {
        match target {
            LauncherTarget::Heroic {
                config_root,
                app_name,
                config_path,
            } => heroic::apply_config(
                config_root,
                app_name,
                config_path,
                existing,
                is_cyboman,
                watermark,
            )?,
        }
    };
    Ok((record, warning))
}

/// Toggle only the watermark flag in the launcher config for an enabled external game.
pub fn set_watermark(
    record: &LauncherConfigRecord,
    is_cyboman: bool,
    on: bool,
) -> Result<(LauncherConfigRecord, Option<String>), Error> {
    let warning = record.kind().filter(|k| is_gui_running(*k)).map(|k| {
        format!(
            "{} appears to be running; close it if changes are overwritten on exit.",
            k.display_name()
        )
    });
    let updated = match record.kind() {
        Some(LauncherKind::Heroic) => heroic::set_watermark(record, is_cyboman, on)?,
        None => return Ok((record.clone(), warning)),
    };
    Ok((updated, warning))
}

/// Remove/restore ONLY the exact launcher config keys/tokens the plugin recorded adding.
pub fn rollback(record: &LauncherConfigRecord) -> Result<(), Error> {
    if !record.added_amdxc64 && !record.added_fsr_watermark && !record.added_mlsr_watermark {
        return Ok(());
    }
    match record.kind() {
        Some(LauncherKind::Heroic) => heroic::rollback_config(record),
        None => Ok(()),
    }
}

/// Whether `amdxc64=n,b` is currently present in the external launcher's config file.
pub fn has_amdxc64_override(record: &LauncherConfigRecord) -> bool {
    match record.kind() {
        Some(LauncherKind::Heroic) => heroic::has_amdxc64_override(record),
        None => false,
    }
}

/// Simple percent-decoding for `heroic://` URIs.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    paths::decode(&out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Safe single path component check (prevents `..` or separators in filenames derived from URI).
pub fn is_safe_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// Check `/proc/*/cmdline` on Linux for an open Heroic desktop GUI process.
#[cfg(target_os = "linux")]
pub fn is_gui_running(kind: LauncherKind) -> bool {
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        return false;
    };
    let my_pid = std::process::id().to_string();
    for entry in proc_dir.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str() else { continue };
        if pid == my_pid || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        if cmdline_is_launcher(&raw, kind) {
            return true;
        }
    }
    false
}

#[cfg(not(target_os = "linux"))]
pub fn is_gui_running(_kind: LauncherKind) -> bool {
    false
}

#[cfg(any(target_os = "linux", test))]
fn cmdline_is_launcher(raw: &[u8], kind: LauncherKind) -> bool {
    let parts: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_lowercase())
        .collect();
    let Some(argv0) = parts.first() else {
        return false;
    };
    let base = argv0.rsplit('/').next().unwrap_or(argv0);
    match kind {
        LauncherKind::Heroic => {
            matches!(
                base,
                "heroic" | "heroic-bin" | "com.heroicgameslauncher.hgl"
            ) || (parts.iter().any(|p| p == "com.heroicgameslauncher.hgl")
                && !parts.iter().any(|p| p.contains("heroic://")))
        }
    }
}

/// Skip non-Windows platforms (`linux`, `darwin`, `mac`, `macos`, `osx`).
pub fn is_non_windows_platform(platform: &str) -> bool {
    let p = platform.trim().to_ascii_lowercase();
    matches!(p.as_str(), "linux" | "darwin" | "mac" | "macos" | "osx")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decodes_and_checks_safe_components() {
        assert_eq!(percent_decode("My%20Game%2F1"), "My Game/1");
        assert!(is_safe_component("abc-123_def"));
        assert!(!is_safe_component(""));
        assert!(!is_safe_component(".."));
        assert!(!is_safe_component("a/b"));
        assert!(!is_safe_component("a\\b"));
    }

    #[test]
    fn detects_launcher_gui_cmdlines() {
        assert!(cmdline_is_launcher(
            b"/app/bin/heroic\0--no-sandbox\0",
            LauncherKind::Heroic
        ));
        assert!(!cmdline_is_launcher(
            b"flatpak\0run\0com.heroicgameslauncher.hgl\0heroic://launch?appName=X\0",
            LauncherKind::Heroic
        ));
    }
}
