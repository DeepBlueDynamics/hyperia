/* eslint-disable eslint-comments/disable-enable-pair */

import {mkdtempSync, readFileSync, writeFileSync} from 'fs';
import {tmpdir} from 'os';
import {join, resolve} from 'path';

import test from 'ava';
import Immutable from 'seamless-immutable';

// eslint-disable-next-line @typescript-eslint/no-var-requires
const proxyquire = require('proxyquire').noCallThru().noPreserveCache();

const constantStubs: Record<string, any> = {};
for (const name of ['sessions', 'term-groups']) {
  const source = readFileSync(resolve(__dirname, '../../typings/constants', `${name}.d.ts`), 'utf8');
  constantStubs[`../../typings/constants/${name}`] = Object.fromEntries(
    [...source.matchAll(/export const (\w+) = ['"]([^'"]+)['"]/g)].map((m) => [m[1], m[2]])
  );
}
constantStubs['../../typings/constants/term-groups'].DIRECTION = {
  HORIZONTAL: 'HORIZONTAL',
  VERTICAL: 'VERTICAL'
};

const loadWorkspace = () =>
  proxyquire('../../app/workspace', {
    electron: {
      app: {getVersion: () => '0.21.15'},
      screen: {getDisplayMatching: () => ({id: 1}), getAllDisplays: () => []}
    },
    './window-state': {boundsAreVisible: () => true},
    './sticky': {
      listOpenStickyRefs: () => [],
      readAllNotes: () => [],
      readStickyHidden: () => false,
      createStickyNote: () => ({})
    }
  });

const loadConfig = () =>
  proxyquire('../../app/config', {
    electron: {app: {on: () => {}}},
    chokidar: {watch: () => ({on: () => {}, close: async () => {}, getWatched: () => ({})})},
    'default-shell': '/bin/zsh',
    './config/detect': {detectProfiles: () => [], pickDefaultProfile: () => 'default'},
    './config/import': {_import: () => ({config: {profiles: []}}), getDefaultConfig: () => ({config: {colors: {}}})},
    './config/open': () => {},
    './config/paths': {cfgPath: '/tmp/nonexistent-hyperia.json', cfgDir: '/tmp'},
    './config/windows': {get: () => ({}), recordState: () => {}, defaults: {}},
    './last-shell': {getLastUsedShell: () => undefined},
    './notify': () => {},
    './utils/colors': {getColorMap: (c: any) => c},
    './utils/foreign-shells': {dropForeignShells: (p: any) => p}
  });

const loadSessionsModule = () =>
  proxyquire('../../lib/reducers/sessions', {
    ...constantStubs,
    '../utils/plugins': {decorateSessionsReducer: (r: any) => r}
  });

const loadTermGroupsReducer = () =>
  proxyquire('../../lib/reducers/term-groups', {
    ...constantStubs,
    '../utils/plugins': {decorateTermGroupsReducer: (r: any) => r}
  });

const tick = (ms: number) => new Promise((r) => setTimeout(r, ms));

test('areAllWindowsReadyForSave blocks until every non-destroyed window is layoutReady', (t) => {
  const {areAllWindowsReadyForSave} = loadWorkspace();
  t.false(areAllWindowsReadyForSave([]), 'no windows -> do not save');
  t.false(areAllWindowsReadyForSave([{isDestroyed: () => true, layoutReady: true}]), 'only destroyed windows');
  t.false(
    areAllWindowsReadyForSave([
      {isDestroyed: () => false, layoutReady: true},
      {isDestroyed: () => false, layoutReady: false}
    ]),
    'second window still restoring'
  );
  t.true(
    areAllWindowsReadyForSave([
      {isDestroyed: () => false, layoutReady: true},
      {isDestroyed: () => true, layoutReady: false},
      {isDestroyed: () => false, layoutReady: true}
    ])
  );
});

