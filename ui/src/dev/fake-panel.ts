// Dev fake for the side panel ops (file viewer, default handler, saved tabs) so `vite` in a plain
// browser exercises the side panel without the host. A small made-up project lives in memory under
// C:\Demo\project. fakeHost.ts registers `panelFakeOps()` with its `registerFakeOps` seam.
// (fakeHost.ts imports this file, so this file only imports types from it.)

import { ApiError } from '../api/client.ts';
import type { FileView } from '../api/panel.ts';
import type { FakeOpHandler } from './fakeHost.ts';

export const FAKE_ROOT = 'C:\\Demo\\project';

const LONG = Array.from({ length: 400 }, (_, i) => `export const value${i} = ${i} * 2; // line ${i + 1}`).join('\n');

const FILES: Record<string, string> = {
  'README.md': '# Demo project\n\nSee [the guide](docs/guide.md) and `src/app.ts:3`, or src/values.ts:120-125 in prose.\n\n> [!note]\n> A callout.\n',
  'docs\\guide.md': '# Guide\n\nBack to the [readme](../README.md).\n',
  'src\\app.ts': `import { value1 } from './values';\n\nexport function main(): number {\n  return value1 + 1;\n}\n`,
  'src\\values.ts': LONG,
  'data\\config.json': JSON.stringify({ name: 'demo', version: '1.2.0', private: true, scripts: { build: 'vite build', test: 'node --test' }, tags: ['one', 'two', 'three'], nested: { deep: { ok: true, none: null, n: 42 } } }, null, 2),
  'data\\people.csv': 'name,team,note\nAnn,Core,"likes tests, mostly"\nBob,UI,\nCat,Hub,"says ""hi"""\n',
  '.env.example': 'TOKEN=changeme\n',
  'page.html': '<h1>Hello</h1><script>document.body.innerHTML = "scripts must not run"</script>',
};

const LOGO_SVG = '<svg xmlns="http://www.w3.org/2000/svg" width="240" height="140"><rect width="240" height="140" fill="#3b6fb6"/><circle cx="120" cy="70" r="40" fill="#fff"/></svg>';

