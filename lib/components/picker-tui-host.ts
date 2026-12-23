import type {Terminal} from '@xterm/xterm';

import {controller} from '../../cli/tui/controller.mjs';
import {createRenderer, frame as renderFrame, hitTest} from '../../cli/tui/screen.mjs';
import {createVtDecoder} from '../../cli/tui/vt-input.mjs';
import rpc from '../rpc';
import {profileFitsPlatform as fitsPlatform} from '../utils/native-shell';
import {LS_LAST_SHELL, reportLastUsedShell, resolvePickerShell} from '../utils/picker-shell';

import {AGENT_NAMES, pickerShellProfiles} from './new-pane-picker';

type TuiController = ReturnType<typeof controller>;
type TuiRenderer = ReturnType<typeof createRenderer>;

// Shared-engine Electron host for the Hyperia Picker + Ghost TUI.
// Drives cli/tui/screen.mjs + cli/tui/controller.mjs directly into xterm.js
// (term.write / term.onData / term.onResize) with NO PTY and NO HTML form.

const isWindows =
  (typeof navigator !== 'undefined' && ['Windows', 'Win16', 'Win32', 'WinCE'].includes(navigator.platform)) ||
  process.platform === 'win32';

const N8_WRAPPER_NAMES = new Set(['nemesis8', 'nemesis8 danger']);

export interface PickerChoiceOption {
  value: string;
  label?: string;
  group?: string;
  badge?: string;
}

interface LocalAgentEntry {
  name: string;
  bin: string;
  path: string;
}

const LS_DEFAULT_AGENT = 'hyperia.picker.defaultAgent';
const LS_DEFAULT_SESSION = 'hyperia.picker.defaultSession';
const LS_GHOST_MOTION = 'hyperia.picker.ghostMotion';
const LS_MENU_ALIGN = 'hyperia.picker.menuAlign';
const PUBLISHED_VERSION_URL = 'https://deepbluedynamics.com/api/hyperia/version';

const ADD_SHELL_LABEL = '+ add a shell';
const ADD_AGENT_LABEL = '+ add a harness';

const readStore = (key: string): string | undefined => {
  try {
    return window.localStorage.getItem(key) || undefined;
  } catch {
    return undefined;
  }
};

const writeStore = (key: string, value: string) => {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    /* storage unavailable */
  }
};

const readStoredMotion = (): boolean => {
  const saved = readStore(LS_GHOST_MOTION);
  if (saved === '0' || saved === 'false') return false;
  if (saved === '1' || saved === 'true') return true;
  try {
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return false;
  } catch {
    /* matchMedia unavailable */
  }
  return true;
};

const readWebHistory = (): string[] => {
  try {
    const raw = window.localStorage.getItem('web_pane_history');
    if (!raw) return ['https://deepbluedynamics.com/hyperia'];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return ['https://deepbluedynamics.com/hyperia'];
    const urls: string[] = [];
    const seen = new Set<string>();
    for (const item of parsed) {
      const val = typeof item?.value === 'string' ? item.value.trim() : '';
      if (!val || !/^https?:\/\//i.test(val)) continue;
      const clean = val.split('?')[0].split('#')[0];
      const key = clean.toLowerCase().replace(/\/+$/, '');
      if (seen.has(key)) continue;
      seen.add(key);
      urls.push(clean);
      if (urls.length >= 16) break;
    }
    return urls.length > 0 ? urls : ['https://deepbluedynamics.com/hyperia'];
  } catch {
    return ['https://deepbluedynamics.com/hyperia'];
  }
};

const normalizeVersion = (v?: string): string => (v || '').trim().replace(/^v/i, '');

const compareSemver = (running: string, latest: string): number => {
  const a = running.split('.').map((n) => parseInt(n, 10) || 0);
  const b = latest.split('.').map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < 3; i++) {
    const diff = (b[i] || 0) - (a[i] || 0);
    if (diff !== 0) return diff;
  }
  return 0;
};

export interface CustomProfilePayload {
  kind: 'shell' | 'agent';
  name: string;
  originalName?: string;
  executable: string;
  args: string;
  env: Record<string, string>;
  defaultBaseShell?: string;
}

export interface PickerTuiHostCallbacks {
  sessionId?: string;
  getWorkspace?: () => string;
  onWorkspaceChange?: (cwd: string) => void;
  onMirror?: (payload: {
    mode: string;
    busy: boolean;
    provider: string;
    model: string;
    screen?: string;
    cols: number;
    rows: number;
  }) => void;
  copyText?: (text: string) => void;
  getProfiles: () => any[];
  getDefaultProfile: () => string | undefined;
  launchProfile: (profile: string, cwd?: string) => void;
  launchN8Provider: (provider: string, n8Path?: string, cwd?: string) => void;
  attachN8Container?: (containerName: string, n8Path?: string, cwd?: string) => void;
  launchLocalAgent: (name: string, binPath: string, cwd?: string) => void;
  runTerminalCommand: (command: string, cwd?: string) => void;
  submitUrl: (url: string) => void;
  openUrlInPane: (url: string) => void;
  getDefaultBaseShell: () => string;
  saveCustomProfile: (payload: CustomProfilePayload) => void;
  deleteCustomProfile: (name: string) => void;
  onToolMount?: (mount: {
    id: string;
    name: string;
    srcdoc: string;
    height: number;
    exposes: string[];
    permits: string[];
    surface?: string;
    agent_readable?: boolean;
  }) => void;
  onToolMountUpdate?: (update: {id: string; version: number; data: unknown}) => void;
}

