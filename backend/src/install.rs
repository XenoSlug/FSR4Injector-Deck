// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek
// Steam Deck Edition modifications Copyright (c) 2026 XenoSlug

//! Installing, switching, and safely rolling back FSR 4 backends per game.
//!
//! Two isolated backends share a single per-game manifest:
//! - Cyboman RDNA 2 Overrides (primary for Steam Deck): swaps `amd_fidelityfx_upscaler_dx12.dll` after backing up the
//!   original DLL to `amd_fidelityfx_upscaler_dx12.dll.fsr4deck.orig` with SHA-256 verification and PE version
//!   inspection (expected `4.1.1.2740`). Optional watermark uses POSIX-safe `env MLSR-WATERMARK=1`.
//! - Official AMD Lite: adds `amdxc64.dll` + `amdxcffx64.dll` + `fsr4injector.gpu` alongside the game's FidelityFX
//!   DLL and merges `amdxc64=n,b` (+ optional `FSR_WATERMARK=1`) into `WINEDLLOVERRIDES`.
//!
//! Safety guarantees inherited from upstream 2.0.0:
//! - shell-faithful launch option parsing, preserving quotes, multiple overrides, commands before `%command%`, and
//!   edits made after Repair or watermark changes,
//! - shared-folder reference counting across games, moved-folder tracking (`follow`), and pending-file recovery
//!   (`finish_pending`),
//! - never deleting or overwriting unrecognized files, never following symlinks, and atomic writes everywhere.

use std::path::{Path, PathBuf};

use dk::Error;
use dk::fs::{Content, WriteOptions};
use serde::Serialize;
use serde_json::Value;

use crate::gpu::Gpu;
use crate::launcher::{self, LauncherConfigRecord, LauncherTarget};
use crate::manifest::{Backup, Entry, Files, Manifest, flag, text};
use crate::{cyboman, dll, paths};

pub const SHIM: &str = "amdxc64.dll";
pub const FFX: &str = "amdxcffx64.dll";
pub const GPU: &str = "fsr4injector.gpu"; // the GPU's real family/revision for the shim
pub const STATUS: &str = "fsr4injector.status.json";
pub const UPSCALER_DLL: &str = "amd_fidelityfx_upscaler_dx12.dll";
pub const UPSCALER_BACKUP: &str = "amd_fidelityfx_upscaler_dx12.dll.fsr4deck.orig";

pub const BACKEND_NATIVE: &str = "native";
pub const BACKEND_CYBOMAN: &str = "cyboman";
pub const VARIANT_OFFICIAL_LITE: &str = "official-lite";
pub const ALL_VARIANTS: [&str; 3] = ["4.1.2l-exact", "4.1.2l-lossy", VARIANT_OFFICIAL_LITE];

/// Every file the plugin writes into a game folder for Official AMD Lite.
const OUR_FILES: [&str; 3] = [SHIM, FFX, GPU];
/// Required for Official AMD Lite: without it Wine loads its builtin amdxc64 from system32 and ignores ours.
pub const TOKEN: &str = "WINEDLLOVERRIDES=amdxc64=n,b";
const ENTRY: &str = "amdxc64=n,b"; // our entry inside WINEDLLOVERRIDES
const WATERMARK: &str = "FSR_WATERMARK=1"; // the shim turns it into AMD's own on-screen FSR 4 watermark
pub const CYBOMAN_WATERMARK: &str = "MLSR-WATERMARK=1"; // hyphenated env var requires `env` in /bin/sh
pub const CYBOMAN_WATERMARK_CMD: &str = "env MLSR-WATERMARK=1";
const PREFIX: &str = "WINEDLLOVERRIDES=";

/// What goes in front of %command%; also what the panel's copy buttons copy.
pub fn launch_prefix(watermark: bool) -> String {
    launch_prefix_for(watermark, BACKEND_NATIVE)
}

pub fn launch_prefix_for(watermark: bool, backend: &str) -> String {
    if backend == BACKEND_CYBOMAN {
        return match watermark {
            true => CYBOMAN_WATERMARK_CMD.into(),
            false => String::new(),
        };
    }
    match watermark {
        true => format!("{TOKEN} {WATERMARK}"),
        false => TOKEN.into(),
    }
}

/// Structured error from `enable_variant` so PE version mismatches can trigger the confirmation modal.
pub enum EnableError {
    PeMismatch {
        detected: String,
        expected: String,
        message: String,
    },
    Other(Error),
}

impl From<Error> for EnableError {
    fn from(e: Error) -> Self {
        Self::Other(e)
    }
}

/// Shown when the launch options cannot be changed safely: an unclosed quote, or a WINEDLLOVERRIDES value that mixes
/// quotes or escapes.
pub const UNSAFE_OPTIONS: &str = "The game's launch options have quotes the plugin cannot change safely, so it leaves \
    them alone. Fix them, or turn off Add launch option automatically and add WINEDLLOVERRIDES=amdxc64=n,b by hand.";

fn unsafe_options() -> Error {
    Error::refusal(UNSAFE_OPTIONS)
}

/// Whitespace: Unicode's and the four ASCII information separators.
fn space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\x1c'..='\x1f')
}

pub fn strip(text: &str) -> &str {
    text.trim_matches(space)
}

/// Launch option words as the shell splits them (at spaces and tabs), each as typed (its quotes and escapes kept); an
/// error for an unclosed quote or a trailing backslash, which the shell refuses too, and for a newline, another
/// control character or a non-ASCII space outside quotes (a newline ends the shell command, so rejoining the words
/// with a space would change what runs).
fn words(options: &str) -> Result<Vec<&str>, Error> {
    let options = strip(options);
    let (mut out, mut start, mut quote, mut escaped) = (vec![], None, None, false);
    for (i, c) in options.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some('\'') if c == '\'' => quote = None,
            Some('\'') => {}
            Some(_) if c == '"' => quote = None,
            Some(_) => escaped = c == '\\',
            None if c == ' ' || c == '\t' => {
                if let Some(s) = start.take() {
                    out.push(&options[s..i]);
                }
            }
            None if c.is_control() || space(c) => return Err(unsafe_options()),
            None => {
                start.get_or_insert(i);
                match c {
                    '\\' => escaped = true,
                    '\'' | '"' => quote = Some(c),
                    _ => {}
                }
            }
        }
    }
    if escaped || quote.is_some() {
        return Err(unsafe_options());
    }
    out.extend(start.map(|s| &options[s..]));
    Ok(out)
}

/// The words and where %command% is among them; an error when %command% is also part of another word (`sh -c '...
/// %command%'`, `eval "%command%"`) or there twice, where adding one would start the game twice.
fn parse(options: &str) -> Result<(Vec<&str>, Option<usize>), Error> {
    let words = words(options)?;
    let mut at = words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.contains("%command%"));
    let command = match (at.next(), at.next()) {
        (None, _) => None,
        (Some((i, w)), None) if *w == "%command%" => Some(i),
        _ => return Err(unsafe_options()),
    };
    Ok((words, command))
}

/// The byte offset just past the last shell control operator (`;`, `&`, `|`, or `(` not opening `$(`) outside quotes
/// in a word, None without one. `)` is left out: it closes `$(...)` too, whose words are then refused as commands.
fn after_operator(word: &str) -> Option<usize> {
    let (mut quote, mut escaped, mut after, mut prev) = (None, false, None, ' ');
    for (i, c) in word.char_indices() {
        let p = std::mem::replace(&mut prev, c);
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') => escaped = c == '\\',
            Some(_) => {}
            None => match c {
                '\\' => escaped = true,
                '\'' | '"' => quote = Some(c),
                ';' | '&' | '|' => after = Some(i + 1),
                '(' if p != '$' => after = Some(i + 1),
                _ => {}
            },
        }
    }
    after
}

/// Whether a word is a POSIX shell variable assignment (`NAME=...`).
fn assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Whether a word is an `env` assignment (`NAME=...`, allowing `-` as in `MLSR-WATERMARK=1`).
fn env_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

fn is_env_cmd(word: &str) -> bool {
    matches!(word, "env" | "/usr/bin/env")
}

/// Where the command that runs %command% starts: 0 without a control operator before it (`;`, `&&`, `||`, `|`, `&`,
/// a subshell), else just after the last one.
fn command_start(before: &[&str]) -> Result<usize, Error> {
    let last = before
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, w)| after_operator(w).map(|at| (i, at)));
    let Some((i, at)) = last else {
        return Ok(0);
    };
    let rest = &before[i][at..]; // `cd x;A=1 %command%`
    const KEYWORDS: [&str; 12] = [
        "then", "else", "elif", "do", "if", "while", "until", "for", "case", "select", "time",
        "coproc",
    ];
    let mut command = before[i + 1..].iter().filter(|w| !assignment(w));
    let plain = |w: &&&str| {
        w.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c))
    };
    let simple = (rest.is_empty() || assignment(rest) && !rest.contains("WINEDLLOVERRIDES"))
        && command.clone().all(|w| plain(&w))
        && command.next().is_none_or(|w| !KEYWORDS.contains(w));
    match simple {
        true => Ok(i + 1),
        false => Err(unsafe_options()),
    }
}