test('canSaveLastSessionCapture rejects missing windows, empty snapshots, and stray pids', (t) => {
  const {canSaveLastSessionCapture} = loadWorkspace();
  const geo = {x: 0, y: 0, width: 800, height: 600, isMaximized: false, isFullScreen: false};
  const validWin = {
    geometry: geo,
    layout: {termGroups: {g1: {uid: 'g1'}}, sessions: {s1: {uid: 's1', cwd: '/work'}}}
  };

  t.true(canSaveLastSessionCapture({windows: [validWin], missing: [], stickys: []}));
  t.false(
    canSaveLastSessionCapture({windows: [validWin], missing: [2], stickys: []}),
    'missing window must never overwrite last-session'
  );
  t.false(
    canSaveLastSessionCapture({
      windows: [{geometry: geo, layout: {termGroups: {}, sessions: {}}}],
      missing: [],
      stickys: []
    }),
    'all-empty windows rejected'
  );
  t.false(
    canSaveLastSessionCapture({
      windows: [{geometry: geo, layout: {termGroups: {g1: {}}, sessions: {s1: {uid: 's1', pid: 99}}}}],
      missing: [],
      stickys: []
    }),
    'unstripped pid rejected'
  );
});

test.serial('createLastSessionAutosave debounces bursts and enforces maxWait under continuous churn', async (t) => {
  const {createLastSessionAutosave} = loadWorkspace();
  let saves = 0;
  const auto = createLastSessionAutosave({
    debounceMs: 35,
    maxWaitMs: 110,
    save: () => {
      saves += 1;
      return Promise.resolve(true);
    }
  });
  t.teardown(() => auto.cancel());

  auto.schedule();
  auto.schedule();
  auto.schedule();
  t.true(auto.isPending());
  await tick(70);
  t.is(saves, 1, 'burst coalesced into a single save');

  // Continuous churn every 15ms (< 35ms debounce) must still flush by ~110ms maxWait.
  const t0 = Date.now();
  while (Date.now() - t0 < 260 && saves < 2) {
    auto.schedule();
    await tick(15);
  }
  auto.cancel();
  t.is(saves, 2, 'maxWait fired despite uninterrupted churn');
});

test('clearLegacySavedLayoutState retires older blobs but never discards a newer fallback', (t) => {
  const {
    clearLegacySavedLayoutState,
    isLegacySavedLayoutNewer,
    writeWorkspaceFileAtomic,
    readWorkspaceForBoot,
    buildWorkspaceDocument
  } = loadWorkspace();
  const dir = mkdtempSync(join(tmpdir(), 'hyperia-legacy-guard-'));
  const cfgFile = join(dir, 'hyperia.json');
  const wsFile = join(dir, 'last-session.json');

  const doc = buildWorkspaceDocument({
    name: 'last-session',
    savedAt: '2026-11-25T10:00:00.000Z',
    windows: [
      {
        geometry: {x: 10.4, y: 20.6, width: 1000, height: 700, isMaximized: false, isFullScreen: false},
        layout: {termGroups: {g1: {uid: 'g1'}}, sessions: {s1: {uid: 's1', cwd: '/proj'}}}
      }
    ]
  });
  writeWorkspaceFileAtomic(wsFile, doc);
  t.truthy(readWorkspaceForBoot(wsFile));

  // Newer savedLayoutState in hyperia.json must survive clearLegacySavedLayoutState.
  const newerLegacy = {
    savedAt: '2026-11-25T12:00:00.000Z',
    termGroups: {g2: {uid: 'g2'}},
    sessions: {s2: {uid: 's2', cwd: '/newer'}}
  };
  writeFileSync(cfgFile, JSON.stringify({config: {}, savedLayoutState: newerLegacy}, null, 2));
  t.true(isLegacySavedLayoutNewer({savedAt: '2026-11-25T10:00:00.000Z'}, newerLegacy));
  t.false(clearLegacySavedLayoutState(cfgFile, '2026-11-25T10:00:00.000Z'));
  t.truthy(JSON.parse(readFileSync(cfgFile, 'utf8')).savedLayoutState, 'newer fallback preserved');

  // Older savedLayoutState is retired cleanly.
  t.true(clearLegacySavedLayoutState(cfgFile, '2026-11-25T15:00:00.000Z'));
  t.is(JSON.parse(readFileSync(cfgFile, 'utf8')).savedLayoutState, undefined);
});