const activeGhostHosts = new Set<PickerTuiHost>();
let lastActiveGhostHost: PickerTuiHost | null = null;

interface PreservedPaneSnapshot {
  savedAt: number;
  mode: string;
  history: unknown[];
  input: string;
  cursor: number;
  scroll: number;
  showAllHistory: boolean;
  floatingWidgets: unknown[];
  mail: unknown;
  selected: number;
  servicesOpen?: boolean;
  serviceExpanded?: string;
}

// Preserves live Ghost TUI state across synchronous React unmount/remount
// cycles caused by splitting a pane or closing a sibling split in the BSP tree.
const preservedPaneSnapshots = new Map<string, PreservedPaneSnapshot>();
const PRESERVED_TTL_MS = 60_000;

function takePreservedSnapshot(sessionId: string): PreservedPaneSnapshot | null {
  if (!sessionId) return null;
  const now = Date.now();
  for (const [k, v] of preservedPaneSnapshots.entries()) {
    if (now - v.savedAt > PRESERVED_TTL_MS) preservedPaneSnapshots.delete(k);
  }
  const snap = preservedPaneSnapshots.get(sessionId) || null;
  if (snap) preservedPaneSnapshots.delete(sessionId);
  return snap;
}

function savePreservedSnapshot(sessionId: string, snap: PreservedPaneSnapshot) {
  if (!sessionId) return;
  preservedPaneSnapshots.set(sessionId, snap);
  if (preservedPaneSnapshots.size > 32) {
    const oldest = preservedPaneSnapshots.keys().next().value;
    if (oldest) preservedPaneSnapshots.delete(oldest);
  }
}

export class PickerTuiHost {
  private term: Terminal;
  private cb: PickerTuiHostCallbacks;
  private renderer: TuiRenderer;
  private app: TuiController;
  private vtDecoder = createVtDecoder();
  private tick: ReturnType<typeof setInterval> | null = null;
  private dirty = true;
  private disposed = false;
  private elapsed = 0;
  private prevMs = performance.now();
  private savedWorkspaces: Array<{name: string; updatedAt?: string}> = [];
  private n8Providers: string[] = [];
  private n8RunningContainers: Array<{name: string; status: string}> = [];
  private n8Path = '';
  private localAgents: LocalAgentEntry[] = [];
  private pendingCustom: Array<{kind: 'shell' | 'agent'; name: string}> = [];
  private pendingRemoved: Set<string> = new Set();
  private onWsList: (payload: {rows?: Array<{name: string; updatedAt?: string}>}) => void;
  private onPermResolved: (payload: {
    targetPane: string;
    decision: string;
    id?: string;
    requester?: string;
    action?: string;
    message?: string;
  }) => void;
  private onGhostMailbox: (payload: {
    unread: number;
    incoming: boolean;
    targetPane?: string;
    messageId?: string;
    from?: string;
    subject?: string;
  }) => void;
  private paneStorageKey = '';
  private lastPersisted = '';
  private mirrorTimer: ReturnType<typeof setTimeout> | null = null;
  private lastMirroredScreen = '';
  private lastMirroredMeta = '';
  private lastMirroredBusy = false;
  private lastMirroredMode = '';
  private downPos: {x: number; y: number} | null = null;
  private boundEl: HTMLElement | null = null;
  private cachedRect: {rect: DOMRect; ts: number} | null = null;
  private lastHoverKey = '';
  private onDomMouseDown = (e: MouseEvent) => {
    lastActiveGhostHost = this;
    if (e.button !== 0) return;
    this.downPos = {x: e.clientX, y: e.clientY};
  };
  private onDomClick = (e: MouseEvent) => {
    if (this.disposed || e.button !== 0) return;
    if (this.term.hasSelection()) return;
    if (this.downPos) {
      const dx = Math.abs(e.clientX - this.downPos.x);
      const dy = Math.abs(e.clientY - this.downPos.y);
      if (dx > 4 || dy > 4) return;
    }
    this.cachedRect = null;
    const cell = this.cellFromClient(e.clientX, e.clientY);
    if (!cell) return;
    const hit = this.renderer.hasLayout(cell.cols, cell.rows)
      ? this.renderer.hitAt(cell.col, cell.row, cell.cols, cell.rows)
      : hitTest(this.app.state, cell.cols, cell.rows, cell.col, cell.row);
    if (hit) {
      const prevMotion = this.app.state.motion;
      const prevAlign = this.app.state.menuAlign;
      void this.app.activate(hit);
      if (this.app.state.motion !== prevMotion) {
        writeStore(LS_GHOST_MOTION, this.app.state.motion ? '1' : '0');
      }
      if (this.app.state.menuAlign !== prevAlign) {
        writeStore(LS_MENU_ALIGN, this.app.state.menuAlign);
      }
      this.dirty = true;
      this.paint();
    }
    this.term.focus();
  };
  private onDomMouseMove = (e: MouseEvent) => {
    if (this.disposed || !this.boundEl) return;
    const cell = this.cellFromClient(e.clientX, e.clientY);
    const key = cell ? `${cell.col},${cell.row},${cell.cols},${cell.rows}` : '';
    if (key === this.lastHoverKey) return;
    this.lastHoverKey = key;
    const hit = cell ? this.renderer.hitAt(cell.col, cell.row, cell.cols, cell.rows) : null;
    const want = hit ? 'pointer' : '';
    if (this.boundEl.style.cursor !== want) {
      this.boundEl.style.cursor = want;
    }
  };
  private onDomWheel = (e: WheelEvent) => {
    if (this.disposed || e.deltaY === 0) return;
    const mode = this.app.state.mode;
    if (mode === 'chat') {
      e.preventDefault();
      void this.app.key('', {name: e.deltaY < 0 ? 'pageup' : 'pagedown'}, 3);
      this.dirty = true;
      this.paint();
      return;
    }
    if (['shell', 'agent', 'sessions', 'web', 'restore', 'provider', 'config', 'add_profile'].includes(mode)) {
      e.preventDefault();
      void this.app.key('', {name: e.deltaY < 0 ? 'up' : 'down'}, 1);
      this.dirty = true;
      this.paint();
    }
  };

