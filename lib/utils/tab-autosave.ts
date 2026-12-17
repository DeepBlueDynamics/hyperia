/**
 * Session-only autosave for saved tab-workspaces. Ticking "Autosave" in the
 * Save Tab toast binds the tab to its saved name; from then on every change to
 * the tab (splits, closed panes, cwd, names, web URLs) re-saves it, debounced.
 * Bindings live in memory only and end with the tab or the window.
 *
 * Safety: resumeOnce is the one field restore executes, and it needs the
 * human's consent in the toast. Autosave only re-stamps a command the human
 * approved there, and only while that pane is still running exactly it; a new
 * or different command never becomes executable through autosave.
 */
import type {Store} from 'redux';

import type {HyperState} from '../../typings/hyper';
import rpc from '../rpc';

import {serializeLayoutState} from './layout-serialize';
import {applyResumeSelections, filterLayoutToTab, resumeCandidatesForTab} from './workspace-tab';
import type {SerializedLayout} from './workspace-tab';

export type ApprovedResume = {sessionUid: string; command: string; source: 'n8' | 'shell'};

export type TabAutosave = {
  name: string;
  approved: ApprovedResume[];
  /** JSON of the last layout sent, so unchanged snapshots aren't re-saved. */
  lastSaved?: string;
};

export const AUTOSAVE_DEBOUNCE_MS = 2000;
/** Constant churn (an agent animating its title) must not postpone a save forever. */
export const AUTOSAVE_MAX_WAIT_MS = 10000;

/** Window event fired after an autosave write lands; detail: {rootUid}. The tab
 *  uses it for a brief pulse of its top line. */
export const TAB_AUTOSAVED_EVENT = 'hyperia-tab-autosaved';

const bindings = new Map<string, TabAutosave>();
const trackedSubtrees = new Map<string, Set<string>>();
let activeFlush: (() => number) | null = null;
let activeSeedSubtree: ((rootUid: string) => void) | null = null;

export const getTabAutosave = (rootUid: string): TabAutosave | undefined => bindings.get(rootUid);

/** Flush any dirty bound tab autosaves immediately (e.g. before quit or session-end). */
export const flushTabAutosave = (): number => (activeFlush ? activeFlush() : 0);

// Which saved names autosave, kept across restarts so restoring the saved tab
// re-binds it. The bindings themselves stay per-tab and in memory.
const AUTOSAVE_NAMES_KEY = 'hyperia.tabAutosaveNames';
const readNames = (): Record<string, true> => {
  try {
    return JSON.parse(globalThis.localStorage?.getItem(AUTOSAVE_NAMES_KEY) || '{}') || {};
  } catch {
    return {};
  }
};
const writeNames = (names: Record<string, true>) => {
  try {
    globalThis.localStorage?.setItem(AUTOSAVE_NAMES_KEY, JSON.stringify(names));
  } catch {
    /* storage unavailable: autosave just won't survive a restore */
  }
};
export const isAutosaveName = (name: string): boolean => !!readNames()[name];

export const setTabAutosave = (rootUid: string, binding: TabAutosave): void => {
  // One writer per saved name: the newest binding wins.
  for (const [uid, b] of bindings) {
    if (uid !== rootUid && b.name === binding.name) {
      bindings.delete(uid);
      trackedSubtrees.delete(uid);
    }
  }
  bindings.set(rootUid, binding);
  activeSeedSubtree?.(rootUid);
  writeNames({...readNames(), [binding.name]: true});
};

export const clearTabAutosave = (rootUid: string): void => {
  const b = bindings.get(rootUid);
  bindings.delete(rootUid);
  trackedSubtrees.delete(rootUid);
  if (b) {
    const names = readNames();
    delete names[b.name];
    writeNames(names);
  }
};

/** The saved tab is gone (deleted): end every binding to it and forget the name. */
export const forgetAutosaveName = (name: string): void => {
  for (const [uid, b] of bindings) {
    if (b.name === name) {
      bindings.delete(uid);
      trackedSubtrees.delete(uid);
    }
  }
  const names = readNames();
  if (names[name]) {
    delete names[name];
    writeNames(names);
  }
};

/**
 * A saved tab was restored as `rootUid`: if that name autosaves, bind the new
 * tab, carrying the resume commands the human approved when it was saved.
 */
export const bindRestoredTab = (rootUid: string, name: string | undefined, layout: SerializedLayout): boolean => {
  if (!name || !isAutosaveName(name)) return false;
  const approved: ApprovedResume[] = [];
  for (const [sessionUid, sess] of Object.entries(layout.sessions || {})) {
    const r = sess?.resumeOnce;
    if (r?.command && (r.source === 'n8' || r.source === 'shell')) {
      approved.push({sessionUid, command: r.command, source: r.source});
    }
  }
  setTabAutosave(rootUid, {name, approved});
  const groupKeys = Object.keys(layout.termGroups || {});
  if (groupKeys.length > 0) trackedSubtrees.set(rootUid, new Set(groupKeys));
  return true;
};