/// Where the game's command starts and the WINEDLLOVERRIDES assignment it gets.
fn effective(words: &[&str], command: Option<usize>) -> Result<(usize, Option<usize>), Error> {
    let before = &words[..command.unwrap_or(0)];
    for word in before {
        if word.contains("WINEDLLOVERRIDES") && !word.starts_with(PREFIX) {
            return Err(unsafe_options());
        }
        Overrides::of(word)?;
    }
    let start = command_start(before)?;
    let at = before[start..].iter().rposition(|w| w.starts_with(PREFIX));
    Ok((start, at.map(|i| i + start)))
}

/// A `WINEDLLOVERRIDES=...` word: its entries and the quote the user put around them.
struct Overrides {
    quote: Option<char>,
    entries: Vec<String>,
}

impl Overrides {
    fn of(word: &str) -> Result<Option<Self>, Error> {
        let Some(rest) = word.strip_prefix(PREFIX) else {
            return Ok(None);
        };
        let (quote, value) = match rest.chars().next() {
            Some(q @ ('"' | '\'')) if rest.len() >= 2 && rest.ends_with(q) => {
                (Some(q), &rest[1..rest.len() - 1])
            }
            _ => (None, rest),
        };
        let special: &[char] = match quote {
            Some('\'') => &['\''],
            Some(_) => &['"', '\\'],
            None => &['"', '\'', '\\', ';', '&', '|', '(', ')', '<', '>'],
        };
        if value.contains(special) {
            return Err(unsafe_options());
        }
        let entries = value.split(';').filter(|e| !e.is_empty());
        Ok(Some(Self {
            quote,
            entries: entries.map(str::to_owned).collect(),
        }))
    }

    fn word(&self) -> String {
        let value = self.entries.join(";");
        let plain = value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ",=._-+/:@*".contains(c));
        match plain {
            true => format!("{PREFIX}{value}"),
            false => {
                let q = self.quote.unwrap_or('"');
                format!("{PREFIX}{q}{value}{q}")
            }
        }
    }
}

/// Entries with amdxc64 taken out (spaces around a name allowed).
fn without_amdxc64(entries: &[String]) -> Vec<String> {
    let mut kept = vec![];
    for entry in entries {
        let (dlls, sep, mode) = match entry.split_once('=') {
            Some((d, m)) => (d, "=", m),
            None => (entry.as_str(), "", ""),
        };
        let rest: Vec<&str> = dlls
            .split(',')
            .filter(|d| !d.is_empty() && d.trim().to_lowercase() != "amdxc64")
            .collect();
        if !rest.is_empty() {
            kept.push(format!("{}{sep}{mode}", rest.join(",")));
        }
    }
    kept
}

fn without_ours(
    words: &[&str],
    command: Option<usize>,
    watermark: bool,
    mut restore: Option<Overrides>,
) -> Result<Vec<String>, Error> {
    let end = command.unwrap_or(words.len());
    let ours = |i: &usize| holds_ours(words[*i]);
    let at = match command {
        Some(_) => effective(words, command)?.1.filter(ours).or_else(|| {
            restore = None; // 1.x's layout: 1.x never restored
            (0..end).find(ours)
        }),
        None => None,
    };
    let mut out = vec![];
    for (i, word) in words.iter().enumerate() {
        let overrides = match i < end && (command.is_none() || Some(i) == at) {
            true => Overrides::of(word)?,
            false => None,
        };
        match overrides {
            Some(mut overrides) => {
                let mut kept = without_amdxc64(&overrides.entries);
                let restored = match kept != overrides.entries {
                    true => restore.take(),
                    false => None,
                };
                if kept == overrides.entries {
                    out.push((*word).to_owned());
                } else if let Some(original) = restored {
                    let users = original.entries.iter().filter(|e| {
                        without_amdxc64(std::slice::from_ref(*e)) != std::slice::from_ref(*e)
                    });
                    kept.extend(users.cloned());
                    overrides.entries = kept;
                    out.push(overrides.word());
                } else if !kept.is_empty() {
                    overrides.entries = kept;
                    out.push(overrides.word());
                }
            }
            None if i < end && watermark && *word == WATERMARK => {}
            None => out.push((*word).to_owned()),
        }
    }
    Ok(out)
}

/// Whether the launch options load our amdxc64: amdxc64=n,b in the WINEDLLOVERRIDES the game gets.
pub fn has_token(options: &str) -> bool {
    let Ok((words, command)) = parse(options) else {
        return false;
    };
    let Ok((_, Some(at))) = effective(&words, command) else {
        return false;
    };
    holds_ours(words[at])
}

fn holds_ours(word: &str) -> bool {
    let overrides = Overrides::of(word).ok().flatten();
    overrides.is_some_and(|o| {
        o.entries.iter().any(|entry| {
            let (dlls, mode) = entry.split_once('=').unwrap_or((entry, ""));
            mode.trim() == "n,b"
                && dlls
                    .split(',')
                    .any(|d| d.trim().to_lowercase() == "amdxc64")
        })
    })
}

/// Launch options with amdxc64=n,b merged into the WINEDLLOVERRIDES the game gets (and the watermark next to it).
pub fn with_token(options: &str, watermark: bool) -> Result<String, Error> {
    let (words, command) = parse(options)?;
    let (start, at) = effective(&words, command)?;
    let mut prefix = vec![TOKEN.to_owned()];
    if watermark {
        prefix.push(WATERMARK.into());
    }
    let Some(command) = command else {
        let mut out = prefix;
        out.push("%command%".into());
        out.extend(words.iter().map(|w| (*w).to_owned()));
        return Ok(out.join(" "));
    };
    let mut out = vec![];
    for (i, word) in words.iter().enumerate() {
        if i == start && at.is_none() {
            out.extend(prefix.iter().cloned());
        }
        if Some(i) == at {
            let mut overrides = Overrides::of(word)?.expect("an overrides word");
            overrides.entries = without_amdxc64(&overrides.entries);
            overrides.entries.push(ENTRY.into());
            out.push(overrides.word());
            if watermark {
                out.push(WATERMARK.into());
            }
        } else if !((start..command).contains(&i) && watermark && *word == WATERMARK) {
            out.push((*word).to_owned());
        }
    }
    Ok(out.join(" "))
}

/// Whether launch options carry `MLSR-WATERMARK=1` inside a POSIX-safe `env` prefix.
pub fn has_cyboman_watermark(options: &str) -> bool {
    let Ok((words, command)) = parse(options) else {
        return false;
    };
    let end = command.unwrap_or(words.len());
    let mut i = 0;
    while i < end {
        if is_env_cmd(words[i]) {
            let mut j = i + 1;
            while j < end && env_assignment(words[j]) {
                if words[j] == CYBOMAN_WATERMARK {
                    return true;
                }
                j += 1;
            }
        }
        i += 1;
    }
    false
}

fn has_bare_env_cmd(original: &str) -> bool {
    let Ok((words, command)) = parse(original) else {
        return false;
    };
    let end = command.unwrap_or(words.len());
    words[..end]
        .iter()
        .enumerate()
        .any(|(i, w)| is_env_cmd(w) && (i + 1 >= end || !env_assignment(words[i + 1])))
}

/// Inject or remove `env MLSR-WATERMARK=1` cleanly for `/bin/sh` before `%command%`.
pub fn with_cyboman_watermark(options: &str, on: bool) -> Result<String, Error> {
    if !on {
        return Ok(without_cyboman_watermark(
            options,
            strip(options),
            None,
            true,
        ));
    }
    let (raw_words, command) = parse(options)?;
    let start = match command {
        Some(cmd) => command_start(&raw_words[..cmd])?,
        None => 0,
    };
    let mut words: Vec<String> = match command {
        Some(_) => raw_words.iter().map(|w| (*w).to_owned()).collect(),
        None => std::iter::once("%command%".to_owned())
            .chain(raw_words.iter().map(|w| (*w).to_owned()))
            .collect(),
    };
    let cmd_idx = words
        .iter()
        .position(|w| w == "%command%")
        .unwrap_or(words.len());
    // Drop any broken bare MLSR-WATERMARK=... not inside an env command before %command%
    let mut cleaned = Vec::with_capacity(words.len());
    let mut in_env = false;
    for (idx, w) in words.into_iter().enumerate() {
        if idx < cmd_idx {
            if is_env_cmd(&w) {
                in_env = true;
                cleaned.push(w);
                continue;
            }
            if in_env && env_assignment(&w) {
                cleaned.push(w);
                continue;
            }
            in_env = false;
            if w.starts_with("MLSR-WATERMARK=") {
                continue;
            }
        }
        cleaned.push(w);
    }
    words = cleaned;
    let joined = words.join(" ");
    if has_cyboman_watermark(&joined) {
        return Ok(joined);
    }
    let cmd_idx = words
        .iter()
        .position(|w| w == "%command%")
        .unwrap_or(words.len());
    let mut pos = start.min(cmd_idx);
    while pos < cmd_idx && assignment(&words[pos]) {
        pos += 1;
    }
    if pos < cmd_idx && is_env_cmd(&words[pos]) {
        let mut j = pos + 1;
        while j < cmd_idx && env_assignment(&words[j]) {
            if words[j].starts_with("MLSR-WATERMARK=") {
                words[j] = CYBOMAN_WATERMARK.into();
                return Ok(words.join(" "));
            }
            j += 1;
        }
        words.insert(j, CYBOMAN_WATERMARK.into());
        return Ok(words.join(" "));
    }
    words.insert(pos, CYBOMAN_WATERMARK.into());
    words.insert(pos, "env".into());
    Ok(words.join(" "))
}

