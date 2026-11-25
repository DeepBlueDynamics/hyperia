import test from 'ava';

import {
  SUBJECT_MAX,
  consentSubject,
  consentTargetName,
  consentUrl,
  consentVariant,
  consentWhere
} from '../../lib/utils/consent-variant';

// The consent prompt has three variants keyed off `action`. They share one
// row layout; these tests pin which rows each shows and its wording.

test('pane access: interactive scope + duration rows, flashing-tab tail', (t) => {
  for (const action of [undefined, 'drive', 'cap:audio']) {
    const v = consentVariant(action, 'flashing');
    t.is(v.kind, 'access');
    t.is(v.verb, ' wants to control ');
    t.is(v.accessChip, null);
    t.true(v.showDuration);
    t.is(v.tail, '— its tab is flashing 🔔. Approving releases the waiting operation.');
  }
});

test("pane access to the pane you're in doesn't claim a flashing tab", (t) => {
  const v = consentVariant('drive', 'here');
  t.is(v.tail, "— that's the pane you're in. Approving releases the waiting operation.");
  t.false(v.tail.includes('flashing'));
});

test('pane access with nothing flashing makes no flashing claim', (t) => {
  t.is(consentVariant('drive').tail, '— approving releases the waiting operation.');
});

// Window with two tabs: tab A (active) holds panes a1, a2; tab B holds b1 in a split.
const groups = {
  activeRootGroup: 'A',
  termGroups: {
    A: {uid: 'A', sessionUid: null, parentUid: null},
    ga1: {uid: 'ga1', sessionUid: 'a1', parentUid: 'A'},
    ga2: {uid: 'ga2', sessionUid: 'a2', parentUid: 'A'},
    B: {uid: 'B', sessionUid: null, parentUid: null},
    split: {uid: 'split', sessionUid: null, parentUid: 'B'},
    gb1: {uid: 'gb1', sessionUid: 'b1', parentUid: 'split'}
  }
};

test('consentWhere matches what the tab bar actually shows', (t) => {
  const ui = {activeUid: 'a1', bellMarkers: {a2: true, b1: true} as Record<string, boolean | 'seen'>};
  t.is(consentWhere('a1', ui, groups), 'here');
  t.is(consentWhere('a2', ui, groups), 'quiet', 'the active tab never flashes');
  t.is(consentWhere('b1', ui, groups), 'flashing', 'a background tab with an unseen bell flashes');
  t.is(consentWhere('b1', {activeUid: 'a1', bellMarkers: {b1: 'seen'}}, groups), 'quiet', 'already looked at');
  t.is(consentWhere('b1', {activeUid: 'a1', bellMarkers: {}}, groups), 'quiet', 'no bell');
  t.is(consentWhere('elsewhere', ui, groups), 'quiet', 'pane in another window');
});

test('messaging: fixed "This recipient" chip, keeps the For row, delivery tail', (t) => {
  const v = consentVariant('message:agent:bob');
  t.is(v.kind, 'message');
  t.is(v.verb, ' wants to send a message to ');
  t.is(v.accessChip, 'This recipient');
  t.true(v.showDuration);
  t.is(v.tail, '— approving delivers the waiting message.');
  t.false(v.tail.includes('flashing'));
});

test('binding: fixed "This pane" chip, no For row, mailbox tail', (t) => {
  const v = consentVariant('bind:alice');
  t.is(v.kind, 'bind');
  t.is(v.verb, ' wants to associate its mailbox with ');
  t.is(v.accessChip, 'This pane');
  t.false(v.showDuration);
  t.is(v.tail, '— approving links its mailbox to this pane.');
});

test('sticky run: fixed "This run" chip, no For row, names the sticky', (t) => {
  const v = consentVariant('sticky_run');
  t.is(v.kind, 'sticky_run');
  t.is(v.accessChip, 'This run');
  t.false(v.showDuration);
  t.is(
    consentTargetName({targetPane: 'sticky:note-1-abcd', action: 'sticky_run', recipientLabel: 'Weather Tokyo'}),
    "'Weather Tokyo'"
  );
});

