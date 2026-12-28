// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// Copyright (c) 2026 Rayek
// Steam Deck Edition modifications Copyright (c) 2026 XenoSlug

// The Quick Access panel: Cyboman RDNA 2 Overrides, Official AMD Lite baseline, per-game variant selection,
// launch options, and the About page with updates.
import { useQuickAccessVisible } from "@decky/api";
import { DropdownItem, Field, Focusable, PanelSection, PanelSectionRow } from "@decky/ui";
import { FC, ReactNode, useCallback, useEffect, useState } from "react";
import { INSTALL_HINT, UpdateBanner, UpdateController, UpdateSection } from "@rayek/deckykit/frontend/about";
import {
  applyWatermark, cancelCybomanDownload, cancelDownload, checkCybomanRelease, checkForUpdates, cybomanProgress,
  disableGame, downloadCyboman, downloadDll, downloadProgress, enableGame, Game, getState, performUpdate,
  readLaunchOptions, removeBackendCache, saveLaunchOptions, scanGames, setSetting, State, StateResult, VariantId,
  verifyLibrary,
} from "./api";
import {
  ANTICHEAT_WARNING, copyText, CYBOMAN_ONLINE_WARNING, hasLaunchOptionsPlugin, hasRadvCswave32, isCybomanVariant,
  isLossyVariant, isNonSteam, LOSSY_TRADEOFF_WARNING, MB, offerToLaunchOptionsPlugin, onlineStatus,
  RADV_CSWAVE32_WARNING, SIGNER_WARNING, steamName, VARIANT_BY_ID, VARIANTS, VERDICT_LABEL,
} from "./shared";
import { errorText } from "@rayek/deckykit/frontend/result";
import {
  ActionButton, colors, confirmAction, infoRow, notify, PageHeader, SectionLink, statusPlaceholder, Switch,
  useKeptState,
} from "@rayek/deckykit/frontend/ui";

const NAME = "FSR4 Injector";

// The QAM remounts the panel on every open, also while a change of many games runs. What the panel shows of the backend
// and of that change is kept here: a panel opened again renders the last state at once and follows the change.
interface Shared {
  state: State | null;
  busy: number | null;  // the app id of the game being changed, -1 for all of them
  bulk: { kind: "on" | "off" | "repair"; text: string } | null;
  failed: Record<string, string>;
}
let shared: Shared = { state: null, busy: null, bulk: null, failed: {} };
let show: ((s: Shared) => void) | null = null;  // the open panel's
const share = (change: Partial<Shared>) => {
  shared = { ...shared, ...change };
  show?.(shared);
};
const setState = (state: State) => share({ state });
const setBusy = (busy: Shared["busy"]) => share({ busy });
const setBulk = (bulk: Shared["bulk"]) => share({ bulk });
const mark = (at: string | number, text = "") => share({ failed: { ...shared.failed, [at]: text } });

// Opening the panel scans the library again, so new games show up without a button. Never sooner than this after the
// last scan ended: a walk of every game folder is disk work, also on an SD card and during a game. The backend scans
// when the plugin loads, so the time counts from there.
const SCAN_AGAIN = 60_000;
let lastScan = performance.now();  // not the clock, which can jump back at boot
let scan: Promise<StateResult> | null = null;  // running now; a panel opened meanwhile waits for the same one
const scanLibrary = () => (scan ??= scanGames().finally(() => { scan = null; lastScan = performance.now(); }));

// One updater per plugin load: a check or download keeps running while the QAM is closed or the page changes.
let updates: UpdateController | null = null;
const updater = () => (updates ??= new UpdateController(
  { check: checkForUpdates, download: performUpdate, channels: true },
  "fsr4injector",
));
export const watchUpdates = () => updater().watch();
export const closeUpdates = () => { updates?.dispose(); updates = null; };

// A failed change, under the control it belongs to, until that control's next outcome or the panel closes.
const failure = (text?: string): ReactNode => text ? <div style={{ color: colors.error }}>{text}</div> : null;

const badgeStyle = (border: string, bg: string, fg: string) => ({
  display: "inline-block",
  fontSize: "11px",
  lineHeight: "1.2",
  padding: "2px 6px",
  borderRadius: "4px",
  border: `1px solid ${border}`,
  backgroundColor: bg,
  color: fg,
  marginRight: "6px",
  marginTop: "4px",
});

const cybomanStageText = (stage: string) => {
  if (stage === "checking") return "Checking GitHub release…";
  if (stage === "downloading_7z") return "Downloading Cyboman (.7z)…";
  if (stage === "extracting_7z") return "Extracting .7z variants…";
  if (stage === "downloading_zip") return "Downloading Cyboman (.zip fallback)…";
  if (stage === "extracting_zip") return "Extracting .zip variants…";
  return "Downloading Cyboman RDNA 2…";
};

