/**
 * Workspace capture — the Electron half of named workspaces (epic #146).
 *
 * The sidecar owns workspace files (`sidecar/src/workspace.rs`); this module
 * owns the multi-window snapshot. The old save path was fire-and-forget: the
 * bridge asked every window for its layout and replied 'ok' before anything
 * came back, and every window's reply overwrote the same config key — with
 * two windows open, last write won. Capture fixes that with a correlated
 * round trip: each request carries a `requestId`, every window's reply is
 * collected against it, and the assembled result (geometry + layout per
 * window) resolves a single promise.
 *
 * Replies WITHOUT a requestId still belong to the legacy close-time save and
 * are not touched here (window.ts routes them to the old writer).
 */
import {randomBytes} from 'crypto';
import {existsSync, mkdirSync, readFileSync, renameSync, statSync, unlinkSync, writeFileSync} from 'fs';
import {homedir} from 'os';
import {dirname, join} from 'path';

import {app, screen} from 'electron';
import type {BrowserWindow} from 'electron';

import {v4 as uuidv4} from 'uuid';

import {createStickyNote, listOpenStickyRefs, readAllNotes, readStickyHidden} from './sticky';
import {boundsAreVisible} from './window-state';

export type WindowGeometry = {
  x: number;
  y: number;
  width: number;
  height: number;
  displayId?: number;
  isMaximized: boolean;
  isFullScreen: boolean;
};

export type CapturedWindow = {geometry: WindowGeometry; layout: Record<string, any>};

export type StickyRefSnapshot = {id: string; x: number; y: number; width: number; height: number; open: boolean};

export type CaptureResult = {
  windows: CapturedWindow[];
  /** BrowserWindow ids that never replied within the timeout. */
  missing: number[];
  /** Open sticky notes at capture time — references + live bounds only. */
  stickys: StickyRefSnapshot[];
};

type PendingCapture = {
  startedAt: number;
  expected: Set<number>;
  collected: Map<number, CapturedWindow>;
  resolve: (result: CaptureResult) => void;
  timer: NodeJS.Timeout;
};

const pending = new Map<string, PendingCapture>();

const geometryOf = (win: BrowserWindow): WindowGeometry => {
  const bounds = win.getBounds();
  let displayId: number | undefined;
  try {
    displayId = screen.getDisplayMatching(bounds).id;
  } catch {
    // screen module unavailable (tests) — geometry still useful without it.
  }
  return {
    ...bounds,
    displayId,
    isMaximized: win.isMaximized(),
    isFullScreen: win.isFullScreen()
  };
};

/**
 * Normalize one window's raw layout reply into workspace shape. Pure —
 * exported for unit tests.
 *
 * - drops the reply's transport envelope (`requestId`)
 * - strips `pid` from every session (a restored PTY is a new process; the
 *   sidecar rejects files that carry one)
 * - tolerates old-shape replies that still have a bare `lastCommand` by
 *   folding it into `annotations.lastCommand`
 */
export const toWorkspaceLayout = (reply: Record<string, any>): Record<string, any> => {
  const layout: Record<string, any> = {...reply};
  delete layout.requestId;
  const sessions: Record<string, any> = {};
  Object.keys(layout.sessions || {}).forEach((uid) => {
    const session: Record<string, any> = {...(layout.sessions[uid] || {})};
    delete session.pid;
    const last = session.annotations?.lastCommand ?? session.lastCommand;
    delete session.lastCommand;
    if (last) {
      session.annotations = {...session.annotations, lastCommand: last};
    }
    sessions[uid] = session;
  });
  return {...layout, sessions};
};

/**
 * Route a renderer's `layout-state-reply` into a waiting capture.
 * Returns true when the reply was consumed (callers skip the legacy writer).
 */
export const deliverLayoutReply = (requestId: string, win: BrowserWindow, reply: Record<string, any>): boolean => {
  const capture = pending.get(requestId);
  if (!capture || !capture.expected.has(win.id)) {
    return false;
  }
  capture.collected.set(win.id, {geometry: geometryOf(win), layout: toWorkspaceLayout(reply)});
  if (capture.collected.size === capture.expected.size) {
    finish(requestId);
  }
  return true;
};

