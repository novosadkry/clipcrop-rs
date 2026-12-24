// The rules of the desktop player, `src/player.rs`, whose tests these are.
import { expect, test, type Page } from '@playwright/test';
import { SMALL, open, settled, start } from './app.ts';
import { clip } from './clips.ts';

test.use({ viewport: SMALL });

const FRAME = 1 / 30;

test.beforeEach(({ page }) => start(page));

/** Runs in the page, which is quicker than asking for each step. */
const act = (page: Page, action: (engine: typeof clipcropEngine) => void) =>
  page.evaluate(`(${action})(globalThis.clipcropEngine)`);

/** Waits, and compares the picture on the screen and the reported time. */
async function expectPicture(page: Page, number: number, time: number): Promise<void> {
  const now = await settled(page);
  expect(now.number, `at ${now.position} s`).toBe(number);
  expect(Math.abs(now.position - time), `${now.position} instead of ${time}`).toBeLessThan(0.003);
  expect(now.isPaused).toBe(true);
}

async function pauseAt(page: Page, time: number): Promise<void> {
  await page.evaluate((time) => {
    clipcropEngine.setPaused(true);
    clipcropEngine.seek(time, true);
  }, time);
}

const step = (page: Page, forward: boolean) => page.evaluate((forward) => clipcropEngine.step(forward, false), forward);
const setLoop = (page: Page, start: number, end: number) =>
  page.evaluate(([start, end]) => clipcropEngine.setLoop(start!, end!), [start, end]);

/** Plays the loop until exactly these pictures were seen, and no others. */
async function expectLoop(page: Page, first: number, end: number): Promise<void> {
  // A loop of one picture shows nothing new.
  await page.evaluate(() => (spy.shown = [{ at: 0, position: 0, number: spy.number() }]));
  const wanted = Array.from({ length: end - first }, (_, i) => first + i);
  const seen = () => page.evaluate(() => [...new Set(spy.shown.map(({ number }) => number))].sort((a, b) => a - b));
  // This machine may leave out a few in one round.
  await expect.poll(seen, { timeout: 20_000 }).toEqual(wanted);
  await page.waitForTimeout(300);
  expect(await seen()).toEqual(wanted);
}

/** The numbers of the pictures that are shown while it plays. */
async function watch(page: Page, milliseconds: number): Promise<number[]> {
  await page.evaluate(() => (spy.shown = []));
  await page.waitForTimeout(milliseconds);
  return page.evaluate(() => spy.shown.map(({ number }) => number));
}

for (const name of ['plain.mp4', 'plain.mkv', 'plain.ts', 'starts-at-20.mkv']) {
  test(`seeks and steps to exact pictures in ${name}`, async ({ page }) => {
    // Some of these begin with the silence that the AAC encoder added, as in ffprobe.
    const { firstFrame } = await open(page, clip(name));
    expect(firstFrame).toBeLessThan(0.022);
    const time = (number: number) => firstFrame + number * FRAME;
    await pauseAt(page, time(30));
    await expectPicture(page, 30, time(30));
    for (const [forward, number] of [[true, 31], [false, 30], [false, 29], [true, 30]] as const) {
      await step(page, forward);
      await expectPicture(page, number, time(number));
    }
    // Every picture around a keyframe, and between B-frames.
    for (let number = 40; number < 52; number++) {
      await pauseAt(page, time(number));
      await expectPicture(page, number, time(number));
    }
    for (const number of [119, 0, 77]) {
      await pauseAt(page, time(number));
      await expectPicture(page, number, time(number));
    }
  });
}

test('waits for a seek and a step right after loading', async ({ page }) => {
  await open(page, clip('plain.mp4'));
  for (let i = 0; i < 10; i++) {
    await page.evaluate(() => {
      clipcropEngine.load('1/plain.mp4');
      clipcropEngine.setPaused(true);
      clipcropEngine.seek(1, true);
      clipcropEngine.step(true, false);
    });
    await expectPicture(page, 31, 31 * FRAME);
  }
});

test('shows the first picture from the target on', async ({ page }) => {
  for (const [name, fps] of [['fast120.mp4', 120], ['fast240.mp4', 240]] as const) {
    await open(page, clip(name));
    for (const [part, pictures] of [[0, 0], [0.3, 0], [0.5, 1], [0.9, 1]] as const) {
      await pauseAt(page, 1 + part / fps);
      await expectPicture(page, fps + pictures, 1 + pictures / fps);
    }
    await step(page, true);
    await expectPicture(page, fps + 2, 1 + 2 / fps);
  }
});