test('sessions reducer merges resolved cwd on SESSION_ADD isRestore', (t) => {
  const {default: reducer, mergeRestoredSessionFields} = loadSessionsModule();
  t.deepEqual(
    mergeRestoredSessionFields(
      {cols: 80, rows: 24, pid: null, shell: 'pwsh', cwd: 'C:\\vanished'},
      {cols: 120, rows: 40, pid: 1234, shell: 'pwsh.exe', cwd: 'C:\\Users\\kordl'}
    ),
    {cols: 120, rows: 40, pid: 1234, shell: 'pwsh.exe', cwd: 'C:\\Users\\kordl'}
  );

  let state = reducer(undefined, {
    type: 'RESTORE_LAYOUT_STATE',
    savedState: {
      activeUid: 's1',
      sessions: {s1: {uid: 's1', cwd: '/missing/dir', profile: 'zsh'}}
    }
  });
  state = reducer(state, {
    type: 'SESSION_ADD',
    uid: 's1',
    isRestore: true,
    cols: 100,
    rows: 30,
    pid: 555,
    shell: '/bin/zsh',
    cwd: '/home/kord'
  });
  t.is(state.sessions.s1.cwd, '/home/kord');
  t.is(state.sessions.s1.pid, 555);
});

test('autosaveName round-trips through serializeLayoutState, replaceParent, and restoreLayoutState', (t) => {
  // eslint-disable-next-line @typescript-eslint/no-var-requires
  const {serializeLayoutState} = require('../../lib/utils/layout-serialize');
  // eslint-disable-next-line @typescript-eslint/no-var-requires
  const {filterLayoutToTab} = require('../../lib/utils/workspace-tab');
  const termGroupsReducer = loadTermGroupsReducer().default;

  const wrap = (o: any) => ({...o, asMutable: () => o});
  const serialized = serializeLayoutState(
    {
      termGroups: {
        activeRootGroup: 'root',
        activeTermGroup: 'leafA',
        activeSessions: wrap({root: 's1'}),
        termGroups: {
          root: {
            uid: 'root',
            parentUid: null,
            sessionUid: null,
            children: wrap(['leafA', 'leafB']),
            tabName: 'Hertz',
            manualTabName: true,
            pinned: true
          },
          leafA: {uid: 'leafA', parentUid: 'root', sessionUid: 's1', children: wrap([])},
          leafB: {uid: 'leafB', parentUid: 'root', sessionUid: 's2', children: wrap([])}
        }
      } as any,
      sessions: {activeUid: 's1', sessions: {s1: {uid: 's1', cwd: '/hertz'}, s2: {uid: 's2', cwd: '/hertz'}}} as any
    },
    () => undefined,
    (uid: string) => (uid === 'root' ? 'Hertz' : undefined)
  );
  t.is(serialized.termGroups.root.autosaveName, 'Hertz');
  t.is(serialized.termGroups.leafA.autosaveName, undefined);

  // Tab-scoped narrow strips autosaveName so saved-tab files stay clean.
  const narrowed = filterLayoutToTab(serialized, 'root')!;
  t.false('autosaveName' in narrowed.termGroups.root);

  // Un-splitting in term-groups reducer copies manualTabName, pinned, and autosaveName to promoted child.
  const initial = Immutable({
    termGroups: serialized.termGroups,
    activeSessions: {root: 's1'},
    activeRootGroup: 'root',
    activeTermGroup: 'leafA'
  });
  const afterClose = termGroupsReducer(initial, {type: 'TERM_GROUP_EXIT', uid: 'leafB'});
  t.is(afterClose.termGroups.root, undefined);
  t.is(afterClose.termGroups.leafA.parentUid, null);
  t.is(afterClose.termGroups.leafA.tabName, 'Hertz');
  t.is(afterClose.termGroups.leafA.manualTabName, true);
  t.is(afterClose.termGroups.leafA.pinned, true);
  t.is(afterClose.termGroups.leafA.autosaveName, 'Hertz');
});

