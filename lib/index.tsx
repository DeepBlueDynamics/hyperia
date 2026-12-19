import './v8-snapshot-util';
// Tabler icon webfont — backs every `ti ti-*` glyph in the pane bands,
// navigators, and controls. Without this import the classes resolve to an
// empty box (the close ×, folder, type icons, etc. were all invisible).
import '@tabler/icons-webfont/dist/tabler-icons.css';
import {webFrame} from 'electron';
import React from 'react';

import Color from 'color';
import {createRoot} from 'react-dom/client';
import {Provider} from 'react-redux';

import type {configOptions} from '../typings/config';

import {loadConfig, reloadConfig} from './actions/config';
import {closeTab} from './actions/header';
import init from './actions/index';
import {addNotificationMessage} from './actions/notifications';
import * as sessionActions from './actions/sessions';
import * as termGroupActions from './actions/term-groups';
import * as uiActions from './actions/ui';
import * as updaterActions from './actions/updater';
import AgentToast from './components/agent-toast';
import CloseConfirmModal, {showCloseConfirm} from './components/close-confirm-modal';
import ConsentModal from './components/consent-modal';
import HeldInputToast from './components/held-input-toast';
import {activeTerminals} from './components/term';
import ToastStack, {pushToast, pushStickyToast, dismissStickyToast} from './components/toast-stack';
import WebDownloads from './components/web-downloads';
import WebPaneDialog, {showWebPaneDialog} from './components/web-pane-dialog';
import WorkspaceSaveToast from './components/workspace-save-toast';
import HyperContainer from './containers/hyper';
import * as permissionsBus from './permissions-bus';
import rpc from './rpc';
import {getRootGroups} from './selectors';
import configureStore from './store/configure-store';
import {cloneLaunchFor} from './utils/clone-launch';
import * as config from './utils/config';
import {getBase64FileData} from './utils/file';
import {serializeLayoutState} from './utils/layout-serialize';
import {toNavigableUrl} from './utils/navigable-url';
import {readLastUsedShell, reportLastUsedShell} from './utils/picker-shell';
import {installLayoutScrollPin} from './utils/pin-layout-scroll';
import * as plugins from './utils/plugins';
import {flushTabAutosave, getTabAutosave} from './utils/tab-autosave';
import {groupForPane} from './utils/term-groups';
import {syncWebUrls} from './utils/web-url-sync';

// On Linux, the default zoom was somehow changed with Electron 3 (or maybe 2).
// Setting zoom factor to 1.2 brings back the normal default size
if (process.platform === 'linux') {
  webFrame.setZoomFactor(1.2);
}

const store_ = configureStore();

// Mirror web-pane URLs to the main process for layout capture (#84) — the
// sync dedupes on content, so this is a no-op for unrelated state changes.
let lastWebUrlTermGroups: unknown = null;
store_.subscribe(() => {
  const state = store_.getState();
  if (state.termGroups.termGroups === lastWebUrlTermGroups) return;
  lastWebUrlTermGroups = state.termGroups.termGroups;
  syncWebUrls(state);
});

Object.defineProperty(window, 'store', {get: () => store_});
Object.defineProperty(window, 'rpc', {get: () => rpc});
Object.defineProperty(window, 'config', {get: () => config});
Object.defineProperty(window, 'plugins', {get: () => plugins});

// When the last tab (root term group) in this window empties, the window would
// normally close — but route the decision through main via 'close-no-confirm'
// instead of closing here. Main knows the real window count: on the LAST window
// it keeps the frame alive and resets it to a fresh picker (see the
// 'close-no-confirm' handler in app/ui/window.ts) rather than quitting Hyperia;
// on any other window it closes as before. Driven off the live root-group count
// so it fires no matter HOW the tab emptied — pane ×, tab ×, shell exit, or a
// desynced/ghost group — which the old per-action
// `Object.keys(termGroups).length <= 1` guard missed (it counted split children
// + ghosts off a stale snapshot). `hadTabsOnce` gates it so it never fires
// before the first tab exists (root count is 0 at startup / during restore).
let hadTabsOnce = false;
let lastHadTabsTermGroups: unknown = null;
store_.subscribe(() => {
  const tg = store_.getState().termGroups.termGroups;
  if (tg === lastHadTabsTermGroups) return;
  lastHadTabsTermGroups = tg;
  const rootCount = Object.keys(tg).filter((uid) => !tg[uid].parentUid).length;
  if (rootCount > 0) {
    hadTabsOnce = true;
  } else if (hadTabsOnce) {
    hadTabsOnce = false;
    rpc.emit('close-no-confirm');
  }
});