test('steps out of the selection and plays inside it again', async ({ page }) => {
  for (const name of ['plain.mp4', 'silent.mp4']) {
    await open(page, clip(name));
    await setLoop(page, 0.5, 1);
    await pauseAt(page, 1 - 2 * FRAME);
    await expectPicture(page, 28, 28 * FRAME);
    for (const number of [29, 30, 31]) {
      await step(page, true);
      await expectPicture(page, number, number * FRAME);
    }
    await pauseAt(page, 1.5);
    await expectPicture(page, 45, 1.5);
    await step(page, true);
    await expectPicture(page, 46, 46 * FRAME);
    // From outside, it starts at the beginning of the selection.
    await act(page, (engine) => engine.setPaused(false));
    await settled(page);
    await expectLoop(page, 15, 30);
  }
});

test('stays on the last and the first picture', async ({ page }) => {
  await open(page, clip('plain.mp4'));
  await pauseAt(page, 117 * FRAME);
  await expectPicture(page, 117, 117 * FRAME);
  for (const number of [118, 119, 119, 119]) {
    await step(page, true);
    await expectPicture(page, number, number * FRAME);
  }
  for (const number of [118, 117, 116]) {
    await step(page, false);
    await expectPicture(page, number, number * FRAME);
  }
  await pauseAt(page, FRAME);
  for (const number of [0, 0]) {
    await step(page, false);
    await expectPicture(page, number, number * FRAME);
  }
  await step(page, true);
  await expectPicture(page, 1, FRAME);

  await open(page, clip('one.mp4'));
  await pauseAt(page, 0);
  for (const forward of [false, true, true, false]) {
    await step(page, forward);
    await expectPicture(page, 0, 0);
  }
});

test('counts every key press, but not a held key', async ({ page }) => {
  await open(page, clip('slow.mp4'));
  await pauseAt(page, 3);
  await page.evaluate(() => {
    for (let i = 0; i < 6; i++) clipcropEngine.step(false, false);
    clipcropEngine.step(true, false);
  });
  await expectPicture(page, 175, 175 / 60);
  await page.evaluate(() => {
    for (let i = 0; i < 20; i++) clipcropEngine.step(false, i > 0);
  });
  await expectPicture(page, 174, 174 / 60);
});

test('steps from where a seek ends', async ({ page }) => {
  await open(page, clip('slow.mp4'));
  await setLoop(page, 1, 3);
  await page.evaluate(() => clipcropEngine.setPaused(true));
  for (const forward of [true, false]) {
    for (const delay of [0, 30, 100, 200, 300]) {
      // As when the playhead is dragged and released.
      for (const time of [2, 2.5, 3, 3.4]) {
        await page.evaluate((time) => clipcropEngine.seek(time, false), time);
        await page.waitForTimeout(20);
      }
      await page.evaluate(() => clipcropEngine.seek(3.5, true));
      await page.waitForTimeout(delay);
      await step(page, forward);
      const number = forward ? 211 : 209;
      await expectPicture(page, number, number / 60);
    }
  }
});

test('reports the target until a seek is done', async ({ page }) => {
  await open(page, clip('slow.mp4'));
  const positions = await page.evaluate(async () => {
    const engine = clipcropEngine;
    engine.setPaused(true);
    engine.seek(0.5, false);
    engine.seek(1.2, false);
    engine.seek(3.2, true);
    const positions = [];
    while (!engine.player.isSettled) {
      positions.push(engine.position());
      await new Promise(requestAnimationFrame);
    }
    return positions;
  });
  expect(new Set(positions)).toEqual(new Set([3.2]));
  await expectPicture(page, 192, 3.2);
});

test('shows keyframes while the playhead is dragged', async ({ page }) => {
  await open(page, clip('plain.mp4'));
  await page.evaluate(() => clipcropEngine.setPaused(true));
  for (const [time, number] of [[1.4, 0], [1.5, 45], [2.9, 45], [3.3, 90]] as const) {
    await page.evaluate((time) => clipcropEngine.seek(time, false), time);
    await expectPicture(page, number, number * FRAME);
  }
  // Every one is seen, and the last one wins.
  await page.evaluate(() => {
    spy.shown = [];
    for (const time of [0.2, 1.6, 3.4, 1.7, 2]) clipcropEngine.seek(time, false);
  });
  await expectPicture(page, 45, 1.5);
  expect(await page.evaluate(() => spy.shown.map(({ number }) => number))).toEqual([0, 45]);
});

