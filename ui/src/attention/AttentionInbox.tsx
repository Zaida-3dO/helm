// The Needs attention place: the chats that need the person, grouped by what they wait for —
// asking, may be stuck, finished but not opened, marked unread — and the answers the gate has
// already made for them. A short question or a plain approval is answered on its row when the row
// shows all of it; the rest open the chat, where the card does. What a row can be answered with is
// read from the chat itself when the list is drawn, so the host's summary stays what it is: the
// badge and the groups.
// Approve uses the same settle guard as the ask card.

import { useEffect, useMemo, useState, type ReactNode } from 'react';
import type { AttentionSummary } from '../api/types.ts';
import type { ConsentRequest } from '../api/consent.ts';
import { consentOps } from '../api/consent.ts';
import type { Interaction } from '../api/types.ts';
import { chatOps } from '../api/ops.ts';
import { Place } from '../panel/Place.tsx';
import { useShell } from '../shell/context.ts';
import {
  Button,
  EmptyState,
  Field,
  GroupHead,
  Item,
  ItemList,
  LoadingItems,
  PillTabs,
  SettingRow,
  Switch,
  TextArea,
  TextInput,
  Tile,
  toast,
  type ItemAction,
  type MenuItem,
} from '../ui/index.ts';
import {
  IconChat,
  IconCheck,
  IconClock,
  IconFlag,
  IconHand,
  IconInfo,
  IconMute,
  IconPlan,
  IconPlay,
  IconRefresh,
  IconShield,
  IconSliders,
  IconSparkles,
  IconUndo,
  IconWarning,
} from '../ui/icons.tsx';
import { StarMark } from '../ui/status/index.ts';
import { agentKind, expiresIn, optionAnswer } from '../ask/model.ts';
import { inertLines, summaryParts } from '../ask/inert.ts';
import { useSettle } from '../ask/useSettle.ts';
import {
  answersInRow,
  askerOf,
  askLine,
  failedChecks,
  finishedRows,
  inboxRows,
  mutedKindLabel,
  mutedRows,
  parseDelayMinutes,
  priorityFor,
  RESUME_TEXT,
  snoozeChoices,
  triageKindFor,
  type InboxRow,
  type TriageSettings,
} from './model.ts';
import { gateOps } from '../gatekeeper/api.ts';
import { agoText, reviewParts } from '../gatekeeper/model.ts';
import type { GateAsk } from '../gatekeeper/types.ts';
import './attention.css';

export interface AttentionActions {
  markAddressed: (chatId: string) => Promise<unknown>;
  snooze: (chatId: string, until: number | null) => Promise<unknown>;
  /** Whether the idle check is on, and a way to switch it. */
  /** Check a chat again whose idle check gave up. */
  triageRetry?: (chatId: string) => Promise<unknown>;
  /** Send a stalled chat a short message asking it to carry on. */
  resume?: (chatId: string, text: string) => Promise<unknown>;
  triageEnabled: () => Promise<boolean>;
  setTriageEnabled: (enabled: boolean) => Promise<unknown>;
  /** The alert delay and the custom prompt, read and saved together with the switch. */
  triageSettings?: () => Promise<TriageSettings>;
  setTriageSettings?: (s: TriageSettings) => Promise<unknown>;
}

/** Another computer's chat that waits on the person: shown read only, opening it as its one action. */
export interface RemoteInboxCard {
  chatId: string;
  title: string;
  why: string;
}

export interface AttentionInboxProps {
  summary: AttentionSummary | null;
  /** The other PCs' chats that wait on the person; the Flagged tile counts them too. */
  remote?: readonly RemoteInboxCard[];
  /** The name of the PC such a chat runs on. */
  remoteName?: (chatId: string) => string | undefined;
  ops: AttentionActions;
  onOpen: (chatId: string) => void;
}

type InboxTab = 'needs' | 'decided';

/** What a row's chat holds that can be answered from here: its own pending question or approval,
 *  or an Allow request the host holds for it. `failed` says both reads failed, so the row falls
 *  back to the plain one. */
interface LiveAsk {
  /** The chat that asked: the row's own, or one that works under it. */
  chatId: string;
  interaction?: Interaction;
  consent?: ConsentRequest;
  failed?: boolean;
}

