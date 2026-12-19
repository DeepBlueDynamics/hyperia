// WebPaneManager — owns the native WebContentsView instances that replace the
// legacy <webview> tag (see plan/epics/webcontentsview-migration.md).
//
// Each Hyperia web pane maps to one WebContentsView attached to its BrowserWindow
// via win.contentView.addChildView(). The RENDERER stays the source of truth for
// geometry (it owns the flex/percentage split layout) and pushes each pane's
// pixel rect here; the main process positions the native view with setBounds().
// Page state (title/url/loading/canGo*) flows the other way, pushed to the
// renderer so the DOM chrome (PaneBand, URL bar) can render it.
//
// Electron gotcha baked in here: a WebContentsView's webContents is NOT destroyed
// automatically when its window closes or it's detached — we MUST close it in
// destroy()/destroyForWindow() or we leak renderer processes.

import {mkdirSync, writeFileSync} from 'fs';
import {homedir} from 'os';
import {join} from 'path';

import {BrowserWindow, WebContentsView, ipcMain, nativeImage, session, shell, Menu, clipboard} from 'electron';
import type {Session, WebContents} from 'electron';

import {getConfig} from './config';
import {raiseToastLayer} from './toast-layer';
import {blitBitmap} from './utils/bitmap-blit';
import {fullPageClip} from './utils/fullpage-clip';
import {ERR_ABORTED, initialLoadState, isSidecarConnectFailure, nextLoadState} from './utils/web-pane-loading';
import type {WebPaneLoadEvent, WebPaneLoadState} from './utils/web-pane-loading';
import {attachWebDownloads, initWebDownloads} from './web-downloads';

const PARTITION = 'persist:hyperia-web';
// DevTools docks into the bottom of the pane, taking this fraction of its height.
const DEVTOOLS_FRACTION = 0.4;
// Freeze-swap bridge: how long the frozen still and the native view overlap
// during a visibility flip, so neither a hide-before-paint nor a
// clear-before-recomposite leaves a one-frame hole that reads as a flash.
// ~3 frames at 60Hz — long enough to bridge the cross-process gap, short enough
// to stay imperceptible.
const SWAP_BRIDGE_MS = 50;

// OAuth / login popups can't run inside an embedded browser — hand them to the
// system browser (parity with the old <webview> guest handler).
function isOAuthUrl(url: string): boolean {
  return /^https?:\/\/(accounts\.google\.|login\.microsoftonline\.|appleid\.apple\.|github\.com\/login|login\.yahoo\.|(www\.)?facebook\.com\/(login|dialog)|api\.twitter\.com\/oauth|([a-z0-9-]+\.)?nuts\.services\/(auth|login))/i.test(
    url
  );
}

// Applied once to the shared web-pane session (the Chrome-UA + sec-ch-ua rewrite
// that beats Cloudflare). Injected by window.ts so we reuse the exact same
// configureWebPaneSession without a circular import.
type ConfigureSession = (sess: Session) => void;

interface WebPaneEntry {
  view: WebContentsView;
  win: BrowserWindow;
  url: string;
  visible: boolean;
  /// Host window's page zoom at create time (1.2 on Linux — lib/index.tsx
  /// zooms the whole renderer there). The guest page must MATCH it or site
  /// content renders visibly smaller than the surrounding UI ("site is 3/4
  /// size" on Linux). Composed with userZoom on every apply.
  baseZoom?: number;
  /// The human's manual +/- zoom (renderer-tracked 0.5–3.0, default 1).
  userZoom?: number;
  // Pending delayed teardown (see destroyPane) — cancelled if the pane remounts.
  destroyTimer?: ReturnType<typeof setTimeout>;
  // Last pixel rect pushed from the renderer — used to re-split when the docked
  // inspector opens/closes without waiting for the next bounds tick.
  lastBounds?: {x: number; y: number; width: number; height: number};
  // Docked DevTools view (Inspect → split inside the pane).
  devtools?: WebContentsView;
  // Monotonic token bumped on every freeze/unfreeze so a delayed swap step
  // (hide-after-still / clear-still-after-show) can tell whether a newer
  // transition superseded it and bail instead of racing.
  swapToken?: number;
  awaitingSidecar?: boolean;
  sidecarRetries?: number;
}

// Keyed by pane uid (unique across windows).
const panes = new Map<string, WebPaneEntry>();

// A view whose page was closed or destroyed outside this manager (a crash, a
// devtools/CDP close) has no usable webContents; treat it as gone, never throw.
function viewGone(entry: WebPaneEntry | undefined): boolean {
  const wc = entry?.view?.webContents;
  return !wc || wc.isDestroyed();
}

// Paused HTTP-auth challenges (wc 'login' events) awaiting the human's answer
// from the credential toast. Keyed by a one-shot id; the callback resumes (or
// fails) the paused network request. Credentials pass through Chromium's HTTP
// auth cache only — never logged, never persisted by us.
let authSeq = 0;
const pendingAuth = new Map<string, (username?: string, password?: string) => void>();

// Windows where every native web-pane view is force-hidden regardless of the
// renderer's desired visibility. Native WebContentsViews always paint ABOVE the
// renderer DOM, so a DOM overlay (the close-confirm modal) would be occluded by
// a crisp web pane sitting on top of it. While a window is suppressed we pull
// its web views off the screen so the DOM modal is visible and clickable.
const suppressedWins = new Set<number>();

// The visibility the native view should actually have right now: the renderer's
// desired state, unless the whole window is suppressed (modal up).
function nativeVisible(entry: WebPaneEntry): boolean {
  return entry.visible && !suppressedWins.has(entry.win.id);
}

// Force-hide (or restore) all web panes in a window so a DOM overlay (the
// close-confirm modal, the consent/ACL prompt, the Save-Workspace toast) paints
// ABOVE them — native WebContentsViews otherwise paint over all DOM regardless
// of z-index. Uses the SAME freeze-swap as a per-pane overlay: hand the renderer
// a still of the live page BEFORE pulling the native view, so the pane shows a
// frozen frame, not a blank white rectangle (the #195 blank-on-save regression).
//
// Ref-counted by `holder`: two overlays can be up at once (consent prompt +
// Save Tab), and the first one closing must not un-hide the panes under the other.
const suppressHolders = new Map<number, Set<string>>();