/// Undo `with_cyboman_watermark` while preserving pre-existing `env` vars and user-owned `MLSR-WATERMARK=1`.
pub fn without_cyboman_watermark(
    current: &str,
    original: &str,
    applied: Option<&str>,
    force_remove: bool,
) -> String {
    let current = strip(current);
    let original = strip(original);
    if let Some(applied) = applied
        && current == applied
        && !holds_more(current, original)
    {
        return original.to_owned();
    }
    if !force_remove && has_cyboman_watermark(original) {
        return current.to_owned();
    }
    let Ok((words, command)) = parse(current) else {
        return current.to_owned();
    };
    let end = command.unwrap_or(words.len());
    let bare_in_orig = !force_remove && has_bare_env_cmd(original);
    let mut out = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        if i < end && is_env_cmd(words[i]) {
            let env_word = words[i];
            let mut assigns = Vec::new();
            let mut j = i + 1;
            while j < end && env_assignment(words[j]) {
                if words[j] != CYBOMAN_WATERMARK {
                    assigns.push(words[j]);
                }
                j += 1;
            }
            if !assigns.is_empty() {
                out.push(env_word);
                out.extend(assigns);
            } else if bare_in_orig {
                out.push(env_word);
            }
            i = j;
            continue;
        }
        if i < end && words[i] == CYBOMAN_WATERMARK {
            i += 1;
            continue;
        }
        out.push(words[i]);
        i += 1;
    }
    if !force_remove && out == ["%command%"] && !original.contains("%command%") {
        return String::new();
    }
    out.join(" ")
}

fn original_options(options: &str) -> String {
    let stripped = parse(options).and_then(|(words, command)| {
        let end = command.unwrap_or(words.len());
        match words[..end].iter().any(|w| holds_ours(w)) {
            true => Ok(Some(without_ours(&words, command, false, None)?.join(" "))),
            false => Ok(None),
        }
    });
    match stripped {
        Ok(Some(kept)) => kept,
        _ => strip(options).to_owned(),
    }
}

fn strip_all_plugin_launch_options(options: &str) -> String {
    let stripped = original_options(options);
    without_cyboman_watermark(&stripped, &stripped, None, true)
}

fn holds_more(applied: &str, original: &str) -> bool {
    let (Ok(applied), Ok(original)) = (words(applied), words(original)) else {
        return false;
    };
    let ours = |w: &str| {
        w == "%command%" || w == WATERMARK || w == CYBOMAN_WATERMARK || w == "env" || holds_ours(w)
    };
    applied.iter().any(|w| !ours(w) && !original.contains(w))
}

fn has_watermark(options: &str) -> bool {
    options.split(space).any(|w| w == WATERMARK)
}

/// Whether we put a watermark option into the game's launch options (or Heroic config) and it is still there.
pub fn our_watermark(entry: &Entry) -> bool {
    if let Some(cfg) = &entry.launcher_config {
        return cfg.has_watermark();
    }
    let applied = entry.launch_applied.as_deref().unwrap_or("");
    if entry.is_cyboman() {
        return has_cyboman_watermark(applied) && !has_cyboman_watermark(&entry.launch_original);
    }
    has_watermark(applied) && !has_watermark(&entry.launch_original)
}

fn without_token(current: &str, original: &str, applied: &str) -> String {
    let current = strip(current);
    if applied == current && !holds_more(current, original) {
        return original.to_owned();
    }
    let restore = parse(original).ok().and_then(|(words, command)| {
        let (_, at) = effective(&words, command).ok()?;
        Overrides::of(words[at?]).ok().flatten()
    });
    let watermark = !has_watermark(original);
    let words = parse(current).and_then(|(w, c)| without_ours(&w, c, watermark, restore));
    match words {
        Err(_) => current.to_owned(),
        Ok(words) if words == ["%command%"] && !original.contains("%command%") => String::new(),
        Ok(words) => words.join(" "),
    }
}

/// The launch options to give back when a game is turned off: none of ours left in them, or unchanged when
/// the user manages them.
pub fn restored_options(entry: &Entry, current: &str) -> String {
    match &entry.launch_applied {
        Some(applied) if entry.is_cyboman() => {
            without_cyboman_watermark(current, &entry.launch_original, Some(applied), false)
        }
        Some(applied) => without_token(current, &entry.launch_original, applied),
        None => current.to_owned(),
    }
}

fn real(dst: &Path) -> PathBuf {
    let folder = dst.parent().unwrap_or(Path::new("/"));
    let folder = std::path::absolute(folder).unwrap_or_else(|_| folder.to_owned());
    dk::fs::realpath(&folder).join(dst.file_name().unwrap_or_default())
}

const NO_LINKS: WriteOptions = WriteOptions {
    mode: None,
    no_links: Some(true),
    strict_sync: false,
    folder_mode: None,
    owner: None,
    commit: None,
};

fn copy(src: &Path, dst: &Path) -> Result<(), Error> {
    let mut file = std::fs::File::open(src)?;
    dk::fs::write_atomic(&real(dst), Content::Reader(&mut file), &NO_LINKS)?;
    Ok(())
}

fn link_or_copy(src: &Path, dst: &Path) -> Result<(), Error> {
    let mut tmp = dst.as_os_str().to_owned();
    tmp.push(format!(".{}.fsr4i-tmp", dk::fs::token(6)));
    let tmp = PathBuf::from(tmp);
    let source = dk::fs::realpath(&std::path::absolute(src).unwrap_or_else(|_| src.to_owned()));
    // a dangling link there is the user's or a mod manager's: the copy refuses it, the rename would replace it
    if (dst.is_symlink() && !dst.exists()) || std::fs::hard_link(&source, &tmp).is_err() {
        return copy(src, dst);
    }
    if let Err(e) = std::fs::rename(&tmp, dst) {
        remove_tmp(&tmp)?;
        return Err(e.into());
    }
    remove_tmp(&tmp)
}