function norm(p: string): string {
  return p.replace(/\//g, '\\').replace(/\\+$/, '').toLowerCase();
}

function language(name: string): string | undefined {
  if (name.endsWith('.ts')) return 'typescript';
  if (name.endsWith('.md')) return 'markdown';
  if (name.endsWith('.json')) return 'json';
  return undefined;
}

function read(path: string): FileView {
  const n = norm(path);
  const root = norm(FAKE_ROOT);
  if (!n.startsWith(root)) throw new ApiError('not_found', 'The file was not found.');
  const rel = n.slice(root.length).replace(/^\\/, '');
  if (rel === 'assets.zip') return { path, kind: 'archive', size: 4096, mime: 'application/zip', truncated: false };
  if (rel === 'logo.svg') {
    return { path, kind: 'image', size: LOGO_SVG.length, bytes: btoa(LOGO_SVG), mime: 'image/svg+xml', truncated: false };
  }
  const fileKey = Object.keys(FILES).find((k) => k.toLowerCase() === rel);
  if (fileKey !== undefined) {
    const text = FILES[fileKey] as string;
    return {
      path,
      kind: fileKey.endsWith('.html') ? 'html' : 'text',
      size: text.length,
      text,
      truncated: false,
      language: language(fileKey),
      modified: 1,
    };
  }
  const prefix = rel ? `${rel}\\` : '';
  const names = new Map<string, 'dir' | 'file'>();
  for (const k of Object.keys(FILES)) {
    const lk = k.toLowerCase();
    if (!lk.startsWith(prefix)) continue;
    const rest = k.slice(prefix.length);
    const at = rest.indexOf('\\');
    names.set(at < 0 ? rest : rest.slice(0, at), at < 0 ? 'file' : 'dir');
  }
  if (!rel) {
    names.set('logo.svg', 'file');
    names.set('assets.zip', 'file');
  }
  if (names.size === 0) throw new ApiError('not_found', 'The file was not found.');
  const entries = [...names].map(([name, kind]) => ({ name, kind })).sort((a, b) => (a.kind === b.kind ? a.name.localeCompare(b.name) : a.kind === 'dir' ? -1 : 1));
  return { path, kind: 'dir', size: 0, entries, truncated: false };
}

/** A made-up vault for the vault-doc tab: an ambiguous name, an embed and a heading. */
const NOTES: Record<string, string> = {
  'Plans/Roadmap.md': '# Roadmap\n\nSee [[Ideas]] and ![[Ideas#Later]].\n\n## Now\n\nShip the panel.\n',
  'Ideas.md': '# Ideas\n\n## Soon\n\nA few.\n\n## Later\n\nThe embedded part.\n',
  'Daily/Ideas.md': '# Daily ideas\n',
};

export function panelFakeOps(): { prefixes: string[]; handler: FakeOpHandler } {
  let saved: unknown = { version: 1, sets: {} };
  const contextOn = new Set<string>();
  let comments: Array<Record<string, unknown>> = [];
  // Pinned pages of each kind of cover, one with a long title, one changed since it was last open.
  const HOUR = 3_600_000;
  const pin = (n: number, path: string, title: string, chatId: string | null, hoursAgo: number, fresh = false) => {
    const changedAt = Date.now() - hoursAgo * HOUR;
    return { id: `pg${n}`, profileId: '', path: path.includes(':') ? path : `${FAKE_ROOT}\\${path}`, title, chatId, pinnedAt: n, position: null as number | null, changedAt, seenAt: fresh ? 0 : Date.now() };
  };
  let pinned = [
    pin(1, 'C:\\Users\\me\\Documents\\notes\\budget\\page.html', 'Budget', null, 70),
    pin(2, 'C:\\Users\\me\\Documents\\notes\\front.html', 'Front page choices', 'c1', 26),
    pin(3, 'pages\\shed.html', 'Shed drawing', 'c1', 2),
    pin(4, 'notes\\weekly-plans\\garden\\planting-calendar.html', 'Planting calendar for the spring beds and the greenhouse', 'c1', 1, true),
  ];
  const pinnedInOrder = () =>
    [...pinned].sort((a, b) => Number(a.position ?? 1e9) - Number(b.position ?? 1e9) || b.pinnedAt - a.pinnedAt);
  let pageSeq = 0;
  const pagePaths = new Map<string, string>();
  // A made-up working tree: one staged, one partly staged, one untracked file and a conflict.
  let records = [
    { path: 'src/app.ts', status: 'M', section: 'staged', partial: false, added: 2, removed: 1 },
    { path: 'src/values.ts', status: 'M', section: 'staged', partial: true, added: 1, removed: 0 },
    { path: 'src/values.ts', status: 'M', section: 'unstaged', partial: true, added: 3, removed: 3 },
    { path: 'docs/new-note.md', status: 'U', section: 'unstaged', partial: false },
    { path: 'merge-me.txt', status: 'UU', section: 'conflicts', partial: false },
  ];
  const view = () => ({ repoTop: FAKE_ROOT, branch: 'main', records, truncated: false });
  const diffFor = (path: string) =>
    [
      `--- a/${path}`,
      `+++ b/${path}`,
      '@@ -1,30 +1,30 @@',
      ...Array.from({ length: 12 }, (_, i) => ` unchanged line ${i + 1}`),
      '-const before = 1;',
      '+const after = 2;',
      ...Array.from({ length: 17 }, (_, i) => ` unchanged line ${i + 14}`),
      '',
    ].join('\n');
  const handler: FakeOpHandler = (op, args) => {
    switch (op) {
      case 'review_turns':
        return (args.messageIds as number[]).map((messageId) => ({
          messageId,
          files: [
            { path: `${FAKE_ROOT}\\src\\app.ts`, repositoryRoot: FAKE_ROOT, repositoryPath: 'src/app.ts', added: 2, removed: 1, completeCounts: true },
            { path: `${FAKE_ROOT}\\docs\\guide.md`, repositoryRoot: FAKE_ROOT, repositoryPath: 'docs/guide.md', added: null, removed: null, completeCounts: false },
          ],
          truncated: false,
        }));
      case 'review_turn_diff': {
        const path = String(args.path);
        if (path.endsWith('guide.md')) return { patch: '', complete: false, time: 1700000000 };
        return {
          patch: ['@@ @@ edit', ' keep this line', '-const before = 1;', '+const after = 2;', ' and this one', ''].join('\n'),
          complete: true,
          time: 1700000000,
        };
      }
      case 'panel_context_get':
        return { on: contextOn.has(String(args.chatId)) };
      case 'panel_context_set':
        if (args.on) contextOn.add(String(args.chatId));
        else contextOn.delete(String(args.chatId));
        return { on: Boolean(args.on) };
      case 'review_comment_add': {
        const c = { ...args, quote: '(quoted lines)', createdAt: Date.now() } as Record<string, unknown>;
        delete c.chatId;
        delete c.fingerprint;
        comments.push(c);
        return c;
      }
      case 'review_comment_list':
        return comments;
      case 'review_comment_remove':
        comments = comments.filter((c) => c.id !== args.id);
        return comments;
      case 'review_comment_clear':
        comments = [];
        return comments;
      case 'vault_list':
        return [{ name: 'Demo Vault', path: 'C:\\Demo\\vault', source: 'obsidian', isDefault: true }];
      case 'vault_resolve': {
        const note = String(args.note ?? '').toLowerCase();
        const exact = Object.keys(NOTES).find((k) => k.toLowerCase() === `${note}.md`);
        if (exact) return { vault: 'Demo Vault', path: exact };
        const hits = Object.keys(NOTES).filter((k) => k.toLowerCase() === `${note}.md` || k.toLowerCase().endsWith(`/${note}.md`) || k.toLowerCase() === note);
        if (hits.length === 0) throw new ApiError('not_found', `No note named "${String(args.note)}" in this vault.`);
        return hits.length === 1 ? { vault: 'Demo Vault', path: hits[0] } : { vault: 'Demo Vault', candidates: hits.map((path) => ({ vault: 'Demo Vault', path })) };
      }
      case 'vault_read': {
        const path = String(args.path);
        const text = NOTES[path];
        if (text === undefined) throw new ApiError('not_found', 'The file was not found.');
        return { vault: 'Demo Vault', path, title: path.split('/').pop()!.replace(/\.md$/, ''), fullPath: `C:\\Demo\\vault\\${path}`, text, truncated: false };
      }
      case 'vault_open_in_obsidian':
        return null;
      case 'changes':
        return view();
      case 'diff':
        return { patch: diffFor(String(args.path)), fullContext: true, truncated: false };
      case 'changes_stage':
      case 'changes_unstage': {
        const to = op === 'changes_stage' ? 'staged' : 'unstaged';
        const from = op === 'changes_stage' ? 'unstaged' : 'staged';
        const hit = records.find((r) => r.path === args.path && r.section === from);
        if (!hit) throw new ApiError('conflict', 'The changes list is out of date. Refresh it and try again.');
        records = records.filter((r) => r !== hit && !(r.path === hit.path && r.section === to));
        records.push({ ...hit, section: to, partial: false, status: hit.status === 'U' ? 'A' : hit.status });
        return { changes: view(), noop: false };
      }
      case 'file_read':
      case 'dir_list':
        return read(String(args.path ?? ''));
      case 'file_stat': {
        // Every readable path is stamped with the same time, so nothing looks changed.
        const paths = Array.isArray(args.paths) ? (args.paths as string[]) : [];
        return paths.map((p) => {
          try {
            const v = read(String(p));
            return { modified: 1, size: v.size };
          } catch {
            return null;
          }
        });
      }
      case 'archive_list':
        return {
          path: String(args.path ?? ''),
          size: 4096,
          total: 4,
          truncated: false,
          entries: [
            { path: 'images/', dir: true, encrypted: false },
            { path: 'images/logo.svg', size: 240, compressedSize: 120, dir: false, encrypted: false },
            { path: 'notes.txt', size: 1536, compressedSize: 700, dir: false, encrypted: false },
            { path: 'private.bin', size: 90, compressedSize: 90, dir: false, encrypted: true },
          ],
        };
      case 'default_handler':
        return String(args.path ?? '').endsWith('.md')
          ? { handler: { name: 'Demo Editor', appPath: 'C:\\Program Files\\Demo\\editor.exe' }, refusal: null }
          : { handler: null, refusal: { step: 'noHandler', reason: 'No default app' } };
      case 'file_open_default':
      case 'file_reveal':
      case 'image_file_open':
      case 'image_file_reveal':
        return null;
      case 'chat_folder':
        return { path: FAKE_ROOT };
      case 'path_resolve': {
        const raw = String(args.path ?? '').replace(/^\.[\\/]/, '');
        const abs = /^[a-z]:/i.test(raw) ? raw : `${FAKE_ROOT}\\${raw.replace(/\//g, '\\')}`;
        const v = read(abs);
        return { path: abs, kind: v.kind === 'dir' ? 'dir' : 'file' };
      }
      case 'quick_open': {
        const q = String(args.query ?? '').toLowerCase();
        const items = [...Object.keys(FILES), 'logo.svg']
          .filter((k) => k.toLowerCase().includes(q))
          .map((k, i) => ({ path: `${FAKE_ROOT}\\${k}`, label: k, kind: 'file', score: 100 - i }));
        return { mode: 'files', items, partial: false };
      }
      case 'page_list':
        return { pages: pinnedInOrder() };
      // A page opens onto a blank frame, so its tab, its bar and its menu can be looked at here.
      // As on the real host, the network follows the pin: a pinned page opens online.
      case 'page_open': {
        const path = String(args.path ?? '');
        const network = pinned.some((x) => x.path === path);
        pageSeq += 1;
        pagePaths.set(`s${pageSeq}`, path);
        const name = path.split('\\').pop() ?? 'page.html';
        return { session: `s${pageSeq}`, channel: `c${pageSeq}`, url: 'about:blank', path, key: path.toLowerCase(), title: name, network, scripts: true, revision: 1, size: 0, state: null, stateRevision: 0, pins: pinned.filter((x) => x.path === path) };
      }
      case 'page_reload':
        return { session: args.session, channel: 'c', url: 'about:blank', path: '', key: '', title: 'page.html', network: false, scripts: true, revision: 1, size: 0 };
      case 'page_status':
        return { revision: 1, changed: false, missing: false, error: null, pins: pinned.filter((x) => x.path === pagePaths.get(String(args.session))) };
      case 'page_close':
        return { closed: true };
      case 'page_state_save':
      case 'page_state_reset':
        return { revision: 1 };
      case 'page_pin': {
        const page = { id: `pg${Date.now()}`, profileId: '', path: String(args.path ?? ''), title: String(args.title ?? String(args.path ?? '').split('\\').pop() ?? 'page'), chatId: null, pinnedAt: Date.now(), position: null as number | null, changedAt: Date.now(), seenAt: Date.now() };
        pinned = [...pinned.filter((p) => p.path !== page.path), page];
        return { page, created: true };
      }
      case 'page_pin_move': {
        // The host's rule, in miniature: renumber the whole list dense from 0.
        const order = pinnedInOrder().map((p) => p.id);
        const at = order.indexOf(String(args.id));
        if (at < 0) return { moved: false };
        order.splice(at, 1);
        const before = typeof args.beforeId === 'string' ? order.indexOf(String(args.beforeId)) : -1;
        if (typeof args.beforeId === 'string' && before < 0) return { moved: false };
        order.splice(before >= 0 ? before : order.length, 0, String(args.id));
        const byId = new Map(pinned.map((p) => [p.id, p]));
        pinned = order.map((id, i) => ({ ...byId.get(id)!, position: i }));
        return { moved: true };
      }
      case 'page_icon':
        // The fake Budget page carries an icon; the rest show a drawn cover.
        return String(args.path ?? '').includes('budget')
          ? { icon: 'data:image/svg+xml;base64,' + btoa('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" rx="3" fill="#4b7bec"/></svg>') }
          : { icon: null };
      case 'page_link_chat':
        return { linked: true };
      case 'page_unpin':
        pinned = pinned.filter((p) => p.id !== args.id);
        return { removed: true };
      case 'panel_tabs_get':
        return saved;
      case 'panel_tabs_save':
        saved = args.value;
        return null;
      default:
        throw new ApiError('refused', 'This operation is not available here.');
    }
  };
  return { prefixes: ['file_', 'archive_list', 'dir_list', 'default_handler', 'chat_folder', 'panel_tabs_', 'path_resolve', 'quick_open', 'changes', 'diff', 'vault_', 'panel_context_', 'review_comment_', 'review_turns', 'review_turn_diff', 'page_', 'image_file_'], handler };
}
