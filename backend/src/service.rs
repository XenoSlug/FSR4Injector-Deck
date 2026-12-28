// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek
// Steam Deck Edition modifications Copyright (c) 2026 XenoSlug

//! What the panel's calls do: the state it shows, turning games on and off, downloads (Cyboman RDNA 2 & Official AMD
//! Lite), and sessions.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use dk::net::Cancel;
use dk::plugin::{error, info, warn};
use dk::rpc::{fail, ok, with};
use dk::update::{Channel, Config, Updates};
use dk::{Error, json};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::env::{self, Fingerprint};
use crate::gpu::{self, Gpu};
use crate::install::{self, EnableError, Sources, VariantSources};
use crate::manifest::{Entry, Failure, Manifest};
use crate::{cyboman, dll, games, paths};

const REPOSITORY: &str = "XenoSlug/FSR4Injector-Deck";
const JUST_WALKED: Duration = Duration::from_secs(10);

#[derive(Clone, Serialize)]
struct Settings {
    auto_launch_options: bool,
    watermark: bool,
    session_toast: bool,
    #[serde(skip)]
    other: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_launch_options: true,
            watermark: false,
            session_toast: false,
            other: Map::new(),
        }
    }
}

impl Settings {
    fn switch(&mut self, key: &str) -> Option<&mut bool> {
        match key {
            "auto_launch_options" => Some(&mut self.auto_launch_options),
            "watermark" => Some(&mut self.watermark),
            "session_toast" => Some(&mut self.session_toast),
            _ => None,
        }
    }

    fn read(saved: Value) -> Self {
        let mut settings = Self::default();
        for (key, value) in saved.as_object().cloned().unwrap_or_default() {
            match (settings.switch(&key), value.as_bool()) {
                (Some(switch), Some(on)) => *switch = on,
                (Some(_), None) => {}
                (None, _) => {
                    settings.other.insert(key, value);
                }
            }
        }
        settings
    }

    fn load(path: &Path) -> Self {
        Self::read(read_object(path).unwrap_or_else(|e| {
            warn!("settings could not be read ({}); using defaults", e.shown());
            json!({})
        }))
    }

    fn save(&self, path: &Path) -> Result<(), Error> {
        let file = add(json!(self), json!(self.other));
        dk::fs::write_json(path, &file, &Default::default())?;
        Ok(())
    }
}

fn read_object(path: &Path) -> Result<Value, Error> {
    let options = dk::fs::Json {
        validate: Some(&dk::json::require_object),
        ..Default::default()
    };
    dk::fs::read_json(path, json!({}), &options)
}

fn add(answer: Value, fields: Value) -> Value {
    with(answer, fields.as_object().unwrap_or(&Map::new()))
}

/// Where the plugin reads and writes; a test points them elsewhere.
pub struct Paths {
    pub home: PathBuf,
    pub plugin_dir: PathBuf,
    pub settings_dir: PathBuf,
    pub data_dir: PathBuf,
    pub os_release: PathBuf,
    pub dri: PathBuf,
    pub sysfs: PathBuf,
}

impl Paths {
    fn shim(&self) -> PathBuf {
        self.plugin_dir.join("bin").join(install::SHIM)
    }

    fn ffx(&self) -> PathBuf {
        self.data_dir.join(install::FFX)
    }

    fn cyboman_dir(&self) -> PathBuf {
        self.data_dir.join("cyboman")
    }

    fn steam_root(&self) -> PathBuf {
        self.home.join(".local").join("share").join("Steam")
    }

    fn manifest(&self) -> PathBuf {
        self.settings_dir.join("manifest.json")
    }

    fn settings(&self) -> PathBuf {
        self.settings_dir.join("settings.json")
    }
}

fn gpu_unsupported(gpu: &Gpu) -> String {
    format!(
        "FSR4 Injector (Deck Edition) requires a Steam Deck (detected PCI 1002:{:04x}, family {}, revision {}).",
        gpu.device, gpu.family, gpu.rev
    )
}

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Idle,
    Running,
    Done,
    Error,
}

#[derive(Serialize)]
struct Download {
    state: Phase,
    done: u64,
    total: u64,
    error: String,
}

impl Download {
    fn new(state: Phase) -> Self {
        Self {
            state,
            done: 0,
            total: dll::RECIPE.packed_size,
            error: String::new(),
        }
    }
}

#[derive(Serialize)]
struct CybomanDownload {
    state: Phase,
    done: u64,
    total: u64,
    stage: String,
    error: String,
}

impl CybomanDownload {
    fn new(state: Phase) -> Self {
        Self {
            state,
            done: 0,
            total: 0,
            stage: String::new(),
            error: String::new(),
        }
    }
}

/// The plugin's state between calls.
pub struct Fsr4 {
    paths: Paths,
    version: String,
    updates: Updates,
    manifest: RefCell<Manifest>,
    settings: RefCell<Settings>,
    games: RefCell<Vec<games::Game>>,
    download: RefCell<Download>,
    cyboman_download: RefCell<CybomanDownload>,
    cyboman: RefCell<cyboman::CacheStatus>,
    cyboman_release: RefCell<Option<cyboman::Release>>,
    cyboman_extractor: RefCell<Option<cyboman::Extractor>>,
    dll_ok: Cell<bool>,
    gpu: RefCell<Option<Gpu>>,
    lock: tokio::sync::Mutex<()>,
    cancel: RefCell<Cancel>,
    cyboman_cancel: RefCell<Cancel>,
    sessions: RefCell<HashMap<u64, f64>>,
    scanned: Cell<Option<Instant>>,
    startup_scan: tokio::sync::watch::Sender<bool>,
}

