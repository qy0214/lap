/**
 * Sparse, chunked placeholder storage for virtualized lists.
 *
 * `createVirtualFileSlots(count)` returns an array-like proxy that reports the
 * requested `length` without allocating one slot per item. Chunks of 256 slots
 * are materialized only when a real file row is written into them, so a
 * 100k+ file library no longer pays for a dense array of nulls on every load.
 * Array methods (`filter`, `find`, `slice`, `splice`, `push`, ...) work through
 * the usual array-like traps; `Array.isArray` stays true because the proxy
 * target is a real array.
 */

const CHUNK_SIZE = 256;

function normalizeLength(value) {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? Math.max(0, Math.floor(parsed)) : 0;
}

export function createVirtualFileSlots(count) {
  let length = normalizeLength(count);
  /** @type {Map<number, any[]>} */
  const chunks = new Map();

  const readIndex = (index) => {
    if (index < 0 || index >= length) return undefined;
    const chunk = chunks.get(Math.floor(index / CHUNK_SIZE));
    if (!chunk) return null;
    const value = chunk[index % CHUNK_SIZE];
    return value === undefined ? null : value;
  };

  const writeIndex = (index, value) => {
    if (index >= length) length = index + 1;
    const chunkIndex = Math.floor(index / CHUNK_SIZE);
    let chunk = chunks.get(chunkIndex);
    if (!chunk) {
      chunk = new Array(CHUNK_SIZE).fill(null);
      chunks.set(chunkIndex, chunk);
    }
    chunk[index % CHUNK_SIZE] = value;
  };

  const shrink = (newLength) => {
    const firstRemoved = newLength;
    // Clear entries in the partially kept chunk and drop every later chunk.
    const partialChunkIndex = Math.floor(firstRemoved / CHUNK_SIZE);
    const partialOffset = firstRemoved % CHUNK_SIZE;
    const partial = chunks.get(partialChunkIndex);
    if (partial && partialOffset > 0) {
      for (let i = partialOffset; i < CHUNK_SIZE; i++) partial[i] = null;
    } else if (partial && partialOffset === 0) {
      chunks.delete(partialChunkIndex);
    }
    for (const chunkIndex of [...chunks.keys()]) {
      if (chunkIndex > partialChunkIndex || (partialOffset === 0 && chunkIndex >= partialChunkIndex)) {
        chunks.delete(chunkIndex);
      }
    }
  };

  const toIndex = (prop) => {
    if (typeof prop !== 'string' || prop === '') return -1;
    const index = Number(prop);
    return Number.isInteger(index) && index >= 0 && String(index) === prop ? index : -1;
  };

  const target = [];
  return new Proxy(target, {
    get(arrayTarget, prop, receiver) {
      if (prop === 'length') return length;
      const index = toIndex(prop);
      if (index >= 0) return readIndex(index);
      return Reflect.get(arrayTarget, prop, receiver);
    },
    set(arrayTarget, prop, value) {
      if (prop === 'length') {
        const nextLength = normalizeLength(value);
        if (nextLength < length) shrink(nextLength);
        length = nextLength;
        return true;
      }
      const index = toIndex(prop);
      if (index >= 0) {
        writeIndex(index, value);
        return true;
      }
      return Reflect.set(arrayTarget, prop, value);
    },
    has(arrayTarget, prop) {
      if (prop === 'length') return true;
      const index = toIndex(prop);
      if (index >= 0) return index < length;
      return Reflect.has(arrayTarget, prop);
    },
  });
}
