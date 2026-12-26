// The Queue place, in two tabs. "Chats" holds the chats working now, the ones waiting for their turn
// (with their place in the line) and the ones on hold; pausing and stopping reach any chat this PC runs,
// whoever's it is. "To build" is the line of features the host builds one after another. The rows come
// straight from the host, and every action answers with the fresh queue.

import { useMemo, useState, useSyncExternalStore } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { QueueActive, QueueEntry } from '../api/generated/index.ts';
import type { ProfilesView } from '../api/profiles.ts';
import type { ProjectNode, SidebarRow } from '../api/projects.ts';
import { Place, usePlaceOpen } from '../panel/Place.tsx';
import { age } from '../sidebar/status.ts';
import { modelDisplayName, snapshotVersion as modelNamesVersion, subscribe as subscribeModelNames } from '../state/modelNames.ts';
import { Button, dropBefore, EmptyState, GroupHead, Item, ItemList, LoadingItems, PillTabs, Tile, useDragReorder, type MenuItem } from '../ui/index.ts';
import { IconGpu, IconHourglass, IconPause, IconPlay, IconPlus, IconQueue, IconStop, IconToTop } from '../ui/icons.tsx';
import { WheelMark } from '../ui/status/index.ts';
import type { QueueAction } from './api.ts';
import { AddBuild, BuildList, useBuildQueue } from './BuildQueue.tsx';
import { LineRow, PlaceNumber, queueFailed, upDown } from './LineRow.tsx';
import { activeLine, activeWait, aheadOf, backAt, moreWeekLabel, sameLine, showsProfile, waitLine } from './model.ts';
import type { QueueStore } from './store.ts';
import './queue.css';

type ChatRow = Pick<SidebarRow, 'chatId' | 'model' | 'local' | 'state'>;

export function QueuePanel({
  store,
  api,
  bus,
  projects,
  currentProjectId,
  profiles,
  chats,
  onOpen,
}: {
  store: QueueStore;
  api: Api;
  bus: EventBus;
  /** The projects a build may run in. */
  projects: readonly ProjectNode[];
  /** The open chat's project: a new build starts on it. */
  currentProjectId: string | null;
  /** The profiles of this install, to name whose chat a row is when it is someone else's. */
  profiles: ProfilesView | null;
  /** The chat list's rows: a working chat shows the model it is on now, and any wait at its model
   * server, from its row. A chat the list does not hold shows where its turn opened. */
  chats: readonly ChatRow[];
  onOpen: (chatId: string) => void;
}) {
  const open = usePlaceOpen('queue');
  const [tab, setTab] = useState<'chats' | 'build'>('chats');
  const [adding, setAdding] = useState(false);
  const summary = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const builds = useBuildQueue(api, bus, open);
  return (
    <Place
      id="queue"
      icon={<IconQueue size={15} />}
      testId="queue-panel"
      inside={adding ? { title: 'Something to build', onBack: () => setAdding(false) } : undefined}
      tools={
        !adding && (
          <>
            <PillTabs<'chats' | 'build'>
              label="Queue"
              value={tab}
              onChange={setTab}
              testId="queue-tabs"
              tabs={[
                { id: 'chats', label: 'Chats', count: summary ? summary.active.length + summary.entries.length : 0 },
                { id: 'build', label: 'To build', count: builds.entries?.filter((e) => e.state !== 'done').length ?? 0 },
              ]}
            />
            {tab === 'build' && (
              <span className="q-tools-end">
                <Button variant="primary" small onClick={() => setAdding(true)} data-testid="build-queue-add">
                  <IconPlus size={14} /> Add
                </Button>
              </span>
            )}
          </>
        )
      }
    >
      {adding ? (
        <AddBuild api={api} store={builds.store} projects={projects} currentProjectId={currentProjectId} onDone={() => setAdding(false)} />
      ) : tab === 'build' ? (
        <BuildList store={builds.store} entries={builds.entries} onOpen={onOpen} />
      ) : (
        <ChatQueue store={store} profiles={profiles} chats={chats} onOpen={onOpen} />
      )}
    </Place>
  );
}

