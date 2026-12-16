// SPDX-License-Identifier: BSD-3-Clause
// About and Updates page components for Steam Deck (adapted from DeckyKit shared/frontend/about.tsx).
import { ConfirmModal, Field, Navigation, PanelSection, PanelSectionRow, showModal, ToggleField } from "@decky/ui";
import { ReactNode, useEffect, useRef, useState } from "react";
import { ActionButton, Chevron, colors, Icon, infoRow } from "./ui";

/** dk_update's check answer (DeckyKit D2). */
export interface UpdateCheck {
  ok: boolean;
  current_version: string;
  latest_version?: string;
  update_available: boolean;
  published_at?: string;
  body?: string;
  html_url?: string;
  asset?: { name: string; size: number; download_url: string; hash?: string };
  download_available: boolean;
  asset_name?: string;
  size?: number;
  /** The release ZIP, its SHA-256 and plugin.json's name, for Decky's badge. */
  url?: string;
  sha256?: string;
  plugin?: string;
  checked_at?: number;
  no_release?: boolean;
  /** A newer release's body (STANDARD §7 Markdown), shown as text by ReleaseNotes. */
  notes?: string;
  /** Why a newer release cannot be downloaded yet (e.g. no verified ZIP). */
  message?: string;
  error?: string;
}

export interface UpdateDownload { ok: boolean; path?: string; version?: string; sha256?: string; plugin?: string; error?: string }

/** dk_update's answer as it is, or wrapped as D2 state ({ok, error, state}). */
type Answer<T> = T | { ok: boolean; error?: string; state?: Omit<T, "ok" | "error"> };
export interface UpdateClient {
  check(): Promise<Answer<UpdateCheck>>;
  download(expectedVersion: string): Promise<Answer<UpdateDownload>>;
}

interface UpdateState {
  busy: "check" | "download" | null;
  check?: UpdateCheck;
  download?: UpdateDownload;
  error?: string;
  /** Automatic checks (and Decky's badge) are on. */
  auto: boolean;
  /** The user hid UpdateBanner for good. */
  bannerHidden: boolean;
}

// Per plugin, in the frontend ("1"/"0"): no name or blocked storage means the default, for this session only.
const AUTO_KEY = "dk-updates-auto:", BANNER_KEY = "dk-updates-banner-hidden:";
const readFlag = (key: string, name: string, fallback: boolean) => {
  try { const value = name ? localStorage.getItem(key + name) : null; return value === null ? fallback : value === "1"; } catch { return fallback; }
};
const writeFlag = (key: string, name: string, on: boolean) => {
  if (name) try { localStorage.setItem(key + name, on ? "1" : "0"); } catch { /* this session only */ }
};

const unwrap = <T extends { ok: boolean; error?: string }>(answer: Answer<T> | null | undefined): T | undefined =>
  !answer || typeof answer !== "object" ? undefined
    : "state" in answer && answer.state && typeof answer.state === "object"
      ? { ...answer.state, ok: answer.ok, error: answer.error } as T : answer as T;

/** What a failed request says: Decky rejects with an Error or a plain string. */
const reason = (error: unknown, fallback = "The update request failed. Try again.") => (typeof error === "string" ? error
  : error && typeof error === "object" && "message" in error ? String(error.message) : "").trim() || fallback;

// Decky's backend as its own frontend calls it.
type Loader = { call(route: string, ...args: unknown[]): Promise<unknown> };
const loader = () => {
  const backend = (window as unknown as { DeckyBackend?: Loader }).DeckyBackend;
  if (!backend?.call) throw new Error("Decky's settings are not available.");
  return backend;
};

/** Decky's install-from-ZIP route (not plugin API): it only opens Decky's confirmation; 2 = update. */
const askDecky = async ({ path, plugin, version, sha256 }: UpdateDownload) => {
  try {
    await loader().call("utilities/install_plugin", `file://${path}`, plugin, version, sha256, 2);
  } catch {
    throw new Error("Decky's install window could not be opened. Install the ZIP by hand.");
  }
};

