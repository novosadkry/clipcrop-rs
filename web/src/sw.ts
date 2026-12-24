// Keeps the app in the browser, so that it also starts without a network. A new version
// waits until the page asks for it or all pages are closed.

// `offline.mjs` writes these two into the built file.
declare const VERSION: string;
/** Every file of the app with the hash of what is in it. */
declare const FILES: [string, string][];

/** All sites of one GitHub account share the caches, so every name begins with ours. */
const PREFIX = 'clipcrop-';
const CACHE = PREFIX + VERSION;

const scope = self as unknown as ServiceWorkerScope;

scope.addEventListener('install', (event) => event.waitUntil(store()));
scope.addEventListener('activate', (event) => event.waitUntil(takeOver()));
scope.addEventListener('message', (event) => event.waitUntil(restart(event.ports[0]!)));
scope.addEventListener('fetch', (event) => {
  const { request } = event;
  if (request.method === 'GET' && request.url.startsWith(scope.registration.scope)) event.respondWith(answer(request));
});

async function store(): Promise<void> {
  const cache = await caches.open(CACHE);
  // Not from the browser's own cache, which can still have the version before. While a
  // version is being published, the server can have it too. Then the hash is wrong, this
  // fails, and the browser tries again later.
  await cache.addAll(FILES.map(([file, integrity]) => new Request(file, { cache: 'reload', integrity })));
}

async function takeOver(): Promise<void> {
  const old = (await caches.keys()).filter((name) => name.startsWith(PREFIX) && name !== CACHE);
  await Promise.all(old.map((name) => caches.delete(name)));
  // Also a page that was opened before the first version was stored.
  await scope.clients.claim();
}

async function answer(request: Request): Promise<Response> {
  return (await caches.match(request, { cacheName: CACHE, ignoreSearch: true })) ?? fetch(request);
}

/** Replaces the running version, unless other pages still need it. Answers whether it did. */
async function restart(port: MessagePort): Promise<void> {
  const pages = await scope.clients.matchAll({ includeUncontrolled: true });
  const isAlone = pages.filter(({ url }) => url.startsWith(scope.registration.scope)).length < 2;
  if (isAlone) await scope.skipWaiting();
  port.postMessage(isAlone);
}

export {};
