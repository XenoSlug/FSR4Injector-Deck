// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
// The panel's real TSX with controlled hooks, RPC calls and timers (DeckyKit's frontend_harness.cjs).
const test = require('node:test');
const assert = require('node:assert/strict');
const { harness, all, find, findText, settle } = require('./frontend_harness.cjs');

const DLO = '~/.dlo/run %command%';
const TOKEN = 'WINEDLLOVERRIDES=amdxc64=n,b';
const game = {
  appid: 1817070,
  name: 'Spider-Man',
  target_dir: '/g',
  anticheat: false,
  enabled: false,
  backend: null,
  variant: 'off',
  release_tag: '',
  native_eligible: true,
  cyboman_eligible: true,
  optiscaler_detected: true,
  upscaler_version: '4.1.1.2740',
  radv_cswave32: false,
  verdict: 'unknown',
  reason: '',
};
const gpuDeck = {
  device: 0x163f,
  family: 144,
  rev: 3,
  arch: 'Steam Deck (Van Gogh)',
  model: 'INT8_LITE',
  model_name: 'INT8 Lite',
  verified: true,
};
const cybomanState = (over = {}) => ({
  ready: true,
  tag: 'dll-2026-11-22',
  extracted_from: '7z',
  latest_tag: '',
  update_available: false,
  extractor: '7z',
  repo: 'zgauthier2000/fsr4-shader-performance-overrides',
  variants: ['4.1.2l-exact', '4.1.2l-lossy'],
  expected_pe_version: '4.1.1.2740',
  download: { state: 'idle', done: 0, total: 0, stage: '', error: '' },
  ...over,
});
const state = (over = {}) => ({
  version: '2.1.0',
  home: '/home/deck',
  dll_ready: true,
  shim_ready: true,
  gpu: gpuDeck,
  error: '',
  recipe: { driver: 'Adrenalin 26.10.1', fsr: '4.1.2', dll_size: 1 },
  eula_url: 'https://x',
  download: { state: 'idle', done: 0, total: 1, error: '' },
  cyboman: cybomanState(over.cyboman),
  scanned: true,
  games: [game],
  settings: { auto_launch_options: true, watermark: false, session_toast: false },
  copy_options: {
    plain: `${TOKEN} %command%`,
    watermark: `${TOKEN} FSR_WATERMARK=1 %command%`,
    cyboman_watermark: 'env MLSR-WATERMARK=1 %command%',
  },
  ...over,
  ...(over.cyboman ? { cyboman: cybomanState(over.cyboman) } : {}),
});
const ok = (s, extra = {}) => ({ ok: true, state: s, ...extra });

/** The panel with a Steam whose launch options read back what was last set (DLO's by default). */
function panel() {
  const options = {}, applied = [], copied = [], steam = {}, modals = [], deckyCalls = [];
  const h = harness({
    ui: {
      showModal: el => { modals.push(el); return el; },
    },
    globals: {
      DeckyBackend: { call: async (...args) => { deckyCalls.push(args); return true; } },
      appStore: {
        GetAppOverviewByAppID: id => ({
          1817070: { store_category: [2, 22] },
          2: { store_category: [2, 28] },
          4: { store_category: [2, 22] },
          5: { store_category: [2, 1, 36, 38] },
          99: { display_name: 'Uninstalled Game' },
        }[id] ?? null),
      },
      SteamClient: {
        Apps: {
          RegisterForAppDetails(appid, fn) {
            if (steam.failRead === appid) throw new Error('Steam did not answer');
            if (steam.stale?.[appid] !== undefined) Promise.resolve().then(() => fn({ strLaunchOptions: steam.stale[appid] }));
            Promise.resolve().then(() => fn({ strLaunchOptions: options[appid] ?? DLO }));
            return { unregister() {} };
          },
          SetAppLaunchOptions(appid, value) {
            applied.push([appid, value]);
            if (!steam.ignoreWrites) options[appid] = value;
          },
        },
        GameSessions: { RegisterForAppLifetimeNotifications(fn) { steam.lifetime = fn; return { unregister() {} }; } },
      },
      navigator: { clipboard: { writeText: async t => { copied.push(t); } } },
    },
  });
  return Object.assign(h, { applied, copied, steam, options, modals, deckyCalls });
}