  private cellFromClient(
    clientX: number,
    clientY: number
  ): {col: number; row: number; cols: number; rows: number} | null {
    const root = this.term.element;
    if (!root) return null;
    const now = performance.now();
    let rect: DOMRect;
    if (this.cachedRect && now - this.cachedRect.ts < 250) {
      rect = this.cachedRect.rect;
    } else {
      const screen = root.querySelector('.xterm-screen') || root;
      rect = screen.getBoundingClientRect();
      this.cachedRect = {rect, ts: now};
    }
    const cols = Math.max(1, this.term.cols || 80);
    const rows = Math.max(1, this.term.rows || 24);
    if (rect.width <= 0 || rect.height <= 0) return null;
    const rx = clientX - rect.left;
    const ry = clientY - rect.top;
    if (rx < 0 || ry < 0 || rx >= rect.width || ry >= rect.height) return null;
    const col = Math.min(cols - 1, Math.max(0, Math.floor((rx / rect.width) * cols)));
    const row = Math.min(rows - 1, Math.max(0, Math.floor((ry / rect.height) * rows)));
    return {col, row, cols, rows};
  }

  constructor(term: Terminal, cb: PickerTuiHostCallbacks) {
    this.term = term;
    this.cb = cb;
    this.renderer = createRenderer();

    const origin = () => `http://localhost:${process.env.HYPERIA_PORT || '9800'}`;
    const defaults = this.computeDefaults();
    this.paneStorageKey = cb.sessionId ? `hyperia.picker.pane.${cb.sessionId}` : '';
    let restoredSid = cb.sessionId || '';
    let restoredWorkspace = '';
    let restoredMode = '';
    if (this.paneStorageKey) {
      try {
        const raw = window.sessionStorage.getItem(this.paneStorageKey);
        if (raw) {
          const parsed = JSON.parse(raw);
          if (typeof parsed?.sid === 'string' && parsed.sid.trim()) restoredSid = parsed.sid.trim();
          if (typeof parsed?.workspace === 'string' && parsed.workspace.trim()) {
            restoredWorkspace = parsed.workspace.trim();
          }
          if (typeof parsed?.mode === 'string' && parsed.mode.trim()) {
            restoredMode = parsed.mode.trim();
          }
        }
      } catch {
        /* sessionStorage unavailable */
      }
    }
    const preserved = takePreservedSnapshot(cb.sessionId || '');
    const initialMode = preserved?.mode || (restoredMode === 'chat' ? 'chat' : undefined);

    this.app = controller({
      live: true,
      inlineConfig: true,
      sessionId: restoredSid,
      paneId: cb.sessionId || '',
      getWorkspace: () => cb.getWorkspace?.() || restoredWorkspace || '',
      onWorkspaceChange: (cwd: string) => {
        restoredWorkspace = cwd;
        this.persistPaneSession();
        cb.onWorkspaceChange?.(cwd);
      },
      copyText: cb.copyText,
      motion: readStoredMotion(),
      sidecarOrigin: origin(),
      initialState: {
        ...(initialMode ? {mode: initialMode} : {}),
        ...(preserved
          ? {
              history: Array.isArray(preserved.history) ? preserved.history : [],
              input: preserved.input || '',
              cursor: Number(preserved.cursor || 0),
              scroll: Number(preserved.scroll || 0),
              showAllHistory: Boolean(preserved.showAllHistory),
              floatingWidgets: Array.isArray(preserved.floatingWidgets) ? preserved.floatingWidgets : [],
              ...(preserved.mail ? {mail: preserved.mail} : {}),
              selected: Number(preserved.selected ?? 5)
            }
          : {}),
        shell: defaults.shell,
        agent: defaults.agent,
        restore: defaults.restore,
        restoreTitle: 'Saved Tabs',
        inPane: true,
        menuAlign: readStore(LS_MENU_ALIGN) === 'center' ? 'center' : 'left'
      },
      options: (mode: string) => this.loadOptions(mode),
      open: (mode: string, value: string) => this.handleOpen(mode, value),
      onToolMount: cb.onToolMount,
      onToolMountUpdate: cb.onToolMountUpdate,
      onChange: () => {
        this.dirty = true;
        this.persistPaneSession();
        this.scheduleMirror();
      }
    } as any);
    if (preserved && this.app.state?.config) {
      if (typeof preserved.servicesOpen === 'boolean') {
        this.app.state.config.servicesOpen = preserved.servicesOpen;
      }
      if (typeof preserved.serviceExpanded === 'string') {
        this.app.state.config.serviceExpanded = preserved.serviceExpanded;
      }
    }

    this.onWsList = ({rows}) => {
      this.savedWorkspaces = Array.isArray(rows) ? rows : [];
      this.syncDefaults();
    };
    this.onPermResolved = (payload) => {
      if (this.disposed) return;
      if (payload?.requester === 'agent:Ghost 👻' && payload.message) {
        this.app.notifyApproval(payload.message, payload.decision === 'allow');
        this.dirty = true;
        this.paint();
      }
    };
    this.onGhostMailbox = (payload) => {
      if (this.disposed) return;
      const myPane = this.cb.sessionId || '';
      const targetPane = String(payload?.targetPane || '').trim();
      // Per-pane isolation: if mail is scoped to another Ghost pane, ignore it here.
      if (targetPane && myPane && targetPane !== myPane) return;
      const primary =
        (lastActiveGhostHost && activeGhostHosts.has(lastActiveGhostHost) && lastActiveGhostHost) ||
        activeGhostHosts.values().next().value ||
        this;
      const allowAutoWake = targetPane ? targetPane === myPane : primary === this;
      if (typeof (this.app as any).handleMailboxEvent === 'function') {
        (this.app as any).handleMailboxEvent(payload, allowAutoWake);
      }
      this.dirty = true;
      this.paint();
    };
    activeGhostHosts.add(this);
    lastActiveGhostHost = this;
    rpc.on('tab workspaces list', this.onWsList);
    rpc.on('permission resolved', this.onPermResolved);
    rpc.on('ghost mailbox', this.onGhostMailbox);
    try {
      rpc.emit('list tab workspaces');
    } catch {
      /* rpc not ready yet */
    }

    // Enter alternate screen buffer (matching cli/tui/ghost.mjs) + disable
    // auto-wrap so maximize/restore resizes never reflow old TUI frames into
    // scrollback or duplicate the bottom prompt bar. Keep VT mouse reporting
    // OFF so native xterm.js drag-to-select & copy always work.
    this.term.write('\x1b[?1049h\x1b[?7l\x1b[?25l\x1b[?2004h\x1b[0m\x1b[2J\x1b[H');
    const el = this.term.element;
    if (el) {
      this.boundEl = el;
      el.addEventListener('mousedown', this.onDomMouseDown, true);
      el.addEventListener('click', this.onDomClick);
      el.addEventListener('mousemove', this.onDomMouseMove);
      el.addEventListener('wheel', this.onDomWheel, {passive: false});
    }
    this.paint();
    this.scheduleMirror(true);
    this.tick = setInterval(() => this.paint(), 55);
    void this.app.connect();
    void this.refreshN8Providers();
  }

