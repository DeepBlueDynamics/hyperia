import test from 'ava';

import {isInteractiveDomFocus, isSessionInActiveTab, shouldAutoFocusTerminal} from '../../lib/utils/focus-guard';

test('isInteractiveDomFocus blocks inputs, textareas, contenteditable, and modals, but allows xterm textarea', (t) => {
  t.false(isInteractiveDomFocus(null));
  t.false(isInteractiveDomFocus({tagName: 'DIV'}));
  t.false(isInteractiveDomFocus({tagName: 'TEXTAREA', className: 'xterm-helper-textarea'}));
  t.true(isInteractiveDomFocus({tagName: 'INPUT'}));
  t.true(isInteractiveDomFocus({tagName: 'TEXTAREA', className: 'rename-input'}));
  t.true(isInteractiveDomFocus({tagName: 'SELECT'}));
  t.true(isInteractiveDomFocus({tagName: 'DIV', isContentEditable: true}));
  t.true(isInteractiveDomFocus({tagName: 'BUTTON', closest: (sel) => (sel.includes('dialog') ? {} : null)}));
});

test('isSessionInActiveTab matches only sessions inside activeRootGroup', (t) => {
  const state = {
    termGroups: {
      activeRootGroup: 'tab-1',
      activeTermGroup: 'pane-1a',
      termGroups: {
        'tab-1': {uid: 'tab-1', sessionUid: '', children: ['pane-1a', 'pane-1b']},
        'pane-1a': {uid: 'pane-1a', sessionUid: 'sess-1a', children: []},
        'pane-1b': {uid: 'pane-1b', sessionUid: null, webUrl: 'http://127.0.0.1:9800', children: []},
        'tab-2': {uid: 'tab-2', sessionUid: 'sess-2', children: []}
      }
    }
  };

  t.true(isSessionInActiveTab(state, 'sess-1a'));
  t.false(isSessionInActiveTab(state, 'sess-2'));
  t.false(isSessionInActiveTab(state, null));
});

test('shouldAutoFocusTerminal refuses focus when modal, input, web pane, or background tab is active', (t) => {
  const webFocusedState = {
    termGroups: {
      activeRootGroup: 'tab-1',
      activeTermGroup: 'pane-web',
      termGroups: {
        'tab-1': {uid: 'tab-1', sessionUid: '', children: ['pane-term', 'pane-web']},
        'pane-term': {uid: 'pane-term', sessionUid: 'sess-1', children: []},
        'pane-web': {uid: 'pane-web', sessionUid: null, webUrl: 'http://127.0.0.1:9800', children: []}
      }
    }
  };
  const termFocusedState = {
    termGroups: {
      ...webFocusedState.termGroups,
      activeTermGroup: 'pane-term'
    }
  };

  t.false(shouldAutoFocusTerminal({hasOpenModal: true, state: termFocusedState, targetUid: 'sess-1'}));
  t.false(shouldAutoFocusTerminal({activeElement: {tagName: 'INPUT'}, state: termFocusedState, targetUid: 'sess-1'}));
  t.false(shouldAutoFocusTerminal({state: webFocusedState, targetUid: 'sess-1'}));
  t.false(shouldAutoFocusTerminal({state: termFocusedState, targetUid: 'other-tab-sess'}));
  t.true(
    shouldAutoFocusTerminal({
      activeElement: {tagName: 'TEXTAREA', className: 'xterm-helper-textarea'},
      state: termFocusedState,
      targetUid: 'sess-1'
    })
  );
});
