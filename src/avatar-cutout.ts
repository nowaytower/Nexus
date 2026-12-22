/**
 * Small LRU for the derived, transparent Muse avatar cutout.
 *
 * The source avatar is still owned by the account record. Only the 72px
 * derived image is cached in memory; entries are refreshed on access and the
 * oldest one is evicted instead of clearing every avatar whenever the limit is
 * crossed. Nothing here writes to disk or deletes account media.
 */
class AvatarLruCache {
  private readonly entries = new Map<string, string>();

  constructor(private readonly maxEntries: number) {}

  has(key: string): boolean {
    return this.entries.has(key);
  }

  get(key: string): string | undefined {
    const value = this.entries.get(key);
    if (value === undefined) return undefined;
    this.entries.delete(key);
    this.entries.set(key, value);
    return value;
  }

  set(key: string, value: string): void {
    if (this.entries.has(key)) this.entries.delete(key);
    this.entries.set(key, value);
    while (this.entries.size > this.maxEntries) {
      const oldest = this.entries.keys().next().value as string | undefined;
      if (oldest === undefined) break;
      this.entries.delete(oldest);
    }
  }

  get size(): number {
    return this.entries.size;
  }
}

const cutoutAvatarCache = new AvatarLruCache(128);
const cutoutAvatarPending = new Set<string>();