const finish = (requestId: string) => {
  const capture = pending.get(requestId);
  if (!capture) {
    return;
  }
  pending.delete(requestId);
  clearTimeout(capture.timer);
  const missing = [...capture.expected].filter((id) => !capture.collected.has(id));
  console.log(
    `[workspace] capture ${requestId}: ${capture.collected.size}/${capture.expected.size} window(s) in ${
      Date.now() - capture.startedAt
    }ms${missing.length ? ` (missing: ${missing.join(',')})` : ''}`
  );
  let stickys: StickyRefSnapshot[] = [];
  try {
    stickys = listOpenStickyRefs();
  } catch {
    // Sticky capture is best-effort; a workspace without sticky refs is valid.
  }
  capture.resolve({windows: [...capture.collected.values()], missing, stickys});
};

/**
 * Snapshot every given window: geometry + layout. Resolves when all windows
 * reply or the timeout elapses (stragglers are reported in `missing`, and the
 * capture still succeeds with what arrived).
 */
// ---------------------------------------------------------------------------
// Restore (chunk 2: #168) — additive, into NEW windows. Live windows and their
// PTYs are never touched; every uid in the saved layout is remapped to a fresh
// one first, so a restore can never collide with live sessions or the orphan-
// reattach sweep. Each new window applies its layout through the same
// per-window init callback the boot restore uses.
// ---------------------------------------------------------------------------

/**
 * Rewrite every session/termGroup uid in a saved layout to a fresh uuid,
 * preserving all structure (parent links, children order, active pointers).
 * Pure — exported for unit tests.
 */
export const remapUids = (layout: Record<string, any>, makeUid: () => string = uuidv4): Record<string, any> => {
  const mapping = new Map<string, string>();
  const fresh = (old: string): string => {
    if (!mapping.has(old)) {
      mapping.set(old, makeUid());
    }
    return mapping.get(old)!;
  };
  const mapMaybe = (old: unknown): unknown => (typeof old === 'string' && old ? fresh(old) : old);

  const termGroups: Record<string, any> = {};
  Object.keys(layout.termGroups || {}).forEach((uid) => {
    const g = layout.termGroups[uid] || {};
    termGroups[fresh(uid)] = {
      ...g,
      uid: fresh(uid),
      parentUid: mapMaybe(g.parentUid),
      sessionUid: mapMaybe(g.sessionUid),
      children: Array.isArray(g.children) ? g.children.map((c: string) => fresh(c)) : g.children
    };
  });

  const sessions: Record<string, any> = {};
  Object.keys(layout.sessions || {}).forEach((uid) => {
    const s = layout.sessions[uid] || {};
    sessions[fresh(uid)] = {...s, uid: fresh(uid)};
  });

  const activeSessions: Record<string, any> = {};
  Object.keys(layout.activeSessions || {}).forEach((groupUid) => {
    activeSessions[fresh(groupUid)] = mapMaybe(layout.activeSessions[groupUid]);
  });

  return {
    ...layout,
    termGroups,
    sessions,
    activeSessions,
    activeUid: mapMaybe(layout.activeUid),
    activeRootGroup: mapMaybe(layout.activeRootGroup),
    activeTermGroup: mapMaybe(layout.activeTermGroup)
  };
};

/**
 * Annotate sessions whose cwd no longer exists so the substitution is loud:
 * createSession falls back to home silently, and the renderer surfaces
 * `restoreNotice` as a banner in the pane. Pure — exported for unit tests.
 */
export const annotateMissingResources = (
  layout: Record<string, any>,
  dirExists: (cwd: string) => boolean = existsSync
): {layout: Record<string, any>; notices: string[]} => {
  const notices: string[] = [];
  const sessions: Record<string, any> = {};
  Object.keys(layout.sessions || {}).forEach((uid) => {
    const s = {...(layout.sessions[uid] || {})};
    if (typeof s.cwd === 'string' && s.cwd && !dirExists(s.cwd)) {
      s.restoreNotice = `Saved directory ${s.cwd} no longer exists — opened in your home directory instead.`;
      notices.push(`${uid}: ${s.restoreNotice}`);
    }
    sessions[uid] = s;
  });
  return {layout: {...layout, sessions}, notices};
};