fn remove_tmp(tmp: &Path) -> Result<(), Error> {
    match std::fs::remove_file(tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Whether a file name is a temp name this plugin ever wrote into a game folder.
pub fn is_leftover(name: &std::ffi::OsStr) -> bool {
    let Some(rest) = name.to_str().and_then(|n| n.strip_suffix(".fsr4i-tmp")) else {
        return false;
    };
    OUR_FILES.contains(&rest)
        || [FFX, UPSCALER_DLL].into_iter().any(|base| {
            rest.strip_prefix(base)
                .and_then(|r| r.strip_prefix('.'))
                .is_some_and(|hex| {
                    hex.len() == 12 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
        })
}

/// Removes our leftover temp files (regular files only, never a link or a folder) from the given game folders.
pub fn remove_leftovers<'a>(folders: impl IntoIterator<Item = &'a Path>) -> usize {
    let mut removed = 0;
    for folder in folders {
        removed += dk::fs::sweep_temp(folder).map_or(0, |names| names.len());
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if is_leftover(&entry.file_name())
                && entry.file_type().is_ok_and(|t| t.is_file())
                && std::fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

fn write(dst: &Path, data: &[u8]) -> Result<(), Error> {
    dk::fs::write_atomic(&real(dst), Content::Bytes(data), &NO_LINKS)?;
    Ok(())
}

fn gpu_file_content(gpu: &Gpu) -> Vec<u8> {
    format!("{} {} {}\n", gpu.device, gpu.family, gpu.rev).into_bytes()
}

/// What goes into a game folder for Official AMD Lite.
pub struct Sources {
    pub shim: PathBuf,
    pub ffx: PathBuf,
    pub gpu: Gpu,
}

/// Sources for either backend when calling `enable_variant`.
pub struct VariantSources {
    pub native: Option<Sources>,
    pub cyboman_cache_dir: Option<PathBuf>,
    pub cyboman_tag: String,
    pub force_pe_mismatch: bool,
}

fn not_saved(e: Error) -> Error {
    #[cfg(test)]
    if e.name() == dk::fs::fault::KILLED {
        return e;
    }
    match e.is_refusal() {
        true => e,
        false => Error::refusal(format!(
            "could not save the plugin's list of games set up ({})",
            e.shown()
        )),
    }
}

/// Install Official AMD Lite into `target`; returns the launch options to apply.
#[cfg(test)]
pub fn enable(
    manifest: &mut Manifest,
    appid: u64,
    target: &str,
    sources: &Sources,
    options: &str,
    launch: bool,
    watermark: bool,
) -> Result<String, Error> {
    enable_native_with(
        manifest, appid, target, sources, options, launch, watermark, None,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal helper carries optional cross-backend launch_original override"
)]
fn enable_native_with(
    manifest: &mut Manifest,
    appid: u64,
    target: &str,
    sources: &Sources,
    options: &str,
    launch: bool,
    watermark: bool,
    original_override: Option<String>,
) -> Result<String, Error> {
    follow(manifest, appid, target);
    let gpu = gpu_file_content(&sources.gpu);
    let mut want: Vec<(&str, String)> = vec![
        (SHIM, dk::fs::sha256_file(&sources.shim)?),
        (FFX, dll::digest(&sources.ffx)?),
        (GPU, dk::fs::sha256(&gpu)),
    ];
    let known = manifest
        .entries
        .get(&appid)
        .filter(|e| !e.is_cyboman() && same_folder(&e.target_dir, target))
        .map(|e| e.files.clone())
        .unwrap_or_default();
    let others = others_in(manifest, appid, target).unwrap_or_default();
    let (mut shared_files, mut theirs) = (vec![], vec![]);
    for (name, digest) in &want {
        let path = paths::path(target).join(name);
        if path.exists() {
            let found = dll::digest(&path).map_err(|e| {
                Error::refusal(format!(
                    "could not read {name} in the game folder ({})",
                    e.shown()
                ))
            })?;
            if &found == digest && !known.contains_key(*name) {
                match others.iter().any(|n| n == name) {
                    true => shared_files.push((*name, digest.clone())),
                    false => theirs.push(*name),
                }
            } else if &found != digest && known.get(*name) != Some(&found) {
                return Err(Error::refusal(format!(
                    "{name} already exists in the game folder and is not ours; leaving it alone"
                )));
            }
        }
    }
    want.retain(|(name, _)| !theirs.contains(name) && !shared_files.iter().any(|(n, _)| n == name));
    let original = original_override.unwrap_or_else(|| original_options(options));
    let new_options = match launch {
        true => Some(with_token(options, watermark)?),
        false => None,
    };
    let before = manifest.entries.get(&appid).cloned();
    let mut entry = match &before {
        Some(entry) => entry.clone(),
        None => Entry::new(target, &original),
    };
    if entry.pending {
        entry.launch_original = original;
    } else if new_options.is_some() {
        entry.launch_original = original_options(&restored_options(&entry, options));
    }
    if !same_folder(&entry.target_dir, target) {
        let others = others_in(manifest, appid, &entry.target_dir);
        remove_files(&entry, others.as_deref());
        entry.files.clear();
        entry.pending = true;
    }
    entry.target_dir = target.to_owned();
    entry.backend = Some(BACKEND_NATIVE.into());
    entry.variant = Some(VARIANT_OFFICIAL_LITE.into());
    entry.release_tag = None;
    entry.backup = None;
    entry.pending_sha = None;
    for (name, digest) in shared_files {
        entry.files.insert(name.into(), digest);
    }
    entry.set_mode();
    let mut planned = false;
    for (name, digest) in &want {
        if !entry.files.contains_key(*name) {
            entry.files.insert((*name).into(), digest.clone());
            planned = true;
        }
    }
    if planned || before.is_some() {
        manifest.entries.insert(appid, entry.clone());
    }
    let saved = match planned {
        true => manifest.save().map_err(not_saved),
        false => Ok(()),
    };
    let (mut written, mut created) = (Files::new(), vec![]);
    let install = || -> Result<(), Error> {
        saved?;
        for (name, digest) in &want {
            let dst = paths::path(target).join(name);
            let existed = std::fs::symlink_metadata(&dst).is_ok();
            match *name {
                GPU => write(&dst, &gpu)?,
                FFX => link_or_copy(&sources.ffx, &dst)?,
                _ => copy(&sources.shim, &dst)?,
            }
            if !existed {
                created.push((*name).to_owned());
            }
            entry.files.insert((*name).into(), digest.clone());
            written.insert((*name).into(), digest.clone());
            manifest.entries.insert(appid, entry.clone());
            manifest.save().map_err(not_saved)?;
        }
        if let Some(new) = &new_options {
            entry.launch_applied = Some(new.clone());
        }
        entry.enabled_at = Some(dk::time::now_iso());
        if entry.pending {
            entry.pending = false;
            entry.failed = None;
        }
        manifest.entries.insert(appid, entry.clone());
        manifest.save().map_err(not_saved)
    };
    let result = install();
    #[cfg(test)]
    if let Err(e) = &result
        && e.name() == dk::fs::fault::KILLED
    {
        return Err(e.clone());
    }
    if result.is_err() {
        roll_back(manifest, appid, target, before, written, &created);
    }
    match result {
        Ok(()) => Ok(new_options.unwrap_or_else(|| options.to_owned())),
        Err(e) if e.name() == dk::fs::UNSAFE_PATH => Err(Error::refusal(
            "a file the plugin writes is a link in the game folder; leaving it alone",
        )),
        Err(e) if e.is_os() => Err(Error::refusal(format!(
            "could not write to the game folder ({})",
            e.shown()
        ))),
        Err(e) => Err(e),
    }
}

fn preflight_cyboman(
    manifest: &Manifest,
    appid: u64,
    target: &str,
    src_dll: &Path,
    force_pe_mismatch: bool,
) -> Result<(String, Option<(String, String)>), EnableError> {
    let dst_dll = paths::path(target).join(UPSCALER_DLL);
    let backup_dll = paths::path(target).join(UPSCALER_BACKUP);
    let real_dst = real(&dst_dll);
    let real_backup = real(&backup_dll);

    if real_dst.is_symlink() || real_backup.is_symlink() {
        return Err(Error::refusal(
            "a file the plugin writes is a link in the game folder; leaving it alone",
        )
        .into());
    }
    if !real_dst.is_file() {
        return Err(Error::refusal(format!(
            "{UPSCALER_DLL} was not found in the game folder. FidelityFX SDK 2.x ({UPSCALER_DLL}) is required \
             for Cyboman overrides."
        ))
        .into());
    }

    let want_sha = dll::digest(src_dll)?;
    if let Some(entry) = manifest
        .entries
        .get(&appid)
        .filter(|e| e.is_cyboman() && same_folder(&e.target_dir, target) && !e.pending)
    {
        let Some(backup) = entry.backup.as_ref() else {
            return Err(Error::refusal(format!(
                "Original backup {UPSCALER_BACKUP} is missing; cannot safely swap."
            ))
            .into());
        };
        if !real_backup.is_file() {
            return Err(Error::refusal(format!(
                "Original backup {UPSCALER_BACKUP} is missing; cannot safely swap."
            ))
            .into());
        }
        let found_backup = dll::digest(&real_backup).map_err(|e| {
            Error::refusal(format!(
                "could not read {UPSCALER_BACKUP} in the game folder ({})",
                e.shown()
            ))
        })?;
        if found_backup != backup.sha256 {
            return Err(Error::refusal(format!(
                "Original backup {UPSCALER_BACKUP} no longer matches its recorded checksum."
            ))
            .into());
        }
        let active_sha = dll::digest(&real_dst).map_err(|e| {
            Error::refusal(format!(
                "could not read {UPSCALER_DLL} in the game folder ({})",
                e.shown()
            ))
        })?;
        let recorded = entry.files.get(UPSCALER_DLL).map(String::as_str);
        let pending = entry.pending_sha.as_deref();
        if Some(active_sha.as_str()) != recorded && Some(active_sha.as_str()) != pending {
            return Err(Error::refusal(format!(
                "{UPSCALER_DLL} was modified outside FSR4 Injector (for example by a game or OptiScaler update); \
                 leaving it alone."
            ))
            .into());
        }
        return Ok((want_sha, None));
    }

    if std::fs::symlink_metadata(&real_backup).is_ok() {
        return Err(Error::refusal(format!(
            "{UPSCALER_BACKUP} already exists in the game folder and is not ours; leaving it alone."
        ))
        .into());
    }

    let pe_version = dll::read_pe_version(&real_dst);
    if pe_version.as_deref() != Some(cyboman::EXPECTED_PE_VERSION) && !force_pe_mismatch {
        let detected = pe_version.unwrap_or_default();
        let shown = if detected.is_empty() {
            "unknown"
        } else {
            detected.as_str()
        };
        let message = format!(
            "{UPSCALER_DLL} is version {shown} (expected {} from FSR 4.1.1). \
             Confirm to swap anyway, or keep the original file.",
            cyboman::EXPECTED_PE_VERSION
        );
        return Err(EnableError::PeMismatch {
            detected,
            expected: cyboman::EXPECTED_PE_VERSION.into(),
            message,
        });
    }
    let orig_sha = dll::digest(&real_dst).map_err(|e| {
        Error::refusal(format!(
            "could not read {UPSCALER_DLL} in the game folder ({})",
            e.shown()
        ))
    })?;
    Ok((want_sha, Some((orig_sha, pe_version.unwrap_or_default()))))
}

#[allow(
    clippy::too_many_arguments,
    reason = "mirrors Cyboman enable parameters without wrapping single-use args"
)]
fn enable_cyboman(
    manifest: &mut Manifest,
    appid: u64,
    target: &str,
    variant: &str,
    src_dll: &Path,
    cyboman_tag: &str,
    options: &str,
    launch: bool,
    watermark: bool,
    force_pe_mismatch: bool,
    original_override: Option<String>,
) -> Result<String, EnableError> {
    follow(manifest, appid, target);
    let (want_sha, fresh_info) =
        preflight_cyboman(manifest, appid, target, src_dll, force_pe_mismatch)?;
    let dst_dll = paths::path(target).join(UPSCALER_DLL);
    let backup_dll = paths::path(target).join(UPSCALER_BACKUP);

    let existing = manifest.entries.get(&appid).cloned();
    let same_cybo = existing
        .as_ref()
        .is_some_and(|e| e.is_cyboman() && same_folder(&e.target_dir, target) && !e.pending);

    let mut entry = if same_cybo {
        existing.clone().expect("checked")
    } else {
        let mut orig_opt = original_override;
        if let Some(prev) = existing.as_ref().filter(|e| e.is_cyboman())
            && !same_folder(&prev.target_dir, target)
        {
            let (_restored, kept, stuck) = disable_cyboman(prev, options);
            if !kept.is_empty() || !stuck.is_empty() {
                let mut names = kept;
                names.extend(stuck);
                return Err(Error::refusal(format!(
                    "Could not clean up previous folder ({} changed); leaving files alone.",
                    names.join(", ")
                ))
                .into());
            }
            if orig_opt.is_none() {
                orig_opt = Some(prev.launch_original.clone());
            }
        }
        let original =
            orig_opt.unwrap_or_else(|| without_cyboman_watermark(options, options, None, true));
        let (orig_sha, pe_version) = fresh_info.expect("fresh Cyboman install provides orig hash");
        match copy(&dst_dll, &backup_dll) {
            Ok(()) => {}
            Err(e) if e.name() == dk::fs::UNSAFE_PATH => {
                return Err(Error::refusal(
                    "a file the plugin writes is a link in the game folder; leaving it alone",
                )
                .into());
            }
            Err(e) => {
                return Err(Error::refusal(format!(
                    "could not back up {UPSCALER_DLL} ({})",
                    e.shown()
                ))
                .into());
            }
        }
        if dll::digest(&real(&backup_dll)).ok().as_deref() != Some(orig_sha.as_str()) {
            let _ = std::fs::remove_file(real(&backup_dll));
            return Err(Error::refusal(format!(
                "Backup verification failed for {UPSCALER_BACKUP}."
            ))
            .into());
        }
        let mut fresh = Entry::new(target, &original);
        fresh.backend = Some(BACKEND_CYBOMAN.into());
        fresh.variant = Some(variant.into());
        fresh.release_tag = Some(cyboman_tag.into());
        fresh.backup = Some(Backup {
            file: UPSCALER_BACKUP.into(),
            target: UPSCALER_DLL.into(),
            sha256: orig_sha,
            pe_version,
        });
        manifest.entries.insert(appid, fresh.clone());
        manifest.save().map_err(not_saved)?;
        fresh
    };

    let new_options = if !launch {
        None
    } else if watermark {
        Some(with_cyboman_watermark(options, true)?)
    } else if same_cybo {
        Some(without_cyboman_watermark(
            options,
            &entry.launch_original,
            None,
            false,
        ))
    } else {
        Some(strip(options).to_owned())
    };

    entry.pending_sha = Some(want_sha.clone());
    manifest.entries.insert(appid, entry.clone());
    manifest.save().map_err(not_saved)?;

    let install_res = link_or_copy(src_dll, &dst_dll);
    if let Err(e) = install_res {
        if !same_cybo {
            // Fresh backup was created; remove it since the swap never happened.
            if let Some(backup) = &entry.backup
                && dll::digest(&real(&backup_dll)).ok().as_deref() == Some(backup.sha256.as_str())
            {
                let _ = std::fs::remove_file(real(&backup_dll));
            }
            manifest.entries.shift_remove(&appid);
        } else {
            entry.pending_sha = None;
            manifest.entries.insert(appid, entry);
        }
        let _ = manifest.save();
        return Err(match e {
            e if e.name() == dk::fs::UNSAFE_PATH => Error::refusal(
                "a file the plugin writes is a link in the game folder; leaving it alone",
            ),
            e => Error::refusal(format!("could not write {UPSCALER_DLL} ({})", e.shown())),
        }
        .into());
    }

    entry.target_dir = target.to_owned();
    entry.backend = Some(BACKEND_CYBOMAN.into());
    entry.variant = Some(variant.into());
    entry.release_tag = Some(cyboman_tag.into());
    entry.files.clear();
    entry.files.insert(UPSCALER_DLL.into(), want_sha);
    entry.pending_sha = None;
    entry.pending = false;
    entry.failed = None;
    if let Some(new) = &new_options {
        entry.launch_applied = Some(new.clone());
    }
    entry.enabled_at = Some(dk::time::now_iso());
    manifest.entries.insert(appid, entry);
    manifest.save().map_err(not_saved)?;
    Ok(new_options.unwrap_or_else(|| strip(options).to_owned()))
}

/// Enable or switch FSR 4 backend/variant for a Steam/direct `.exe` game or an external launcher (Heroic) game.
/// For Heroic shortcuts, Steam launch options are never touched; env vars/overrides are written directly
/// to the launcher's own config file and tracked in `manifest.json`.
#[allow(
    clippy::too_many_arguments,
    reason = "single entry point keeps DLL and launcher-config updates synchronized"
)]
pub fn enable_variant_with_launcher(
    manifest: &mut Manifest,
    appid: u64,
    target: &str,
    variant: &str,
    sources: &VariantSources,
    options: &str,
    launch: bool,
    watermark: bool,
    launcher_target: Option<&LauncherTarget>,
) -> Result<(String, Option<String>), EnableError> {
    let Some(lt) = launcher_target else {
        let out = enable_variant(
            manifest, appid, target, variant, sources, options, launch, watermark,
        )?;
        return Ok((out, None));
    };

    let prev_cfg = manifest
        .entries
        .get(&appid)
        .and_then(|e| e.launcher_config.clone());
    // Install/switch DLLs without touching Steam launch options.
    enable_variant(manifest, appid, target, variant, sources, "", false, false)?;
    let is_cyboman = variant != VARIANT_OFFICIAL_LITE;
    let (record, warning) =
        match launcher::apply_for_variant(lt, prev_cfg.as_ref(), is_cyboman, launch, watermark) {
            Ok(res) => res,
            Err(e) => {
                // Keep DLL state and launcher config consistent if writing Heroic config fails.
                let _ = disable(manifest, appid, "");
                return Err(e.into());
            }
        };
    if let Some(entry) = manifest.entries.get_mut(&appid) {
        entry.launch_applied = None;
        entry.launcher_config = Some(record);
    }
    manifest.save().map_err(not_saved)?;
    Ok((options.to_owned(), warning))
}

/// Enable or switch FSR 4 backend/variant for one game; safely rolls back any different active backend first.
#[allow(
    clippy::too_many_arguments,
    reason = "single entry point for both backends keeps switching atomic"
)]
pub fn enable_variant(
    manifest: &mut Manifest,
    appid: u64,
    target: &str,
    variant: &str,
    sources: &VariantSources,
    options: &str,
    launch: bool,
    watermark: bool,
) -> Result<String, EnableError> {
    if !ALL_VARIANTS.contains(&variant) {
        return Err(Error::refusal(format!("Unknown FSR4 variant: {variant}")).into());
    }
    let target_backend = if variant == VARIANT_OFFICIAL_LITE {
        BACKEND_NATIVE
    } else {
        BACKEND_CYBOMAN
    };

    let cybo_src = if target_backend == BACKEND_CYBOMAN {
        let Some(cache) = sources.cyboman_cache_dir.as_ref() else {
            return Err(Error::refusal("Download the Cyboman RDNA 2 overrides first.").into());
        };
        let path = cyboman::variant_path(cache, variant)?;
        if !path.is_file() {
            return Err(Error::refusal("Download the Cyboman RDNA 2 overrides first.").into());
        }
        Some(path)
    } else {
        None
    };

    let native_src = if target_backend == BACKEND_NATIVE {
        let Some(src) = sources.native.as_ref() else {
            return Err(Error::refusal("Download the AMD FSR4 DLL first.").into());
        };
        if !(src.shim.is_file() && src.ffx.is_file()) {
            return Err(Error::refusal("Download the AMD FSR4 DLL first.").into());
        }
        Some(src)
    } else {
        None
    };

    let mut current_options = options.to_owned();
    let mut original_override = None;
    let prev = manifest.entries.get(&appid).filter(|e| !e.pending).cloned();
    if let Some(prev) = prev
        && prev.backend_kind() != target_backend
    {
        // Preflight target preconditions BEFORE rolling back the active backend.
        if let Some(src_dll) = cybo_src.as_ref() {
            preflight_cyboman(manifest, appid, target, src_dll, sources.force_pe_mismatch)?;
        } else if let Some(src) = native_src {
            for (name, digest) in [
                (SHIM, dk::fs::sha256_file(&src.shim)?),
                (FFX, dll::digest(&src.ffx)?),
            ] {
                let path = paths::path(target).join(name);
                if path.exists() && dll::digest(&path)? != digest {
                    return Err(Error::refusal(format!(
                        "{name} already exists in the game folder and is not ours; leaving it alone"
                    ))
                    .into());
                }
            }
        }

        let saved_original = prev.launch_original.clone();
        let rolled = disable(manifest, appid, &current_options);
        if !rolled.kept.is_empty() || !rolled.stuck.is_empty() {
            let mut names = rolled.kept;
            names.extend(rolled.stuck);
            return Err(Error::refusal(format!(
                "Could not cleanly roll back previous backend ({} changed); leaving files alone.",
                names.join(", ")
            ))
            .into());
        }
        current_options = rolled.launch_options;
        if prev.launch_applied.is_some() && current_options == saved_original {
            original_override = Some(saved_original);
        } else {
            original_override = Some(strip_all_plugin_launch_options(&current_options));
        }
    }

    if let Some(src) = native_src {
        Ok(enable_native_with(
            manifest,
            appid,
            target,
            src,
            &current_options,
            launch,
            watermark,
            original_override,
        )?)
    } else {
        enable_cyboman(
            manifest,
            appid,
            target,
            variant,
            cybo_src.as_ref().expect("checked"),
            &sources.cyboman_tag,
            &current_options,
            launch,
            watermark,
            sources.force_pe_mismatch,
            original_override,
        )
    }
}