/** The asks behind the "Asking you" rows, read per chat and kept current: again on every new
 *  summary, on every consent event, and after an answer (which takes the card away). */
function useLiveAsks(rows: readonly { chatId: string; asker: string }[], revision: number) {
  const { api, bus } = useShell();
  const key = rows.map((r) => `${r.chatId}/${r.asker}`).join(',');
  const [state, setState] = useState<{ map: ReadonlyMap<string, LiveAsk>; loading: boolean }>({ map: new Map(), loading: false });
  const [tick, setTick] = useState(0);
  useEffect(() => bus.on('consent', () => setTick((t) => t + 1)), [bus]);
  useEffect(() => {
    const ids = key ? key.split(',').map((k) => k.split('/') as [string, string]) : [];
    if (ids.length === 0) {
      setState({ map: new Map(), loading: false });
      return;
    }
    let live = true;
    setState((s) => ({ ...s, loading: true }));
    const now = Date.now();
    const reads = ids.map(async ([row, id]): Promise<readonly [string, LiveAsk]> => {
      const ask: LiveAsk = { chatId: id };
      const [got, consents] = await Promise.allSettled([chatOps(api).get(id), consentOps(api).list(id)]);
      if (got.status === 'fulfilled') {
        const worth = got.value.thread.interactions.filter(
          (i) => i.attention === 'question' || i.attention === 'approval' || i.attention === 'plan' || i.attention === 'trust',
        );
        // The card the chat's own badge counts: the first waiting one; a card the gate is still
        // holding comes last, and says so.
        ask.interaction = worth.find((i) => i.gate?.state !== 'checking') ?? worth.find((i) => i.gate?.state === 'checking');
      }
      if (consents.status === 'fulfilled') {
        const pending = Array.isArray(consents.value.pending) ? consents.value.pending : [];
        ask.consent = pending.find((c) => c.expiresAt > now);
      }
      if (got.status === 'rejected' && consents.status === 'rejected') ask.failed = true;
      return [row, ask] as const;
    });
    void Promise.all(reads).then((pairs) => {
      if (live) setState({ map: new Map(pairs), loading: false });
    });
    return () => {
      live = false;
    };
  }, [api, key, revision, tick]);
  return { asks: state.map, loading: state.loading, reload: () => setTick((t) => t + 1) };
}

/** One "Asking you" row: the chat's title until its ask is read, then the question or the approval
 *  itself, with the answer's buttons under it when this row shows all of it, else the way to the card. */
