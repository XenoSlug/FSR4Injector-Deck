// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek

//! Fetching AMD's amdxcffx64.dll without redistributing it.
//!
//! The DLL ships only inside AMD's Adrenalin installer, a 1.7 GB 7z SFX compressed as a few solid LZMA2+BCJ blocks.
//! 7-Zip's multithreaded LZMA2 resets its dictionary every so often, so decoding can start at a reset chunk shortly
//! before the DLL. The recipe pins that chunk's offsets, the exact packed range that holds the DLL and the SHA-256 of
//! both (made with tools/find_recipe.py); dk::net spools that range (~43 MiB) beside the destination, it is decoded in
//! one streaming pass, and only the verified DLL is kept (published by dk::fs).

use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dk::Error;
use dk::net::{self, Cancel, NetError};
use sha2::Digest;

/// What to fetch for one version of AMD's library.
pub struct Recipe {
    pub driver: &'static str,
    pub fsr: &'static str,
    pub url: &'static str,
    pub referer: &'static str,
    /// LZMA2 dictionary-reset chunk, absolute file offset.
    pub packed_offset: u64,
    /// Bytes from that chunk until the DLL is decoded completely.
    pub packed_size: u64,
    pub packed_sha256: &'static str,
    /// Position of that chunk in the block's decoded stream (BCJ needs it).
    pub unpacked_offset: u64,
    /// The 7z block's LZMA2 dictionary.
    pub dict_size: u32,
    /// DLL start, counted from the chunk.
    pub dll_offset: u64,
    pub dll_size: u64,
    pub sha256: &'static str,
}

pub const RECIPE: Recipe = Recipe {
    driver: "Adrenalin 26.10.1",
    fsr: "4.1.2",
    url: "https://drivers.amd.com/drivers/whql-amd-software-adrenalin-edition-26.10.1-win11-c.exe",
    referer: "https://www.amd.com/",
    packed_offset: 857273233,
    packed_size: 44843008,
    packed_sha256: "820aeb5ad7e077e5a380551d9e604d0cae413c08c3576fa9002dfedf33b84be7",
    unpacked_offset: 1610612736,
    dict_size: 1 << 24,
    dll_offset: 124861144,
    dll_size: 85684104,
    sha256: "c33a287f3048bf02311cae430b6a977500b94ca7b315cd7bff751e6b03e483e3",
};
pub const EULA_URL: &str = "https://www.amd.com/en/legal/eula/amd-software-eula.html";
const HOSTS: &[&str] = &["drivers.amd.com"];
const DEADLINE: Duration = Duration::from_secs(1800); // 43 MiB still arrive at 25 kB/s
const USER_AGENT: &str = "Mozilla/5.0 (FSR4Injector)"; // AMD's CDN is known to answer this one
const MISMATCH: &str = "what AMD's server sent does not match the expected checksum. Try once more; if it happens again, \
    AMD changed the package and FSR4 Injector needs an update";

/// Whether `path` is the recipe's DLL (its size, then its SHA-256, always read from the disk).
pub fn is_valid(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() == RECIPE.dll_size)
        && hash(path).is_ok_and(|sha| sha == RECIPE.sha256)
}

/// Remove the downloaded `amdxcffx64.dll` (and drop its cached digest). Never touches the bundled `amdxc64.dll` shim.
pub fn remove_cache(path: &Path) -> Result<(), Error> {
    #[cfg(unix)]
    let entry = seen(path);
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    #[cfg(unix)]
    if let Some(file) = entry {
        let mut hashed = HASHED.lock().unwrap_or_else(|e| e.into_inner());
        hashed.retain(|(f, _)| (f.0, f.1) != (file.0, file.1));
    }
    Ok(())
}

/// A file as it was hashed: its device and inode (every game on the drive links one copy), size and time.
#[cfg(unix)]
type Seen = (u64, u64, u64, i64, i64);
#[cfg(unix)]
static HASHED: std::sync::Mutex<Vec<(Seen, String)>> = std::sync::Mutex::new(Vec::new());