impl Fsr4 {
    pub fn new(paths: Paths) -> Self {
        let version = dk::plugin_version(&paths.plugin_dir, env!("CARGO_PKG_VERSION"));
        let mut config = Config::new(
            REPOSITORY,
            "FSR4Injector",
            "FSR4 Injector",
            &version,
            &paths.home,
        );
        config.package_name = Some("fsr4injector".into());
        config.required.push("bin/amdxc64.dll".into());
        config.max_expanded = 64 << 20;
        config.max_members = 512;
        Self {
            manifest: RefCell::new(Manifest::open(paths.manifest())),
            settings: RefCell::default(),
            games: RefCell::default(),
            download: RefCell::new(Download::new(Phase::Idle)),
            cyboman_download: RefCell::new(CybomanDownload::new(Phase::Idle)),
            cyboman: RefCell::default(),
            cyboman_release: RefCell::new(None),
            cyboman_extractor: RefCell::new(None),
            dll_ok: Cell::new(false),
            gpu: RefCell::default(),
            lock: tokio::sync::Mutex::new(()),
            cancel: RefCell::default(),
            cyboman_cancel: RefCell::default(),
            sessions: RefCell::default(),
            scanned: Cell::new(None),
            startup_scan: tokio::sync::watch::Sender::new(true),
            updates: Updates::new(config),
            version,
            paths,
        }
    }

    pub async fn start(&self) {
        {
            let manifest = self.manifest.borrow();
            if !manifest.problem.is_empty() {
                error!("manifest: {} {}", manifest.problem, manifest.recovered);
            } else if !manifest.recovered.is_empty() {
                warn!("manifest: {}", manifest.recovered);
            }
        }
        if let Err(e) = std::fs::create_dir_all(&self.paths.data_dir) {
            error!("the folder for downloaded libraries could not be made: {e}");
        }
        for folder in [self.paths.data_dir.clone(), self.paths.settings_dir.clone()] {
            if let Err(e) = dk::fs::sweep_temp(&folder) {
                warn!("leftover temp files: {e}");
            }
        }
        cyboman::sweep_temp(&self.paths.cyboman_dir());
        *self.settings.borrow_mut() = Settings::load(&self.paths.settings());
        self.check_library().await;
        *self.cyboman_extractor.borrow_mut() = cyboman::available_7z_extractor();
        let gpu = gpu::detect(&self.paths.dri, &self.paths.sysfs);
        info!("GPU: {}", json!(gpu));
        *self.gpu.borrow_mut() = gpu;
        let refreshed = install::refresh_shim(&mut self.manifest.borrow_mut(), &self.paths.shim());
        if refreshed > 0 {
            info!("updated amdxc64.dll in {refreshed} configured game(s)");
        }
    }

    pub fn start_scan(self: &Rc<Self>) {
        self.startup_scan.send_replace(false);
        let s = self.clone();
        tokio::task::spawn_local(async move {
            let scan = tokio::task::spawn_local(s.clone().scan_and_clean());
            if scan.await.is_err() {
                error!("startup scan: {}", dk::panicked());
            }
            s.startup_scan.send_replace(true);
        });
    }

    async fn scan_and_clean(self: Rc<Self>) {
        if let Err(e) = self.scan().await {
            error!("startup scan: {e}");
        }
        let _lock = self.lock.lock().await;
        remove_leftovers(self.game_folders()).await;
        self.follow_moved().await;
        match self.change(|m| Ok(install::finish_pending(m))).await {
            Ok(0) => {}
            Ok(finished) => {
                info!("took out {finished} game(s) whose turn-on or turn-off did not finish");
            }
            Err(e) => error!("unfinished turn-ons and turn-offs: {e}"),
        }
    }

    async fn check_library(&self) {
        let ffx = self.paths.ffx();
        let cybo_dir = self.paths.cyboman_dir();
        let result =
            dk::blocking(move || Ok((dll::is_valid(&ffx), cyboman::status(&cybo_dir)))).await;
        if let Ok((valid, cybo)) = result {
            self.dll_ok.set(valid);
            *self.cyboman.borrow_mut() = cybo;
        }
    }

    fn game_view(&self, appid: u64, game: Value) -> Value {
        let manifest = self.manifest.borrow();
        let entry = manifest.entries.get(&appid).filter(|e| !e.pending);
        let (backend, variant, release_tag) = match entry {
            Some(e) => (
                Some(e.backend_kind()),
                e.variant_id().to_owned(),
                e.release_tag.clone().unwrap_or_default(),
            ),
            None => (None, "off".to_owned(), String::new()),
        };
        let (mut verdict, mut reason) = if let Some(entry) = entry {
            if entry.is_cyboman() {
                install::cyboman_verdict(entry)
            } else {
                let status = install::read_status(entry);
                let (mut v, mut r) = install::verdict(status.as_ref());
                if let Some(why) = install::remembered_failure(entry, status.as_ref()) {
                    (v, r) = ("failed", why.to_owned());
                }
                let verified = entry.verified.as_ref().filter(|_| v == "ok");
                let changed = verified.map(|ver| ver.changes(&self.paths.os_release));
                if let Some(changed) = changed.filter(|c| !c.is_empty()) {
                    v = "changed";
                    r = format!(
                        "Updated since FSR4 was last confirmed: {}. Play once to re-check.",
                        changed.join(", ")
                    );
                }
                (v, r)
            }
        } else {
            install::verdict(None)
        };
        if entry.is_none() {
            verdict = "unknown";
            reason = String::new();
        }
        let managed_options = entry.is_some_and(|e| {
            e.launch_applied.is_some() || e.launcher_config.as_ref().is_some_and(|c| c.managed)
        });
        add(
            game,
            json!({
                "enabled": entry.is_some(),
                "backend": backend,
                "variant": variant,
                "release_tag": release_tag,
                "verdict": verdict,
                "reason": reason,
                "managed_options": managed_options,
                "watermark": entry.is_some_and(install::our_watermark),
            }),
        )
    }