const pending = (h, name) => h.calls.some(c => c.name === name && !c.settled);
const text = tree => all(tree).flatMap(n => [
  n.props?.label,
  typeof n.props?.description === 'string' ? n.props.description : null,
  ...[].concat(n.props?.children ?? []).filter(c => typeof c === 'string'),
]).filter(Boolean).join(' | ');
const button = (tree, label) => all(tree).find(n => n.type === 'ButtonItem' && [].concat(n.props.children).includes(label));
const toggleOf = (tree, label) => all(tree).find(n => n.type === 'ToggleField' && n.props.label === label);
const dropdownOf = (tree, label) => all(tree).find(n => n.type === 'DropdownItem' && n.props.label === label);

async function open(h, s = state()) {
  h.render();
  h.respond('get_state', ok(s));
  await settle();
  return h.render();
}

test('opens with a spinner once, then renders the last state at once and refreshes underneath', async () => {
  const h = panel();
  assert.ok(find(h.render(), 'Spinner'));
  h.respond('get_state', ok(state()));
  await settle();
  assert.ok(!pending(h, 'scan_games'));
  assert.match(text(h.render()), /Spider-Man/);
  const tree = h.remount();
  assert.ok(!find(tree, 'Spinner'));
  assert.match(text(tree), /Spider-Man/);
});

test('a backend that does not answer shows Try again and keeps updates reachable', async () => {
  const h = panel();
  h.render();
  h.fail('get_state');
  await settle();
  let tree = h.render();
  assert.ok(findText(find(tree, 'Field', 'FSR4 Injector unavailable'), 'backend gone'));
  assert.ok(button(tree, 'Check for updates'));
  button(tree, 'Try again').props.onClick();
  await settle();
  assert.ok(find(h.render(), 'Spinner'));
  h.respond('get_state', ok(state()));
  await settle();
  tree = h.render();
  assert.match(text(tree), /Spider-Man/);
});

test('a failed refresh keeps the last state on screen and says it could not refresh', async () => {
  const h = panel();
  await open(h);
  const tree = h.remount();
  assert.match(text(tree), /Spider-Man/);
  h.fail('get_state');
  await settle();
  assert.ok(find(h.render(), 'Field', 'Could not refresh'));
});