const fetchFileData = (configData: configOptions) => {
  const configInfo: configOptions = {...configData, bellSound: null};
  if (!configInfo.bell || configInfo.bell.toUpperCase() !== 'SOUND' || !configInfo.bellSoundURL) {
    store_.dispatch(reloadConfig(configInfo));
    return;
  }

  void getBase64FileData(configInfo.bellSoundURL).then((base64FileData) => {
    // prepend "base64," to the result of this method in order for this to work properly within xterm.js
    const bellSound = !base64FileData ? null : 'base64,' + base64FileData;
    configInfo.bellSound = bellSound;
    store_.dispatch(reloadConfig(configInfo));
  });
};

// initialize config
store_.dispatch(loadConfig(config.getConfig()));
fetchFileData(config.getConfig());

config.subscribe(() => {
  const configInfo = config.getConfig();
  configInfo.bellSound = store_.getState().ui.bellSound;
  // The only async part of the config is the bellSound so we will check if the bellSoundURL
  // has changed to determine if we should re-read this file and dispatch an update to the config
  if (store_.getState().ui.bellSoundURL !== config.getConfig().bellSoundURL) {
    fetchFileData(configInfo);
  } else {
    // No change in the bellSoundURL so continue with a normal reloadConfig, reusing the value
    // we already have for `bellSound`
    store_.dispatch(reloadConfig(configInfo));
  }
});

// initialize communication with main electron process
// and subscribe to all user intents for example from menus
rpc.on('ready', () => {
  store_.dispatch(init());
  store_.dispatch(uiActions.setFontSmoothing());
});

rpc.on('session add', (data) => {
  store_.dispatch(sessionActions.addSession(data));
});

rpc.on('session data', (d: string) => {
  // the uid is a uuid v4 so it's 36 chars long
  const uid = d.slice(0, 36);
  const data = d.slice(36);
  store_.dispatch(sessionActions.addSessionData(uid, data));
});

rpc.on('session data send', ({uid, data, escaped}) => {
  store_.dispatch(sessionActions.sendSessionData(uid, data, escaped));
});

rpc.on('session exit', ({uid}) => {
  store_.dispatch(termGroupActions.ptyExitTermGroup(uid));
});

rpc.on('session rename', ({uid, name}: {uid: string; name: string}) => {
  store_.dispatch(sessionActions.setSessionTabName(uid, name, false) as any);
});

// Pane-level rename (the codename agents address the pane by) — from the
// sidecar's pane-rename API, e.g. a container agent re-badging its own pane
// after a session resume so it can be found and reattached by its old name.
rpc.on('session rename pane', ({uid, name}: {uid: string; name: string}) => {
  store_.dispatch(sessionActions.renamePaneShell(uid, name));
});

// Per-pane style application (style_apply tool) — appearance overrides for one
// pane, merged over profile/global config in term-group. null clears.
//
// The payload is agent-authored (style_create stores arbitrary JSON), so it is
// SANITIZED here — the one gate every sender passes through. A bad value must
// degrade to "that key is ignored", never reach getTermOptions/xterm where a
// throw inside a React commit takes the whole pane tree down (the blank-pane
// incident of 2026-08-25).
const PANE_STYLE_COLOR_KEYS = new Set([
  'backgroundColor',
  'foregroundColor',
  'cursorColor',
  'cursorAccentColor',
  'selectionColor',
  'borderColor',
  'watermarkColor'
]);
const PANE_STYLE_NUMBER_KEYS = new Set(['fontSize', 'lineHeight', 'letterSpacing', 'watermarkOpacity']);
const PANE_STYLE_STRING_KEYS = new Set([
  'fontFamily',
  'fontWeight',
  'fontWeightBold',
  'cursorShape',
  'padding',
  'watermark',
  'watermarkImage'
]);
const PANE_STYLE_BOOL_KEYS = new Set(['cursorBlink', 'scanlines']);

const isParseableColor = (v: unknown): boolean => {
  if (typeof v !== 'string' || !v.trim()) return false;
  try {
    // The same parser getTermOptions/Color() uses downstream — if this throws
    // here, it would have thrown there.
    Color(v);
    return true;
  } catch {
    return false;
  }
};

const sanitizePaneStyle = (style: Record<string, any> | null): Record<string, any> | null => {
  if (style === null || typeof style !== 'object' || Array.isArray(style)) return null;
  const out: Record<string, any> = {};
  for (const [key, value] of Object.entries(style)) {
    if (PANE_STYLE_COLOR_KEYS.has(key) && isParseableColor(value)) out[key] = value;
    else if (PANE_STYLE_NUMBER_KEYS.has(key) && typeof value === 'number' && isFinite(value)) out[key] = value;
    else if (PANE_STYLE_STRING_KEYS.has(key) && typeof value === 'string') out[key] = value;
    else if (PANE_STYLE_BOOL_KEYS.has(key) && typeof value === 'boolean') out[key] = value;
    else if (key === 'colors' && value && typeof value === 'object' && !Array.isArray(value)) {
      const colors: Record<string, string> = {};
      for (const [ck, cv] of Object.entries(value)) {
        if (isParseableColor(cv)) colors[ck] = cv as string;
      }
      if (Object.keys(colors).length) out.colors = colors;
    } else {
      console.warn(`pane style: dropped invalid override ${key}=${JSON.stringify(value)}`);
    }
  }
  return Object.keys(out).length ? out : null;
};