#[cfg(unix)]
fn seen(path: &Path) -> Option<Seen> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    // worth remembering only for AMD's library (85 MB, 1-2 s on an SD card)
    (m.len() >= 1 << 20).then(|| (m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}

/// The file's SHA-256, read from the disk and remembered for `digest`.
fn hash(path: &Path) -> Result<String, Error> {
    #[cfg(unix)]
    let before = seen(path);
    let sha = dk::fs::sha256_file(path)?;
    #[cfg(unix)]
    if let Some(file) = before.filter(|b| seen(path).as_ref() == Some(b)) {
        let mut hashed = HASHED.lock().unwrap_or_else(|e| e.into_inner());
        hashed.retain(|(f, _)| (f.0, f.1) != (file.0, file.1));
        hashed.push((file, sha.clone()));
    }
    Ok(sha)
}

/// The file's SHA-256, without reading it again when this very file was hashed since Decky started and has not changed.
pub fn digest(path: &Path) -> Result<String, Error> {
    #[cfg(unix)]
    if let Some(file) = seen(path) {
        let hashed = HASHED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, sha)) = hashed.iter().find(|(f, _)| *f == file) {
            return Ok(sha.clone());
        }
    }
    hash(path)
}

/// The DLL decoded from the packed range, read by dk::fs's write: it reaches its end only with the pinned SHA-256;
/// anything else is an error, so the write never publishes it.
struct Decoded<'a, R: Read> {
    stream: R,
    cancel: &'a Cancel,
    skip: u64,
    left: u64,
    digest: sha2::Sha256,
}

impl<R: Read> Read for Decoded<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let failed = |e: std::io::Error| -> std::io::Error {
            match e.kind() {
                std::io::ErrorKind::UnexpectedEof => {
                    Error::refusal("download ended before the DLL was complete").into()
                }
                // reading the spooled range failed: "the DLL could not be saved (...)"
                _ if e.raw_os_error().is_some() => e,
                // the decoder refused the data
                _ => Error::refusal(format!("AMD package does not match the recipe ({e})")).into(),
            }
        };
        if self.skip > 0 {
            let mut sink = vec![0; self.skip.min(1 << 20) as usize];
            while self.skip > 0 {
                self.go_on()?;
                let want = self.skip.min(sink.len() as u64) as usize;
                let n = self.stream.read(&mut sink[..want]).map_err(failed)?;
                if n == 0 {
                    return Err(failed(std::io::ErrorKind::UnexpectedEof.into()));
                }
                self.skip -= n as u64;
            }
        }
        self.go_on()?;
        if self.left == 0 {
            if dk::fs::hex(&self.digest.clone().finalize()) != RECIPE.sha256 {
                return Err(Error::refusal(MISMATCH).into());
            }
            return Ok(0);
        }
        let want = buf.len().min(self.left.min(usize::MAX as u64) as usize);
        let n = self.stream.read(&mut buf[..want]).map_err(failed)?;
        if n == 0 && want > 0 {
            return Err(failed(std::io::ErrorKind::UnexpectedEof.into()));
        }
        self.left -= n as u64;
        self.digest.update(&buf[..n]);
        Ok(n)
    }
}

impl<R: Read> Decoded<'_, R> {
    /// Cancel also stops the seconds of unpacking after the download.
    fn go_on(&self) -> std::io::Result<()> {
        match self.cancel.is_cancelled() {
            true => Err(Error::refusal("cancelled").into()),
            false => Ok(()),
        }
    }
}

