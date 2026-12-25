// What a notice says when a chat changed settings.

export interface SettingsNotice {
  chatId: string;
  changeIds: number[];
  text: string;
}

/** Read an `external_settings` event; null when it is malformed. */
export function noticeFrom(event: unknown): SettingsNotice | null {
  if (!event || typeof event !== 'object') return null;
  const e = event as { chatId?: unknown; changes?: unknown };
  if (typeof e.chatId !== 'string' || !Array.isArray(e.changes)) return null;
  const changes = e.changes.filter(
    (c): c is { changeId: number; key: string } => !!c && typeof (c as { changeId?: unknown }).changeId === 'number' && typeof (c as { key?: unknown }).key === 'string',
  );
  if (changes.length === 0) return null;
  const keys = changes.map((c) => (c.key === 'mcpUnencryptedServers' ? 'plain http for an MCP server' : c.key));
  const list = keys.length <= 3 ? keys.join(', ') : `${keys.slice(0, 3).join(', ')} and ${keys.length - 3} more`;
  const text =
    keys.length === 1 && keys[0] === 'weekShare'
      ? "A chat let some work use more of Claude's week"
      : `A chat changed ${keys.length === 1 ? 'a setting' : `${keys.length} settings`}: ${list}`;
  return {
    chatId: e.chatId,
    changeIds: changes.map((c) => c.changeId),
    text,
  };
}
