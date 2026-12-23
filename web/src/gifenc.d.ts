// The package has no types. Only what `gif.ts` uses.
declare module 'gifenc/dist/gifenc.esm.js' {
  interface PictureOptions {
    /** Writes the size of the file, its palette and how often it repeats. */
    first?: boolean;
    palette?: number[][] | null;
    /** 0 for ever, -1 for not at all. */
    repeat?: number;
    /** In ms, rounded to 1/100 s. */
    delay?: number;
    transparent?: boolean;
    transparentIndex?: number;
    /** What happens after the picture: 1 leaves it, 2 clears its area. */
    dispose?: number;
  }
  export function GIFEncoder(options: { auto: false }): {
    writeHeader(): void;
    writeFrame(indices: Uint8Array, width: number, height: number, options: PictureOptions): void;
    /** Ends the file. */
    finish(): void;
    /** What was written since `reset`, without a copy. */
    bytesView(): Uint8Array<ArrayBuffer>;
    reset(): void;
  };
}