export type RestoredSummary = {
  created: number;
  notices: string[];
  stickysReopened: number;
  stickysSkipped: string[];
};

/**
 * Apply a workspace file: one NEW BrowserWindow per saved window, layout fed
 * through the window's init callback (the same hook the boot restore uses).
 * Saved geometry is display-clamped; maximize/fullscreen re-applied.
 */
export const restoreWorkspace = (ws: {
  windows: Array<{geometry: any; layout: Record<string, any>}>;
  stickys?: StickyRefSnapshot[];
}): RestoredSummary => {
  const createWindow = (app as any).createWindow as
    | ((
        fn?: (win: BrowserWindow) => void,
        options?: {size?: [number, number]; position?: [number, number]}
      ) => BrowserWindow)
    | undefined;
  if (!createWindow) {
    throw new Error('app.createWindow not ready (app still booting?)');
  }
  const allNotices: string[] = [];
  let created = 0;
  for (const saved of ws.windows || []) {
    const remapped = remapUids(saved.layout || {});
    const {layout, notices} = annotateMissingResources(remapped);
    allNotices.push(...notices);
    const g = saved.geometry || {};
    const size: [number, number] | undefined = g.width && g.height ? [Number(g.width), Number(g.height)] : undefined;
    // Clamp: only honor a saved position still visible on an attached display
    // (the saved monitor may be gone); otherwise let createWindow pick.
    const position: [number, number] | undefined =
      size && typeof g.x === 'number' && typeof g.y === 'number' && boundsAreVisible(g.x, g.y, size[0], size[1])
        ? [g.x, g.y]
        : undefined;
    const win = createWindow(
      (w: BrowserWindow) => {
        (w as any).rpc.emit('restore-layout-state', layout);
      },
      {size, position}
    );
    if (g.isFullScreen) {
      win.setFullScreen(true);
    } else if (g.isMaximized) {
      win.maximize();
    }
    created += 1;
  }

  // Sticky refs: reopen notes that still exist at their saved bounds
  // (createStickyNote loads content from notes.json and display-clamps);
  // notes deleted since the save are skipped — preview already said so.
  let stickysReopened = 0;
  const stickysSkipped: string[] = [];
  const refs = ws.stickys || [];
  if (refs.length > 0) {
    const known = new Set(readAllNotes().map((n) => n.id));
    // If the user had stickies hidden (Hide-All) when they quit, keep them
    // hidden on restore — otherwise every launch reopens them shown. sticky.ts's
    // own restore already passes this; the workspace restore path (which runs on
    // boot as last-session) was missing it, so hidden notes came back visible.
    const hidden = readStickyHidden();
    for (const ref of refs) {
      if (!known.has(ref.id)) {
        stickysSkipped.push(ref.id);
        continue;
      }
      try {
        createStickyNote({id: ref.id, x: ref.x, y: ref.y, width: ref.width, height: ref.height, startHidden: hidden});
        stickysReopened += 1;
      } catch (err) {
        stickysSkipped.push(ref.id);
        allNotices.push(`sticky ${ref.id}: reopen failed (${String(err)})`);
      }
    }
  }
  return {created, notices: allNotices, stickysReopened, stickysSkipped};
};

// ---------------------------------------------------------------------------
// Lifecycle: the reserved 'last-session' workspace (chunk 5: #171).
//
// Window close and app quit save the WHOLE app through the same correlated
// pipeline named saves use (POST to the sidecar → CaptureWorkspace → every
// window + geometry), replacing the legacy single-slot `savedLayoutState`
// write — which raced across windows and saved nothing at all on quit. Boot
// restores last-session via the normal additive restore path, giving
// multi-window restore-on-launch (#83).
// ---------------------------------------------------------------------------

export const LAST_SESSION_NAME = 'last-session';
export const CAPTURE_TIMEOUT_MS = 3000;
export const SAVE_LAST_SESSION_TIMEOUT_MS = 4500;
export const LAST_SESSION_DEBOUNCE_MS = 5000;
export const LAST_SESSION_MAX_WAIT_MS = 60000;

