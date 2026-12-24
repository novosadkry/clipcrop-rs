// What TypeScript knows only for workers, or not yet.

interface FileSystemFileHandle {
  createSyncAccessHandle(): Promise<FileSystemSyncAccessHandle>;
}

interface FileSystemSyncAccessHandle {
  write(data: ArrayBufferView<ArrayBuffer>, options: { at: number }): number;
  truncate(size: number): void;
  getSize(): number;
  close(): void;
}

interface VideoFrameBufferInit {
  transfer?: ArrayBuffer[];
}

interface ServiceWorkerEvent extends MessageEvent {
  readonly request: Request;
  respondWith(response: Promise<Response>): void;
  waitUntil(work: Promise<void>): void;
}

interface ServiceWorkerScope {
  readonly registration: ServiceWorkerRegistration;
  readonly clients: {
    claim(): Promise<void>;
    matchAll(options: { includeUncontrolled: boolean }): Promise<{ url: string }[]>;
  };
  skipWaiting(): Promise<void>;
  addEventListener(type: string, listener: (event: ServiceWorkerEvent) => void): void;
}

/** Files that were opened with the installed app. Only Chromium has it. */
interface Window {
  launchQueue?: { setConsumer(consumer: (params: { files: FileSystemFileHandle[] }) => void): void };
}

/** What the page plays. Only Safari has it. */
interface Navigator {
  audioSession?: { type: 'auto' | 'playback' };
}
