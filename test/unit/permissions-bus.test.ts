import test from 'ava';

import {
  clearRequest,
  clearToast,
  expireRequest,
  expireToast,
  hasRequests,
  reviewRequests,
  reviewToasts,
  reviveRequest,
  setRequest,
  setToast,
  setToastsOccludeWebPanes,
  subscribeAllRequests,
  subscribeExpiredRequests,
  subscribePermsOverlay,
  subscribeToasts,
  type PermRequest,
  type ToastRequest
} from '../../lib/permissions-bus';

// Park requests in the pill, as if each prompt had timed out unanswered.
function parkRequests(pane: string, ids: string[]): void {
  for (const id of ids) {
    setRequest({id, requester: id, requesterPane: 'r', targetPane: pane});
    expireRequest(pane, id);
  }
}

function parkToasts(ids: string[]): void {
  for (const id of ids) {
    setToast({id, requester: id, action: 'create_tab'});
    expireToast(id);
  }
}

test.serial('consent requests for one pane remain isolated through resolve and snooze', (t) => {
  const pane = 'consent-test-pane';
  let active: PermRequest[] = [];
  let expired: PermRequest[] = [];
  const offActive = subscribeAllRequests((items) => {
    active = items;
  });
  const offExpired = subscribeExpiredRequests((items) => {
    expired = items;
  });
  try {
    const first = {id: 'consent-a', requester: 'alice', requesterPane: 'a', targetPane: pane};
    const second = {id: 'consent-b', requester: 'bob', requesterPane: 'b', targetPane: pane};
    setRequest(first);
    setRequest(second);
    t.deepEqual(
      active.map((req) => req.id),
      [first.id, second.id]
    );
    clearRequest(pane, first.id);
    t.deepEqual(
      active.map((req) => req.id),
      [second.id]
    );
    t.true(hasRequests(pane));
    // A late duplicate resolution must not dismiss another caller's prompt.
    clearRequest(pane, first.id);
    t.deepEqual(
      active.map((req) => req.id),
      [second.id]
    );
    expireRequest(pane, second.id);
    t.is(active.length, 0);
    t.deepEqual(
      expired.map((req) => req.id),
      [second.id]
    );
    t.true(hasRequests(pane));
    reviveRequest(pane, second.id);
    t.deepEqual(
      active.map((req) => req.id),
      [second.id]
    );
    t.is(expired.length, 0);
    clearRequest('another-pane', second.id);
    t.is(active.length, 1);
    clearRequest(pane, second.id);
    t.false(hasRequests(pane));
  } finally {
    clearRequest(pane);
    offActive();
    offExpired();
  }
});

test.serial('create toasts only freeze-swap web panes when the native toast layer is not in use (#297)', (t) => {
  let active: boolean | null = null;
  const off = subscribePermsOverlay((a) => {
    active = a;
  });
  try {
    setToast({id: 'toast-layer-a', requester: 'alice', action: 'create_web'});
    t.true(active, 'DOM toasts occlude by default');
    setToastsOccludeWebPanes(false);
    t.false(active, 'layer draws the toast above web panes — no overlay');
    setToastsOccludeWebPanes(true);
    t.true(active);
    clearToast('toast-layer-a');
    t.false(active);
  } finally {
    setToastsOccludeWebPanes(true);
    clearToast('toast-layer-a');
    off();
  }
});

test.serial('a pill click opens waiting prompts one after another until the queue is empty', (t) => {
  const pane = 'review-pane';
  let active: PermRequest[] = [];
  let toasts: ToastRequest[] = [];
  const offActive = subscribeAllRequests((items) => {
    active = items;
  });
  const offToasts = subscribeToasts((items) => {
    toasts = items;
  });
  try {
    parkRequests(pane, ['rv-a', 'rv-b']);
    parkToasts(['rv-t']);
    t.is(active.length, 0);
    reviewRequests();
    t.deepEqual(
      active.map((r) => r.id),
      ['rv-a'],
      'oldest first, one at a time'
    );
    clearRequest(pane, 'rv-a');
    t.deepEqual(
      active.map((r) => r.id),
      ['rv-b'],
      'answering opens the next'
    );
    clearRequest(pane, 'rv-b');
    t.is(active.length, 0);
    t.deepEqual(
      toasts.map((r) => r.id),
      ['rv-t'],
      'then the create prompts'
    );
    clearToast('rv-t');
    t.is(toasts.length, 0);
    // A prompt parked after the queue ran dry stays in the pill.
    parkRequests(pane, ['rv-late']);
    clearRequest('unrelated-pane', 'nothing');
    t.is(active.length, 0);
  } finally {
    clearRequest(pane);
    clearToast('rv-t');
    offActive();
    offToasts();
  }
});

test.serial('snoozing a reviewed prompt stops the review', (t) => {
  const pane = 'review-snooze-pane';
  let active: PermRequest[] = [];
  const offActive = subscribeAllRequests((items) => {
    active = items;
  });
  try {
    parkRequests(pane, ['sn-a', 'sn-b', 'sn-c']);
    reviewRequests();
    t.deepEqual(
      active.map((r) => r.id),
      ['sn-a']
    );
    expireRequest(pane, 'sn-a');
    t.is(active.length, 0);
    // Another prompt answered elsewhere must not reopen the queue.
    setRequest({id: 'sn-fresh', requester: 'x', requesterPane: 'r', targetPane: pane});
    clearRequest(pane, 'sn-fresh');
    t.is(active.length, 0);
  } finally {
    clearRequest(pane);
    offActive();
  }
});

test.serial('the create pill reviews its own queue first', (t) => {
  const pane = 'review-mixed-pane';
  let active: PermRequest[] = [];
  let toasts: ToastRequest[] = [];
  const offActive = subscribeAllRequests((items) => {
    active = items;
  });
  const offToasts = subscribeToasts((items) => {
    toasts = items;
  });
  try {
    parkRequests(pane, ['mx-r']);
    parkToasts(['mx-t1', 'mx-t2']);
    reviewToasts();
    t.deepEqual(
      toasts.map((r) => r.id),
      ['mx-t1']
    );
    t.is(active.length, 0);
    clearToast('mx-t1');
    t.deepEqual(
      toasts.map((r) => r.id),
      ['mx-t2']
    );
    clearToast('mx-t2');
    t.deepEqual(
      active.map((r) => r.id),
      ['mx-r'],
      'then the pane-access prompts'
    );
    clearRequest(pane, 'mx-r');
    t.is(active.length, 0);
  } finally {
    clearRequest(pane);
    clearToast('mx-t1');
    clearToast('mx-t2');
    offActive();
    offToasts();
  }
});