function AskRow({ row, live, busy, onOpen, act, reload }: { row: InboxRow; live: LiveAsk | undefined; busy: boolean; onOpen: (chatId: string) => void; act: (chatId: string, f: () => Promise<unknown>) => Promise<void>; reload: () => void }) {
  const { api } = useShell();
  const i = live?.interaction;
  const c = live?.consent;
  const checking = i?.gate?.state === 'checking';
  const options = i?.options ?? [];
  const kind = i ? agentKind(i) : null;
  const answerHere = answersInRow({ interaction: i, consent: c });
  const asker = live?.chatId ?? row.chatId;
  const settle = useSettle(`${asker}:${i?.id ?? c?.id ?? ''}`);

  const title = i
    ? askLine(i) || row.title
    : c
      ? inertLines(summaryParts(c).title).join(' ') || row.title
      : row.title;
  const sub = [row.project];
  if (checking) sub.push('Helm is checking whether it can answer this');
  // The expiry belongs to the row when the Allow request is what it answers; a chat's own card
  // speaks for itself.
  if (!i && c) {
    const exp = expiresIn(c.expiresAt, Date.now());
    if (exp) sub.push(exp);
  }
  if (!answerHere || asker !== row.chatId) sub.push(row.reason);

  const TileGlyph = i
    ? kind === 'question'
      ? IconChat
      : kind === 'plan'
        ? IconPlan
        : IconShield
    : c
      ? IconShield
      : row.kind === 'question'
        ? IconChat
        : row.kind === 'plan'
          ? IconPlan
          : row.kind === 'approval'
            ? IconShield
            : IconFlag;

  const decide = (allow: boolean) =>
    void act(row.chatId, async () => {
      if (i) await chatOps(api).answer(asker, i.id, { confirmed: allow });
      else if (c) await consentOps(api).decide({ requestId: c.id, decision: allow ? 'allow' : 'deny', grantMinutes: null, note: null });
      reload();
    });

  const buttons: ReactNode[] = [];
  // A question that takes several answers is ticked in the chat: one button here would send one.
  const several = i?.multiSelect === true && options.length > 0;
  if (answerHere && i && kind === 'question' && !several) {
    options.forEach((o, n) => {
      const id = `opt:${n}`;
      buttons.push(
        <Button
          key={id}
          small
          variant={n === 0 ? 'primary' : 'secondary'}
          ref={settle.slot(id)}
          data-testid="attention-option"
          data-option={o}
          title={i.optionDescriptions?.[n]}
          disabled={busy}
          onClick={(e) =>
            settle.counts(e, id) &&
            void act(row.chatId, async () => {
              await chatOps(api).answer(asker, i.id, optionAnswer('question', o));
              reload();
            })
          }
        >
          {o}
        </Button>,
      );
    });
    if (i.allowOther) {
      buttons.push(
        <Button key="other" small variant="ghost" data-testid="attention-option-other" disabled={busy} onClick={() => onOpen(row.chatId)}>
          Something else…
        </Button>,
      );
    }
  }
  if (answerHere && (i || c) && kind !== 'question') {
    buttons.push(
      <Button
        key="allow"
        small
        variant="primary"
        ref={settle.slot('allow')}
        data-testid="attention-approve"
        disabled={busy}
        onKeyDown={(e) => e.key === 'Enter' && e.preventDefault()}
        onClick={(e) => settle.counts(e, 'allow') && decide(true)}
      >
        Approve
      </Button>,
      <Button key="deny" small variant="secondary" ref={settle.slot('deny')} data-testid="attention-deny" disabled={busy} onClick={(e) => settle.counts(e, 'deny') && decide(false)}>
        Deny
      </Button>,
    );
  }
  if ((!answerHere || several) && (i || c) && !checking) {
    buttons.push(
      <Button key="open" small variant="secondary" data-testid="attention-review" onClick={() => onOpen(row.chatId)}>
        {kind === 'question' ? 'Answer in the chat' : 'Review in the chat'}
      </Button>,
    );
  }

  return (
    <Item
      testId="attention-card"
      data={{ 'data-chat-id': row.chatId, 'data-group': row.group, 'data-answer': answerHere ? 'inline' : live?.failed ? 'failed' : 'open' }}
      mark="accent"
      lead={<Tile icon={<TileGlyph size={15} />} tone="accent" />}
      title={title}
      titleText={title}
      sub={sub.join(' · ')}
      twoLines={!answerHere}
      onOpen={() => onOpen(row.chatId)}
    >
      {buttons.length > 0 && (
        <div className="att-ask-btns" ref={settle.box}>
          {buttons}
        </div>
      )}
    </Item>
  );
}

/** One "May be stuck" row: the reason in one or two lines, then carry on, clear, and the snooze
 *  times under "Remind me later". */
function StuckRow({ row, summary, busy, ops, onOpen, act }: { row: InboxRow; summary: AttentionSummary | null; busy: boolean; ops: AttentionActions; onOpen: (chatId: string) => void; act: (chatId: string, f: () => Promise<unknown>) => Promise<void> }) {
  const carryOn = row.group === 'stalled' && triageKindFor(summary, row.chatId) === 'stalled' && !!ops.resume;
  const actions: ItemAction[] = [];
  if (carryOn) {
    actions.push({
      id: 'resume',
      icon: <IconPlay size={15} />,
      label: 'Tell it to carry on',
      onClick: () => void act(row.chatId, () => ops.resume!(row.chatId, RESUME_TEXT)),
      testId: 'triage-resume',
      disabled: busy,
    });
  }
  actions.push({
    id: 'clear',
    icon: <IconCheck size={15} />,
    label: 'Clear',
    onClick: () => void act(row.chatId, () => ops.markAddressed(row.chatId)),
    testId: 'attention-clear',
    disabled: busy,
  });
  const priority = row.group === 'flagged' ? priorityFor(summary, row.chatId) : null;
  return (
    <Item
      testId="attention-card"
      data={{ 'data-chat-id': row.chatId, 'data-group': row.group }}
      mark="warn"
      lead={<Tile icon={<IconFlag size={15} />} tone="warn" />}
      title={row.title || 'Untitled'}
      titleText={row.title}
      sub={
        <>
          {row.project && `${row.project} · `}
          {priority && (
            <>
              <span data-testid="triage-priority" data-priority={priority}>
                {priority === 'high' ? 'High priority' : 'Normal priority'}
              </span>
              {' · '}
            </>
          )}
          {row.reason}
        </>
      }
      twoLines
      onOpen={() => onOpen(row.chatId)}
      actions={actions}
      more={() => [
        {
          id: 'snooze',
          label: 'Remind me later',
          icon: <IconClock size={14} />,
          submenu: snoozeChoices(new Date()).map((c) => ({
            id: `snooze:${c.id}`,
            label: c.label,
            shortcut: c.when,
            onSelect: () => void act(row.chatId, () => ops.snooze(row.chatId, c.until)),
          })),
        },
      ]}
    />
  );
}