test('a later seek replaces a step', async ({ page }) => {
  await open(page, clip('two.mp4'));
  await pauseAt(page, 1);
  await expectPicture(page, 2, 1);
  for (const time of [3, 5]) {
    await step(page, true);
    await pauseAt(page, time);
    await expectPicture(page, time * 2, time);
  }
  // Also when it was playing. The step pauses all the same.
  await page.evaluate(() => {
    clipcropEngine.setPaused(false);
    clipcropEngine.seek(4, true);
    clipcropEngine.step(true, false);
    clipcropEngine.seek(2, true);
  });
  await expectPicture(page, 4, 2);
});

test('plays on after a step if asked to', async ({ page }) => {
  await open(page, clip('plain.mp4'));
  await pauseAt(page, 1);
  await page.evaluate(() => {
    clipcropEngine.step(true, false);
    clipcropEngine.setPaused(false);
  });
  // Firefox needs more than half a second to start the sound.
  const shown = await watch(page, 1500);
  expect(shown[0]).toBeLessThan(34);
  expect(shown.at(-1)).toBeGreaterThan(40);
});

test('shows every picture of an uneven clip', async ({ page }) => {
  await open(page, clip('uneven.mp4'));
  await setLoop(page, 4.2, 4.8);
  await pauseAt(page, 4.65);
  await expectPicture(page, 279, 4.65);
  for (let number = 280; number <= 290; number++) {
    await step(page, true);
    await expectPicture(page, number, number / 60);
  }
  await step(page, true);
  await expectPicture(page, 300, 5);
  // The last picture is short.
  await pauseAt(page, 7);
  await expectPicture(page, 420, 7);
  for (const time of [6, 5]) {
    await step(page, false);
    await expectPicture(page, time * 60, time);
  }
});

test('leaves a picture that stays past the end of the selection', async ({ page }) => {
  for (const name of ['uneven.mp4', 'uneven-silent.mp4']) {
    await open(page, clip(name));
    await setLoop(page, 4.2, 5.8);
    // The picture stays from 5 s to 6 s.
    for (const delay of [100, 300]) {
      await page.evaluate(() => {
        clipcropEngine.seek(5, true);
        clipcropEngine.setPaused(false);
      });
      await settled(page);
      await page.waitForTimeout(delay);
      await page.evaluate(() => clipcropEngine.setPaused(true));
      await expectPicture(page, 300, 5);
      await step(page, true);
      await expectPicture(page, 360, 6);
    }
    for (const time of [5, 5.3]) {
      await pauseAt(page, time);
      await expectPicture(page, 300, 5);
      await step(page, true);
      await expectPicture(page, 360, 6);
    }
    // Outside of the selection, the next picture is the nearest one.
    await setLoop(page, 0, 8);
    await pauseAt(page, 5.3);
    await expectPicture(page, 360, 6);
  }
});

test('finds the last selected picture just before the end', async ({ page }) => {
  await open(page, clip('silent.mkv'));
  await setLoop(page, 1, 2.0333);
  await pauseAt(page, 2.02);
  await expectPicture(page, 60, 2);
});

for (const name of ['long-sound.mp4', 'long-sound.mkv']) {
  test(`steps back from the sound after the last picture of ${name}`, async ({ page }) => {
    const info = await open(page, clip(name));
    expect(info.duration).toBeGreaterThan(4.48);
    await pauseAt(page, 97 / 25);
    for (let i = 0; i < 4; i++) await step(page, true);
    await expectPicture(page, 99, 99 / 25);
    for (const number of [98, 97, 96]) {
      await step(page, false);
      await expectPicture(page, number, number / 25);
    }
    await pauseAt(page, 4.3);
    await expectPicture(page, 99, 99 / 25);
    await step(page, false);
    await expectPicture(page, 98, 98 / 25);
  });
}

test('keeps time in files that start late', async ({ page }) => {
  const info = await open(page, clip('late-by-20ms.mkv'));
  expect(info.firstFrame).toBeCloseTo(0.02, 3);
  await pauseAt(page, 2.02);
  await expectPicture(page, 60, 2.02);
  await step(page, true);
  await expectPicture(page, 61, 2.053);
  // The sound starts 1 s before the first picture, and plays.
  const late = await open(page, clip('late.mp4'));
  expect(late.firstFrame).toBeCloseTo(1, 2);
  // Firefox can need half a second to start it.
  await page.waitForFunction(() => clipcropEngine.position() > 0);
  await page.waitForTimeout(400);
  const position = await page.evaluate(() => clipcropEngine.position());
  expect(position).toBeGreaterThan(0.2);
  expect(position).toBeLessThan(0.9);
  await pauseAt(page, 0);
  await expectPicture(page, 0, 1);
});