type Badge = { name: string; hash: string; artifact: string };
type DeckyState = {
  setUpdates(updates: Map<string, Badge>): void;
  dkBadges?: Map<string, Badge>;
  publicState(): { updates?: Map<string, Badge> | null; frozenPlugins?: string[] };
};
// Decky's list of pending updates (not plugin API): Decky fills it from the selected store only and replaces it often,
// so ours are added to every write. Keep dkBadges' shape across plugins, left in place.
const badge = (plugin: string, entry?: Badge) => {
  try {
    const state = (window as unknown as { DeckyPluginLoader?: { deckyState?: DeckyState } }).DeckyPluginLoader?.deckyState;
    if (!state) return;
    let ours = state.dkBadges;
    if (!ours) {
      const badges = ours = state.dkBadges = new Map<string, Badge>();
      const set = state.setUpdates.bind(state);
      state.setUpdates = updates => {
        const frozen = state.publicState().frozenPlugins ?? [];
        const all = new Map(updates);
        badges.forEach((value, name) => { if (!frozen.includes(name)) all.set(name, value); });
        set(all);
      };
    }
    const all = new Map(state.publicState().updates ?? []);
    if (ours.has(plugin) && all.get(plugin) === ours.get(plugin)) all.delete(plugin);
    if (entry) ours.set(plugin, entry); else ours.delete(plugin);
    state.setUpdates(all);
  } catch {
    // Another Decky: the banner and About still offer the update; the console says the badge is gone.
    console.warn(`[${plugin}] updates.badge_failed`);
  }
};

/** How often a watched controller looks whether its daily check is due. */
export const UPDATE_WATCH_MS = 15 * 60_000;

/** A request belongs to the plugin instance: switching pages or closing the QAM keeps its progress, and dispose()
 *  keeps old requests away from a reloaded plugin. `log` names the plugin in console warnings. */
export class UpdateController {
  private state: UpdateState;
  private listeners = new Set<() => void>();
  private closed = false;
  private nextAuto = 0;
  private timer?: ReturnType<typeof setInterval>;
  private badged?: string;
  constructor(private client: UpdateClient, private log = "") {
    this.state = { busy: null, auto: readFlag(AUTO_KEY, log, true), bannerHidden: readFlag(BANNER_KEY, log, false) };
  }
  getSnapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  dispose() {
    if (this.timer !== undefined) clearInterval(this.timer);
    if (this.badged) badge(this.badged);
    this.closed = true;
    this.listeners.clear();
  }
  /** From definePlugin: check now and daily while loaded, so Decky's badge needs no open panel. */
  watch() {
    if (this.closed || this.timer !== undefined) return;
    this.timer = setInterval(() => void this.auto(), UPDATE_WATCH_MS);
    void this.auto();
  }
  private publish(state: UpdateState) {
    if (this.closed) return;
    this.state = state;
    this.listeners.forEach(listener => listener());
  }
  /** The banner's own check: quiet, only when automatic checks are on and the last one is old enough. */
  async auto() {
    if (this.state.auto && Date.now() >= this.nextAuto) await this.run("check", undefined, true);
  }
  private revealNext: "update" | "notes" | null = null;
  private revealUntil = 0;
  private opener?: { open(): void; at: number };
  /** The next UpdateSection to mount (within 10 s) puts the focus on its update button or its What's new row. */
  reveal(target: "update" | "notes" = "update") { this.revealNext = target; this.revealUntil = Date.now() + 10_000; }
  takeReveal() {
    const next = Date.now() < this.revealUntil ? this.revealNext : null;
    this.revealNext = null;
    return next;
  }
  /** UpdateBanner's way to the plugin's About page, while it is mounted. */
  setOpener(open?: () => void) { this.opener = open && { open, at: Date.now() }; }
  /** After the notes dialog (opened at `since`) the QAM opens again, sometimes with the plugin mounted afresh on its
   *  main page: a banner mounted since then opens About on What's new; else, after 0.5 s, `row` (still there) takes
   *  the focus back. Gives up after 3 s. */
  async returnToNotes(since: number, row: () => HTMLElement | null) {
    for (let i = 0; i < 30 && !this.closed; i++) {
      if (this.opener && this.opener.at >= since) { this.reveal("notes"); this.opener.open(); return; }
      if (i >= 5 && row()?.isConnected) { row()!.focus(); return; }
      await new Promise(resolve => setTimeout(resolve, 100));
    }
  }
  /** Decky's badge from a check: the newer release with its ZIP, or none. */
  private showBadge(check: UpdateCheck) {
    const { plugin, latest_version: name, sha256: hash, url: artifact } = check;
    if (!plugin) return;
    this.badged = plugin;
    badge(plugin, check.update_available && check.download_available && name && hash && artifact
      ? { name, hash, artifact } : undefined);
  }
  /** The toggle: off stops automatic checks and takes Decky's badge away; on puts back the badge of the last check
   *  and checks when one is due. */
  setAuto(on: boolean) {
    if (this.closed) return;
    writeFlag(AUTO_KEY, this.log, on);
    this.publish({ ...this.state, auto: on });
    if (!on && this.badged) badge(this.badged);
    if (on && this.state.check) this.showBadge(this.state.check);
    if (on) void this.auto();
  }
  /** The second toggle: no UpdateBanner on the main page, for good; About and Decky's badge still offer the update. */
  setBannerHidden(hidden: boolean) {
    if (this.closed) return;
    writeFlag(BANNER_KEY, this.log, hidden);
    this.publish({ ...this.state, bannerHidden: hidden });
  }
  /** `expected`: the version the Update/Download button showed; another one means the check changed meanwhile. */
  async run(kind: "check" | "download", expected = this.state.check?.latest_version, quiet = false) {
    if (this.closed || this.state.busy) return;
    const offer = this.state.check;
    if (kind === "download" && (!offer?.update_available || !offer.download_available || !expected
      || offer.latest_version !== expected)) return;
    this.publish({ ...this.state, busy: kind, error: quiet ? this.state.error : undefined });
    if (kind === "check") this.nextAuto = Date.now() + 10 * 60_000;
    try {
      if (kind === "check") {
        const result = unwrap(await this.client.check());
        if (!result?.ok) throw new Error(result?.error || "Could not check GitHub releases. Try again.");
        // An answer without the release facts must not read as "Up to date".
        if (typeof result.update_available !== "boolean") throw new Error("GitHub sent no release details. Try again.");
        this.nextAuto = Date.now() + 24 * 3_600_000;
        if (!this.closed && this.state.auto) this.showBadge(result);
        this.publish({ ...this.state, check: result, error: undefined,
          download: this.state.download?.version === result.latest_version ? this.state.download : undefined });
      } else {
        const result = unwrap(await this.client.download(expected!));
        if (!result?.ok || !result.path || !result.sha256 || !result.plugin || result.version !== expected) {
          throw new Error(result?.error || "Could not confirm the downloaded ZIP. Try again.");
        }
        this.publish({ ...this.state, download: result });
        if (!this.closed) await askDecky(result);
      }
    } catch (error) {
      if (this.log && !this.closed) console.warn(`[${this.log}] updates.${kind}_failed`);
      // A failed re-check the user asked for must not keep offering the previous result's download.
      if (!quiet) this.publish({ ...this.state, check: kind === "check" ? undefined : this.state.check,
        error: reason(error) });
    } finally {
      this.publish({ ...this.state, busy: null });
    }
  }
}

