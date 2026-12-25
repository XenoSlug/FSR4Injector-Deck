// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek
// Steam Deck Edition modifications Copyright (c) 2026 XenoSlug

//! The GPU's real family and revision, read from the amdgpu kernel driver, and the FSR4 model AMD's DLL will pick.
//!
//! Steam Deck Edition strictly targets Steam Deck LCD (Aerith / Van Gogh, 0x163F) and OLED (Sephiroth / Van Gogh,
//! 0x1435). Under Wine the shim answers AMD's kernel driver query using these values.

use std::path::Path;

use serde::Serialize;

pub const DRI: &str = "/dev/dri";
pub const SYSFS: &str = "/sys/class/drm";

/// The GPU as the panel gets it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Gpu {
    pub device: u32,
    pub family: u32,
    pub rev: u32,
    pub arch: String,
    /// None: not a supported Steam Deck (Van Gogh) GPU.
    pub model: Option<&'static str>,
    pub model_name: &'static str,
    /// Checked on real hardware.
    pub verified: bool,
}

impl Gpu {
    pub fn new(device: u32, family: u32, rev: u32) -> Self {
        let model = expected_model(family, rev);
        Self {
            device,
            family,
            rev,
            arch: arch(family),
            model,
            model_name: model.map_or("", model_name),
            verified: is_verified(family, rev),
        }
    }
}

/// The model's name for people.
fn model_name(model: &str) -> &'static str {
    match model {
        "INT8_LITE" => "INT8 Lite",
        _ => "",
    }
}

/// Family 144 is Van Gogh (Steam Deck LCD & OLED).
fn arch(family: u32) -> String {
    match family {
        144 => "Steam Deck (Van Gogh)".into(),
        other => format!("family {other}"),
    }
}

/// (family, revision range) verified on Steam Deck LCD (Aerith) & OLED (Sephiroth).
const VERIFIED: [(u32, u32, u32); 1] = [(144, 1, 0x7F)];
/// Used only if the kernel query fails: real values as RADV_DEBUG=info reports them (same table as the shim's).
const KNOWN: [(u32, (u32, u32)); 2] = [
    (0x163F, (144, 3)), // Steam Deck LCD (Aerith)
    (0x1435, (144, 3)), // Steam Deck OLED (Sephiroth)
];

/// Steam Deck Edition only enables FSR 4 on Van Gogh (family 144, revision 1..=0x7F).
pub fn expected_model(family: u32, rev: u32) -> Option<&'static str> {
    if family == 144 && (1..=0x7F).contains(&rev) {
        return Some("INT8_LITE");
    }
    None
}

fn is_verified(family: u32, rev: u32) -> bool {
    VERIFIED
        .iter()
        .any(|(f, lo, hi)| *f == family && (*lo..=*hi).contains(&rev))
}

/// (device_id, family, external_rev) of one render node.
fn query(node: &Path) -> Result<(u32, u32, u32), dk::Error> {
    let mut out = [0u8; 256];
    dk::sys::amdgpu_info(node, dk::sys::AMDGPU_INFO_DEV_INFO, &mut out)?;
    // struct drm_amdgpu_info_device: device_id, chip_rev, external_rev, pci_rev, family
    let word = |i: usize| u32::from_le_bytes(out[i * 4..i * 4 + 4].try_into().expect("4 bytes"));
    Ok((word(0), word(4), word(2)))
}

/// `0x1002\n`, as sysfs writes an id.
fn hex(text: &str) -> Option<u32> {
    u32::from_str_radix(text.trim().strip_prefix("0x")?, 16).ok()
}

fn sysfs_id(sysfs: &Path, node: &Path, name: &str) -> Option<u32> {
    let leaf = node.file_name()?;
    hex(&std::fs::read_to_string(sysfs.join(leaf).join("device").join(name)).ok()?)
}

/// The first AMD GPU, or None when there is none or it cannot be read.
pub fn detect(dri: &Path, sysfs: &Path) -> Option<Gpu> {
    detect_with(dri, sysfs, query)
}