rpc.on('pane style', ({uid, style}: {uid: string; style: Record<string, any> | null}) => {
  store_.dispatch(sessionActions.setPaneStyle(uid, sanitizePaneStyle(style)));
});

rpc.on('session cwd', ({uid, cwd}: {uid: string; cwd: string}) => {
  store_.dispatch(sessionActions.setSessionCwd(uid, cwd));
});

rpc.on(
  'session shellstate',
  ({
    uid,
    shellState
  }: {
    uid: string;
    shellState: {
      state: 'idle' | 'busy' | 'running';
      lastExit?: number;
      command?: string;
      app?: {name: string; path: string; cmdline: string; pid: number};
    };
  }) => {
    store_.dispatch(sessionActions.setSessionShellState(uid, shellState));
  }
);

// #148: the user confirmed (native dialog in main) closing a tab with active
// panes — re-enter closeTab with confirmed=true to skip the guard and close.
rpc.on('close-tab-confirmed', ({uid}: {uid: string}) => {
  store_.dispatch(closeTab(uid, {confirmed: true}) as any);
});

// Drag-and-drop file copy result (main copied the dropped file(s) into the
// pane's cwd) — surface a STACKING toast (toast-stack.tsx): new results push
// earlier ones upward instead of replacing them, each auto-expires after 30s
// and has a close button. (The legacy single-slot notification replaced the
// previous message and never expired.)
rpc.on(
  'pane copy files done',
  (r: {uid: string; ok: boolean; dir: string; count: number; names?: string[]; error?: string}) => {
    if (r.ok) {
      const what = r.names?.length ? r.names.join(', ') : `${r.count} item(s)`;
      pushToast(`Copied ${what} → ${r.dir}`);
    } else {
      pushToast(`Couldn't copy to ${r.dir}${r.error ? `: ${r.error}` : ''}`, {kind: 'error'});
    }
  }
);

// Agent / Stream-Deck focus. The sidecar's /api/pane/focus (terminal_focus)
// resolves a pane and has the bridge emit `session set active`. The renderer had
// no listener for it, so a focus command reached the window and did nothing —
// the tab/pane never moved. Dispatching setActiveSession fixes the whole chain:
// the term-groups reducer selects the TAB that owns the pane (SESSION_SET_ACTIVE
// → setActiveGroup), and the hyper container's activeSession effect gives that
// pane keyboard focus. This is purely in-window — it never raises the OS window
// over other apps (Chrome / terminal / Docker stay foreground), and a later user
// click on any other pane or tab just takes over normally.
rpc.on('session set active', ({uid}: {uid: string}) => {
  const tg = store_.getState().termGroups.termGroups[uid];
  if (tg && !tg.sessionUid) {
    // Web pane / non-session term group: activate its owning tab and group
    // directly (SESSION_SET_ACTIVE only matches sessionUid, which is null on
    // web panes — bug_1a08cb5c8cf), and echo back so the sidecar marks it active.
    store_.dispatch({type: 'TERM_GROUP_SET_ACTIVE', uid} as any);
    rpc.emit('session set active', {uid});
    return;
  }
  store_.dispatch(sessionActions.setActiveSession(uid) as any);
  // Focus explicitly too, covering the case where the pane was already the
  // active session but the window had lost DOM focus to another app.
  setTimeout(() => window.focusActiveTerm?.(uid), 0);
});

rpc.on('permission request', (req) => {
  permissionsBus.setRequest(req);
  // Flash the tab that owns the target pane so a consent prompt raised in a
  // BACKGROUND tab is noticeable — but DO NOT move the human's active pane/tab.
  // An agent asking to use a pane must never steal the human's focus; the
  // human's view is theirs and only human input changes it.
  if (req?.targetPane) store_.dispatch(uiActions.markTabBell(req.targetPane));
});

// Tell main which shell the human last launched, so its own fallbacks agree from
// the first launch after startup (it's also reported on every picker launch).
reportLastUsedShell(readLastUsedShell());

// No consent prompt may outlive its request. The sidecar notifies on answers,
// but a request can also vanish silently (expired, requester's pane closed,
// sidecar restarted). Every few seconds, while any prompt is up, compare with the
// sidecar's live pending set and drop the rest. A failed fetch clears nothing.
let reconcilingPrompts = false;
setInterval(() => {
  if (reconcilingPrompts || !permissionsBus.hasAnyPrompts()) return;
  reconcilingPrompts = true;
  const snapshotAt = Date.now();
  // eslint-disable-next-line @typescript-eslint/no-var-requires
  (require('electron').ipcRenderer.invoke('consent:pending') as Promise<string[]>)
    .then((ids) => {
      for (const pane of permissionsBus.reconcilePending(new Set(ids), snapshotAt)) {
        if (!permissionsBus.hasRequests(pane)) store_.dispatch(uiActions.clearTabBell(pane));
      }
    })
    .catch(() => {
      /* sidecar unreachable: keep prompts; can't prove they're stale */
    })
    .finally(() => {
      reconcilingPrompts = false;
    });
}, 3000);

