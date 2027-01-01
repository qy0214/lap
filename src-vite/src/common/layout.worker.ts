/// Geometry layout worker: masonry/justified box calculation runs off the
/// main thread (Immich moved justified layout into WASM for the same reason —
/// tens of thousands of rows per bucket would otherwise block paint).
import { calculateJustifiedLayout, calculateMasonryLayout } from './layout';

export interface LayoutWorkerRequest {
  requestId: string;
  style: number;
  containerWidth: number;
  size: number;
  spacing: number;
  items: Array<{ g?: 1; width?: number; height?: number; rotate?: number }>;
}

self.onmessage = (event: MessageEvent<LayoutWorkerRequest>) => {
  const { requestId, style, containerWidth, size, spacing, items } = event.data ?? {};
  try {
    const result = style === 3
      ? calculateMasonryLayout(items, containerWidth, size + spacing, spacing)
      : calculateJustifiedLayout(items, containerWidth, size, spacing);
    (self as unknown as Worker).postMessage({
      requestId,
      boxes: result.boxes,
      contentSize: result.containerHeight,
    });
  } catch (error) {
    (self as unknown as Worker).postMessage({ requestId, error: String(error) });
  }
};