    fn tilde(&self, text: &str) -> String {
        text.replace(&*self.paths.home.to_string_lossy(), "~")
    }

    fn state(&self) -> Value {
        let found = self.games.borrow();
        let mut games: Vec<Value> = found
            .iter()
            .map(|g| self.game_view(g.appid, json!(g)))
            .collect();
        for (appid, entry) in &self.manifest.borrow().entries {
            if !entry.pending && !found.iter().any(|g| g.appid == *appid) {
                let pe_ver = entry
                    .backup
                    .as_ref()
                    .map(|b| b.pe_version.clone())
                    .filter(|s| !s.is_empty());
                let mut game = json!({
                    "appid": appid,
                    "name": format!("App {appid}"),
                    "target_dir": entry.target_dir,
                    "anticheat": false,
                    "ffx_by_amd": true,
                    "native_eligible": !entry.is_cyboman(),
                    "cyboman_eligible": entry.is_cyboman(),
                    "optiscaler_detected": false,
                    "upscaler_version": pe_ver,
                    "radv_cswave32": false,
                });
                if let Some(cfg) = &entry.launcher_config {
                    game["launcher"] = json!(cfg.launcher);
                }
                let mut game = self.game_view(*appid, game);
                if self.scanned.get().is_some() {
                    game["missing"] = json!(true);
                    game["reason"] = json!(
                        "Not found: it is uninstalled, its drive is not connected, or it no longer has an FSR 3.1 DLL. \
                         Turn it off if you no longer have the game."
                    );
                }
                games.push(game);
            }
        }
        let recipe = &dll::RECIPE;
        let cybo = self.cyboman.borrow();
        let latest_tag = self
            .cyboman_release
            .borrow()
            .as_ref()
            .map(|r| r.tag.clone())
            .unwrap_or_default();
        let update_available = !latest_tag.is_empty() && cybo.ready && latest_tag != cybo.tag;
        let extractor_kind = self
            .cyboman_extractor
            .borrow()
            .as_ref()
            .map_or("zip", |e| e.kind.label());
        json!({
            "version": self.version,
            "home": self.paths.home.to_string_lossy(),
            "dll_ready": self.dll_ok.get(),
            "shim_ready": self.paths.shim().is_file(),
            "gpu": *self.gpu.borrow(),
            "recipe": {"driver": recipe.driver, "fsr": recipe.fsr, "dll_size": recipe.dll_size},
            "eula_url": dll::EULA_URL,
            "download": *self.download.borrow(),
            "cyboman": {
                "ready": cybo.ready,
                "tag": cybo.tag,
                "extracted_from": cybo.extracted_from,
                "latest_tag": latest_tag,
                "update_available": update_available,
                "extractor": extractor_kind,
                "repo": cyboman::REPO,
                "variants": cyboman::VARIANTS,
                "expected_pe_version": cyboman::EXPECTED_PE_VERSION,
                "download": *self.cyboman_download.borrow(),
            },
            "settings": *self.settings.borrow(),
            "copy_options": {
                "plain": format!("{} %command%", install::launch_prefix(false)),
                "watermark": format!("{} %command%", install::launch_prefix(true)),
                "cyboman_watermark": format!(
                    "{} %command%",
                    install::launch_prefix_for(true, install::BACKEND_CYBOMAN)
                ),
            },
            "scanned": self.scanned.get().is_some(),
            "error": self.manifest.borrow().problem,
            "games": games,
        })
    }

    pub async fn get_state(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        Ok(ok(Some(self.state())))
    }

    pub async fn set_setting(self: Rc<Self>, (key, on): (String, bool)) -> Result<Value, Error> {
        {
            let _lock = self.lock.lock().await;
            let mut new = self.settings.borrow().clone();
            let Some(switch) = new.switch(&key) else {
                return Ok(fail("Unknown setting.", Some(self.state())));
            };
            *switch = on;
            match new.save(&self.paths.settings()) {
                Ok(()) => *self.settings.borrow_mut() = new,
                Err(e) if e.is_os() => {
                    error!("settings not saved: {e}");
                    let why = format!("The setting could not be saved ({}).", e.shown());
                    return Ok(fail(why, Some(self.state())));
                }
                Err(e) => return Err(e),
            }
        }
        info!("setting {key} = {on}");
        Ok(ok(Some(self.state())))
    }