fn detect_with(
    dri: &Path,
    sysfs: &Path,
    query: impl Fn(&Path) -> Result<(u32, u32, u32), dk::Error>,
) -> Option<Gpu> {
    let mut nodes: Vec<String> = std::fs::read_dir(dri)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("renderD"))
        .collect();
    nodes.sort();
    for name in nodes {
        let node = dri.join(&name);
        if sysfs_id(sysfs, &node, "vendor") != Some(0x1002) {
            continue;
        }
        let (device, family, rev) = match query(&node) {
            Ok(found) => found,
            Err(_) => {
                let Some(device) = sysfs_id(sysfs, &node, "device") else {
                    continue;
                };
                let Some(&(_, (family, rev))) = KNOWN.iter().find(|(id, _)| *id == device) else {
                    continue;
                };
                (device, family, rev)
            }
        };
        return Some(Gpu::new(device, family, rev));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(dri: &Path, sysfs: &Path, name: &str, vendor: u32, device: u32) {
        std::fs::create_dir_all(dri).unwrap();
        std::fs::write(dri.join(name), "").unwrap();
        let dev = sysfs.join(name).join("device");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("vendor"), format!("0x{vendor:04x}\n")).unwrap();
        std::fs::write(dev.join("device"), format!("0x{device:04x}\n")).unwrap();
    }

    #[test]
    fn only_steam_deck_van_gogh_is_enabled_and_verified() {
        assert_eq!(expected_model(144, 1), Some("INT8_LITE"));
        assert_eq!(expected_model(144, 3), Some("INT8_LITE"));
        assert_eq!(expected_model(144, 0x7F), Some("INT8_LITE"));
        assert_eq!(expected_model(144, 0), None);
        assert_eq!(expected_model(144, 0x80), None);
        assert_eq!(expected_model(150, 20), None);
        assert_eq!(expected_model(143, 0x28), None);
        assert_eq!(expected_model(145, 1), None);
        assert_eq!(expected_model(152, 1), None);
        assert!(is_verified(144, 1));
        assert!(is_verified(144, 3));
        assert!(!is_verified(150, 20));
    }

    #[test]
    fn detects_steam_deck_lcd_and_oled_and_skips_other_vendors() {
        let dir = crate::service::tests::TempDir::new();
        let (dri, sysfs) = (dir.join("dri"), dir.join("sys"));
        node(&dri, &sysfs, "renderD128", 0x10DE, 0x2684);
        node(&dri, &sysfs, "renderD129", 0x1002, 0x163F);
        let gpu = detect_with(&dri, &sysfs, |_| Ok((0x163F, 144, 3))).unwrap();
        assert_eq!(gpu.arch, "Steam Deck (Van Gogh)");
        assert_eq!(gpu.model, Some("INT8_LITE"));
        assert_eq!(gpu.model_name, "INT8 Lite");
        assert!(gpu.verified);

        let oled = detect_with(&dri, &sysfs, |_| Err(dk::Error::other("no ioctl"))).unwrap();
        assert_eq!((oled.device, oled.family, oled.rev), (0x163F, 144, 3));

        let dir2 = crate::service::tests::TempDir::new();
        let (dri2, sysfs2) = (dir2.join("dri"), dir2.join("sys"));
        node(&dri2, &sysfs2, "renderD128", 0x1002, 0x1435);
        let oled_fb = detect_with(&dri2, &sysfs2, |_| Err(dk::Error::other("no ioctl"))).unwrap();
        assert_eq!(
            (oled_fb.device, oled_fb.family, oled_fb.rev, oled_fb.model),
            (0x1435, 144, 3, Some("INT8_LITE"))
        );

        let dir3 = crate::service::tests::TempDir::new();
        let (dri3, sysfs3) = (dir3.join("dri"), dir3.join("sys"));
        node(&dri3, &sysfs3, "renderD128", 0x1002, 0x744C);
        assert!(detect_with(&dri3, &sysfs3, |_| Err(dk::Error::other("no ioctl"))).is_none());
    }
}