  private async refreshN8Providers(): Promise<string[]> {
    const origin = `http://localhost:${process.env.HYPERIA_PORT || '9800'}`;
    try {
      const res = await fetch(`${origin}/api/n8/providers`, {signal: AbortSignal.timeout(2500)});
      if (!res.ok) return this.n8Providers;
      const data = await res.json();
      if (this.disposed) return this.n8Providers;
      const list = Array.isArray(data?.providers)
        ? data.providers.filter(
            (p: unknown): p is string => typeof p === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$/.test(p)
          )
        : [];
      const locals: LocalAgentEntry[] = Array.isArray(data?.local_agents)
        ? data.local_agents
            .filter(
              (a: any): a is LocalAgentEntry =>
                a &&
                typeof a.name === 'string' &&
                a.name.trim().length > 0 &&
                typeof a.bin === 'string' &&
                typeof a.path === 'string' &&
                a.path.trim().length > 0
            )
            .map((a: LocalAgentEntry) => ({name: a.name.trim(), bin: a.bin.trim(), path: a.path.trim()}))
        : [];
      const running: Array<{name: string; status: string}> = Array.isArray(data?.running_containers)
        ? data.running_containers
            .filter(
              (c: any): c is {name: string; status?: string} =>
                c && typeof c.name === 'string' && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(c.name.trim())
            )
            .map((c: {name: string; status?: string}) => ({
              name: c.name.trim(),
              status: typeof c.status === 'string' ? c.status.trim() : ''
            }))
        : [];
      this.n8Providers = list;
      this.n8RunningContainers = running;
      this.n8Path = typeof data?.path === 'string' ? data.path.trim() : '';
      this.localAgents = locals;
      this.syncDefaults();
    } catch {
      /* sidecar or n8 unavailable */
    }
    return this.n8Providers;
  }

  private shellNames(): string[] {
    const names = pickerShellProfiles(this.cb.getProfiles() || [])
      .map((p: any) => String(p.name))
      .filter((n) => !this.pendingRemoved.has(n.toLowerCase()));
    const seen = new Set(names.map((n) => n.toLowerCase()));
    for (const item of this.pendingCustom) {
      if (item.kind === 'shell' && !seen.has(item.name.toLowerCase())) {
        seen.add(item.name.toLowerCase());
        names.push(item.name);
      }
    }
    return names;
  }