export const Content: FC = () => {
  const visible = useQuickAccessVisible();
  const [{ state, busy, bulk, failed }, setShown] = useState(shared);
  const [scanning, setScanning] = useState(false);
  const [scanResult, setScanResult] = useState("");
  const [error, setError] = useState("");
  const [liveRadv, setLiveRadv] = useState<Record<number, boolean>>({});
  const [amdExpanded, setAmdExpanded] = useState(false);
  const [cybomanChecking, setCybomanChecking] = useState(false);
  const [cybomanCheckMsg, setCybomanCheckMsg] = useState("");
  const [page, setPage] = useKeptState<"about" | null>("page", null);
  const [left, setLeft] = useState(false);

  useEffect(() => {
    show = setShown;
    setShown(shared);  // what changed since this render
    return () => {
      if (show !== setShown) return;
      show = null;
      // Shown until now, and it may not be true at the next opening. While a change runs its failures stay for that one.
      if (shared.busy === null) share({ failed: {} });
    };
  }, []);

  // An answer's state replaces the panel's; a failed call keeps the last state and says why: a toast titled `title`
  // and, with `at`, a line under that control. Any state that arrives is current, so it ends a failed refresh's message.
  const take = useCallback(<R extends StateResult>(r: R, title?: string, at?: string | number): R => {
    if (r.state) {
      for (const g of r.state.games) g.name = steamName(g);
      setState(r.state);
      setError("");
    }
    if (!r.ok && title) notify(title, r.error ?? "Failed");
    if (at !== undefined) mark(at, r.ok ? "" : r.error ?? "Failed");
    return r;
  }, []);

  const refresh = useCallback(async () => {
    const r = take(await getState());
    if (!r.ok) setError(r.error ?? "Failed");
    return r;
  }, [take]);

  // quiet: nobody asked for this scan and the games found before stay on screen, so a failure is only in the log
  const rescan = useCallback(async (manual: boolean, quiet = false) => {
    setScanning(true);
    if (manual) setScanResult("");
    const r = take(await scanLibrary(), quiet ? undefined : NAME, manual ? "rescan" : undefined);
    if (manual && r.state) {
      const found = r.state.games.filter(g => !g.missing).length;
      setScanResult(`Found ${found} compatible game${found === 1 ? "" : "s"}.`);
    }
    setScanning(false);
  }, [take]);

  // getState is instant and the list it brings is shown while the library is scanned.
  const load = useCallback(async () => {
    const r = await refresh();
    if (!r.ok) return;
    if (!r.state?.scanned) rescan(false);
    else if (scan || performance.now() - lastScan >= SCAN_AGAIN) rescan(false, true);
  }, [refresh, rescan]);
  useEffect(() => { load(); }, [load]);

  // Poll Official AMD Lite download progress
  useEffect(() => {
    if (state?.download.state !== "running") return;
    const t = setInterval(async () => {
      const r = await downloadProgress();
      if (!r.ok || !r.download || !shared.state) return;
      if (r.download.state === "running") {
        setState({ ...shared.state, download: r.download, dll_ready: !!r.dll_ready });
      } else {
        refresh();
      }
    }, 500);
    return () => clearInterval(t);
  }, [state?.download.state, refresh]);

  // Poll Cyboman RDNA 2 download progress
  useEffect(() => {
    if (state?.cyboman?.download.state !== "running") return;
    const t = setInterval(async () => {
      const r = await cybomanProgress();
      if (!r.ok || !r.download || !shared.state) return;
      if (r.download.state === "running") {
        setState({
          ...shared.state,
          cyboman: { ...shared.state.cyboman, download: r.download, ready: !!r.cyboman_ready },
        });
      } else {
        refresh();
      }
    }, 500);
    return () => clearInterval(t);
  }, [state?.cyboman?.download.state, refresh]);

  const startDownload = async () => {
    if (state) setState({ ...state, download: { ...state.download, state: "running", done: 0 } });
    const r = take(await downloadDll(), "AMD FSR4 download failed");
    // No state in the answer (the backend is gone): end the "running" set above, on whatever state is the last by now.
    if (!r.state && shared.state?.download.state === "running") {
      setState({
        ...shared.state,
        download: { ...shared.state.download, state: "error", error: r.error ?? "Failed" },
      });
    }
  };

  const startCybomanDownload = async () => {
    setCybomanCheckMsg("");
    if (state) {
      setState({
        ...state,
        cyboman: {
          ...state.cyboman,
          download: { ...state.cyboman.download, state: "running", done: 0, stage: "checking", error: "" },
        },
      });
    }
    const r = take(await downloadCyboman(), "Cyboman download failed");
    if (!r.state && shared.state?.cyboman?.download.state === "running") {
      setState({
        ...shared.state,
        cyboman: {
          ...shared.state.cyboman,
          download: { ...shared.state.cyboman.download, state: "error", stage: "", error: r.error ?? "Failed" },
        },
      });
    }
  };

  const checkCyboman = async () => {
    setCybomanChecking(true);
    setCybomanCheckMsg("");
    const r = take(await checkCybomanRelease(), NAME, "cyboman_check");
    if (r.ok && r.state) {
      const latest = r.state.cyboman.latest_tag;
      setCybomanCheckMsg(
        r.state.cyboman.update_available
          ? `Update available: ${latest}`
          : latest
            ? `Up to date (${latest})`
            : "Release checked.",
      );
    }
    setCybomanChecking(false);
  };

  const applyVariant = async (game: Game, variant: VariantId, forcePeMismatch = false): Promise<boolean> => {
    try {
      const isExternal = game.launcher === "heroic";
      const current = isExternal ? "" : await readLaunchOptions(game.appid);
      if (!isExternal) {
        if (hasRadvCswave32(current)) setLiveRadv(m => ({ ...m, [game.appid]: true }));
        else if (liveRadv[game.appid]) setLiveRadv(m => ({ ...m, [game.appid]: false }));
      }

      const res = variant === "off"
        ? take(await disableGame(game.appid, current), game.name, game.appid)
        : take(await enableGame(game.appid, current, variant, forcePeMismatch), game.name, game.appid);

      // A failed turn-on can still hand back options (a game that was on lost its files): saved, then false.
      let done = res.ok;
      if (!isExternal && res.launch_options !== undefined && res.launch_options !== current) {
        done = take(await saveLaunchOptions(game.appid, res.launch_options), game.name, game.appid).ok && done;
      }
      if (res.warning) notify(game.name, res.warning);
      if (!res.ok) {
        mark(game.appid, res.error ?? "Failed");  // the options saved must not clear why the change failed
        if (res.pe_mismatch && !forcePeMismatch) {
          const detected = res.detected_version || "unknown";
          const expected = res.expected_version || "4.1.1.2740";
          confirmAction(
            `Unexpected ${game.name} DLL version`,
            `Found amd_fidelityfx_upscaler_dx12.dll version ${detected}, expected ${expected} (FSR 4.1.1). ` +
              "Swapping an incompatible version can crash the game. Swap anyway?",
            "Swap anyway",
            () => { void selectVariant(game, variant, true); },
            { destructive: true },
          );
        }
        return false;
      }
      if (res.kept?.length) notify(game.name, `Left files you changed in place: ${res.kept.join(", ")}`);
      if (res.stuck?.length) {
        notify(game.name, `Could not delete ${res.stuck.join(", ")}; the plugin tries again the next time it starts`);
        return false;
      }
      return done;
    } catch (e) {
      notify(game.name, errorText(e));
      mark(game.appid, errorText(e));
      return false;
    }
  };

  const selectVariant = async (game: Game, variant: VariantId, forcePeMismatch = false) => {
    setBusy(game.appid);
    await applyVariant(game, variant, forcePeMismatch);
    setBusy(null);
  };

  const canCybomanNow = (s: State) => s.cyboman.ready && !!s.gpu?.model && !s.error;
  const canNativeNow = (s: State) => s.dll_ready && s.shim_ready && !!s.gpu?.model && !s.error;

  const pickBulkVariant = (s: State, g: Game): VariantId | null => {
    const cyboReady = canCybomanNow(s);
    const nativeReady = canNativeNow(s);
    const peOk = !g.upscaler_version || g.upscaler_version === s.cyboman.expected_pe_version;
    if (cyboReady && g.cyboman_eligible && peOk) return "4.1.2l-exact";
    if (nativeReady && g.native_eligible !== false && g.ffx_by_amd !== false) return "official-lite";
    return null;
  };

  const runRemoveCache = async (backend: "cyboman" | "native") => {
    if (!state) return;
    const isCybo = backend === "cyboman";
    const label = isCybo ? "Cyboman RDNA 2" : "Official AMD Lite";
    const failKey = isCybo ? "cyboman_remove" : "amd_remove";
    const targets = state.games.filter(g => g.enabled && (g.backend ?? "native") === backend);
    setBusy(-1);
    let restored = 0;
    let failedCount = 0;
    for (const [i, g] of targets.entries()) {
      setBulk({ kind: "off", text: `${i + 1}/${targets.length}` });
      if (await applyVariant(g, "off")) restored++;
      else failedCount++;
    }
    setBulk(null);
    const res = take(await removeBackendCache(backend), NAME, failKey);
    if (res.ok) {
      if (isCybo) setCybomanCheckMsg("");
      const extra: string[] = [];
      if (targets.length) extra.push(`restored ${restored} of ${targets.length} game${targets.length === 1 ? "" : "s"}`);
      if (failedCount || res.kept?.length || res.stuck?.length) {
        extra.push("check warnings above for kept or pending files");
      }
      if (res.warnings?.length) extra.push(res.warnings.join(" "));
      notify(NAME, `Removed ${label} downloaded files${extra.length ? ` (${extra.join("; ")})` : ""}.`);
    }
    setBusy(null);
  };

  const confirmRemoveCache = (backend: "cyboman" | "native") => {
    if (!state) return;
    const isCybo = backend === "cyboman";
    const label = isCybo ? "Cyboman RDNA 2" : "Official AMD Lite";
    const count = state.games.filter(g => g.enabled && (g.backend ?? "native") === backend).length;
    const eulaNote = isCybo ? "" : " Re-downloading requires accepting the AMD Software EULA again.";
    const body = count === 0
      ? `No games currently use ${label}. Remove its downloaded files?${eulaNote}`
      : `${count} game${count === 1 ? "" : "s"} currently using ${label} will be turned off and restored first, ` +
        `then the downloaded ${label} files will be removed.${eulaNote}`;
    confirmAction(
      `Remove ${label} files?`,
      body,
      "Remove",
      () => { void runRemoveCache(backend); },
      { destructive: true },
    );
  };

  const applyAll = async (on: boolean) => {
    if (!state) return;
    const candidates = state.games.filter(g => (on ? !g.enabled && !g.anticheat : g.enabled));
    const targets = on ? candidates.filter(g => onlineStatus(g.appid) === "offline" && pickBulkVariant(state, g)) : candidates;
    const skipped = candidates.length - targets.length;
    let ok = 0;
    setBusy(-1);
    for (const [i, g] of targets.entries()) {
      setBulk({ kind: on ? "on" : "off", text: `${i + 1}/${targets.length}` });
      const targetVariant = on ? pickBulkVariant(state, g) : "off";
      if (targetVariant && await applyVariant(g, targetVariant)) ok++;
    }
    setBulk(null);
    setBusy(null);
    const failedGames = targets.length - ok;
    const games = (n: number) => `${n} game${n === 1 ? "" : "s"}`;
    notify(NAME, (on ? `FSR4 turned on in ${games(ok)}.` : `${games(ok)} restored to how they were.`) +
      (failedGames ? ` ${games(failedGames)} could not be changed; see the messages above.` : "") +
      (skipped ? ` Skipped as online, anti-cheat, unsigned, or missing FidelityFX SDK 2.x / PE match: ${games(skipped)}.` : ""));
  };

  const repairAll = async () => {
    setBusy(-1);
    try {
      const next = take(await verifyLibrary(), NAME, "repair").state;
      if (!next) return;
      const enabled = next.games.filter(g => g.enabled);
      const targets = enabled.filter(g => !g.missing);
      const missing = enabled.length - targets.length;
      const needsNative = targets.some(g => (g.backend ?? "native") === "native");
      const needsCyboman = targets.some(g => g.backend === "cyboman");
      if (needsNative && !next.dll_ready) {
        const damaged = "Official AMD FSR4 library is missing or damaged. Download it again before repairing.";
        notify(NAME, damaged);
        mark("repair", damaged);
        return;
      }
      if (needsCyboman && !next.cyboman.ready) {
        const damaged = "Cyboman RDNA 2 cache is missing or damaged. Download it again before repairing.";
        notify(NAME, damaged);
        mark("repair", damaged);
        return;
      }
      let ok = 0;
      for (const [i, g] of targets.entries()) {
        setBulk({ kind: "repair", text: `${i + 1}/${targets.length}` });
        const variant: VariantId = g.variant && g.variant !== "off" ? g.variant : "official-lite";
        if (await applyVariant(g, variant)) ok++;
      }
      notify(NAME, `Repaired ${ok} of ${targets.length} game${targets.length === 1 ? "" : "s"}.` +
        (missing ? ` Skipped as not found: ${missing} game${missing === 1 ? "" : "s"}.` : ""));
    } finally {
      setBulk(null);
      setBusy(null);
    }
  };

  const setWatermark = async (on: boolean) => {
    setBusy(-1);
    try {
      const saved = take(await setSetting("watermark", on), NAME, "watermark");
      // A failed save answers with the old setting: nothing to apply to the games.
      const games = saved.ok ? saved.state?.games ?? [] : [];
      for (const g of games.filter(g => g.enabled && !g.missing && g.managed_options)) {
        try {  // one game Steam does not answer for must not leave the rest with the old setting
          const isExternal = g.launcher === "heroic";
          const current = isExternal ? "" : await readLaunchOptions(g.appid);
          const res = take(await applyWatermark(g.appid, current), g.name, g.appid);
          if (res.warning) notify(g.name, res.warning);
          if (!isExternal && res.ok && res.launch_options !== undefined && res.launch_options !== current) {
            take(await saveLaunchOptions(g.appid, res.launch_options), g.name, g.appid);
          }
        } catch (e) {
          notify(g.name, errorText(e));
          mark(g.appid, errorText(e));
        }
      }
    } catch (e) {
      notify(NAME, errorText(e));
      mark("watermark", errorText(e));
    }
    setBusy(null);
    await refresh();  // only this state says which games still have the watermark
  };

  const copy = async (text: string) =>
    notify(NAME, (await copyText(text)) ? `Copied: ${text}` : "Copying is not available here.");

  const navigate = (next: "about" | null) => {
    setLeft(page === "about");
    setPage(next);
  };

  if (!state) return <>
    {statusPlaceholder({ title: NAME, label: `${NAME} unavailable`, error, onRetry: () => { setError(""); load(); } })}
    {/* A plugin that cannot start can still be updated. */}
    {error && <UpdateSection controller={updater()} version={__PLUGIN_VERSION__} />}
  </>;

  if (page === "about") return <Focusable onCancelActionDescription="Back" onCancelButton={e => {
    e.preventDefault();
    e.stopPropagation();
    navigate(null);
  }}>
    <PageHeader title="About" back={NAME} onBack={() => navigate(null)} focus={visible} />
    <PanelSection title={NAME}>
      {infoRow(
        `Version ${state.version}`,
        "Steam Deck (Van Gogh / RDNA 2) FSR 4.1.2 Variant Manager integrating Cyboman RDNA 2 overrides and Official AMD Lite.",
      )}
      {infoRow("Author", <>
        {"XenoSlug · GPL-3.0-or-later · github.com/XenoSlug/FSR4Injector-Deck"}
        <div>Modified Steam Deck Edition of Rayek&apos;s FSR4 Injector (not made or supported by Rayek).</div>
        <div>Shim (amdxc64.dll) is LGPL-2.1+. Downloaded Cyboman builds are GPL-2.0; Official AMD download is subject to AMD&apos;s EULA.</div>
      </>)}
      {infoRow(
        "Credits",
        "Forked from Rayekkk/FSR4Injector & DeckyKit-RS · Cyboman RDNA 2 overrides by zgauthier2000/fsr4-shader-performance-overrides",
      )}
    </PanelSection>
    <UpdateSection controller={updater()} version={state.version} home={state.home}
      install={`${INSTALL_HINT} Your games stay set up.`} />
  </Focusable>;

  const settings = state.settings;
  const dl = state.download;
  const cybo = state.cyboman;
  const cyboDl = cybo.download;
  const gpu = state.gpu;
  const canCyboman = canCybomanNow(state);
  const canNative = canNativeNow(state);
  const watermark = (settings.auto_launch_options && settings.watermark) ||
    state.games.some(g => g.enabled && !g.missing && g.watermark);
  const pci = gpu ? `1002:${gpu.device.toString(16).padStart(4, "0")}` : "";
  const showAmdDetails = amdExpanded || dl.state === "running" || dl.state === "error";
  const hasBulkOnTarget = bulk?.kind === "on" ||
    state.games.some(g => !g.enabled && !g.anticheat && onlineStatus(g.appid) === "offline" && !!pickBulkVariant(state, g));

  const gameOptions = (g: Game) => {
    const opts = [{ data: "off" as VariantId, label: VARIANT_BY_ID.off.label }];
    const includeCybo = !g.missing && ((g.cyboman_eligible && canCyboman) || g.backend === "cyboman" || isCybomanVariant(g.variant));
    if (includeCybo) {
      for (const v of VARIANTS) {
        if (v.cyboman) opts.push({ data: v.id, label: v.label });
      }
    }
    const includeNative = !g.missing && ((g.native_eligible !== false && canNative) || g.variant === "official-lite");
    if (includeNative) {
      opts.push({ data: "official-lite", label: VARIANT_BY_ID["official-lite"].label });
    }
    return opts;
  };

  const gameList = (title: string, games: Game[], hint: string) => (
    <PanelSection title={title}>
      {games.length === 0 && (!state.scanned || scanning ? infoRow("Scanning your library…")
        : infoRow(`No compatible ${title.replace("Non-", "non-")} found`, hint))}
      {games.map(g => {
        const selected: VariantId = g.enabled ? (g.variant ?? "official-lite") : "off";
        const opts = gameOptions(g);
        const radvWarn = g.radv_cswave32 || !!liveRadv[g.appid];
        const isOnline = !g.anticheat && onlineStatus(g.appid) === "online";
        const peMismatch = !g.missing && !!g.cyboman_eligible && !!g.upscaler_version
          && g.upscaler_version !== cybo.expected_pe_version && g.backend !== "cyboman";
        return (
          <PanelSectionRow key={g.appid}>
            <DropdownItem
              label={g.name}
              layout="below"
              menuLabel={`${g.name} — FSR4 Variant`}
              rgOptions={opts}
              selectedOption={selected}
              disabled={busy !== null || state.error !== "" || (!g.enabled && (!gpu?.model || opts.length <= 1))}
              onChange={opt => void selectVariant(g, opt.data as VariantId)}
              description={<>
                {(g.launcher || g.optiscaler_detected || radvWarn || peMismatch) && (
                  <div>
                    {g.launcher === "heroic" && (
                      <span style={badgeStyle(colors.accent, colors.surface, colors.accent)}>
                        Heroic
                      </span>
                    )}
                    {g.optiscaler_detected && (
                      <span style={badgeStyle(colors.accent, colors.surface, colors.accent)}>OptiScaler detected</span>
                    )}
                    {peMismatch && (
                      <span style={badgeStyle(colors.warning, colors.warningSurface, colors.warning)}>
                        {`PE ${g.upscaler_version} ≠ ${cybo.expected_pe_version}`}
                      </span>
                    )}
                    {radvWarn && (
                      <span style={badgeStyle(colors.warning, colors.warningSurface, colors.warning)}>
                        RADV cswave32 warning
                      </span>
                    )}
                  </div>
                )}
                {g.launcher === "heroic" && (
                  <div style={{ color: colors.muted }}>
                    Overrides &amp; watermarks are managed in Heroic (GamesConfig), not Steam Launch Options.
                  </div>
                )}
                {g.missing ? <div>{g.reason}</div> : g.enabled && <div>{`${VERDICT_LABEL[g.verdict]}. ${g.reason}`}</div>}
                {!g.enabled && !g.cyboman_eligible && canCyboman && (
                  <div style={{ color: colors.muted }}>
                    Cyboman needs {`amd_fidelityfx_upscaler_dx12.dll`} (FidelityFX SDK 2.x).
                  </div>
                )}
                {isLossyVariant(selected) && (
                  <div style={{
                    color: colors.warning,
                    backgroundColor: colors.warningSurface,
                    padding: "4px 6px",
                    borderRadius: "4px",
                    marginTop: "4px",
                  }}>
                    {LOSSY_TRADEOFF_WARNING}
                  </div>
                )}
                {radvWarn && <div style={{ color: colors.warning, marginTop: "4px" }}>{RADV_CSWAVE32_WARNING}</div>}
                {g.ffx_by_amd === false && g.backend !== "cyboman" && !(g.enabled && g.verdict === "ok")
                  && (!g.cyboman_eligible || !canCyboman || canNative) && (
                  <div style={{ color: colors.warning, marginTop: "4px" }}>{SIGNER_WARNING}</div>
                )}
                {isOnline && <div style={{ color: colors.error, marginTop: "4px" }}>{CYBOMAN_ONLINE_WARNING}</div>}
                {g.anticheat && <div style={{ color: colors.error, marginTop: "4px" }}>{ANTICHEAT_WARNING}</div>}
                {failure(failed[g.appid])}
              </>}
            />
          </PanelSectionRow>
        );
      })}
    </PanelSection>
  );

  return (
    <>
      <UpdateBanner controller={updater()} onOpen={() => navigate("about")} />
      <PanelSection title="Cyboman RDNA 2 Overrides">
        {error && infoRow("Could not refresh", <>Showing what was last read.{failure(error)}</>)}
        {state.error && infoRow("Games cannot be changed", failure(state.error))}
        {gpu?.model && !gpu.verified && infoRow("Beta", "FSR 4 is not tested on this GPU yet. Report problems on GitHub.")}
        <PanelSectionRow>
          {!gpu ? (
            <Field label="No Steam Deck GPU found" description="FSR4 Injector requires a Steam Deck." />
          ) : gpu.model ? (
            <Field label={`${gpu.arch} GPU`}
              description={`PCI ${pci}. Supports Cyboman RDNA 2 & AMD FSR ${state.recipe.fsr} (${gpu.model_name}).`} />
          ) : (
            <Field label="GPU not supported"
              description={`Only Steam Deck (Van Gogh) is supported by this edition (detected PCI ${pci}).`} />
          )}
        </PanelSectionRow>

        {cyboDl.state === "running" ? (
          <>
            <PanelSectionRow>
              <Field label={cybomanStageText(cyboDl.stage)}>
                {cyboDl.total > 0 ? `${MB(cyboDl.done)} / ${MB(cyboDl.total)}` : "Preparing…"}
              </Field>
            </PanelSectionRow>
            <PanelSectionRow>
              <ActionButton onClick={async () => take(await cancelCybomanDownload())}>Cancel</ActionButton>
            </PanelSectionRow>
          </>
        ) : cybo.ready ? (
          <>
            <PanelSectionRow>
              <Field
                label="Cyboman RDNA 2"
                description={`${cybo.tag ? `${cybo.tag} · ` : ""}2 Lite variants cached (${cybo.extracted_from === "7z" ? ".7z" : ".zip"})${cybo.update_available ? ` · ${cybo.latest_tag} available` : ""}`}
              >
                Ready
              </Field>
            </PanelSectionRow>
            {cyboDl.state === "error" && infoRow("Last attempt failed", cyboDl.error)}
            {cybo.update_available ? (
              <PanelSectionRow>
                <ActionButton disabled={busy !== null} onClick={startCybomanDownload}>
                  {`Update to ${cybo.latest_tag}`}
                </ActionButton>
              </PanelSectionRow>
            ) : (
              <PanelSectionRow>
                <ActionButton
                  disabled={busy !== null || cybomanChecking}
                  onClick={checkCyboman}
                  description={failure(failed.cyboman_check) || cybomanCheckMsg || undefined}
                >
                  {cybomanChecking ? "Checking GitHub…" : "Check Cyboman release"}
                </ActionButton>
              </PanelSectionRow>
            )}
            <PanelSectionRow>
              <ActionButton
                disabled={busy !== null}
                onClick={() => confirmRemoveCache("cyboman")}
                description={failure(failed.cyboman_remove) || "Turns off Cyboman games first and deletes cached variants."}
              >
                Remove downloaded files
              </ActionButton>
            </PanelSectionRow>
          </>
        ) : gpu?.model && (
          <>
            <PanelSectionRow>
              <Field
                label="Cyboman RDNA 2 needed"
                description={`Fetches zgauthier2000 RDNA 2 iGPU builds (${cybo.extractor === "zip" ? ".zip ~100 MB" : `.7z ~9 MB via ${cybo.extractor}, .zip fallback`}). Single-player / offline only (GPL-2.0).`}
              />
            </PanelSectionRow>
            {cyboDl.state === "error" && infoRow("Last attempt failed", cyboDl.error)}
            <PanelSectionRow>
              <ActionButton disabled={busy !== null} onClick={startCybomanDownload}>
                Download Cyboman RDNA 2
              </ActionButton>
            </PanelSectionRow>
          </>
        )}
      </PanelSection>

      <PanelSection title={`Official AMD Lite (${state.recipe.fsr})`}>
        <PanelSectionRow>
          <Field
            label="Official AMD Lite"
            description={`${state.recipe.driver} · baseline for unmodified DX12 FSR 3.1+ games`}
          >
            {state.dll_ready ? "Ready" : "Not downloaded"}
          </Field>
        </PanelSectionRow>
        {!state.shim_ready && infoRow("Plugin files incomplete", "bin/amdxc64.dll is missing. Reinstall the plugin.")}
        {dl.state !== "running" && (gpu?.model || state.dll_ready) && (
          <PanelSectionRow>
            <ActionButton onClick={() => setAmdExpanded(v => !v)}>
              {showAmdDetails ? "Hide Official AMD Lite setup" : "Show Official AMD Lite setup"}
            </ActionButton>
          </PanelSectionRow>
        )}
        {showAmdDetails && (
          state.dll_ready ? (
            <>
              {infoRow("AMD FSR4 DLL", "Verified on disk. Pick Official AMD Lite on any compatible game below.")}
              <PanelSectionRow>
                <ActionButton
                  disabled={busy !== null}
                  onClick={() => confirmRemoveCache("native")}
                  description={failure(failed.amd_remove) || "Turns off Official AMD Lite games first and deletes amdxcffx64.dll (keeps bin/amdxc64.dll shim)."}
                >
                  Remove downloaded files
                </ActionButton>
              </PanelSectionRow>
            </>
          ) : dl.state === "running" ? (
            <>
              <PanelSectionRow>
                <Field label="Downloading from AMD…">{MB(dl.done)} / {MB(dl.total)}</Field>
              </PanelSectionRow>
              <PanelSectionRow>
                <ActionButton onClick={async () => take(await cancelDownload())}>Cancel</ActionButton>
              </PanelSectionRow>
            </>
          ) : gpu?.model ? (
            <>
              <PanelSectionRow>
                <Field
                  label="AMD FSR4 DLL needed"
                  description={`Fetches the unmodified FSR4 library from AMD's ${state.recipe.driver} package (~43 MB). By downloading you accept the AMD Software EULA: ${state.eula_url}`}
                />
              </PanelSectionRow>
              {dl.state === "error" && infoRow("Last attempt failed", dl.error)}
              <PanelSectionRow>
                <ActionButton disabled={busy !== null} onClick={startDownload}>Accept and download</ActionButton>
              </PanelSectionRow>
            </>
          ) : null
        )}
      </PanelSection>

      {gameList("Steam games", state.games.filter(g => !isNonSteam(g)),
        "Install a game with FSR 3.1+, then rescan your library.")}
      {gameList("Non-Steam games", state.games.filter(isNonSteam),
        "Add a Windows game (or Heroic shortcut) with FSR 3.1+ to Steam, then rescan your library.")}

      <PanelSection title="All games">
        <PanelSectionRow>
          <ActionButton disabled={busy !== null || scanning} onClick={() => rescan(true)}
            description={scanning ? undefined : failure(failed.rescan) || scanResult || undefined}>
            {scanning ? "Scanning…" : "Rescan library"}
          </ActionButton>
        </PanelSectionRow>
        {hasBulkOnTarget && (
          <PanelSectionRow>
            <ActionButton disabled={busy !== null} onClick={() => applyAll(true)}
              description="Sets up eligible offline games (4.1.2 Lite — Exact for FSR 4.1.1.2740, else Official AMD Lite). Online, anti-cheat, non-Steam, and unsigned games are skipped.">
              {bulk?.kind === "on" ? `Turning on… ${bulk.text}` : "Turn on FSR4 in offline games"}
            </ActionButton>
          </PanelSectionRow>
        )}
        {state.games.some(g => g.enabled) && (
          <PanelSectionRow>
            <ActionButton disabled={busy !== null} onClick={() => applyAll(false)}
              description="Restores original DLLs and launch options for every game across both backends. Do this before uninstalling.">
              {bulk?.kind === "off" ? `Restoring… ${bulk.text}` : "Turn off FSR4 and restore all games"}
            </ActionButton>
          </PanelSectionRow>
        )}
        {state.games.some(g => g.enabled) && (
          <PanelSectionRow>
            <ActionButton disabled={busy !== null} onClick={repairAll}
              description={<>Re-checks cached DLLs and repairs configured games. Externally modified Cyboman DLLs are flagged, not overwritten. With Add launch option automatically on, also restores launch options.{failure(failed.repair)}</>}>
              {bulk?.kind === "repair" ? `Repairing… ${bulk.text}` : "Repair FSR4 in all games"}
            </ActionButton>
          </PanelSectionRow>
        )}
        <PanelSectionRow>
          <Switch
            label="Tell me when FSR4 runs"
            description={<>A short notification during the game once Official AMD Lite runs FSR 4.{failure(failed.session_toast)}</>}
            checked={settings.session_toast}
            disabled={busy !== null}
            onChange={async on => take(await setSetting("session_toast", on), NAME, "session_toast")}
          />
        </PanelSectionRow>
      </PanelSection>

      <PanelSection title="Launch options">
        <PanelSectionRow>
          <Switch
            label="Add launch option automatically"
            description={<>Manages WINEDLLOVERRIDES / watermarks per game automatically (in Heroic GamesConfig for Heroic shortcuts). Off: leave launch options and Heroic configs alone.{failure(failed.auto_launch_options)}</>}
            checked={settings.auto_launch_options}
            disabled={busy !== null}
            onChange={async on => take(await setSetting("auto_launch_options", on), NAME, "auto_launch_options")}
          />
        </PanelSectionRow>
        <PanelSectionRow>
          <Switch
            label="Show FSR4 watermark"
            description={<>Adds env MLSR-WATERMARK=1 (Cyboman) or FSR_WATERMARK=1 (Official AMD Lite) to managed games.{failure(failed.watermark)}</>}
            checked={watermark}
            disabled={busy !== null || (!settings.auto_launch_options && !watermark)}
            onChange={setWatermark}
          />
        </PanelSectionRow>
        <PanelSectionRow>
          <ActionButton onClick={() => copy(state.copy_options.cyboman_watermark)}
            description={state.copy_options.cyboman_watermark}>
            Copy Cyboman watermark
          </ActionButton>
        </PanelSectionRow>
        <PanelSectionRow>
          <ActionButton onClick={() => copy(state.copy_options.plain)} description={state.copy_options.plain}>
            Copy AMD Lite launch options
          </ActionButton>
        </PanelSectionRow>
        <PanelSectionRow>
          <ActionButton onClick={() => copy(state.copy_options.watermark)} description={state.copy_options.watermark}>
            Copy AMD Lite + watermark
          </ActionButton>
        </PanelSectionRow>
        {hasLaunchOptionsPlugin() && (
          <PanelSectionRow>
            <ActionButton onClick={() => offerToLaunchOptionsPlugin(state.copy_options)}
              description={"Adds FSR4 Injector and watermark options to Decky Launch Options."}>
              Add to Decky Launch Options
            </ActionButton>
          </PanelSectionRow>
        )}
      </PanelSection>

      <PanelSection>
        <SectionLink title="About" description={`Version ${state.version} · updates`} focus={visible && left}
          icon={<><circle cx="12" cy="12" r="9" /><path d="M12 11v6m0-10h.01" /></>} onOpen={() => navigate("about")} />
      </PanelSection>
    </>
  );
};
