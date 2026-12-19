// ToastLayer — transparent WebContentsViews per BrowserWindow, one per anchor:
// 'center' hosts the agent consent cards, 'top' the collapsed "waiting" pills,
// 'bottom-right' the stacking notices (drag-drop copies, audio, update, messages).
//
// Why a native view: a web pane's WebContentsView paints above the whole
// renderer DOM, so a DOM toast sits BEHIND any web pane it overlaps (#297). The
// old answer was to freeze-swap the web pane (screenshot, hide the native view,
// show the still) for as long as the toast was up — a visible repaint on every
// toast and a dead page underneath. A sibling view that is (a) transparent and
// (b) always re-added LAST in the window's view tree composites above every
// web pane with the page still live below it.
//
// The renderer stays the source of truth: it sends the toast list + a theme
// snapshot over `toast-layer:render`; the layer page (app/toast-layer.html)
// renders it, reports its content size, and echoes button clicks back as
// `toast-layer:action`, which we relay to the host renderer.
//
// focus-never-steal: nothing here ever focuses the layer. A click on it does,
// natively — so after any click we hand focus straight back to the host.

import {appendFileSync, mkdirSync} from 'fs';
import {homedir} from 'os';
import {join, resolve} from 'path';

import {BrowserWindow, WebContentsView, app, ipcMain} from 'electron';

import isDev from 'electron-is-dev';

import {
  bottomRightBounds,
  centerBounds,
  isPaneRegion,
  paneTopRightBounds,
  topCenterBounds,
  topRightBounds
} from './utils/toast-layer-bounds';
import type {PaneRegion} from './utils/toast-layer-bounds';

// 'center' holds the consent cards, matching the centered pane-access prompt.
export type ToastLayerAnchor = 'top' | 'center' | 'bottom-right' | 'top-right';

export interface ToastLayerButton {
  id: string;
  label: string;
  style?: 'plain' | 'allow' | 'deny';
}

export interface ToastLayerItem {
  id: string;
  // 'toast' = a bottom-right notice: icon + text + optional buttons + close.
  kind: 'card' | 'pill' | 'toast';
  emoji?: string;
  who?: string;
  text: string;
  title?: string;
  buttons?: ToastLayerButton[];
  tone?: 'info' | 'error';
  // Show a × that sends the 'close' action.
  dismissable?: boolean;
  // 0..1 draws a progress bar under the text; -1 = indeterminate.
  progress?: number;
  // Secondary line under the text (sizes, status).
  detail?: string;
}

export interface ToastLayerPayload {
  items: ToastLayerItem[];
  theme?: Record<string, string>;
  zoom?: number;
  anchor?: ToastLayerAnchor;
}

interface LayerEntry {
  key: string;
  anchor: ToastLayerAnchor;
  view: WebContentsView;
  win: BrowserWindow;
  loaded: boolean;
  // Latest payload — replayed once the page finishes loading.
  pending: ToastLayerPayload | null;
  // Last content size the page reported (its CSS px) and the zoom it was measured at.
  cssW: number;
  cssH: number;
  zoom: number;
  hasItems: boolean;
  // Whether the view is showing right now.
  shown: boolean;
  onResize: () => void;
}

// How long a layer gets to show what it was sent before the host falls back to DOM.
const SHOW_DEADLINE_MS = 2000;

// Main's stdout goes nowhere on an installed build: keep layer failures on disk.
let logWrites = 0;
function logFailure(line: string): void {
  console.warn(`[toast-layer] ${line}`);
  if (logWrites++ >= 100) return;
  try {
    const dir = join(homedir(), '.hyperia', 'logs');
    mkdirSync(dir, {recursive: true});
    appendFileSync(
      join(dir, 'renderer-errors.log'),
      `${new Date().toISOString()} [toast-layer] ${line}
`
    );
  } catch {
    /* logging must never throw */
  }
}

// The layer couldn't show this window's toasts: the host draws them itself.
function fallBack(win: BrowserWindow, anchor: ToastLayerAnchor, reason: string): void {
  logFailure(`${anchor} layer failed (${reason}); window ${win.id} falls back to DOM toasts`);
  if (!win.isDestroyed() && !win.webContents.isDestroyed())
    win.webContents.send('toast-layer:failed', {anchor, reason});
}

