// The "To build" tab: features the host builds one after another, each in a chat of its own that it
// starts when the one before it settles, and the form that adds one to the end of the line.

import { useEffect, useMemo, useState, useSyncExternalStore } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { BuildQueueEntry, ModelCatalogue } from '../api/generated/index.ts';
import { chatOps } from '../api/ops.ts';
import type { ProjectNode } from '../api/projects.ts';
import { visibleLocal } from '../composer/modelEffort.ts';
import { age } from '../sidebar/status.ts';
import { modelDisplayName } from '../state/modelNames.ts';
import { Button, dropBefore, EmptyState, Field, Item, ItemList, LoadingItems, Picker, TextArea, TextInput, Tile, useDragReorder, type MenuItem } from '../ui/index.ts';
import { IconPause, IconPlay, IconRocket, IconSuccess, IconToTop, IconX } from '../ui/icons.tsx';
import { WheelMark } from '../ui/status/index.ts';
import { buildQueueOps } from './api.ts';
import { LineRow, PlaceNumber, queueFailed, upDown } from './LineRow.tsx';
import { buildGroups, buildLine } from './model.ts';
import { BuildQueueStore } from './store.ts';

const nothing = () => () => undefined;

/** The build queue while the place is open; the host says when the line moves. */
export function useBuildQueue(api: Api, bus: EventBus, open: boolean): { store: BuildQueueStore; entries: BuildQueueEntry[] | null } {
  const store = useMemo(() => new BuildQueueStore(buildQueueOps(api)), [api]);
  const entries = useSyncExternalStore(open ? store.subscribe : nothing, store.getSnapshot);
  useEffect(() => (open ? bus.on('build_queue_changed', () => store.refresh()) : undefined), [bus, store, open]);
  return { store, entries };
}

export function BuildList({ store, entries, onOpen }: { store: BuildQueueStore; entries: BuildQueueEntry[] | null; onOpen: (chatId: string) => void }) {
  const { running, line, done } = useMemo(() => buildGroups(entries ?? []), [entries]);
  const act = (run: Promise<unknown>) => void run.catch(queueFailed);
  const { rowProps, drag } = useDragReorder((from, to) => {
    const before = dropBefore(line, from, to);
    if (before !== undefined) act(store.move(line[from]!.id, before?.id ?? null));
  });
  const now = Date.now();

  if (!entries) return <LoadingItems />;
  if (entries.length === 0)
    return (
      <EmptyState icon={<IconRocket size={24} />} title="Nothing to build">
        Add features here and they are built one after another, each in its own chat.
      </EmptyState>
    );

  const common = (e: BuildQueueEntry) => ({
    testId: 'build-queue-row',
    data: { 'data-entry-id': e.id, 'data-state': e.state },
    title: e.title,
    titleText: e.title,
    sub: [buildLine(e), e.model && modelDisplayName(e.model)].filter(Boolean).join(' · '),
    onOpen: e.chatId ? () => onOpen(e.chatId!) : undefined,
  });
  const remove = (e: BuildQueueEntry): MenuItem => ({ id: 'remove', label: 'Take off the list', icon: <IconX size={14} />, danger: true, onSelect: () => act(store.remove(e.id)) });
  const hold = (e: BuildQueueEntry) => ({ id: 'hold', label: 'Put on hold', onClick: () => act(store.pause(e.id)), testId: 'build-queue-hold', icon: <IconPause size={15} /> });

  return (
    <ItemList>
      {running.map((e) => (
        <Item key={e.id} {...common(e)} lead={<Tile icon={<WheelMark size={20} />} tone="accent" />} meta={e.startedAt ? age(e.startedAt, now) : undefined} actions={[hold(e)]} more={() => [remove(e)]} />
      ))}
      {line.map((e, i) => (
        <LineRow key={e.id} index={i} drag={drag} rowProps={rowProps}>
          <Item
            {...common(e)}
            off={e.state === 'paused'}
            lead={
              <>
                <PlaceNumber n={i + 1} />
                <Tile icon={e.state === 'paused' ? <IconPause size={15} /> : <IconRocket size={15} />} tone={e.state === 'paused' ? 'plain' : 'second'} />
              </>
            }
            meta={e.state === 'paused' ? 'On hold' : undefined}
            actions={[
              { id: 'top', icon: <IconToTop size={15} />, label: 'Move to the front', disabled: i === 0, onClick: () => act(store.move(e.id, line[0]!.id)), testId: 'build-queue-top' },
              e.state === 'paused' ? { id: 'resume', icon: <IconPlay size={15} />, label: 'Carry on', onClick: () => act(store.resume(e.id)), testId: 'build-queue-resume' } : hold(e),
            ]}
            more={() => [
              ...upDown(i > 0 ? () => act(store.move(e.id, line[i - 1]!.id)) : null, i < line.length - 1 ? () => act(store.move(e.id, line[i + 2]?.id ?? null)) : null),
              { ...remove(e), separator: true },
            ]}
          />
        </LineRow>
      ))}
      {done.map((e) => (
        <Item key={e.id} {...common(e)} lead={<Tile icon={<IconSuccess size={15} />} tone="ok" />} meta={e.finishedAt ? age(e.finishedAt, now) : undefined} more={() => [remove(e)]} />
      ))}
    </ItemList>
  );
}