test('browser page: fixed "This page, once" chip, no For row, names the site', (t) => {
  const v = consentVariant('open_browser');
  t.is(v.kind, 'open_browser');
  t.is(v.verb, ' wants to open ');
  t.is(v.accessChip, 'This page, once');
  t.false(v.showDuration);
  t.true(v.tail.includes('default browser'));
  const req = {targetPane: 'browser:github.com', action: 'open_browser', url: 'https://github.com/login/device'};
  t.is(consentTargetName({...req, recipientLabel: 'github.com'}, 'ignored pane'), 'github.com');
  // Older sidecar without the label: the host from the URL, never a pane id.
  t.is(consentTargetName(req), 'github.com');
  t.is(consentTargetName({...req, url: undefined}), 'a web page');
});

test('browser page: the full URL is shown, long ones cut with the full text kept', (t) => {
  t.deepEqual(consentUrl({action: 'open_browser', url: ' https://example.com/a?b=1 '}), {
    text: 'https://example.com/a?b=1',
    full: 'https://example.com/a?b=1'
  });
  t.is(consentUrl({action: 'open_browser'}), null);
  t.is(consentUrl({action: 'drive', url: 'https://example.com'}), null);
  const long = 'https://example.com/' + 'a'.repeat(500);
  const cut = consentUrl({action: 'open_browser', url: long}, 40);
  t.is(cut!.full, long);
  t.is(Array.from(cut!.text).length, 40);
  t.true(cut!.text.startsWith('https://example.com/'));
  t.true(cut!.text.endsWith('…'));
});

test('target name: messaging prefers the recipient agent label over the pane', (t) => {
  const req = {targetPane: 'p-1234567890', action: 'message:agent:team/bob', recipientLabel: 'team/bob-label'};
  t.is(consentTargetName(req, 'shell pane'), 'team/bob-label');
  // Older sidecar without recipientLabel: the agent name from the action.
  t.is(consentTargetName({...req, recipientLabel: undefined}, 'shell pane'), 'team/bob');
  t.is(consentTargetName({...req, recipientLabel: '  '}, undefined), 'team/bob');
});

test('target name: pane recipients and access use the pane name, id fragment only as a last resort', (t) => {
  t.is(consentTargetName({targetPane: 'abcdef0123', action: 'message:pane:abcdef0123'}, 'Build 🔧'), 'Build 🔧');
  t.is(consentTargetName({targetPane: 'abcdef0123', action: 'drive', recipientLabel: 'ignored'}, 'Build'), 'Build');
  t.is(consentTargetName({targetPane: 'abcdef0123', action: 'drive'}), 'pane abcdef01');
  t.is(consentTargetName({targetPane: 'abcdef0123', action: 'bind:alice'}, 'Mail pane'), 'Mail pane');
  t.is(consentTargetName({targetPane: '__audio__', action: 'drive'}, 'x'), '🔊 audio on this machine');
});

test('subject: messaging only, whitespace-collapsed, never a body', (t) => {
  t.deepEqual(consentSubject({action: 'message:agent:bob', subject: '  Weekly\n status  '}), {
    text: 'Weekly status',
    full: 'Weekly status'
  });
  t.is(consentSubject({action: 'message:agent:bob'}), null);
  t.is(consentSubject({action: 'message:agent:bob', subject: '   '}), null);
  t.is(consentSubject({action: 'drive', subject: 'not mail'}), null);
  t.is(consentSubject({action: 'bind:alice', subject: 'not mail'}), null);
});

test('subject: long subjects are truncated with an ellipsis, full text kept', (t) => {
  const long = 'Status report '.repeat(12).trim();
  const s = consentSubject({action: 'message:agent:bob', subject: long});
  t.truthy(s);
  t.is(s!.full, long);
  t.true(s!.text.endsWith('…'));
  t.true(Array.from(s!.text).length <= SUBJECT_MAX);
  // Code points, not UTF-16 units: an emoji at the cut is never split.
  const emoji = consentSubject({action: 'message:agent:bob', subject: '🦩'.repeat(20)}, 10);
  t.is(emoji!.text, '🦩'.repeat(9) + '…');
});