rpc.on('permission resolved', ({targetPane, id}: {targetPane: string; decision: string; id?: string}) => {
  permissionsBus.clearRequest(targetPane, id);
  if (targetPane && !permissionsBus.hasRequests(targetPane)) store_.dispatch(uiActions.clearTabBell(targetPane));
  if (id) permissionsBus.clearToast(id);
});

// Agent focused a pane without force (terminal_focus default / internal auto-
// focus). Flash the owning tab — but DO NOT move the human's active pane/tab.
rpc.on('tab bell', ({uid}: {uid: string}) => {
  if (uid) store_.dispatch(uiActions.markTabBell(uid));
});

rpc.on('agent toast', (req) => {
  permissionsBus.setToast(req);
});

// Agent audio attribution (epic #162): sound is never anonymous — the toast
// goes up when playback starts and STAYS up until the paired end notice
// (same id) arrives, so the notice lives exactly as long as the sound.
rpc.on('audio notice', ({id, name, active}: {id: string; name: string; active: boolean}) => {
  const key = `audio-${id}`;
  if (active) pushStickyToast(key, `🔊 ${name} is playing audio`);
  else dismissStickyToast(key);
});

rpc.on('termgroup close req', () => {
  store_.dispatch(termGroupActions.exitActiveTermGroup());
});

// Close one named pane (terminal_close). Closing "the active pane" after
// selecting it closed the human's pane instead whenever the selection didn't
// take, which it never does for a web pane.
rpc.on('termgroup close pane req', ({uid}: {uid: string}) => {
  const groupUid = groupForPane(store_.getState().termGroups, uid);
  if (groupUid) store_.dispatch(termGroupActions.userExitTermGroup(groupUid) as any);
  else console.warn(`[close] no pane ${uid} in this window; nothing closed`);
});

rpc.on('session clear req', () => {
  store_.dispatch(sessionActions.clearActiveSession());
});

rpc.on('session move word left req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1bb'));
});

rpc.on('session move word right req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1bf'));
});

rpc.on('session move line beginning req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1bOH'));
});

rpc.on('session move line end req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1bOF'));
});

rpc.on('session del word left req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1b\x7f'));
});

rpc.on('session del word right req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1bd'));
});

rpc.on('session del line beginning req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1bw'));
});

rpc.on('session del line end req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x10B'));
});

rpc.on('session break req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x03'));
});

rpc.on('session stop req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1a'));
});

rpc.on('session quit req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x1c'));
});

rpc.on('session tmux req', () => {
  store_.dispatch(sessionActions.sendSessionData(null, '\x02'));
});

rpc.on('session search', () => {
  store_.dispatch(sessionActions.openSearch());
});

rpc.on('session search close', () => {
  store_.dispatch(sessionActions.closeSearch());
});

rpc.on('termgroup add req', ({activeUid, profile, isAgentInitiated, cwd}) => {
  store_.dispatch(
    termGroupActions.requestTermGroup(activeUid ?? undefined, profile ?? undefined, isAgentInitiated, cwd)
  );
});

// Main kept the LAST window alive after its last pane was closed (instead of
// quitting Hyperia). Open a fresh picker tab so the emptied window lands back on
// "pick a shell/agent" — the same tab the + button opens.
rpc.on('reset-to-picker', () => {
  store_.dispatch(termGroupActions.requestTermGroup(undefined, 'picker'));
});

rpc.on('split request horizontal', ({activeUid, profile, url, splitPlacement, isAgentInitiated, cwd}) => {
  store_.dispatch(
    termGroupActions.requestHorizontalSplit(
      activeUid ?? undefined,
      profile ?? undefined,
      url,
      splitPlacement,
      isAgentInitiated,
      cwd
    )
  );
});

rpc.on('split request vertical', ({activeUid, profile, url, splitPlacement, isAgentInitiated, cwd}) => {
  store_.dispatch(
    termGroupActions.requestVerticalSplit(
      activeUid ?? undefined,
      profile ?? undefined,
      url,
      splitPlacement,
      isAgentInitiated,
      cwd
    )
  );
});