/** Mirrors workspace.rs SCHEMA_VERSION — bump together. */
const MAX_BOOT_SCHEMA_VERSION = 1;

const sidecarPort = () => Number(process.env.HYPERIA_PORT) || 9800;

export const lastSessionPath = (): string => join(homedir(), '.hyperia', 'workspaces', `${LAST_SESSION_NAME}.json`);

const safeAppVersion = (): string | undefined => {
  try {
    return typeof app?.getVersion === 'function' ? app.getVersion() : undefined;
  } catch {
    return undefined;
  }
};

// Race 4 guard: never snapshot before every live window finishes initial restore/init.
export const areAllWindowsReadyForSave = (
  windows: Array<{isDestroyed?: () => boolean; layoutReady?: boolean}>
): boolean => {
  const live = windows.filter((w) => w && !w.isDestroyed?.());
  return live.length > 0 && live.every((w) => w.layoutReady === true);
};

// Race 3 guard: reject partial captures (`missing` non-empty) or all-empty layouts.
export const canSaveLastSessionCapture = (capture: CaptureResult): boolean => {
  if (!capture || capture.missing.length > 0 || capture.windows.length === 0) return false;
  let anyContent = false;
  for (const w of capture.windows) {
    const tg = w?.layout?.termGroups;
    const ss = w?.layout?.sessions;
    if (!tg || typeof tg !== 'object' || Array.isArray(tg)) return false;
    if (!ss || typeof ss !== 'object' || Array.isArray(ss)) return false;
    for (const s of Object.values<any>(ss)) {
      if (s && Object.prototype.hasOwnProperty.call(s, 'pid')) return false;
    }
    if (Object.keys(tg).length > 0 || Object.keys(ss).length > 0) anyContent = true;
  }
  return anyContent;
};

// Build a schema-v1 workspace JSON document matching sidecar/src/workspace.rs.
export const buildWorkspaceDocument = (args: {
  name: string;
  scope?: 'tab';
  windows: CapturedWindow[];
  stickys?: StickyRefSnapshot[];
  appVersion?: string;
  savedAt?: string;
}): Record<string, any> => {
  const windows = args.windows.map((w) => ({
    geometry: {
      x: Math.round(Number(w.geometry?.x) || 0),
      y: Math.round(Number(w.geometry?.y) || 0),
      width: Math.max(0, Math.round(Number(w.geometry?.width) || 0)),
      height: Math.max(0, Math.round(Number(w.geometry?.height) || 0)),
      ...(w.geometry?.displayId !== undefined ? {displayId: w.geometry.displayId} : {}),
      isMaximized: !!w.geometry?.isMaximized,
      isFullScreen: !!w.geometry?.isFullScreen
    },
    layout: w.layout
  }));
  const stickys = (args.stickys || []).map((s) => ({
    id: s.id,
    x: Math.round(Number(s.x) || 0),
    y: Math.round(Number(s.y) || 0),
    width: Math.max(0, Math.round(Number(s.width) || 0)),
    height: Math.max(0, Math.round(Number(s.height) || 0)),
    open: !!s.open
  }));
  return {
    kind: 'hyperia-workspace',
    schemaVersion: MAX_BOOT_SCHEMA_VERSION,
    name: args.name,
    savedAt: args.savedAt || new Date().toISOString(),
    ...(args.appVersion ? {appVersion: args.appVersion} : {}),
    ...(args.scope ? {scope: args.scope} : {}),
    windows,
    ...(stickys.length > 0 && args.scope !== 'tab' ? {stickys} : {})
  };
};

// Write JSON atomically via a sibling temp file + rename.
export const writeWorkspaceFileAtomic = (filePath: string, doc: Record<string, any>): void => {
  mkdirSync(dirname(filePath), {recursive: true});
  const tmp = `${filePath}.${process.pid}.${randomBytes(4).toString('hex')}.tmp`;
  try {
    writeFileSync(tmp, JSON.stringify(doc, null, 2), 'utf8');
    renameSync(tmp, filePath);
  } catch (err) {
    try {
      unlinkSync(tmp);
    } catch {
      /* temp file never landed */
    }
    throw err;
  }
};

