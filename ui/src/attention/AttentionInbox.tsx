// The Needs attention inbox: a modal over the
// host's attention summary. Each card has Open (opens the chat; the card stays until you act on
// it), Snooze (a menu of times) and Mark addressed. Both actions hide the chat until something new
// happens in it; the host publishes a fresh summary, which this dialog re-renders from.

import { useEffect, useMemo, useState } from 'react';
import type { AttentionSummary } from '../api/types.ts';
import { useShell } from '../shell/context.ts';
import { Button, Checkbox, ContextMenu, Dialog, TextArea, TextInput, toast, type MenuItem } from '../ui/index.ts';
import { IconCheck, IconClock, IconExternalLink, IconFlag, IconMute, IconPlay } from '../ui/icons.tsx';
import { failedChecks, groupLabel, inboxRows, mutedKindLabel, mutedRows, parseDelayMinutes, priorityFor, RESUME_TEXT, snoozeChoices, triageKindFor, type InboxRow, type TriageSettings } from './model.ts';
import { gateOps } from '../gatekeeper/api.ts';
import { agoText, reviewLine } from '../gatekeeper/model.ts';
import type { GateAsk } from '../gatekeeper/types.ts';
import '../gatekeeper/gatekeeper.css';
import './attention.css';

export const ATTENTION_DIALOG = 'attention';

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

/** Another computer's chat that waits on the person: shown read only, with Open as its one action. */
export interface RemoteInboxCard {
  chatId: string;
  title: string;
  why: string;
}

export interface AttentionInboxProps {
  summary: AttentionSummary | null;
  /** Another computer's chats shown in the sidebar that wait on the person; the Flagged tile counts them too. */
  remote?: readonly RemoteInboxCard[];
  /** That computer's name, when one computer's chats are shown. */
  remoteName?: string;
  ops: AttentionActions;
  onOpen: (chatId: string) => void;
  onClose: () => void;
}