export function setWindowWebPanesSuppressed(win: BrowserWindow, suppressed: boolean, holder = 'main'): void {
  let set = suppressHolders.get(win.id);
  if (!set) suppressHolders.set(win.id, (set = new Set()));
  const was = set.size > 0;
  if (suppressed) set.add(holder);
  else set.delete(holder);
  if (set.size === 0) suppressHolders.delete(win.id);
  if (set.size > 0 === was) return;
  applyWindowSuppressed(win, set.size > 0);
}

// Drop every holder for a window whose renderer reloaded or went away — its
// overlays are gone, so their holds would hide the web panes forever.
export function clearRendererWebPaneSuppression(win: BrowserWindow): void {
  const set = suppressHolders.get(win.id);
  if (!set) return;
  for (const h of Array.from(set)) {
    if (h.startsWith('r:')) set.delete(h);
  }
  if (set.size === 0) {
    suppressHolders.delete(win.id);
    if (!win.isDestroyed()) applyWindowSuppressed(win, false);
  }
}

function applyWindowSuppressed(win: BrowserWindow, suppressed: boolean): void {
  if (suppressed) suppressedWins.add(win.id);
  else suppressedWins.delete(win.id);
  for (const [uid, entry] of panes) {
    if (entry.win !== win || viewGone(entry)) continue;
    const token = (entry.swapToken = (entry.swapToken ?? 0) + 1);
    if (suppressed) {
      if (!entry.visible) {
        // Already hidden (inactive tab / off-screen) — nothing to freeze.
        entry.view.setVisible(false);
      } else {
        void (async () => {
          let shot: string | null = null;
          try {
            shot = (await entry.view.webContents.capturePage()).toDataURL();
          } catch {
            /* keep null — falls back to the pane bg, same as before */
          }
          if (panes.get(uid) !== entry) return;
          entrySend(uid, 'web-pane:frozen', {uid, shot});
          // Hide the native view only after the renderer has had a couple frames
          // to paint the still, so there's no one-frame blank hole.
          setTimeout(() => {
            if (
              panes.get(uid) === entry &&
              entry.swapToken === token &&
              suppressedWins.has(win.id) &&
              !viewGone(entry)
            ) {
              entry.view.setVisible(false);
            }
          }, SWAP_BRIDGE_MS);
        })();
      }
    } else {
      // Restore: show the live view, then clear the still a couple frames later
      // (once the native view has re-composited) so the pane bg never flashes.
      entry.view.setVisible(nativeVisible(entry));
      setTimeout(() => {
        if (panes.get(uid) === entry && entry.swapToken === token && !suppressedWins.has(win.id)) {
          entrySend(uid, 'web-pane:frozen', {uid, shot: null});
        }
      }, SWAP_BRIDGE_MS);
    }
    if (entry.devtools) entry.devtools.setVisible(nativeVisible(entry));
  }
}
let configureSession: ConfigureSession | null = null;
let sharedSession: Session | null = null;

function getSharedSession(): Session {
  if (!sharedSession) {
    sharedSession = session.fromPartition(PARTITION);
    configureSession?.(sharedSession);
    attachWebDownloads(sharedSession, (wc) => {
      for (const [uid, entry] of panes) {
        if (!viewGone(entry) && entry.view.webContents === wc) return {win: entry.win, uid};
      }
      return null;
    });
  }
  return sharedSession;
}

// Push page state to the pane's owning renderer. `partial` carries only the
// fields that changed.
function pushState(uid: string, partial: Record<string, unknown>) {
  const entry = panes.get(uid);
  if (!entry || entry.win.isDestroyed()) return;
  entry.win.webContents.send('web-pane:state', {uid, ...partial});
}

// Capture a web pane's CURRENT rendered frame as base64 JPEG at the requested
// size. Web panes have no PTY, so this is the only way to put one on a 3D
// monitor — it powers the /ws/pixels stream (the client requests w×h so we
// render at exactly the texture resolution; no wasted pixels). Front-facing/flat
// — the 3D scene applies the monitor's tilt via texture mapping. Returns '' when
// the pane isn't a live web pane or capture fails.
export async function capturePaneJpeg(uid: string, w: number, h: number, quality = 60): Promise<string> {
  const entry = panes.get(uid);
  if (!entry || viewGone(entry)) return '';
  try {
    let img = await entry.view.webContents.capturePage();
    if (img.isEmpty()) return '';
    if (w > 0 && h > 0) {
      img = img.resize({width: Math.max(1, Math.round(w)), height: Math.max(1, Math.round(h)), quality: 'good'});
    }
    return img.toJPEG(Math.max(1, Math.min(100, Math.round(quality)))).toString('base64');
  } catch {
    return '';
  }
}

// Whole-window screenshot: the renderer plus its on-screen web panes painted
// at their bounds. Replaces desktopCapturer, which leaked ~33 threads and
// ~140 MB of main-process memory per call on Windows.
// capturePage waits for a frame, and a view that isn't painting never sends one.
const CAPTURE_TIMEOUT_MS = 4000;
function captureWithin(wc: Electron.WebContents, what: string): Promise<Electron.NativeImage> {
  return Promise.race([
    wc.capturePage(),
    new Promise<never>((_r, reject) =>
      setTimeout(() => reject(new Error(`${what} did not paint within ${CAPTURE_TIMEOUT_MS} ms`)), CAPTURE_TIMEOUT_MS)
    )
  ]);
}

export async function captureWindowImage(win: BrowserWindow, maxWidth: number): Promise<Electron.NativeImage> {
  let img = await captureWithin(win.webContents, 'the window');
  if (img.isEmpty()) return img;
  const {width: W, height: H} = img.getSize();
  const content = win.getContentBounds();
  const sf = content.width > 0 ? W / content.width : 1;
  const live = [...panes.values()].filter((e) => e.win === win && !viewGone(e) && nativeVisible(e));
  if (live.length) {
    const bmp = img.toBitmap();
    for (const entry of live) {
      try {
        const b = entry.view.getBounds();
        if (b.width < 1 || b.height < 1 || b.x < -1000 || b.y < -1000) continue;
        const w = Math.round(b.width * sf);
        const h = Math.round(b.height * sf);
        const pane = (await captureWithin(entry.view.webContents, 'a web pane')).resize({width: w, height: h});
        const ps = pane.getSize();
        blitBitmap(bmp, W, H, pane.toBitmap(), ps.width, ps.height, Math.round(b.x * sf), Math.round(b.y * sf));
      } catch {
        /* leave that pane's area as the renderer painted it */
      }
    }
    img = nativeImage.createFromBitmap(bmp, {width: W, height: H, scaleFactor: sf});
  }
  return W > maxWidth ? img.resize({width: maxWidth, quality: 'good'}) : img;
}