// Keyed by `${win.id}:${anchor}`.
const layers = new Map<string, LayerEntry>();
const layerKey = (win: BrowserWindow, anchor: ToastLayerAnchor) => `${win.id}:${anchor}`;
// The pane a 'top-right' layer's prompts are about, same keys. Kept apart from
// the layer so it survives the view being rebuilt.
const regions = new Map<string, PaneRegion>();
const regionWindows = new WeakSet<BrowserWindow>();
export const normalizeToastLayerAnchor = (a: unknown): ToastLayerAnchor =>
  a === 'bottom-right' || a === 'center' || a === 'top-right' ? a : 'top';
// Track per-(window, anchor) failures instead of globally disabling every
// toast layer across all windows when one anchor fails (#24 / #34).
const failedLayers = new Set<string>();
const failedWindows = new WeakSet<BrowserWindow>();

function markLayerFailed(win: BrowserWindow, key: string): void {
  failedLayers.add(key);
  if (!failedWindows.has(win)) {
    failedWindows.add(win);
    win.once('closed', () => {
      for (const k of Array.from(failedLayers)) {
        if (k.startsWith(`${win.id}:`)) failedLayers.delete(k);
      }
    });
  }
}

export function shouldRefocusHostAfterToast(opts: {
  winDestroyed: boolean;
  winFocused: boolean;
  entryStillActive: boolean;
}): boolean {
  return !opts.winDestroyed && opts.winFocused && opts.entryStillActive;
}

// Delay before handing focus back to the host after the layer was clicked —
// long enough for a click's mousedown/mouseup pair to land on the same view.
const REFOCUS_MS = 120;

export function resolveToastLayerHtmlPath(isDevMode: boolean = isDev, appPath?: string): string {
  const baseDir = isDevMode ? __dirname : appPath || (app ? app.getAppPath() : __dirname);
  return resolve(baseDir, 'toast-layer.html');
}

function position(entry: LayerEntry): void {
  if (entry.win.isDestroyed()) return;
  const {width, height} = entry.win.getContentBounds();
  const region = entry.anchor === 'top-right' ? regions.get(entry.key) : undefined;
  entry.view.setBounds(
    region
      ? paneTopRightBounds(width, height, entry.cssW, entry.cssH, entry.zoom, region)
      : entry.anchor === 'bottom-right'
        ? bottomRightBounds(width, height, entry.cssW, entry.cssH, entry.zoom)
        : entry.anchor === 'center'
          ? centerBounds(width, height, entry.cssW, entry.cssH, entry.zoom)
          : entry.anchor === 'top-right'
            ? topRightBounds(width, height, entry.cssW, entry.cssH, entry.zoom)
            : topCenterBounds(width, entry.cssW, entry.cssH, entry.zoom)
  );
  reportBounds(entry);
}

function applyVisible(entry: LayerEntry): void {
  const show = entry.hasItems && entry.loaded && entry.cssW > 0 && entry.cssH > 0;
  const wasShown = entry.shown;
  if (wasShown === show) {
    reportBounds(entry);
    return;
  }
  entry.shown = show;
  if (show && !entry.win.isDestroyed()) {
    try {
      entry.win.contentView.addChildView(entry.view);
    } catch {
      /* ignore */
    }
  }
  entry.view.setVisible(show);
  reportBounds(entry);
}

// The top layer covers the window's top drag strip. Windows hit-tests the
// HOST's drag region before the click reaches this view, so a pill there
// started a window drag instead of clicking. Tell the host where the visible
// layer is so it can carve a no-drag hole of the same size.
function reportBounds(entry: LayerEntry): void {
  if (entry.anchor !== 'top') return;
  if (entry.win.isDestroyed() || entry.win.webContents.isDestroyed()) return;
  const visible = entry.hasItems && entry.loaded && entry.cssW > 0 && entry.cssH > 0;
  entry.win.webContents.send('toast-layer:bounds', visible ? entry.view.getBounds() : null);
}

