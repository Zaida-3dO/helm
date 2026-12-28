// The Pages place: the pinned pages as cards under the project they belong to, then the ones on other
// PCs as plain items. A card's cover is drawn from the project's colour and the kind of page its title
// speaks of. Opening one shows it as a tab beside the chat; a page that has changed since it was last
// on screen says so.

import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { projectOps, type ProjectNode } from '../api/projects.ts';
import { devicesStoreFor } from '../devices/store.ts';
import { Place } from '../panel/Place.tsx';
import { displayPath } from '../panel/viewer/paths.ts';
import { profilesStoreFor } from '../profiles/store.ts';
import { useShell } from '../shell/context.ts';
import { age } from '../sidebar/status.ts';
import { Button, Dialog, EmptyState, Field, GroupHead, Item, ItemList, LoadFailed, LoadingItems, MoreButton, TextInput, Tile, projectColour, toast, type MenuItem } from '../ui/index.ts';
import { IconPage, IconChat, IconCopy, IconRename, IconToTop, IconUnpin } from '../ui/icons.tsx';
import { pageOps, type PageOps, type PinnedPage, type RemotePages } from './api.ts';
import { coverKind, groupPages, isFresh, mergePages, type PageCard } from './list.ts';
import { openPageTab, openRemotePageTab } from './open.ts';
import './pages.css';

const AGE_EVERY_MS = 60_000;
const words = (e: unknown) => (e instanceof Error ? e.message : String(e));
const failed = (text: string) => (e: unknown) => toast.show({ kind: 'error', text, detail: words(e) });
const opened = (ok: boolean) => !ok && toast.show({ kind: 'error', text: 'The panel has no room for another tab. Close one first.' });

function useProjects(): ProjectNode[] {
  const { api, bus } = useShell();
  const [projects, setProjects] = useState<ProjectNode[]>([]);
  useEffect(() => {
    let live = true;
    const read = () =>
      void projectOps(api)
        .list()
        .then((all) => live && setProjects(all))
        .catch(() => undefined);
    read();
    const off = bus.on('project', read);
    return () => {
      live = false;
      off();
    };
  }, [api, bus]);
  return projects;
}

/** Each page's own icon, asked for once per page. */
function useIcons(ops: PageOps, paths: string[]): Record<string, string | null> {
  const [icons, setIcons] = useState<Record<string, string | null>>({});
  useEffect(() => {
    const missing = [...new Set(paths)].filter((p) => !(p in icons));
    if (missing.length === 0) return;
    let live = true;
    void Promise.all(missing.map((p) => ops.icon(p).then((r) => [p, r.icon] as const, () => [p, null] as const))).then((got) => live && setIcons((cur) => ({ ...cur, ...Object.fromEntries(got) })));
    return () => {
      live = false;
    };
  }, [ops, paths, icons]);
  return icons;
}

/** A page in miniature: a heading, then lines, a chart, a calendar or tiles. */
function Cover({ title, icon }: { title: string; icon: string | null }) {
  const kind = coverKind(title);
  const cells = { calendar: 21, chart: 6, tiles: 4, lines: 4 }[kind];
  return (
    <span className="pg-cover" aria-hidden="true">
      <span className="pg-sheet" data-kind={kind}>
        {icon ? <img src={icon} alt="" /> : <i className="pg-sheet-title" />}
        <span>
          {Array.from({ length: cells }, (_, n) => (
            <i key={n} />
          ))}
        </span>
      </span>
    </span>
  );
}