fn roll_back(
    manifest: &mut Manifest,
    appid: u64,
    target: &str,
    before: Option<Entry>,
    written: Files,
    created: &[String],
) {
    match before {
        Some(mut entry) if same_folder(&entry.target_dir, target) => {
            for (name, digest) in written {
                if created.contains(&name) || entry.files.contains_key(&name) {
                    entry.files.insert(name, digest);
                }
            }
            manifest.entries.insert(appid, entry);
        }
        _ => {
            let others = others_in(manifest, appid, target).unwrap_or_default();
            let ours: Files = written
                .into_iter()
                .filter(|(name, _)| created.contains(name) && !others.contains(name))
                .collect();
            let (_, stuck) = remove_ours(&paths::path(target), &ours);
            if let Some(now) = manifest.entries.get(&appid).cloned() {
                keep_stuck(manifest, appid, now, &stuck);
            }
        }
    }
    if let Err(e) = manifest.save().or_else(|_| manifest.save()) {
        dk::plugin::error!(
            "enable {appid}: the list of games set up was not saved after undoing ({e}); until the next save it may \
            still name files that were removed"
        );
    }
}

/// Add or take out the watermark in a Heroic config tracked by `manifest.json`.
pub fn set_watermark_external(
    manifest: &mut Manifest,
    appid: u64,
    on: bool,
) -> Result<Option<Option<String>>, Error> {
    let Some(before) = manifest
        .entries
        .get(&appid)
        .filter(|e| e.launcher_config.as_ref().is_some_and(|c| c.managed))
        .cloned()
    else {
        return Ok(None);
    };
    let (updated_cfg, warning) = launcher::set_watermark(
        before.launcher_config.as_ref().expect("filtered above"),
        before.is_cyboman(),
        on,
    )?;
    let mut changed = before.clone();
    changed.launcher_config = Some(updated_cfg);
    manifest.entries.insert(appid, changed);
    if let Err(e) = manifest.save() {
        manifest.entries.insert(appid, before);
        return Err(not_saved(e));
    }
    Ok(Some(warning))
}

