import type {Terminal} from '@xterm/xterm';

import {controller} from '../../cli/tui/controller.mjs';
import {createRenderer, hitTest} from '../../cli/tui/screen.mjs';
import {decodeVtInput} from '../../cli/tui/vt-input.mjs';
import rpc from '../rpc';
import {profileFitsPlatform as fitsPlatform} from '../utils/native-shell';
import {LS_LAST_SHELL, reportLastUsedShell, resolvePickerShell} from '../utils/picker-shell';

import {pickerShellProfiles} from './new-pane-picker';

type TuiController = ReturnType<typeof controller>;
type TuiRenderer = ReturnType<typeof createRenderer>;

// Shared-engine Electron host for the Hyperia Picker + Ghost TUI.
// Drives cli/tui/screen.mjs + cli/tui/controller.mjs directly into xterm.js
// (term.write / term.onData / term.onResize) with NO PTY and NO HTML form.

const isWindows =
  (typeof navigator !== 'undefined' && ['Windows', 'Win16', 'Win32', 'WinCE'].includes(navigator.platform)) ||
  process.platform === 'win32';

const AGENT_NAMES = new Set([
  'claude code',
  'nemesis8',
  'nemesis8 danger',
  'antigravity',
  'codex',
  'opencode',
  'grok',
  'hermes',
  'pi'
]);

const LS_DEFAULT_AGENT = 'hyperia.picker.defaultAgent';
const LS_DEFAULT_SESSION = 'hyperia.picker.defaultSession';
const LS_GHOST_MOTION = 'hyperia.picker.ghostMotion';
const LS_MENU_ALIGN = 'hyperia.picker.menuAlign';
const PUBLISHED_VERSION_URL = 'https://deepbluedynamics.com/api/hyperia/version';

const ADD_SHELL_LABEL = '+ add a shell';
const ADD_AGENT_LABEL = '+ add an agent';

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

export interface PickerTuiHostCallbacks {
  getProfiles: () => any[];
  getDefaultProfile: () => string | undefined;
  launchProfile: (profile: string) => void;
  launchN8Provider: (provider: string, n8Path?: string) => void;
  submitUrl: (url: string) => void;
  openUrlInPane: (url: string) => void;
  openCustomModal: (kind: 'shell' | 'agent') => void;
}

export class PickerTuiHost {
  private term: Terminal;
  private cb: PickerTuiHostCallbacks;
  private renderer: TuiRenderer;
  private app: TuiController;
  private tick: ReturnType<typeof setInterval> | null = null;
  private dirty = true;
  private disposed = false;
  private elapsed = 0;
  private prevMs = performance.now();
  private savedWorkspaces: Array<{name: string; updatedAt?: string}> = [];
  private n8Providers: string[] = [];
  private n8Path = '';
  private onWsList: (payload: {rows?: Array<{name: string; updatedAt?: string}>}) => void;
  private downPos: {x: number; y: number} | null = null;
  private boundEl: HTMLElement | null = null;
  private onDomMouseDown = (e: MouseEvent) => {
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
    const cell = this.cellFromClient(e.clientX, e.clientY);
    if (!cell) return;
    const hit = hitTest(this.app.state, cell.cols, cell.rows, cell.col, cell.row);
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
    const hit = cell ? hitTest(this.app.state, cell.cols, cell.rows, cell.col, cell.row) : null;
    this.boundEl.style.cursor = hit ? 'pointer' : '';
  };
  private onDomWheel = (e: WheelEvent) => {
    if (this.disposed || this.app.state.mode !== 'chat') return;
    if (e.deltaY === 0) return;
    e.preventDefault();
    void this.app.key('', {name: e.deltaY < 0 ? 'pageup' : 'pagedown'}, 3);
    this.dirty = true;
    this.paint();
  };