// Spinner state tracks the main frame only, so never-settling iframes can't pin it on.
const loadStates = new WeakMap<WebContents, WebPaneLoadState>();

// Returns true when `loading` changed (and was pushed).
function applyLoadEvent(uid: string, wc: WebContents, ev: WebPaneLoadEvent): boolean {
  const prev = loadStates.get(wc) ?? initialLoadState;
  const next = nextLoadState(prev, ev);
  loadStates.set(wc, next);
  if (next.loading === prev.loading) return false;
  pushState(uid, next.loading ? {loading: true, error: null} : {loading: false, ...navState(wc)});
  return true;
}

// Single path for did-fail-load / did-fail-provisional-load.
function handleLoadFailure(
  uid: string,
  wc: WebContents,
  f: {errorCode: number; description: string; url: string; isMainFrame: boolean; provisional: boolean}
) {
  if (!f.isMainFrame) return;
  const ev: WebPaneLoadEvent = {
    type: 'fail-load',
    isMainFrame: true,
    errorCode: f.errorCode,
    provisional: f.provisional,
    url: f.url
  };
  if (f.errorCode === ERR_ABORTED) {
    applyLoadEvent(uid, wc, ev);
    // An abort with no replacement navigation (download, OAuth bail) must still clear the spinner.
    const navSeq = (loadStates.get(wc) ?? initialLoadState).navSeq;
    setImmediate(() => {
      if (!wc.isDestroyed()) applyLoadEvent(liveUidOf(wc, uid), wc, {type: 'abort-settle', navSeq});
    });
    return;
  }
  loadStates.set(wc, nextLoadState(loadStates.get(wc) ?? initialLoadState, ev));
  pushState(uid, {loading: false, error: {code: f.errorCode, description: f.description, url: f.url}});
  const entry = panes.get(uid);
  if (
    entry &&
    isSidecarConnectFailure(f.url || entry.url, f.errorCode, currentSidecarPort()) &&
    (entry.sidecarRetries ?? 0) < 5
  ) {
    entry.awaitingSidecar = true;
    scheduleSidecarProbe();
  }
}

const currentSidecarPort = () => Number(process.env.HYPERIA_PORT) || 9800;
let sidecarProbeTimer: ReturnType<typeof setTimeout> | null = null;
let sidecarProbeAttempts = 0;

function scheduleSidecarProbe() {
  if (sidecarProbeTimer) return;
  if (![...panes.values()].some((e) => e.awaitingSidecar && !viewGone(e))) return;
  sidecarProbeTimer = setTimeout(() => {
    sidecarProbeTimer = null;
    if (sidecarProbeAttempts++ >= 40) {
      sidecarProbeAttempts = 0;
      return;
    }
    void fetch(`http://127.0.0.1:${currentSidecarPort()}/api/status`)
      .then((res) => {
        if (res.ok) reloadFailedSidecarPanes();
        else scheduleSidecarProbe();
      })
      .catch(() => scheduleSidecarProbe());
  }, 400);
}

// Reload sidecar-hosted web panes that failed with ERR_CONNECTION_REFUSED before sidecar startup.
export function reloadFailedSidecarPanes(): number {
  if (sidecarProbeTimer) {
    clearTimeout(sidecarProbeTimer);
    sidecarProbeTimer = null;
  }
  sidecarProbeAttempts = 0;
  let count = 0;
  for (const [uid, entry] of panes) {
    if (!entry.awaitingSidecar || viewGone(entry)) continue;
    entry.awaitingSidecar = false;
    entry.sidecarRetries = (entry.sidecarRetries ?? 0) + 1;
    pushState(uid, {loading: true, error: null});
    if (entry.url) void entry.view.webContents.loadURL(entry.url).catch(() => {});
    count += 1;
  }
  return count;
}

function stopPane(uid: string, wc: WebContents) {
  wc.stop();
  // Clear the spinner now, not when every frame stops.
  if (!applyLoadEvent(uid, wc, {type: 'stop'})) pushState(uid, {loading: false, ...navState(wc)});
}

// Stop an in-flight load first, or back/forward is slow on busy pages.
function goHistory(wc: WebContents, dir: 'back' | 'forward') {
  const h = wc.navigationHistory;
  if (dir === 'back' ? !h.canGoBack() : !h.canGoForward()) return;
  if (wc.isLoading()) wc.stop();
  if (dir === 'back') h.goBack();
  else h.goForward();
}

function navState(wc: WebContents) {
  return {
    url: wc.getURL(),
    canGoBack: wc.navigationHistory.canGoBack(),
    canGoForward: wc.navigationHistory.canGoForward()
  };
}

// Panes get ADOPTED across React remounts (delayed-destroy + create re-keys the
// map), so a uid captured by wireWebContents closures can go STALE — lookups by
// it silently no-op (the invisible-context-menu bug). Resolve the CURRENT uid
// from the webContents every time.
function liveUidOf(wc: WebContents, fallback: string): string {
  for (const [id, e] of panes) {
    if (!viewGone(e) && e.view.webContents === wc) return id;
  }
  return fallback;
}