function cutoutStorageKey(rawUrl: string): string {
  let hash = 2166136261;
  for (let i = 0; i < rawUrl.length; i++) {
    hash ^= rawUrl.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return `maam:muse-cutout:v1:${(hash >>> 0).toString(36)}:${rawUrl.length}`;
}

function readPersistedCutout(rawUrl: string): string | undefined {
  try {
    const value = localStorage.getItem(cutoutStorageKey(rawUrl));
    if (value && value.startsWith("data:image/")) return value;
  } catch {
    // localStorage 不可用时只用内存缓存
  }
  return undefined;
}

function persistCutout(rawUrl: string, value: string): void {
  try {
    localStorage.setItem(cutoutStorageKey(rawUrl), value);
  } catch {
    // 配额不足或禁用存储时忽略，内存缓存仍然有效
  }
}
const avatarCutoutQueue: Array<() => void> = [];
let avatarCutoutPumpScheduled = false;

function scheduleAvatarCutout(task: () => void): void {
  avatarCutoutQueue.push(task);
  scheduleAvatarCutoutPump();
}

function pumpAvatarCutoutQueue(): void {
  avatarCutoutPumpScheduled = false;
  const task = avatarCutoutQueue.shift();
  if (!task) return;
  try {
    task();
  } finally {
    if (avatarCutoutQueue.length > 0) scheduleAvatarCutoutPump();
  }
}

function scheduleAvatarCutoutPump(): void {
  if (avatarCutoutPumpScheduled) return;
  avatarCutoutPumpScheduled = true;
  const host = window as unknown as {
    requestIdleCallback?: (
      callback: () => void,
      options?: { timeout: number },
    ) => number;
  };
  if (typeof host.requestIdleCallback === "function") {
    host.requestIdleCallback(() => pumpAvatarCutoutQueue(), { timeout: 250 });
  } else {
    window.setTimeout(pumpAvatarCutoutQueue, 16);
  }
}

function isApngDataUrl(dataUrl: string): boolean {
  if (!dataUrl.startsWith("data:image/png;base64,")) return false;
  try {
    const b64 = dataUrl.slice(
      "data:image/png;base64,".length,
      "data:image/png;base64,".length + 128,
    );
    const pad =
      b64.length % 4 === 0 ? b64 : b64.slice(0, b64.length - (b64.length % 4));
    return atob(pad).includes("acTL");
  } catch {
    return false;
  }
}

function processMuseCutoutAvatarAsync(rawUrl: string): void {
  if (cutoutAvatarCache.has(rawUrl) || cutoutAvatarPending.has(rawUrl)) return;
  cutoutAvatarPending.add(rawUrl);
  const img = new Image();
  img.onload = () => {
    scheduleAvatarCutout(() => {
      try {
        const size = 72;
        const canvas = document.createElement("canvas");
        canvas.width = size;
        canvas.height = size;
        const ctx = canvas.getContext("2d");
        if (!ctx) throw new Error("no ctx");
        ctx.drawImage(img, 0, 0, size, size);
        const imgData = ctx.getImageData(0, 0, size, size);
        const px = imgData.data;
        let borderTotal = 0;
        let borderDark = 0;
        const isDark = (i: number) =>
          px[i + 3] > 20 && Math.max(px[i], px[i + 1], px[i + 2]) <= 20;
        for (let x = 0; x < size; x++) {
          for (const y of [0, size - 1]) {
            const i = (y * size + x) * 4;
            if (px[i + 3] > 20) {
              borderTotal++;
              if (isDark(i)) borderDark++;
            }
          }
        }
        for (let y = 1; y < size - 1; y++) {
          for (const x of [0, size - 1]) {
            const i = (y * size + x) * 4;
            if (px[i + 3] > 20) {
              borderTotal++;
              if (isDark(i)) borderDark++;
            }
          }
        }
        let outUrl = rawUrl;
        if (borderTotal >= 8 && borderDark / borderTotal >= 0.65) {
          const total = size * size;
          const visited = new Uint8Array(total);
          const queue = new Int32Array(total);
          let head = 0;
          let tail = 0;
          const pushIfBg = (x: number, y: number) => {
            const p = y * size + x;
            if (visited[p]) return;
            const idx = p * 4;
            if (px[idx + 3] === 0) {
              visited[p] = 1;
              queue[tail++] = p;
              return;
            }
            const maxC = Math.max(px[idx], px[idx + 1], px[idx + 2]);
            const minC = Math.min(px[idx], px[idx + 1], px[idx + 2]);
            if (maxC <= 18 && maxC - minC <= 14) {
              visited[p] = 1;
              queue[tail++] = p;
            }
          };
          for (let x = 0; x < size; x++) {
            pushIfBg(x, 0);
            pushIfBg(x, size - 1);
          }
          for (let y = 1; y < size - 1; y++) {
            pushIfBg(0, y);
            pushIfBg(size - 1, y);
          }
          while (head < tail) {
            const p = queue[head++];
            const x = p % size;
            const y = (p - x) / size;
            px[p * 4 + 3] = 0;
            if (x > 0) pushIfBg(x - 1, y);
            if (x + 1 < size) pushIfBg(x + 1, y);
            if (y > 0) pushIfBg(x, y - 1);
            if (y + 1 < size) pushIfBg(x, y + 1);
          }
          let minX = size,
            minY = size,
            maxX = -1,
            maxY = -1;
          for (let y = 0; y < size; y++) {
            for (let x = 0; x < size; x++) {
              const p = y * size + x;
              const idx = p * 4;
              if (!visited[p] && px[idx + 3] > 0) {
                const touchesBg =
                  (x > 0 && visited[p - 1]) ||
                  (x + 1 < size && visited[p + 1]) ||
                  (y > 0 && visited[p - size]) ||
                  (y + 1 < size && visited[p + size]);
                if (touchesBg) {
                  const maxC = Math.max(px[idx], px[idx + 1], px[idx + 2]);
                  if (maxC <= 38) {
                    px[idx + 3] = Math.round(
                      px[idx + 3] * Math.max(0.15, (maxC - 14) / 26),
                    );
                  }
                }
              }
              if (px[idx + 3] > 24) {
                if (x < minX) minX = x;
                if (y < minY) minY = y;
                if (x > maxX) maxX = x;
                if (y > maxY) maxY = y;
              }
            }
          }
          ctx.putImageData(imgData, 0, 0);
          const outCanvas = document.createElement("canvas");
          outCanvas.width = size;
          outCanvas.height = size;
          const outCtx = outCanvas.getContext("2d");
          if (outCtx && maxX >= minX && maxY >= minY) {
            const cx = (minX + maxX + 1) / 2;
            const cy = (minY + maxY + 1) / 2;
            const span = Math.max(
              maxX - minX + 1,
              maxY - minY + 1,
              Math.round(size * 0.4),
            );
            const padSpan = Math.min(size, Math.round(span * 1.12));
            const half = padSpan / 2;
            const sx0 = Math.max(0, Math.floor(cx - half));
            const sy0 = Math.max(0, Math.floor(cy - half));
            const sx1 = Math.min(size, Math.ceil(cx + half));
            const sy1 = Math.min(size, Math.ceil(cy + half));
            const sw = Math.max(1, sx1 - sx0);
            const sh = Math.max(1, sy1 - sy0);
            const scale = size / padSpan;
            outCtx.drawImage(
              canvas,
              sx0,
              sy0,
              sw,
              sh,
              (sx0 - (cx - half)) * scale,
              (sy0 - (cy - half)) * scale,
              sw * scale,
              sh * scale,
            );
            const encoded =
              outCanvas.toDataURL("image/webp", 0.86) ||
              outCanvas.toDataURL("image/png");
            if (encoded.startsWith("data:image/")) outUrl = encoded;
          }
        }
        cutoutAvatarCache.set(rawUrl, outUrl);
        if (outUrl !== rawUrl) {
          persistCutout(rawUrl, outUrl);
          // Patch only existing avatar nodes that still show this source. A full
          // list rerender is not needed when a background cutout finishes.
          const attribute = rawUrl
            .replace(/\\/g, "\\\\")
            .replace(/"/g, '\\"')
            .replace(/\n/g, "\\a ")
            .replace(/\r/g, "\\d ")
            .replace(/\f/g, "\\c ");
          document
            .querySelectorAll<HTMLImageElement>(`img[src="${attribute}"]`)
            .forEach((el) => {
              el.src = outUrl;
            });
        }
      } catch {
        cutoutAvatarCache.set(rawUrl, rawUrl);
      } finally {
        cutoutAvatarPending.delete(rawUrl);
      }
    });
  };
  img.onerror = () => {
    // A broken source should not launch an image load on every render. Keep
    // the raw fallback in the bounded cache until it is naturally evicted.
    cutoutAvatarCache.set(rawUrl, rawUrl);
    cutoutAvatarPending.delete(rawUrl);
  };
  img.src = rawUrl;
}

export function resolveAccountAvatarUrl(
  acc?: { providerId?: string; avatarUrl?: string | null } | null,
): string | undefined {
  if (acc?.avatarUrl) {
    if (
      acc.providerId === "muse" &&
      acc.avatarUrl.startsWith("data:image/") &&
      !isApngDataUrl(acc.avatarUrl)
    ) {
      const cached =
        cutoutAvatarCache.get(acc.avatarUrl) ?? readPersistedCutout(acc.avatarUrl);
      if (cached) {
        cutoutAvatarCache.set(acc.avatarUrl, cached);
        return cached;
      }
      processMuseCutoutAvatarAsync(acc.avatarUrl);
    }
    return acc.avatarUrl;
  }
  if (acc?.providerId === "dot") return "/logos/dot.png";
  return undefined;
}