export function AttentionInbox({ summary, remote = [], remoteName, ops, onOpen, onClose }: AttentionInboxProps) {
  // Null until the setting is read; the host's rows stand until then.
  const [triageOn, setTriageOn] = useState<boolean | null>(null);
  const rows = inboxRows(summary, { flagged: triageOn !== false });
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
      toast.show({ kind: 'error', text: `Could not change this setting: ${String((e as Error)?.message ?? e)}` });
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
      (e) => toast.show({ kind: 'error', text: `Could not change this setting: ${String((e as Error)?.message ?? e)}` }),
    );
  };
  const [busy, setBusy] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; row: InboxRow } | null>(null);

  // The "Decided for you" section at the foot: questions the gatekeeper answered for the user
  // that have not settled yet. It reads the gatekeeper's own list, never the attention summary,
  // so these rows are never counted in the badge. The host pushes a `gate` event on every change.
  const shell = useShell();
  const gates = useMemo(() => gateOps(shell.api), [shell]);
  const [decided, setDecided] = useState<GateAsk[]>([]);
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

  const snoozeItems = (row: InboxRow): MenuItem[] =>
    snoozeChoices(new Date()).map((c) => ({
      id: `snooze:${c.id}`,
      label: c.label,
      shortcut: c.when,
      onSelect: () => void act(row.chatId, () => ops.snooze(row.chatId, c.until)),
    }));

  return (
    <Dialog
      title="Needs attention"
      onClose={onClose}
      wide
      testId="attention-inbox"
      intro="Chats waiting on you, quiet chats that may still need you, chats that may be stuck, and chats you marked unread. Mark addressed or snooze one to set it aside until something new happens in it."
    >
      <div className="att-body">
        {!summary && <p className="att-note">Checking chats…</p>}
        {summary && rows.length === 0 && failed.length === 0 && remote.length === 0 && (
          <div className="att-empty">
            <IconCheck size={20} />
            <strong>Nothing needs you</strong>
            <span>Chats that wait on you, go quiet with work left, stall, or that you mark as unread appear here.</span>
          </div>
        )}
        <div className="att-cards">
          {rows.map((r) => (
            <article
              key={r.chatId}
              className="att-card"
              data-testid="attention-card"
              data-chat-id={r.chatId}
              data-group={r.group}
              aria-busy={busy === r.chatId ? true : undefined}
            >
              <header className="att-card-head">
                <span className="att-card-title">{r.title || 'Untitled'}</span>
                <span className="att-card-kind">
                  <IconFlag size={11} filled />
                  {groupLabel(r.group)}
                </span>
                {r.group === 'flagged' && priorityFor(summary, r.chatId) && (
                  <span className="att-chip" data-testid="triage-priority" data-priority={priorityFor(summary, r.chatId)}>
                    {priorityFor(summary, r.chatId) === 'high' ? 'High priority' : 'Normal priority'}
                  </span>
                )}
              </header>
              <div className="att-card-project">{r.project}</div>
              <p className="att-card-reason">{r.reason}</p>
              <div className="att-card-actions">
                <Button
                  variant="secondary"
                  onClick={() => {
                    onOpen(r.chatId);
                    onClose();
                  }}
                >
                  <IconExternalLink size={13} />
                  Open
                </Button>
                <Button
                  variant="ghost"
                  aria-haspopup="menu"
                  disabled={busy === r.chatId}
                  onClick={(e) => {
                    const b = e.currentTarget.getBoundingClientRect();
                    setMenu({ x: b.left, y: b.bottom + 4, row: r });
                  }}
                >
                  <IconClock size={13} />
                  Snooze
                </Button>
                <Button variant="ghost" disabled={busy === r.chatId} onClick={() => void act(r.chatId, () => ops.markAddressed(r.chatId))}>
                  <IconCheck size={13} />
                  Mark addressed
                </Button>
                {r.group === 'stalled' && triageKindFor(summary, r.chatId) === 'stalled' && ops.resume && (
                  <Button variant="primary" disabled={busy === r.chatId} data-testid="triage-resume" onClick={() => void act(r.chatId, () => ops.resume!(r.chatId, RESUME_TEXT))}>
                    <IconPlay size={13} />
                    Resume
                  </Button>
                )}
              </div>
            </article>
          ))}
          {failed.map((r) => (
            <article
              key={r.chatId}
              className="att-card"
              data-testid="attention-card"
              data-chat-id={r.chatId}
              data-group="triageFailed"
              aria-busy={busy === r.chatId ? true : undefined}
            >
              <header className="att-card-head">
                <span className="att-card-title">{r.title || 'Untitled'}</span>
                <span className="att-card-kind">
                  <IconFlag size={11} />
                  Idle check failed
                </span>
              </header>
              <div className="att-card-project">{r.project}</div>
              <p className="att-card-reason">The idle check could not finish for this chat. Retry it, or open the chat to see where it stands.</p>
              <div className="att-card-actions">
                <Button
                  variant="secondary"
                  onClick={() => {
                    onOpen(r.chatId);
                    onClose();
                  }}
                >
                  <IconExternalLink size={13} />
                  Open
                </Button>
                {ops.triageRetry && (
                  <Button variant="ghost" disabled={busy === r.chatId} data-testid="triage-retry" onClick={() => void act(r.chatId, () => ops.triageRetry!(r.chatId))}>
                    <IconClock size={13} />
                    Retry
                  </Button>
                )}
              </div>
            </article>
          ))}
          {remote.map((r) => (
            <article key={`remote:${r.chatId}`} className="att-card" data-testid="attention-card" data-chat-id={r.chatId} data-group="remote">
              <header className="att-card-head">
                <span className="att-card-title">{r.title}</span>
                <span className="att-card-kind">
                  <IconFlag size={11} filled />
                  {r.why}
                </span>
              </header>
              <div className="att-card-project">{remoteName ? `On ${remoteName}` : 'On another computer'}</div>
              <div className="att-card-actions">
                <Button
                  variant="secondary"
                  onClick={() => {
                    onOpen(r.chatId);
                    onClose();
                  }}
                >
                  <IconExternalLink size={13} />
                  Open
                </Button>
              </div>
            </article>
          ))}
        </div>
        {muted.length > 0 && (
          <details className="att-muted" data-testid="attention-muted">
            <summary>
              <IconMute size={12} />
              Muted ({muted.length})
            </summary>
            <p className="att-foot">These chats are muted, so they raised no notice. What they are waiting for is kept here.</p>
            <ul className="att-muted-list">
              {muted.map((r) => (
                <li key={r.chatId} className="att-muted-row" data-testid="attention-muted-row" data-chat-id={r.chatId} data-kind={r.kind}>
                  <div className="att-muted-text">
                    <span className="att-card-title">{r.title || 'Untitled'}</span>
                    <span className="att-card-project">
                      {r.project} · {mutedKindLabel(r.kind)}
                    </span>
                    <span className="att-card-reason">{r.reason}</span>
                  </div>
                  <Button
                    variant="secondary"
                    onClick={() => {
                      onOpen(r.chatId);
                      onClose();
                    }}
                  >
                    <IconExternalLink size={13} />
                    Open
                  </Button>
                </li>
              ))}
            </ul>
          </details>
        )}
        <p className="att-foot">
          Mark addressed or Snooze takes a chat out of this list until something new happens in it. The conversation and its unread
          state are not changed.
        </p>
        <div className="att-triage" data-testid="attention-triage-setting">
          <Checkbox
            label="Check quiet chats for unfinished work"
            checked={triageOn !== false}
            disabled={triageOn === null}
            onChange={switchTriage}
          />
          <p className="att-foot">
            About {saved?.delayMinutes ?? 15} minutes after a chat goes quiet, Helm asks a small Claude model, under your own sign-in, whether the end of the
            conversation still needs you. It sends the last few messages, never drafts, files or tool output, checks each quiet
            stretch once, runs a dozen checks an hour at most, and counts toward your plan usage. A flag is a suggestion, not proof;
            opening the chat does not clear it.
          </p>
          {saved && ops.setTriageSettings && (
            <div className="att-triage-fields" data-testid="attention-triage-fields">
              <label className="att-field">
                <span>Wait this many minutes (0 to 1,440)</span>
                <TextInput
                  inputMode="numeric"
                  value={delayText}
                  invalid={delay === null ? 'Use a whole number from 0 to 1,440.' : null}
                  onChange={(e) => setDelayText(e.target.value)}
                  data-testid="attention-triage-delay"
                />
              </label>
              <label className="att-field">
                <span>Your own guidance for the check (optional)</span>
                <TextArea
                  rows={3}
                  maxLength={2000}
                  value={promptText}
                  placeholder="For example: only flag chats where a test or build failed."
                  onChange={(e) => setPromptText(e.target.value)}
                  data-testid="attention-triage-prompt"
                />
              </label>
              <Button variant="secondary" disabled={!changed || delay === null} onClick={saveTriage} data-testid="attention-triage-save">
                Save
              </Button>
            </div>
          )}
        </div>
        {decided.length > 0 && (
          <section className="att-decided" data-testid="gate-decided">
            <div className="att-decided-head">
              Decided for you
              <span className="att-decided-note">Questions Helm answered for you recently. These do not count in the badge; you can change any answer here.</span>
            </div>
            {decided.map((r) => (
              <div key={r.id} className="att-decided-row" data-testid="gate-decided-row" data-ask-id={r.id} aria-busy={askBusy === r.id ? true : undefined}>
                <div className="att-decided-text">
                  <span className="att-decided-line">{reviewLine(r)}</span>
                  <button type="button" className="att-decided-where ia-link" onClick={() => { onOpen(r.chatId); onClose(); }}>
                    In {r.chatTitle || 'Untitled'} · {agoText(Date.now(), r.askedAt)}
                  </button>
                </div>
                {changeFor === r.id ? (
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
                    <Button variant="primary" type="submit" disabled={!changeText.trim()} data-testid="gate-change-send">
                      Send
                    </Button>
                    <Button variant="ghost" type="button" data-testid="gate-change-cancel" onClick={() => setChangeFor(null)}>
                      Cancel
                    </Button>
                  </form>
                ) : (
                  <div className="att-decided-actions">
                    <Button variant="ghost" disabled={askBusy === r.id} data-testid="gate-review-fine" onClick={() => gateAct(r.id, () => gates.review(r.id, 'fine'))}>
                      <IconCheck size={13} />
                      Fine
                    </Button>
                    <Button variant="ghost" disabled={askBusy === r.id} data-testid="gate-review-asked" onClick={() => gateAct(r.id, () => gates.review(r.id, 'should_have_asked'))}>
                      Should have asked me
                    </Button>
                    <Button variant="secondary" disabled={askBusy === r.id} data-testid="gate-change-open" onClick={() => setChangeFor(r.id)}>
                      Change answer
                    </Button>
                  </div>
                )}
              </div>
            ))}
          </section>
        )}
      </div>
      {menu && (
        <ContextMenu x={menu.x} y={menu.y} items={snoozeItems(menu.row)} label={`Snooze ${menu.row.title}`} onClose={() => setMenu(null)} testId="attention-snooze-menu" />
      )}
    </Dialog>
  );
}