export function AttentionInbox({ summary, remote = [], remoteName, ops, onOpen }: AttentionInboxProps) {
  const [tab, setTab] = useState<InboxTab>('needs');
  // The idle-check settings are one level down, opened from the header's icon.
  const [settingsOpen, setSettingsOpen] = useState(false);
  // Null until the setting is read; the host's rows stand until then.
  const [triageOn, setTriageOn] = useState<boolean | null>(null);
  const rows = inboxRows(summary, { flagged: triageOn !== false });
  const done = finishedRows(summary);
  // Chats whose idle check gave up (each with Retry), and muted chats holding something: neither is counted.
  const failed = failedChecks(summary, triageOn !== false);
  const muted = mutedRows(summary);
  useEffect(() => {
    let live = true;
    ops
      .triageEnabled()
      .then((on) => live && setTriageOn(on))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [ops]);
  const switchTriage = (on: boolean) => {
    setTriageOn(on);
    ops.setTriageEnabled(on).catch((e) => {
      setTriageOn(!on);
      toast.show({ kind: 'error', text: `The idle-chat check was not switched: ${String((e as Error)?.message ?? e)}` });
    });
  };
  // The delay and prompt as typed, and as last saved.
  const [saved, setSaved] = useState<TriageSettings | null>(null);
  const [delayText, setDelayText] = useState('15');
  const [promptText, setPromptText] = useState('');
  useEffect(() => {
    let live = true;
    ops
      .triageSettings?.()
      .then((s) => {
        if (!live) return;
        setSaved(s);
        setDelayText(String(s.delayMinutes));
        setPromptText(s.prompt);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [ops]);
  const delay = parseDelayMinutes(delayText);
  const changed = saved !== null && (delay !== saved.delayMinutes || promptText.trim() !== saved.prompt.trim());
  const saveTriage = () => {
    if (!saved || delay === null || !ops.setTriageSettings) return;
    const next = { enabled: triageOn !== false, delayMinutes: delay, prompt: promptText.trim() };
    ops.setTriageSettings(next).then(
      () => setSaved(next),
      (e) => toast.show({ kind: 'error', text: `The idle-chat check was not saved: ${String((e as Error)?.message ?? e)}` }),
    );
  };
  const [busy, setBusy] = useState<string | null>(null);

  const act = async (chatId: string, f: () => Promise<unknown>) => {
    setBusy(chatId);
    try {
      await f();
    } catch (e) {
      toast.show({ kind: 'error', text: `Could not update this chat: ${String((e as Error)?.message ?? e)}` });
    } finally {
      setBusy(null);
    }
  };

  // The "Asking you" rows that can be answered here need the chat's own card: read per chat.
  const asking = useMemo(() => rows.filter((r) => r.group === 'needsYou'), [rows]);
  const live = useLiveAsks(
    asking.map((r) => ({ chatId: r.chatId, asker: askerOf(summary, r.chatId) })),
    summary?.revision ?? 0,
  );

  // The "Decided for you" tab: questions the gatekeeper answered for the user that have not settled
  // yet. It reads the gatekeeper's own list, never the attention summary, so these rows are never
  // counted in the badge. The host pushes a `gate` event on every change.
  const shell = useShell();
  const gates = useMemo(() => gateOps(shell.api), [shell]);
  // Null until the list has been read.
  const [decided, setDecided] = useState<GateAsk[] | null>(null);
  const [whyFor, setWhyFor] = useState<string | null>(null);
  const [askBusy, setAskBusy] = useState<string | null>(null);
  const [changeFor, setChangeFor] = useState<string | null>(null);
  const [changeText, setChangeText] = useState('');
  useEffect(() => {
    let live = true;
    const load = () => void gates.list({ filter: 'review', limit: 50 }).then((rows) => live && setDecided(rows)).catch(() => live && setDecided([]));
    load();
    const off = shell.bus.on('gate', load);
    return () => {
      live = false;
      off();
    };
  }, [gates, shell]);
  const gateAct = (id: string, f: () => Promise<unknown>) => {
    setAskBusy(id);
    const reload = () => gates.list({ filter: 'review', limit: 50 }).then(setDecided).catch(() => undefined);
    f().then(reload, (e) => toast.show({ kind: 'error', text: `Could not update this: ${String((e as Error)?.message ?? e)}` })).finally(() => setAskBusy(null));
  };

  const stuck = useMemo(() => [...rows.filter((r) => r.group === 'flagged'), ...rows.filter((r) => r.group === 'stalled')], [rows]);
  const unread = useMemo(() => rows.filter((r) => r.group === 'unread'), [rows]);
  // What the first tab says it holds; the decided rows are never part of the badge.
  const waiting = rows.length + remote.length;
  const hasCards = rows.length + failed.length + remote.length + done.length + muted.length > 0;

  const clearAction = (r: { chatId: string }): ItemAction => ({
    id: 'clear',
    icon: <IconCheck size={15} />,
    label: 'Clear',
    onClick: () => void act(r.chatId, () => ops.markAddressed(r.chatId)),
    testId: 'attention-clear',
    disabled: busy === r.chatId,
  });

  return (
    <Place
      id="flagged"
      icon={<IconFlag size={15} />}
      testId="attention-inbox"
      bare
      inside={settingsOpen ? { title: 'What gets flagged', onBack: () => setSettingsOpen(false) } : undefined}
      tools={
        settingsOpen ? undefined : (
          <PillTabs<InboxTab>
            label="Needs attention views"
            value={tab}
            onChange={setTab}
            testId="attention-tabs"
            tabs={[
              { id: 'needs', label: 'Needs you', count: waiting },
              { id: 'decided', label: 'Decided for you', count: decided?.length ?? 0 },
            ]}
          />
        )
      }
      actions={
        settingsOpen ? undefined : (
          <Button variant="icon" label="What gets flagged" data-testid="attention-settings-open" onClick={() => setSettingsOpen(true)}>
            <IconSliders size={15} />
          </Button>
        )
      }
    >
      <div className="att-body">
        {settingsOpen ? (
          <div className="att-triage" data-testid="attention-triage-setting">
            <SettingRow
              title="Check quiet chats for unfinished work"
              description={`About ${saved?.delayMinutes ?? 15} minutes after a chat goes quiet, Helm asks a small Claude model, under your own sign-in, whether the end of the conversation still needs you.`}
            >
              <Switch checked={triageOn !== false} disabled={triageOn === null} onChange={switchTriage} label="Check quiet chats for unfinished work" />
            </SettingRow>
            <p className="att-foot">
              It sends the last few messages, never drafts, files or tool output, checks each quiet stretch once, runs a dozen checks an hour at most, and counts toward
              your plan usage. A flag is a suggestion, not proof; opening the chat does not clear it.
            </p>
            {saved && ops.setTriageSettings && (
              <div className="att-triage-fields" data-testid="attention-triage-fields">
                <Field label="Wait this many minutes" hint="A whole number from 0 to 1,440." error={delay === null ? 'Use a whole number from 0 to 1,440.' : undefined}>
                  {(ids) => (
                    <TextInput inputMode="numeric" value={delayText} onChange={(e) => setDelayText(e.target.value)} data-testid="attention-triage-delay" {...ids} />
                  )}
                </Field>
                <Field label="Your own guidance for the check" hint="Optional. For example: only flag chats where a test or build failed.">
                  {(ids) => (
                    <TextArea rows={3} maxLength={2000} value={promptText} placeholder="For example: only flag chats where a test or build failed." onChange={(e) => setPromptText(e.target.value)} data-testid="attention-triage-prompt" {...ids} />
                  )}
                </Field>
                <Button variant="secondary" disabled={!changed || delay === null} onClick={saveTriage} data-testid="attention-triage-save">
                  Save
                </Button>
              </div>
            )}
          </div>
        ) : tab === 'needs' ? (
          <>
            {!summary && <LoadingItems rows={3} />}
            {summary && !hasCards && (
              <EmptyState icon={<IconCheck size={22} />} tone="ok" title="Nothing needs you" testId="attention-empty">
                Chats that wait on you, go quiet with work left, stall, or that you mark as unread appear here.
              </EmptyState>
            )}
            {asking.length + remote.length > 0 && (
              <>
                <GroupHead count={asking.length + remote.length} kind="needs">
                  Asking you
                </GroupHead>
                <ItemList label="Asking you">
                  {asking.map((r) => (
                    <AskRow key={r.chatId} row={r} live={live.asks.get(r.chatId)} busy={busy === r.chatId} onOpen={onOpen} act={act} reload={live.reload} />
                  ))}
                  {remote.map((r) => (
                    <Item
                      key={`remote:${r.chatId}`}
                      testId="attention-card"
                      data={{ 'data-chat-id': r.chatId, 'data-group': 'remote' }}
                      mark="accent"
                      lead={<Tile icon={<IconFlag size={15} />} tone="accent" />}
                      title={r.title}
                      titleText={r.title}
                      sub={`On ${remoteName?.(r.chatId) ?? 'another PC'} · ${r.why}`}
                      onOpen={() => onOpen(r.chatId)}
                    />
                  ))}
                </ItemList>
              </>
            )}
            {stuck.length > 0 && (
              <>
                <GroupHead count={stuck.length} kind="soft">
                  May be stuck
                </GroupHead>
                <ItemList label="May be stuck">
                  {stuck.map((r) => (
                    <StuckRow key={r.chatId} row={r} summary={summary} busy={busy === r.chatId} ops={ops} onOpen={onOpen} act={act} />
                  ))}
                </ItemList>
              </>
            )}
            {done.length > 0 && (
              <>
                <GroupHead count={done.length} kind="soft">
                  Finished but not opened
                </GroupHead>
                <ItemList label="Finished but not opened">
                  {done.map((r) => (
                    <Item
                      key={r.chatId}
                      testId="attention-card"
                      data={{ 'data-chat-id': r.chatId, 'data-group': 'finished' }}
                      lead={<Tile icon={<StarMark size={16} />} tone="second" />}
                      title={r.title || 'Untitled'}
                      titleText={r.title}
                      sub={r.project}
                      onOpen={() => onOpen(r.chatId)}
                      actions={[clearAction(r)]}
                    />
                  ))}
                </ItemList>
              </>
            )}
            {unread.length > 0 && (
              <>
                <GroupHead count={unread.length} kind="soft">
                  Marked unread
                </GroupHead>
                <ItemList label="Marked unread">
                  {unread.map((r) => (
                    <Item
                      key={r.chatId}
                      testId="attention-card"
                      data={{ 'data-chat-id': r.chatId, 'data-group': 'unread' }}
                      lead={<Tile icon={<IconChat size={15} />} tone="plain" />}
                      title={r.title || 'Untitled'}
                      titleText={r.title}
                      sub={r.project}
                      onOpen={() => onOpen(r.chatId)}
                      actions={[clearAction(r)]}
                    />
                  ))}
                </ItemList>
              </>
            )}
            {failed.length > 0 && (
              <>
                <GroupHead count={failed.length} kind="plain">
                  Idle check failed
                </GroupHead>
                <ItemList label="Idle check failed">
                  {failed.map((r) => (
                    <Item
                      key={r.chatId}
                      testId="attention-card"
                      data={{ 'data-chat-id': r.chatId, 'data-group': 'triageFailed' }}
                      lead={<Tile icon={<IconWarning size={15} />} tone="warn" />}
                      title={r.title || 'Untitled'}
                      titleText={r.title}
                      sub="The idle check could not finish for this chat. Retry it, or open the chat to see where it stands."
                      twoLines
                      onOpen={() => onOpen(r.chatId)}
                      actions={[
                        {
                          id: 'retry',
                          icon: <IconRefresh size={15} />,
                          label: 'Retry',
                          onClick: () => void act(r.chatId, () => ops.triageRetry!(r.chatId)),
                          testId: 'triage-retry',
                          disabled: busy === r.chatId,
                        },
                      ]}
                    />
                  ))}
                </ItemList>
              </>
            )}
            {muted.length > 0 && (
              <details className="att-muted" data-testid="attention-muted">
                <summary>
                  <IconMute size={12} />
                  Muted ({muted.length})
                </summary>
                <p className="att-foot">These chats are muted, so they raised no notice. What they are waiting for is kept here.</p>
                <ItemList label="Muted chats">
                  {muted.map((r) => (
                    <Item
                      key={r.chatId}
                      testId="attention-muted-row"
                      data={{ 'data-chat-id': r.chatId, 'data-kind': r.kind }}
                      lead={<Tile icon={<IconMute size={15} />} tone="plain" />}
                      title={r.title || 'Untitled'}
                      titleText={r.title}
                      sub={`${r.project} · ${mutedKindLabel(r.kind)}`}
                      onOpen={() => onOpen(r.chatId)}
                    >
                      <p className="att-muted-reason">{r.reason}</p>
                    </Item>
                  ))}
                </ItemList>
              </details>
            )}
          </>
        ) : (
          <>
            {decided === null && <LoadingItems rows={2} />}
            {decided?.length === 0 && (
              <EmptyState icon={<IconSparkles size={22} />} tone="second" title="Nothing decided for you" testId="gate-decided-empty">
                When Helm answers a question for you, it waits here for you to look it over.
              </EmptyState>
            )}
            {decided && decided.length > 0 && (
              <ItemList label="Decided for you" testId="gate-decided">
                {decided.map((r) => {
                  const parts = reviewParts(r);
                  const why = whyFor === r.id;
                  return (
                    <Item
                      key={r.id}
                      testId="gate-decided-row"
                      data={{ 'data-ask-id': r.id }}
                      lead={<Tile icon={<IconSparkles size={15} />} tone="second" />}
                      title={parts.question}
                      titleText={parts.question}
                      sub={parts.answer}
                      twoLines
                      meta={`${r.chatTitle || 'Untitled'} · ${agoText(Date.now(), r.askedAt)}`}
                      onOpen={() => onOpen(r.chatId)}
                      actions={[
                        { id: 'change', icon: <IconUndo size={15} />, label: 'Change the answer', onClick: () => setChangeFor(r.id), testId: 'gate-change-open', disabled: askBusy === r.id },
                        { id: 'fine', icon: <IconCheck size={15} />, label: 'That was right', onClick: () => gateAct(r.id, () => gates.review(r.id, 'fine')), testId: 'gate-review-fine', disabled: askBusy === r.id },
                      ]}
                      more={() => {
                        const items: MenuItem[] = [
                          { id: 'asked', label: 'Should have asked me', icon: <IconHand size={14} />, onSelect: () => gateAct(r.id, () => gates.review(r.id, 'should_have_asked')) },
                        ];
                        if (parts.reason) {
                          items.push({ id: 'why', label: why ? 'Hide the reason' : 'Why', icon: <IconInfo size={14} />, onSelect: () => setWhyFor(why ? null : r.id) });
                        }
                        return items;
                      }}
                    >
                      {why && parts.reason && <p className="att-decided-reason">{parts.reason}</p>}
                      {changeFor === r.id && (
                        <form
                          className="att-change"
                          onSubmit={(e) => {
                            e.preventDefault();
                            if (!changeText.trim()) return;
                            gateAct(r.id, () => gates.changeAnswer(r.id, changeText.trim()));
                            setChangeFor(null);
                            setChangeText('');
                          }}
                        >
                          <TextInput
                            autoFocus
                            value={changeText}
                            onChange={(e) => setChangeText(e.target.value)}
                            placeholder="What you want instead…"
                            maxLength={1000}
                            data-testid="gate-change-input"
                            aria-label="Your answer instead"
                          />
                          <Button variant="primary" small type="submit" disabled={!changeText.trim()} data-testid="gate-change-send">
                            Send
                          </Button>
                          <Button variant="ghost" small type="button" data-testid="gate-change-cancel" onClick={() => setChangeFor(null)}>
                            Cancel
                          </Button>
                        </form>
                      )}
                    </Item>
                  );
                })}
              </ItemList>
            )}
          </>
        )}
      </div>
    </Place>
  );
}