export const lastSessionSignature = (capture: Pick<CaptureResult, 'windows' | 'stickys'>): string =>
  JSON.stringify({windows: capture.windows, stickys: capture.stickys || []});

// Debounce live last-session writes (~5s) with a hard max-wait cap (~60s).
export const createLastSessionAutosave = (deps: {
  save: () => Promise<boolean>;
  debounceMs?: number;
  maxWaitMs?: number;
  now?: () => number;
}) => {
  const debounceMs = deps.debounceMs ?? LAST_SESSION_DEBOUNCE_MS;
  const maxWaitMs = deps.maxWaitMs ?? LAST_SESSION_MAX_WAIT_MS;
  const nowFn = deps.now ?? Date.now;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let burstStart = 0;
  let inFlight = false;
  let dirtyWhileInFlight = false;

  const run = () => {
    timer = null;
    burstStart = 0;
    if (inFlight) {
      dirtyWhileInFlight = true;
      return;
    }
    inFlight = true;
    void deps
      .save()
      .catch(() => false)
      .finally(() => {
        inFlight = false;
        if (dirtyWhileInFlight) {
          dirtyWhileInFlight = false;
          schedule();
        }
      });
  };

  const schedule = () => {
    if (inFlight) {
      dirtyWhileInFlight = true;
      return;
    }
    const t = nowFn();
    if (!timer) {
      burstStart = t;
    } else if (t - burstStart < maxWaitMs) {
      clearTimeout(timer);
    } else {
      return;
    }
    const remainingMax = Math.max(0, maxWaitMs - (t - burstStart));
    timer = setTimeout(run, Math.min(debounceMs, remainingMax || debounceMs));
  };

  const cancel = () => {
    dirtyWhileInFlight = false;
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    burstStart = 0;
  };

  return {schedule, cancel, isPending: () => timer !== null};
};

let lastSavedSessionSig = '';
let lastPartialCapture: CapturedWindow | null = null;
const pendingTabSaves = new Set<Promise<unknown>>();

export const awaitPendingTabSaves = async (timeoutMs = 1500): Promise<void> => {
  if (pendingTabSaves.size === 0) return;
  await Promise.race([Promise.allSettled([...pendingTabSaves]), new Promise((r) => setTimeout(r, timeoutMs))]);
};

export const writeLegacySavedLayoutFallback = (cfgFilePath: string, layout: Record<string, any> | null): boolean => {
  if (!layout || typeof layout !== 'object') return false;
  try {
    const base = existsSync(cfgFilePath) ? JSON.parse(readFileSync(cfgFilePath, 'utf8')) : {};
    base.savedLayoutState = {...toWorkspaceLayout(layout), savedAt: new Date().toISOString()};
    writeWorkspaceFileAtomic(cfgFilePath, base);
    return true;
  } catch (err) {
    console.warn('[workspace] legacy fallback write failed:', String(err));
    return false;
  }
};

export const getLastPartialCaptureLayout = (): Record<string, any> | null => lastPartialCapture?.layout || null;