test('hides pictures before the start', async ({ page }) => {
  const info = await open(page, clip('cut.mp4'));
  expect(info.firstFrame).toBeLessThan(0.034);
  await pauseAt(page, 0);
  const { number, position } = await settled(page);
  expect(number).toBe(6);
  await step(page, false);
  await expectPicture(page, 6, position);
});

test('loops through exactly the selected pictures', async ({ page }) => {
  await open(page, clip('ntsc.mp4'));
  const frame = 1001 / 30000;
  for (const [first, end] of [[0, 45], [1, 2], [50, 73], [99, 101], [60, 63]] as const) {
    await setLoop(page, first * frame, end * frame);
    await page.evaluate((time) => {
      clipcropEngine.seek(time, true);
      clipcropEngine.setPaused(false);
    }, first * frame);
    await settled(page);
    await expectLoop(page, first, end);
    // The interface takes the ends of the selection from the reported position.
    const wrong = await page.evaluate(
      (frame) => spy.shown.filter(({ at, number, position }) => at > 0 && Math.abs(position - number * frame) > 0.001),
      frame,
    );
    expect(wrong).toEqual([]);
  }
});

test('begins every round with its first picture, however late that comes', async ({ page }) => {
  await open(page, clip('two.mp4'));
  // The pictures are at 1, 1.5 and 2 s.
  await page.evaluate(() => {
    clipcropEngine.setLoop(0.6, 2.4);
    clipcropEngine.seek(0.6, true);
  });
  await settled(page);
  await page.evaluate(() => (spy.shown = []));
  await page.waitForFunction(() => spy.shown.filter(({ number }) => number === 3).length === 3, null, { timeout: 15_000 });
  const shown = await page.evaluate(() => spy.shown);
  const lasted = shown.slice(1).map(({ at }, index) => ({ number: shown[index]!.number, time: (at - shown[index]!.at) / 1000 }));
  const firsts = lasted.filter(({ number }) => number === 2);
  expect(firsts.length).toBeGreaterThanOrEqual(2);
  for (const { time } of firsts) expect(Math.abs(time - 0.9)).toBeLessThan(0.15);
});

test('steps right after a loop began again', async ({ page }) => {
  await open(page, clip('slow.mp4'));
  await setLoop(page, 3, 3.1);
  for (const forward of [true, false, true, false]) {
    await page.evaluate(() => {
      clipcropEngine.seek(3, true);
      clipcropEngine.setPaused(false);
    });
    await settled(page);
    const number = await page.evaluate(async (forward) => {
      let last = 0;
      for (;;) {
        await new Promise(requestAnimationFrame);
        const position = clipcropEngine.position();
        if (position < last) {
          // The first picture may still be on its way.
          clipcropEngine.step(forward, false);
          return Math.round(position * 60);
        }
        last = position;
      }
    }, forward);
    const wanted = number + (forward ? 1 : -1);
    await expectPicture(page, wanted, wanted / 60);
  }
});

test('goes on playing in short clips', async ({ page }) => {
  await open(page, clip('half.mp4'));
  const shown = await watch(page, 2500);
  const rounds = shown.filter((number, index) => index > 0 && number < shown[index - 1]!).length;
  expect(rounds).toBeGreaterThanOrEqual(4);
  expect(rounds).toBeLessThanOrEqual(5);
  expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(false);
});

test('changes the selection without a break', async ({ page }) => {
  await open(page, clip('plain.mp4'));
  await page.waitForTimeout(700);
  await page.evaluate(() => (spy.shown = []));
  await setLoop(page, 0.5, 3.9);
  await page.waitForTimeout(500);
  const shown = await page.evaluate(() => spy.shown);
  for (const [index, { at, number }] of shown.entries()) {
    if (index === 0) continue;
    expect(number).toBeGreaterThan(shown[index - 1]!.number);
    expect(at - shown[index - 1]!.at).toBeLessThan(150);
  }
  expect(shown.length).toBeGreaterThan(8);
});

test('keeps the picture while the page is hidden', async ({ page }) => {
  await open(page, clip('plain.mp4'));
  const hide = (isHidden: boolean) =>
    page.evaluate((isHidden) => {
      Object.defineProperty(document, 'hidden', { value: isHidden, configurable: true });
      document.dispatchEvent(new Event('visibilitychange'));
    }, isHidden);
  await page.waitForFunction(() => spy.shown.length > 10);
  await hide(true);
  const before = await page.evaluate(() => spy.number());
  expect(await watch(page, 500)).toEqual([]);
  await page.evaluate(() => (spy.shown = []));
  await hide(false);
  await page.waitForFunction(() => spy.shown.length > 8);
  expect((await page.evaluate(() => spy.shown[0]!.number)) - before).toBeLessThan(5);
});