function ChatQueue({ store, profiles, chats, onOpen }: { store: QueueStore; profiles: ProfilesView | null; chats: readonly ChatRow[]; onOpen: (chatId: string) => void }) {
  // A model's name can arrive after its row is drawn.
  useSyncExternalStore(subscribeModelNames, modelNamesVersion);
  const summary = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const byId = useMemo(() => new Map(chats.map((r) => [r.chatId, r])), [chats]);
  const now = Date.now();
  const waiting = summary?.entries.filter((e) => e.reason !== 'manual') ?? [];
  const held = summary?.entries.filter((e) => e.reason === 'manual') ?? [];

  const act = (chatId: string, action: QueueAction, more?: { beforeChatId?: string | null; weekPct?: number }) => void store.act(chatId, action, more).catch(queueFailed);
  const { rowProps, drag } = useDragReorder((from, to) => {
    const before = dropBefore(waiting, from, to);
    if (before !== undefined) act(waiting[from]!.chatId, 'move', { beforeChatId: before?.chatId ?? null });
  });

  if (!summary) return <LoadingItems />;
  if (summary.active.length === 0 && summary.entries.length === 0)
    return (
      <EmptyState icon={<IconQueue size={24} />} title="Nothing is working or waiting">
        Chats show here while they work, or while they wait for their turn.
      </EmptyState>
    );

  /** The line under a title, after the name of the profile the chat belongs to when it is not the one on screen. */
  const line = (profileId: string | null | undefined, text: string) => {
    const mine = profiles ? (profiles.activeId ?? profiles.homeId) : null;
    const name = showsProfile(profileId ?? null, mine) ? profiles?.profiles.find((p) => p.id === profileId)?.name : undefined;
    return name ? `${name} · ${text}` : text;
  };
  const stop = (chatId: string): MenuItem => ({ id: 'stop', label: 'Stop and give the message back', icon: <IconStop size={14} />, danger: true, separator: true, onSelect: () => act(chatId, 'stop') });

  const working = (a: QueueActive) => {
    const row = byId.get(a.chatId);
    const chat = row && { local: row.local, name: modelDisplayName(row.model), state: row.state };
    return (
      <Item
        key={a.chatId}
        testId="queue-active-row"
        data={{ 'data-chat-id': a.chatId }}
        lead={activeWait(chat) ? <Tile icon={<IconGpu size={15} />} tone="second" /> : <Tile icon={<WheelMark size={20} />} tone="accent" />}
        title={a.title}
        titleText={a.title}
        sub={line(a.profileId, activeLine(a.serverId, chat))}
        meta={age(a.since, now)}
        onOpen={() => onOpen(a.chatId)}
        actions={[
          { id: 'pause', icon: <IconPause size={15} />, label: 'Pause after this step', onClick: () => act(a.chatId, 'pause'), testId: 'queue-pause' },
          { id: 'stop', icon: <IconStop size={15} />, label: 'Stop now', danger: true, onClick: () => act(a.chatId, 'stop'), testId: 'queue-stop' },
        ]}
      />
    );
  };

  const waits = (e: QueueEntry, i: number) => {
    const ahead = aheadOf(summary.entries, e.chatId);
    const last = !waiting.slice(i + 1).some((o) => sameLine(o, e));
    return (
      <LineRow key={e.chatId} index={i} drag={drag} rowProps={rowProps}>
        <Item
          testId="queue-row"
          data={{ 'data-chat-id': e.chatId, 'data-reason': e.reason }}
          lead={
            <>
              <PlaceNumber n={i + 1} />
              {e.reason === 'local_cap' ? <Tile icon={<IconGpu size={15} />} tone="second" /> : <Tile icon={<IconHourglass size={15} />} tone="warn" />}
            </>
          }
          title={e.title}
          titleText={e.title}
          sub={line(e.profileId, waitLine(e, ahead, now))}
          twoLines
          onOpen={() => onOpen(e.chatId)}
          actions={[
            { id: 'top', icon: <IconToTop size={15} />, label: 'Move to the front', disabled: ahead === 0, onClick: () => act(e.chatId, 'top'), testId: 'queue-top' },
            { id: 'hold', icon: <IconPause size={15} />, label: 'Put on hold', onClick: () => act(e.chatId, 'hold'), testId: 'queue-hold' },
          ]}
          more={() => [...upDown(ahead > 0 ? () => act(e.chatId, 'up') : null, last ? null : () => act(e.chatId, 'down')), stop(e.chatId)]}
        >
          {e.nextShare != null && (
            <div className="q-more-week">
              <Button variant="secondary" small onClick={() => act(e.chatId, 'more_week', { weekPct: e.nextShare })} data-testid="queue-more-week">
                {moreWeekLabel(e.nextShare)}
              </Button>
            </div>
          )}
        </Item>
      </LineRow>
    );
  };

  return (
    <>
      {summary.claudeFull && (
        <div className="q-limit" data-tone="warn" data-testid="queue-limit">
          <IconHourglass size={15} />
          <span>
            <b>{summary.claudeUntil ? `Claude is used up until ${backAt(summary.claudeUntil, now)}.` : 'Claude is used up for now.'}</b> Local chats still run.
          </span>
        </div>
      )}
      {summary.active.length > 0 && (
        <>
          <GroupHead count={summary.active.length}>Working</GroupHead>
          <ItemList>{summary.active.map(working)}</ItemList>
        </>
      )}
      {waiting.length > 0 && (
        <>
          <GroupHead count={waiting.length}>Waiting</GroupHead>
          <ItemList>{waiting.map(waits)}</ItemList>
        </>
      )}
      {held.length > 0 && (
        <>
          <GroupHead count={held.length}>On hold</GroupHead>
          <ItemList>
            {held.map((e) => (
              <Item
                key={e.chatId}
                testId="queue-row"
                data={{ 'data-chat-id': e.chatId, 'data-reason': e.reason }}
                lead={<Tile icon={<IconPause size={15} />} tone="plain" />}
                title={e.title}
                titleText={e.title}
                sub={line(e.profileId, waitLine(e, 0, now))}
                meta={age(e.since, now)}
                off
                onOpen={() => onOpen(e.chatId)}
                actions={[{ id: 'release', icon: <IconPlay size={15} />, label: 'Carry on', onClick: () => act(e.chatId, 'release'), testId: 'queue-release' }]}
                more={() => [{ ...stop(e.chatId), separator: false }]}
              />
            ))}
          </ItemList>
        </>
      )}
    </>
  );
}
