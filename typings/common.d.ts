import type {ExecFileOptions, ExecOptions} from 'child_process';

import type {IpcMain, IpcRenderer} from 'electron';

import type parseUrl from 'parse-url';

import type {configOptions} from './config';

export type Session = {
  uid: string;
  rows?: number | null;
  cols?: number | null;
  splitDirection?: 'HORIZONTAL' | 'VERTICAL';
  shell: string | null;
  pid: number | null;
  activeUid?: string;
  profile: string;
  groupUid?: string;
  url?: string;
  cwd?: string;
  isNewGroup?: boolean;
  isRestore?: boolean;
  lastCommand?: string;
  /** Tab-workspace resume-once (#183): human-checked at save; EXECUTED once on restore. */
  resumeOnce?: {command: string; source: string};
  // Typed into the fresh PTY WITHOUT a newline (user reviews, presses Enter).
  prefillCommand?: string;
  splitPlacement?: 'BEFORE' | 'AFTER';
  layoutPattern?: string;
  // Clone launch (lib/utils/clone-launch.ts): its command runs once here; a layout clones it into every pane.
  clone?: {profile: string; command?: string; cwd?: string};
  shellState?: {
    state: 'idle' | 'busy' | 'running';
    lastExit?: number;
    command?: string;
    app?: {name: string; path: string; cmdline: string; pid: number};
  };
  isAgentInitiated?: boolean;
};

export type sessionExtraOptions = {
  uid?: string;
  isRestore?: boolean;
  lastCommand?: string;
  prefillCommand?: string;
  cwd?: string;
  splitDirection?: 'HORIZONTAL' | 'VERTICAL';
  splitPlacement?: 'BEFORE' | 'AFTER';
  activeUid?: string | null;
  isNewGroup?: boolean;
  rows?: number;
  cols?: number;
  shell?: string;
  shellArgs?: string[];
  profile?: string;
  groupUid?: string;
  url?: string;
  layoutPattern?: string;
  clone?: {profile: string; command?: string; cwd?: string};
  isAgentInitiated?: boolean;
};

export type MainEvents = {
  close: never;
  /** Close this window without re-prompting about active processes (#148). */
  'close-no-confirm': never;
  'layout-ready': never;
  command: string;
  data: {uid: string | null; data: string; escaped?: boolean};
  exit: {uid: string};
  'info renderer': {uid: string; type: string};
  init: null;
  maximize: never;
  minimize: never;
  new: sessionExtraOptions;
  'open context menu': string;
  'open edit context menu': Record<string, never>;
  'open external': {url: string};
  /** Right-clicked a URL in a terminal — show link-only actions (#15). */
  'open link context menu': {link: string};
  'open hamburger menu': {x: number; y: number};
  'quit and install': never;
  resize: {uid: string; cols: number; rows: number};
  'session set xterm title': {uid: string; title: string; manual?: boolean};
  'session set active': {uid: string};
  'session set description': {uid: string; description: string};
  'session set tab name': {uid: string; tabName: string};
  /** Web-pane URL snapshot {termGroupUid → url} for this window (#84). */
  'session web url': {urls: Record<string, string>};
  'session layout sync': Array<{
    rootGroupUid: string;
    order: number;
    active: boolean;
    panes: Array<{
      uid: string;
      splitLabel: string;
      isWeb: boolean;
      isAi: boolean;
      title: string;
      shellName: string;
      url?: string;
      active: boolean;
      /** Pane is running a foreground program (#148) — used by close guards. */
      busy: boolean;
    }>;
  }>;
  /** Renderer asks main to confirm closing a tab that has active panes (#148). */
  'confirm-close-tab': {uid: string; names: string[]};
  /** Renderer confirms the in-app close modal is on screen (cancels native fallback) (#148). */
  'close-confirm-ack': {id: number};
  /** Renderer's answer to the in-app close modal (#148). */
  'close-confirm-reply': {id: number; ok: boolean};
  'permission request': {
    id: string;
    requester: string;
    requesterName?: string;
    requesterPane: string;
    targetPane: string;
    purpose?: string;
    action?: string;
    recipientLabel?: string;
    subject?: string;
  };
  'permission resolved': {targetPane: string; decision: string; id?: string; requester?: string; action?: string; message?: string};
  'ghost mailbox': {unread: number; incoming: boolean; targetPane?: string; messageId?: string; from?: string; subject?: string};
  'agent toast': {id: string; requester: string; action: string};
  'audio notice': {id: string; name: string; active: boolean};
  'tab bell': {uid: string};
  'input held': {opId: string; pane: string; kind: string; from: string; preview: string};
  'input held cleared': {opId: string};
  unmaximize: never;
  'web-pane-reload': string;
  'web-pane-click-result': {uid: string; result: any};
  'web-pane-read-result': {uid: string; result: any};
  'web-pane-eval-result': {uid: string; result: any};
  'web-pane-mouse-result': {uid: string; result: any};
  'split request vertical': {
    activeUid?: string | null;
    profile?: string | null;
    url?: string;
    splitPlacement?: 'BEFORE' | 'AFTER';
    isAgentInitiated?: boolean;
    cwd?: string;
  };
  'split request horizontal': {
    activeUid?: string | null;
    profile?: string | null;
    url?: string;
    splitPlacement?: 'BEFORE' | 'AFTER';
    isAgentInitiated?: boolean;
    cwd?: string;
  };
  'split web pane req': {
    activeUid?: string | null;
    url?: string;
    direction?: 'HORIZONTAL' | 'VERTICAL';
    isAgentInitiated?: boolean;
  };
  'clone request vertical': any;
  'clone request horizontal': any;
  'layout-state-reply': any;
  'web-pane-zoom-in': {uid: string};
  'web-pane-zoom-out': {uid: string};
  'web-pane-zoom-reset': {uid: string};
  'picker-zoom-in': {uid: string};
  'picker-zoom-out': {uid: string};
  'picker-zoom-reset': {uid: string};
  'session-cd': {uid: string; path: string};
  'picker-cwd-change': {uid: string; path: string};
  'picker-tui-mirror': {
    uid: string;
    mode: string;
    busy: boolean;
    provider: string;
    model: string;
    screen?: string;
    cols: number;
    rows: number;
  };
  /** Copy OS-dragged files into an idle terminal pane's cwd (drag-and-drop). */
  'pane copy files': {uid: string; cwd: string; paths: string[]};
  /** Tab-scoped workspace save (#183): renderer-captured tab layout + choices. */
  'save tab workspace': {name: string; overwrite: boolean; layout: any; autosave?: boolean};
  /** Ask main for the tab-scoped workspace library (the + menu's list). */
  'list tab workspaces': never;
  /** Restore a saved tab-workspace into THIS window as a new tab (#183). */
  'restore tab workspace': {name: string};
  /** Delete a saved tab-workspace by name; main echoes back a fresh list. */
  'delete tab workspace': {name: string};
};