/** A build's chat needs a folder to work in: a folder project, or a board that has one. */
const canBuild = (p: ProjectNode) => !p.archived && !p.closed && (p.kind === 'folder' ? !!p.path : p.primaryFolderProjectId != null);

export function AddBuild({ api, store, projects, currentProjectId, onDone }: { api: Api; store: BuildQueueStore; projects: readonly ProjectNode[]; currentProjectId: string | null; onDone: () => void }) {
  const places = useMemo(() => projects.filter(canBuild), [projects]);
  const [title, setTitle] = useState('');
  const [brief, setBrief] = useState('');
  const [itemId, setItemId] = useState('');
  const [picked, setPicked] = useState(currentProjectId);
  const [model, setModel] = useState('');
  const [busy, setBusy] = useState(false);
  const [catalogue, setCatalogue] = useState<ModelCatalogue | null>(null);
  const projectId = (places.find((p) => p.id === picked) ?? places[0])?.id ?? null;

  useEffect(() => {
    let live = true;
    // Without the list the form still offers the usual model.
    void chatOps(api)
      .catalogue()
      .then((c) => live && setCatalogue(c))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [api]);

  const ready = title.trim() !== '' && (brief.trim() !== '' || itemId.trim() !== '') && projectId !== null;
  const add = () => {
    if (!ready) return;
    setBusy(true);
    store
      .add({ title: title.trim(), projectId, ...(brief.trim() && { brief: brief.trim() }), ...(itemId.trim() && { itemId: itemId.trim() }), ...(model && { model }) })
      .then(onDone, queueFailed)
      .finally(() => setBusy(false));
  };

  return (
    <form
      className="q-add"
      data-testid="build-queue-form"
      onSubmit={(e) => {
        e.preventDefault();
        add();
      }}
    >
      <Field label="Name">{(ids) => <TextInput {...ids} autoFocus value={title} onChange={(e) => setTitle(e.target.value)} data-testid="build-queue-add-title" />}</Field>
      <Field label="What to build">{(ids) => <TextArea {...ids} rows={6} value={brief} onChange={(e) => setBrief(e.target.value)} data-testid="build-queue-add-brief" />}</Field>
      <Field label="Board task id" hint="Only needed when what to build is written there.">
        {(ids) => <TextInput {...ids} value={itemId} onChange={(e) => setItemId(e.target.value)} data-testid="build-queue-add-item" />}
      </Field>
      <div className="q-add-pair">
        <Field label="Project" error={places.length === 0 ? 'No project here has a folder to build in. Add one in Tasks first.' : undefined}>
          {() => <Picker value={projectId} options={places.map((p) => ({ value: p.id, title: p.name }))} onChange={setPicked} label="Project" searchable={places.length > 8} disabled={places.length === 0} testId="build-queue-add-project" />}
        </Field>
        <Field label="Model">
          {() => (
            <Picker
              value={model}
              options={[
                { value: '', title: 'The usual one' },
                ...(catalogue?.models ?? []).map((m) => ({ value: m.id, title: m.name })),
                ...visibleLocal(catalogue?.local).map((m) => ({ value: m.id, title: m.name, subtitle: m.server })),
              ]}
              onChange={setModel}
              label="Model"
              testId="build-queue-add-model"
            />
          )}
        </Field>
      </div>
      <div className="q-add-end">
        <Button variant="secondary" onClick={onDone}>
          Cancel
        </Button>
        <Button variant="primary" type="submit" disabled={!ready} busy={busy} data-testid="build-queue-add-save">
          Add to the queue
        </Button>
      </div>
    </form>
  );
}
