// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 XenoSlug

//! Fetching, verifying, and caching Cyboman RDNA 2 FSR 4.1.2 Lite overrides
//! (`zgauthier2000/fsr4-shader-performance-overrides`).
//!
//! Fetches the latest GitHub Release metadata, selects the Steam Deck / RDNA 2 iGPU archive (`.7z` when
//! `7zz`/`7z`/`bsdtar` is available, otherwise falling back to `.zip` via pure-Rust `zip`/`flate2`, including
//! automatic runtime fallback if `.7z` extraction fails), extracts only the Steam Deck Lite variants
//! (`4.1.2l-exact`, `4.1.2l-lossy`), verifies archive and per-DLL SHA-256 checksums, and caches them locally.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use dk::Error;
use dk::fs::{Content, WriteOptions};
use dk::net::{self, Cancel, NetError, Redirects};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;

use crate::dll;

pub const REPO: &str = "zgauthier2000/fsr4-shader-performance-overrides";
pub const API_URL: &str =
    "https://api.github.com/repos/zgauthier2000/fsr4-shader-performance-overrides/releases/latest";
const RELEASE_BASE: &str =
    "https://github.com/zgauthier2000/fsr4-shader-performance-overrides/releases";
const API_HOSTS: &[&str] = &["api.github.com"];
const ASSET_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const REDIRECT_HOSTS: &[&str] = &[
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

pub const VARIANTS: [&str; 2] = ["4.1.2l-exact", "4.1.2l-lossy"];
const PRUNED_VARIANTS: [&str; 2] = ["exact", "lossy"];
pub const DLL_NAME: &str = "amd_fidelityfx_upscaler_dx12.dll";
pub const EXPECTED_PE_VERSION: &str = "4.1.1.2740";
const ASSET_PREFIX: &str = "fsr4.1.2-igpu-cyboman-rdna2-";
const MAX_ARCHIVE: usize = 250 * 1024 * 1024;
const MAX_EXTRACTED: u64 = 128 * 1024 * 1024;
const MAX_MEMBERS: usize = 512;
const META_FILE: &str = "meta.json";
const ARCHIVE_DEADLINE: Duration = Duration::from_secs(1800);
const API_DEADLINE: Duration = Duration::from_secs(20);
const SUMS_DEADLINE: Duration = Duration::from_secs(60);

static DIGEST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^sha256:([0-9a-fA-F]{64})$").unwrap());
static SUM_LINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9a-fA-F]{64})\s+\*?(.+?)\s*$").unwrap());

/// One validated GitHub release asset.
#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: usize,
    pub sha256: Option<String>,
}

/// Validated Cyboman latest release metadata.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    pub asset_7z: Option<Asset>,
    pub asset_zip: Option<Asset>,
    pub asset_sha256sums: Option<Asset>,
}

/// Local extractor tool discovered on `PATH`.
#[derive(Clone, Debug, PartialEq)]
pub enum ExtractorKind {
    SevenZip,
    Bsdtar,
}

impl ExtractorKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::SevenZip => "7z",
            Self::Bsdtar => "bsdtar",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Extractor {
    pub kind: ExtractorKind,
    pub path: PathBuf,
}

/// Per-variant metadata recorded in `meta.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VariantInfo {
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub pe_version: String,
}

/// Validated local cache state for Cyboman Lite variants.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CacheStatus {
    pub ready: bool,
    pub tag: String,
    pub extracted_from: String,
    pub variants: HashMap<String, VariantInfo>,
}

fn parse_sha256sums(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some(caps) = SUM_LINE_RE.captures(line.trim()) else {
            continue;
        };
        let rel = caps[2].replace('\\', "/");
        let rel = rel.strip_prefix("./").unwrap_or(&rel);
        out.insert(rel.to_owned(), caps[1].to_ascii_lowercase());
    }
    out
}

fn validate_asset(asset: &Value, tag: &str) -> Option<Asset> {
    let obj = asset.as_object()?;
    let name = obj.get("name")?.as_str()?;
    let url = obj.get("browser_download_url")?.as_str()?;
    let state = obj.get("state")?.as_str()?;
    let size = obj.get("size")?.as_u64()?;
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || state != "uploaded"
        || url != format!("{RELEASE_BASE}/download/{tag}/{name}")
        || size == 0
        || size > MAX_ARCHIVE as u64
    {
        return None;
    }
    let sha256 = match obj.get("digest") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let caps = DIGEST_RE.captures(s)?;
            Some(caps[1].to_ascii_lowercase())
        }
        Some(_) => return None,
    };
    Some(Asset {
        name: name.to_owned(),
        url: url.to_owned(),
        size: size as usize,
        sha256,
    })
}

