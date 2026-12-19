// Guards for automatic terminal `.focus()` calls so background renders,
// session updates, or agent pane closes never steal focus from text inputs,
// modals, or active web panes (#326).

export interface FocusElementLike {
  tagName?: string;
  className?: string | {baseVal?: string};
  isContentEditable?: boolean;
  closest?: (selector: string) => unknown;
}

const MODAL_SELECTOR = '[role="dialog"], .hy-modal, .consent-modal, .close-confirm-modal';

function classText(el: FocusElementLike): string {
  if (typeof el.className === 'string') return el.className;
  if (el.className && typeof el.className.baseVal === 'string') return el.className.baseVal;
  return '';
}

/** True when a non-terminal interactive field or modal currently owns focus. */
export function isInteractiveDomFocus(el: FocusElementLike | null | undefined): boolean {
  if (!el) return false;
  const tag = (el.tagName || '').toUpperCase();
  if (tag === 'TEXTAREA' && classText(el).includes('xterm-helper-textarea')) {
    return false;
  }
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || el.isContentEditable) {
    return true;
  }
  if (typeof el.closest === 'function' && el.closest(MODAL_SELECTOR)) {
    return true;
  }
  return false;
}

/** True when `sessionUid` lives under `state.termGroups.activeRootGroup`. */
export function isSessionInActiveTab(state: any, sessionUid?: string | null): boolean {
  const activeRoot: string | undefined = state?.termGroups?.activeRootGroup;
  const groups = state?.termGroups?.termGroups;
  if (!activeRoot || !groups) return true; // store not initialized yet
  if (!sessionUid) return false;

  const contains = (root?: string): boolean => {
    if (!root) return false;
    const g = groups[root];
    if (!g) return false;
    if (g.sessionUid === sessionUid) return true;
    return ((g.children as string[]) || []).some((c) => contains(c));
  };
  return contains(activeRoot);
}

/** True when an automatic (non-explicit-click) terminal focus is safe to take. */
export function shouldAutoFocusTerminal(opts: {
  activeElement?: FocusElementLike | null;
  state?: any;
  targetUid?: string | null;
  hasOpenModal?: boolean;
}): boolean {
  if (opts.hasOpenModal) return false;
  if (isInteractiveDomFocus(opts.activeElement)) return false;
  if (opts.state && opts.targetUid !== undefined) {
    // Also respect when the active termGroup in the active tab is a web pane.
    const activeGroupUid = opts.state?.termGroups?.activeTermGroup;
    const activeGroup = activeGroupUid ? opts.state?.termGroups?.termGroups?.[activeGroupUid] : null;
    if (activeGroup?.webUrl && !activeGroup.sessionUid) {
      return false;
    }
    if (!isSessionInActiveTab(opts.state, opts.targetUid)) {
      return false;
    }
  }
  return true;
}

/** Convenience wrapper reading `document.activeElement` and `window.store`. */
export function canAutoFocusTermNow(targetUid?: string | null): boolean {
  const activeEl = typeof document !== 'undefined' ? (document.activeElement as FocusElementLike | null) : null;
  const hasOpenModal = typeof document !== 'undefined' ? !!document.querySelector(MODAL_SELECTOR) : false;
  let state: any = undefined;
  try {
    state = typeof window !== 'undefined' ? (window as any).store?.getState?.() : undefined;
  } catch {
    state = undefined;
  }
  return shouldAutoFocusTerminal({activeElement: activeEl, state, targetUid, hasOpenModal});
}