  private agentEntries(): PickerChoiceOption[] {
    const profiles = (this.cb.getProfiles() || []).filter((p: any) => fitsPlatform(p, isWindows));
    const metal: PickerChoiceOption[] = [];
    const seenMetal = new Set<string>();
    const container: PickerChoiceOption[] = [];
    const seenContainer = new Set<string>();
    const n8Wrappers: string[] = [];

    for (const p of profiles) {
      const n = String(p?.name || '').trim();
      if (!n) continue;
      const lower = n.toLowerCase();
      if (N8_WRAPPER_NAMES.has(lower)) {
        if (!n8Wrappers.includes(n)) n8Wrappers.push(n);
        continue;
      }
      if (p.kind === 'agent' || AGENT_NAMES.has(lower)) {
        if (!this.pendingRemoved.has(lower) && !seenMetal.has(lower)) {
          seenMetal.add(lower);
          metal.push({value: n, label: n, group: 'Local (metal)', badge: '[metal]'});
        }
      }
    }
    for (const local of this.localAgents) {
      const lower = local.name.toLowerCase();
      if (!seenMetal.has(lower)) {
        seenMetal.add(lower);
        metal.push({value: local.name, label: local.name, group: 'Local (metal)', badge: '[metal]'});
      }
    }
    for (const prov of this.n8Providers) {
      const label = `n8: ${prov}`;
      const lower = label.toLowerCase();
      if (!seenContainer.has(lower)) {
        seenContainer.add(lower);
        container.push({value: label, label, group: 'Nemesis8 (container)', badge: '[container]'});
      }
    }
    for (const wrap of n8Wrappers) {
      const lower = wrap.toLowerCase();
      if (!seenContainer.has(lower)) {
        seenContainer.add(lower);
        container.push({value: wrap, label: wrap, group: 'Nemesis8 (container)', badge: '[container]'});
      }
    }

    for (const item of this.pendingCustom) {
      if (item.kind === 'agent') {
        const lower = item.name.toLowerCase();
        if (!seenMetal.has(lower)) {
          seenMetal.add(lower);
          metal.push({value: item.name, label: item.name, group: 'Local (metal)', badge: '[metal]'});
        }
      }
    }
    const runningAttach: PickerChoiceOption[] = this.n8RunningContainers.map((c) => ({
      value: `attach: ${c.name}`,
      label: c.status ? `${c.name} (${c.status})` : c.name,
      group: 'Running Containers (n8 attach)',
      badge: '[attach]'
    }));
    return [...runningAttach, ...metal, ...container];
  }

  private agentNames(): string[] {
    return this.agentEntries().map((e) => e.value);
  }

  private computeDefaults(): {shell: string; agent: string; restore: string} {
    const shells = this.shellNames();
    const shell =
      resolvePickerShell(shells, readStore(LS_LAST_SHELL), this.cb.getDefaultProfile() || undefined) ||
      shells[0] ||
      'Choose shell…';

    const agents = this.agentNames();
    const lastAgent = readStore(LS_DEFAULT_AGENT);
    const agent = (lastAgent && agents.includes(lastAgent) ? lastAgent : agents[0]) || 'Choose agent…';

    const lastSession = readStore(LS_DEFAULT_SESSION);
    const savedNames = this.savedWorkspaces.map((w) => w.name);
    const restore = (lastSession && savedNames.includes(lastSession) ? lastSession : savedNames[0]) || 'No saved tabs';

    return {shell, agent, restore};
  }

  syncDefaults() {
    if (this.disposed) return;
    const loadedNames = new Set((this.cb.getProfiles() || []).map((p: any) => String(p?.name || '').toLowerCase()));
    this.pendingCustom = this.pendingCustom.filter((item) => !loadedNames.has(item.name.toLowerCase()));
    for (const name of Array.from(this.pendingRemoved)) {
      if (!loadedNames.has(name)) this.pendingRemoved.delete(name);
    }
    const d = this.computeDefaults();
    this.app.setDefaults({
      shell: d.shell,
      agent: d.agent,
      restore: d.restore,
      restoreTitle: 'Saved Tabs'
    });
  }

  private loadOptions(mode: string): Promise<Array<string | PickerChoiceOption>> {
    if (mode === 'web') return Promise.resolve(readWebHistory());
    if (mode === 'shell') {
      const shells = this.shellNames();
      return Promise.resolve([...shells, ADD_SHELL_LABEL]);
    }
    if (mode === 'agent') {
      return this.refreshN8Providers().then(() => [
        ...this.agentEntries(),
        {value: ADD_AGENT_LABEL, label: ADD_AGENT_LABEL, group: 'Custom', badge: ''}
      ]);
    }
    if (mode === 'restore') {
      return Promise.resolve(this.savedWorkspaces.map((w) => w.name).filter(Boolean));
    }
    return Promise.resolve([]);
  }