/// Decode the DLL from the packed range and publish it at `dest` (0644); a failure is a refusal with the reason.
pub fn decode(packed: impl Read, dest: &Path, cancel: &Cancel) -> Result<(), Error> {
    // the range ends inside its last chunk and the decoder reads whole chunks: zeros fill it, the DLL ends before them
    let input = packed.chain(std::io::repeat(0).take(3 << 20));
    let lzma2 = lzma_rust2::Lzma2Reader::new(input, RECIPE.dict_size, None);
    let stream = lzma_rust2::filter::bcj::BcjReader::new_x86(
        lzma2,
        (RECIPE.unpacked_offset % (1 << 32)) as usize,
    );
    let mut decoded = Decoded {
        stream,
        cancel,
        skip: RECIPE.dll_offset,
        left: RECIPE.dll_size,
        digest: sha2::Sha256::new(),
    };
    let options = dk::fs::WriteOptions {
        mode: Some(0o644),
        ..Default::default()
    };
    match dk::fs::write_atomic(dest, dk::fs::Content::Reader(&mut decoded), &options) {
        Ok(_) => Ok(()),
        Err(e) if e.is_refusal() => Err(e),
        Err(e) => Err(Error::refusal(format!(
            "the DLL could not be saved ({})",
            e.shown()
        ))),
    }
}

/// Download, decode and verify the DLL into `dest`; nothing is left behind on failure. `progress(done)` follows the
/// download from AMD (of `RECIPE.packed_size` bytes); `cancel` stops it.
pub async fn fetch(dest: &Path, cancel: &Cancel, progress: &dyn Fn(u64)) -> Result<(), Error> {
    let first = RECIPE.packed_offset;
    let options = net::Options {
        headers: vec![
            ("User-Agent".into(), USER_AGENT.into()),
            ("Referer".into(), RECIPE.referer.into()),
        ],
        deadline: DEADLINE,
        cancel: Some(cancel.clone()),
        limit: RECIPE.packed_size as usize,
        range: Some((first, first + RECIPE.packed_size - 1)),
        ..net::Options::hosts(HOSTS)
    };
    let folder = std::path::absolute(dest)
        .unwrap_or_else(|_| dest.to_owned())
        .parent()
        .map(Path::to_owned)
        .unwrap_or_default();
    let packed = net::spool(
        RECIPE.url,
        &folder,
        Some(RECIPE.packed_sha256),
        &options,
        Some(progress),
    )
    .await
    .map_err(|e: NetError| match e.kind {
        net::MISMATCH => Error::refusal(MISMATCH),
        _ => Error::refusal(e.message),
    })?;
    let (dest, cancel): (PathBuf, _) = (dest.to_owned(), cancel.clone());
    // decoding takes seconds: off the thread that answers the panel
    dk::blocking(move || decode(rewound(packed)?, &dest, &cancel)).await
}

fn rewound(mut file: File) -> Result<File, Error> {
    file.rewind()?;
    Ok(file)
}

const VS_FIXEDFILEINFO_SIG: u32 = 0xFEEF_04BD;