    pub async fn apply_watermark(
        self: Rc<Self>,
        (appid, options): (u64, String),
    ) -> Result<Value, Error> {
        let on = self.settings.borrow().watermark;
        let is_external = self
            .manifest
            .borrow()
            .entries
            .get(&appid)
            .is_some_and(|e| e.launcher_config.is_some());
        if is_external {
            let res = {
                let _lock = self.lock.lock().await;
                install::set_watermark_external(&mut self.manifest.borrow_mut(), appid, on)
            };
            let refused = match res {
                Ok(Some(warning)) => {
                    info!(
                        "watermark {} for external game {appid}",
                        if on { "on" } else { "off" }
                    );
                    let mut answer = add(ok(None), json!({"launch_options": options}));
                    if let Some(w) = warning {
                        answer = add(answer, json!({"warning": w}));
                    }
                    return Ok(answer);
                }
                Ok(None) => fail(
                    "FSR4 Injector does not manage this game's launcher config.",
                    None,
                ),
                Err(e) if e.is_refusal() => fail(e.message(), None),
                Err(e) => return Err(e),
            };
            return Ok(add(refused, json!({"launch_options": options})));
        }
        let new = {
            let _lock = self.lock.lock().await;
            install::set_watermark(&mut self.manifest.borrow_mut(), appid, &options, on)
        };
        let refused = match new {
            Ok(Some(new)) => {
                info!("watermark {} for {appid}", if on { "on" } else { "off" });
                return Ok(add(ok(None), json!({"launch_options": new})));
            }
            Ok(None) => fail(
                "FSR4 Injector does not manage this game's launch options.",
                None,
            ),
            Err(e) if e.is_refusal() => fail(e.message(), None),
            Err(e) => return Err(e),
        };
        Ok(add(refused, json!({"launch_options": options})))
    }

    pub async fn check_for_updates(self: Rc<Self>, (channel,): (Channel,)) -> Result<Value, Error> {
        Ok(self.updates.check_in(channel, true).await)
    }

    pub async fn perform_update(
        self: Rc<Self>,
        (expected, channel): (String, Channel),
    ) -> Result<Value, Error> {
        Ok(self.updates.download_from(channel, &expected).await)
    }

    pub async fn scan_games(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        let mut done = self.startup_scan.subscribe();
        if !*done.borrow() {
            let _ = done.wait_for(|finished| *finished).await;
            if self.scanned.get().is_none() {
                return Err(Error::other("the startup scan failed"));
            }
            return Ok(ok(Some(self.state())));
        }
        self.scan_and_follow().await?;
        Ok(ok(Some(self.state())))
    }

    async fn scan(&self) -> Result<(), Error> {
        let root = self.paths.steam_root();
        let keep: HashSet<u64> = self.manifest.borrow().entries.keys().copied().collect();
        let found = dk::blocking(move || Ok(games::scan(&root, &keep))).await?;
        *self.games.borrow_mut() = found;
        self.scanned.set(Some(Instant::now()));
        Ok(())
    }

    async fn scan_and_follow(&self) -> Result<(), Error> {
        self.scan().await?;
        let _lock = self.lock.lock().await;
        self.follow_moved().await;
        Ok(())
    }

    async fn follow_moved(&self) {
        let moved: Vec<(u64, String)> = {
            let (manifest, games) = (self.manifest.borrow(), self.games.borrow());
            let elsewhere = |g: &&games::Game| {
                let entry = manifest.entries.get(&g.appid);
                entry.is_some_and(|e| e.target_dir != g.target_dir)
            };
            games
                .iter()
                .filter(elsewhere)
                .map(|g| (g.appid, g.target_dir.clone()))
                .collect()
        };
        if moved.is_empty() {
            return;
        }
        let shim = self.paths.shim();
        let follow = move |m: &mut Manifest| {
            for (appid, folder) in &moved {
                install::follow(m, *appid, folder);
            }
            Ok(install::refresh_shim(m, &shim))
        };
        match self.change(follow).await {
            Ok(0) => {}
            Ok(refreshed) => info!("updated amdxc64.dll in {refreshed} moved game(s)"),
            Err(e) => error!("games that moved: {e}"),
        }
    }

    fn found_in(&self, appid: u64) -> Option<String> {
        let games = self.games.borrow();
        games
            .iter()
            .find(|g| g.appid == appid)
            .map(|g| g.target_dir.clone())
    }

    fn still_in(&self, appid: u64) -> Option<String> {
        let games = self.games.borrow();
        let game = games.iter().find(|g| g.appid == appid)?;
        let dll = paths::path(&game.target_dir).join(&game.ffx_dll);
        dll.try_exists()
            .unwrap_or(true)
            .then(|| game.target_dir.clone())
    }

    fn game_folders(&self) -> Vec<PathBuf> {
        let (manifest, games) = (self.manifest.borrow(), self.games.borrow());
        let set_up = manifest.entries.values().map(|e| &e.target_dir);
        let found = games.iter().map(|g| &g.target_dir);
        let folders: BTreeSet<&String> = set_up.chain(found).collect();
        folders.into_iter().map(|f| paths::path(f)).collect()
    }

    pub async fn startup_notice(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        let path = self.paths.settings_dir.join("env.json");
        let now = env::steamos_build(&self.paths.os_release);
        let mut saved = read_object(&path).unwrap_or_else(|_| json!({}));
        let before = saved["steamos"].as_str().unwrap_or("").to_owned();
        let mut message = String::new();
        let has_native = self
            .manifest
            .borrow()
            .entries
            .values()
            .any(|e| !e.is_cyboman() && !e.pending);
        if !before.is_empty() && !now.is_empty() && before != now && has_native {
            message = format!(
                "SteamOS was updated ({before} → {now}). FSR4 is re-checked the next time you play each game; \
                 you'll be told if it stopped working."
            );
        }
        if !now.is_empty() && now != before {
            saved["steamos"] = json!(now);
            if let Err(e) = dk::fs::write_json(&path, &saved, &Default::default()) {
                if !e.is_os() {
                    return Err(e);
                }
                warn!("env.json not saved: {e}");
            }
        }
        Ok(add(ok(None), json!({"message": message})))
    }