function pushRender(entry: LayerEntry, payload: ToastLayerPayload): void {
  entry.pending = payload;
  entry.hasItems = payload.items.length > 0;
  if (typeof payload.zoom === 'number' && payload.zoom > 0 && payload.zoom !== entry.zoom) {
    entry.zoom = payload.zoom;
    try {
      entry.view.webContents.setZoomFactor(entry.zoom);
    } catch {
      /* not fatal — bounds still scale by entry.zoom */
    }
    position(entry);
  }
  if (!entry.hasItems) applyVisible(entry);
  if (!entry.loaded || entry.view.webContents.isDestroyed()) return;
  entry.view.webContents.send('toast-layer:render', payload);
}

function dropLayer(key: string): void {
  const entry = layers.get(key);
  if (!entry) return;
  layers.delete(key);
  try {
    if (!entry.win.isDestroyed()) {
      entry.win.off('resize', entry.onResize);
      entry.win.contentView.removeChildView(entry.view);
    }
  } catch {
    /* window may be tearing down */
  }
  try {
    // WebContentsView webContents are NOT auto-destroyed (same as web panes).
    if (!entry.view.webContents.isDestroyed()) entry.view.webContents.close();
  } catch {
    /* ignore */
  }
}

function ensureLayer(win: BrowserWindow, anchor: ToastLayerAnchor): LayerEntry | null {
  const key = layerKey(win, anchor);
  const existing = layers.get(key);
  if (existing) return existing;
  if (failedLayers.has(key) || win.isDestroyed()) return null;
  try {
    const view = new WebContentsView({
      webPreferences: {
        preload: resolve(__dirname, 'toast-layer', 'preload.js'),
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
        transparent: true
      }
    });
    view.setBackgroundColor('#00000000');
    const entry: LayerEntry = {
      key,
      anchor,
      view,
      win,
      loaded: false,
      pending: null,
      cssW: 0,
      cssH: 0,
      zoom: win.webContents.getZoomFactor() || 1,
      hasItems: false,
      shown: false,
      onResize: () => position(entry)
    };
    layers.set(key, entry);
    view.setVisible(false);
    view.setBounds({x: 0, y: 0, width: 1, height: 1});
    win.contentView.addChildView(view);
    const wc = view.webContents;
    // The page is ours and static — nothing it does may navigate or open windows.
    wc.setWindowOpenHandler(() => ({action: 'deny'}));
    wc.on('will-navigate', (e) => e.preventDefault());
    // The page has no devtools of its own — surface its errors in main's log.
    wc.on('console-message', (_e, level, message, line) => {
      if (level === 3) logFailure(`${anchor} page error: ${message} (line ${line})`);
      else if (level === 2) console.warn(`[toast-layer] page warning: ${message} (line ${line})`);
    });
    wc.on('did-finish-load', () => {
      if (layers.get(key) !== entry) return;
      entry.loaded = true;
      try {
        wc.setZoomFactor(entry.zoom);
      } catch {
        /* ignore */
      }
      if (entry.pending) wc.send('toast-layer:render', entry.pending);
    });
    // A click on the layer focuses it natively; give focus back to the host
    // ONLY if this window still owns OS focus (never steal focus from another app).
    wc.on('focus', () => {
      setTimeout(() => {
        if (
          shouldRefocusHostAfterToast({
            winDestroyed: win.isDestroyed(),
            winFocused: !win.isDestroyed() && win.isFocused(),
            entryStillActive: layers.get(key) === entry
          })
        ) {
          win.webContents.focus();
        }
      }, REFOCUS_MS);
    });
    wc.on('render-process-gone', (_e, details) => {
      logFailure(`${anchor} page gone: ${details?.reason || 'unknown'}`);
      // Rebuilt lazily on the next render; the renderer's DOM fallback is not
      // needed for a one-off crash.
      dropLayer(key);
    });
    win.on('resize', entry.onResize);
    win.once('closed', () => dropLayer(key));
    void wc.loadFile(resolveToastLayerHtmlPath()).catch((err) => {
      logFailure(`${anchor} load failed: ${err}`);
      dropLayer(key);
    });
    return entry;
  } catch (err) {
    logFailure(`${anchor} view could not be created: ${err}`);
    markLayerFailed(win, key);
    dropLayer(key);
    return null;
  }
}

/**
 * Keep the layers above every other child view. Call after ANY other
 * WebContentsView (web pane, docked devtools) is added to the window —
 * re-adding an attached view moves it to the top of the stack.
 */
