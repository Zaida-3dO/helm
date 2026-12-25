// What a notice says when a chat changed settings.

export interface SettingsNotice {
  chatId: string;
  changeIds: number[];
  text: string;
}

type Change = { changeId: number; key: string; name?: string; after?: unknown };

/** A short value in words, or null for one that only the settings page can show. */
function valueWords(v: unknown): string | null {
  if (typeof v === 'number') return String(v);
  return typeof v === 'string' && v.trim() && v.length <= 40 ? v : null;
}

/** "A chat turned Sounds off", "A chat set Update folder to …", or which settings changed. */
function sentence(changes: Change[]): string {
  const names = changes.map((c) => c.name || c.key);
  if (changes.length > 1) {
    const list = names.length <= 3 ? names.join(', ') : `${names.slice(0, 3).join(', ')} and ${names.length - 3} more`;
    return `A chat changed ${names.length} settings: ${list}`;
  }
  const { key, after } = changes[0]!;
  if (key === 'weekShare') return "A chat let some work use more of Claude's week";
  if (typeof after === 'boolean') return `A chat turned ${names[0]} ${after ? 'on' : 'off'}`;
  const value = valueWords(after);
  return value === null ? `A chat changed ${names[0]}` : `A chat set ${names[0]} to ${value}`;
}

/** Read an `external_settings` event; null when it is malformed. */
export function noticeFrom(event: unknown): SettingsNotice | null {
  if (!event || typeof event !== 'object') return null;
  const e = event as { chatId?: unknown; changes?: unknown };
  if (typeof e.chatId !== 'string' || !Array.isArray(e.changes)) return null;
  const changes = e.changes.filter((c): c is Change => !!c && typeof (c as Change).changeId === 'number' && typeof (c as Change).key === 'string');
  if (changes.length === 0) return null;
  return { chatId: e.chatId, changeIds: changes.map((c) => c.changeId), text: sentence(changes) };
}