    pub async fn download_dll(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        self.download_by(dll::fetch).await
    }

    async fn download_by<F>(self: Rc<Self>, fetch: F) -> Result<Value, Error>
    where
        F: AsyncFnOnce(&Path, &Cancel, &dyn Fn(u64)) -> Result<(), Error> + 'static,
    {
        if self.download.borrow().state == Phase::Running {
            return Ok(fail("The download is already running.", Some(self.state())));
        }
        *self.download.borrow_mut() = Download::new(Phase::Running);
        let cancel = Cancel::new();
        *self.cancel.borrow_mut() = cancel.clone();
        let cancelled = cancel.clone();
        info!("AMD FSR4 DLL download started");
        let s = self.clone();
        let result = tokio::task::spawn_local(async move {
            let progress = |done: u64| s.download.borrow_mut().done = done;
            fetch(&s.paths.ffx(), &cancel, &progress).await
        });
        let result = result.await.unwrap_or_else(|_| Err(dk::panicked()));
        let why = match &result {
            Ok(()) => {
                self.dll_ok.set(true);
                self.download.borrow_mut().state = Phase::Done;
                info!("AMD FSR4 DLL downloaded and verified");
                return Ok(ok(Some(self.state())));
            }
            Err(e) if e.is_refusal() => e.message(),
            Err(_) => dk::rpc::UNEXPECTED,
        };
        if cancelled.is_cancelled() {
            *self.download.borrow_mut() = Download::new(Phase::Idle);
            if let Err(e) = result {
                warn!("AMD FSR4 DLL download stopped after Cancel: {e}");
            }
            return Ok(ok(Some(self.state())));
        }
        {
            let mut download = self.download.borrow_mut();
            download.state = Phase::Error;
            download.error = why.to_owned();
        }
        match result {
            Err(e) if !e.is_refusal() => Err(e),
            _ => {
                error!("DLL download failed: {why}");
                Ok(fail(why, Some(self.state())))
            }
        }
    }

    pub async fn download_progress(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        Ok(add(
            ok(None),
            json!({"download": *self.download.borrow(), "dll_ready": self.dll_ok.get()}),
        ))
    }

    pub async fn cancel_download(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        self.cancel.borrow().cancel();
        info!("download cancel requested");
        Ok(ok(Some(self.state())))
    }

    pub async fn check_cyboman_release(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        match cyboman::check_release(None).await {
            Ok(release) => {
                *self.cyboman_release.borrow_mut() = Some(release);
                Ok(ok(Some(self.state())))
            }
            Err(e) if e.is_refusal() => Ok(fail(e.message(), Some(self.state()))),
            Err(e) => Err(e),
        }
    }

    pub async fn download_cyboman(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        if self.cyboman_download.borrow().state == Phase::Running {
            return Ok(fail(
                "The Cyboman download is already running.",
                Some(self.state()),
            ));
        }
        {
            let mut dl = self.cyboman_download.borrow_mut();
            *dl = CybomanDownload::new(Phase::Running);
            dl.stage = "checking".into();
        }
        let cancel = Cancel::new();
        *self.cyboman_cancel.borrow_mut() = cancel.clone();
        let cancelled = cancel.clone();
        let cached_release = self.cyboman_release.borrow().clone();
        info!("Cyboman RDNA 2 download started");

        let s = self.clone();
        let result = tokio::task::spawn_local(async move {
            let release = match cached_release {
                Some(r) => r,
                None => {
                    let r = cyboman::check_release(Some(&cancel)).await?;
                    *s.cyboman_release.borrow_mut() = Some(r.clone());
                    r
                }
            };
            let progress = |done: u64| s.cyboman_download.borrow_mut().done = done;
            let on_stage = |stage: &str, total: u64| {
                let mut dl = s.cyboman_download.borrow_mut();
                dl.stage = stage.to_owned();
                if total > 0 {
                    dl.total = total;
                }
            };
            cyboman::fetch(
                &s.paths.cyboman_dir(),
                Some(release),
                &cancel,
                &progress,
                &on_stage,
            )
            .await
        });
        let result = result.await.unwrap_or_else(|_| Err(dk::panicked()));
        let why = match &result {
            Ok(()) => {
                let dir = self.paths.cyboman_dir();
                if let Ok(st) = dk::blocking(move || Ok(cyboman::status(&dir))).await {
                    info!(
                        "Cyboman RDNA 2 cached ({}, via {})",
                        st.tag, st.extracted_from
                    );
                    *self.cyboman.borrow_mut() = st;
                }
                let mut dl = self.cyboman_download.borrow_mut();
                dl.state = Phase::Done;
                dl.stage.clear();
                drop(dl);
                return Ok(ok(Some(self.state())));
            }
            Err(e) if e.is_refusal() => e.message(),
            Err(_) => dk::rpc::UNEXPECTED,
        };
        if cancelled.is_cancelled() {
            *self.cyboman_download.borrow_mut() = CybomanDownload::new(Phase::Idle);
            if let Err(e) = result {
                warn!("Cyboman download stopped after Cancel: {e}");
            }
            return Ok(ok(Some(self.state())));
        }
        {
            let mut dl = self.cyboman_download.borrow_mut();
            dl.state = Phase::Error;
            dl.stage.clear();
            dl.error = why.to_owned();
        }
        match result {
            Err(e) if !e.is_refusal() => Err(e),
            _ => {
                error!("Cyboman download failed: {why}");
                Ok(fail(why, Some(self.state())))
            }
        }
    }