// Resolve the current root UID for a bound tab when replaceParent re-keys a 2-pane unsplit.
export const resolveAutosaveRootUid = (
  full: SerializedLayout,
  rootUid: string,
  binding: TabAutosave,
  knownGroupUids?: Set<string>
): string | null => {
  const tg = full.termGroups || {};
  if (tg[rootUid] && !tg[rootUid].parentUid) return rootUid;
  const roots = Object.values<any>(tg).filter((g) => g && !g.parentUid);
  const byAttr = roots.find((g) => g.autosaveName === binding.name);
  if (byAttr) return byAttr.uid;
  if (knownGroupUids && knownGroupUids.size > 0) {
    const promoted = roots.filter((g) => g.uid !== rootUid && knownGroupUids.has(g.uid));
    if (promoted.length === 1) return promoted[0].uid;
    if (promoted.length > 1) {
      return (promoted.find((g) => g.uid !== full.activeRootGroup) || promoted[0]).uid;
    }
  }
  return null;
};

/**
 * The layout autosave would write for one bound tab, or null when the tab is
 * gone. Approved commands are kept only where the pane's current candidate is
 * still that exact command.
 */
export const buildAutosaveLayout = (
  full: SerializedLayout,
  liveSessions: Record<string, any>,
  rootUid: string,
  approved: ApprovedResume[]
): SerializedLayout | null => {
  const tab = filterLayoutToTab(full, rootUid);
  if (!tab) {
    return null;
  }
  const current = resumeCandidatesForTab(tab, liveSessions);
  const still = approved.filter((a) =>
    current.some((c) => c.sessionUid === a.sessionUid && c.source === a.source && sameCommand(c.command, a.command))
  );
  return applyResumeSelections(tab, still);
};

/**
 * What autosave compares: only what restoring the tab would recreate. Titles,
 * focus, sizes, pids and typed command lines change constantly and restore none
 * of that, so they never trigger a write.
 */
export const autosaveSignature = (layout: SerializedLayout): string => {
  const sessions: Record<string, unknown> = {};
  for (const [uid, sess] of Object.entries(layout.sessions || {})) {
    sessions[uid] = {
      cwd: sess.cwd,
      profile: sess.profile,
      shellName: sess.shellName,
      tabName: sess.tabName,
      title: sess.manualTitle ? sess.title : undefined,
      container: sess.annotations?.container?.sessionId,
      resumeOnce: sess.resumeOnce
    };
  }
  return JSON.stringify({termGroups: layout.termGroups, sessions});
};

// n8 candidates carry the resume command with or without --danger depending on
// how the pane launched; the human may have flipped that toggle in the toast.
const sameCommand = (candidate: string, approved: string): boolean =>
  candidate === approved || stripDanger(candidate) === stripDanger(approved);

const stripDanger = (cmd: string) =>
  cmd
    .replace(/(^|\s)--danger(?=\s|$)/, '$1')
    .replace(/\s+/g, ' ')
    .trim();

/**
 * Watch the store and re-save bound tabs after changes settle. Returns a
 * disposer. Results come back on 'save tab workspace result' with
 * autosave: true, which the toast ignores.
 */
