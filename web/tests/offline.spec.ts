// Installation, use without a network, and new versions. The site is in a subfolder, as on
// GitHub Pages.
import { execFileSync } from 'node:child_process';
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { chromium, expect, test as base, type Page } from '@playwright/test';
import { POLICY } from '../src/policy.ts';
import { SMALL, start, watchEngine } from './app.ts';
import { clip } from './clips.ts';
import { convert, load, numbers, save } from './exports.ts';

const WEB = fileURLToPath(new URL('..', import.meta.url));
const TYPES: Record<string, string> = {
  html: 'text/html; charset=utf-8', js: 'text/javascript', wasm: 'application/wasm', svg: 'image/svg+xml', webmanifest: 'application/manifest+json',
};

interface Site {
  address: string;
  /** Which folder the server takes a file from. `null` stands for no network. */
  choose: (path: string) => string | null;
  /** Makes a copy of the site that differs in the page. Returns its folder. */
  build(name: string): string;
}

const test = base.extend<{ site: Site }>({
  site: async ({}, use) => {
    const root = mkdtempSync(`${tmpdir()}/clipcrop-`);
    const site: Site = {
      address: '',
      choose: () => `${root}/a`,
      build(name) {
        const folder = `${root}/${name}`;
        cpSync(`${WEB}/dist`, folder, { recursive: true });
        const page = readFileSync(`${folder}/index.html`, 'utf8').replace('<head>', `<head><meta name="version" content="${name}">`);
        writeFileSync(`${folder}/index.html`, page);
        execFileSync('node', [`${WEB}/offline.mjs`, folder]);
        return folder;
      },
    };
    site.build('a');
    const server = createServer((request: { url: string; socket: { destroy(): void } }, response: any) => {
      const path = new URL(request.url, 'http://localhost').pathname.replace('/clipcrop-rs/', '') || 'index.html';
      const folder = site.choose(path);
      if (!folder) return request.socket.destroy();
      try {
        const bytes = readFileSync(`${folder}/${path}`);
        // As GitHub Pages does it.
        response.setHeader('cache-control', 'max-age=600');
        response.setHeader('content-type', TYPES[path.split('.').at(-1)!] ?? 'application/octet-stream');
        response.end(bytes);
      } catch {
        response.writeHead(404).end();
      }
    });
    await new Promise<void>((resolve) => server.listen(0, resolve));
    site.address = `http://localhost:${server.address().port}/clipcrop-rs/`;
    await use(site);
    server.closeAllConnections();
    server.close();
    rmSync(root, { recursive: true });
  },
});

test.use({ viewport: SMALL, serviceWorkers: 'allow' });

const version = (page: Page) => page.evaluate(() => document.querySelector<HTMLMetaElement>('[name=version]')!.content);
const bar = (page: Page) => page.locator('#update');
/** Waits until the app is stored completely. */
const settle = (page: Page) => page.evaluate(async () => void (await navigator.serviceWorker.ready));

/** Starts the app with another version on the server. */
async function publish(page: Page, site: Site): Promise<void> {
  const next = site.build('b');
  site.choose = () => next;
  await page.reload();
  await watchEngine(page);
  await expect(bar(page)).toBeVisible();
  expect(await version(page)).toBe('a');
}

test('starts and exports without a network', async ({ page, site }) => {
  await start(page, site.address);
  await settle(page);
  site.choose = () => null;
  await load(page, clip('plain.mp4'), site.address);
  // Also the encoder that is only loaded if a browser has none.
  expect((await numbers(await save(page, {}, 'offline.mp4'))).length).toBe(120);
  await page.goto(`${site.address}licenses.html`);
  await expect(page.locator('h1')).toHaveText('Licenses of ClipCrop');
  await page.getByRole('link', { name: 'Licenses', exact: true }).click();
  await expect(page.locator('h1')).toContainText('Rust Standard Library');
});

test('sends no request to another site', async ({ page, context, site }) => {
  const others: string[] = [];
  context.on('request', (request) => {
    if (!/^(blob|data):/.test(request.url()) && !request.url().startsWith(site.address)) others.push(request.url());
  });
  await load(page, clip('plain.mp4'), site.address);
  await settle(page);
  await save(page, { end: 1 }, 'alone.mp4');
  expect(others).toEqual([]);
});