test('findMatchingProfile resolves PowerShell version/timeout flips without cross-matching PS5 and PS7', (t) => {
  const {findMatchingProfile} = loadConfig();
  const versioned = [
    {name: 'PowerShell 7.5.5', config: {shell: 'pwsh.exe'}},
    {name: 'PowerShell 5.1.26100.6584', config: {shell: 'powershell.exe'}},
    {name: 'CMD', config: {shell: 'cmd.exe'}}
  ];
  t.is(findMatchingProfile(versioned, 'PowerShell 7.5.4')?.name, 'PowerShell 7.5.5');
  t.is(findMatchingProfile(versioned, 'PowerShell')?.name, 'PowerShell 7.5.5');
  t.is(findMatchingProfile(versioned, 'PowerShell 5')?.name, 'PowerShell 5.1.26100.6584');
  t.is(findMatchingProfile(versioned, 'PowerShell 5.1.19041.1')?.name, 'PowerShell 5.1.26100.6584');
  t.is(findMatchingProfile(versioned, 'PowerShell SSH'), undefined, 'custom profile names never prefix-match');

  const timedOut = [
    {name: 'PowerShell', config: {shell: 'pwsh.exe'}},
    {name: 'PowerShell 5', config: {shell: 'powershell.exe'}}
  ];
  t.is(findMatchingProfile(timedOut, 'PowerShell 7.5.5')?.name, 'PowerShell');
  t.is(findMatchingProfile(timedOut, 'PowerShell 5.1.26100.6584')?.name, 'PowerShell 5');
});

test.serial('restoreLayoutState re-binds autosave tabs after a full restart', (t) => {
  const store: Record<string, string> = {
    'hyperia.tabAutosaveNames': JSON.stringify({Hertz: true})
  };
  (globalThis as any).localStorage = {
    getItem: (k: string) => store[k] ?? null,
    setItem: (k: string, v: string) => (store[k] = v)
  };
  t.teardown(() => delete (globalThis as any).localStorage);

  const emitted: any[] = [];
  const fakeRpc = {emit: (...args: any[]) => emitted.push(args), on: () => {}, removeListener: () => {}};
  const tabAutosave = proxyquire('../../lib/utils/tab-autosave', {
    '../rpc': {__esModule: true, default: fakeRpc}
  });
  const termGroupActions = proxyquire('../../lib/actions/term-groups', {
    ...constantStubs,
    '../rpc': {__esModule: true, default: fakeRpc},
    '../selectors': {getRootGroups: () => []},
    '../utils/tab-autosave': tabAutosave,
    './sessions': {setActiveSession: () => ({}), ptyExitSession: () => ({}), userExitSession: () => ({})}
  });

  const savedState = {
    activeUid: 's1',
    activeRootGroup: 'remapped-root',
    activeTermGroup: 'remapped-root',
    activeSessions: {'remapped-root': 's1'},
    termGroups: {
      'remapped-root': {uid: 'remapped-root', parentUid: null, sessionUid: 's1', children: [], autosaveName: 'Hertz'},
      'plain-root': {uid: 'plain-root', parentUid: null, sessionUid: 's2', children: []}
    },
    sessions: {
      s1: {uid: 's1', cwd: '/hertz', profile: 'pwsh'},
      s2: {uid: 's2', cwd: '/other', profile: 'pwsh'}
    }
  };

  const dispatched: any[] = [];
  termGroupActions.restoreLayoutState(savedState)((a: any) => dispatched.push(a));

  t.is(dispatched.length, 1);
  t.is(tabAutosave.getTabAutosave('remapped-root')?.name, 'Hertz');
  t.is(tabAutosave.getTabAutosave('plain-root'), undefined);
  t.is(emitted.filter(([ch]) => ch === 'new').length, 2);
});