fn parse_release(raw: &[u8]) -> Result<Release, Error> {
    let data: Value = serde_json::from_slice(raw)
        .map_err(|_| Error::refusal("GitHub returned unreadable Cyboman release metadata."))?;
    let Some(obj) = data.as_object() else {
        return Err(Error::refusal(
            "GitHub returned unreadable Cyboman release metadata.",
        ));
    };
    let tag = obj.get("tag_name").and_then(Value::as_str).unwrap_or("");
    if tag.is_empty() || tag.contains('/') || tag.contains('\\') || tag.contains("..") {
        return Err(Error::refusal(
            "GitHub returned no valid Cyboman release tag.",
        ));
    }
    if obj.get("draft").and_then(Value::as_bool) != Some(false)
        || obj.get("prerelease").and_then(Value::as_bool) != Some(false)
    {
        return Err(Error::refusal(
            "Only published stable Cyboman releases are supported.",
        ));
    }
    if obj.get("html_url").and_then(Value::as_str) != Some(&format!("{RELEASE_BASE}/tag/{tag}")) {
        return Err(Error::refusal(
            "Release metadata does not belong to the Cyboman repository.",
        ));
    }
    let Some(assets) = obj.get("assets").and_then(Value::as_array) else {
        return Err(Error::refusal(
            "GitHub returned unreadable Cyboman release assets.",
        ));
    };

    let (mut found_7z, mut found_zip, mut found_sums) = (vec![], vec![], vec![]);
    for asset in assets {
        let Some(name) = asset.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name.starts_with(ASSET_PREFIX) && name.ends_with(".7z") {
            found_7z.push(asset);
        } else if name.starts_with(ASSET_PREFIX) && name.ends_with(".zip") {
            found_zip.push(asset);
        } else if name == "SHA256SUMS" {
            found_sums.push(asset);
        }
    }
    let pick_one = |list: Vec<&Value>| -> Option<Asset> {
        (list.len() == 1)
            .then(|| validate_asset(list[0], tag))
            .flatten()
    };
    let asset_7z = pick_one(found_7z);
    let asset_zip = pick_one(found_zip);
    let asset_sha256sums = pick_one(found_sums);
    if asset_7z.is_none() && asset_zip.is_none() {
        return Err(Error::refusal(
            "The latest Cyboman release has no RDNA 2 iGPU archive yet.",
        ));
    }
    Ok(Release {
        tag: tag.to_owned(),
        asset_7z,
        asset_zip,
        asset_sha256sums,
    })
}

/// Fetch and validate latest Cyboman RDNA 2 release metadata from GitHub.
pub async fn check_release(cancel: Option<&Cancel>) -> Result<Release, Error> {
    let options = net::Options {
        hosts: Some(API_HOSTS),
        redirects: Redirects::Never,
        headers: vec![
            ("Accept".into(), "application/vnd.github+json".into()),
            ("X-GitHub-Api-Version".into(), "2022-11-28".into()),
        ],
        deadline: API_DEADLINE,
        cancel: cancel.cloned(),
        limit: 1 << 20,
        range: None,
    };
    let raw = net::get(API_URL, None, &options)
        .await
        .map_err(|e: NetError| match e.status {
            Some(404) => Error::refusal("No published Cyboman release was found on GitHub."),
            Some(403 | 429) => {
                Error::refusal("GitHub's API rate limit was reached. Try again later.")
            }
            _ => Error::refusal(format!(
                "GitHub could not check Cyboman releases ({}).",
                e.message
            )),
        })?;
    parse_release(&raw)
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Return a `.7z`-capable extractor on `PATH` (`7zz`, `7z`, or `bsdtar`), if present.
pub fn available_7z_extractor() -> Option<Extractor> {
    for name in ["7zz", "7z"] {
        if let Some(path) = find_on_path(name) {
            return Some(Extractor {
                kind: ExtractorKind::SevenZip,
                path,
            });
        }
    }
    find_on_path("bsdtar").map(|path| Extractor {
        kind: ExtractorKind::Bsdtar,
        path,
    })
}

fn safe_member_parts(raw_name: &str) -> Result<(String, Vec<String>), Error> {
    if raw_name.is_empty()
        || raw_name.len() > 1024
        || raw_name.contains('\\')
        || raw_name.contains(':')
        || raw_name.starts_with('/')
        || raw_name.chars().any(|c| c.is_control())
    {
        return Err(Error::refusal("archive contains an unsafe entry path"));
    }
    let trimmed = raw_name.trim_end_matches('/');
    let parts: Vec<String> = trimmed.split('/').map(str::to_owned).collect();
    if parts.iter().any(|p| p.is_empty() || p == "." || p == "..") {
        return Err(Error::refusal("archive contains an unsafe entry path"));
    }
    Ok((trimmed.to_owned(), parts))
}

fn match_variant_members(names: &[String]) -> Result<HashMap<String, String>, Error> {
    let mut matches: HashMap<&str, Vec<String>> = VARIANTS.iter().map(|v| (*v, vec![])).collect();
    for raw_name in names {
        if raw_name.ends_with('/') {
            let _ = safe_member_parts(raw_name)?;
            continue;
        }
        let (norm, parts) = safe_member_parts(raw_name)?;
        if parts.len() >= 2
            && parts[parts.len() - 1].eq_ignore_ascii_case(DLL_NAME)
            && let Some(key) = VARIANTS
                .iter()
                .find(|v| parts[parts.len() - 2].eq_ignore_ascii_case(v))
        {
            matches.get_mut(key).expect("variant key").push(norm);
        }
    }
    let mut selected = HashMap::new();
    for variant in VARIANTS {
        let hits = &matches[variant];
        if hits.len() > 1 {
            return Err(Error::refusal(format!(
                "archive has ambiguous entries for variant {variant}"
            )));
        }
        let Some(hit) = hits.first() else {
            return Err(Error::refusal(format!(
                "archive is missing {variant}/{DLL_NAME}"
            )));
        };
        selected.insert(variant.to_owned(), hit.clone());
    }
    Ok(selected)
}

fn expected_variant_hash<'a>(
    sums: &'a HashMap<String, String>,
    variant: &str,
    member_path: &str,
) -> Option<&'a str> {
    if sums.is_empty() {
        return None;
    }
    if let Some(h) = sums.get(member_path) {
        return Some(h);
    }
    let igpu_key = format!("igpu-rdna2/{variant}/{DLL_NAME}");
    sums.get(&igpu_key).map(String::as_str)
}