test('changes to a new version with one restart', async ({ page, site }) => {
  await start(page, site.address);
  await settle(page);
  // Another site of the same account.
  await page.evaluate(async () => void (await caches.open('another-app')));
  await publish(page, site);
  await Promise.all([page.waitForEvent('load'), bar(page).getByRole('button').click()]);
  await watchEngine(page);
  expect(await version(page)).toBe('b');
  await expect(bar(page)).toBeHidden();
  const names = () => page.evaluate(() => caches.keys());
  await expect.poll(async () => (await names()).length).toBe(2);
  expect(await names()).toContain('another-app');
});

test('offers a new version if the old one cannot start', async ({ page, site }) => {
  await page.addInitScript(() => {
    const { getContext } = HTMLCanvasElement.prototype;
    HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, ...options: any[]) {
      const isBroken = this.id === 'clipcrop' && document.querySelector<HTMLMetaElement>('[name=version]')!.content === 'a';
      return isBroken ? null : (getContext as any).apply(this, options);
    };
  });
  await page.goto(site.address);
  await expect(page.locator('#message.stopped')).toBeVisible();
  await settle(page);
  const next = site.build('b');
  site.choose = () => next;
  await page.reload();
  await bar(page).getByRole('button').click();
  await page.waitForFunction(() => globalThis.clipcropEngine?.hasScreen());
  expect(await version(page)).toBe('b');
  await expect(page.locator('#message.stopped')).toBeHidden();
});

test('changes to a new version when all pages were closed', async ({ page, context, site }) => {
  await start(page, site.address);
  await settle(page);
  await publish(page, site);
  await page.close();
  const next = await context.newPage();
  await expect(async () => {
    await start(next, site.address);
    expect(await version(next)).toBe('b');
  }).toPass();
});

test('does not restart during an export', async ({ page, site }) => {
  await start(page, site.address);
  await settle(page);
  await publish(page, site);
  await load(page, clip('slow.mp4'), site.address);
  await expect(bar(page)).toBeVisible();
  const exporting = convert(page, {});
  await page.waitForFunction(() => JSON.parse(clipcropEngine.exportProgress()).frames > 0);
  await bar(page).getByRole('button').click();
  await expect(bar(page)).toContainText('An export is running');
  // Shortcuts still work.
  expect(await page.evaluate(() => document.activeElement!.id)).toBe('clipcrop');
  expect((await exporting)!.bytes).toBeGreaterThan(10_000);
  expect(await version(page)).toBe('a');
});

test('does not restart while another tab is open', async ({ page, context, site }) => {
  await start(page, site.address);
  await settle(page);
  const other = await context.newPage();
  await start(other, site.address);
  await publish(page, site);
  await bar(page).getByRole('button').click();
  await expect(bar(page)).toContainText('Close the other tabs');
  expect([await version(page), await version(other)]).toEqual(['a', 'a']);
  await other.close();
  await Promise.all([page.waitForEvent('load'), bar(page).getByRole('button').click()]);
  await watchEngine(page);
  expect(await version(page)).toBe('b');
});

test('never keeps half of a new version', async ({ page, site }) => {
  await start(page, site.address);
  await settle(page);
  const [old, next] = [site.choose(''), site.build('b')];
  // The server has only a part of it so far.
  site.choose = (path) => (path === 'sw.js' ? next : old);
  await page.reload();
  await watchEngine(page);
  await page.waitForTimeout(1500);
  await expect(bar(page)).toBeHidden();
  site.choose = () => next;
  await page.reload();
  await expect(bar(page)).toBeVisible();
});

test('does not use a stored file that somebody changed', async ({ page, site }) => {
  await start(page, site.address);
  await settle(page);
  // As a script of another site on the same origin could do it. Returns how many it changed.
  const change = () =>
    page.evaluate(async () => {
      const names = (await caches.keys()).filter((name) => name.startsWith('clipcrop-'));
      for (const name of names) {
        const cache = await caches.open(name);
        const text = (await (await cache.match('./'))!.text()).replace(/(name="version" content=)"."/, '$1"changed"');
        await cache.put('./', new Response(text, { headers: { 'content-type': 'text/html' } }));
        if (!text.includes('changed')) throw new Error('Nothing to change.');
      }
      return names.length;
    });
  expect(await change()).toBe(1);
  await page.reload();
  await watchEngine(page);
  expect(await version(page)).toBe('a');
  // Also not in a new version that waits.
  const next = site.build('b');
  site.choose = () => next;
  await page.reload();
  await watchEngine(page);
  await expect(bar(page)).toBeVisible();
  expect(await change()).toBe(2);
  await Promise.all([page.waitForEvent('load'), bar(page).getByRole('button').click()]);
  await watchEngine(page);
  expect(await version(page)).toBe('b');
  await expect.poll(change).toBe(1);
});