// Keybinding + pane-band clone share this: the source pane (explicit activeUid, else the
// focused one) is re-launched via cloneLaunchFor; splitPlacement BEFORE = left/up.
const cloneSplit = (
  direction: 'VERTICAL' | 'HORIZONTAL',
  opts: {activeUid?: string | null; splitPlacement?: 'BEFORE' | 'AFTER'} = {}
) => {
  const state = store_.getState();
  const activeTermGroup = state.termGroups.activeTermGroup;
  const activeGroup = activeTermGroup ? state.termGroups.termGroups[activeTermGroup] : null;

  if (!opts.activeUid && activeGroup && activeGroup.webUrl !== undefined) {
    store_.dispatch({
      type: 'TERM_GROUP_SPLIT_WEB',
      activeUid: activeTermGroup,
      url: activeGroup.webUrl || '',
      splitDirection: direction
    } as any);
    return;
  }
  const activeUid = opts.activeUid || state.sessions.activeUid;
  const activeSession = activeUid ? state.sessions.sessions[activeUid] : null;
  const launch = cloneLaunchFor(activeSession, (state.ui as any).profiles || []);
  const split =
    direction === 'VERTICAL' ? termGroupActions.requestVerticalSplit : termGroupActions.requestHorizontalSplit;
  store_.dispatch(
    split(activeUid ?? undefined, launch.profile, undefined, opts.splitPlacement, undefined, launch.cwd, launch)
  );
};

rpc.on('clone request vertical', (opts) => cloneSplit('VERTICAL', opts || {}));

rpc.on('clone request horizontal', (opts) => cloneSplit('HORIZONTAL', opts || {}));

rpc.on('reset fontSize req', () => {
  const state = store_.getState();
  const activeTermGroup = state.termGroups.activeTermGroup;
  const activeGroup = activeTermGroup ? state.termGroups.termGroups[activeTermGroup] : null;
  const isWebPane = activeGroup && activeGroup.webUrl !== undefined;
  const isChooserPane = activeGroup && !activeGroup.sessionUid && activeGroup.webUrl === undefined;

  if (isWebPane) {
    rpc.emit('web-pane-zoom-reset', {uid: activeTermGroup!});
  } else if (isChooserPane) {
    rpc.emit('picker-zoom-reset', {uid: activeTermGroup!});
  } else {
    store_.dispatch(uiActions.resetFontSize());
  }
});

rpc.on('increase fontSize req', () => {
  const state = store_.getState();
  const activeTermGroup = state.termGroups.activeTermGroup;
  const activeGroup = activeTermGroup ? state.termGroups.termGroups[activeTermGroup] : null;
  const isWebPane = activeGroup && activeGroup.webUrl !== undefined;
  const isChooserPane = activeGroup && !activeGroup.sessionUid && activeGroup.webUrl === undefined;

  if (isWebPane) {
    rpc.emit('web-pane-zoom-in', {uid: activeTermGroup!});
  } else if (isChooserPane) {
    rpc.emit('picker-zoom-in', {uid: activeTermGroup!});
  } else {
    store_.dispatch(uiActions.increaseFontSize());
  }
});

rpc.on('decrease fontSize req', () => {
  const state = store_.getState();
  const activeTermGroup = state.termGroups.activeTermGroup;
  const activeGroup = activeTermGroup ? state.termGroups.termGroups[activeTermGroup] : null;
  const isWebPane = activeGroup && activeGroup.webUrl !== undefined;
  const isChooserPane = activeGroup && !activeGroup.sessionUid && activeGroup.webUrl === undefined;

  if (isWebPane) {
    rpc.emit('web-pane-zoom-out', {uid: activeTermGroup!});
  } else if (isChooserPane) {
    rpc.emit('picker-zoom-out', {uid: activeTermGroup!});
  } else {
    store_.dispatch(uiActions.decreaseFontSize());
  }
});

rpc.on('move left req', () => {
  store_.dispatch(uiActions.moveLeft());
});

rpc.on('move right req', () => {
  store_.dispatch(uiActions.moveRight());
});

rpc.on('move tab left req', () => {
  store_.dispatch(uiActions.moveTabLeft());
});

rpc.on('move tab right req', () => {
  store_.dispatch(uiActions.moveTabRight());
});

rpc.on('move jump req', (index) => {
  store_.dispatch(uiActions.moveTo(index));
});

rpc.on('next pane req', () => {
  store_.dispatch(uiActions.moveToNextPane());
});

rpc.on('prev pane req', () => {
  store_.dispatch(uiActions.moveToPreviousPane());
});

rpc.on('open file', ({path}) => {
  store_.dispatch(uiActions.openFile(path));
});

rpc.on('open ssh', (parsedUrl) => {
  store_.dispatch(uiActions.openSSH(parsedUrl));
});

rpc.on('update available', ({releaseName, releaseNotes, releaseUrl, canInstall}) => {
  store_.dispatch(updaterActions.updateAvailable(releaseName, releaseNotes, releaseUrl, canInstall));
});

rpc.on('move', (window) => {
  store_.dispatch(uiActions.windowMove(window));
});

rpc.on('windowGeometry change', (data) => {
  store_.dispatch(uiActions.windowGeometryUpdated(data));
});

