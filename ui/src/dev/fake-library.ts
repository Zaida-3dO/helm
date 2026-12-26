// The dev fake host's Library: drawn landscapes in a few albums, some from a phone, some filed by
// chats, one PDF. Changes are kept in memory. `?library=empty` starts with nothing in it,
// `?library=none` without a hub.

import { ApiError } from '../api/client.ts';
import type { LibraryAlbum, LibraryItem } from '../library/api.ts';
import type { FakeOpHandler } from './fakeHost.ts';

const SKIES = [
  ['#f6c177', '#eb6f6f', '#6e4a7e', '#33314f'],
  ['#cfe8f5', '#7fb8d8', '#4f8a5b', '#2c5a3c'],
  ['#ffe1b3', '#f0a868', '#b5654a', '#5e3a36'],
  ['#d6e8c8', '#97c17a', '#5c8f57', '#345c40'],
  ['#dcd3f2', '#a89ad8', '#6b6fb3', '#3a3f75'],
  ['#fbe3e4', '#ee9aa6', '#a95c7c', '#59395c'],
  ['#e9f4f1', '#8ccfc4', '#3d8f92', '#235560'],
];

function landscape(n: number): string {
  const [a, b, c, d] = SKIES[n % SKIES.length]!;
  const [x, y, h] = [40 + ((n * 53) % 120), 28 + ((n * 17) % 26), 70 + ((n * 29) % 24)];
  return `<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="900" viewBox="0 0 200 150"><defs><linearGradient id="s" x2="0" y2="1"><stop stop-color="${a}"/><stop offset="1" stop-color="${b}"/></linearGradient></defs><rect width="200" height="150" fill="url(#s)"/><circle cx="${x}" cy="${y}" r="13" fill="#fff" opacity=".75"/><path d="M0 ${h}Q50 ${h - 34} 100 ${h}T200 ${h - 10}V150H0Z" fill="${c}"/><path d="M0 ${h + 32}Q60 ${h + 6} 120 ${h + 30}T200 ${h + 22}V150H0Z" fill="${d}"/></svg>`;
}

const DAY = 86_400_000;
const ME = { personId: 1, name: 'Sam' };
const OTHER = { personId: 2, name: 'Ana' };