/// Add or take out the appropriate watermark in a game whose launch options we manage.
pub fn set_watermark(
    manifest: &mut Manifest,
    appid: u64,
    current: &str,
    on: bool,
) -> Result<Option<String>, Error> {
    let entry = manifest.entries.get(&appid);
    let Some(before) = entry.filter(|e| e.launch_applied.is_some()).cloned() else {
        return Ok(None);
    };
    let new = if before.is_cyboman() {
        if on {
            with_cyboman_watermark(current, true)?
        } else {
            without_cyboman_watermark(current, &before.launch_original, None, false)
        }
    } else {
        match on {
            true => with_token(current, true)?,
            false => {
                let users_watermark = has_watermark(&before.launch_original);
                let words = words(current)?.into_iter();
                let words: Vec<&str> = words
                    .filter(|w| *w != WATERMARK || users_watermark)
                    .collect();
                words.join(" ")
            }
        }
    };
    let mut changed = before.clone();
    changed.launch_original = restored_options(&before, current);
    changed.launch_applied = Some(new.clone());
    manifest.entries.insert(appid, changed);
    if let Err(e) = manifest.save() {
        manifest.entries.insert(appid, before);
        return Err(not_saved(e));
    }
    Ok(Some(new))
}

/// After a plugin update, bring Official AMD Lite games' `amdxc64.dll` up to the bundled build.
pub fn refresh_shim(manifest: &mut Manifest, shim: &Path) -> usize {
    let Ok(want) = dk::fs::sha256_file(shim) else {
        return 0;
    };
    let (mut updated, mut changed) = (0, false);
    for entry in manifest.entries.values_mut() {
        if entry.is_cyboman() {
            continue;
        }
        let path = paths::path(&entry.target_dir).join(SHIM);
        let had = entry.files.get_mut(SHIM);
        let Some(had) = had.filter(|had| !had.is_empty() && **had != want) else {
            continue;
        };
        match dk::fs::sha256_file(&path).ok() {
            Some(found) if found == *had && copy(shim, &path).is_ok() => updated += 1,
            Some(found) if found == want => {}
            _ => continue,
        }
        *had = want.clone();
        changed = true;
    }
    if changed && let Err(e) = manifest.save() {
        dk::plugin::error!("the list of games set up was not saved after the update ({e})");
    }
    updated
}

fn same_folder(a: &str, b: &str) -> bool {
    let real = |p: &str| {
        let p = paths::path(p);
        dk::fs::realpath(&std::path::absolute(&p).unwrap_or(p))
    };
    a == b || real(a) == real(b)
}

fn others_in(manifest: &Manifest, appid: u64, target: &str) -> Option<Vec<String>> {
    let mut others = None;
    for (id, entry) in &manifest.entries {
        if *id != appid && same_folder(&entry.target_dir, target) {
            others
                .get_or_insert_with(Vec::new)
                .extend(entry.files.keys().cloned());
        }
    }
    others
}

/// Points the game's entry at `target`, where the game is now, when its folder moved with our files in it.
pub fn follow(manifest: &mut Manifest, appid: u64, target: &str) {
    let Some(game) = manifest.entries.get(&appid) else {
        return;
    };
    if same_folder(&game.target_dir, target) || others_in(manifest, appid, target).is_some() {
        return;
    }
    let (old, new) = (paths::path(&game.target_dir), paths::path(target));
    let old_missing = drive_missing(&old);
    let moved = |name: &str, digest: &str, unread: bool| {
        let path = new.join(name);
        old.join(name).try_exists().is_ok_and(|there| !there)
            && match dll::digest(&path) {
                Ok(found) => found == digest,
                Err(_) => unread && !gone(&path) && file_or_unknown(&path),
            }
    };
    if game.is_cyboman() {
        let backup_moved = game
            .backup
            .as_ref()
            .is_some_and(|b| moved(&b.file, &b.sha256, !old_missing));
        let active_moved = game.files.iter().any(|(n, d)| moved(n, d, !old_missing));
        if !backup_moved && !active_moved {
            return;
        }
        let mut updated = game.clone();
        updated.target_dir = target.to_owned();
        manifest.entries.insert(appid, updated);
        if let Err(e) = manifest.save() {
            dk::plugin::warn!("game {appid} moved: the list of games set up was not saved ({e})");
        }
        return;
    }
    let mut files = game.files.iter();
    if !files.any(|(n, d)| n != FFX && moved(n, d, !old_missing)) {
        return;
    }
    let mut followed = vec![];
    for (id, entry) in &manifest.entries {
        if !same_folder(&entry.target_dir, &game.target_dir) {
            continue;
        }
        let (mut here, mut stayed) = (entry.clone(), entry.clone());
        here.target_dir = target.to_owned();
        here.files.retain(|n, d| moved(n, d, true));
        stayed.files.retain(|n, _| !here.files.contains_key(n));
        if !old_missing && !remove_files(&stayed, None).1.is_empty() {
            return;
        }
        followed.push((*id, here));
    }
    manifest.entries.extend(followed);
    if let Err(e) = manifest.save() {
        dk::plugin::warn!("game {appid} moved: the list of games set up was not saved ({e})");
    }
}