rpc.on('add notification', ({text, url, dismissable}) => {
  store_.dispatch(addNotificationMessage(text, url, dismissable));
});

rpc.on('enter full screen', () => {
  store_.dispatch(uiActions.enterFullScreen());
});

rpc.on('leave full screen', () => {
  store_.dispatch(uiActions.leaveFullScreen());
});

// Radio call signs (sidecar → main → here): gold badges on agent panes.
rpc.on('radio callsigns', (radio) => {
  store_.dispatch(
    uiActions.setRadioCallsigns({
      running: !!radio?.running,
      visible: !!radio?.visible,
      signs: radio?.signs || {},
      rotated: radio?.rotated || null
    })
  );
});

rpc.on('agent status', ({sessionUid, connected, working, label, humanPercent}) => {
  // If no sessionUid provided, fall back to active session
  const uid = sessionUid || store_.getState().sessions.activeUid;
  if (uid) {
    store_.dispatch(uiActions.setAgentStatus(uid, {connected, working, label, humanPercent}));
  }
});

function countLeaves(group: any, termGroups: Record<string, any>): number {
  if (group?.sessionUid) return 1;
  if (group?.webUrl !== undefined && group?.webUrl !== null) return 1;
  const children: string[] = (group?.children as string[]) || [];
  return children.reduce((count: number, childUid: string) => {
    const child = termGroups[childUid];
    return count + (child ? countLeaves(child, termGroups) : 0);
  }, 0);
}

// prettier-ignore
function collectPaneLayout(
  group: any,
  termGroups: Record<string, any>,
  splitOffset = 0,
  isRoot = true
): Array<{
  uid: string;
  splitLabel: string;
  isWeb: boolean;
  isAi: boolean;
  title: string;
  shellName: string;
  url?: string;
  active: boolean;
  busy: boolean;
}> {
  const state = store_.getState() as any;
  const totalLeaves = countLeaves(group, termGroups);
  const needLabels = totalLeaves > 1 || !isRoot;

  if (group?.sessionUid) {
    const session = state.sessions.sessions[group.sessionUid];
    const shellName = session ? session.shellName : '';
    const shellType = session ? session.profile || 'shell' : 'shell';
    const customTitle = session ? session.title : '';
    const title = shellName ? shellName : (customTitle || shellType);
    const active = group.sessionUid === state.sessions.activeUid;
    return [{uid: group.sessionUid, splitLabel: '', isWeb: false, isAi: false, title, shellName, active, busy: !!(session)?.busy}];
  }
  if (group?.webUrl !== undefined && group?.webUrl !== null) {
    const isAi = group.webUrl.startsWith('ai://');
    let title = group.webName;
    if (!title && group.webUrl) {
      if (isAi) {
        title = 'ask';
      } else {
        try {
          title = new URL(group.webUrl).hostname || group.webUrl;
        } catch {
          title = group.webUrl;
        }
      }
    }
    if (!title) {
      title = isAi ? 'ask' : 'Browser';
    }
    const active = group.uid === state.termGroups.activeTermGroup;
    return [{uid: group.uid, splitLabel: '', isWeb: true, isAi, title, shellName: '', url: group.webUrl, active, busy: false}];
  }

  const panes: any[] = [];

  // Collect all leaf uids first (in order), then assign unique sequential labels
  function collectLeaves(g: Record<string, any>): Array<{uid: string; isWeb: boolean; isAi: boolean; title: string; shellName: string; url?: string; active: boolean; busy: boolean}> {
    if (!g) return [];
    if (g.sessionUid) {
      const session = state.sessions.sessions[g.sessionUid];
      const shellName = session ? session.shellName : '';
      const shellType = session ? session.profile || 'shell' : 'shell';
      const customTitle = session ? session.title : '';
      const title = shellName ? shellName : (customTitle || shellType);
      const active = g.sessionUid === state.sessions.activeUid;
      return [{uid: g.sessionUid as string, isWeb: false, isAi: false, title, shellName, active, busy: !!(session)?.busy}];
    }
    if (g.webUrl !== undefined && g.webUrl !== null) {
      const isAi = g.webUrl.startsWith('ai://');
      let title = g.webName;
      if (!title && g.webUrl) {
        if (isAi) {
          title = 'ask';
        } else {
          try {
            title = new URL(g.webUrl).hostname || g.webUrl;
          } catch {
            title = g.webUrl;
          }
        }
      }
      if (!title) {
        title = isAi ? 'ask' : 'Browser';
      }
      const active = g.uid === state.termGroups.activeTermGroup;
      return [{uid: g.uid as string, isWeb: true, isAi, title, shellName: '', url: g.webUrl, active, busy: false}];
    }
    const children: string[] = (g.children as string[]) || [];
    return children.flatMap((cUid: string) => collectLeaves(termGroups[cUid] as Record<string, any>));
  }

  const leaves = collectLeaves(group as Record<string, any>);
  leaves.forEach((leaf, idx) => {
    const splitLabel = needLabels ? String.fromCharCode(97 + splitOffset + idx) : '';
    panes.push({
      ...leaf,
      splitLabel
    });
  });

  return panes;
}