/** A path inside the home folder as ~/…: the full path names the user. */
export const homePath = (path: string, home = "") => {
  const base = home.replace(/\/+$/, "");
  return base && path.startsWith(`${base}/`) ? `~/${path.slice(base.length + 1)}` : path;
};

export const INSTALL_HINT = "Confirm the update in Decky's window. No window? Turn on Developer mode in Decky settings → General, then use Developer → Install plugin from ZIP.";

/** [label, detail] of UI.md §3's table for the last successful check; before one, the installed version. */
export function updateStatus(check: UpdateCheck | undefined, installed: string, auto = false): [string, string?] {
  if (!check) return [`Installed version ${installed}`,
    auto ? "Checked automatically once a day." : "Check for updates when you need them."];
  if (check.no_release) return ["No public release yet"];
  if (check.update_available) {
    if (!check.download_available) return ["New release found", check.message
      ? `Version ${check.latest_version}: ${check.message.replace(/\.$/, "")}. Check again later.`
      : `Version ${check.latest_version} has no plugin ZIP yet. Check again later.`];
    const size = check.size && check.size > 0 ? ` (${(check.size / 1048576).toFixed(1)} MB)` : "";
    return ["Update available", `Version ${check.latest_version}${size}.`];
  }
  return check.latest_version && check.latest_version !== installed ? ["No newer release"] : ["Up to date"];
}

