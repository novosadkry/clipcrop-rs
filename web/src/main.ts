// Starts the app: the interface is Rust compiled to WebAssembly, and `Engine` does for
// it what only JavaScript can.
import { Engine } from './engine.ts';
import { keepOffline } from './update.ts';
import start from './wasm/clipcrop.js';

const canvas = document.getElementById('clipcrop') as HTMLCanvasElement;
const message = document.getElementById('message')!;

let engine: Engine | null = null;

/** Covers the interface with a message. Only a new start of the page removes it. */
function stop(text: string): void {
  engine?.player.close();
  message.textContent = text;
  message.classList.add('stopped');
}

async function run(): Promise<void> {
  if (!('VideoDecoder' in globalThis)) {
    return stop(
      'ClipCrop needs a browser that can decode videos, such as a current Chrome, Edge or Firefox. ' +
        'On Android, Firefox cannot do that. On an iPhone or iPad, update the system.',
    );
  }
  // Not on the real canvas, which would then have to keep these settings.
  if (!document.createElement('canvas').getContext('webgl2')) {
    return stop('ClipCrop needs WebGL 2. Turn on graphics acceleration in the settings of your browser.');
  }
  engine = new Engine(canvas);
  Object.assign(globalThis, { clipcropEngine: Object.assign(engine, { stop }) });
  canvas.addEventListener('webglcontextlost', () => {
    stop('The graphics driver was restarted. Reload the page to go on.');
  });
  // Keys belong to the canvas, or Ctrl+O would open the browser's own dialog. Giving
  // up the focus with the window tells egui to forget which keys are held.
  addEventListener('blur', () => canvas.blur());
  addEventListener('focus', () => canvas.focus({ preventScroll: true }));
  document.getElementById('update')!.addEventListener('click', () => canvas.focus({ preventScroll: true }));
  await start();
  // A failed start has already written its reason there.
  if (!message.classList.contains('stopped')) message.textContent = '';
}

run()
  .catch((error: unknown) => {
    stop(`ClipCrop could not start: ${error instanceof Error ? error.message : String(error)}`);
  })
  .then(() => {
    // Not during development, where the files change all the time. Also after a failed start,
    // because a new version may have the remedy. Without storage for it, as in some private
    // windows, the app still works.
    if (import.meta.env.PROD) keepOffline(() => engine?.exporter.isRunning ?? false).catch(console.warn);
  });