function calcBspLayout(
  node: Record<string, any>,
  termGroups: Record<string, any>,
  x: number,
  y: number,
  w: number,
  h: number,
  results: Array<{uid: string; x: number; y: number; width: number; height: number}>
): void {
  if (!node) return;
  if (node.sessionUid) {
    results.push({uid: node.sessionUid as string, x, y, width: w, height: h});
    return;
  }
  if (node.webUrl !== undefined && node.webUrl !== null) {
    results.push({uid: node.uid as string, x, y, width: w, height: h});
    return;
  }
  const children: string[] = (node.children as string[]) || [];
  if (children.length < 2) {
    if (children[0]) calcBspLayout(termGroups[children[0]] as Record<string, any>, termGroups, x, y, w, h, results);
    return;
  }
  // Same-direction splits APPEND children to one group (n-ary tree — see
  // splitGroup in reducers/term-groups.ts), so walk ALL children with their
  // sizes. The old binary walker silently dropped children[2..]: those panes
  // never got a rect and the sidecar served its [0,0,100x100] fallback —
  // "Hyperia is reporting this layout wrong" from the 3dterminal stream
  // consumers. Sizes are normalized; the last child takes the remainder so
  // rounding never leaves a gap.
  // direction: "HORIZONTAL" = top/bottom split, "VERTICAL" = left/right split (Hyper convention)
  const even = 1 / children.length;
  const rawSizes: number[] =
    Array.isArray(node.sizes) && node.sizes.length === children.length
      ? (node.sizes as number[])
      : children.map(() => even);
  const total = rawSizes.reduce((sum, s) => sum + (typeof s === 'number' && s > 0 ? s : even), 0) || 1;
  let offset = 0;
  children.forEach((childUid, i) => {
    const frac = (typeof rawSizes[i] === 'number' && rawSizes[i] > 0 ? rawSizes[i] : even) / total;
    const child = termGroups[childUid] as Record<string, any>;
    const last = i === children.length - 1;
    if (node.direction === 'HORIZONTAL') {
      const hh = last ? h - offset : Math.round(h * frac);
      calcBspLayout(child, termGroups, x, y + offset, w, hh, results);
      offset += hh;
    } else {
      const ww = last ? w - offset : Math.round(w * frac);
      calcBspLayout(child, termGroups, x + offset, y, ww, h, results);
      offset += ww;
    }
  });
}

let lastLayoutSignature = '';
let lastLayoutTermGroups: unknown = null;
let lastLayoutSessions: unknown = null;
let layoutSyncTimer: ReturnType<typeof setTimeout> | null = null;

const flushLayoutSync = () => {
  layoutSyncTimer = null;
  const state = store_.getState();
  const rootGroups = getRootGroups(state as any);
  const tabs = rootGroups.map((rootGroup: any, order: number) => {
    const bspResults: Array<{uid: string; x: number; y: number; width: number; height: number}> = [];
    calcBspLayout(
      rootGroup as Record<string, any>,
      state.termGroups.termGroups as Record<string, any>,
      0,
      0,
      100,
      100,
      bspResults
    );
    return {
      rootGroupUid: rootGroup.uid,
      order,
      active: rootGroup.uid === state.termGroups.activeRootGroup,
      panes: collectPaneLayout(rootGroup, state.termGroups.termGroups),
      bsp: bspResults
    };
  });
  const signature = JSON.stringify(tabs);
  if (signature === lastLayoutSignature) return;
  lastLayoutSignature = signature;
  rpc.emit('session layout sync', tabs);
};

store_.subscribe(() => {
  const state = store_.getState();
  if (state.termGroups === lastLayoutTermGroups && state.sessions.sessions === lastLayoutSessions) {
    return;
  }
  lastLayoutTermGroups = state.termGroups;
  lastLayoutSessions = state.sessions.sessions;
  if (layoutSyncTimer === null) {
    layoutSyncTimer = setTimeout(flushLayoutSync, 50);
  }
});

installLayoutScrollPin();
const root = createRoot(document.getElementById('mount')!);

root.render(
  <Provider store={store_}>
    <HyperContainer />
    <WebPaneDialog />
    <AgentToast />
    <HeldInputToast />
    <WorkspaceSaveToast />
    <ToastStack />
    <WebDownloads />
    <ConsentModal />
    <CloseConfirmModal />
  </Provider>
);

// #148: main asks us to confirm a window/tab/quit close in-app. ACK immediately
// (so main cancels its native-dialog fallback), show the styled modal, then
// reply with the user's choice.
rpc.on(
  'close-confirm',
  (req: {id: number; scope: 'window' | 'quit' | 'tab'; names: string[]; tabCount?: number; paneCount?: number}) => {
    rpc.emit('close-confirm-ack', {id: req.id});
    showCloseConfirm({...req, answer: (ok: boolean) => rpc.emit('close-confirm-reply', {id: req.id, ok})});
  }
);