test('per-game variant selector, badges, lossy warning, and PE mismatch modal', async () => {
  const h = panel();
  const flagged = { ...game, radv_cswave32: true, upscaler_version: '4.0.0.1' };
  let tree = await open(h, state({ games: [flagged] }));
  const dd = dropdownOf(tree, 'Spider-Man');
  assert.equal(dd.props.selectedOption, 'off');
  assert.deepEqual([...dd.props.rgOptions.map(o => o.data)], ['off', '4.1.2l-exact', '4.1.2l-lossy', 'official-lite']);
  assert.deepEqual([...dd.props.rgOptions.map(o => o.label)], [
    'Off',
    '4.1.2 Lite — Exact (Recommended)',
    '4.1.2 Lite — Lossy',
    'Official AMD Lite',
  ]);
  assert.ok(findText(dd.props.description, 'OptiScaler detected'));
  assert.ok(findText(dd.props.description, 'RADV cswave32 warning'));
  assert.ok(findText(dd.props.description, 'PE 4.0.0.1'));

  dd.props.onChange({ data: '4.1.2l-exact', label: '4.1.2 Lite — Exact (Recommended)' });
  await settle();
  const call = h.respond('enable_game', {
    ok: false, error: 'PE mismatch', pe_mismatch: true, detected_version: '4.0.0.1', expected_version: '4.1.1.2740',
    state: state({ games: [flagged] }),
  });
  assert.deepEqual(call.args, [1817070, DLO, '4.1.2l-exact', false]);
  await settle();
  assert.equal(h.modals.length, 1);
  h.modals[0].props.onOK();
  await settle();
  const forced = h.respond('enable_game', ok(state({
    games: [{ ...flagged, enabled: true, backend: 'cyboman', variant: '4.1.2l-lossy', verdict: 'ok', reason: 'Cyboman 4.1.2l-lossy active.' }],
  }), { launch_options: DLO }));
  assert.deepEqual(forced.args, [1817070, DLO, '4.1.2l-exact', true]);
  await settle();
  tree = h.render();
  assert.ok(findText(dropdownOf(tree, 'Spider-Man').props.description, '4.1.2 Lite — Lossy'));

  // Legacy Cyboman manifest entry still exposes only the 4 choices so it can be switched or turned Off
  tree = await open(panel(), state({
    games: [{ ...game, enabled: true, backend: 'cyboman', variant: 'exact', verdict: 'ok', reason: 'Cyboman exact active.' }],
  }));
  assert.deepEqual([...dropdownOf(tree, 'Spider-Man').props.rgOptions.map(o => o.data)],
    ['off', '4.1.2l-exact', '4.1.2l-lossy', 'official-lite']);
});

test('Steam and non-Steam games are two lists with DropdownItems', async () => {
  const h = panel();
  const witcher = { ...game, appid: 3816576258, name: 'Witcher (GOG)', cyboman_eligible: false, optiscaler_detected: false };
  let tree = await open(h, state({ games: [game, witcher] }));
  const sections = all(tree).filter(n => n.type === 'PanelSection').map(n => n.props.title);
  assert.deepEqual(sections.slice(2, 5), ['Steam games', 'Non-Steam games', 'All games']);
  assert.deepEqual([...dropdownOf(tree, 'Witcher (GOG)').props.rgOptions.map(o => o.data)], ['off', 'official-lite']);

  dropdownOf(tree, 'Witcher (GOG)').props.onChange({ data: 'official-lite', label: 'Official AMD Lite' });
  await settle();
  assert.deepEqual(h.respond('enable_game', ok(state({
    games: [game, { ...witcher, enabled: true, backend: 'native', variant: 'official-lite' }],
  }), { launch_options: `${TOKEN} ${DLO}` })).args, [3816576258, DLO, 'official-lite', false]);
  await settle();

  assert.ok(find(await open(panel(), state({ games: [witcher] })), 'Field', 'No compatible Steam games found'));
  assert.ok(findText(find(await open(panel(), state({ games: [game] })), 'Field', 'No compatible non-Steam games found'),
    'Add a Windows game'));
});

test('missing game uses Steam display name and is skipped by Rescan count and Repair', async () => {
  const h = panel();
  const missing = { ...game, appid: 99, name: 'App 99', enabled: true, backend: 'native', variant: 'official-lite', missing: true, reason: 'Not found.' };
  const tree = await open(h, state({ games: [game, missing] }));
  assert.ok(dropdownOf(tree, 'Uninstalled Game'));
  assert.deepEqual([...dropdownOf(tree, 'Uninstalled Game').props.rgOptions.map(o => o.data)], ['off']);

  button(tree, 'Rescan library').props.onClick();
  await settle();
  h.respond('scan_games', ok(state({ games: [game, missing] })));
  await settle();
  assert.equal(button(h.render(), 'Rescan library').props.description, 'Found 1 compatible game.');

  button(h.render(), 'Repair FSR4 in all games').props.onClick();
  await settle();
  h.respond('verify_library', ok(state({ games: [game, missing] })));
  await settle();
  assert.match(h.toasts.at(-1).body, /Skipped as not found: 1 game/);
});