function wireWebContents(initialUid: string, wc: WebContents) {
  const u = () => liveUidOf(wc, initialUid);
  // Page destroyed outside destroyPane (crash, devtools/CDP close): tear its pane
  // down now so no stale entry or orphaned native view is left behind.
  wc.once('destroyed', () => {
    for (const [id, e] of panes) {
      if (e.view?.webContents === wc || viewGone(e)) destroyPane(id, true);
    }
  });
  // When a webContents `focus` lands right after a load START, it's LOAD-induced
  // (the page finished loading — e.g. an AGENT navigated the pane), NOT a human
  // click — so it must NOT steal the human's view. Only a genuine mouse/keyboard
  // gesture in THIS pane activates it; agent- or page-initiated focus never does
  // (unless config.webPaneFocusOnNavigate opts in). (focus-never-steal)
  //
  // input-event fires for REAL input routed to this view (mouseDown/keyDown);
  // programmatic element.focus() / navigation auto-focus / an agent's
  // web_pane_eval fire NO input-event. So a human click IS the mouseDown here,
  // and we activate on THAT — not on the ambiguous webContents 'focus' event
  // (which also fires for the programmatic cases and was the focus-steal source).
  wc.on('input-event', (_e: Electron.Event, input: Electron.InputEvent) => {
    if (input.type === 'mouseDown' || input.type === 'keyDown') {
      const uid = u();
      entrySend(uid, 'web-pane:focus', {uid, activate: true});
    }
  });
  // Not did-start-loading: it fires for subframes too.
  wc.on('did-start-navigation', (details) => {
    applyLoadEvent(u(), wc, {
      type: 'start-navigation',
      isMainFrame: !!details.isMainFrame,
      isSameDocument: !!details.isSameDocument,
      url: details.url
    });
  });
  wc.on('did-finish-load', () => {
    const uid = u();
    const entry = panes.get(uid);
    if (entry) {
      entry.awaitingSidecar = false;
      entry.sidecarRetries = 0;
    }
    applyLoadEvent(uid, wc, {type: 'finish-load'});
  });
  // Electron also emits did-fail-load for every non-aborted provisional failure; take only aborts here.
  wc.on('did-fail-provisional-load', (_e, errorCode, description, url, isMainFrame) => {
    if (errorCode === ERR_ABORTED) {
      handleLoadFailure(u(), wc, {errorCode, description, url, isMainFrame, provisional: true});
    }
  });
  wc.on('did-fail-load', (_e, errorCode, description, url, isMainFrame) => {
    handleLoadFailure(u(), wc, {errorCode, description, url, isMainFrame, provisional: false});
  });
  // Waits for every frame; respects a pending main-frame navigation.
  wc.on('did-stop-loading', () => {
    const uid = u();
    if (!applyLoadEvent(uid, wc, {type: 'stop-loading'})) pushState(uid, {...navState(wc)});
  });
  wc.on('did-navigate', () => {
    const uid = u();
    applyLoadEvent(uid, wc, {type: 'commit'});
    pushState(uid, {...navState(wc)});
  });
  wc.on('did-navigate-in-page', (_e, _url, isMainFrame) => {
    if (!isMainFrame) return;
    const uid = u();
    applyLoadEvent(uid, wc, {type: 'commit'});
    pushState(uid, {...navState(wc)});
  });
  wc.on('page-title-updated', (_e, title) => pushState(u(), {title}));
  wc.on('found-in-page', (_e, result) => {
    const uid = u();
    entrySend(uid, 'web-pane:found-in-page', {
      uid,
      active: result.activeMatchOrdinal,
      total: result.matches
    });
  });
  // Let the renderer run its dom-ready work (scrollbar CSS inject, bg-color probe)
  // via web-pane:execute-js — it can't observe the guest's dom-ready directly.
  wc.on('dom-ready', () => {
    const uid = u();
    const entry = panes.get(uid);
    if (entry) applyPaneZoom(entry);
    entrySend(uid, 'web-pane:dom-ready', {uid});
  });
  // The webContents 'focus' event ALSO fires for PROGRAMMATIC focus (an agent's
  // web_pane_eval focusing an element, the page's own JS, a navigation
  // auto-focus) — indistinguishable here from a real click, and the source of the
  // focus-steal. So it NEVER activates on its own; genuine clicks activate via the
  // input-event handler above. Honored only for the explicit opt-in.
  wc.on('focus', () => {
    const focusSteal = !!(getConfig() as unknown as {webPaneFocusOnNavigate?: boolean}).webPaneFocusOnNavigate;
    if (focusSteal) {
      const uid = u();
      entrySend(uid, 'web-pane:focus', {uid, activate: true});
    }
  });
  // Zoom shortcuts pressed while the PAGE has focus never reach the renderer's
  // window (the native view captures them), so intercept Ctrl/Cmd +/-/0 here and
  // route to the renderer's zoom handlers (which own the zoom-factor state).
  wc.on('before-input-event', (event: Electron.Event, input: Electron.Input) => {
    if (input.type !== 'keyDown') return;
    // Esc stops a load like a browser tab; no preventDefault so the page still gets Esc.
    if (input.key === 'Escape' && wc.isLoading()) {
      stopPane(u(), wc);
      return;
    }
    // Browser-standard reload keys act on the PAGE, like a browser tab:
    // Ctrl/Cmd+R and F5 reload; +Shift bypasses the HTTP cache. preventDefault
    // also keeps the app accelerator (Ctrl+Shift+R = renderer reload) from
    // firing while the page owns the keyboard.
    if ((input.key.toLowerCase() === 'r' && (input.control || input.meta) && !input.alt) || input.key === 'F5') {
      event.preventDefault();
      if (input.shift) wc.reloadIgnoringCache();
      else wc.reload();
      return;
    }
    if (!(input.control || input.meta)) return;
    const k = input.key;
    let dir: 'in' | 'out' | 'reset' | null = null;
    if (k === '+' || k === '=' || k === 'Add') dir = 'in';
    else if (k === '-' || k === '_' || k === 'Subtract') dir = 'out';
    else if (k === '0') dir = 'reset';
    if (dir) {
      event.preventDefault();
      const uid = u();
      entrySend(uid, 'web-pane:zoom-key', {uid, dir});
    }
  });
  // Right-click menu — rebuilt on the native webContents (the old <webview>
  // guest handler in window.ts no longer fires). Reload / screenshot / copy /
  // paste / back-forward / copy-link / find / inspect-in-split / stickys.
  wc.on('context-menu', (_e: Electron.Event, params: Electron.ContextMenuParams) => {
    const uid = u();
    const entry = panes.get(uid);
    if (!entry) return;
    const items: Electron.MenuItemConstructorOptions[] = [];
    if (params.misspelledWord) {
      if (params.dictionarySuggestions && params.dictionarySuggestions.length > 0) {
        for (const s of params.dictionarySuggestions) {
          items.push({label: s, click: () => void wc.insertText(s)});
        }
      } else {
        items.push({label: 'No spelling suggestions', enabled: false});
      }
      items.push(
        {
          label: 'Add to Dictionary',
          click: () => {
            try {
              wc.session.addWordToSpellCheckerDictionary(params.misspelledWord);
            } catch {
              /* ignore */
            }
          }
        },
        {type: 'separator'}
      );
    }
    // Paste first and last: the menu is long, so it is near wherever it opens.
    const paste: Electron.MenuItemConstructorOptions = {
      label: 'Paste',
      enabled: !!params.editFlags?.canPaste,
      click: () => wc.paste()
    };
    items.push(
      paste,
      {type: 'separator'},
      {label: 'Back', enabled: wc.navigationHistory.canGoBack(), click: () => goHistory(wc, 'back')},
      {label: 'Forward', enabled: wc.navigationHistory.canGoForward(), click: () => goHistory(wc, 'forward')},
      {label: 'Reload', click: () => wc.reload()},
      {type: 'separator'}
    );
    if (params.linkURL) {
      items.push(
        {label: 'Copy Link', click: () => clipboard.writeText(params.linkURL)},
        {label: 'Open Link in Browser', click: () => void shell.openExternal(params.linkURL)},
        {type: 'separator'}
      );
    }
    items.push(
      {label: 'Copy', enabled: !!params.editFlags?.canCopy, click: () => wc.copy()},
      {label: 'Cut', enabled: !!params.editFlags?.canCut, click: () => wc.cut()},
      {label: 'Select All', click: () => wc.selectAll()},
      {type: 'separator'},
      {label: 'Find in page', accelerator: 'CmdOrCtrl+F', click: () => entrySend(uid, 'web-pane:find-open', {uid})},
      {label: 'Screenshot', click: () => void screenshotPane(uid)},
      {type: 'separator'},
      entry.devtools
        ? {label: 'Close Inspector', click: () => closeInspector(uid)}
        : {label: 'Inspect (split)', click: () => openInspector(uid, params.x, params.y)},
      {type: 'separator'},
      // Not offered when this pane IS the agent shell (renderer dedupes to a
      // single Hyperia Agent tab anyway — the item would just focus itself).
      ...(/\/shell\b/.test(wc.getURL())
        ? []
        : [
            {
              label: 'Hyperia Agent',
              click: () => {
                const port = process.env.HYPERIA_PORT || '9800';
                (entry.win as any).rpc?.emit('open web pane req', {url: `http://localhost:${port}/shell`});
              }
            } as Electron.MenuItemConstructorOptions
          ]),
      {type: 'separator'},
      {label: 'New Stickys', click: () => void ipcMain.emit('new-sticky', {})},
      {label: 'Search Stickys', click: () => void ipcMain.emit('search-stickies')},
      {type: 'separator'},
      paste
    );
    Menu.buildFromTemplate(items).popup({window: entry.win});
  });
  // HTTP auth challenge (Basic/Digest 401, proxy 407). Electron ships NO stock
  // credentials dialog — unhandled, the request simply dies and the site looks
  // broken. Park the Chromium callback and raise a credential toast in the
  // pane's DOM chrome; the request stays paused until the human answers.
  // Chromium caches accepted credentials in the session's HTTP auth cache, so
  // a realm prompts once per app run, not per request.
  wc.on('login', (event, details, authInfo, callback) => {
    event.preventDefault();
    const uid = u();
    const id = `auth_${++authSeq}`;
    pendingAuth.set(id, callback);
    entrySend(uid, 'web-pane:auth-request', {
      uid,
      id,
      host: authInfo.host || '',
      port: authInfo.port || 0,
      realm: authInfo.realm || '',
      scheme: authInfo.scheme || 'basic',
      isProxy: !!authInfo.isProxy,
      url: details.url || ''
    });
  });
  // OAuth that navigates the MAIN frame (not a popup) → punt to the system
  // browser, same as the old <webview> path.
  const oauthBail = (e: Electron.Event, url: string) => {
    if (isOAuthUrl(url)) {
      e.preventDefault();
      void shell.openExternal(url);
    }
  };
  wc.on('will-navigate', oauthBail);
  wc.on('will-redirect', oauthBail);
  // Popups / target=_blank / window.open. OAuth always → system browser.
  // Everything else is routed per `config.webPaneLinkTarget` (default "tab"):
  //   "tab"         → a new Hyperia tab (web pane)  ← default
  //   "split-right" → split a web pane to the right (VERTICAL)
  //   "split-down"  → split a web pane below (HORIZONTAL)
  wc.setWindowOpenHandler(({url}) => {
    if (isOAuthUrl(url)) {
      void shell.openExternal(url);
      return {action: 'deny'};
    }
    const liveUid = u();
    const target = (getConfig() as unknown as {webPaneLinkTarget?: string}).webPaneLinkTarget || 'tab';
    if (target === 'split-right' || target === 'split-down') {
      entrySend(liveUid, 'web-pane:open-split', {
        uid: liveUid,
        url,
        direction: target === 'split-right' ? 'VERTICAL' : 'HORIZONTAL'
      });
    } else {
      // Default: open the link in a new Hyperia tab.
      const entry = panes.get(liveUid);
      (entry?.win as unknown as {rpc?: {emit: (ch: string, p: unknown) => void}})?.rpc?.emit('open web pane req', {
        url
      });
    }
    return {action: 'deny'};
  });
}