// Capture all ready windows and persist last-session (sidecar first on close/quit, atomic disk fallback).
export const saveLastSession = async (
  reason: 'close' | 'quit' | 'autosave' | 'session-end',
  timeoutMs = SAVE_LAST_SESSION_TIMEOUT_MS
): Promise<boolean> => {
  const t0 = Date.now();
  if (reason !== 'autosave') {
    liveLastSessionAutosave.cancel();
  }
  const windows: BrowserWindow[] = Array.from((app as any).getWindows?.() || []);
  if (!areAllWindowsReadyForSave(windows)) {
    return false;
  }
  if (reason === 'session-end' || reason === 'quit') {
    for (const w of windows) {
      if (!w.isDestroyed()) (w as any).rpc?.emit('flush-tab-autosave');
    }
  }
  const capture = await captureAllWindows(windows, Math.min(CAPTURE_TIMEOUT_MS, timeoutMs));
  if (reason !== 'autosave') {
    await awaitPendingTabSaves(1500);
  }
  lastPartialCapture = capture.windows[0] || null;
  if (!canSaveLastSessionCapture(capture)) {
    if (reason !== 'autosave') {
      console.warn(
        `[workspace] last-session save (${reason}) skipped: incomplete capture (windows=${capture.windows.length}, missing=${capture.missing.length})`
      );
    }
    return false;
  }
  const sig = lastSessionSignature(capture);
  if (reason === 'autosave' && sig === lastSavedSessionSig && existsSync(lastSessionPath())) {
    return true;
  }
  const writeDirect = (): boolean => {
    try {
      const doc = buildWorkspaceDocument({
        name: LAST_SESSION_NAME,
        windows: capture.windows,
        stickys: capture.stickys,
        appVersion: safeAppVersion()
      });
      writeWorkspaceFileAtomic(lastSessionPath(), doc);
      lastSavedSessionSig = sig;
      return true;
    } catch (err) {
      console.warn(`[workspace] direct last-session write (${reason}) failed:`, String(err));
      return false;
    }
  };
  if (reason === 'autosave' || reason === 'session-end') {
    return writeDirect();
  }
  try {
    const httpBudget = Math.max(1000, timeoutMs - (Date.now() - t0));
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), httpBudget);
    const res = await fetch(`http://127.0.0.1:${sidecarPort()}/api/workspace/save`, {
      method: 'POST',
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({name: LAST_SESSION_NAME, overwrite: true, snapshot: capture}),
      signal: ctl.signal
    });
    clearTimeout(timer);
    if (res.ok) {
      lastSavedSessionSig = sig;
      console.log(`[workspace] last-session save (${reason}) ok in ${Date.now() - t0}ms`);
      return true;
    }
    console.warn(`[workspace] last-session save (${reason}) HTTP ${res.status}; writing directly`);
  } catch (err) {
    console.warn(`[workspace] last-session save (${reason}) sidecar unreachable; writing directly:`, String(err));
  }
  return writeDirect();
};

const liveLastSessionAutosave = createLastSessionAutosave({
  save: () => saveLastSession('autosave')
});

export const scheduleLastSessionSave = (): void => liveLastSessionAutosave.schedule();
export const cancelScheduledLastSessionSave = (): void => liveLastSessionAutosave.cancel();

let sessionEndSavePromise: Promise<boolean> | null = null;
export const saveOnWindowsSessionEnd = (): Promise<boolean> => {
  if (!sessionEndSavePromise) {
    sessionEndSavePromise = saveLastSession('session-end').finally(() => {
      setTimeout(() => {
        sessionEndSavePromise = null;
      }, 500);
    });
  }
  return sessionEndSavePromise;
};

/**
 * Light boot-time read of a workspace file: parse + shape check only (kind,
 * supported schemaVersion, at least one window). Full validation lives in the
 * sidecar; boot must not depend on it being up yet. Returns null on ANY
 * problem — boot then falls back to a fresh window. Pure — exported for tests.
 */
export const readWorkspaceForBoot = (path: string): Record<string, any> | null => {
  try {
    const raw = JSON.parse(readFileSync(path, 'utf8'));
    if (raw?.kind !== 'hyperia-workspace') return null;
    if (typeof raw.schemaVersion !== 'number' || raw.schemaVersion > MAX_BOOT_SCHEMA_VERSION) return null;
    if (!Array.isArray(raw.windows) || raw.windows.length === 0) return null;
    return raw;
  } catch {
    return null;
  }
};

export const readLastSessionForBoot = (): Record<string, any> | null => readWorkspaceForBoot(lastSessionPath());

// ---------------------------------------------------------------------------
// Tab-scoped workspaces (#183): saved from a tab's context menu, listed in
// the + menu, restored into a NEW TAB of the requesting window. Files live in
// the same library with scope:"tab"; the sidecar owns writes (validation +
// atomic), main owns reads (boot-style light checks — no sidecar dependency
// on the read path, so the + menu works even with the sidecar down).
// ---------------------------------------------------------------------------