    pub async fn cyboman_progress(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        Ok(add(
            ok(None),
            json!({
                "download": *self.cyboman_download.borrow(),
                "cyboman_ready": self.cyboman.borrow().ready,
            }),
        ))
    }

    pub async fn cancel_cyboman_download(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        self.cyboman_cancel.borrow().cancel();
        info!("Cyboman download cancel requested");
        Ok(ok(Some(self.state())))
    }

    /// Safely roll back any games configured for `backend` ("cyboman" or "native"), then delete that backend's
    /// downloaded cache without touching the other backend or the bundled LGPL `bin/amdxc64.dll` shim.
    pub async fn remove_backend_cache(
        self: Rc<Self>,
        (backend,): (String,),
    ) -> Result<Value, Error> {
        if backend != install::BACKEND_CYBOMAN && backend != install::BACKEND_NATIVE {
            return Ok(fail(
                format!("Unknown backend: {backend}"),
                Some(self.state()),
            ));
        }
        let is_cyboman = backend == install::BACKEND_CYBOMAN;
        let _lock = self.lock.lock().await;
        let problem = self.manifest.borrow().problem.clone();
        if !problem.is_empty() {
            return Ok(fail(problem, Some(self.state())));
        }
        let downloading = if is_cyboman {
            self.cyboman_download.borrow().state == Phase::Running
        } else {
            self.download.borrow().state == Phase::Running
        };
        if downloading {
            return Ok(fail(
                "Stop the download before removing cached files.",
                Some(self.state()),
            ));
        }

        let affected: Vec<u64> = self
            .manifest
            .borrow()
            .entries
            .iter()
            .filter(|(_, e)| !e.pending && e.is_cyboman() == is_cyboman)
            .map(|(appid, _)| *appid)
            .collect();
        let folders: Vec<PathBuf> = {
            let manifest = self.manifest.borrow();
            affected
                .iter()
                .filter_map(|id| manifest.entries.get(id))
                .map(|e| paths::path(&e.target_dir))
                .collect()
        };
        remove_leftovers(folders).await;

        let ids = affected.clone();
        let (kept, stuck, warnings) = self
            .change(move |manifest| {
                let (mut kept, mut stuck, mut warnings) = (vec![], vec![], vec![]);
                for appid in ids {
                    let off = install::disable(manifest, appid, "");
                    kept.extend(off.kept);
                    stuck.extend(off.stuck);
                    if let Some(err) = off.error {
                        warnings.push(err);
                    }
                }
                Ok((kept, stuck, warnings))
            })
            .await?;

        let cache_res = if is_cyboman {
            let dir = self.paths.cyboman_dir();
            dk::blocking(move || cyboman::remove_cache(&dir)).await
        } else {
            let path = self.paths.ffx();
            dk::blocking(move || dll::remove_cache(&path)).await
        };
        self.check_library().await;
        if let Err(e) = cache_res {
            let why = format!("Could not remove cached {backend} files ({}).", e.shown());
            error!("{why}");
            return Ok(add(
                fail(why, Some(self.state())),
                json!({
                    "affected": affected,
                    "kept": kept,
                    "stuck": stuck,
                    "warnings": warnings,
                }),
            ));
        }
        if is_cyboman {
            *self.cyboman.borrow_mut() = cyboman::CacheStatus::default();
            *self.cyboman_release.borrow_mut() = None;
            *self.cyboman_download.borrow_mut() = CybomanDownload::new(Phase::Idle);
        } else {
            self.dll_ok.set(false);
            *self.download.borrow_mut() = Download::new(Phase::Idle);
        }
        info!(
            "removed {backend} cache (restored {} game(s), kept={:?}, stuck={:?})",
            affected.len(),
            kept,
            stuck
        );
        Ok(add(
            ok(Some(self.state())),
            json!({
                "affected": affected,
                "kept": kept,
                "stuck": stuck,
                "warnings": warnings,
            }),
        ))
    }

    pub async fn verify_library(self: Rc<Self>, (): ()) -> Result<Value, Error> {
        self.check_library().await;
        self.scan_and_follow().await?;
        Ok(ok(Some(self.state())))
    }