// **bold**, `code` and [text](link) inside one line of release notes; the rest stays as written.
const INLINE = /\*\*(.+?)\*\*|`([^`]+)`|\[([^\]]+)\]\([^)]*\)/g;
function inline(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  for (let m = INLINE.exec(text); m; m = INLINE.exec(text)) {
    out.push(text.slice(last, m.index),
      m[1] !== undefined ? <b key={m.index}>{m[1]}</b> : m[2] !== undefined ? <code key={m.index}>{m[2]}</code> : m[3]);
    last = m.index + m[0].length;
  }
  out.push(text.slice(last));
  return out;
}

const ONE_LINE = { whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" } as const;

/** A release's notes (the CHANGELOG format of STANDARD §7) as one element per heading or entry. `compact`: no heading
 *  rows, each entry on one line led by its category's emoji, at most `max` entries; `more` when some were left out. */
function noteRows(text: string, max = Infinity, compact = false) {
  const rows: ReactNode[] = [];
  let mark = "•", more = false;
  for (const line of text.split("\n").map(line => line.trim()).filter(Boolean)) {
    const head = /^#{1,6}\s+(.*)$/.exec(line), item = /^[-*+]\s+(.*)$/.exec(line);
    if (compact && head) {
      const first = head[1].split(/\s/)[0];
      mark = /[\p{L}\p{N}]/u.test(first) ? "•" : first;  // "### ✨ Added" → ✨
      continue;
    }
    if (rows.length >= max) { more = true; break; }
    const key = rows.length;
    rows.push(head ? <div key={key} style={{ fontWeight: "bold", marginTop: key ? 6 : 0 }}>{inline(head[1])}</div>
      : <div key={key} style={compact ? ONE_LINE : item ? { paddingLeft: 12, textIndent: -12 } : undefined}>
        {item ? `${compact ? mark : "•"} ` : ""}{inline(item ? item[1] : line)}</div>);
  }
  return { rows, more };
}

// QuickAccessTab.Decky (999 on Decky 3.3): older @decky/ui versions of some plugins do not export the enum.
const DECKY_TAB = 999;

/** All of a release's notes in Decky's dialog (the QAM shows a few lines); `closed` runs however it is closed. */
const showNotes = (version: string, notes: string, closed: () => void) => showModal(
  <ConfirmModal strTitle={`What's new in ${version}`} strDescription={<ReleaseNotes text={notes} />} strOKButtonText="Close"
    bAlertDialog />, undefined, { strTitle: `What's new in ${version}`, fnOnClose: closed });

/** A release's notes in one block; compact as in noteRows, then "…" for what was left out. */
export function ReleaseNotes({ text, max = Infinity, compact = false }: { text: string; max?: number; compact?: boolean }) {
  const { rows, more } = noteRows(text, max, compact);
  return <div>{rows}{more && <div>…</div>}</div>;
}

// A subscription, not useSyncExternalStore: the plugins' vm test harness has only the classic hooks.
function useUpdates(controller: UpdateController) {
  const [view, setView] = useState(controller.getSnapshot);
  useEffect(() => {
    setView(controller.getSnapshot());
    return controller.subscribe(() => setView(controller.getSnapshot()));
  }, [controller]);
  return view;
}

/** The top of a plugin's main page while a newer release with a ZIP is out: one green row, all of it a button that
 *  opens the plugin's About page (`onOpen`), where UpdateSection takes the focus on its update button. */
export function UpdateBanner({ controller, onOpen }: { controller: UpdateController; onOpen(): void }) {
  const view = useUpdates(controller);
  useEffect(() => { void controller.auto(); }, [controller]);
  useEffect(() => {
    controller.setOpener(onOpen);
    return () => controller.setOpener();
  }, [controller, onOpen]);
  const offer = view.check, latest = offer?.latest_version;
  if (view.bannerHidden || !offer?.update_available || !offer.download_available || !latest) return null;
  return <PanelSection>
    <PanelSectionRow>
      <div style={{ border: `1px solid ${colors.ok}`, background: colors.okSurface, borderRadius: 6, padding: "0 10px" }}>
        <Field label={<span style={{ color: colors.ok }}>Update available</span>} icon={<span style={{ color: colors.ok }}>
          <Icon><path d="M12 4v11m-5-5 5 5 5-5M5 20h14" /></Icon></span>}
          description={view.download?.path ? `Version ${latest} is ready to install` : `Version ${latest} · see what's new`}
          bottomSeparator="none" verticalAlignment="center" childrenLayout="inline" childrenContainerWidth="min"
          focusable highlightOnFocus onActivate={() => { controller.reveal(); onOpen(); }}><Chevron /></Field>
      </div>
    </PanelSectionRow>
  </PanelSection>;
}

