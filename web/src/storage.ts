// The browser's private storage, where an export stays until the next one. All sites of
// one GitHub account share it, so every name begins with ours.
const FOLDER = 'clipcrop-exports';
const NO_STORAGE = 'The browser gives no storage for the file. Private windows of some browsers have none, so use a normal one.';

/** A file that no other tab deletes, as long as this page is open. */
export interface Claim {
  name: string;
  file(): Promise<File>;
  /** Deletes it without a wait, because a page that closes has no time for one. */
  drop(): void;
  /** Allows others to delete it. */
  release(): void;
}

/** The folder with the exports of all tabs. */
export async function folder(): Promise<FileSystemDirectoryHandle> {
  try {
    const root = await navigator.storage.getDirectory();
    return await root.getDirectoryHandle(FOLDER, { create: true });
  } catch {
    throw new Error(NO_STORAGE);
  }
}

const lockOf = (name: string) => `${FOLDER}/${name}`;

/**
 * Reserves a name for a new file. No name is used twice, because a download can still read
 * the old file.
 */
export async function claim(): Promise<Claim> {
  const exports = await folder();
  const name = crypto.randomUUID();
  const release = await new Promise<() => void>((resolve, reject) => {
    navigator.locks
      .request(lockOf(name), () => new Promise<void>((release) => resolve(release)))
      .catch(reject);
  });
  return {
    name,
    release,
    file: async () => (await exports.getFileHandle(name)).getFile(),
    drop: () => void exports.removeEntry(name).catch(() => {}),
  };
}

/** Deletes the file of a claim, which nothing uses any more. */
export async function discard({ name, release }: Claim): Promise<void> {
  try {
    await remove(name);
  } finally {
    release();
  }
}

/** Deletes files that closed tabs left. */
export async function sweep(): Promise<void> {
  const names: string[] = [];
  for await (const name of (await folder()).keys()) names.push(name);
  for (const name of names) {
    await navigator.locks.request(lockOf(name), { ifAvailable: true }, async (lock) => {
      if (lock) await remove(name);
    });
  }
}

/** Does nothing if a download still reads the file. The next start of the app tries again. */
async function remove(name: string): Promise<void> {
  const exports = await folder();
  // A worker that was stopped keeps its file open for a moment.
  for (let attempt = 0; attempt < 20; attempt++) {
    try {
      return await exports.removeEntry(name);
    } catch (error) {
      if (error instanceof DOMException && error.name === 'NotFoundError') return;
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  }
}