// Guest zoom = host window zoom × the human's manual zoom. Re-applied on
// dom-ready because Chromium's per-origin zoom memory can reset it across
// navigations.
function applyPaneZoom(entry: WebPaneEntry) {
  if (viewGone(entry)) return;
  entry.view.webContents.setZoomFactor((entry.baseZoom ?? 1) * (entry.userZoom ?? 1));
}

function entrySend(uid: string, channel: string, payload: unknown) {
  const entry = panes.get(uid);
  if (!entry || entry.win.isDestroyed()) return;
  entry.win.webContents.send(channel, payload);
}

function roundRect(b: {x: number; y: number; width: number; height: number}) {
  return {
    x: Math.round(b.x),
    y: Math.round(b.y),
    width: Math.max(0, Math.round(b.width)),
    height: Math.max(0, Math.round(b.height))
  };
}

// The toolbar starts with loading:true; send the view's real state.
// No url: echoing it could clobber redux.
function syncAdoptedState(uid: string, entry: WebPaneEntry) {
  const wc = entry.view.webContents;
  if (wc.isDestroyed()) return;
  pushState(uid, {
    loading: (loadStates.get(wc) ?? initialLoadState).loading,
    canGoBack: wc.navigationHistory.canGoBack(),
    canGoForward: wc.navigationHistory.canGoForward()
  });
}

