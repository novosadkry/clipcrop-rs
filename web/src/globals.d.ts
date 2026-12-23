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
