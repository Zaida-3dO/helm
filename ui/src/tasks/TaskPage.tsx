// One task: what state it is in, what it is about, what is left, the chats on it, and, folded, its
// history and evidence, read when they are opened. Its chats are Helm's own links; nothing is written
// to the board.

import { useEffect, useState, useSyncExternalStore, type ReactNode } from 'react';
import type { ArtifactEntry, HistoryEntry } from '../api/board.ts';
import { remoteChatOps } from '../api/devices.ts';
import { itemLinkOps } from '../api/itemlinks.ts';
import type { ChatRecord } from '../api/types.ts';
import { Markdown } from '../markdown/index.ts';
import { useShell } from '../shell/context.ts';
import { age, isBusy } from '../sidebar/status.ts';
import { Button, Chip, GroupHead, Item, ItemList, LoadFailed, LoadingItems, Tile } from '../ui/index.ts';
import { IconChat, IconChevronRight, IconRocket } from '../ui/icons.tsx';
import { WheelMark } from '../ui/status/index.ts';
import { priorityOf, safeHttpUrl, stateOf } from './model.ts';
import { PRIORITY_LABEL, PriorityBars, startChatOn } from './parts.tsx';
import type { TasksStore } from './store.ts';
import type { Section, TaskStore } from './task.ts';

function when(iso: string): string {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
}

/** A link as a link when it is plain http(s); anything else is inert text with its raw value. */
function LinkChip({ label, url }: { label: string; url: string }) {
  const safe = safeHttpUrl(url);
  return safe ? (
    <a href={safe} target="_blank" rel="noreferrer noopener" className="tk-link">
      {label}
    </a>
  ) : (
    <span className="tk-link-inert">
      {label} · {url}
    </span>
  );
}

/** The chats linked to a task, its main chat first; null while they are read. */
function useLinkedChats(itemId: string): ChatRecord[] | null {
  const { api, bus, ops } = useShell();
  const [chats, setChats] = useState<ChatRecord[] | null>(null);
  useEffect(() => {
    let live = true;
    const read = async () => {
      const [here, far] = await Promise.all([
        itemLinkOps(api)
          .forItem(itemId)
          .catch(() => []),
        // Chats on other PCs are linked there; without a hub there are none to ask about.
        remoteChatOps(api)
          .itemLinksForItem(itemId)
          .then((r) => r.links ?? [])
          .catch(() => []),
      ]);
      const links = [...here, ...far.filter((f) => !here.some((h) => h.chatId === f.chatId))];
      const got = await Promise.allSettled([...links].sort((a, b) => Number(b.isMain) - Number(a.isMain)).map((l) => ops.get(l.chatId)));
      if (live) setChats(got.flatMap((r) => (r.status === 'fulfilled' ? [r.value.chat] : [])));
    };
    void read();
    const off = bus.on('item_links', (ev) => {
      const ids = ev.itemIds;
      if (Array.isArray(ids) && !ids.includes(itemId)) return;
      void read();
    });
    // A link changed on another PC: only when the change was about this item. An older Helm
    // names no items, and the page reads as it always did.
    const offFar = bus.on('devices_item_links', (ev) => {
      const ids = ev.itemIds;
      if (Array.isArray(ids) && !ids.includes(itemId)) return;
      void read();
    });
    return () => {
      live = false;
      off();
      offFar();
    };
  }, [api, bus, ops, itemId]);
  return chats;
}