fn disable_cyboman(entry: &Entry, launch_options: &str) -> (String, Vec<String>, Vec<String>) {
    let target = paths::path(&entry.target_dir);
    let (backup_name, backup_sha, active_name) = match entry.backup.as_ref() {
        Some(b) => (b.file.as_str(), b.sha256.as_str(), b.target.as_str()),
        None => (UPSCALER_BACKUP, "", UPSCALER_DLL),
    };
    let expected_variant_sha = entry.files.get(active_name).map(String::as_str);
    let pending_sha = entry.pending_sha.as_deref();
    let active_path = target.join(active_name);
    let backup_path = target.join(backup_name);
    let (mut kept, mut stuck) = (vec![], vec![]);

    if drive_missing(&target) {
        if !active_name.is_empty() {
            stuck.push(active_name.to_owned());
        }
        if !backup_name.is_empty() {
            stuck.push(backup_name.to_owned());
        }
    } else {
        let real_active = real(&active_path);
        let real_backup = real(&backup_path);
        if real_active.is_symlink() || real_backup.is_symlink() {
            if std::fs::symlink_metadata(&real_active).is_ok() {
                kept.push(active_name.to_owned());
            }
            if std::fs::symlink_metadata(&real_backup).is_ok() {
                kept.push(backup_name.to_owned());
            }
        } else {
            let active_exists = !gone(&real_active);
            let backup_exists = !gone(&real_backup);
            let active_matches_ours = active_exists
                && dll::digest(&real_active).ok().is_some_and(|sha| {
                    (expected_variant_sha.is_some() && Some(sha.as_str()) == expected_variant_sha)
                        || (pending_sha.is_some() && Some(sha.as_str()) == pending_sha)
                });
            let backup_matches_orig = backup_exists
                && !backup_sha.is_empty()
                && dll::digest(&real_backup).ok().as_deref() == Some(backup_sha);

            if (!active_exists || active_matches_ours) && backup_matches_orig {
                match copy(&real_backup, &active_path) {
                    Ok(())
                        if dll::digest(&real(&active_path)).ok().as_deref() == Some(backup_sha) =>
                    {
                        if std::fs::remove_file(&real_backup).is_err() {
                            stuck.push(backup_name.to_owned());
                        }
                    }
                    Ok(()) => {
                        kept.push(active_name.to_owned());
                        kept.push(backup_name.to_owned());
                    }
                    Err(_) => {
                        stuck.push(active_name.to_owned());
                        stuck.push(backup_name.to_owned());
                    }
                }
            } else {
                if active_exists && (!active_matches_ours || !backup_matches_orig) {
                    if dll::digest(&real_active).is_err() && file_or_unknown(&real_active) {
                        stuck.push(active_name.to_owned());
                    } else {
                        kept.push(active_name.to_owned());
                    }
                }
                if backup_exists {
                    if dll::digest(&real_backup).is_err() && file_or_unknown(&real_backup) {
                        stuck.push(backup_name.to_owned());
                    } else {
                        kept.push(backup_name.to_owned());
                    }
                }
            }
        }
    }

    let restored = restored_options(entry, launch_options);
    (restored, kept, stuck)
}

fn remove_files(entry: &Entry, others: Option<&[String]>) -> (Vec<String>, Vec<String>) {
    let target = &paths::path(&entry.target_dir);
    let mut files = entry.files.clone();
    files.retain(|name, _| !others.is_some_and(|o| o.contains(name)));
    let removed = remove_ours(target, &files);
    if others.is_none() {
        for name in [STATUS.to_owned(), format!("{STATUS}.tmp")] {
            let _ = std::fs::remove_file(target.join(name));
        }
    }
    removed
}

fn drive_missing(target: &Path) -> bool {
    if target.exists() {
        return false;
    }
    let common = target.ancestors().find(|a| a.ends_with("steamapps/common"));
    common.is_some_and(|c| !c.exists())
        || target.ancestors().any(|a| a.is_symlink() && !a.exists())
        || not_mounted(target)
}

#[cfg(unix)]
fn not_mounted(target: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |p: &Path| std::fs::metadata(p).ok().map(|m| m.dev());
    let left = target.ancestors().find(|a| a.exists());
    target.starts_with("/run/media") && left.and_then(device) == device(Path::new("/run"))
}

#[cfg(not(unix))]
fn not_mounted(_: &Path) -> bool {
    false
}

fn gone(path: &Path) -> bool {
    match path.try_exists() {
        Ok(there) => !there,
        Err(e) => e.kind() == std::io::ErrorKind::NotADirectory,
    }
}

fn file_or_unknown(path: &Path) -> bool {
    std::fs::symlink_metadata(path).map_or(true, |m| m.is_file())
}

fn remove_ours(target: &Path, files: &Files) -> (Vec<String>, Vec<String>) {
    let (mut kept, mut stuck) = (vec![], vec![]);
    if drive_missing(target) {
        return (kept, files.keys().cloned().collect());
    }
    for (name, digest) in files {
        let path = target.join(name);
        if gone(&path) {
            continue;
        }
        match dll::digest(&path) {
            Ok(found) if found == *digest => {
                if std::fs::remove_file(&path).is_err() {
                    stuck.push(name.clone());
                }
            }
            Err(_) if file_or_unknown(&path) => stuck.push(name.clone()),
            _ => kept.push(name.clone()),
        }
    }
    (kept, stuck)
}

fn keep_stuck(manifest: &mut Manifest, appid: u64, mut entry: Entry, stuck: &[String]) {
    if stuck.is_empty() {
        manifest.entries.shift_remove(&appid);
        return;
    }
    entry.pending = true;
    entry.launch_applied = None;
    if !entry.is_cyboman() {
        entry.files.retain(|name, _| stuck.contains(name));
    }
    manifest.entries.insert(appid, entry);
}

/// Completes pending turn-ons or turn-offs whose files could not be removed earlier.
pub fn finish_pending(manifest: &mut Manifest) -> usize {
    if !manifest.problem.is_empty() {
        return 0;
    }
    let entries = manifest.entries.iter();
    let pending: Vec<(u64, Entry)> = entries
        .filter(|(_, e)| e.pending)
        .map(|(appid, e)| (*appid, e.clone()))
        .collect();
    if pending.is_empty() {
        return 0;
    }
    let mut gone_count = 0;
    for (appid, entry) in pending {
        if let Some(cfg) = &entry.launcher_config {
            let _ = launcher::rollback(cfg);
        }
        let stuck = if entry.is_cyboman() {
            let (_, _kept, stuck) = disable_cyboman(&entry, "");
            stuck
        } else {
            let others = others_in(manifest, appid, &entry.target_dir);
            remove_files(&entry, others.as_deref()).1
        };
        gone_count += usize::from(stuck.is_empty());
        keep_stuck(manifest, appid, entry, &stuck);
    }
    if let Err(e) = manifest.save().or_else(|_| manifest.save()) {
        dk::plugin::error!(
            "unfinished turn-ons and turn-offs: the list of games set up was not saved ({e})"
        );
    }
    gone_count
}

/// What turning a game off left, as the panel gets it.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Off {
    pub launch_options: String,
    pub kept: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stuck: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Remove what we installed and restore backups / launch options.
pub fn disable(manifest: &mut Manifest, appid: u64, launch_options: &str) -> Off {
    let Some(entry) = manifest.entries.get(&appid).cloned() else {
        return Off {
            launch_options: launch_options.to_owned(),
            ..Off::default()
        };
    };
    let restored = restored_options(&entry, launch_options);
    let mut off = entry.clone();
    off.pending = true;
    off.launch_applied = None;
    off.failed = None;
    manifest.entries.insert(appid, off.clone());
    let _ = manifest.save();

    let (kept, stuck) = if entry.is_cyboman() {
        let (_, kept, stuck) = disable_cyboman(&entry, launch_options);
        (kept, stuck)
    } else {
        let others = others_in(manifest, appid, &entry.target_dir);
        remove_files(&entry, others.as_deref())
    };
    let launcher_err = entry
        .launcher_config
        .as_ref()
        .and_then(|cfg| launcher::rollback(cfg).err());

    keep_stuck(manifest, appid, off, &stuck);
    let saved = manifest.save().or_else(|_| manifest.save());
    let left = entry.launcher_config.is_none()
        && !entry.is_cyboman()
        && parse(&restored).is_err()
        && restored.contains(ENTRY);
    let mut error = left.then(|| {
        format!(
            "FSR4 is off, but its launch option could not be taken out safely. Remove {ENTRY} in the game's properties."
        )
    });
    if let Some(e) = launcher_err {
        let msg = format!(
            "FSR4 files were restored, but the launcher config could not be reverted ({}).",
            e.shown()
        );
        dk::plugin::warn!("disable {appid}: {msg}");
        error = Some(msg);
    }
    if let Err(e) = saved {
        let e = not_saved(e);
        dk::plugin::error!(
            "disable {appid}: {}; the game is off, but until the next save the list on disk still names it",
            e.message()
        );
        error = Some(e.message().to_owned());
    }
    Off {
        launch_options: restored,
        kept,
        stuck,
        error,
    }
}