export const workspacesDir = (): string => join(homedir(), '.hyperia', 'workspaces');

const countTabPanes = (layout: Record<string, any>): {panes: number; webPanes: number} => {
  let panes = 0;
  let webPanes = 0;
  for (const g of Object.values<any>(layout?.termGroups || {})) {
    const isLeaf = !Array.isArray(g?.children) || g.children.length === 0;
    if (!isLeaf) continue;
    if (g.webUrl) webPanes += 1;
    else panes += 1;
  }
  return {panes, webPanes};
};

/** The + menu's rows: tab-scoped workspaces, newest first. Best-effort reads. */
export const listTabWorkspaces = (): Array<{name: string; savedAt: string; panes: number; webPanes: number}> => {
  let entries: string[] = [];
  try {
    // eslint-disable-next-line @typescript-eslint/no-var-requires
    entries = (require('fs') as typeof import('fs')).readdirSync(workspacesDir());
  } catch {
    return [];
  }
  const rows: Array<{name: string; savedAt: string; panes: number; webPanes: number}> = [];
  for (const f of entries) {
    if (!f.endsWith('.json')) continue;
    const ws = readWorkspaceForBoot(join(workspacesDir(), f));
    if (!ws || ws.scope !== 'tab') continue;
    const {panes, webPanes} = countTabPanes(ws.windows[0]?.layout || {});
    rows.push({name: ws.name || f.replace(/\.json$/, ''), savedAt: ws.savedAt || '', panes, webPanes});
  }
  rows.sort((a, b) => (a.savedAt < b.savedAt ? 1 : -1));
  return rows;
};

/** Full read of one tab-workspace for restore; null on any problem. */
export const readTabWorkspaceForRestore = (name: string): Record<string, any> | null => {
  if (!name || name.includes('/') || name.includes('\\') || name.includes('..')) {
    return null;
  }
  const ws = readWorkspaceForBoot(join(workspacesDir(), `${name}.json`));
  return ws && ws.scope === 'tab' ? ws : null;
};

/** Delete one saved TAB workspace by name. Name is path-sanitized and the file
 *  must actually be a tab-scoped workspace, so this can't touch app-level saves
 *  or escape the workspaces dir. Returns true if a file was removed. */
export const deleteTabWorkspace = (name: string): boolean => {
  if (!name || name.includes('/') || name.includes('\\') || name.includes('..')) {
    return false;
  }
  // Only delete if it's genuinely a tab workspace (not a whole-app save).
  if (!readTabWorkspaceForRestore(name)) {
    return false;
  }
  try {
    // eslint-disable-next-line @typescript-eslint/no-var-requires
    (require('fs') as typeof import('fs')).unlinkSync(join(workspacesDir(), `${name}.json`));
    return true;
  } catch {
    return false;
  }
};

/**
 * Persist a renderer-captured tab snapshot through the sidecar (single
 * writer: validation + atomic write + the workspace safety checks). Returns
 * conflict=true on a name collision so the save toast can offer overwrite.
 */
export const saveTabWorkspaceViaSidecar = (args: {
  name: string;
  overwrite: boolean;
  geometry: Record<string, any>;
  layout: Record<string, any>;
}): Promise<{ok: boolean; error?: string; conflict?: boolean}> => {
  const job = (async (): Promise<{ok: boolean; error?: string; conflict?: boolean}> => {
    try {
      const ctl = new AbortController();
      const timer = setTimeout(() => ctl.abort(), 4000);
      const res = await fetch(`http://127.0.0.1:${sidecarPort()}/api/workspace/save`, {
        method: 'POST',
        headers: {'Content-Type': 'application/json'},
        body: JSON.stringify({
          name: args.name,
          overwrite: args.overwrite,
          scope: 'tab',
          snapshot: {windows: [{geometry: args.geometry, layout: args.layout}], missing: []}
        }),
        signal: ctl.signal
      });
      clearTimeout(timer);
      if (res.ok) {
        return {ok: true};
      }
      const text = await res.text();
      return {ok: false, error: text, conflict: text.includes('already exists')};
    } catch (err) {
      if (args.overwrite && args.name && !/[/\\]|\.\./.test(args.name)) {
        try {
          const doc = buildWorkspaceDocument({
            name: args.name,
            scope: 'tab',
            windows: [{geometry: args.geometry as WindowGeometry, layout: args.layout}],
            appVersion: safeAppVersion()
          });
          writeWorkspaceFileAtomic(join(workspacesDir(), `${args.name}.json`), doc);
          return {ok: true};
        } catch {
          /* fall through to unreachable error */
        }
      }
      return {ok: false, error: `sidecar unreachable: ${String(err)}`};
    }
  })();
  pendingTabSaves.add(job);
  void job.finally(() => pendingTabSaves.delete(job));
  return job;
};