export const startTabAutosave = (
  store: Store<HyperState>,
  getCommandLine: (uid: string) => string | undefined,
  debounceMs = AUTOSAVE_DEBOUNCE_MS,
  maxWaitMs = AUTOSAVE_MAX_WAIT_MS
): (() => void) => {
  let timer: ReturnType<typeof setTimeout> | null = null;
  // When the current burst of changes began; the timer stops sliding after maxWaitMs.
  let burstStart = 0;
  let seenGroups: unknown = null;
  let seenSessions: unknown = null;
  // Saved name -> tab, so a result (which carries only the name) finds its tab.
  const inFlight = new Map<string, string>();

  const childrenOf = (g: any): string[] => {
    const raw = typeof g?.children?.asMutable === 'function' ? g.children.asMutable() : g?.children;
    return Array.isArray(raw) ? raw : [];
  };

  const collectSubtreeUids = (tg: Record<string, any>, rootUid: string): Set<string> | null => {
    const root = tg[rootUid];
    if (!root || root.parentUid) return null;
    const seen = new Set<string>();
    const queue = [rootUid];
    while (queue.length > 0) {
      const uid = queue.shift()!;
      const g = tg[uid];
      if (!g || seen.has(uid)) continue;
      seen.add(uid);
      for (const child of childrenOf(g)) queue.push(child);
    }
    return seen;
  };

  const seedSubtree = (uid: string) => {
    const tg = store.getState()?.termGroups?.termGroups || {};
    const sub = collectSubtreeUids(tg, uid);
    if (sub) trackedSubtrees.set(uid, sub);
  };
  activeSeedSubtree = seedSubtree;
  for (const uid of bindings.keys()) seedSubtree(uid);

  const syncSubtrees = (state: HyperState) => {
    if (bindings.size === 0) return;
    const tg = state.termGroups?.termGroups || {};
    for (const [uid, binding] of [...bindings.entries()]) {
      if (tg[uid] && !tg[uid].parentUid) {
        const sub = collectSubtreeUids(tg, uid);
        if (sub) trackedSubtrees.set(uid, sub);
        continue;
      }
      const nextUid = resolveAutosaveRootUid(
        {termGroups: tg, sessions: {}, activeRootGroup: state.termGroups?.activeRootGroup},
        uid,
        binding,
        trackedSubtrees.get(uid)
      );
      if (nextUid && nextUid !== uid) {
        bindings.delete(uid);
        trackedSubtrees.delete(uid);
        bindings.set(nextUid, binding);
        const sub = collectSubtreeUids(tg, nextUid);
        if (sub) trackedSubtrees.set(nextUid, sub);
      }
    }
  };

  const flush = (): number => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    burstStart = 0;
    if (bindings.size === 0) {
      return 0;
    }
    const state = store.getState();
    const full = serializeLayoutState(state, getCommandLine) as SerializedLayout;
    let count = 0;
    for (const [origUid, binding] of [...bindings.entries()]) {
      const rootUid = resolveAutosaveRootUid(full, origUid, binding, trackedSubtrees.get(origUid));
      if (!rootUid) {
        bindings.delete(origUid);
        trackedSubtrees.delete(origUid);
        continue;
      }
      if (rootUid !== origUid) {
        bindings.delete(origUid);
        trackedSubtrees.delete(origUid);
        bindings.set(rootUid, binding);
      }
      const layout = buildAutosaveLayout(full, state.sessions.sessions as any, rootUid, binding.approved);
      if (!layout) {
        bindings.delete(rootUid);
        trackedSubtrees.delete(rootUid);
        continue;
      }
      trackedSubtrees.set(rootUid, new Set(Object.keys(layout.termGroups)));
      const sig = autosaveSignature(layout);
      if (sig === binding.lastSaved) {
        continue;
      }
      binding.lastSaved = sig;
      inFlight.set(binding.name, rootUid);
      rpc.emit('save tab workspace', {name: binding.name, overwrite: true, layout, autosave: true});
      count += 1;
    }
    return count;
  };
  activeFlush = flush;

  const unsubscribe = store.subscribe(() => {
    if (bindings.size === 0) {
      return;
    }
    const state = store.getState();
    const {termGroups, sessions} = state;
    if (termGroups === seenGroups && sessions === seenSessions) {
      return;
    }
    seenGroups = termGroups;
    seenSessions = sessions;
    syncSubtrees(state);
    const now = Date.now();
    if (!timer) {
      burstStart = now;
    } else if (now - burstStart < maxWaitMs) {
      clearTimeout(timer);
    } else {
      return; // max wait reached: let the pending flush fire
    }
    timer = setTimeout(flush, debounceMs);
  });

  // The saved-tab library came back: a name missing from it was deleted.
  const onList = ({rows}: {rows?: Array<{name: string}>}) => {
    if (!Array.isArray(rows)) return;
    const present = new Set(rows.map((r) => r.name));
    const names = new Set([...bindings.values()].map((b) => b.name));
    for (const n of Object.keys(readNames())) names.add(n);
    for (const n of names) if (!present.has(n)) forgetAutosaveName(n);
  };
  rpc.on('tab workspaces list', onList);

  const onResult = (res: {ok: boolean; name: string; error?: string; autosave?: boolean}) => {
    if (!res.autosave) {
      return;
    }
    const rootUid = inFlight.get(res.name);
    inFlight.delete(res.name);
    if (res.ok) {
      if (rootUid && typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent(TAB_AUTOSAVED_EVENT, {detail: {rootUid}}));
      }
      return;
    }
    console.warn(`[workspace] autosave of tab '${res.name}' failed:`, res.error);
    // Forget the snapshot so the next change retries the write.
    for (const b of bindings.values()) {
      if (b.name === res.name) b.lastSaved = undefined;
    }
  };
  rpc.on('save tab workspace result', onResult);
  const onFlushReq = () => {
    flush();
  };
  rpc.on('flush-tab-autosave', onFlushReq);
  const hasWinEvents =
    typeof window !== 'undefined' &&
    typeof window.addEventListener === 'function' &&
    typeof window.removeEventListener === 'function';
  if (hasWinEvents) {
    window.addEventListener('beforeunload', onFlushReq);
  }

  return () => {
    unsubscribe();
    if (activeFlush === flush) activeFlush = null;
    if (activeSeedSubtree === seedSubtree) activeSeedSubtree = null;
    rpc.removeListener('save tab workspace result', onResult);
    rpc.removeListener('tab workspaces list', onList);
    rpc.removeListener('flush-tab-autosave', onFlushReq);
    if (hasWinEvents) {
      window.removeEventListener('beforeunload', onFlushReq);
    }
    if (timer) {
      clearTimeout(timer);
    }
  };
};
