// Settings → General → Changed by chats: what the host's change list returns, and how a change reads.

export interface SettingChange {
  changeId: number;
  chatId: string;
  key: string;
  /** The name the setting goes by, from the host. */
  name: string;
  /** What changed in words, from the host, where the key's owner can say it: the row's title. */
  summary?: string;
  /** The chat's title as it was when the change was made: names it even once it is archived. */
  chatTitle?: string;
  before: unknown;
  after: unknown;
  at: number;
  undone: boolean;
}

/** The host's list (newest first); anything malformed is dropped. */
export function parseChanges(v: unknown): SettingChange[] {
  const list = (v as { changes?: unknown } | null)?.changes;
  if (!Array.isArray(list)) return [];
  return list.flatMap((c): SettingChange[] => {
    const r = c as Partial<SettingChange> | null;
    if (!r || typeof r.changeId !== 'number' || typeof r.key !== 'string' || typeof r.at !== 'number') return [];
    return [{ changeId: r.changeId, chatId: String(r.chatId ?? ''), key: r.key, name: typeof r.name === 'string' && r.name ? r.name : r.key, summary: typeof r.summary === 'string' && r.summary ? r.summary : undefined, chatTitle: typeof r.chatTitle === 'string' && r.chatTitle ? r.chatTitle : undefined, before: r.before ?? null, after: r.after ?? null, at: r.at, undone: r.undone === true }];
  });
}

/** A title with control and direction characters removed: a title cannot pose as anything else. */
export function cleanTitle(title: string): string {
  // eslint-disable-next-line no-control-regex
  return title.replace(/[\u0000-\u001f\u007f-\u009f\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, '').trim();
}

/** What the row stands for: the change in words when the host has them, else the setting's name. */
export function changeTitle(c: SettingChange): string {
  return c.summary ?? c.name;
}

/** One value in a sentence: `null` is the default in use, an object is cut short. */
export function describeValue(v: unknown): string {
  if (v === null || v === undefined) return 'the default';
  if (typeof v === 'boolean') return v ? 'on' : 'off';
  if (typeof v === 'string') return `"${v.length > 40 ? `${v.slice(0, 39)}…` : v}"`;
  if (typeof v === 'number') return String(v);
  const text = JSON.stringify(v) ?? '';
  return text.length > 60 ? `${text.slice(0, 59)}…` : text;
}

/** The key under which a chat's plain-http opt-in for a private-network MCP server is recorded:
 *  a map from server id to `{ url, unencrypted }`. */
export const UNENCRYPTED_SERVERS_KEY = 'mcpUnencryptedServers';

/** The key a chat's turning off or removing a saved login is filed under, for Undo. */
export const SAVED_LOGINS_KEY = 'savedLogins';

/** "Removed the saved login for shop.example". */
export function savedLoginText(c: { after?: unknown }): string {
  const a = (c.after && typeof c.after === 'object' ? c.after : {}) as { label?: unknown; removed?: unknown };
  return `${a.removed === true ? 'Removed' : 'Turned off'} the saved login for ${typeof a.label === 'string' ? a.label : 'a site'}`;
}

/** The key a chat's yes to more of Claude's week is filed under: each chat it covers and its share. */
const WEEK_SHARE_KEY = 'weekShare';

type ServerMap = Record<string, { url?: string | null; unencrypted?: boolean } | undefined>;

/** "Allowed plain http for nas (http://…)" or "moved nas from … to …", one clause per server. */
export function unencryptedText(c: { before?: unknown; after?: unknown }): string | null {
  const after = c.after && typeof c.after === 'object' ? (c.after as ServerMap) : null;
  const before = (c.before && typeof c.before === 'object' ? (c.before as ServerMap) : {}) as ServerMap;
  if (!after) return null;
  const parts: string[] = [];
  for (const [id, now] of Object.entries(after)) {
    const was = before[id];
    if (!now?.url) continue;
    if (!was) parts.push(`allowed plain http for ${id} (${now.url})`);
    else if (was.url !== now.url) parts.push(`moved ${id} from ${was.url ?? 'its old address'} to ${now.url}, still plain http`);
  }
  return parts.length > 0 ? `${parts.join('; ').replace(/^./, (ch) => ch.toUpperCase())}` : null;
}

/** "was off, now on" */
export function changeText(c: SettingChange): string {
  if (c.key === SAVED_LOGINS_KEY) return savedLoginText(c);
  if (c.key === UNENCRYPTED_SERVERS_KEY) {
    const text = unencryptedText(c);
    if (text) return text;
  }
  if (c.key === WEEK_SHARE_KEY) {
    const shares = Object.values((c.after ?? {}) as Record<string, { weekPct?: number } | null>);
    return `${shares.length === 1 ? 'One chat' : `${shares.length} chats`} may use ${shares[0]?.weekPct ?? 100}% of this week`;
  }
  return `was ${describeValue(c.before)}, now ${describeValue(c.after)}`;
}

/**
 * Who made a change, for the list: the chat's title with control and direction characters removed
 * and cut at 64 characters, so a title cannot pose as anything else. The title kept with the
 * change names the chat even once it is archived and out of every list; only a chat that is gone
 * altogether reads as "a chat that is gone".
 */
export function changedBy(c: SettingChange, chats: { id: string; title: string }[]): { text: string; known: boolean } {
  const live = chats.find((x) => x.id === c.chatId);
  // The title kept with the change names the chat once it is out of every list; a chat that is
  // gone altogether, and one whose title is nothing at all, read as they always did.
  const clean = cleanTitle(live?.title ?? c.chatTitle ?? '');
  if (clean === '' && !live) return { text: 'a chat that is gone', known: false };
  const cut = clean.length > 64 ? `${clean.slice(0, 63)}\u2026` : clean;
  return { text: cut === '' ? 'an untitled chat' : cut, known: true };
}
