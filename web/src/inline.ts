// Firefox can lock up for good when a worker starts another one. Measured with nothing else
// going on: in version 162 once in 2 to 60 starts, and in 164 once in 1000 to 4000. The
// libraries do that to join pictures with their transparency, and to encode AAC. So in
// Firefox their scripts run in the same thread. Import this before the libraries are used.

/** Does the work of a `Worker` in this thread, as far as the libraries need it. */
class InlineWorker extends EventTarget {
  readonly #inside = Object.assign(new EventTarget(), {
    location,
    postMessage: (data: { frame?: VideoFrame }) => {
      if (this.#isOver) data.frame?.close();
      else this.dispatchEvent(new MessageEvent('message', { data }));
    },
  });
  readonly #started: Promise<void>;
  #isOver = false;

  constructor(url: string | URL) {
    super();
    this.#started = this.#start(url);
    this.#started.catch((error: unknown) => {
      if (!this.#isOver) this.dispatchEvent(new ErrorEvent('error', { message: String(error) }));
    });
  }

  async #start(url: string | URL): Promise<void> {
    const code = await (await fetch(url)).text();
    new Function('self', code)(this.#inside);
  }

  postMessage(data: unknown): void {
    const send = () => this.#inside.dispatchEvent(new MessageEvent('message', { data }));
    // A failed start was already reported.
    this.#started.then(send, () => {});
  }

  terminate(): void {
    this.#isOver = true;
  }
}

if (navigator.userAgent.includes('Firefox')) globalThis.Worker = InlineWorker as unknown as typeof Worker;