function createPane(win: BrowserWindow, uid: string, url: string) {
  if (panes.has(uid)) {
    const entry = panes.get(uid)!;
    // A React remount (sibling pane closed → BSP reparent, or any layout
    // reshuffle) fires destroy+create for the SAME pane. Cancel the pending
    // teardown and REUSE the live view — reloading would wipe page state
    // (e.g. the agent chat log).
    if (entry.destroyTimer) {
      clearTimeout(entry.destroyTimer);
      entry.destroyTimer = undefined;
    }
    const current = entry.view.webContents.getURL();
    if (url && url !== entry.url && url !== current) {
      entry.url = url;
      void entry.view.webContents.loadURL(url).catch(() => {});
    } else {
      syncAdoptedState(uid, entry);
    }
    entry.view.setVisible(nativeVisible(entry));
    return;
  }
  // Reparent with a NEW group uid (some layout collapses re-key the group):
  // adopt a pending-destroy view in the same window with the same URL instead
  // of building a fresh one — this is what preserves page state (chat logs).
  for (const [oldUid, entry] of panes) {
    if (entry.win === win && entry.destroyTimer && entry.url === url) {
      clearTimeout(entry.destroyTimer);
      entry.destroyTimer = undefined;
      panes.delete(oldUid);
      panes.set(uid, entry);
      syncAdoptedState(uid, entry);
      entry.view.setVisible(nativeVisible(entry));
      return;
    }
  }
  const view = new WebContentsView({
    webPreferences: {
      session: getSharedSession(),
      // The page is untrusted content — keep it isolated (opposite of the host
      // window's nodeIntegration:true chrome).
      contextIsolation: true,
      nodeIntegration: false,
      spellcheck: true
    }
  });
  // WebRTC local-IP privacy. Chrome hides your LAN/private addresses behind
  // mDNS .local candidates by default; Electron's WebContentsView leaves the
  // raw private IP exposed, so a page's RTCPeerConnection leaks the host's
  // 172.x/192.168.x address even when HTTP traffic goes through a proxy
  // (flagged by nodemaven's connection checker: "WebRTC exposed a raw LAN
  // address"). `default_public_interface_only` binds WebRTC to the same public
  // interface the page's HTTP exit uses — no private-IP leak — while keeping
  // WebRTC working (unlike disable_non_proxied_udp, which breaks calls).
  try {
    view.webContents.setWebRTCIPHandlingPolicy('default_public_interface_only');
  } catch {
    /* older Electron / unsupported — non-fatal */
  }
  // White ground avoids the black-flash-between-repaints the old <webview> hit.
  view.setBackgroundColor('#ffffff');
  win.contentView.addChildView(view);
  // The toast layer must stay the topmost child view (see app/toast-layer.ts).
  raiseToastLayer(win);
  const entry: WebPaneEntry = {view, win, url, visible: true};
  entry.baseZoom = win.webContents.getZoomFactor() || 1;
  entry.userZoom = 1;
  panes.set(uid, entry);
  wireWebContents(uid, view.webContents);
  applyPaneZoom(entry);
  if (url) void view.webContents.loadURL(url).catch(() => {});
  // Nothing loads, so no event would clear the renderer's initial loading:true.
  else syncAdoptedState(uid, entry);
  console.log(
    `[wp] createPane BUILT fresh uid=${uid.slice(0, 8)} win=${win.id} childViews=${win.contentView.children.length}`
  );
}

// Lay out the page view (and, when open, the docked DevTools view below it)
// within the pane's last-known rect.
function positionViews(entry: WebPaneEntry) {
  const b = entry.lastBounds;
  if (!b) return;
  if (entry.devtools) {
    const dtH = Math.min(b.height, Math.max(80, Math.round(b.height * DEVTOOLS_FRACTION)));
    const pageH = Math.max(0, b.height - dtH);
    entry.view.setBounds({x: b.x, y: b.y, width: b.width, height: pageH});
    entry.devtools.setBounds({x: b.x, y: b.y + pageH, width: b.width, height: dtH});
  } else {
    entry.view.setBounds(b);
  }
}

// Whole scrollable page via CDP captureBeyondViewport; null on any failure so the
// caller falls back to the visible-viewport capture.
async function captureFullPage(wc: WebContents): Promise<string | null> {
  const dbg = wc.debugger;
  // Reuse an attachment someone else owns, and leave it attached afterwards.
  const ours = !dbg.isAttached();
  try {
    if (ours) dbg.attach('1.3');
  } catch {
    return null;
  }
  try {
    const m = await dbg.sendCommand('Page.getLayoutMetrics');
    const size = m?.cssContentSize || m?.contentSize;
    const dpr = Number(await wc.executeJavaScript('window.devicePixelRatio', true)) || 1;
    const clip = fullPageClip(size, dpr);
    if (!clip) return null;
    const {truncated, ...cdpClip} = clip;
    if (truncated) console.warn(`[web-pane] full-page shot capped at ${clip.height}px of ${size.height}px`);
    const shot = await dbg.sendCommand('Page.captureScreenshot', {
      format: 'png',
      captureBeyondViewport: true,
      clip: cdpClip
    });
    return shot?.data ? `data:image/png;base64,${shot.data}` : null;
  } catch (err) {
    console.error('[web-pane] full-page capture failed:', err);
    return null;
  } finally {
    if (ours) {
      try {
        dbg.detach();
      } catch {
        /* already detached */
      }
    }
  }
}

async function screenshotPane(uid: string) {
  const entry = panes.get(uid);
  if (!entry) return;
  try {
    const img = await entry.view.webContents.capturePage();
    if (img.isEmpty()) return;
    clipboard.writeImage(img);
    try {
      const dir = join(homedir(), '.hyperia', 'snapshots');
      mkdirSync(dir, {recursive: true});
      let host = 'page';
      try {
        host = new URL(entry.view.webContents.getURL() || entry.url).hostname || 'page';
      } catch {
        /* keep 'page' */
      }
      writeFileSync(join(dir, `webshot-${host}-${Date.now()}.png`), img.toPNG());
    } catch {
      /* clipboard copy already succeeded; disk save is best-effort */
    }
  } catch {
    /* ignore */
  }
}

