import test from 'ava';

import {hideForCapture} from '../../lib/utils/hide-for-capture';
import type {StyleHideable} from '../../lib/utils/hide-for-capture';

const makeEl = (display = ''): StyleHideable => ({style: {display}});

test('hides elements across two frames during capture, then restores prior inline display', async (t) => {
  const tip = makeEl('');
  const pill = makeEl('inline-flex');
  const frames: Array<() => void> = [];
  const schedule = (cb: () => void) => frames.push(cb);

  let ranCapture = false;
  let resolveCapture!: (val: string) => void;
  const promise = hideForCapture(
    [tip, pill],
    () => {
      ranCapture = true;
      t.is(tip.style.display, 'none', 'hidden while capture starts');
      t.is(pill.style.display, 'none', 'second element also hidden');
      return new Promise<string>((r) => {
        resolveCapture = r;
      });
    },
    schedule
  );

  // Immediately hidden, waiting on frame 1.
  t.is(tip.style.display, 'none');
  t.is(pill.style.display, 'none');
  t.false(ranCapture);
  t.is(frames.length, 1);

  // Frame 1 -> queues frame 2; capture still has not run.
  frames.shift()!();
  t.false(ranCapture);
  t.is(frames.length, 1);

  // Frame 2 -> capture runs; elements stay hidden until capture settles.
  frames.shift()!();
  await Promise.resolve();
  t.true(ranCapture);
  t.is(tip.style.display, 'none');
  t.is(pill.style.display, 'none');

  resolveCapture('data:image/png;base64,ok');
  const out = await promise;
  t.is(out, 'data:image/png;base64,ok');
  t.is(tip.style.display, '');
  t.is(pill.style.display, 'inline-flex');
});

test('restores inline display when capture rejects or throws synchronously', async (t) => {
  const immediate = (cb: () => void) => cb();

  const a = makeEl('');
  await t.throwsAsync(() => hideForCapture(a, () => Promise.reject(new Error('ipc failed')), immediate), {
    message: 'ipc failed'
  });
  t.is(a.style.display, '');

  const b = makeEl('block');
  await t.throwsAsync(
    () =>
      hideForCapture(
        b,
        () => {
          throw new Error('sync boom');
        },
        immediate
      ),
    {message: 'sync boom'}
  );
  t.is(b.style.display, 'block');
});

test('skips frame wait when no elements are given and deduplicates repeated elements', async (t) => {
  let scheduled = 0;
  const countFrames = (cb: () => void) => {
    scheduled += 1;
    cb();
  };

  const v1 = await hideForCapture(null, () => 'direct', countFrames);
  const v2 = await hideForCapture([null, undefined], () => 'empty', countFrames);
  t.is(v1, 'direct');
  t.is(v2, 'empty');
  t.is(scheduled, 0);

  const dup = makeEl('flex');
  await hideForCapture([dup, dup], () => 'ok', countFrames);
  t.is(dup.style.display, 'flex');
  t.is(scheduled, 2);
});