test('lets no code send something to another site from the second start on', async ({ page, site }) => {
  await start(page, site.address);
  await settle(page);
  const response = await page.reload();
  expect(response!.headers()['content-security-policy']).toBe(POLICY);
  // The worker has the video. A server with another port is another site.
  const other = createServer((_request: unknown, response: any) => {
    response.setHeader('access-control-allow-origin', '*');
    response.end('reached');
  });
  await new Promise<void>((resolve) => other.listen(0, resolve));
  const address = `http://localhost:${other.address().port}/`;
  try {
    const attempts = await page.evaluate(async (address) => {
      const send = (address: string) => fetch(address).then((response) => response.text(), () => 'refused');
      const code = `onmessage = async ({ data }) => postMessage(await (${send})(data))`;
      const worker = new Worker(URL.createObjectURL(new Blob([code])));
      const fromWorker = new Promise((resolve) => (worker.onmessage = ({ data }) => resolve(data)));
      worker.postMessage(address);
      return [await send(address), await fromWorker];
    }, address);
    expect(attempts).toEqual(['refused', 'refused']);
  } finally {
    other.closeAllConnections();
    other.close();
  }
});

test('removes a service worker that a bad version left', async ({ page, site }) => {
  await start(page, site.address);
  await settle(page);
  const scopes = () =>
    page.evaluate(async () => {
      const all = await navigator.serviceWorker.getRegistrations();
      return all.map(({ scope }) => new URL(scope).pathname).sort();
    });
  await page.evaluate(async () => {
    // The last one is for something else in a folder of its own.
    for (const scope of ['./assets/', './a', './other/']) await navigator.serviceWorker.register('./sw.js', { scope });
  });
  expect((await scopes()).length).toBe(4);
  await page.reload();
  await expect.poll(scopes).toEqual(['/clipcrop-rs/', '/clipcrop-rs/other/']);
});

test('can be installed', async ({ browserName, site }) => {
  test.skip(browserName !== 'chromium', 'Only Chromium installs it.');
  // The smaller browser of the other tests finds no fault in anything.
  const profile = mkdtempSync(`${tmpdir()}/clipcrop-`);
  const context = await chromium.launchPersistentContext(profile, { channel: 'chromium' });
  try {
    const page = await context.newPage();
    await start(page, site.address);
    await settle(page);
    const session = await context.newCDPSession(page);
    expect((await session.send('Page.getAppManifest')).errors).toEqual([]);
    const errors = async () => (await session.send('Page.getInstallabilityErrors')).installabilityErrors;
    expect(await errors()).toEqual([]);
    await page.evaluate(() => document.querySelector('[rel=manifest]')!.remove());
    // Chromium notices that a moment later.
    await expect.poll(errors).not.toEqual([]);
  } finally {
    await context.close();
    rmSync(profile, { recursive: true });
  }
});

test('links to the licenses', async ({ page, site }) => {
  await start(page, site.address);
  const popup = page.waitForEvent('popup');
  await page.mouse.click(SMALL.width / 2, SMALL.height - 20);
  await expect(await popup).toHaveURL(`${site.address}licenses.html`);
});

test('opens a file from Explorer', async ({ page, site }) => {
  await page.addInitScript((data) => {
    const getFile = async () => new File([Uint8Array.from(atob(data), (letter) => letter.charCodeAt(0))], 'silent.mp4');
    Object.defineProperty(window, 'launchQueue', {
      value: { setConsumer: (consumer: (params: unknown) => void) => consumer({ files: [{ getFile }] }) },
    });
  }, readFileSync(clip('silent.mp4')).toString('base64'));
  await start(page, site.address);
  await expect(page).toHaveTitle('silent.mp4 - ClipCrop');
});

test('says so if a file from Explorer is gone', async ({ page, site }) => {
  await page.addInitScript(() => {
    const getFile = () => Promise.reject(new DOMException('Gone.', 'NotFoundError'));
    Object.defineProperty(window, 'launchQueue', {
      value: { setConsumer: (consumer: (params: unknown) => void) => void setTimeout(() => consumer({ files: [{ getFile }] }), 1000) },
    });
  });
  await start(page, site.address);
  await expect.poll(() => page.evaluate(() => spy.errors)).toEqual([expect.stringMatching(/cannot be read/)]);
});