export const readLegacySavedLayoutForBoot = (cfgPath: string): Record<string, any> | null => {
  try {
    if (!existsSync(cfgPath)) return null;
    const raw = JSON.parse(readFileSync(cfgPath, 'utf8'))?.savedLayoutState;
    if (!raw || typeof raw !== 'object') return null;
    if (!raw.termGroups || typeof raw.termGroups !== 'object') return null;
    if (!raw.sessions || typeof raw.sessions !== 'object') return null;
    return raw;
  } catch {
    return null;
  }
};

// True when hyperia.json holds a valid savedLayoutState newer than last-session.json.
export const isLegacySavedLayoutNewer = (
  lastSession: Record<string, any> | null,
  legacy: Record<string, any> | null,
  lastSessionMtimeMs = 0
): boolean => {
  if (!legacy || typeof legacy !== 'object') return false;
  if (!legacy.termGroups || typeof legacy.termGroups !== 'object') return false;
  if (!legacy.sessions || typeof legacy.sessions !== 'object') return false;
  const legacyMs = typeof legacy.savedAt === 'string' ? Date.parse(legacy.savedAt) : NaN;
  if (!Number.isFinite(legacyMs)) return false;
  const lastParsed = typeof lastSession?.savedAt === 'string' ? Date.parse(lastSession.savedAt) : NaN;
  const lastMs = Number.isFinite(lastParsed) ? lastParsed : lastSessionMtimeMs;
  return legacyMs > lastMs;
};

// Retire a legacy savedLayoutState only when it is not newer than the restored last-session.
export const clearLegacySavedLayoutState = (
  cfgPath: string,
  restoredSavedAt?: string,
  restoredMtimeMs = 0
): boolean => {
  try {
    if (!existsSync(cfgPath)) return false;
    const cfg = JSON.parse(readFileSync(cfgPath, 'utf8'));
    if (cfg && Object.prototype.hasOwnProperty.call(cfg, 'savedLayoutState')) {
      if (isLegacySavedLayoutNewer({savedAt: restoredSavedAt}, cfg.savedLayoutState, restoredMtimeMs)) {
        return false;
      }
      delete cfg.savedLayoutState;
      writeWorkspaceFileAtomic(cfgPath, cfg);
      console.log('[workspace] retired legacy savedLayoutState (last-session restored instead)');
      return true;
    }
  } catch (err) {
    console.warn('[workspace] could not clear legacy savedLayoutState:', String(err));
  }
  return false;
};

export const getFileMtimeMs = (filePath: string): number => {
  try {
    return statSync(filePath).mtimeMs;
  } catch {
    return 0;
  }
};

export const captureAllWindows = (windows: BrowserWindow[], timeoutMs = 3000): Promise<CaptureResult> => {
  const live = windows.filter((w) => w && !w.isDestroyed() && (w as any).rpc);
  if (live.length === 0) {
    return Promise.resolve({windows: [], missing: [], stickys: []});
  }
  const requestId = randomBytes(8).toString('hex');
  return new Promise<CaptureResult>((resolve) => {
    pending.set(requestId, {
      startedAt: Date.now(),
      expected: new Set(live.map((w) => w.id)),
      collected: new Map(),
      resolve,
      timer: setTimeout(() => finish(requestId), timeoutMs)
    });
    live.forEach((w) => {
      (w as any).rpc.emit('get-layout-state-req', {requestId});
    });
  });
};