// Inspect → dock DevTools into the bottom of THIS pane (a real in-pane split,
// which a <webview> guest could never do). Renders DevTools into a second
// WebContentsView we position under the page.
function openInspector(uid: string, x: number, y: number) {
  const entry = panes.get(uid);
  if (!entry || entry.devtools) return;
  try {
    const dt = new WebContentsView({webPreferences: {}});
    entry.win.contentView.addChildView(dt);
    raiseToastLayer(entry.win);
    entry.devtools = dt;
    entry.view.webContents.setDevToolsWebContents(dt.webContents);
    entry.view.webContents.openDevTools();
    positionViews(entry);
    dt.setVisible(nativeVisible(entry));
    try {
      entry.view.webContents.inspectElement(x, y);
    } catch {
      /* best effort */
    }
  } catch {
    entry.devtools = undefined;
  }
}

function closeInspector(uid: string) {
  const entry = panes.get(uid);
  if (!entry?.devtools) return;
  const dt = entry.devtools;
  entry.devtools = undefined;
  try {
    entry.view.webContents.closeDevTools();
  } catch {
    /* ignore */
  }
  try {
    if (!entry.win.isDestroyed()) entry.win.contentView.removeChildView(dt);
  } catch {
    /* ignore */
  }
  try {
    if (!dt.webContents.isDestroyed()) dt.webContents.close();
  } catch {
    /* ignore */
  }
  positionViews(entry);
}

// Renderer-driven destroy is DELAYED: an unmount is often half of a remount
// (layout reparent). Hide immediately; kill for real only if no create() lands
// within the grace window. Window teardown uses immediate=true.
function destroyPane(uid: string, immediate = false) {
  const entry = panes.get(uid);
  if (!entry) return;
  if (!immediate) {
    entry.view.setVisible(false);
    if (entry.destroyTimer) clearTimeout(entry.destroyTimer);
    entry.destroyTimer = setTimeout(() => destroyPane(uid, true), 400);
    return;
  }
  if (entry.destroyTimer) clearTimeout(entry.destroyTimer);
  panes.delete(uid);
  if (entry.devtools) {
    try {
      if (!entry.win.isDestroyed()) entry.win.contentView.removeChildView(entry.devtools);
    } catch {
      /* ignore */
    }
    try {
      if (!entry.devtools.webContents.isDestroyed()) entry.devtools.webContents.close();
    } catch {
      /* ignore */
    }
  }
  try {
    if (!entry.win.isDestroyed()) entry.win.contentView.removeChildView(entry.view);
  } catch {
    /* window may already be tearing down */
  }
  try {
    // REQUIRED: WebContentsView webContents are not auto-destroyed.
    if (!viewGone(entry)) entry.view.webContents.close();
  } catch {
    /* ignore */
  }
}

// Tear down every pane belonging to a window (call on window close).
export function destroyPanesForWindow(win: BrowserWindow) {
  suppressedWins.delete(win.id);
  suppressHolders.delete(win.id);
  for (const [uid, entry] of panes) {
    if (entry.win === win) destroyPane(uid, true);
  }
}

/**
 * Register the IPC surface. Call once at startup. `deps.configureSession` is
 * window.ts's configureWebPaneSession, applied to the shared web-pane session.
 */