  private async handleOpen(mode: string, value: string): Promise<string | null> {
    const origin = `http://localhost:${process.env.HYPERIA_PORT || '9800'}`;
    if (mode === 'dashboard') {
      this.cb.openUrlInPane(`${origin}/dashboard`);
      return null;
    }
    if (mode === 'configure') {
      void this.app.activate('config');
      return null;
    }
    if (mode === 'update') {
      return this.checkVersion(origin);
    }
    if (mode === 'run_command') {
      const cmd = value.trim();
      if (!cmd) return null;
      this.cb.runTerminalCommand(cmd, this.activeCwd());
      return `Opened terminal to run: ${cmd}`;
    }
    if (mode === 'web') {
      const target = value.trim();
      if (!target) {
        return 'Enter a URL to open in a web pane.';
      }
      this.cb.submitUrl(target);
      return null;
    }
    if (mode === 'load_profile') {
      const req = JSON.parse(value) as {kind: 'shell' | 'agent'; name: string};
      const target = String(req.name || '').trim();
      if (!target) return 'Select a profile first.';
      if (target.startsWith('n8: ')) {
        return 'Nemesis8 container providers are managed via `n8 build` — configure Ghost in /config.';
      }
      const profiles = this.cb.getProfiles() || [];
      const found = profiles.find((p: any) => String(p?.name || '').toLowerCase() === target.toLowerCase());
      if (found) {
        const cfg = found.config || {};
        const profileShell = String(cfg.shell || '');
        const base = (profileShell.replace(/\\/g, '/').split('/').pop() || profileShell).toLowerCase();
        const isKnownBaseShell = /^(pwsh|powershell|cmd|bash|zsh|fish|sh|wsl)(\.exe)?$/.test(base);
        const useBase = req.kind === 'shell' && (Boolean(cfg.baseShell) || (!cfg.command && isKnownBaseShell));
        const executable = useBase ? String(cfg.baseShell || profileShell) : profileShell;
        const args = cfg.command
          ? String(cfg.command)
          : useBase
            ? (Array.isArray(cfg.shellArgs) ? cfg.shellArgs : []).join(' ')
            : (Array.isArray(cfg.shellArgs) ? cfg.shellArgs : []).join(', ');
        this.app.openAddProfile(req.kind, this.cb.getDefaultBaseShell(), {
          name: String(found.name),
          originalName: String(found.name),
          executable,
          args,
          env: cfg.env && typeof cfg.env === 'object' ? cfg.env : {},
          canDelete: true
        });
        return null;
      }
      const local = this.localAgents.find((a) => a.name.toLowerCase() === target.toLowerCase());
      if (local) {
        this.app.openAddProfile('agent', '', {
          name: local.name,
          originalName: '',
          executable: local.path || local.bin,
          args: '',
          env: {},
          canDelete: false
        });
        return null;
      }
      return `Profile "${target}" not found.`;
    }
    if (mode === 'delete_profile') {
      const req = JSON.parse(value) as {kind: 'shell' | 'agent'; name: string};
      const target = String(req.name || '').trim();
      if (!target) return 'No profile specified.';
      this.cb.deleteCustomProfile(target);
      this.pendingRemoved.add(target.toLowerCase());
      this.pendingCustom = this.pendingCustom.filter((x) => x.name.toLowerCase() !== target.toLowerCase());
      this.syncDefaults();
      return `Removed "${target}".`;
    }
    if (mode === 'add_profile') {
      const payload = JSON.parse(value) as CustomProfilePayload;
      this.cb.saveCustomProfile(payload);
      this.pendingRemoved.delete(payload.name.toLowerCase());
      if (payload.originalName && payload.originalName.toLowerCase() !== payload.name.toLowerCase()) {
        this.pendingRemoved.add(payload.originalName.toLowerCase());
        this.pendingCustom = this.pendingCustom.filter(
          (x) => x.name.toLowerCase() !== payload.originalName?.toLowerCase()
        );
      }
      if (
        !this.pendingCustom.some((x) => x.kind === payload.kind && x.name.toLowerCase() === payload.name.toLowerCase())
      ) {
        this.pendingCustom.push({kind: payload.kind, name: payload.name});
      }
      if (payload.kind === 'agent') {
        writeStore(LS_DEFAULT_AGENT, payload.name);
      } else {
        writeStore(LS_LAST_SHELL, payload.name);
        reportLastUsedShell(payload.name);
      }
      this.syncDefaults();
      return `Saved ${payload.kind} "${payload.name}".`;
    }
    if (mode === 'shell') {
      if (value === ADD_SHELL_LABEL) {
        this.app.openAddProfile('shell', this.cb.getDefaultBaseShell());
        return null;
      }
      writeStore(LS_LAST_SHELL, value);
      reportLastUsedShell(value);
      this.cb.launchProfile(value, this.activeCwd());
      return null;
    }
    if (mode === 'agent') {
      if (value === ADD_AGENT_LABEL || value === '+ add an agent') {
        this.app.openAddProfile('agent');
        return null;
      }
      if (value.startsWith('attach: ')) {
        const container = value.slice(8).trim();
        if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(container)) {
          throw new Error('Invalid Nemesis8 container name.');
        }
        if (this.cb.attachN8Container) {
          this.cb.attachN8Container(container, this.n8Path || undefined, this.activeCwd());
        } else {
          this.cb.runTerminalCommand(`${this.n8Path || 'n8'} attach ${container}`, this.activeCwd());
        }
        return null;
      }
      if (value.startsWith('n8: ')) {
        const provider = value.slice(4).trim();
        if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$/.test(provider)) {
          throw new Error('Invalid Nemesis8 provider name.');
        }
        writeStore(LS_DEFAULT_AGENT, value);
        this.cb.launchN8Provider(provider, this.n8Path || undefined, this.activeCwd());
        return null;
      }
      writeStore(LS_DEFAULT_AGENT, value);
      const hasProfile = (this.cb.getProfiles() || []).some(
        (p: any) => String(p?.name || '').toLowerCase() === value.toLowerCase()
      );
      if (!hasProfile) {
        const local = this.localAgents.find((a) => a.name.toLowerCase() === value.toLowerCase());
        if (local) {
          this.cb.launchLocalAgent(local.name, local.path || local.bin, this.activeCwd());
          return null;
        }
      }
      this.cb.launchProfile(value, this.activeCwd());
      return null;
    }
    if (mode === 'restore') {
      if (!value || value === 'No saved tabs') {
        throw new Error('No saved tabs available to restore.');
      }
      writeStore(LS_DEFAULT_SESSION, value);
      rpc.emit('restore tab workspace', {name: value});
      return `Restored ${value}.`;
    }
    return null;
  }

  private activeCwd(): string | undefined {
    const ws = String(this.app?.state?.session?.workspace || this.cb.getWorkspace?.() || '').trim();
    return ws || undefined;
  }

  syncWorkspace(cwd: string) {
    if (this.disposed || !cwd) return;
    this.app?.syncWorkspace?.(cwd);
    this.persistPaneSession();
    this.dirty = true;
    this.paint();
  }

  private persistPaneSession() {
    const payload = JSON.stringify({
      sid: String(this.app.state.session.id || ''),
      workspace: String(this.app.state.session.workspace || ''),
      mode: String(this.app.state.mode || 'pick')
    });
    if (payload === this.lastPersisted) return;
    this.lastPersisted = payload;
    try {
      window.sessionStorage.setItem(this.paneStorageKey, payload);
    } catch {
      /* sessionStorage unavailable */
    }
  }

  private async checkVersion(origin: string): Promise<string> {
    const [statusRes, pubRes] = await Promise.all([
      fetch(`${origin}/api/status`, {cache: 'no-store'}),
      fetch(PUBLISHED_VERSION_URL, {cache: 'no-store', credentials: 'omit'})
    ]);
    if (!statusRes.ok) throw new Error(`Hyperia status returned HTTP ${statusRes.status}.`);
    if (!pubRes.ok) throw new Error(`Release service returned HTTP ${pubRes.status}.`);
    const statusJson = await statusRes.json();
    const running = normalizeVersion(statusJson?.version);
    const pubText = (await pubRes.text()).trim();
    let latestRaw = pubText;
    try {
      const pubJson = JSON.parse(pubText);
      if (pubJson && typeof pubJson === 'object') {
        latestRaw = String(pubJson.version || pubJson.tag_name || '');
      }
    } catch {
      /* plain text */
    }
    const latest = normalizeVersion(latestRaw);
    if (!/^\d+\.\d+(\.\d+)?$/.test(running) || !/^\d+\.\d+(\.\d+)?$/.test(latest)) {
      throw new Error('Invalid version format.');
    }
    const delta = compareSemver(running, latest);
    if (delta === 0) return `Hyperia v${running} is up to date.`;
    if (delta < 0) return `Hyperia v${running} is ahead of published v${latest}.`;
    const cmd = isWindows
      ? 'irm https://deepbluedynamics.com/hyperia/install.ps1 | iex'
      : 'curl -fsSL https://deepbluedynamics.com/hyperia/install.sh | sh';
    return `Hyperia v${running} installed · v${latest} available. Update in a shell: ${cmd}`;
  }

  pasteText(text: string) {
    if (this.disposed || !text) return;
    // eslint-disable-next-line no-control-regex
    const clean = text.replace(/\x1b/g, '');
    if (!clean) return;
    this.handleData(`\x1b[200~${clean}\x1b[201~`);
  }

  handleData(chunk: string) {
    if (this.disposed) return;
    lastActiveGhostHost = this;
    const events = this.vtDecoder.feed(chunk);
    const cols = Math.max(1, this.term.cols || 80);
    const rows = Math.max(1, this.term.rows || 24);
    const page = Math.max(1, rows - 9);
    const prevMotion = this.app.state.motion;
    const prevAlign = this.app.state.menuAlign;

    for (const ev of events) {
      if (ev.type === 'mouse') {
        if (ev.press && ev.button === 0 && ev.x > 0 && ev.y > 0) {
          const hit = hitTest(this.app.state, cols, rows, ev.x - 1, ev.y - 1);
          if (hit) void this.app.activate(hit);
        } else if (ev.press && (ev.button === 64 || ev.button === 65)) {
          const isChat = this.app.state.mode === 'chat';
          void this.app.key(
            '',
            {name: ev.button === 64 ? (isChat ? 'pageup' : 'up') : isChat ? 'pagedown' : 'down'},
            3
          );
        }
      } else {
        const key = (ev.key || {}) as {name?: string; ctrl?: boolean; meta?: boolean; shift?: boolean};
        if (key.ctrl && key.name === 'c' && this.app.state.busy) {
          void this.app.stop();
        } else {
          void this.app.key(ev.ch || '', key, page);
        }
      }
    }

    if (this.app.state.motion !== prevMotion) {
      writeStore(LS_GHOST_MOTION, this.app.state.motion ? '1' : '0');
    }
    if (this.app.state.menuAlign !== prevAlign) {
      writeStore(LS_MENU_ALIGN, this.app.state.menuAlign);
    }
    this.dirty = true;
    this.paint();
  }

  handleResize() {
    if (this.disposed) return;
    this.cachedRect = null;
    this.lastHoverKey = '';
    this.renderer.reset();
    this.term.write('\x1b[0m\x1b[2J\x1b[H');
    this.dirty = true;
    this.paint();
    this.scheduleMirror();
  }

  private scheduleMirror(immediate = false) {
    if (this.disposed || !this.cb.onMirror) return;
    const st = this.app?.state;
    if (!st) return;
    const mode = String(st.mode || 'pick');
    const busy = Boolean(st.busy);
    const shouldFlushNow = immediate || (this.lastMirroredBusy && !busy) || mode !== this.lastMirroredMode;
    if (shouldFlushNow) {
      if (this.mirrorTimer) {
        clearTimeout(this.mirrorTimer);
        this.mirrorTimer = null;
      }
      this.flushMirror();
      return;
    }
    if (this.mirrorTimer) return;
    const delayMs = busy ? 900 : 280;
    this.mirrorTimer = setTimeout(() => {
      this.mirrorTimer = null;
      this.flushMirror();
    }, delayMs);
  }

  private flushMirror() {
    if (this.disposed || !this.cb.onMirror) return;
    const st = this.app?.state;
    if (!st) return;
    const cols = Math.max(2, this.term.cols || 80);
    const rows = Math.max(2, this.term.rows || 24);
    const mode = String(st.mode || 'pick');
    const busy = Boolean(st.busy);
    const provider = String(st.provider || '');
    const model = String(st.model || '');
    let plain = this.renderer.plainScreen(cols, rows);
    if (plain === null) {
      const {grid} = renderFrame({...st, motion: false}, cols, rows, 0);
      plain = grid
        .map((row: any[]) =>
          Array.from(row, (cell: any) => (cell ? (cell[0] || '') : ' '))
            .join('')
            .replace(/\s+$/, '')
        )
        .join('\n')
        .replace(/\n+$/, '');
    }
    const meta = `${mode}|${busy ? 1 : 0}|${provider}|${model}|${cols}x${rows}`;
    const screenChanged = plain !== this.lastMirroredScreen;
    const metaChanged = meta !== this.lastMirroredMeta;
    if (!screenChanged && !metaChanged) return;
    this.lastMirroredMeta = meta;
    this.lastMirroredBusy = busy;
    this.lastMirroredMode = mode;
    if (screenChanged) this.lastMirroredScreen = plain;
    this.cb.onMirror({
      mode,
      busy,
      provider,
      model,
      ...(screenChanged ? {screen: plain} : {}),
      cols,
      rows
    });
  }

  private paint() {
    if (this.disposed) return;
    if (typeof document !== 'undefined' && document.hidden) return;
    const el = this.term.element;
    if (el && el.offsetWidth === 0 && el.offsetHeight === 0) return;
    const now = performance.now();
    const isLoading = this.app.state.busy || this.app.state.loadingOptions || Boolean(this.app.state.config?.loading);
    const hasLiveWidgets = Array.isArray(this.app.state.floatingWidgets) && this.app.state.floatingWidgets.length > 0;
    if (this.app.state.motion || isLoading || hasLiveWidgets) this.elapsed += (now - this.prevMs) / 1000;
    this.prevMs = now;
    if (!this.dirty && !this.app.state.motion && !isLoading && !hasLiveWidgets) return;
    const cols = this.term.cols || 0;
    const rows = this.term.rows || 0;
    if (cols < 1 || rows < 1) return;
    this.dirty = false;
    this.lastHoverKey = '';
    const frame = this.renderer.render(this.app.state, cols, rows, this.elapsed);
    if (frame) this.term.write(frame);
  }

  dispose(permanent = false) {
    if (this.disposed) return;
    this.disposed = true;
    const sidKey = this.cb.sessionId || '';
    if (permanent) {
      if (sidKey) preservedPaneSnapshots.delete(sidKey);
      if (this.paneStorageKey) {
        try {
          window.sessionStorage.removeItem(this.paneStorageKey);
        } catch {
          /* sessionStorage unavailable */
        }
      }
    } else if (sidKey && this.app?.state) {
      const st = this.app.state;
      savePreservedSnapshot(sidKey, {
        savedAt: Date.now(),
        mode: String(st.mode || 'pick'),
        history: Array.isArray(st.history) ? st.history.slice(-400) : [],
        input: String(st.input || ''),
        cursor: Number(st.cursor || 0),
        scroll: Number(st.scroll || 0),
        showAllHistory: Boolean(st.showAllHistory),
        floatingWidgets: Array.isArray(st.floatingWidgets) ? st.floatingWidgets.slice() : [],
        mail: st.mail ? {...st.mail} : undefined,
        selected: Number(st.selected ?? 5),
        servicesOpen: st.config?.servicesOpen,
        serviceExpanded: st.config?.serviceExpanded
      });
      this.persistPaneSession();
    }
    if (this.tick) {
      clearInterval(this.tick);
      this.tick = null;
    }
    if (this.mirrorTimer) {
      clearTimeout(this.mirrorTimer);
      this.mirrorTimer = null;
    }
    if (this.boundEl) {
      this.boundEl.removeEventListener('mousedown', this.onDomMouseDown, true);
      this.boundEl.removeEventListener('click', this.onDomClick);
      this.boundEl.removeEventListener('mousemove', this.onDomMouseMove);
      this.boundEl.removeEventListener('wheel', this.onDomWheel);
      this.boundEl.style.cursor = '';
      this.boundEl = null;
    }
    activeGhostHosts.delete(this);
    if (lastActiveGhostHost === this) {
      lastActiveGhostHost = activeGhostHosts.values().next().value || null;
    }
    rpc.removeListener('tab workspaces list', this.onWsList);
    rpc.removeListener('permission resolved', this.onPermResolved);
    rpc.removeListener('ghost mailbox', this.onGhostMailbox);
    this.vtDecoder.reset();
    this.app.detach();
    try {
      this.term.write('\x1b[0m\x1b[?2004l\x1b[?25h\x1b[?7h\x1b[?1049l\x1b[2J\x1b[H');
    } catch {
      /* terminal already disposed */
    }
  }
}