rpc.on('reload', () => {
  plugins.reload();
});

rpc.on(
  'split web pane req',
  ({
    activeUid,
    url,
    direction,
    isAgentInitiated
  }: {
    activeUid?: string | null;
    url?: string;
    direction?: 'HORIZONTAL' | 'VERTICAL';
    isAgentInitiated?: boolean;
  }) => {
    if (url) {
      const full = toNavigableUrl(url);
      store_.dispatch(
        termGroupActions.splitWebPane(activeUid ?? undefined, full, direction ?? 'HORIZONTAL', isAgentInitiated) as any
      );
    }
  }
);

// The Hyperia Agent shell (sidecar /shell page) always gets its OWN tab,
// labeled "Hyperia Agent" — and only one: re-opening focuses the existing tab.
const isHyperiaShellUrl = (u: string): boolean => {
  try {
    const parsed = new URL(u);
    const localHost =
      parsed.hostname === 'localhost' || parsed.hostname === '127.0.0.1' || parsed.hostname === 'hyperia.local';
    return localHost && parsed.pathname.startsWith('/shell');
  } catch {
    return false;
  }
};

rpc.on('open web pane req', ({url, isAgentInitiated}: {url?: string; isAgentInitiated?: boolean}) => {
  if (url) {
    const full = toNavigableUrl(url);
    if (isHyperiaShellUrl(full)) {
      // One dedicated tab: focus it if it already exists anywhere.
      const {termGroups} = store_.getState();
      const existing = Object.values(termGroups.termGroups).find(
        (g: any) => !g.parentUid && g.webUrl && isHyperiaShellUrl(g.webUrl)
      );
      if (existing) {
        const uid = (existing as any).uid;
        // Focus the existing agent tab — and force a REMOUNT to guarantee a
        // live native view. A group restored from a crash (or whose view was
        // reaped) is a zombie: webUrl set, tab drawn, but the WebContentsView
        // gone — blank, un-right-clickable. term-group renders <WebPane> only
        // when webUrl != null, so clearing then re-setting it unmounts +
        // remounts the pane, whose componentDidMount re-creates the native
        // view. A healthy tab just briefly re-mounts (page reloads) — the
        // dedupe still beats stacking duplicate agent tabs.
        // Only switch the human to the agent tab when a HUMAN asked to open it;
        // an agent re-opening it refreshes in the background (focus-never-steal).
        if (!isAgentInitiated) store_.dispatch({type: 'TERM_GROUP_ACTIVATE_WEB_TAB', uid} as any);
        store_.dispatch({type: 'TERM_GROUP_SET_WEB_URL', uid, url: null} as any);
        setTimeout(() => {
          store_.dispatch({type: 'TERM_GROUP_SET_WEB_URL', uid, url: full} as any);
        }, 0);
        return;
      }
      store_.dispatch(termGroupActions.openWebPaneInNewTab(full, 'Hyperia Agent', isAgentInitiated) as any);
      return;
    }
    store_.dispatch(termGroupActions.openWebPaneInNewTab(full, undefined, isAgentInitiated) as any);
  } else {
    // No URL → the human is prompted via the dialog; always a human open.
    showWebPaneDialog((full) => {
      store_.dispatch(termGroupActions.openWebPaneInNewTab(full) as any);
    });
  }
});

// The layout blob shape lives in utils/layout-serialize.ts — shared with the
// tab-scoped save flow (#183) so the two capture paths can't drift.
const getSessionCommandLine = (uid: string): string | undefined => activeTerminals.get(uid)?.getCurrentCommandLine();

rpc.on('get-layout-state-req', (req) => {
  flushTabAutosave();
  const layoutState = {
    requestId: req?.requestId,
    ...serializeLayoutState(store_.getState(), getSessionCommandLine, (uid) => getTabAutosave(uid)?.name)
  };
  rpc.emit('layout-state-reply', layoutState);
});

rpc.on('restore-layout-state', (savedState) => {
  store_.dispatch(termGroupActions.restoreLayoutState(savedState));
  rpc.emit('layout-ready');
});

// Tab-scoped restore (#183): graft ONE saved tab (uids already remapped by
// main) into the running window as a new tab — additive, never replacing.
rpc.on('restore-tab-state', ({layout, name}) => {
  store_.dispatch(termGroupActions.restoreTabState(layout, name) as any);
});

// n8 durable-session binding, captured main-side from OSC 777 (nemesis8#106)
// and mirrored into redux so the save toast and the workspace serializer see
// which panes host resumable agent sessions.
rpc.on('session n8 binding', ({uid, binding}) => {
  store_.dispatch({type: 'SESSION_SET_N8_BINDING', uid, binding} as any);
});