test('a backend still scanning says so; Rescan gives feedback', async () => {
  const h = panel();
  await open(h, state({ scanned: false, games: [] }));
  assert.match(text(h.render()), /Scanning your library/);
  h.respond('scan_games', ok(state()));
  await settle();
  button(h.render(), 'Rescan library').props.onClick();
  assert.ok(button(h.render(), 'Scanning…').props.disabled);
  h.respond('scan_games', ok(state({ games: [game, { ...game, appid: 2, name: 'E33' }] })));
  await settle();
  assert.equal(button(h.render(), 'Rescan library').props.description, 'Found 2 compatible games.');
});

test('download failures without state end running status cleanly', async () => {
  const h = panel();
  const tree = await open(h, state({ cyboman: { ready: false, tag: '' } }));
  button(tree, 'Download Cyboman RDNA 2').props.onClick();
  await settle();
  assert.ok(button(h.render(), 'Cancel'));
  h.fail('download_cyboman');
  await settle();
  assert.ok(button(h.render(), 'Download Cyboman RDNA 2'));
});

test('Turn on offline games skips anti-cheat, online, unsigned and unknown games; Turn off all restores every game', async () => {
  const h = panel();
  const games = [
    { ...game, enabled: true, backend: 'cyboman', variant: '4.1.2l-exact', verdict: 'ok' },
    { ...game, appid: 2, name: 'E33' },
    { ...game, appid: 3, name: 'Anti-cheat', anticheat: true },
    { ...game, appid: 4, name: 'Hitman', cyboman_eligible: false, optiscaler_detected: false },
    { ...game, appid: 5, name: 'Online', cyboman_eligible: false, optiscaler_detected: false },
    { ...game, appid: 6, name: 'Unsigned', ffx_by_amd: false, cyboman_eligible: false, optiscaler_detected: false },
  ];
  const tree = await open(h, state({ games }));
  button(tree, 'Turn on FSR4 in offline games').props.onClick();
  await settle();
  assert.deepEqual(h.respond('enable_game', ok(state({ games }), { launch_options: DLO })).args, [2, DLO, '4.1.2l-exact', false]);
  await settle();
  assert.deepEqual(h.respond('enable_game', ok(state({ games }), { launch_options: `${TOKEN} ${DLO}` })).args, [4, DLO, 'official-lite', false]);
  await settle();
  h.respond('launch_options_saved', ok(state({ games })));
  await settle();
  assert.match(h.toasts.at(-1).body, /turned on in 2 games\..*Skipped.*2 games/);

  button(h.render(), 'Turn off FSR4 and restore all games').props.onClick();
  await settle();
  h.respond('disable_game', ok(state({ games }), { launch_options: DLO, stuck: ['amdxc64.dll'] }));
  await settle();
  assert.ok(h.toasts.some(t => /Could not delete amdxc64\.dll/.test(t.body)));
  assert.match(h.toasts.at(-1).body, /1 game could not be changed/);
});

test('About page credits Steam Deck Edition without Rayek store and supports Stable/Beta update channel', async () => {
  const h = panel();
  let tree = await open(h);
  const aboutRow = find(tree, 'Field', 'About');
  aboutRow.props.onActivate();
  await settle();
  // Drain UpdateBanner's automatic daily check so Check for updates is idle
  h.respond('check_for_updates', {
    ok: true, current_version: '2.1.0', latest_version: '2.1.0', update_available: false, download_available: false,
  });
  await settle();
  tree = h.render();
  assert.match(text(tree), /Modified Steam Deck Edition of Rayek/);
  assert.ok(!button(tree, "Use Rayek's store"));
  assert.ok(dropdownOf(tree, 'Update channel'));
  button(tree, 'Check for updates').props.onClick();
  await settle();
  const call = h.respond('check_for_updates', {
    ok: true, current_version: '2.1.0', latest_version: '2.2.0', update_available: true,
    download_available: true, size: 2 * 2 ** 20, notes: '### ✨ Added\n- **Updater:** channels.',
  });
  assert.deepEqual(call.args, ['stable']);
  await settle();
  assert.match(text(h.render()), /Update available \| Version 2\.2\.0/);
  button(h.render(), 'Update to 2.2.0').props.onClick();
  await settle();
  assert.deepEqual(h.respond('perform_update', {
    ok: true, path: '/home/deck/Downloads/FSR4Injector-2.2.0.zip', sha256: 'ab', plugin: 'FSR4 Injector', version: '2.2.0',
  }).args, ['2.2.0', 'stable']);
  await settle();
  assert.deepEqual(h.deckyCalls.at(-1), [
    'utilities/install_plugin', 'file:///home/deck/Downloads/FSR4Injector-2.2.0.zip', 'FSR4 Injector', '2.2.0', 'ab', 2,
  ]);
});