fn resolve_archive_sha256(asset: &Asset, sums: &HashMap<String, String>) -> Result<String, Error> {
    let api_sha = asset.sha256.as_deref();
    let sums_sha = sums.get(&asset.name).map(String::as_str);
    if let (Some(a), Some(b)) = (api_sha, sums_sha)
        && a != b
    {
        return Err(Error::refusal(format!(
            "checksum mismatch between GitHub metadata and SHA256SUMS for {}",
            asset.name
        )));
    }
    api_sha.or(sums_sha).map(str::to_owned).ok_or_else(|| {
        Error::refusal(format!(
            "no trusted SHA-256 digest is available for {}",
            asset.name
        ))
    })
}

fn prune_stale_variants(cache_dir: &Path) {
    for stale in PRUNED_VARIANTS {
        let path = cache_dir.join(stale);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || meta.is_file() {
            let _ = std::fs::remove_file(&path);
        } else if meta.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Remove interrupted `.cyboman-*` staging directories and temp archives left behind by a crash or kill.
pub fn sweep_temp(cache_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(".cyboman-") {
            continue;
        }
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

struct StageGuard(PathBuf);

impl Drop for StageGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_stage_dir(cache_dir: &Path, prefix: &str) -> Result<StageGuard, Error> {
    std::fs::create_dir_all(cache_dir)?;
    let path = cache_dir.join(format!("{prefix}{}", dk::fs::token(6)));
    std::fs::create_dir(&path)?;
    Ok(StageGuard(path))
}

fn publish_staged(
    cache_dir: &Path,
    staged: &HashMap<String, (PathBuf, u64, String)>,
    tag: &str,
    extracted_from: &str,
    asset_name: &str,
    asset_sha256: &str,
) -> Result<(), Error> {
    let options = WriteOptions {
        mode: Some(0o644),
        no_links: Some(true),
        ..Default::default()
    };
    let mut variants_meta = serde_json::Map::new();
    for variant in VARIANTS {
        let (src_path, size, digest) = &staged[variant];
        let dest = variant_path(cache_dir, variant)?;
        let mut src = File::open(src_path)?;
        dk::fs::write_atomic(&dest, Content::Reader(&mut src), &options)?;
        let pe = dll::read_pe_version(&dest).unwrap_or_default();
        variants_meta.insert(
            variant.to_owned(),
            json!({
                "sha256": digest,
                "size": size,
                "pe_version": pe,
            }),
        );
    }
    let meta = json!({
        "release_tag": tag,
        "extracted_from": extracted_from,
        "asset_name": asset_name,
        "asset_sha256": asset_sha256,
        "variants": variants_meta,
    });
    dk::fs::write_json(&cache_dir.join(META_FILE), &meta, &Default::default())?;
    prune_stale_variants(cache_dir);
    Ok(())
}

fn safe_regular_in_stage(stage: &Path, rel_path: &str) -> Result<(PathBuf, u64, String), Error> {
    let parts: Vec<&str> = rel_path.split('/').collect();
    let mut cur = stage.to_owned();
    for part in &parts[..parts.len() - 1] {
        cur = cur.join(part);
        let meta = std::fs::symlink_metadata(&cur)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(Error::refusal(
                "extracted archive contains a non-directory or symlink",
            ));
        }
    }
    let target = cur.join(parts[parts.len() - 1]);
    let meta = std::fs::symlink_metadata(&target)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Error::refusal("extracted DLL is not a regular file"));
    }
    let size = meta.len();
    if size == 0 || size > MAX_EXTRACTED {
        return Err(Error::refusal("extracted DLL size is out of bounds"));
    }
    let sha = dk::fs::sha256_file(&target)?;
    Ok((target, size, sha))
}