function Rename({ page, onSave, onClose }: { page: PinnedPage; onSave: (title: string) => void; onClose: () => void }) {
  const [title, setTitle] = useState(page.title);
  const clean = title.trim();
  const save = () => {
    if (!clean) return;
    onClose();
    if (clean !== page.title) onSave(clean);
  };
  return (
    <Dialog
      title="Rename page"
      onClose={onClose}
      padded
      testId="pages-rename"
      footer={
        <>
          <Button variant="secondary" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="primary" disabled={!clean} onClick={save}>
            Rename
          </Button>
        </>
      }
    >
      <Field label="Name">{(ids) => <TextInput {...ids} autoFocus value={title} maxLength={160} onChange={(e) => setTitle(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && save()} />}</Field>
    </Dialog>
  );
}

export function PagesPlace({ pages, error, profileId, onRetry }: { pages: PinnedPage[] | null; error: string | null; profileId?: string | null; onRetry: () => void }) {
  const shell = useShell();
  const { api, bus } = shell;
  const ops = useMemo(() => pageOps(api), [api]);
  const [remote, setRemote] = useState<RemotePages[]>([]);
  const [renaming, setRenaming] = useState<PinnedPage | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const projects = useProjects();
  const chats = useSyncExternalStore(shell.store.subscribe, () => shell.store.chatList());

  // The other PCs are asked when the place opens, not on every change here.
  useEffect(() => {
    let live = true;
    ops
      .devicePages()
      .then((r) => live && setRemote(r.devices))
      .catch(() => undefined);
    const t = setInterval(() => setNow(Date.now()), AGE_EVERY_MS);
    return () => {
      live = false;
      clearInterval(t);
    };
  }, [ops]);

  const away = useMemo(() => {
    const personId = profilesStoreFor(api, bus).snapshot.view?.profiles.find((p) => p.id === profileId)?.hubPersonId ?? null;
    return mergePages([], remote, devicesStoreFor(api, bus).snapshot.list, personId).rows;
  }, [api, bus, remote, profileId]);
  const groups = useMemo(() => groupPages(pages ?? [], chats, projects), [pages, chats, projects]);
  const icons = useIcons(ops, useMemo(() => (pages ?? []).map((p) => p.path), [pages]));

  const unpin = useCallback(
    (p: PinnedPage) => {
      void ops
        .unpin(p.id)
        .then(() =>
          toast.show({
            kind: 'undo',
            text: `Unpinned ${p.title}`,
            action: { label: 'Undo', run: () => void ops.pin(p.path, { title: p.title, chatId: p.chatId, profileId: p.profileId }).catch(failed(`${p.title} could not be pinned again`)) },
          }),
        )
        .catch(failed(`${p.title} could not be unpinned`));
    },
    [ops],
  );

  const more = (p: PinnedPage, first: PinnedPage) => (): MenuItem[] => [
    { id: 'rename', label: 'Rename', icon: <IconRename size={14} />, onSelect: () => setRenaming(p) },
    { id: 'first', label: 'Move to the front', icon: <IconToTop size={14} />, disabled: p.id === first.id, onSelect: () => void ops.pinMove(p.id, first.id).catch(failed(`${p.title} could not be moved`)) },
    { id: 'path', label: 'Copy its path', icon: <IconCopy size={14} />, onSelect: () => void navigator.clipboard.writeText(displayPath(p.path)).catch(failed('The path could not be copied')) },
    { id: 'unpin', label: 'Unpin', icon: <IconUnpin size={14} />, separator: true, onSelect: () => unpin(p) },
  ];

  const card = ({ page: p, chat }: PageCard, first: PinnedPage) => (
    <div key={p.id} className="pg-card" data-testid="pages-card">
      <Cover title={p.title} icon={icons[p.path] ?? null} />
      {isFresh(p) && <span className="pg-fresh">Updated</span>}
      <div className="pg-card-foot">
        <button type="button" className="pg-card-open" title={p.title} data-testid="pages-row" onClick={() => opened(openPageTab(p.path))}>
          <b>{p.title}</b>
          <small>{[chat?.title, age(p.changedAt ?? p.pinnedAt, now)].filter(Boolean).join(' · ')}</small>
        </button>
        <span className="pg-card-acts">
          {chat && (
            <Button variant="icon" label="Open its chat" data-testid="pages-chat" onClick={() => shell.chooseChat(chat.id)}>
              <IconChat size={15} />
            </Button>
          )}
          <MoreButton items={more(p, first)} />
        </span>
      </div>
    </div>
  );

  const body = () => {
    if (error && pages === null) return <LoadFailed what="The pinned pages" why={error} onRetry={onRetry} />;
    if (pages === null) return <LoadingItems />;
    if (pages.length === 0 && away.length === 0) {
      return (
        <EmptyState icon={<IconPage size={24} />} title="No pages yet" testId="pages-empty">
          When a chat makes a page, pin it and it stays here.
        </EmptyState>
      );
    }
    return (
      <div className="pg-page">
        {groups.map((g) => (
          <section key={g.id} data-tone="project" style={{ '--t': g.colour ? projectColour(g.colour) : 'var(--accent)' } as React.CSSProperties} data-testid="pages-group">
            <GroupHead>{g.name}</GroupHead>
            <div className="pg-cards">{g.cards.map((c) => card(c, pages[0]!))}</div>
          </section>
        ))}
        {away.length > 0 && (
          <section>
            <GroupHead>Other PCs</GroupHead>
            <ItemList>
              {away.map(({ page: p, device, otherPerson }) => (
                <Item
                  key={`${device!.uid}:${p.id}`}
                  testId="pages-remote-row"
                  lead={<Tile icon={<IconPage size={16} />} tone="plain" />}
                  title={p.title}
                  titleText={`${p.title}\n${displayPath(p.path)}`}
                  sub={`On ${device!.name}${otherPerson ? ", someone else's" : ''}`}
                  meta={age(p.changedAt ?? p.pinnedAt, now)}
                  onOpen={() => opened(openRemotePageTab(device!.uid, p))}
                />
              ))}
            </ItemList>
          </section>
        )}
      </div>
    );
  };

  return (
    <Place id="pages" icon={<IconPage size={15} />} count={(pages?.length ?? 0) + away.length} testId="pages-list">
      {body()}
      {renaming && (
        <Rename page={renaming} onClose={() => setRenaming(null)} onSave={(title) => void ops.pin(renaming.path, { title, profileId: renaming.profileId }).catch(failed(`${renaming.title} could not be renamed`))} />
      )}
    </Place>
  );
}