export function initWebPaneManager(deps: {configureSession: ConfigureSession}) {
  configureSession = deps.configureSession;
  initWebDownloads();

  const winOf = (e: Electron.IpcMainEvent | Electron.IpcMainInvokeEvent) => BrowserWindow.fromWebContents(e.sender);
  const wcOf = (uid: string) => panes.get(uid)?.view.webContents;

  ipcMain.on('web-pane:create', (e, {uid, url}: {uid: string; url: string}) => {
    const win = winOf(e);
    if (win) createPane(win, uid, url);
  });

  ipcMain.on(
    'web-pane:set-bounds',
    (_e, {uid, bounds, visible, freeze}: {uid: string; bounds: any; visible: boolean; freeze?: boolean}) => {
      void (async () => {
        const entry = panes.get(uid);
        if (!entry) return;
        if (bounds) {
          entry.lastBounds = roundRect(bounds);
          positionViews(entry);
        }
        const wantVisible = visible !== false;
        if (entry.visible && !wantVisible) {
          entry.visible = false;
          const token = (entry.swapToken = (entry.swapToken ?? 0) + 1);
          if (freeze) {
            // Freeze-swap: capture the LIVE view and hand the still to the renderer
            // BEFORE hiding, so a DOM overlay (URL navigator / find bar / header
            // tooltip) paints over a frozen frame of the page instead of white.
            let shot: string | null = null;
            try {
              shot = (await entry.view.webContents.capturePage()).toDataURL();
            } catch {
              /* keep null */
            }
            entrySend(uid, 'web-pane:frozen', {uid, shot});
            // Hide the native view only AFTER giving the renderer a couple frames
            // to paint the still. Hiding it in the same tick as sending the still
            // left a one-frame hole (pane bg showed through before the <img>
            // painted) that flashed when mousing page → header. Bail if a newer
            // transition (re-show) superseded this one.
            setTimeout(() => {
              if (panes.get(uid) === entry && entry.swapToken === token && !entry.visible && !viewGone(entry)) {
                entry.view.setVisible(false);
              }
            }, SWAP_BRIDGE_MS);
          } else {
            // Off-screen (tab switched away) — no still needed; just hide now.
            entrySend(uid, 'web-pane:frozen', {uid, shot: null});
            if (panes.get(uid) === entry && !viewGone(entry)) entry.view.setVisible(false);
          }
        } else if (!entry.visible && wantVisible) {
          entry.visible = true;
          const token = (entry.swapToken = (entry.swapToken ?? 0) + 1);
          entry.view.setVisible(nativeVisible(entry));
          // Re-apply bounds AFTER becoming visible so Linux/Electron
          // WebContentsView never keeps a stale pre-hover rect (bug_1a03435c72f).
          positionViews(entry);
          // Keep the frozen still visible while the native view re-composites,
          // THEN clear it. Clearing in the same tick as showing removed the <img>
          // a frame before the view painted, so the pane bg flashed through when
          // mousing header → page. Bail if a newer transition superseded this one.
          setTimeout(() => {
            if (panes.get(uid) === entry && entry.swapToken === token && entry.visible) {
              entrySend(uid, 'web-pane:frozen', {uid, shot: null});
            }
          }, SWAP_BRIDGE_MS);
        } else {
          entry.view.setVisible(wantVisible && !suppressedWins.has(entry.win.id));
        }
        // The docked inspector tracks the page's visibility.
        if (entry.devtools) entry.devtools.setVisible(nativeVisible(entry));
      })();
    }
  );

  ipcMain.on('web-pane:set-visible', (_e, {uid, visible}: {uid: string; visible: boolean}) => {
    const entry = panes.get(uid);
    if (entry) entry.view.setVisible(!!visible && !suppressedWins.has(entry.win.id));
  });

  ipcMain.on('web-pane:destroy', (_e, {uid}: {uid: string}) => destroyPane(uid));

  // Answer (or cancel) a paused HTTP-auth challenge. Cancel resumes the request
  // with no credentials — the page falls through to the server's 401 body.
  ipcMain.on(
    'web-pane:auth-response',
    (_e, {id, username, password, cancel}: {id: string; username?: string; password?: string; cancel?: boolean}) => {
      const cb = pendingAuth.get(id);
      if (!cb) return;
      pendingAuth.delete(id);
      try {
        if (cancel) cb();
        else cb(String(username ?? ''), String(password ?? ''));
      } catch {
        // webContents died while the toast was up — nothing left to resume.
      }
    }
  );

  ipcMain.on('web-pane:nav', (_e, {uid, action, url}: {uid: string; action: string; url?: string}) => {
    const wc = wcOf(uid);
    if (!wc) return;
    switch (action) {
      case 'load':
        // Same-URL guard (#160, mirrors createPane): loading a URL the view is
        // already at is always a full reload — the renderer's redux echo of a
        // page-driven replaceState (Maps drag) landed here and flashed/reset
        // the page. Explicit reloads use the 'reload' action instead.
        if (url && wc.getURL() !== url) void wc.loadURL(url).catch(() => {});
        break;
      case 'back':
      case 'forward':
        goHistory(wc, action === 'back' ? 'back' : 'forward');
        break;
      case 'reload':
        wc.reload();
        break;
      case 'reloadIgnoringCache':
        wc.reloadIgnoringCache();
        break;
      case 'stop':
        stopPane(uid, wc);
        break;
    }
  });

  ipcMain.on('web-pane:zoom', (_e, {uid, factor}: {uid: string; factor: number}) => {
    const entry = panes.get(uid);
    if (entry) {
      // The renderer's factor is the HUMAN's zoom; compose it with the host
      // window's base zoom (1.2 on Linux) instead of overwriting it.
      entry.userZoom = Math.max(0.5, Math.min(3, factor));
      applyPaneZoom(entry);
    }
  });

  ipcMain.on(
    'web-pane:find',
    (_e, {uid, text, forward, findNext}: {uid: string; text: string; forward?: boolean; findNext?: boolean}) => {
      const wc = wcOf(uid);
      if (wc && text) wc.findInPage(text, {forward: forward !== false, findNext: !!findNext});
    }
  );

  ipcMain.on('web-pane:stop-find', (_e, {uid}: {uid: string}) => {
    wcOf(uid)?.stopFindInPage('clearSelection');
  });

  // Request/response channels (renderer awaits the result).
  ipcMain.handle('web-pane:execute-js', async (_e, {uid, code}: {uid: string; code: string}) => {
    const wc = wcOf(uid);
    if (!wc) return {ok: false, error: 'no such pane'};
    try {
      const result = await wc.executeJavaScript(code, true);
      return {ok: true, result};
    } catch (err) {
      return {ok: false, error: String((err as Error)?.message || err)};
    }
  });

  ipcMain.handle('web-pane:capture', async (_e, {uid, fullPage}: {uid: string; fullPage?: boolean}) => {
    const wc = wcOf(uid);
    if (!wc) return null;
    try {
      if (fullPage) {
        const full = await captureFullPage(wc);
        if (full) return full;
      }
      const img = await wc.capturePage();
      return img.toDataURL();
    } catch {
      return null;
    }
  });

  // Capture every LIVE, on-screen web pane in the SENDER's window — its pixels
  // plus its window-DIP bounds. A whole-tab screenshot is taken in the renderer
  // via capturePage, which can't see native WebContentsViews, so it composites
  // these in at their bounds to fill the otherwise-blank web-pane areas. Panes
  // parked far off-screen (inactive tabs sit at a large negative x) are skipped,
  // so only the active tab's panes come back.
  ipcMain.handle('web-panes:capture-for-window', async (e) => {
    const win = BrowserWindow.fromWebContents(e.sender);
    if (!win) return [];
    const out: Array<{
      uid: string;
      bounds: {x: number; y: number; width: number; height: number};
      dataURL: string;
    }> = [];
    for (const [uid, entry] of panes) {
      if (entry.win !== win || viewGone(entry)) continue;
      let bounds: {x: number; y: number; width: number; height: number};
      try {
        bounds = entry.view.getBounds();
      } catch {
        continue;
      }
      if (!bounds || bounds.width < 1 || bounds.height < 1) continue;
      if (bounds.x < -1000 || bounds.y < -1000) continue; // parked off-screen
      try {
        const img = await entry.view.webContents.capturePage();
        if (img.isEmpty()) continue;
        out.push({uid, bounds, dataURL: img.toDataURL()});
      } catch {
        /* skip a pane that won't capture */
      }
    }
    return out;
  });

  // A renderer-side overlay (e.g. the Save Workspace toast) needs the window's
  // native web panes pulled off-screen while it's up — native WebContentsViews
  // always paint ABOVE the DOM, so a web pane would sit on top of the toast.
  // Mirrors the main-side suppression the close-confirm modal already uses; the
  // overlay sends true on open and false on close, under its own `holder` key.
  const watchedHosts = new WeakSet<Electron.WebContents>();
  ipcMain.on('web-panes:suppress', (e, msg: {suppressed: boolean; holder?: string}) => {
    const win = BrowserWindow.fromWebContents(e.sender);
    if (!win || win.isDestroyed()) return;
    if (!watchedHosts.has(e.sender)) {
      watchedHosts.add(e.sender);
      // A reload drops the renderer's overlays without their "false".
      e.sender.on('did-start-loading', () => {
        if (!win.isDestroyed()) clearRendererWebPaneSuppression(win);
      });
    }
    const holder = `r:${typeof msg?.holder === 'string' && msg.holder ? msg.holder : 'default'}`;
    setWindowWebPanesSuppressed(win, !!msg?.suppressed, holder);
  });
}