test('non-AMD signed FidelityFX DLL warns for Official AMD Lite unless Cyboman is active or Official Lite ran ok', async () => {
  const h = panel();
  const games = [
    { ...game, appid: 4, name: 'Rayman', ffx_by_amd: false, cyboman_eligible: false },
    { ...game, appid: 2, name: 'Lucky', ffx_by_amd: false, enabled: true, backend: 'native', variant: 'official-lite', verdict: 'ok' },
    { ...game, appid: 6, name: 'Cybo', ffx_by_amd: false, enabled: true, backend: 'cyboman', variant: '4.1.2l-exact', verdict: 'ok' },
    game,
  ];
  const tree = await open(h, state({ games }));
  const warned = name => all(dropdownOf(tree, name).props.description)
    .some(n => n.props?.style?.color && findText(n, "Official AMD Lite probably won't work in this game"));
  assert.ok(warned('Rayman'));
  assert.ok(!warned('Lucky'));
  assert.ok(!warned('Cybo'));
  assert.ok(!warned('Spider-Man'));
});

test('watermark stays enabled to turn off when a game has it even with auto off, and skips games on failed set_setting', async () => {
  const h = panel();
  const games = [
    { ...game, enabled: true, managed_options: true, watermark: true },
    { ...game, appid: 4, name: 'Other', enabled: true, managed_options: true, watermark: false },
  ];
  const tree = await open(h, state({
    games,
    settings: { auto_launch_options: false, watermark: false, session_toast: false },
  }));
  const wm = toggleOf(tree, 'Show FSR4 watermark');
  assert.equal(wm.props.checked, true);
  assert.equal(wm.props.disabled, false);

  wm.props.onChange(false);
  await settle();
  h.respond('set_setting', { ok: false, error: 'disk full', state: state({ games }) });
  await settle();
  assert.ok(!pending(h, 'apply_watermark'), 'failed set_setting must leave games alone');
  assert.match(text(h.render()), /disk full/);
});

test('watermark: a game Steam does not answer for does not stop the others', async () => {
  const h = panel();
  const games = [
    { ...game, enabled: true, managed_options: true },
    { ...game, appid: 4, name: 'Other', enabled: true, managed_options: true },
  ];
  const tree = await open(h, state({ games }));
  h.steam.failRead = 1817070;
  toggleOf(tree, 'Show FSR4 watermark').props.onChange(true);
  await settle();
  h.respond('set_setting', ok(state({ settings: { auto_launch_options: true, watermark: true, session_toast: false }, games })));
  await settle();
  assert.deepEqual(h.respond('apply_watermark', { ok: true, launch_options: DLO }).args, [4, DLO]);
  await settle();
  assert.match(h.toasts.at(-1).body, /Steam did not answer/);
});