fn parse_7z_slt(output: &str) -> Result<Vec<(String, bool, bool, bool)>, Error> {
    let Some(sep) = output.find("----------") else {
        return Err(Error::refusal("unreadable 7z archive listing"));
    };
    let body = &output[sep..];
    let mut entries = Vec::new();
    let mut cur: HashMap<String, String> = HashMap::new();
    for line in body.lines().chain(std::iter::once("")) {
        let stripped = line.trim();
        if stripped.is_empty() {
            if let Some(path) = cur.remove("Path") {
                let attrs = cur.get("Attributes").map_or("", String::as_str);
                let mode = cur.get("Mode").map_or("", String::as_str);
                let kind = cur.get("Type").map_or("", String::as_str);
                let is_dir = cur.get("Folder").is_some_and(|v| v == "+") || attrs.contains('D');
                let is_link =
                    mode.starts_with('l') || attrs.contains('L') || kind.contains("Symbolic Link");
                let encrypted = cur.get("Encrypted").is_some_and(|v| v == "+");
                entries.push((path, is_dir, is_link, encrypted));
            }
            cur.clear();
            continue;
        }
        if let Some((k, v)) = line.split_once(" = ") {
            cur.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    Ok(entries)
}

fn run_with_timeout(
    mut cmd: Command,
    timeout: Duration,
    cancel: &Cancel,
) -> Result<std::process::Output, Error> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| Error::refusal(e.to_string()))?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stdout_pipe.take() {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = stderr_pipe.take() {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let start = Instant::now();
    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::refusal("cancelled"));
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::refusal("extractor timed out"));
        }
        match child.try_wait()? {
            Some(status) => break status,
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "matches extraction contract with checksum and cancellation"
)]
fn extract_7z_variants(
    archive_path: &Path,
    extractor: &Extractor,
    cache_dir: &Path,
    sums: &HashMap<String, String>,
    tag: &str,
    asset_name: &str,
    asset_sha256: &str,
    cancel: &Cancel,
) -> Result<(), Error> {
    if cancel.is_cancelled() {
        return Err(Error::refusal("cancelled"));
    }
    let selected = match extractor.kind {
        ExtractorKind::SevenZip => {
            let mut cmd = Command::new(&extractor.path);
            cmd.arg("l").arg("-slt").arg(archive_path);
            let listed = run_with_timeout(cmd, Duration::from_secs(60), cancel)?;
            if !listed.status.success() {
                return Err(Error::refusal("7z could not list the Cyboman archive"));
            }
            let stdout = String::from_utf8_lossy(&listed.stdout);
            let entries = parse_7z_slt(&stdout)?;
            if entries.is_empty() || entries.len() > MAX_MEMBERS {
                return Err(Error::refusal(
                    "7z archive is empty or has too many entries",
                ));
            }
            let mut names = Vec::new();
            for (path, is_dir, is_link, encrypted) in entries {
                if is_link || encrypted {
                    return Err(Error::refusal(
                        "7z archive contains symlinks or encrypted entries",
                    ));
                }
                let _ = safe_member_parts(&path)?;
                if !is_dir {
                    names.push(path);
                }
            }
            match_variant_members(&names)?
        }
        ExtractorKind::Bsdtar => {
            let mut cmd = Command::new(&extractor.path);
            cmd.arg("-tf").arg(archive_path);
            let listed = run_with_timeout(cmd, Duration::from_secs(60), cancel)?;
            if !listed.status.success() {
                return Err(Error::refusal("bsdtar could not read the .7z archive"));
            }
            let names: Vec<String> = String::from_utf8_lossy(&listed.stdout)
                .lines()
                .map(|l| l.trim_end_matches('\r').to_owned())
                .filter(|l| !l.is_empty())
                .collect();
            if names.is_empty() || names.len() > MAX_MEMBERS {
                return Err(Error::refusal(
                    "7z archive is empty or has too many entries",
                ));
            }
            match_variant_members(&names)?
        }
    };

    if cancel.is_cancelled() {
        return Err(Error::refusal("cancelled"));
    }
    let stage = make_stage_dir(cache_dir, ".cyboman-7z-")?;
    let mut cmd = Command::new(&extractor.path);
    match extractor.kind {
        ExtractorKind::SevenZip => {
            let mut out_arg = std::ffi::OsString::from("-o");
            out_arg.push(&stage.0);
            cmd.arg("x")
                .arg("-y")
                .arg(out_arg)
                .arg(archive_path)
                .arg("--");
        }
        ExtractorKind::Bsdtar => {
            cmd.arg("-xf")
                .arg(archive_path)
                .arg("-C")
                .arg(&stage.0)
                .arg("--no-same-owner")
                .arg("--no-same-permissions")
                .arg("--");
        }
    }
    for variant in VARIANTS {
        cmd.arg(&selected[variant]);
    }
    let extracted = run_with_timeout(cmd, Duration::from_secs(180), cancel)?;
    if !extracted.status.success() {
        return Err(Error::refusal("7z extraction failed with non-zero status"));
    }

    let mut staged = HashMap::new();
    for variant in VARIANTS {
        let member_path = &selected[variant];
        let (path, size, got_sha) = safe_regular_in_stage(&stage.0, member_path)?;
        if let Some(want_sha) = expected_variant_hash(sums, variant, member_path)
            && got_sha != want_sha
        {
            return Err(Error::refusal(format!(
                "checksum mismatch for {variant}/{DLL_NAME}"
            )));
        }
        staged.insert(variant.to_owned(), (path, size, got_sha));
    }
    publish_staged(cache_dir, &staged, tag, "7z", asset_name, asset_sha256)
}