  private cellFromClient(
    clientX: number,
    clientY: number
  ): {col: number; row: number; cols: number; rows: number} | null {
    const root = this.term.element;
    if (!root) return null;
    const screen = root.querySelector('.xterm-screen') || root;
    const rect = screen.getBoundingClientRect();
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

    this.app = controller({
      live: true,
      inlineConfig: true,
      motion: readStoredMotion(),
      sidecarOrigin: origin(),
      initialState: {
        shell: defaults.shell,
        agent: defaults.agent,
        restore: defaults.restore,
        restoreTitle: 'Saved Tabs',
        menuAlign: readStore(LS_MENU_ALIGN) === 'center' ? 'center' : 'left'
      },
      options: (mode: string) => this.loadOptions(mode),
      open: (mode: string, value: string) => this.handleOpen(mode, value),
      onChange: () => {
        this.dirty = true;
      }
    } as any);

    this.onWsList = ({rows}) => {
      this.savedWorkspaces = Array.isArray(rows) ? rows : [];
      this.syncDefaults();
    };
    rpc.on('tab workspaces list', this.onWsList);
    try {
      rpc.emit('list tab workspaces');
    } catch {
      /* rpc not ready yet */
    }

    // Hide hardware cursor and enable bracketed paste, but keep VT mouse
    // reporting OFF so native xterm.js drag-to-select & copy always work.
    // Clicks, hover pointer, and wheel scroll are handled directly via DOM.
    this.term.write('\x1b[?25l\x1b[?2004h\x1b[0m\x1b[2J\x1b[H');
    const el = this.term.element;
    if (el) {
      this.boundEl = el;
      el.addEventListener('mousedown', this.onDomMouseDown, true);
      el.addEventListener('click', this.onDomClick);
      el.addEventListener('mousemove', this.onDomMouseMove);
      el.addEventListener('wheel', this.onDomWheel, {passive: false});
    }
    this.paint();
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
      this.n8Providers = list;
      this.n8Path = typeof data?.path === 'string' ? data.path.trim() : '';
      this.syncDefaults();
    } catch {
      /* sidecar or n8 unavailable */
    }
    return this.n8Providers;
  }

  private shellNames(): string[] {
    return pickerShellProfiles(this.cb.getProfiles() || []).map((p: any) => String(p.name));
  }

  private agentNames(): string[] {
    const profiles = (this.cb.getProfiles() || []).filter((p: any) => fitsPlatform(p, isWindows));
    const names: string[] = [];
    for (const p of profiles) {
      const n = String(p?.name || '').trim();
      if (!n) continue;
      if (p.kind === 'agent' || AGENT_NAMES.has(n.toLowerCase())) {
        if (!names.includes(n)) names.push(n);
      }
    }
    for (const prov of this.n8Providers) {
      const label = `n8: ${prov}`;
      if (!names.includes(label)) names.push(label);
    }
    if (!names.includes('Hyperia')) names.push('Hyperia');
    return names;
  }

  private computeDefaults(): {shell: string; agent: string; restore: string} {
    const shells = this.shellNames();
    const shell =
      resolvePickerShell(shells, readStore(LS_LAST_SHELL), this.cb.getDefaultProfile() || undefined) ||
      shells[0] ||
      'Choose shell…';

    const agents = this.agentNames();
    const lastAgent = readStore(LS_DEFAULT_AGENT);
    const agent = (lastAgent && agents.includes(lastAgent) ? lastAgent : agents[0]) || 'Hyperia';

    const lastSession = readStore(LS_DEFAULT_SESSION);
    const savedNames = this.savedWorkspaces.map((w) => w.name);
    const restore = (lastSession && savedNames.includes(lastSession) ? lastSession : savedNames[0]) || 'No saved tabs';

    return {shell, agent, restore};
  }

  syncDefaults() {
    if (this.disposed) return;
    const d = this.computeDefaults();
    this.app.setDefaults({
      shell: d.shell,
      agent: d.agent,
      restore: d.restore,
      restoreTitle: 'Saved Tabs'
    });
  }

  private loadOptions(mode: string): Promise<string[]> {
    if (mode === 'web') return Promise.resolve(readWebHistory());
    if (mode === 'shell') {
      const shells = this.shellNames();
      return Promise.resolve([...shells, ADD_SHELL_LABEL]);
    }
    if (mode === 'agent') {
      return this.refreshN8Providers().then(() => [...this.agentNames(), ADD_AGENT_LABEL]);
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
      this.cb.openUrlInPane(`${origin}/agent/config`);
      return null;
    }
    if (mode === 'update') {
      return this.checkVersion(origin);
    }
    if (mode === 'web') {
      const target = value.trim();
      if (!target) {
        this.cb.openUrlInPane(`${origin}/guide`);
        return null;
      }
      this.cb.submitUrl(target);
      return null;
    }
    if (mode === 'shell') {
      if (value === ADD_SHELL_LABEL) {
        this.cb.openCustomModal('shell');
        return null;
      }
      writeStore(LS_LAST_SHELL, value);
      reportLastUsedShell(value);
      this.cb.launchProfile(value);
      return null;
    }
    if (mode === 'agent') {
      if (value === ADD_AGENT_LABEL) {
        this.cb.openCustomModal('agent');
        return null;
      }
      if (value.toLowerCase() === 'hyperia') {
        writeStore(LS_DEFAULT_AGENT, 'Hyperia');
        void this.app.activate('chat');
        return null;
      }
      if (value.startsWith('n8: ')) {
        const provider = value.slice(4).trim();
        if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$/.test(provider)) {
          throw new Error('Invalid Nemesis8 provider name.');
        }
        writeStore(LS_DEFAULT_AGENT, value);
        this.cb.launchN8Provider(provider, this.n8Path || undefined);
        return null;
      }
      writeStore(LS_DEFAULT_AGENT, value);
      this.cb.launchProfile(value);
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

  handleData(chunk: string) {
    if (this.disposed) return;
    const events = decodeVtInput(chunk);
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
          void this.app.key('', {name: ev.button === 64 ? 'pageup' : 'pagedown'}, 3);
        }
      } else {
        const key = (ev.key || {}) as {name?: string; ctrl?: boolean; meta?: boolean};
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
    this.renderer.reset();
    this.dirty = true;
    this.paint();
  }

  private paint() {
    if (this.disposed) return;
    const now = performance.now();
    if (this.app.state.motion) this.elapsed += (now - this.prevMs) / 1000;
    this.prevMs = now;
    if (!this.dirty && !this.app.state.motion && !this.app.state.busy) return;
    const cols = this.term.cols || 0;
    const rows = this.term.rows || 0;
    if (cols < 1 || rows < 1) return;
    this.dirty = false;
    const frame = this.renderer.render(this.app.state, cols, rows, this.elapsed);
    if (frame) this.term.write(frame);
  }

  dispose() {
    if (this.disposed) return;
    this.disposed = true;
    if (this.tick) {
      clearInterval(this.tick);
      this.tick = null;
    }
    if (this.boundEl) {
      this.boundEl.removeEventListener('mousedown', this.onDomMouseDown, true);
      this.boundEl.removeEventListener('click', this.onDomClick);
      this.boundEl.removeEventListener('mousemove', this.onDomMouseMove);
      this.boundEl.removeEventListener('wheel', this.onDomWheel);
      this.boundEl.style.cursor = '';
      this.boundEl = null;
    }
    rpc.removeListener('tab workspaces list', this.onWsList);
    void this.app.stop();
    try {
      this.term.write('\x1b[?2004l\x1b[?25h\x1b[0m\x1b[2J\x1b[H');
    } catch {
      /* terminal already disposed */
    }
  }
}