test('GPU line: verified Steam Deck and unsupported GPU hides download prompts', async () => {
  let h = panel();
  let tree = await open(h);
  assert.match(text(tree), /Steam Deck \(Van Gogh\) GPU/);
  h = panel();
  tree = await open(h, state({
    gpu: { ...gpuDeck, model: null, model_name: '' },
    dll_ready: false,
    cyboman: { ready: false, tag: '' },
  }));
  assert.match(text(tree), /GPU not supported/);
  assert.ok(!button(tree, 'Download Cyboman RDNA 2'));
  assert.ok(!button(tree, 'Show Official AMD Lite setup'));
  assert.ok(dropdownOf(tree, game.name).props.disabled);
  assert.ok(!button(tree, 'Turn on FSR4 in offline games'));
});

test('plugin load: SteamOS update notice, and a warning when a session ended without FSR4', async () => {
  const h = panel();
  const plugin = h.exports.default();
  assert.equal(plugin.name, 'FSR4 Injector');
  h.respond('startup_notice', { ok: true, message: 'SteamOS was updated (a → b).' });
  await settle();
  assert.equal(h.toasts.at(-1).body, 'SteamOS was updated (a → b).');
  h.steam.lifetime({ unAppID: 1817070, bRunning: false });
  await settle();
  h.respond('session_ended', { ok: true, managed: true, verdict: 'failed', reason: 'fell back to FSR3' });
  await settle();
  assert.deepEqual([h.toasts.at(-1).title, h.toasts.at(-1).body], ['FSR4 not active', 'fell back to FSR3']);
});

test('per-backend Remove downloaded files confirms, rolls back only that backend, and hides when absent', async () => {
  const cyboGame = { ...game, appid: 1817070, name: 'CyboGame', enabled: true, backend: 'cyboman', variant: '4.1.2l-exact' };
  const amdGame = { ...game, appid: 4, name: 'AmdGame', enabled: true, backend: 'native', variant: 'official-lite' };
  const h = panel();
  let tree = await open(h, state({ games: [cyboGame, amdGame] }));

  // Cyboman section has Remove button directly; AMD setup is collapsed until expanded.
  const cyboRemoveBtns = all(tree).filter(n => n.type === 'ButtonItem' && [].concat(n.props.children).includes('Remove downloaded files'));
  assert.equal(cyboRemoveBtns.length, 1);
  cyboRemoveBtns[0].props.onClick();
  await settle();
  assert.equal(h.modals.length, 1);
  assert.match(String(h.modals[0].props.strDescription), /1 game currently using Cyboman RDNA 2/);
  h.modals[0].props.onOK();
  await settle();
  assert.deepEqual(
    h.respond('disable_game', ok(state({ games: [{ ...cyboGame, enabled: false, backend: null, variant: 'off' }, amdGame] }), {
      launch_options: DLO,
    })).args,
    [1817070, DLO],
  );
  await settle();
  assert.deepEqual(
    h.respond('remove_backend_cache', ok(state({
      games: [{ ...cyboGame, enabled: false, backend: null, variant: 'off' }, amdGame],
      cyboman: { ready: false, tag: '' },
    }), { affected: [1817070], kept: [], stuck: [], warnings: [] })).args,
    ['cyboman'],
  );
  await settle();
  tree = h.render();
  assert.ok(button(tree, 'Download Cyboman RDNA 2'));
  assert.ok(!all(tree).some(n => n.type === 'ButtonItem' && [].concat(n.props.children).includes('Remove downloaded files')));

  // Expand Official AMD Lite and remove it: modal notes AMD EULA and rolls back only AmdGame.
  button(tree, 'Show Official AMD Lite setup').props.onClick();
  await settle();
  tree = h.render();
  button(tree, 'Remove downloaded files').props.onClick();
  await settle();
  assert.equal(h.modals.length, 2);
  assert.match(String(h.modals[1].props.strDescription), /1 game currently using Official AMD Lite/);
  assert.match(String(h.modals[1].props.strDescription), /AMD Software EULA/);
  h.modals[1].props.onOK();
  await settle();
  assert.deepEqual(
    h.respond('disable_game', ok(state({
      cyboman: { ready: false, tag: '' },
      games: [{ ...cyboGame, enabled: false, backend: null, variant: 'off' }, { ...amdGame, enabled: false, backend: null, variant: 'off' }],
    }), { launch_options: DLO })).args,
    [4, DLO],
  );
  await settle();
  assert.deepEqual(
    h.respond('remove_backend_cache', ok(state({
      dll_ready: false,
      cyboman: { ready: false, tag: '' },
      games: [{ ...cyboGame, enabled: false, backend: null, variant: 'off' }, { ...amdGame, enabled: false, backend: null, variant: 'off' }],
    }), { affected: [4], kept: [], stuck: [], warnings: [] })).args,
    ['native'],
  );
  await settle();
  tree = h.render();
  assert.ok(button(tree, 'Accept and download'));
  assert.ok(!button(tree, 'Remove downloaded files'));
});