export function raiseToastLayer(win: BrowserWindow): void {
  if (win.isDestroyed()) return;
  for (const entry of layers.values()) {
    if (entry.win !== win || !entry.shown) continue;
    try {
      win.contentView.addChildView(entry.view);
    } catch {
      /* ignore */
    }
  }
}

export function destroyToastLayerForWindow(win: BrowserWindow): void {
  for (const entry of Array.from(layers.values())) {
    if (entry.win === win) dropLayer(entry.key);
  }
}

/** True when toast layers can be used (per-anchor failures fall back via IPC). */
export function toastLayerAvailable(): boolean {
  return true;
}

let inited = false;

/** Register the IPC surface. Idempotent. */
export function initToastLayer(): void {
  if (inited) return;
  inited = true;

  const winOf = (e: Electron.IpcMainEvent | Electron.IpcMainInvokeEvent) => BrowserWindow.fromWebContents(e.sender);
  const entryOfLayer = (e: Electron.IpcMainEvent): LayerEntry | undefined => {
    for (const entry of layers.values()) {
      if (entry.view.webContents === e.sender) return entry;
    }
    return undefined;
  };

  ipcMain.handle('toast-layer:available', () => toastLayerAvailable());

  // Host renderer → layer: the full list for one anchor (empty = hide).
  ipcMain.on('toast-layer:render', (e, payload: ToastLayerPayload) => {
    const win = winOf(e);
    if (!win || win.isDestroyed()) return;
    const items = Array.isArray(payload?.items) ? payload.items : [];
    const anchor = normalizeToastLayerAnchor(payload?.anchor);
    // Don't build a view just to tell it there's nothing to show.
    if (items.length === 0 && !layers.has(layerKey(win, anchor))) return;
    const key = layerKey(win, anchor);
    const entry = ensureLayer(win, anchor);
    if (!entry) {
      if (items.length) fallBack(win, anchor, failedLayers.has(key) ? 'anchor unavailable' : 'no view');
      return;
    }
    pushRender(entry, {items, theme: payload?.theme, zoom: payload?.zoom, anchor});
    if (items.length) {
      setTimeout(() => {
        if (layers.get(entry.key) !== entry) return fallBack(win, anchor, 'view dropped');
        if (entry.hasItems && !entry.shown)
          fallBack(win, anchor, `never shown: loaded=${entry.loaded} size=${entry.cssW}x${entry.cssH}`);
      }, SHOW_DEADLINE_MS);
    }
  });

  // Host renderer → main: pin the top-right layer to a pane (null = window corner).
  ipcMain.on('toast-layer:region', (e, payload: {anchor?: unknown; region?: unknown}) => {
    const win = winOf(e);
    if (!win || win.isDestroyed()) return;
    const anchor = normalizeToastLayerAnchor(payload?.anchor);
    if (anchor !== 'top-right') return;
    const key = layerKey(win, anchor);
    const region = payload?.region;
    if (isPaneRegion(region)) {
      if (!regionWindows.has(win)) {
        regionWindows.add(win);
        win.once('closed', () => regions.delete(key));
      }
      regions.set(key, {x: region.x, y: region.y, width: region.width});
    } else {
      regions.delete(key);
    }
    const entry = layers.get(key);
    if (entry) position(entry);
  });

  // Layer → main: its rendered content size, in the layer's CSS px.
  ipcMain.on('toast-layer:size', (e, size: {width: number; height: number}) => {
    const entry = entryOfLayer(e);
    if (!entry) return;
    entry.cssW = Math.max(0, Number(size?.width) || 0);
    entry.cssH = Math.max(0, Number(size?.height) || 0);
    position(entry);
    applyVisible(entry);
  });

  // Layer → host renderer: a button (or pill) was clicked.
  ipcMain.on('toast-layer:action', (e, action: {toastId: string; buttonId: string}) => {
    const entry = entryOfLayer(e);
    if (!entry || entry.win.isDestroyed()) return;
    entry.win.webContents.send('toast-layer:action', {
      toastId: String(action?.toastId ?? ''),
      buttonId: String(action?.buttonId ?? '')
    });
    if (
      shouldRefocusHostAfterToast({
        winDestroyed: entry.win.isDestroyed(),
        winFocused: entry.win.isFocused(),
        entryStillActive: true
      })
    ) {
      entry.win.webContents.focus();
    }
  });
}