/** The updater: status, Check for updates, Update to X (then Install X), the error and the saved ZIP. `install` replaces the hint. */
export function UpdateSection({ controller, version, home = "", install = INSTALL_HINT }:
  { controller: UpdateController; version: string; home?: string; install?: string }) {
  const view = useUpdates(controller);
  const button = useRef<HTMLDivElement>(null);
  const notesRow = useRef<HTMLDivElement>(null);
  // Opened from the banner: the D-pad starts on the update button (after PageHeader's own focus, so this one wins).
  useEffect(() => {
    const target = controller.takeReveal();
    if (target === "update") button.current?.querySelector<HTMLElement>("button, .DialogButton")?.focus();
    if (target === "notes") notesRow.current?.focus();
  }, [controller]);
  const offer = view.check, latest = offer?.latest_version;
  // A check of another version drops the download (run()); a failed check keeps it on screen.
  const saved = view.download?.path ? view.download : undefined;
  const [label, detail]: [string, ReactNode?] = saved?.path
    ? [`${saved.version} downloaded`, <><div style={{ overflowWrap: "anywhere" }}>Saved to {homePath(saved.path, home)}.</div>
      <div style={{ marginTop: 6 }}>{install}</div></>]
    : updateStatus(offer, offer?.current_version || version, view.auto);
  return <PanelSection title="Updates">
    {infoRow(label, detail)}
    {offer?.update_available && offer.notes && latest && <>
      <PanelSectionRow><Field ref={notesRow} label={`What's new in ${latest}`}
        description={<ReleaseNotes text={offer.notes} max={4} compact />} childrenLayout="inline"
        childrenContainerWidth="min" focusable highlightOnFocus onActivate={() => {
          const opened = Date.now();
          showNotes(latest, offer.notes!, () => {
            // The dialog hides the QAM: open it again, on this row (UpdateBanner reopens About if Decky remounted).
            Navigation?.OpenQuickAccessMenu?.(DECKY_TAB);
            void controller.returnToNotes(opened, () => notesRow.current);
          });
        }}>
        <Chevron />
      </Field></PanelSectionRow>
    </>}
    <PanelSectionRow><ActionButton disabled={view.busy !== null} onClick={() => void controller.run("check")}>
      {view.busy === "check" ? "Checking GitHub…" : "Check for updates"}
    </ActionButton></PanelSectionRow>
    {offer?.update_available && offer.download_available && latest && <PanelSectionRow><div ref={button}>
      <ActionButton disabled={view.busy !== null} onClick={() => void controller.run("download", latest)}>
        {view.busy === "download" ? "Downloading ZIP…" : saved ? `Install ${latest}` : `Update to ${latest}`}
      </ActionButton>
    </div></PanelSectionRow>}
    {view.error && infoRow("Could not complete", <div role="alert">{view.error}</div>)}
    <PanelSectionRow><ToggleField label="Check automatically" checked={view.auto} onChange={on => controller.setAuto(on)}
      description="Once a day. A newer version shows at the top of the main page and in Decky's plugin list." />
    </PanelSectionRow>
    <PanelSectionRow><ToggleField label="Hide update banner" checked={view.bannerHidden}
      onChange={hidden => controller.setBannerHidden(hidden)}
      description="No banner at the top of the main page. Updates stay here and in Decky's plugin list." />
    </PanelSectionRow>
  </PanelSection>;
}

/**
 * The About page: the plugin's name, `Version X` and one sentence on what it does;
 * Author (XenoSlug · license · source, then license notes); credits; updates at the bottom.
 */
export function AboutPage({ name, version, description, license, source, notes, credits = [], children, updates, home, install }: {
  name: string; version: string; description: string; license: string; source?: string; notes?: string;
  credits?: Array<[string, string]>; children?: ReactNode; updates?: UpdateController; home?: string; install?: string;
}) {
  return <>
    <PanelSection title={name}>
      {infoRow(`Version ${version}`, description)}
      {infoRow("Author", <>{["XenoSlug", license, source].filter(Boolean).join(" · ")}{notes && <div>{notes}</div>}</>)}
      {infoRow("Credits", "Forked from Rayekkk/FSR4Injector · Cyboman RDNA 2 overrides by zgauthier2000/fsr4-shader-performance-overrides")}
      {credits.map(([label, text]) => <div key={label}>{infoRow(label, text)}</div>)}
    </PanelSection>
    {children}
    {updates && <UpdateSection controller={updates} version={version} home={home} install={install} />}
  </>;
}