export function TaskPage({ store }: { store: TasksStore }) {
  const task = store.task!;
  const shell = useShell();
  const d = useSyncExternalStore(task.subscribe, task.snapshot);
  const chats = useLinkedChats(task.id);
  const item = d.item;
  if (!item) {
    if (d.error) return <LoadFailed what="This task" why={d.error} onRetry={() => void task.loadItem()} />;
    return (
      <div className="tk-page">
        <LoadingItems />
      </div>
    );
  }
  const state = stateOf(item);
  const priority = priorityOf(item.priority);
  const why = item.blockedReason ?? item.pauseReason;
  const now = Date.now();
  return (
    <article className="tk-page" data-testid="task-page" data-item-id={d.id}>
      <h2 className="tk-title">{item.title}</h2>
      <div className="tk-chips">
        <Chip tone={state.tone}>{state.label}</Chip>
        {priority && <Chip icon={<PriorityBars priority={item.priority} />}>{PRIORITY_LABEL[priority]}</Chip>}
      </div>
      {why && <p className="tk-why">{why}</p>}
      {d.checkpoint && <p className="tk-latest">{d.checkpoint}</p>}
      <div className="tk-body" data-testid="task-body">
        {item.body?.trim() ? <Markdown text={item.body} /> : <p className="tk-none">No description.</p>}
      </div>
      {(item.links ?? []).length > 0 && (
        <div className="tk-links">
          {item.links!.map((l, i) => (
            <LinkChip key={`${l.key}${i}`} label={l.key} url={l.url} />
          ))}
        </div>
      )}

      {(d.loops.items.length > 0 || d.loops.error) && (
        <section data-testid="task-section" data-section="loops">
          <GroupHead count={d.loops.total ?? undefined}>Left to do</GroupHead>
          {d.loops.items.length > 0 && (
            <ul className="tk-left">
              {d.loops.items.map((l) => (
                <li key={l.loopId}>
                  {d.loopText[l.loopId] ?? l.text}
                  {l.textTruncated && d.loopText[l.loopId] === undefined && (
                    <Button variant="text" onClick={() => void task.loadLoopText(l.loopId)}>
                      Show all of it
                    </Button>
                  )}
                </li>
              ))}
            </ul>
          )}
          <SectionEnd section={d.loops} onMore={() => void task.loadSection('loops')} />
        </section>
      )}

      <section>
        <GroupHead
          end={
            <Button small variant={chats?.length === 0 ? 'primary' : 'secondary'} data-testid="task-start-chat" onClick={() => void startChatOn(store.reader, { id: d.id, title: item.title })}>
              <IconRocket size={14} />
              Start a chat on this
            </Button>
          }
        >
          Chats on this
        </GroupHead>
        {chats && chats.length > 0 && (
          <ItemList>
            {chats.map((c) => (
              <Item
                key={c.id}
                testId="task-chat"
                lead={isBusy(c.status) ? <Tile icon={<WheelMark size={18} state="working" simple />} /> : <Tile icon={<IconChat size={16} />} />}
                title={c.title}
                titleText={c.title}
                sub={isBusy(c.status) ? 'Working' : c.archived ? 'Archived' : undefined}
                meta={age(c.lastActivityAt, now)}
                onOpen={() => shell.chooseChat(c.id)}
              />
            ))}
          </ItemList>
        )}
        {chats?.length === 0 && <p className="tk-none">None yet.</p>}
      </section>

      <Fold title="History" section={d.history} task={task} name="history">
        {(e: HistoryEntry) => (
          <>
            <div>{e.headline?.trim() || eventName(e.type)}</div>
            <time>{when(e.ts)}</time>
            {e.body && <div className="tk-entry-body">{e.body}</div>}
          </>
        )}
      </Fold>
      <Fold title="Evidence" section={d.evidence} task={task} name="evidence">
        {(a: ArtifactEntry) => (
          <>
            <div>
              {eventName(a.kind)}
              {a.verdict ? ` · ${a.verdict}` : ''}
            </div>
            <time>{when(a.createdAt)}</time>
            {(a.body ?? a.bodyPreview) && <div className="tk-entry-body">{a.body ?? a.bodyPreview}</div>}
            {a.ref && <LinkChip label="Open it" url={a.ref} />}
          </>
        )}
      </Fold>
    </article>
  );
}

/** The board's `state_changed` as "State changed". */
const eventName = (type: string): string => {
  const t = type.replace(/_/g, ' ');
  return t.charAt(0).toUpperCase() + t.slice(1);
};

/** A section that stays shut, and unread, until it is opened. */
function Fold<T>({ title, name, section, task, children }: { title: string; name: 'history' | 'evidence'; section: Section<T>; task: TaskStore; children: (entry: T) => ReactNode }) {
  return (
    <details className="tk-fold" data-testid="task-section" data-section={name} onToggle={(e) => e.currentTarget.open && !section.started && void task.loadSection(name)}>
      <summary>
        <IconChevronRight size={14} />
        {title}
        {section.total !== null && <span className="tk-none tabular">{section.items.length < section.total ? `${section.items.length} of ${section.total}` : section.total}</span>}
      </summary>
      {section.items.map((it, i) => (
        <div className="tk-entry" key={i}>
          {children(it)}
        </div>
      ))}
      {section.started && section.items.length === 0 && !section.error && !section.loading && <p className="tk-none">Nothing yet.</p>}
      <SectionEnd section={section} onMore={() => void task.loadSection(name)} />
    </details>
  );
}

function SectionEnd({ section, onMore }: { section: Section<unknown>; onMore: () => void }) {
  return (
    <>
      {section.error && (
        <p className="tk-error" role="alert">
          {section.error}
        </p>
      )}
      {(section.nextCursor || section.error || section.loading) && (
        <Button variant="text" disabled={section.loading} onClick={onMore}>
          {section.loading ? 'Loading…' : section.error ? 'Try again' : 'Show more'}
        </Button>
      )}
    </>
  );
}
