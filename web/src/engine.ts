// What the Rust code calls. `src/web/bridge.rs` declares the same functions.
import { Exporter } from './exporter.ts';
import { Media } from './media.ts';
import type { Info, Order } from './messages.ts';
import { Player } from './player.ts';
import { Screen } from './screen.ts';

/** File types for the file dialog. Windows does not know all of them as videos. */
const TYPES = 'video/*,.mp4,.m4v,.mov,.mkv,.webm,.ts,.mts,.m2ts';

export class Engine {
  readonly player: Player;
  readonly exporter = new Exporter(() => this.#wake());
  readonly #canvas: HTMLCanvasElement;
  readonly #media: Media;
  readonly #screen = new Screen();
  /** Files by the path that Rust knows. The folder is a number, so that it is unique. */
  readonly #files = new Map<string, File>();
  readonly #infos = new Map<string, Info>();
  /** Those that were pasted or opened from Explorer. */
  #given: string[] = [];
  /** Asks egui to draw again. */
  #wake: () => void = () => {};

  constructor(canvas: HTMLCanvasElement) {
    this.#canvas = canvas;
    const wake = () => this.#wake();
    this.#media = new Media(
      () => {
        // While it plays, egui draws all the time.
        if (!this.player.isBusy) wake();
      },
      (error) => this.player.fail(error),
    );
    this.player = new Player(this.#media, this.#screen, wake);
    // egui listens to this event too, and takes it when the clipboard has no text.
    const onPaste = (event: ClipboardEvent) => {
      const files = [...(event.clipboardData?.files ?? [])];
      if (files.length === 0) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      this.#give(files);
    };
    document.addEventListener('paste', onPaste, { capture: true });
    // "Open with" in Explorer, if the app is installed.
    window.launchQueue?.setConsumer(async ({ files }) => {
      try {
        this.#give(await Promise.all(files.map((file) => file.getFile())));
      } catch {
        this.player.fail('The video cannot be read. Was it moved or deleted?');
      }
    });
  }

  start(wake: () => void): void {
    this.#wake = wake;
  }

  // Files

  addFile(file: File): string {
    const path = `${this.#files.size + 1}/${file.name}`;
    this.#files.set(path, file);
    return path;
  }

  /** Hands over files that nobody waits for. */
  #give(files: File[]): void {
    this.#given.push(...files.map((file) => this.addFile(file)));
    this.#wake();
  }

  /** Shows the browser's file dialog. */
  chooseFile(): Promise<string | undefined> {
    return new Promise((resolve) => {
      // Without a click or key the browser would show nothing and not say so.
      if (navigator.userActivation && !navigator.userActivation.isActive) return resolve(undefined);
      const input = document.createElement('input');
      input.type = 'file';
      input.accept = TYPES;
      input.onchange = () => {
        const file = input.files?.[0];
        resolve(file && this.addFile(file));
      };
      input.oncancel = () => resolve(undefined);
      input.click();
    });
  }

  /** The files that were pasted or opened from Explorer since the last call. */
  takeGiven(): string[] {
    return this.#given.splice(0);
  }

  /** Reads what the interface needs to know, as JSON. Rejects with a text. */
  async probe(path: string): Promise<string> {
    const file = this.#files.get(path);
    if (!file) throw new Error('the file is gone.');
    const info = await this.#media.probe(path, file);
    this.#infos.set(path, info);
    return JSON.stringify(info);
  }

  // Playback

  hasScreen(): boolean {
    return this.#screen.isReady;
  }

  /** Takes over the texture that is bound right now. */
  attachScreen(): void {
    this.#screen.attach(this.#canvas);
  }

  load(path: string): void {
    const info = this.#infos.get(path);
    if (info) this.player.load(path, info);
  }

  present(): boolean {
    return this.player.present();
  }

  isBusy(): boolean {
    return this.player.isBusy;
  }

  position(): number {
    return this.player.position;
  }

  isPaused(): boolean {
    return this.player.isPaused;
  }

  takeError(): string | undefined {
    return this.player.takeError();
  }

  setPaused(isPaused: boolean): void {
    this.player.setPaused(isPaused);
  }

  seek(time: number, isExact: boolean): void {
    this.player.seek(time, isExact);
  }

  setLoop(start: number, end: number): void {
    this.player.setLoop(start, end);
  }

  step(forward: boolean, isRepeat: boolean): void {
    this.player.step(forward, isRepeat);
  }

  // Exports

  tryEncoders(): Promise<string> {
    return this.exporter.tryEncoders();
  }

  /** Takes an `Order` as JSON. Returns the size and a warning as JSON, or nothing if it was cancelled. */
  async export(order: string): Promise<string | undefined> {
    const wanted = JSON.parse(order) as Order;
    const file = this.#files.get(wanted.path);
    if (!file) throw new Error('The clip is gone.');
    // Playing and drawing would take time from the export.
    this.player.setPaused(true);
    const saved = await this.exporter.export(wanted, file);
    return saved && JSON.stringify(saved);
  }

  exportProgress(): string {
    return JSON.stringify(this.exporter.progress);
  }

  cancelExport(): void {
    this.exporter.cancel();
  }

  download(name: string): void {
    this.exporter.download(name);
  }
}