#[allow(
    clippy::too_many_arguments,
    reason = "matches extraction contract with checksum and cancellation"
)]
fn extract_zip_variants<R: Read + Seek>(
    reader: R,
    cache_dir: &Path,
    sums: &HashMap<String, String>,
    tag: &str,
    asset_name: &str,
    asset_sha256: &str,
    cancel: &Cancel,
) -> Result<(), Error> {
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| Error::refusal(format!("Cyboman ZIP extraction failed ({e})")))?;
    let count = archive.len();
    if count == 0 || count > MAX_MEMBERS {
        return Err(Error::refusal(
            "ZIP archive is empty or has too many entries",
        ));
    }

    let mut seen = HashSet::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut member_names = Vec::new();
    for idx in 0..count {
        let entry = archive
            .by_index_raw(idx)
            .map_err(|e| Error::refusal(format!("Cyboman ZIP extraction failed ({e})")))?;
        let raw_name = entry
            .name()
            .map_err(|e| Error::refusal(format!("Cyboman ZIP extraction failed ({e})")))?;
        if entry.name_raw() != raw_name.as_bytes() {
            return Err(Error::refusal("ZIP archive has mismatched filename"));
        }
        let (norm, _) = safe_member_parts(&raw_name)?;
        let folded = format!(
            "{}{}",
            norm.to_lowercase(),
            if entry.is_dir() { "/" } else { "" }
        );
        if !seen.insert(folded) {
            return Err(Error::refusal("ZIP archive has duplicate entries"));
        }
        if entry.is_dir() {
            continue;
        }
        if entry.encrypted() {
            return Err(Error::refusal("ZIP archive contains encrypted entries"));
        }
        if !matches!(
            entry.compression(),
            zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
        ) {
            return Err(Error::refusal(
                "ZIP archive uses an unsupported compression method",
            ));
        }
        if let Some(mode) = entry.unix_mode() {
            let file_type = mode & 0o170000;
            if file_type != 0 && file_type != 0o100000 {
                return Err(Error::refusal(
                    "ZIP archive contains a symlink or special file",
                ));
            }
        }
        let size = entry.size();
        if size == 0 || size > MAX_EXTRACTED {
            return Err(Error::refusal("ZIP entry size is out of bounds"));
        }
        member_names.push(norm.clone());
        by_name.insert(norm, idx);
    }

    let selected = match_variant_members(&member_names)?;
    let stage = make_stage_dir(cache_dir, ".cyboman-zip-")?;
    let mut staged = HashMap::new();
    for variant in VARIANTS {
        let member_path = &selected[variant];
        let idx = by_name[member_path];
        let mut src = archive
            .by_index(idx)
            .map_err(|e| Error::refusal(format!("Cyboman ZIP extraction failed ({e})")))?;
        let declared = src.size();
        let out_path = stage.0.join(format!("{variant}.dll"));
        let mut dst = File::create(&out_path)?;
        let mut hasher = sha2::Sha256::new();
        let mut buf = [0u8; 1 << 16];
        let mut total = 0u64;
        loop {
            if cancel.is_cancelled() {
                return Err(Error::refusal("cancelled"));
            }
            let n = src
                .read(&mut buf)
                .map_err(|e| Error::refusal(format!("Cyboman ZIP extraction failed ({e})")))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > declared {
                return Err(Error::refusal("ZIP entry exceeded declared size"));
            }
            hasher.update(&buf[..n]);
            dst.write_all(&buf[..n])?;
        }
        if total != declared {
            return Err(Error::refusal("ZIP entry was truncated"));
        }
        let got_sha = dk::fs::hex(&hasher.finalize());
        if let Some(want_sha) = expected_variant_hash(sums, variant, member_path)
            && got_sha != want_sha
        {
            return Err(Error::refusal(format!(
                "checksum mismatch for {variant}/{DLL_NAME}"
            )));
        }
        staged.insert(variant.to_owned(), (out_path, total, got_sha));
    }
    publish_staged(cache_dir, &staged, tag, "zip", asset_name, asset_sha256)
}

/// Path to a cached Cyboman Lite variant DLL inside `cache_dir`.
pub fn variant_path(cache_dir: &Path, variant: &str) -> Result<PathBuf, Error> {
    if !VARIANTS.contains(&variant) {
        return Err(Error::refusal(format!(
            "unknown Cyboman variant: {variant}"
        )));
    }
    Ok(cache_dir.join(variant).join(DLL_NAME))
}