/// Integrity verdict for a Cyboman-managed game by verifying active + backup hashes.
pub fn cyboman_verdict(entry: &Entry) -> (&'static str, String) {
    let target = paths::path(&entry.target_dir);
    let variant = entry.variant_id();
    let tag_note = match entry.release_tag.as_deref() {
        Some(tag) if !tag.is_empty() => format!(" ({tag})"),
        _ => String::new(),
    };
    let active_path = target.join(UPSCALER_DLL);
    let (backup_name, backup_sha) = match entry.backup.as_ref() {
        Some(b) => (b.file.as_str(), b.sha256.as_str()),
        None => (UPSCALER_BACKUP, ""),
    };
    let backup_path = target.join(backup_name);
    let expected_sha = entry.files.get(UPSCALER_DLL).map(String::as_str);

    if !active_path.is_file() {
        return (
            "changed",
            format!("{UPSCALER_DLL} was modified or missing since {variant} was installed."),
        );
    }
    let active_sha = match dll::digest(&active_path) {
        Ok(s) => s,
        Err(_) => {
            return (
                "changed",
                format!("Could not verify {UPSCALER_DLL} in the game folder."),
            );
        }
    };
    if Some(active_sha.as_str()) != expected_sha {
        return (
            "changed",
            format!("{UPSCALER_DLL} was modified or missing since {variant} was installed."),
        );
    }
    if !backup_path.is_file() {
        return (
            "changed",
            format!("Original backup {UPSCALER_BACKUP} is missing or modified."),
        );
    }
    match dll::digest(&backup_path) {
        Ok(s) if !backup_sha.is_empty() && s == backup_sha => {
            ("ok", format!("Cyboman {variant}{tag_note} active."))
        }
        Ok(_) => (
            "changed",
            format!("Original backup {UPSCALER_BACKUP} is missing or modified."),
        ),
        Err(_) => (
            "changed",
            format!("Could not verify {UPSCALER_DLL} in the game folder."),
        ),
    }
}

/// What the shim says of a session (`write_status` in `shim/src/fsr4i.c`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub started: Option<i64>,
    pub ffx_requested: bool,
    pub dll_loaded: bool,
    pub active: String,
    pub provider: String,
    pub gpu: String,
    pub family: bool,
    pub last_hr: String,
    pub compat_tool: String,
    pub shim: String,
    pub raw: String,
}

impl Status {
    fn read(raw: String) -> Option<Self> {
        let Ok(Value::Object(status)) = serde_json::from_str(&raw) else {
            return None;
        };
        let get = |key: &str| status.get(key);
        (!status.is_empty()).then(|| Self {
            started: get("started").and_then(Value::as_str).and_then(epoch),
            ffx_requested: flag(get("ffx_requested")),
            dll_loaded: flag(get("dll_loaded")),
            active: text(get("active")),
            provider: text(get("provider")),
            gpu: text(get("gpu")),
            family: flag(get("family")),
            last_hr: text(get("last_hr")),
            compat_tool: text(get("compat_tool")),
            shim: text(get("shim")),
            raw,
        })
    }
}

/// The last session status written by the shim for an Official AMD Lite entry, or None.
pub fn read_status(entry: &Entry) -> Option<Status> {
    if entry.is_cyboman() {
        return None;
    }
    let data = std::fs::read(paths::path(&entry.target_dir).join(STATUS)).ok()?;
    Status::read(String::from_utf8_lossy(&data).into_owned())
}

fn epoch(iso: &str) -> Option<i64> {
    static FORMAT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)^([0-9]{4})-(1[0-2]|0[1-9]|[1-9])-(3[01]|[12][0-9]|0[1-9]|[1-9]| [1-9])T(2[0-3]|[0-1][0-9]|[0-9]):([0-5][0-9]|[0-9]):(6[0-1]|[0-5][0-9]|[0-9])Z$",
        )
        .expect("a regex")
    });
    let c = FORMAT.captures(iso)?;
    let n = |i: usize| c[i].trim().parse::<i64>().ok();
    let (y, m, d) = (n(1)?, n(2)?, n(3)?);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let month_days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if y < 1 || d > month_days[(m - 1) as usize] {
        return None;
    }
    Some(dk::time::days(y, m, d) * 86400 + n(4)? * 3600 + n(5)? * 60 + n(6)?)
}

fn written_since(status: Option<&Status>, session_start: f64) -> bool {
    status
        .and_then(|s| s.started)
        .is_some_and(|t| t as f64 >= session_start - 5.0)
}

pub fn remembered_failure<'a>(entry: &'a Entry, status: Option<&Status>) -> Option<&'a str> {
    let failed = entry.failed.as_ref()?;
    (!written_since(status, failed.since)).then_some(&failed.reason)
}

pub fn running_model(status: Option<&Status>, session_start: Option<f64>) -> Option<String> {
    let start = session_start.filter(|s| *s != 0.0)?;
    if !written_since(status, start) || verdict(status).0 != "ok" {
        return None;
    }
    status.map(model)
}

fn model(status: &Status) -> String {
    let provider = match status.provider.trim_matches([' ', '*']) {
        "" => "4",
        provider => provider,
    };
    format!("FSR {provider} ({})", status.active)
}

const DLO: &str = ".dlo/run";

/// Session verdict for external-launcher (Heroic) Official AMD Lite entries (checks launcher config instead of Steam options).
pub fn external_session_verdict(
    status: Option<&Status>,
    session_start: f64,
    cfg: &LauncherConfigRecord,
) -> (&'static str, String) {
    if session_start != 0.0 && !written_since(status, session_start) {
        if !launcher::has_amdxc64_override(cfg) {
            let name = cfg.kind().map_or("external launcher", |k| k.display_name());
            return (
                "failed",
                format!(
                    "FSR4 Injector was not loaded: amdxc64=n,b is no longer present in {name}'s game config. \
                     Toggle the game off and on again to repair."
                ),
            );
        }
        return (
            "missed",
            "FSR4 Injector's DLL was not loaded in this session (the game did not start DirectX 12, \
             or the launcher/runtime ignored its DLL override). If the game was updated or reinstalled, press \
             Repair FSR4 in all games."
                .into(),
        );
    }
    verdict(status)
}

pub fn session_verdict(
    status: Option<&Status>,
    session_start: f64,
    launch_options: Option<&str>,
    managed: bool,
) -> (&'static str, String) {
    if session_start != 0.0 && !written_since(status, session_start) {
        if let Some(options) = launch_options.filter(|options| !has_token(options)) {
            let dlo = options.contains(DLO);
            if !managed && dlo {
                return (
                    "failed",
                    "FSR4 Injector was not loaded. The game starts through Decky Launch Options: check that FSR4 \
                    Injector is on for this game there. If it is and the game was updated or reinstalled, press Repair \
                    FSR4 in all games."
                        .into(),
                );
            }
            if !managed {
                return (
                    "failed",
                    format!(
                        "FSR4 Injector was not loaded: add {TOKEN} in front of %command% in \
                    the game's launch options (Copy launch options in the plugin)."
                    ),
                );
            }
            return (
                "failed",
                format!(
                    "FSR4 Injector was not loaded: the game's launch options no longer \
                contain {TOKEN} (another tool may have changed them). With Add launch option automatically on, turn the \
                game off and on again{}.",
                    if dlo {
                        ", or turn on FSR4 Injector for it in Decky Launch Options"
                    } else {
                        ""
                    }
                ),
            );
        }
        let mut reason =
            "FSR4 Injector's DLL was not loaded in this session (the game did not start DirectX \
            12, for example it ran in DirectX 11 mode or was closed in its launcher). If the game was updated or \
            reinstalled, press Repair FSR4 in all games."
                .to_owned();
        if launch_options.is_some_and(|options| options.contains(DLO)) {
            reason += " If an option in Decky Launch Options sets WINEDLLOVERRIDES for this game, it replaced the \
                plugin's: turn on FSR4 Injector for the game there too.";
        }
        return ("missed", reason);
    }
    verdict(status)
}

pub fn verdict(status: Option<&Status>) -> (&'static str, String) {
    let Some(status) = status else {
        return ("unknown", "Start the game and use FSR once.".into());
    };
    if !status.ffx_requested {
        return (
            "unused",
            "Pick AMD FSR as the upscaler in the game's graphics settings. If it is already chosen, try Proton 11 or \
            Proton Experimental."
                .into(),
        );
    }
    let active = status.active.as_str();
    if ["INT8_LITE", "INT8", "INT8_NAVI2", "FP8"].contains(&active) {
        return (
            "ok",
            format!("{} ran when FSR was last used.", model(status)),
        );
    }
    if !status.dll_loaded {
        return ("failed", "The AMD FSR4 DLL did not load.".into());
    }
    if !status.family {
        let gpu = match status.gpu.as_str() {
            "" => "?",
            gpu => gpu,
        };
        return (
            "failed",
            format!("GPU {gpu} is not supported by this plugin version."),
        );
    }
    if status.last_hr == "0x80070057" && status.provider.is_empty() {
        return (
            "failed",
            "AMD's FSR4 refused this game's FidelityFX DLL because it is not signed by AMD, so the \
            game stays on FSR3."
                .into(),
        );
    }
    if active == "unknown" {
        return (
            "failed",
            "This AMD DLL version is not recognised; the plugin needs an update.".into(),
        );
    }
    if active == "FSR3" {
        return (
            "failed",
            "The AMD DLL refused FSR4 and fell back to FSR3 (likely after a SteamOS/Proton \
            update)."
                .into(),
        );
    }
    (
        "unknown",
        "FSR was requested but the result is not known yet.".into(),
    )
}

#[cfg(test)]
mod tests;
