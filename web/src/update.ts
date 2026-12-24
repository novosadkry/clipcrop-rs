// Stores the app for use without a network, and offers a new version when there is one.

/**
 * Removes service workers that answer for our files in `assets` in place of `sw.js`. Only a
 * bad version could have left one, and new versions would not replace it.
 */
async function removeOthers(own: string): Promise<void> {
  const assets = new URL('assets/', own).href;
  for (const other of await navigator.serviceWorker.getRegistrations()) {
    const isInside = other.scope.startsWith(own) && other.scope !== own;
    // Something else may live in another folder.
    if (isInside && (assets.startsWith(other.scope) || other.scope.startsWith(assets))) await other.unregister();
  }
}

/** `isBusy` tells whether a restart would destroy an export. */
export async function keepOffline(isBusy: () => boolean): Promise<void> {
  const bar = document.getElementById('update')!;
  const text = bar.querySelector('span')!;
  const button = bar.querySelector('button')!;
  const registration = await navigator.serviceWorker.register('./sw.js', { updateViaCache: 'none' });
  await removeOthers(registration.scope);

  const offer = () => {
    // The first version waits for a moment too.
    if (registration.waiting && registration.active) bar.hidden = false;
  };
  offer();
  registration.addEventListener('updatefound', () => {
    registration.installing?.addEventListener('statechange', offer);
  });

  button.addEventListener('click', async () => {
    if (isBusy()) {
      text.textContent = 'An export is running. Restart when it is finished.';
      return;
    }
    const { waiting } = registration;
    // Another tab was faster.
    if (!waiting) return location.reload();
    navigator.serviceWorker.addEventListener('controllerchange', () => location.reload());
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = ({ data: isRestarting }) => {
      if (!isRestarting) text.textContent = 'Close the other tabs of ClipCrop first, then restart.';
    };
    waiting.postMessage('restart', [port2]);
  });
}