/// Return the PE `FileVersion` (`A.B.C.D`) from `RT_VERSION`, or `None` when absent/unreadable/not a PE.
pub fn read_pe_version(path: &Path) -> Option<String> {
    use std::io::SeekFrom;
    let mut f = File::open(path).ok()?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos).ok()?;
    if &dos[..2] != b"MZ" {
        return None;
    }
    let e_lfanew = u32::from_le_bytes(dos[0x3C..0x40].try_into().ok()?);
    if e_lfanew > 65_536 {
        return None;
    }
    f.seek(SeekFrom::Start(u64::from(e_lfanew))).ok()?;
    let mut pe_hdr = [0u8; 24];
    f.read_exact(&mut pe_hdr).ok()?;
    if &pe_hdr[..4] != b"PE\0\0" {
        return None;
    }
    let num_sections = u16::from_le_bytes(pe_hdr[6..8].try_into().ok()?) as usize;
    let opt_size = u16::from_le_bytes(pe_hdr[20..22].try_into().ok()?) as usize;
    if !(96..=4096).contains(&opt_size) || num_sections == 0 || num_sections > 96 {
        return None;
    }
    let mut opt = vec![0u8; opt_size];
    f.read_exact(&mut opt).ok()?;
    let magic = u16::from_le_bytes(opt[0..2].try_into().ok()?);
    let (num_rva_off, dd_off) = match magic {
        0x10B => (92, 96),   // PE32
        0x20B => (108, 112), // PE32+
        _ => return None,
    };
    if opt_size < dd_off + 24 {
        return None;
    }
    let num_dirs = u32::from_le_bytes(opt[num_rva_off..num_rva_off + 4].try_into().ok()?);
    if num_dirs <= 2 {
        return None;
    }
    let res_rva = u32::from_le_bytes(opt[dd_off + 16..dd_off + 20].try_into().ok()?);
    let res_size = u32::from_le_bytes(opt[dd_off + 20..dd_off + 24].try_into().ok()?);
    if res_rva == 0 || res_size == 0 {
        return None;
    }
    let mut sec_raw = vec![0u8; num_sections * 40];
    f.read_exact(&mut sec_raw).ok()?;
    let mut sections = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let base = i * 40 + 8;
        let vsize = u32::from_le_bytes(sec_raw[base..base + 4].try_into().ok()?);
        let va = u32::from_le_bytes(sec_raw[base + 4..base + 8].try_into().ok()?);
        let raw_size = u32::from_le_bytes(sec_raw[base + 8..base + 12].try_into().ok()?);
        let raw_ptr = u32::from_le_bytes(sec_raw[base + 12..base + 16].try_into().ok()?);
        sections.push((vsize, va, raw_size, raw_ptr));
    }
    let rva_to_off = |rva: u32| -> Option<u64> {
        for &(vsize, va, raw_size, raw_ptr) in &sections {
            let span = vsize.max(raw_size);
            if rva >= va && rva < va.saturating_add(span) && (rva - va) < raw_size {
                return Some(u64::from(raw_ptr.checked_add(rva - va)?));
            }
        }
        None
    };
    let read_dir = |f: &mut File, dir_rva: u32| -> Vec<(u32, u32)> {
        let Some(off) = rva_to_off(dir_rva) else {
            return Vec::new();
        };
        if f.seek(SeekFrom::Start(off)).is_err() {
            return Vec::new();
        }
        let mut hdr = [0u8; 16];
        if f.read_exact(&mut hdr).is_err() {
            return Vec::new();
        }
        let named = u16::from_le_bytes(hdr[12..14].try_into().unwrap_or([0; 2])) as usize;
        let numbered = u16::from_le_bytes(hdr[14..16].try_into().unwrap_or([0; 2])) as usize;
        let count = named + numbered;
        if count > 512 {
            return Vec::new();
        }
        let mut raw = vec![0u8; count * 8];
        if f.read_exact(&mut raw).is_err() {
            return Vec::new();
        }
        (0..count)
            .map(|i| {
                let id = u32::from_le_bytes(raw[i * 8..i * 8 + 4].try_into().unwrap_or([0; 4]));
                let off =
                    u32::from_le_bytes(raw[i * 8 + 4..i * 8 + 8].try_into().unwrap_or([0; 4]));
                (id, off)
            })
            .collect()
    };

    for (type_id, type_off) in read_dir(&mut f, res_rva) {
        if type_id != 16 || (type_off & 0x8000_0000) == 0 {
            continue;
        }
        for (_, name_off) in read_dir(&mut f, res_rva.saturating_add(type_off & 0x7FFF_FFFF)) {
            if (name_off & 0x8000_0000) == 0 {
                continue;
            }
            for (_, lang_off) in read_dir(&mut f, res_rva.saturating_add(name_off & 0x7FFF_FFFF)) {
                if (lang_off & 0x8000_0000) != 0 {
                    continue;
                }
                let Some(entry_off) = rva_to_off(res_rva.saturating_add(lang_off)) else {
                    continue;
                };
                if f.seek(SeekFrom::Start(entry_off)).is_err() {
                    continue;
                }
                let mut entry = [0u8; 16];
                if f.read_exact(&mut entry).is_err() {
                    continue;
                }
                let data_rva = u32::from_le_bytes(entry[0..4].try_into().unwrap_or([0; 4]));
                let data_size =
                    u32::from_le_bytes(entry[4..8].try_into().unwrap_or([0; 4])) as usize;
                let Some(data_off) = rva_to_off(data_rva) else {
                    continue;
                };
                if data_size < 52 || f.seek(SeekFrom::Start(data_off)).is_err() {
                    continue;
                }
                let want = data_size.min(4096);
                let mut blob = vec![0u8; want];
                if f.read_exact(&mut blob).is_err() {
                    continue;
                }
                let mut i = 0;
                while i + 52 <= blob.len() {
                    let sig = u32::from_le_bytes(blob[i..i + 4].try_into().unwrap_or([0; 4]));
                    if sig == VS_FIXEDFILEINFO_SIG {
                        let ms =
                            u32::from_le_bytes(blob[i + 8..i + 12].try_into().unwrap_or([0; 4]));
                        let ls =
                            u32::from_le_bytes(blob[i + 12..i + 16].try_into().unwrap_or([0; 4]));
                        return Some(format!(
                            "{}.{}.{}.{}",
                            ms >> 16,
                            ms & 0xFFFF,
                            ls >> 16,
                            ls & 0xFFFF
                        ));
                    }
                    i += 4;
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::{collection::vec, prelude::*};

    /// The real packed range: `DK_FSR4_PACKED=packed.bin cargo test --release -- --ignored real_range` (the
    /// recipe's byte range of its URL, fetched with its referer).
    #[test]
    #[ignore]
    fn real_range_decodes_to_the_pinned_dll() {
        let path = std::env::var("DK_FSR4_PACKED").expect("DK_FSR4_PACKED names the packed range");
        let dir = crate::service::tests::TempDir::new();
        let dest = dir.join("amdxcffx64.dll");
        decode(File::open(&path).unwrap(), &dest, &Cancel::new()).unwrap();
        assert!(is_valid(&dest));
        // the same range one byte off is refused and leaves nothing
        let mut data = std::fs::read(&path).unwrap();
        data[1000] ^= 1;
        let e = decode(&data[..], &dir.join("bad.dll"), &Cancel::new()).unwrap_err();
        assert!(e.is_refusal());
        assert!(!dir.join("bad.dll").exists());
    }

    /// A spool that cannot be read is an error of the disk, not of AMD's package.
    struct Broken;

    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(5))
        }
    }

    #[test]
    fn a_read_error_is_not_called_a_bad_package() {
        let dir = crate::service::tests::TempDir::new();
        let e = decode(Broken, &dir.join("amdxcffx64.dll"), &Cancel::new()).unwrap_err();
        assert!(e.is_refusal());
        assert_eq!(
            e.message(),
            format!(
                "the DLL could not be saved ({})",
                Error::from(std::io::Error::from_raw_os_error(5)).shown()
            )
        );
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn cancel_stops_the_unpacking_and_keeps_what_was_there() {
        let dir = crate::service::tests::TempDir::new();
        let dest = dir.join("amdxcffx64.dll");
        std::fs::write(&dest, "old").unwrap();
        // the cancel comes while the packed range is read: one uncompressed LZMA2 chunk after another, without end
        struct Chunks(Cancel, u32);
        impl Read for Chunks {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.1 += 1;
                assert!(self.1 < 100_000, "still unpacking after the cancel");
                if self.1 == 8 {
                    self.0.cancel();
                }
                buf.fill(1); // a chunk "1, size 0x0101 + 1, data": reset, then 258 bytes as they are
                Ok(buf.len())
            }
        }
        let cancel = Cancel::new();
        let e = decode(Chunks(cancel.clone(), 0), &dest, &cancel).unwrap_err();
        assert_eq!((e.is_refusal(), e.message()), (true, "cancelled"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_unchanged_library_is_hashed_once_and_a_changed_one_again() {
        let dir = crate::service::tests::TempDir::new();
        let (file, link) = (dir.join("amdxcffx64.dll"), dir.join("linked.dll"));
        std::fs::write(&file, vec![1; 1 << 20]).unwrap();
        let first = digest(&file).unwrap();
        std::fs::hard_link(&file, &link).unwrap();
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        // other bytes under the same time: only a second read could tell, so the answer shows there was none
        std::fs::write(&file, vec![2; 1 << 20]).unwrap();
        let open = File::options().write(true).open(&file).unwrap();
        open.set_modified(time).unwrap();
        assert_eq!(digest(&link).unwrap(), first);
        let second = hash(&file).unwrap();
        assert_ne!(second, first, "a check asked for reads it");
        assert_eq!(digest(&link).unwrap(), second, "and replaces the answer");
        open.set_modified(time + std::time::Duration::from_secs(1))
            .unwrap();
        std::fs::write(&file, vec![3; 1 << 20]).unwrap();
        let changed = digest(&link).unwrap();
        assert_eq!(changed, dk::fs::sha256_file(&file).unwrap());
        assert_ne!(changed, first);
    }

    #[cfg(unix)]
    #[test]
    fn a_small_file_is_read_every_time() {
        let dir = crate::service::tests::TempDir::new();
        let file = dir.join("amdxc64.dll");
        std::fs::write(&file, "one").unwrap();
        let first = digest(&file).unwrap();
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::fs::write(&file, "two").unwrap();
        let open = File::options().write(true).open(&file).unwrap();
        open.set_modified(time).unwrap();
        assert_ne!(digest(&file).unwrap(), first);
    }

    #[test]
    fn reads_pe32_plus_file_version_and_rejects_non_pe() {
        let dir = crate::service::tests::TempDir::new();
        let bad = dir.join("not_pe.dll");
        std::fs::write(&bad, b"not a pe file").unwrap();
        assert_eq!(read_pe_version(&bad), None);

        // Minimal synthetic PE32+ image with a single .rsrc section containing RT_VERSION -> VS_FIXEDFILEINFO 4.1.1.2740
        let mut img = vec![0u8; 0x600];
        img[0..2].copy_from_slice(b"MZ");
        img[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        img[0x80..0x84].copy_from_slice(b"PE\0\0");
        img[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // num_sections = 1
        img[0x94..0x96].copy_from_slice(&0xF0u16.to_le_bytes()); // opt_size = 240
        let opt = 0x98;
        img[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes()); // PE32+
        img[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // num_dirs
        img[opt + 112 + 16..opt + 112 + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // res_rva
        img[opt + 112 + 20..opt + 112 + 24].copy_from_slice(&0x200u32.to_le_bytes()); // res_size
        let sec = opt + 0xF0;
        img[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes()); // vsize
        img[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // va
        img[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes()); // raw_size
        img[sec + 20..sec + 24].copy_from_slice(&0x400u32.to_le_bytes()); // raw_ptr
        let r = 0x400;
        // Root dir: 1 numbered entry (id 16 -> subdir at 0x20)
        img[r + 14..r + 16].copy_from_slice(&1u16.to_le_bytes());
        img[r + 16..r + 20].copy_from_slice(&16u32.to_le_bytes());
        img[r + 20..r + 24].copy_from_slice(&(0x8000_0020u32).to_le_bytes());
        // Name dir at +0x20: 1 entry -> subdir at 0x40
        img[r + 0x20 + 14..r + 0x20 + 16].copy_from_slice(&1u16.to_le_bytes());
        img[r + 0x20 + 16..r + 0x20 + 20].copy_from_slice(&1u32.to_le_bytes());
        img[r + 0x20 + 20..r + 0x20 + 24].copy_from_slice(&(0x8000_0040u32).to_le_bytes());
        // Lang dir at +0x40: 1 entry -> data entry at 0x60
        img[r + 0x40 + 14..r + 0x40 + 16].copy_from_slice(&1u16.to_le_bytes());
        img[r + 0x40 + 16..r + 0x40 + 20].copy_from_slice(&0x0409u32.to_le_bytes());
        img[r + 0x40 + 20..r + 0x40 + 24].copy_from_slice(&0x60u32.to_le_bytes());
        // Data entry at +0x60 -> rva 0x1080, size 64
        img[r + 0x60..r + 0x64].copy_from_slice(&0x1080u32.to_le_bytes());
        img[r + 0x64..r + 0x68].copy_from_slice(&64u32.to_le_bytes());
        // VS_FIXEDFILEINFO at +0x80
        img[r + 0x80..r + 0x84].copy_from_slice(&VS_FIXEDFILEINFO_SIG.to_le_bytes());
        let ms = (4u32 << 16) | 1;
        let ls = (1u32 << 16) | 2740;
        img[r + 0x88..r + 0x8C].copy_from_slice(&ms.to_le_bytes());
        img[r + 0x8C..r + 0x90].copy_from_slice(&ls.to_le_bytes());
        let pe = dir.join("ok.dll");
        std::fs::write(&pe, img).unwrap();
        assert_eq!(read_pe_version(&pe).as_deref(), Some("4.1.1.2740"));
    }

    #[test]
    fn another_file_of_the_dlls_size_is_not_valid() {
        let dir = crate::service::tests::TempDir::new();
        let file = dir.join("amdxcffx64.dll");
        File::create(&file)
            .unwrap()
            .set_len(RECIPE.dll_size)
            .unwrap();
        assert!(!is_valid(&file));
    }

    /// The range ends inside its last chunk: the DLL is still unpacked to its end, and only then refused.
    #[test]
    fn a_range_cut_inside_its_last_chunk_is_unpacked_to_the_end() {
        struct Chunks(Vec<u8>, usize);
        impl Read for Chunks {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = (&self.0[self.1..]).read(buf)?;
                self.1 = (self.1 + n) % self.0.len();
                Ok(n)
            }
        }
        let dir = crate::service::tests::TempDir::new();
        let chunk = [&[1, 0xFF, 0xFF][..], &[0; 1 << 16]].concat(); // 64 KiB stored as they are
        let size = RECIPE.dll_offset + RECIPE.dll_size;
        assert_ne!(size % (1 << 16), 0);
        let packed = Chunks(chunk, 0).take(size + 3 * size.div_ceil(1 << 16));
        let e = decode(packed, &dir.join("amdxcffx64.dll"), &Cancel::new()).unwrap_err();
        assert_eq!((e.is_refusal(), e.message()), (true, MISMATCH));
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn the_new_dll_is_readable_even_in_place_of_a_private_file() {
        use std::os::unix::fs::PermissionsExt;
        /// The modes of the folder's files while the new one is written.
        struct Modes<'a>(&'a Path, Vec<u32>);
        impl Read for Modes<'_> {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                self.1 = std::fs::read_dir(self.0)?
                    .map(|e| Ok(e?.metadata()?.permissions().mode() & 0o777))
                    .collect::<std::io::Result<_>>()?;
                self.1.sort();
                Err(std::io::Error::from_raw_os_error(5))
            }
        }
        let dir = crate::service::tests::TempDir::new();
        let dest = dir.join("amdxcffx64.dll");
        std::fs::write(&dest, "old").unwrap();
        std::fs::set_permissions(&dest, PermissionsExt::from_mode(0o600)).unwrap();
        let mut modes = Modes(&dir.0, vec![]);
        decode(&mut modes, &dest, &Cancel::new()).unwrap_err();
        assert_eq!(modes.1, [0o600, 0o644]);
    }

    /// The request itself is in order (its range fits its limit), so the cancel is the answer.
    #[test]
    fn a_cancelled_download_does_not_start() {
        let dir = crate::service::tests::TempDir::new();
        let cancel = Cancel::new();
        cancel.cancel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dest = dir.join("amdxcffx64.dll");
        let started = |_| panic!("the download started");
        let e = runtime
            .block_on(fetch(&dest, &cancel, &started))
            .unwrap_err();
        drop(runtime); // waits for the writer of `net::spool`, which has the anonymous file open until it ends
        assert_eq!((e.is_refusal(), e.message()), (true, "cancelled"));
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn something_else_is_refused_and_nothing_is_kept() {
        let dir = crate::service::tests::TempDir::new();
        let dest = dir.join("amdxcffx64.dll");
        let e = decode(&b"not lzma2 at all"[..], &dest, &Cancel::new()).unwrap_err();
        assert!(e.is_refusal());
        assert!(
            e.message()
                .starts_with("AMD package does not match the recipe")
                || e.message() == "download ended before the DLL was complete",
            "{e}"
        );
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
        assert!(!is_valid(&dest));
        std::fs::write(&dest, "small").unwrap();
        assert!(!is_valid(&dest));
    }

    proptest! {
        // each case allocates the recipe's 16 MiB dictionary
        #![proptest_config(ProptestConfig::with_cases(24))]

        #[test]
        fn no_other_package_is_published(
            any in vec(any::<u8>(), 0..64),
            chunks in vec(vec(any::<u8>(), 1..200), 0..4), // stored LZMA2 chunks, each after a dictionary reset
            cut in any::<prop::sample::Index>(),
            old in any::<bool>(),
        ) {
            let valid: Vec<u8> = chunks
                .iter()
                .flat_map(|c| [&[1, 0, (c.len() - 1) as u8], &c[..]].concat())
                .collect();
            let cut = &valid[..cut.index(valid.len() + 1)];
            let dir = crate::service::tests::TempDir::new();
            let dest = dir.join("amdxcffx64.dll");
            if old {
                std::fs::write(&dest, "old").unwrap();
            }
            for data in [&any, &valid, cut, &[&valid[..], &any].concat()] {
                let e = super::decode(data, &dest, &Cancel::new()).unwrap_err();
                prop_assert!(e.is_refusal());
                prop_assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), usize::from(old));
                prop_assert!(!old || std::fs::read(&dest).unwrap() == b"old");
            }
        }
    }

    proptest! {
        /// The end of the read is what publishes the DLL: only the pinned SHA-256 reaches it.
        #[test]
        fn another_dll_of_the_right_size_is_a_mismatch(
            data in vec(any::<u8>(), 0..600), skip in 0u64..400, left in 0u64..400,
        ) {
            let cancel = Cancel::new();
            let mut decoded =
                Decoded { stream: &data[..], cancel: &cancel, skip, left, digest: sha2::Sha256::new() };
            let mut read = vec![];
            // the bound only ends a read that would never end
            let e = Error::from(decoded.by_ref().take(1000).read_to_end(&mut read).unwrap_err());
            let whole = data.len() as u64 >= skip + left;
            let want = if whole { MISMATCH } else { "download ended before the DLL was complete" };
            prop_assert_eq!((e.is_refusal(), e.message()), (true, want));
            let dll = data.iter().skip(skip as usize).take(left as usize);
            prop_assert!(read.iter().eq(dll));
        }

        /// As `Read` asks: no room in the buffer is not the end of the data.
        #[test]
        fn an_empty_buffer_is_not_a_cut_download(data in vec(any::<u8>(), 1..60)) {
            let (cancel, left) = (Cancel::new(), data.len() as u64);
            let mut decoded =
                Decoded { stream: &data[..], cancel: &cancel, skip: 0, left, digest: sha2::Sha256::new() };
            prop_assert_eq!(decoded.read(&mut []).unwrap(), 0);
        }
    }
}
