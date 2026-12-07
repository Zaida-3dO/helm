// The pure parts of the images in a user's bubble: how big a thumbnail is, and turning the host's
// base64 answer back into bytes. The component is MessageImages.tsx.

/** The largest thumbnail box, in CSS pixels. */
export const THUMB_MAX_WIDTH = 240;
export const THUMB_MAX_HEIGHT = 180;
/** A thumbnail never gets thinner than this, so a very wide image stays clickable. */
export const THUMB_MIN_SIDE = 48;

/**
 * The thumbnail's size: the image's own aspect ratio, scaled down to fit the box and never scaled
 * up. Computed before the bytes arrive so the row does not jump when the image loads.
 */
export function thumbSize(width: number, height: number): { width: number; height: number } {
  if (!(width > 0) || !(height > 0)) return { width: THUMB_MAX_HEIGHT, height: THUMB_MAX_HEIGHT };
  const scale = Math.min(1, THUMB_MAX_WIDTH / width, THUMB_MAX_HEIGHT / height);
  return {
    width: Math.max(THUMB_MIN_SIDE, Math.round(width * scale)),
    height: Math.max(THUMB_MIN_SIDE, Math.round(height * scale)),
  };
}

/** Base64 to bytes (the host's `attachment_get` answers base64). */
export function bytesFromBase64(b64: string): Uint8Array<ArrayBuffer> {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** What a screen reader hears for one image. */
export function imageLabel(name: string, index: number, count: number): string {
  const n = name.trim() === '' ? 'image' : name.trim();
  return count > 1 ? `${n} (image ${index + 1} of ${count})` : n;
}

/**
 * Thumbnail object URLs kept for a while after their row scrolls out of view, so scrolling back
 * shows the picture without asking the host again. A URL in use is never released; once nothing
 * uses it, it stays among the `max` most recently released and is revoked when pushed out.
 */
export class UrlCache {
  private readonly entries = new Map<string, { url: string; users: number }>();

  private readonly max: number;
  private readonly revoke: (url: string) => void;

  constructor(max: number, revoke: (url: string) => void) {
    this.max = max;
    this.revoke = revoke;
  }

  /** The kept URL for `key`, counted as in use until `release`; undefined when there is none. */
  acquire(key: string): string | undefined {
    const e = this.entries.get(key);
    if (!e) return undefined;
    e.users += 1;
    // Most recently used last, so the oldest idle entry is the first to go.
    this.entries.delete(key);
    this.entries.set(key, e);
    return e.url;
  }

  /** The kept URL for `key` without counting a use (for a first render); undefined when none. */
  peek(key: string): string | undefined {
    return this.entries.get(key)?.url;
  }

  /**
   * Keep a new URL for `key`, counted as in use, and answer the URL to show. When another user
   * already kept one for `key`, that one is shared (and counted) and returned instead; the caller
   * then owns `url` and revokes it.
   */
  put(key: string, url: string): string {
    const e = this.entries.get(key);
    if (e) {
      e.users += 1;
      this.entries.delete(key);
      this.entries.set(key, e);
      return e.url;
    }
    this.entries.set(key, { url, users: 1 });
    return url;
  }

  release(key: string): void {
    const e = this.entries.get(key);
    if (!e || e.users === 0) return;
    e.users -= 1;
    if (e.users === 0) this.trim();
  }

  private trim(): void {
    const idle = [...this.entries].filter(([, e]) => e.users === 0);
    for (const [key, e] of idle.slice(0, Math.max(0, idle.length - this.max))) {
      this.revoke(e.url);
      this.entries.delete(key);
    }
  }

  get size(): number {
    return this.entries.size;
  }
}

/** The image `delta` steps from `index` in a set of `count`, wrapping at either end. */
export function stepImage(index: number, count: number, delta: 1 | -1): number {
  if (count <= 0) return 0;
  return (((index + delta) % count) + count) % count;
}

/** The parts of a key press that decide whether it steps the viewer. */
export interface StepKey {
  key: string;
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}

/** Whether a key press landed where the user is typing (a text field, a select or an editable area). */
export function isTypingTarget(t: { tagName?: string; isContentEditable?: boolean; type?: string } | null): boolean {
  if (!t) return false;
  if (t.isContentEditable) return true;
  const tag = (t.tagName ?? '').toUpperCase();
  if (tag === 'TEXTAREA' || tag === 'SELECT') return true;
  return tag === 'INPUT' && !['button', 'submit', 'checkbox', 'radio', 'range', 'reset', 'image', 'file', 'color'].includes((t.type ?? 'text').toLowerCase());
}

/** The step a key makes in the viewer: -1 previous, 1 next, 0 none. Left and Up go back, Right and Down forward; never with a modifier or while typing. */
export function stepForKey(e: StepKey, typing: boolean): -1 | 0 | 1 {
  if (typing || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return 0;
  if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') return -1;
  if (e.key === 'ArrowRight' || e.key === 'ArrowDown') return 1;
  return 0;
}

/** A byte count as Windows Explorer writes it (1024-based): "812 bytes", "48 KB", "2.4 MB". */
export function imageBytes(n: number): string {
  if (n < 1024) return `${n} bytes`;
  if (n < 1024 * 1024) return `${Math.round(n / 1024)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

/** The viewer's line under the picture: size and pixel dimensions, whichever are known. */
export function imageFacts(f: { size?: number; width?: number; height?: number }): string {
  const parts: string[] = [];
  if (f.size !== undefined && f.size >= 0) parts.push(imageBytes(f.size));
  if (f.width && f.width > 0 && f.height && f.height > 0) parts.push(`${f.width} × ${f.height} px`);
  return parts.join(' · ');
}

/**
 * The size the viewer draws a picture at: its own aspect ratio, scaled down to fit the room the
 * window leaves and never scaled up (a small screenshot stays sharp at its real size).
 */
export function fitImage(width: number, height: number, maxWidth: number, maxHeight: number): { width: number; height: number } {
  const scale = Math.min(1, Math.max(1, maxWidth) / width, Math.max(1, maxHeight) / height);
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)) };
}

/** The widest the viewer ever gets; its dialog's header, padding and facts line take the rest. */
export const VIEWER_MAX_WIDTH = 1400;
const VIEWER_CHROME_WIDTH = 44 + 40 + 2;
const VIEWER_CHROME_HEIGHT = 35 + 110;

/**
 * The viewer's picture box, fixed for the whole viewing: width is as wide as the dialog ever
 * gets (today's widest picture), height a commensurate cap that stays inside the window. It
 * depends only on the window, never on which picture is showing — stepping between different
 * aspect ratios keeps the same box and letterboxes inside it.
 */
export function viewerFrame(win: { width: number; height: number }): { width: number; height: number } {
  const width = Math.max(240, Math.min(VIEWER_MAX_WIDTH, win.width - VIEWER_CHROME_WIDTH));
  const tallest = Math.max(120, win.height - VIEWER_CHROME_HEIGHT - Math.max(70, win.height * 0.1));
  const height = Math.min(tallest, Math.max(240, Math.min(tallest, Math.round(width * 0.72))));
  return { width, height };
}
