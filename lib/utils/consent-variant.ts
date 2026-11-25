// Pure wording/layout decisions for the centered 🛂 consent prompt
// (components/consent-modal.tsx). Kept free of Electron/React so the three
// variants — pane access, messaging, mailbox binding — are unit-testable.

export type ConsentKind = 'access' | 'message' | 'bind' | 'sticky_run' | 'open_browser';

export type ConsentVariant = {
  kind: ConsentKind;
  /** Middle of the header: "<requester> {verb} <target>". */
  verb: string;
  /** Header tail after the target, e.g. "— approving delivers the waiting message." */
  tail: string;
  /** Fixed, non-interactive Access chip; null → the interactive pane/tab/any choice. */
  accessChip: string | null;
  /** Whether the For (15 min · 1 hour · Always) row applies. */
  showDuration: boolean;
};

/**
 * Where the target pane is, for the pane-access wording: the pane the human is
 * in, in a tab that is flashing right now, or neither (the active tab, another
 * window, or a tab already looked at), where nothing flashes.
 */
export type ConsentWhere = 'here' | 'flashing' | 'quiet';

type BellState = {activeUid?: string | null; bellMarkers?: Record<string, boolean | 'seen'>};
type GroupState = {
  activeRootGroup?: string | null;
  termGroups?: Record<string, {uid: string; sessionUid: string | null; parentUid: string | null}>;
};

/** The same rule the tab bar uses: a background tab flashes while its pane's bell is unseen. */
export function consentWhere(targetPane: string, ui: BellState, groups: GroupState): ConsentWhere {
  if (ui.activeUid === targetPane) return 'here';
  const all = groups.termGroups || {};
  let group = Object.values(all).find((g) => g.sessionUid === targetPane);
  if (!group) return 'quiet';
  for (let hops = 0; group.parentUid && all[group.parentUid] && hops < 64; hops++) group = all[group.parentUid];
  if (group.uid === groups.activeRootGroup) return 'quiet';
  return ui.bellMarkers?.[targetPane] === true ? 'flashing' : 'quiet';
}

const ACCESS_TAIL: Record<ConsentWhere, string> = {
  here: "— that's the pane you're in. Approving releases the waiting operation.",
  flashing: '— its tab is flashing 🔔. Approving releases the waiting operation.',
  quiet: '— approving releases the waiting operation.'
};

export function consentVariant(action?: string, where: ConsentWhere = 'quiet'): ConsentVariant {
  if (action?.startsWith('message:')) {
    return {
      kind: 'message',
      verb: ' wants to send a message to ',
      tail: '— approving delivers the waiting message.',
      accessChip: 'This recipient',
      showDuration: true
    };
  }
  if (action === 'sticky_run') {
    // The sidecar puts the full sentence (prompt, target, When) in `purpose`.
    return {
      kind: 'sticky_run',
      verb: ' asks to arm sticky ',
      tail: '— approving arms this run only; denying clears it.',
      accessChip: 'This run',
      showDuration: false
    };
  }
  if (action === 'open_browser') {
    return {
      kind: 'open_browser',
      verb: ' wants to open ',
      tail: '— in your default browser. Approving opens this page once.',
      accessChip: 'This page, once',
      // Asked every time: nothing to remember, so nothing to time-box.
      showDuration: false
    };
  }
  if (action?.startsWith('bind:')) {
    return {
      kind: 'bind',
      verb: ' wants to associate its mailbox with ',
      tail: '— approving links its mailbox to this pane.',
      accessChip: 'This pane',
      // A binding is a one-time association — there's no grant to time-box.
      showDuration: false
    };
  }
  return {
    kind: 'access',
    verb: ' wants to control ',
    tail: ACCESS_TAIL[where],
    accessChip: null,
    showDuration: true
  };
}

/** The request fields the target-name resolution reads. */
export type ConsentTarget = {
  targetPane: string;
  action?: string;
  /** Sidecar-supplied friendly recipient (agent label or pane name), messaging only. */
  recipientLabel?: string;
  /** open_browser: the page to open. */
  url?: string;
};

/**
 * Friendly name for the prompt's "where". Messaging prefers the recipient
 * agent's label (sidecar-supplied, else parsed from `message:agent:<name>`),
 * then the pane's own name. A raw id fragment only when nothing better is known.
 */
export function consentTargetName(req: ConsentTarget, sessionName?: string): string {
  // Sentinel targets aren't panes: __audio__ gates host audio (epic #162).
  if (req.targetPane === '__audio__') return '🔊 audio on this machine';
  // A browser page is named by its site (sidecar-supplied, punycode for lookalikes).
  if (req.action === 'open_browser') return req.recipientLabel?.trim() || hostOf(req.url) || 'a web page';
  // Sticky runs name the sticky (sidecar-supplied), not the pane.
  if (req.action === 'sticky_run' && req.recipientLabel?.trim()) return `'${req.recipientLabel.trim()}'`;
  if (consentVariant(req.action).kind === 'message') {
    const label = req.recipientLabel?.trim();
    if (label) return label;
    const agent = req.action?.startsWith('message:agent:') ? req.action.slice('message:agent:'.length).trim() : '';
    if (agent) return agent;
  }
  if (sessionName) return sessionName;
  return `pane ${req.targetPane.replace(/^(pane|agent):/, '').slice(0, 8)}`;
}

function hostOf(url?: string): string {
  try {
    return url ? new URL(url).host : '';
  } catch {
    return '';
  }
}

/** Longest URL shown on the prompt before the ellipsis (full text stays in a tooltip). */
export const URL_MAX = 240;

/** The "Page: …" line for an open_browser prompt, or null for every other kind. */
export function consentUrl(req: {action?: string; url?: string}, max = URL_MAX): {text: string; full: string} | null {
  if (req.action !== 'open_browser') return null;
  const full = (req.url || '').trim();
  if (!full) return null;
  const chars = Array.from(full);
  return {text: chars.length > max ? chars.slice(0, max - 1).join('') + '…' : full, full};
}

/** Longest subject shown before the ellipsis (full text stays in a tooltip). */
export const SUBJECT_MAX = 80;

/**
 * The "Subject: …" line for a messaging prompt, or null when there's none to
 * show. Only the subject — the message body never reaches the prompt.
 */
export function consentSubject(
  req: {action?: string; subject?: string},
  max = SUBJECT_MAX
): {text: string; full: string} | null {
  if (consentVariant(req.action).kind !== 'message') return null;
  const full = (req.subject || '').replace(/\s+/g, ' ').trim();
  if (!full) return null;
  const chars = Array.from(full); // code points, so an emoji is never split
  const text =
    chars.length > max
      ? chars
          .slice(0, max - 1)
          .join('')
          .trimEnd() + '…'
      : full;
  return {text, full};
}