export type RendererEvents = {
  /** Last window's last pane closed — open a fresh picker instead of quitting. */
  'reset-to-picker': never;
  'session-cd-reply': {uid: string; applied?: boolean; queued?: boolean; refused?: boolean; reason?: string};
  /** Result of a drag-and-drop file copy into a pane's cwd. */
  'pane copy files done': {uid: string; ok: boolean; dir: string; count: number; names?: string[]; error?: string};
  ready: never;
  'session rename': {uid: string; name: string};
  'session rename pane': {uid: string; name: string};
  'pane style': {uid: string; style: Record<string, any> | null};
  'session set active': {uid: string};
  'web-pane-click': {uid: string; text?: string; selector?: string};
  'web-pane-read': {uid: string};
  'web-pane-eval': {uid: string; js: string};
  'web-pane-mouse': {uid: string; x: number; y: number; action?: string};
  'add notification': {text: string; url: string; dismissable: boolean};
  'update available': {releaseNotes: string; releaseName: string; releaseUrl: string; canInstall: boolean};
  'open ssh': ReturnType<typeof parseUrl>;
  'open file': {path: string};
  'move jump req': number | 'last';
  'reset fontSize req': never;
  'move left req': never;
  'move right req': never;
  'move tab left req': never;
  'move tab right req': never;
  'prev pane req': never;
  'decrease fontSize req': never;
  'increase fontSize req': never;
  'next pane req': never;
  'session break req': never;
  'session quit req': never;
  'session search close': never;
  'session search': never;
  'session stop req': never;
  'session tmux req': never;
  'session del line beginning req': never;
  'session del line end req': never;
  'session del word left req': never;
  'session del word right req': never;
  'session move line beginning req': never;
  'session move line end req': never;
  'session move word left req': never;
  'session move word right req': never;
  'term selectAll': never;
  reload: never;
  'session clear req': never;
  'split request horizontal': {
    activeUid?: string | null;
    profile?: string | null;
    url?: string;
    splitPlacement?: 'BEFORE' | 'AFTER';
    isAgentInitiated?: boolean;
    cwd?: string;
  };
  'split web pane req': {
    activeUid?: string | null;
    url?: string;
    direction?: 'HORIZONTAL' | 'VERTICAL';
    isAgentInitiated?: boolean;
  };
  'split request vertical': {
    activeUid?: string | null;
    profile?: string | null;
    url?: string;
    splitPlacement?: 'BEFORE' | 'AFTER';
    isAgentInitiated?: boolean;
    cwd?: string;
  };
  'clone request vertical': any;
  'clone request horizontal': any;
  'termgroup add req': {activeUid?: string | null; profile?: string | null; isAgentInitiated?: boolean; cwd?: string};
  'termgroup close req': never;
  'termgroup close pane req': {uid: string};
  'web-pane-reload': string;
  'session add': Session;
  'session data': string;
  'session cwd': {uid: string; cwd: string};
  'session exit': {uid: string};
  'session shellstate': {
    uid: string;
    shellState: {
      state: 'idle' | 'busy' | 'running';
      lastExit?: number;
      command?: string;
      app?: {name: string; path: string; cmdline: string; pid: number};
    };
  };
  'permission request': {
    id: string;
    requester: string;
    requesterName?: string;
    requesterPane: string;
    targetPane: string;
    purpose?: string;
    action?: string;
    recipientLabel?: string;
    subject?: string;
  };
  'permission resolved': {targetPane: string; decision: string; id?: string; requester?: string; action?: string; message?: string};
  'ghost mailbox': {unread: number; incoming: boolean; targetPane?: string; messageId?: string; from?: string; subject?: string};
  'agent toast': {id: string; requester: string; action: string};
  'audio notice': {id: string; name: string; active: boolean};
  'tab bell': {uid: string};
  'input held': {opId: string; pane: string; kind: string; from: string; preview: string};
  'input held cleared': {opId: string};
  'windowGeometry change': {isMaximized: boolean};
  move: {bounds: {x: number; y: number}};
  'enter full screen': never;
  'leave full screen': never;
  'session data send': {uid: string | null; data: string; escaped?: boolean};
  'agent status': {sessionUid?: string; connected: boolean; working?: boolean; label?: string; humanPercent?: number};
  'radio callsigns': {
    running: boolean;
    visible: boolean;
    signs: Record<string, string>;
    rotated: {pane: string; at: number} | null;
  };
  'open web pane req': {url?: string; isAgentInitiated?: boolean};
  /** Main tells the renderer the user confirmed closing this tab (#148). */
  'close-tab-confirmed': {uid: string};
  /** Main asks the renderer to show the in-app close-confirm modal (#148). */
  'close-confirm': {
    id: number;
    scope: 'window' | 'quit' | 'tab';
    names: string[];
    tabCount?: number;
    paneCount?: number;
  };
  // requestId correlates a workspace capture (app/workspace.ts); the legacy
  // close-time save passes undefined and its reply routes to the old writer.
  'get-layout-state-req': {requestId?: string} | undefined;
  'flush-tab-autosave': never;
  'restore-layout-state': any;
  /** Graft one saved tab into the running window (#183); uids pre-remapped. */
  'restore-tab-state': {layout: any; name?: string};
  'session n8 binding': {uid: string; binding: {kind: string; sessionId: string; workspace: string; resume: string}};
  'save tab workspace result': {ok: boolean; name: string; error?: string; conflict?: boolean; autosave?: boolean};
  'tab workspaces list': {rows: Array<{name: string; savedAt: string; panes: number; webPanes: number}>};
  'web-pane-zoom-in': {uid: string};
  'web-pane-zoom-out': {uid: string};
  'web-pane-zoom-reset': {uid: string};
  'picker-zoom-in': {uid: string};
  'picker-zoom-out': {uid: string};
  'picker-zoom-reset': {uid: string};
};