    pub async fn enable_game(
        self: Rc<Self>,
        (appid, current, variant, force_pe_mismatch): (u64, String, String, bool),
    ) -> Result<Value, Error> {
        let _lock = self.lock.lock().await;
        let problem = self.manifest.borrow().problem.clone();
        if !problem.is_empty() {
            return Ok(fail(problem, Some(self.state())));
        }
        const NOT_FOUND: &str = "Game not found; rescan the library.";
        if self.found_in(appid).is_none() {
            return Ok(fail(NOT_FOUND, None));
        }
        if !install::ALL_VARIANTS.contains(&variant.as_str()) {
            return Ok(fail(
                format!("Unknown FSR4 variant: {variant}"),
                Some(self.state()),
            ));
        }
        let is_native = variant == install::VARIANT_OFFICIAL_LITE;
        if is_native {
            if !(self.dll_ok.get() && self.paths.shim().is_file()) {
                return Ok(fail("Download the AMD FSR4 DLL first.", None));
            }
        } else if !self.cyboman.borrow().ready {
            return Ok(fail("Download the Cyboman RDNA 2 overrides first.", None));
        }
        let Some(gpu) = self.gpu.borrow().clone() else {
            let why = "No Steam Deck GPU was found, or its details could not be read.";
            return Ok(fail(why, None));
        };
        if gpu.model.is_none() {
            return Ok(fail(gpu_unsupported(&gpu), None));
        }
        let mut folder = self.still_in(appid);
        if folder.is_none() {
            self.scan().await?;
            folder = self.still_in(appid);
        }
        let Some(folder) = folder else {
            return Ok(fail(NOT_FOUND, Some(self.state())));
        };
        let sources = VariantSources {
            native: is_native.then(|| Sources {
                shim: self.paths.shim(),
                ffx: self.paths.ffx(),
                gpu,
            }),
            cyboman_cache_dir: (!is_native).then(|| self.paths.cyboman_dir()),
            cyboman_tag: self.cyboman.borrow().tag.clone(),
            force_pe_mismatch,
        };
        let (auto, watermark) = {
            let settings = self.settings.borrow();
            (settings.auto_launch_options, settings.watermark)
        };
        let launcher_target = self
            .games
            .borrow()
            .iter()
            .find(|g| g.appid == appid)
            .and_then(|g| g.launcher_target.clone());
        let before = self.manifest.borrow().entries.get(&appid).cloned();
        remove_leftovers(vec![paths::path(&folder)]).await;
        let (target, options, var_owned) = (folder.clone(), current.clone(), variant.clone());
        let result = self
            .change(move |manifest| {
                Ok(install::enable_variant_with_launcher(
                    manifest,
                    appid,
                    &target,
                    &var_owned,
                    &sources,
                    &options,
                    auto,
                    watermark,
                    launcher_target.as_ref(),
                ))
            })
            .await?;

        match result {
            Ok((options, warning)) => {
                let folder = paths::shown(&folder);
                info!(
                    "enabled FSR4 ({variant}) for {appid} in {}",
                    self.tilde(&folder)
                );
                let mut answer = add(ok(Some(self.state())), json!({"launch_options": options}));
                if let Some(w) = warning {
                    answer = add(answer, json!({"warning": w}));
                }
                Ok(answer)
            }
            Err(EnableError::PeMismatch {
                detected,
                expected,
                message,
            }) => {
                warn!("enable {appid} ({variant}) PE mismatch: {message}");
                Ok(add(
                    fail(message, Some(self.state())),
                    json!({
                        "pe_mismatch": true,
                        "detected_version": detected,
                        "expected_version": expected,
                    }),
                ))
            }
            Err(EnableError::Other(e)) if e.is_refusal() => {
                warn!("enable {appid} ({variant}): {}", e.message());
                let answer = fail(e.message(), Some(self.state()));
                let gone = !self.manifest.borrow().entries.contains_key(&appid);
                Ok(match before.filter(|_| gone) {
                    Some(entry) => {
                        let options = install::restored_options(&entry, &current);
                        add(answer, json!({"launch_options": options}))
                    }
                    None => answer,
                })
            }
            Err(EnableError::Other(e)) => Err(e),
        }
    }

    pub async fn disable_game(
        self: Rc<Self>,
        (appid, options): (u64, String),
    ) -> Result<Value, Error> {
        let _lock = self.lock.lock().await;
        let problem = self.manifest.borrow().problem.clone();
        if !problem.is_empty() {
            return Ok(fail(problem, Some(self.state())));
        }
        let before = self.manifest.borrow().entries.get(&appid).cloned();
        let folder = before.as_ref().map(|e| paths::path(&e.target_dir));
        remove_leftovers(folder.into_iter().collect()).await;
        let walked = self.scanned.get();
        let just_walked = walked.is_some_and(|at| at.elapsed() < JUST_WALKED);
        if before.is_some()
            && self.still_in(appid).is_none()
            && !(just_walked && self.found_in(appid).is_none())
            && let Err(e) = self.scan().await
        {
            warn!("disable {appid}: the game was not looked for again: {e}");
        }
        let (found, current) = (self.found_in(appid), options.clone());
        let off = self
            .change(move |manifest| {
                if let Some(found) = found {
                    install::follow(manifest, appid, &found);
                }
                Ok(install::disable(manifest, appid, &current))
            })
            .await;
        let off = match (off, before) {
            (Ok(off), _) => off,
            (Err(e), Some(before)) if self.entry_on(appid).is_none() => {
                error!("disable {appid}: {e}");
                let restored = install::restored_options(&before, &options);
                let answer = fail(dk::rpc::UNEXPECTED, Some(self.state()));
                return Ok(add(answer, json!({"launch_options": restored})));
            }
            (Err(e), _) => return Err(e),
        };
        info!("disabled FSR4 for {appid}, kept={:?}", off.kept);
        let answer = match &off.error {
            Some(error) => fail(error, Some(self.state())),
            None => ok(Some(self.state())),
        };
        Ok(add(answer, json!(off)))
    }

    pub async fn launch_options_saved(
        self: Rc<Self>,
        (appid, saved): (u64, String),
    ) -> Result<Value, Error> {
        {
            let _lock = self.lock.lock().await;
            let mut manifest = self.manifest.borrow_mut();
            let entry = manifest.entries.get_mut(&appid);
            let saved = install::strip(&saved);
            let Some(applied) = entry
                .and_then(|e| e.launch_applied.as_mut())
                .filter(|applied| *applied != saved)
            else {
                return Ok(ok(None));
            };
            warn!(
                "launch options of {appid}: Steam kept {}, not {}",
                self.tilde(&format!("{saved:?}")),
                self.tilde(&format!("{applied:?}"))
            );
            *applied = saved.to_owned();
            if let Err(e) = manifest.save() {
                error!("the launch options Steam kept were not saved: {e}");
            }
        }
        let why = "Steam did not keep the new launch options, so FSR4 may not load. Turn the game off and on again, \
                   or add the launch option by hand.";
        Ok(fail(why, Some(self.state())))
    }

