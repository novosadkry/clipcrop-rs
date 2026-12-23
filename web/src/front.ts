// Moves the index of an MP4 to its front, so that a player on the web can start before it
// has the whole file. The video itself is not copied. Pure.

/** The boxes that lead to the lists of positions. */
const OUTER = ['moov', 'trak', 'mdia', 'minf', 'stbl'];

/** Takes the index as it was at the end. The result goes between the first box and the data. */
export function indexForFront(index: Uint8Array): Uint8Array<ArrayBuffer> {
  for (let length = index.length; ; ) {
    const moved = move(index, length);
    if (moved.length === length) return moved;
    // Positions from 4 GiB on take more room, which moves the data even further.
    length = moved.length;
  }
}

/** A box in which every position is larger by `distance`. */
function move(box: Uint8Array, distance: number): Uint8Array<ArrayBuffer> {
  const view = new DataView(box.buffer, box.byteOffset, box.byteLength);
  const type = String.fromCharCode(...box.subarray(4, 8));
  let parts: Uint8Array[];
  if (type === 'stco' || type === 'co64') {
    const position = (index: number) =>
      type === 'stco' ? view.getUint32(16 + 4 * index) : Number(view.getBigUint64(16 + 8 * index));
    const positions = Array.from({ length: view.getUint32(12) }, (_, index) => position(index) + distance);
    const isLarge = positions.some((position) => position >= 2 ** 32);
    const list = new DataView(new ArrayBuffer(positions.length * (isLarge ? 8 : 4)));
    positions.forEach((position, index) => {
      if (isLarge) list.setBigUint64(8 * index, BigInt(position));
      else list.setUint32(4 * index, position);
    });
    const name = new TextEncoder().encode(isLarge ? 'co64' : 'stco');
    parts = [box.subarray(0, 4), name, box.subarray(8, 16), new Uint8Array(list.buffer)];
  } else if (OUTER.includes(type)) {
    parts = [box.subarray(0, 8)];
    for (let at = 8; at < box.length; ) {
      const size = view.getUint32(at);
      if (size < 8 || at + size > box.length) throw new Error('The index of the file is broken.');
      parts.push(move(box.subarray(at, at + size), distance));
      at += size;
    }
  } else {
    parts = [box];
  }
  const moved = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
  let at = 0;
  for (const part of parts) {
    moved.set(part, at);
    at += part.length;
  }
  new DataView(moved.buffer).setUint32(0, moved.length);
  return moved;
}
