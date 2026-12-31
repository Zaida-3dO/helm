import { SAVED_LOGINS_KEY, savedLoginText, unencryptedText } from '../settings/changed/model.ts';

// What a notice says when a chat changed settings.

export interface SettingsNotice {
  chatId: string;
  changeIds: number[];
  text: string;
}

type Change = { changeId: number; key: string; name?: string; before?: unknown; after?: unknown };

const isRecord = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);

/** An identifier as words: "quietHours" is "quiet hours", "ctrlEnter" is "Ctrl+Enter". */
function words(s: string): string {
  if (!/^[a-z]+(?:[A-Z][a-z0-9]*)+$/.test(s)) return s;
  const spaced = s.replace(/([A-Z])/g, ' $1').toLowerCase();
  const cap = (w: string) => w.charAt(0).toUpperCase() + w.slice(1);
  return spaced.replace(/^(ctrl|shift|alt) (\w+)/, (_, held: string, key: string) => `${cap(held)}+${cap(key)}`);
}

/** A short value in words, or null for one that only the settings page can show. */
function valueWords(v: unknown): string | null {
  if (v === null) return 'default';
  if (typeof v === 'boolean') return v ? 'on' : 'off';
  if (typeof v === 'number') return String(v);
  if (typeof v !== 'string' || v.length > 40) return null;
  return v.trim() ? words(v) : 'empty';
}

/** The parts of a grouped setting that differ, each with its new value. */
function parts(before: unknown, after: unknown, path: string[] = []): [string, unknown][] {
  if (!isRecord(after)) return JSON.stringify(before ?? null) === JSON.stringify(after ?? null) ? [] : [[path.join(' '), after]];
  const was = isRecord(before) ? before : {};
  return Object.keys({ ...was, ...after }).flatMap((k) => parts(was[k], after[k] ?? null, [...path, words(k)]));
}

const few = (list: string[]) => (list.length <= 3 ? list.join(', ') : `${list.slice(0, 3).join(', ')} and ${list.length - 3} more`);

/** "Sounds: off, set by a chat", or which settings changed. */
function sentence(changes: Change[]): string {
  const names = changes.map((c) => c.name || c.key);
  if (changes.length > 1) return `A chat changed ${names.length} settings: ${few(names)}`;
  const { key, before, after } = changes[0]!;
  const name = names[0]!;
  if (key === SAVED_LOGINS_KEY) return `${savedLoginText({ after })}, by a chat`;
  if (key === 'weekShare') return "A chat let some work use more of Claude's week";
  const optIn = key === 'mcpUnencryptedServers' ? unencryptedText({ before, after }) : null;
  if (optIn) return `${optIn}, set by a chat`;
  const inside = isRecord(after) ? parts(before, after) : [];
  if (inside.length > 1) {
    const said = inside.map(([part, v]) => [part, valueWords(v)].filter((w) => w !== null).join(' '));
    return `${name} changed by a chat: ${few(said)}`;
  }
  const [part, value] = inside[0] ?? ['', after];
  const what = part ? `${name} ${part}` : name;
  const said = value === undefined ? null : valueWords(value);
  return said === null ? `${what} changed by a chat` : `${what}: ${said}, set by a chat`;
}

/** Read an `external_settings` event; null when it is malformed, or one the user approved. */
export function noticeFrom(event: unknown): SettingsNotice | null {
  if (!event || typeof event !== 'object') return null;
  const e = event as { chatId?: unknown; changes?: unknown; approved?: unknown };
  // What the user has just approved is not said back to them.
  if (e.approved === true) return null;
  if (typeof e.chatId !== 'string' || !Array.isArray(e.changes)) return null;
  const changes = e.changes.filter((c): c is Change => !!c && typeof (c as Change).changeId === 'number' && typeof (c as Change).key === 'string');
  if (changes.length === 0) return null;
  return { chatId: e.chatId, changeIds: changes.map((c) => c.changeId), text: sentence(changes) };
}