    fn entry_on(&self, appid: u64) -> Option<Entry> {
        let manifest = self.manifest.borrow();
        manifest.entries.get(&appid).filter(|e| !e.pending).cloned()
    }

    pub async fn session_started(self: Rc<Self>, (appid,): (u64,)) -> Result<Value, Error> {
        let entry = self.entry_on(appid);
        let managed = entry.is_some();
        let is_native = entry.as_ref().is_some_and(|e| !e.is_cyboman());
        if let Some(entry) = entry {
            if is_native {
                self.sessions.borrow_mut().insert(appid, now());
            }
            let marker = if entry.is_cyboman() {
                install::UPSCALER_DLL
            } else {
                install::SHIM
            };
            let ours = paths::path(&entry.target_dir).join(marker);
            if ours.try_exists().is_ok_and(|there| !there)
                && let Err(e) = self.clone().scan_games(()).await
            {
                warn!("session of {appid}: the game was not looked for again: {e}");
            }
        }
        let watch = is_native && self.settings.borrow().session_toast;
        Ok(add(ok(None), json!({"managed": managed, "watch": watch})))
    }

    pub async fn session_check(self: Rc<Self>, (appid,): (u64,)) -> Result<Value, Error> {
        let manifest = self.manifest.borrow();
        let entry = manifest.entries.get(&appid).filter(|e| !e.is_cyboman());
        let status = entry.and_then(install::read_status);
        let start = self.sessions.borrow().get(&appid).copied();
        let running = install::running_model(status.as_ref(), start);
        Ok(add(ok(None), json!({"running": running})))
    }

    pub async fn session_ended(
        self: Rc<Self>,
        (appid, launch_options): (u64, Option<String>),
    ) -> Result<Value, Error> {
        let Some(entry) = self.entry_on(appid) else {
            return Ok(add(ok(None), json!({"managed": false})));
        };
        let answer = |verdict: &str, reason: &str| {
            let fields = json!({"managed": true, "verdict": verdict, "reason": reason});
            Ok(add(ok(None), fields))
        };
        if entry.is_cyboman() {
            let (verdict, reason) = install::cyboman_verdict(&entry);
            return answer(verdict, &reason);
        }
        let Some(start) = self.sessions.borrow_mut().remove(&appid) else {
            return answer(
                "unknown",
                "The game started before FSR4 Injector was loaded; play again to check FSR4.",
            );
        };
        let status = install::read_status(&entry);
        let (mut verdict, mut reason) = match &entry.launcher_config {
            Some(cfg) => install::external_session_verdict(status.as_ref(), start, cfg),
            None => {
                let managed = entry.launch_applied.is_some();
                install::session_verdict(status.as_ref(), start, launch_options.as_deref(), managed)
            }
        };
        {
            let _lock = self.lock.lock().await;
            let mut manifest = self.manifest.borrow_mut();
            if let Some(entry) = manifest.entries.get_mut(&appid) {
                let missed = match verdict {
                    "missed" => entry.missed.unwrap_or(0).saturating_add(1),
                    _ => 0,
                };
                entry.missed = Some(missed);
                if missed >= 2 {
                    verdict = "failed";
                    reason += " It happened twice in a row.";
                }
                match verdict {
                    "failed" => {
                        let reason = reason.clone();
                        let since = start;
                        entry.failed = Some(Failure { since, reason });
                    }
                    "missed" => {}
                    _ => entry.failed = None,
                }
                if let Some(status) = status.as_ref().filter(|_| verdict == "ok") {
                    entry.verified = Some(Fingerprint::of(status, &self.paths.os_release));
                }
            }
            if let Err(e) = manifest.save() {
                error!("the session's result was not saved: {e}");
            }
        }
        if verdict == "failed" {
            let status = status.map_or("none".into(), |s| self.tilde(s.raw.trim()));
            warn!("FSR4 not active for {appid}: {reason} status={status}");
        }
        answer(verdict, &reason)
    }

    async fn change<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Manifest) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let mut manifest = self.manifest.borrow().clone();
        #[cfg(test)]
        let work = tests::on_trial(work);
        let (manifest, result) = dk::blocking(move || {
            let result = dk::caught(|| work(&mut manifest));
            Ok((manifest, result))
        })
        .await?;
        *self.manifest.borrow_mut() = manifest;
        result
    }

    pub fn games_set_up(&self) -> usize {
        self.manifest.borrow().entries.len()
    }

    pub fn unload(&self) {
        self.cancel.borrow().cancel();
        self.cyboman_cancel.borrow().cancel();
        self.updates.close();
    }
}

async fn remove_leftovers(folders: Vec<PathBuf>) {
    let work = move || {
        Ok(install::remove_leftovers(
            folders.iter().map(PathBuf::as_path),
        ))
    };
    let removed = dk::blocking(work).await.unwrap_or(0);
    if removed > 0 {
        info!("removed {removed} leftover temp file(s) from game folders");
    }
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

#[cfg(test)]
pub(crate) mod tests;
