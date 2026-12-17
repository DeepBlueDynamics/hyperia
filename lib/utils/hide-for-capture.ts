// Temporarily hide DOM overlays (e.g. hover tooltips) while capturing renderer pixels.
export interface StyleHideable {
  style: {display: string};
}

export type FrameScheduler = (cb: () => void) => unknown;

const defaultRequestFrame: FrameScheduler = (cb) =>
  typeof requestAnimationFrame === 'function' ? requestAnimationFrame(cb) : setTimeout(cb, 0);

const waitFrames = (count: number, scheduleFrame: FrameScheduler): Promise<void> =>
  new Promise((resolve) => {
    const step = (remaining: number) => {
      if (remaining <= 0) {
        resolve();
        return;
      }
      scheduleFrame(() => step(remaining - 1));
    };
    step(count);
  });

export async function hideForCapture<T>(
  elements: Iterable<StyleHideable | null | undefined> | StyleHideable | null | undefined,
  capture: () => Promise<T> | T,
  scheduleFrame: FrameScheduler = defaultRequestFrame
): Promise<T> {
  const list: StyleHideable[] = [];
  if (elements && typeof (elements as Iterable<unknown>)[Symbol.iterator] === 'function') {
    for (const el of elements as Iterable<StyleHideable | null | undefined>) {
      if (el?.style && !list.includes(el)) list.push(el);
    }
  } else if ((elements as StyleHideable | null | undefined)?.style) {
    list.push(elements as StyleHideable);
  }
  if (list.length === 0) {
    return capture();
  }
  const saved = list.map((el) => ({el, display: el.style.display}));
  try {
    for (const {el} of saved) {
      el.style.display = 'none';
    }
    await waitFrames(2, scheduleFrame);
    return await capture();
  } finally {
    for (const {el, display} of saved) {
      el.style.display = display;
    }
  }
}