/// Remove cached Cyboman Lite variant DLLs and metadata (leaves other backend caches untouched).
pub fn remove_cache(cache_dir: &Path) -> Result<(), Error> {
    for variant in VARIANTS {
        let dir = cache_dir.join(variant);
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    for name in [META_FILE.to_owned(), format!("{META_FILE}.last-good")] {
        let file = cache_dir.join(name);
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    sweep_temp(cache_dir);
    let _ = std::fs::remove_dir(cache_dir); // only succeeds when empty
    Ok(())
}

/// Validate cached Cyboman Lite variant DLLs against `meta.json`.
pub fn status(cache_dir: &Path) -> CacheStatus {
    let Ok(raw) = std::fs::read(cache_dir.join(META_FILE)) else {
        return CacheStatus::default();
    };
    let Ok(meta) = serde_json::from_slice::<Value>(&raw) else {
        return CacheStatus::default();
    };
    let Some(obj) = meta.as_object() else {
        return CacheStatus::default();
    };
    let tag = obj.get("release_tag").and_then(Value::as_str).unwrap_or("");
    let Some(variants_obj) = obj.get("variants").and_then(Value::as_object) else {
        return CacheStatus::default();
    };
    if tag.is_empty() {
        return CacheStatus::default();
    }
    let mut validated = HashMap::new();
    for variant in VARIANTS {
        let Some(info_val) = variants_obj.get(variant) else {
            return CacheStatus::default();
        };
        let Ok(info) = serde_json::from_value::<VariantInfo>(info_val.clone()) else {
            return CacheStatus::default();
        };
        let Ok(path) = variant_path(cache_dir, variant) else {
            return CacheStatus::default();
        };
        let Ok(file_meta) = std::fs::symlink_metadata(&path) else {
            return CacheStatus::default();
        };
        if file_meta.file_type().is_symlink() || file_meta.len() != info.size {
            return CacheStatus::default();
        }
        if dll::digest(&path).ok().as_deref() != Some(info.sha256.as_str()) {
            return CacheStatus::default();
        }
        validated.insert(variant.to_owned(), info);
    }
    CacheStatus {
        ready: true,
        tag: tag.to_owned(),
        extracted_from: obj
            .get("extracted_from")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        variants: validated,
    }
}

async fn download_zip(
    cache_dir: &Path,
    tag: &str,
    asset_zip: Option<&Asset>,
    sums: &HashMap<String, String>,
    cancel: &Cancel,
    progress: &dyn Fn(u64),
    on_stage: &dyn Fn(&str, u64),
) -> Result<(), Error> {
    let Some(asset) = asset_zip else {
        return Err(Error::refusal(
            "No Cyboman .zip fallback archive is available in this release.",
        ));
    };
    let zip_sha = resolve_archive_sha256(asset, sums)?;
    on_stage("downloading_zip", asset.size as u64);
    progress(0);
    let options = net::Options {
        hosts: Some(ASSET_HOSTS),
        redirects: Redirects::To(REDIRECT_HOSTS.iter().map(|s| (*s).to_owned()).collect()),
        headers: vec![],
        deadline: ARCHIVE_DEADLINE,
        cancel: Some(cancel.clone()),
        limit: asset.size,
        range: None,
    };
    let mut spooled = net::spool(
        &asset.url,
        cache_dir,
        Some(&zip_sha),
        &options,
        Some(progress),
    )
    .await
    .map_err(|e: NetError| match e.kind {
        net::MISMATCH => {
            Error::refusal("checksum mismatch: Cyboman ZIP archive did not match its SHA-256")
        }
        _ => Error::refusal(e.message),
    })?;
    on_stage("extracting_zip", asset.size as u64);
    let (cache_dir, sums, tag, asset_name, cancel) = (
        cache_dir.to_owned(),
        sums.clone(),
        tag.to_owned(),
        asset.name.clone(),
        cancel.clone(),
    );
    dk::blocking(move || {
        spooled.rewind()?;
        extract_zip_variants(
            spooled,
            &cache_dir,
            &sums,
            &tag,
            &asset_name,
            &zip_sha,
            &cancel,
        )
    })
    .await
}

/// Download, verify, and cache the Cyboman RDNA 2 Lite variants into `cache_dir`.
/// Prefers `.7z` when a local extractor is present, and automatically falls back to `.zip` if unavailable or on
/// non-cancelled, non-checksum `.7z` errors.
pub async fn fetch(
    cache_dir: &Path,
    release: Option<Release>,
    cancel: &Cancel,
    progress: &dyn Fn(u64),
    on_stage: &dyn Fn(&str, u64),
) -> Result<(), Error> {
    std::fs::create_dir_all(cache_dir)?;
    let release = match release {
        Some(r) => r,
        None => check_release(Some(cancel)).await?,
    };
    let mut sums = HashMap::new();
    if let Some(s_asset) = &release.asset_sha256sums {
        let options = net::Options {
            hosts: Some(ASSET_HOSTS),
            redirects: Redirects::To(REDIRECT_HOSTS.iter().map(|s| (*s).to_owned()).collect()),
            headers: vec![],
            deadline: SUMS_DEADLINE,
            cancel: Some(cancel.clone()),
            limit: s_asset.size,
            range: None,
        };
        let raw = net::get(&s_asset.url, s_asset.sha256.as_deref(), &options)
            .await
            .map_err(|e: NetError| {
                Error::refusal(format!(
                    "Cyboman SHA256SUMS could not be downloaded ({}).",
                    e.message
                ))
            })?;
        sums = parse_sha256sums(&String::from_utf8_lossy(&raw));
    }

    if let (Some(extractor), Some(asset_7z)) = (available_7z_extractor(), &release.asset_7z) {
        let sha_7z = resolve_archive_sha256(asset_7z, &sums)?;
        on_stage("downloading_7z", asset_7z.size as u64);
        progress(0);
        let options = net::Options {
            hosts: Some(ASSET_HOSTS),
            redirects: Redirects::To(REDIRECT_HOSTS.iter().map(|s| (*s).to_owned()).collect()),
            headers: vec![],
            deadline: ARCHIVE_DEADLINE,
            cancel: Some(cancel.clone()),
            limit: asset_7z.size,
            range: None,
        };
        let spooled = match net::spool(
            &asset_7z.url,
            cache_dir,
            Some(&sha_7z),
            &options,
            Some(progress),
        )
        .await
        {
            Ok(f) => f,
            Err(e) if e.kind == net::MISMATCH => {
                return Err(Error::refusal(
                    "checksum mismatch: Cyboman 7z archive did not match its SHA-256",
                ));
            }
            Err(e) if cancel.is_cancelled() || release.asset_zip.is_none() => {
                return Err(Error::refusal(e.message));
            }
            Err(_) => {
                return download_zip(
                    cache_dir,
                    &release.tag,
                    release.asset_zip.as_ref(),
                    &sums,
                    cancel,
                    progress,
                    on_stage,
                )
                .await;
            }
        };

        let tmp_7z = cache_dir.join(format!(".cyboman-{}.7z", dk::fs::token(6)));
        struct FileGuard(PathBuf);
        impl Drop for FileGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let guard = FileGuard(tmp_7z.clone());
        let (cache_owned, sums_owned, tag_owned, name_owned, sha_owned, cancel_owned) = (
            cache_dir.to_owned(),
            sums.clone(),
            release.tag.clone(),
            asset_7z.name.clone(),
            sha_7z.clone(),
            cancel.clone(),
        );
        on_stage("extracting_7z", asset_7z.size as u64);
        let extract_res = dk::blocking(move || {
            let _keep = guard;
            let mut src = spooled;
            src.rewind()?;
            let write_opts = WriteOptions {
                mode: Some(0o600),
                no_links: Some(true),
                ..Default::default()
            };
            dk::fs::write_atomic(&tmp_7z, Content::Reader(&mut src), &write_opts)?;
            extract_7z_variants(
                &tmp_7z,
                &extractor,
                &cache_owned,
                &sums_owned,
                &tag_owned,
                &name_owned,
                &sha_owned,
                &cancel_owned,
            )
        })
        .await;

        match extract_res {
            Ok(()) => return Ok(()),
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(e) if release.asset_zip.is_some() && !e.message().contains("checksum mismatch") => {
                return download_zip(
                    cache_dir,
                    &release.tag,
                    release.asset_zip.as_ref(),
                    &sums,
                    cancel,
                    progress,
                    on_stage,
                )
                .await;
            }
            Err(e) => return Err(e),
        }
    }

    download_zip(
        cache_dir,
        &release.tag,
        release.asset_zip.as_ref(),
        &sums,
        cancel,
        progress,
        on_stage,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in entries {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn validates_release_metadata_and_rejects_prereleases_or_foreign_urls() {
        let tag = "dll-2026-11-22";
        let sha = "a".repeat(64);
        let good = json!({
            "tag_name": tag,
            "draft": false,
            "prerelease": false,
            "html_url": format!("{RELEASE_BASE}/tag/{tag}"),
            "assets": [
                {
                    "name": format!("{ASSET_PREFIX}{tag}.7z"),
                    "browser_download_url": format!("{RELEASE_BASE}/download/{tag}/{ASSET_PREFIX}{tag}.7z"),
                    "size": 1000,
                    "state": "uploaded",
                    "digest": format!("sha256:{sha}")
                },
                {
                    "name": format!("{ASSET_PREFIX}{tag}.zip"),
                    "browser_download_url": format!("{RELEASE_BASE}/download/{tag}/{ASSET_PREFIX}{tag}.zip"),
                    "size": 2000,
                    "state": "uploaded"
                }
            ]
        });
        let rel = parse_release(&serde_json::to_vec(&good).unwrap()).unwrap();
        assert_eq!(rel.tag, tag);
        assert_eq!(rel.asset_7z.unwrap().sha256.as_deref(), Some(sha.as_str()));
        assert!(rel.asset_zip.is_some());

        let mut pre = good.clone();
        pre["prerelease"] = json!(true);
        assert!(parse_release(&serde_json::to_vec(&pre).unwrap()).is_err());

        let mut foreign = good;
        foreign["html_url"] = json!("https://evil.example/tag/x");
        assert!(parse_release(&serde_json::to_vec(&foreign).unwrap()).is_err());
    }

    #[test]
    fn extracts_only_lite_variants_verifies_sums_and_prunes_desktop_dirs() {
        let dir = crate::service::tests::TempDir::new();
        let cache = dir.join("cyboman");
        std::fs::create_dir_all(cache.join("exact")).unwrap();
        std::fs::create_dir_all(cache.join("lossy")).unwrap();
        let exact_bytes = b"lite-exact-dll";
        let lossy_bytes = b"lite-lossy-dll";
        let archive = make_zip(&[
            (
                "pkg/4.1.2l-exact/amd_fidelityfx_upscaler_dx12.dll",
                exact_bytes,
            ),
            (
                "pkg/4.1.2l-lossy/amd_fidelityfx_upscaler_dx12.dll",
                lossy_bytes,
            ),
            (
                "pkg/exact/amd_fidelityfx_upscaler_dx12.dll",
                b"desktop-exact",
            ),
            (
                "pkg/lossy/amd_fidelityfx_upscaler_dx12.dll",
                b"desktop-lossy",
            ),
        ]);
        let mut sums = HashMap::new();
        sums.insert(
            "igpu-rdna2/4.1.2l-exact/amd_fidelityfx_upscaler_dx12.dll".into(),
            dk::fs::sha256(exact_bytes),
        );
        sums.insert(
            "igpu-rdna2/4.1.2l-lossy/amd_fidelityfx_upscaler_dx12.dll".into(),
            dk::fs::sha256(lossy_bytes),
        );
        extract_zip_variants(
            Cursor::new(archive),
            &cache,
            &sums,
            "dll-1",
            "test.zip",
            "00",
            &Cancel::new(),
        )
        .unwrap();
        assert!(!cache.join("exact").exists());
        assert!(!cache.join("lossy").exists());
        let st = status(&cache);
        assert!(st.ready);
        assert_eq!(st.tag, "dll-1");
        assert_eq!(st.extracted_from, "zip");
        assert_eq!(
            std::fs::read(variant_path(&cache, "4.1.2l-exact").unwrap()).unwrap(),
            exact_bytes
        );
    }

    #[test]
    fn zip_extraction_rejects_traversal_and_checksum_mismatch() {
        let dir = crate::service::tests::TempDir::new();
        let cache = dir.join("cyboman");
        let bad_zip = make_zip(&[("../evil.dll", b"nope")]);
        assert!(
            extract_zip_variants(
                Cursor::new(bad_zip),
                &cache,
                &HashMap::new(),
                "dll-1",
                "bad.zip",
                "00",
                &Cancel::new()
            )
            .is_err()
        );

        let mismatch_zip = make_zip(&[
            ("pkg/4.1.2l-exact/amd_fidelityfx_upscaler_dx12.dll", b"a"),
            ("pkg/4.1.2l-lossy/amd_fidelityfx_upscaler_dx12.dll", b"b"),
        ]);
        let mut sums = HashMap::new();
        sums.insert(
            "igpu-rdna2/4.1.2l-exact/amd_fidelityfx_upscaler_dx12.dll".into(),
            "f".repeat(64),
        );
        let err = extract_zip_variants(
            Cursor::new(mismatch_zip),
            &cache,
            &sums,
            "dll-1",
            "m.zip",
            "00",
            &Cancel::new(),
        )
        .unwrap_err();
        assert!(err.message().contains("checksum mismatch"));
    }

    #[test]
    fn rejects_ambiguous_or_missing_variants_and_parses_7z_slt() {
        let ok_names = vec![
            "root/4.1.2l-exact/amd_fidelityfx_upscaler_dx12.dll".into(),
            "root/4.1.2l-lossy/amd_fidelityfx_upscaler_dx12.dll".into(),
        ];
        assert_eq!(match_variant_members(&ok_names).unwrap().len(), 2);
        let missing = vec!["root/4.1.2l-exact/amd_fidelityfx_upscaler_dx12.dll".into()];
        assert!(match_variant_members(&missing).is_err());

        let slt = "7-Zip 24.09\n\n----------\nPath = root/4.1.2l-exact\nFolder = +\nAttributes = D\n\nPath = root/4.1.2l-exact/amd_fidelityfx_upscaler_dx12.dll\nFolder = -\nAttributes = A\nMode = -rw-r--r--\nEncrypted = -\n";
        let entries = parse_7z_slt(slt).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].1);
        assert!(!entries[1].1 && !entries[1].2 && !entries[1].3);
    }
}