/**
 * Get keys of T where the value is not never
 */
export type FilterNever<T> = {[K in keyof T]: T[K] extends never ? never : K}[keyof T];

export interface TypedEmitter<Events> {
  on<E extends keyof Events>(event: E, listener: (args: Events[E]) => void): this;
  once<E extends keyof Events>(event: E, listener: (args: Events[E]) => void): this;
  emit<E extends Exclude<keyof Events, FilterNever<Events>>>(event: E): boolean;
  emit<E extends FilterNever<Events>>(event: E, data: Events[E]): boolean;
  emit<E extends keyof Events>(event: E, data?: Events[E]): boolean;
  removeListener<E extends keyof Events>(event: E, listener: (args: Events[E]) => void): this;
  removeAllListeners<E extends keyof Events>(event?: E): this;
}

type OptionalPromise<T> = T | Promise<T>;

export type IpcCommands = {
  'child_process.exec': (command: string, options: ExecOptions) => {stdout: string; stderr: string};
  'child_process.execFile': (
    file: string,
    args: string[],
    options: ExecFileOptions
  ) => {
    stdout: string;
    stderr: string;
  };
  getLoadedPluginVersions: () => {name: string; version: string}[];
  getPaths: () => {plugins: string[]; localPlugins: string[]};
  getBasePaths: () => {path: string; localPath: string};
  getDeprecatedConfig: () => Record<string, {css: string[]}>;
  getDecoratedConfig: (profile: string) => configOptions;
  getDecoratedKeymaps: () => Record<string, string[]>;
  'pick-shell-executable': () => string | null;
};

export interface IpcMainWithCommands extends IpcMain {
  handle<E extends keyof IpcCommands>(
    channel: E,
    listener: (
      event: Electron.IpcMainInvokeEvent,
      ...args: Parameters<IpcCommands[E]>
    ) => OptionalPromise<ReturnType<IpcCommands[E]>>
  ): void;
}

export interface IpcRendererWithCommands extends IpcRenderer {
  invoke<E extends keyof IpcCommands>(
    channel: E,
    ...args: Parameters<IpcCommands[E]>
  ): Promise<ReturnType<IpcCommands[E]>>;
}