export function libraryFakeOps(): { prefixes: string[]; handler: FakeOpHandler } {
  const mode = typeof location === 'undefined' ? null : new URLSearchParams(location.search).get('library');
  const album = (id: string, name: string, builtin: string | null = null): LibraryAlbum => ({ id, name, builtin, scope: 'everyone', owner: ME, mine: true, count: 0 });
  let albums = [album('inbox', 'Sent from mobile', 'inbox'), ...(mode === 'empty' ? [] : [album('garden', 'Garden'), album('recipes', 'Recipes'), album('screens', 'Screenshots')])];
  const make = (n: number, daysAgo: number, inAlbum: string | null, kind: 'phone' | 'chat' | 'pc', extra: Partial<LibraryItem> = {}): LibraryItem => ({
    id: `pic${n}`,
    name: `IMG_${2040 + n}.jpg`,
    caption: '',
    albums: albums.filter((a) => a.id === inAlbum).map(({ id, name, builtin }) => ({ id, name, builtin })),
    owner: ME,
    mine: true,
    scope: 'everyone',
    mime: 'image/jpeg',
    size: 1_840_000 + n * 9_000,
    width: 1200,
    height: 900,
    createdAt: Date.now() - daysAgo * DAY,
    source: kind === 'chat' ? { kind, label: 'Plan the garden shed' } : { kind, label: kind === 'pc' ? 'Desk' : '' },
    local: n % 2 === 0,
    readable: true,
    preview: true,
    ...extra,
  });
  let items: LibraryItem[] =
    mode === 'empty'
      ? []
      : [
          make(0, 0.1, 'inbox', 'phone', { caption: 'The new raised bed' }),
          make(3, 0.4, 'inbox', 'phone'),
          make(5, 1, 'inbox', 'phone', { owner: OTHER, mine: false }),
          make(1, 2, 'inbox', 'phone'),
          make(6, 27, 'inbox', 'phone', { expiresAt: Date.now() + 3 * DAY }),
          make(9, 28, 'inbox', 'phone', { expiresAt: Date.now() + 2 * DAY }),
          ...[3, 1, 6, 10, 8, 13, 17, 20].map((n, i) => make(100 + n, 3 + i, 'garden', 'phone')),
          ...[24, 15, 22, 27, 29, 34].map((n, i) => make(100 + n, 36 + i, 'garden', 'pc')),
          ...[2, 5, 7].map((n, i) => make(200 + n, 12 + i, 'recipes', 'phone')),
          make(210, 14, 'recipes', 'pc', { name: 'Sourdough.pdf', mime: 'application/pdf', preview: false, width: null, height: null }),
          ...[4, 6, 2, 9].map((n, i) => make(300 + n, 5 + i * 9, null, 'chat')),
          ...[6, 4].map((n, i) => make(400 + n, 20 + i, 'screens', 'pc')),
        ];
  const byAge = () => [...items].sort((a, b) => Number(b.createdAt) - Number(a.createdAt));
  const summary = (list: LibraryItem[]) => ({ count: list.length, covers: list.filter((i) => i.mime.startsWith('image/')).slice(0, 3).map((i) => ({ id: i.id, preview: true })) });
  const picture = (id: unknown) => ({ mime: 'image/svg+xml', bytes: btoa(landscape(Number(String(id).replace(/\D/g, '')) % 100)) });
  const whose = (args: Record<string, unknown>) => (args.person ? byAge().filter((i) => (args.person === 'me' ? i.mine : i.owner.name === args.person)) : byAge());
  return {
    prefixes: ['library_'],
    handler: (op, raw) => {
      const args = (raw ?? {}) as Record<string, unknown>;
      const ids = (args.ids ?? []) as string[];
      switch (op) {
        case 'library_status':
          return { configured: mode !== 'none', reachable: mode !== 'none', peerAccess: true, seq: 1, unseen: mode ? 0 : 3, inboxDays: 30, maxItemBytes: 200 * 1024 ** 2, quotaBytes: 20 * 1024 ** 3, usedBytes: 3.1 * 1024 ** 3 };
        case 'library_albums': {
          const mine = whose(args);
          return { albums: albums.map((a) => ({ ...a, ...summary(mine.filter((i) => i.albums.some((x) => x.id === a.id))) })), all: summary(mine), chats: summary(mine.filter((i) => i.source.kind === 'chat')) };
        }
        case 'library_list': {
          const q = String(args.query ?? '').toLowerCase();
          const list = whose(args).filter(
            (i) =>
              (!args.album || i.albums.some((a) => a.id === args.album)) &&
              (!args.source || i.source.kind === args.source) &&
              (!q || `${i.caption} ${i.name} ${i.albums.map((a) => a.name).join(' ')}`.toLowerCase().includes(q)),
          );
          return { items: list.slice(0, Number(args.limit ?? 50)), cursor: null };
        }
        case 'library_preview':
        case 'library_image':
          return picture(args.id);
        case 'library_update': {
          const to = albums.find((a) => a.id === (args.moveTo ?? args.copyTo));
          items = items.map((i) => {
            if (!ids.includes(i.id)) return i;
            const kept = args.moveTo ? [] : i.albums.filter((a) => a.id !== args.removeFrom && a.id !== to?.id);
            return { ...i, albums: to ? [...kept, { id: to.id, name: to.name, builtin: to.builtin }] : kept, ...(typeof args.caption === 'string' ? { caption: args.caption } : {}), ...(args.scope ? { scope: args.scope as 'me' } : {}) };
          });
          return { items: items.filter((i) => ids.includes(i.id)), undoToken: `u${Date.now()}` };
        }
        case 'library_delete':
          items = items.filter((i) => !ids.includes(i.id));
          return { deleted: ids.length, undoToken: `u${Date.now()}` };
        case 'library_add': {
          const added = ((args.paths ?? []) as string[]).map((p, i) => make(500 + items.length + i, 0, (args.album as string) ?? null, 'pc', { name: p.split(/[\\/]/).pop()! }));
          items = [...added, ...items];
          return { items: added };
        }
        case 'library_album_create': {
          const a = album(`alb${albums.length}`, String(args.name));
          albums = [...albums, a];
          return { album: a, undoToken: `u${Date.now()}` };
        }
        case 'library_album_update': {
          const at = albums.find((a) => a.id === args.albumId);
          if (!at) throw new ApiError('not_found', 'That album is gone.');
          const next = { ...at, ...(args.name ? { name: String(args.name) } : {}), ...(args.scope ? { scope: args.scope as 'me' } : {}) };
          albums = args.delete ? albums.filter((a) => a !== at) : albums.map((a) => (a === at ? next : a));
          return { album: next, undoToken: `u${Date.now()}` };
        }
        case 'library_send_to_chat':
          return { attached: ids.length };
        default:
          return {};
      }
    },
  };
}
