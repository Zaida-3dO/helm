// Dev fake host: the shell's and the terminal's ops. Two microphones, settings kept
// in memory, and an echoing fake terminal.

import type { FakeOpHandler } from './fakeHost.ts';

export function shellFakeOps(): { prefixes: string[]; handler: FakeOpHandler } {
  let settings = {
    globalHotkey: 'Ctrl+Alt+H' as string | null,
    pointHotkey: 'Ctrl+Alt+P' as string | null,
    keepAwake: 'busy' as 'off' | 'busy' | 'always',
    notifications: 'off',
    dictationMic: null as { uid: string; name: string } | null,
    terminalShell: 'pwsh',
  };
  // The saved Claude token's status; the real host seals the token itself and never shows it.
  let claudeToken: { saved: boolean; savedAt?: number } = { saved: false };
  const mics = [
    { id: 'mic-array', name: 'Microphone Array (Realtek)', isDefault: true, available: true },
    { id: 'mic-usb', name: 'USB Microphone', isDefault: false, available: true },
  ];
  // A fake terminal: echoes input back, and answers `echo X` with X.
  const terms = new Map<string, { seq: number; line: string; cwd: string }>();
  let nextId = 1;
  const out = (ctx: Parameters<FakeOpHandler>[2], id: string, data: string) => {
    const t = terms.get(id);
    if (!t) return;
    t.seq += 1;
    ctx.emit({ kind: 'terminal', id, seq: t.seq, data });
  };
  const handler: FakeOpHandler = (op, args, ctx) => {
    switch (op) {
      case 'terminal_open': {
        const id = `term-${nextId++}`;
        const cwd = String(args.cwd ?? 'C:\\Users\\demo');
        terms.set(id, { seq: 0, line: '', cwd });
        setTimeout(() => out(ctx, id, `PS ${cwd}> `), 10);
        return { id, shell: 'pwsh', cwd, title: 'pwsh', running: true };
      }
      case 'claude_token_status':
        return claudeToken;
      case 'claude_token_save':
        claudeToken = { saved: true, savedAt: Date.now() };
        ctx.emit({ kind: 'claude_token', status: claudeToken });
        return claudeToken;
      case 'claude_token_forget':
        claudeToken = { saved: false };
        ctx.emit({ kind: 'claude_token', status: claudeToken });
        return claudeToken;
      case 'claude_sign_in': {
        // The real op starts `claude auth login`, or `claude setup-token` with `token` (the host then
        // saves the token it prints); this one prints a line, saves a stand-in and exits cleanly.
        const id = `term-${nextId++}`;
        const cwd = 'C:\\Users\\demo';
        terms.set(id, { seq: 0, line: '', cwd });
        if (args.token) {
          setTimeout(() => {
            out(ctx, id, 'Your token:\r\n[Claude token saved by Helm]\r\n');
            claudeToken = { saved: true, savedAt: Date.now() };
            ctx.emit({ kind: 'claude_token', status: claudeToken });
          }, 600);
        }
        setTimeout(() => out(ctx, id, 'Opening your browser to sign in to Claude...\r\nLogin successful.\r\n'), 10);
        setTimeout(() => ctx.emit({ kind: 'terminal_exit', id, code: 0 }), 2000);
        return { id, shell: 'claude', cwd, title: 'Claude sign-in', running: true };
      }
      case 'terminal_attach': {
        const t = terms.get(String(args.id));
        if (!t) throw new Error('That terminal is closed.');
        return { session: { id: args.id, shell: 'pwsh', cwd: t.cwd, title: 'pwsh', running: true }, replay: '', seq: t.seq };
      }
      case 'terminal_write': {
        const id = String(args.id);
        const t = terms.get(id);
        if (!t) throw new Error('That terminal is closed.');
        for (const ch of String(args.data ?? '')) {
          if (ch === '\r') {
            const m = /^echo (.*)$/.exec(t.line.trim());
            out(ctx, id, `\r\n${m ? `${m[1]}\r\n` : ''}PS ${t.cwd}> `);
            t.line = '';
          } else {
            t.line += ch;
            out(ctx, id, ch);
          }
        }
        return null;
      }
      case 'terminal_ack':
      case 'terminal_resize':
        return null;
      case 'terminal_close':
        terms.delete(String(args.id));
        return null;
      case 'terminal_sessions':
        return [...terms.entries()].map(([id, t]) => ({ id, shell: 'pwsh', cwd: t.cwd, title: 'pwsh', running: true }));
      case 'shell_settings_get':
        return { settings, hotkeyRegistered: settings.globalHotkey !== null, hotkeyError: null, pointHotkeyError: null, keepAwakeError: null };
      case 'shell_settings_save':
        settings = { ...settings, ...(args as typeof settings) };
        return { settings, hotkeyRegistered: settings.globalHotkey !== null, hotkeyError: null, pointHotkeyError: null, keepAwakeError: null };
      case 'audio_inputs':
        return mics;
      case 'window_zoom':
        // The browser preview has no web view to zoom.
        return null;
      case 'open_external':
        return null;
      default:
        throw new Error(`fake shell: unknown op ${op}`);
    }
  };
  return { prefixes: ['shell_settings_', 'audio_inputs', 'window_zoom', 'open_external', 'terminal_', 'claude_sign_in', 'claude_token_'], handler };
}