test('Heroic games show badge and never touch Steam launch options', async () => {
  const h = panel();
  const heroicGame = { ...game, appid: 2500000001, name: 'Heroic AW2', launcher: 'heroic', enabled: false };
  const tree = await open(h, state({ games: [heroicGame] }));
  const rendered = text(tree);
  assert.match(rendered, /Heroic/);
  assert.match(rendered, /not Steam Launch Options/);

  dropdownOf(tree, 'Heroic AW2').props.onChange({ data: 'official-lite' });
  await settle();
  const enabledHeroic = { ...heroicGame, enabled: true, managed_options: true };
  assert.deepEqual(
    h.respond('enable_game', ok(state({ games: [enabledHeroic] }), {
      launch_options: '',
      warning: 'Heroic appears to be running; close it if changes are overwritten on exit.',
    })).args,
    [2500000001, '', 'official-lite', false],
  );
  await settle();
  assert.equal(h.applied.length, 0, 'must not write Steam launch options for Heroic');
  assert.match(h.toasts.at(-1).body, /Heroic appears to be running/);

  toggleOf(tree, 'Show FSR4 watermark').props.onChange(true);
  await settle();
  h.respond('set_setting', ok(state({
    settings: { auto_launch_options: true, watermark: true, session_toast: false },
    games: [enabledHeroic],
  })));
  await settle();
  assert.deepEqual(h.respond('apply_watermark', { ok: true, launch_options: '' }).args, [2500000001, '']);
  await settle();
  h.respond('get_state', ok(state({
    settings: { auto_launch_options: true, watermark: true, session_toast: false },
    games: [enabledHeroic],
  })));
  await settle();
  assert.equal(h.applied.length, 0, 'must not write Steam launch options for Heroic watermark');

  // Remove Official AMD Lite cache: skips read/saveLaunchOptions for Heroic game.
  h.steam.failRead = 2500000001;
  button(h.render(), 'Show Official AMD Lite setup').props.onClick();
  await settle();
  const removeBtns = all(h.render()).filter(n => n.type === 'ButtonItem' && [].concat(n.props.children).includes('Remove downloaded files'));
  assert.equal(removeBtns.length, 2);
  removeBtns[1].props.onClick();
  await settle();
  assert.match(String(h.modals.at(-1).props.strDescription), /Official AMD Lite/);
  h.modals.at(-1).props.onOK();
  await settle();
  assert.deepEqual(
    h.respond('disable_game', ok(state({ games: [{ ...heroicGame, enabled: false, backend: null, variant: 'off' }] }), {
      launch_options: '',
    })).args,
    [2500000001, ''],
  );
  await settle();
  assert.deepEqual(
    h.respond('remove_backend_cache', ok(state({
      dll_ready: false,
      games: [{ ...heroicGame, enabled: false, backend: null, variant: 'off' }],
    }), { affected: [2500000001], kept: [], stuck: [], warnings: [] })).args,
    ['native'],
  );
  await settle();
  assert.equal(h.applied.length, 0, 'must not write Steam launch options when removing cache for Heroic');
});
