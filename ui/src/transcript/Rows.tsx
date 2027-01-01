// One transcript row per kind: user, assistant (with thinking preview), tool result,
// context rows, and error/retry rows. Every row carries the stable `transcript-row` hook with its
// status and role.

import { memo, useState, type ReactNode, type CSSProperties } from 'react';
import type { MessageRow } from '../api/types.ts';
import { EditMessage, type EditState } from './EditMessage.tsx';
import { boardRef, forwardRef, galleryRef, mediaRef, panelRef, progressText, sentRef, type ForwardRef } from './cards.ts';
import { GalleryCard } from './GalleryCard.tsx';
import { MediaCard } from './MediaCard.tsx';
import { Markdown, type LinkTarget } from './Markdown.tsx';
import { MessageImages } from './MessageImages.tsx';
import { MessageRefs } from './MessageRefs.tsx';
import { AskedCard } from './AskedCard.tsx';
import { OptionBoardCard } from './OptionBoard.tsx';
import { RecapCard } from './RecapCard.tsx';
import { HelmLine, RolloverLine, RolloverNotice, SaidBubble, SenderLine, SentBubble, TelegramSentBubble } from './Bubble.tsx';
import { errorWords } from './errorWords.ts';
import { accentOf, attributed, NOBODY, paletteFor, type People } from './people.ts';
import { helmLine, isHere, senderOf } from './sender.ts';
import { messageTimeLabel } from './rowMeta.ts';
import { Button } from '../ui/index.ts';
import { ReplyActions, UserActions } from './MessageActions.tsx';
import { useRowMenu } from './RowContextMenu.tsx';
import { rowFootersFor, type SlotContext } from './slots.ts';
import { canEditRow, slotContextFor } from './session.ts';
import { Glyph } from './icons.tsx';
import { SettingsText } from '../settings/SettingsText.tsx';
import { SignInAgain } from './SignInAgain.tsx';
import { isSignInError, signInRow } from './signin.ts';
import { ToolCard, type ToolAction } from './ToolCard.tsx';
import { GateReview } from '../gatekeeper/DecisionPanel.tsx';
import { SpanishBody } from '../spanish/SpanishBody.tsx';
import { splitLeakedCall } from './leakedCall.ts';
import { stopCheckLine, stopClass, stopKindLabel } from '../gatekeeper/model.ts';
import { usePacedText, useThinkingPreview } from './usePaced.ts';
import { foldLabel, type RowFlags } from './workBlocks.ts';

export interface RowContext {
  canStopTool: (row: MessageRow) => boolean;
  onStopTool: (toolCallId: string) => void;
  /** A link click. `sessionId` names the session of the row the link sits in: file and page links
   * resolve against that chat's folder, which for an earlier session of a roll-over window may be
   * a different place than the session shown in the window. */
  onLink: (target: LinkTarget, sessionId?: string) => void;
  /** `owner/repo` of the chat's GitHub repository, so a bare `#12` in a reply links to its pull request. */
  mentionRepo?: string;
  /** For the transcript slots (slots.ts). */
  chatId: string;
  latestAssistantId: number | null;
  running: boolean;
  interactionOpen: boolean;
  /** Offer "Sign in again" under a sign-in failure. False for a chat on another model than Claude; missing means offer. */
  canSignIn?: boolean;
  /** The banner over the message box says Claude is signed out: the id of the person's last
   * message, after which the rows do not say it again. */
  signInBannerAfter?: number;
  /** The chat runs on another model than Claude now (local or pay as you go): its text before tool
   * calls folds with the work (see `layout`). Missing means a Claude chat. */
  notClaude?: boolean;
  /** A picture chat: its empty page asks what to make, not what to build. */
  picture?: boolean;
  /** Transcript element toggles; a missing key is shown. */
  elements?: { tokens?: 'shown' | 'hidden'; turnTime?: 'shown' | 'hidden'; fileChanges?: 'shown' | 'hidden'; timeline?: 'shown' | 'hidden' };
  /** The chat runs on another device (its name): Allow requests wait there, not here. */
  remoteDevice?: string;
  /** The name of the PC the reader is on, so a message typed on it is not labelled with it. */
  selfDevice?: string;
  /** Who is reading and each person's colours, and whether several people wrote in this chat. */
  people?: People;
  several?: boolean;
  /** Edit and resend: the message being edited, if any. */
  editing?: EditState | null;
  /** A turn end is being checked against the working mode: the quiet line under the latest reply. */
  stopChecking?: boolean;
  onEdit?: (row: MessageRow) => void;
  onResend?: (text: string) => Promise<void>;
  onCancelEdit?: () => void;
  /** Ask the agent to try again after a failed turn. Missing means this view cannot send. */
  onTryAgain?: () => void;
  /** Forward a port an agent offered to this PC; set only for a chat that runs on another PC. */
  onForward?: (ref: ForwardRef) => void;
  /** The transcript rows (long messages, Helm's lines) this chat records as open. The state
   *  rides on the chat, so the cards are open the same on every PC, and they survive the row
   *  virtualizing away and coming back. Missing means this view does not track it (a hover
   *  preview or the queue's copy): those keep their own fold. */
  openCards?: ReadonlySet<number>;
  /** Open or fold one card: written to the chat, and shown the same wherever the chat is viewed. */
  setCardOpen?: (rowId: number, open: boolean) => void;
}

/** The button a tool row offers for what its call asked the PC showing the chat to do. */
function toolAction(row: MessageRow, ctx: RowContext): ToolAction | undefined {
  const panel = panelRef(row);
  if (panel) {
    return {
      label: 'Open',
      title: panel.kind === 'page' ? `Show the page "${panel.label}" in the side panel` : `Show ${panel.label} in the side panel`,
      testId: 'tool-open-panel',
      // Resolve against the session that wrote this row: its files live where it ran, which for
      // an earlier session of a roll-over window can differ from the window's own chat.
      run: () => ctx.onLink(panel.target, row.chatId),
    };
  }
  const fwd = ctx.onForward ? forwardRef(row) : null;
  if (fwd && ctx.onForward) {
    const forward = ctx.onForward;
    return { label: 'Forward', title: `Open port ${fwd.port} of ${ctx.remoteDevice ?? 'that PC'} on this PC`, testId: 'tool-forward-port', run: () => forward(fwd) };
  }
  return undefined;
}

function slotContext(row: MessageRow, ctx: RowContext, hasRecap = false): SlotContext {
  return slotContextFor(row, ctx, hasRecap);
}

/** Registered footers for one row (the reply's change card). */
function Footers({ row, ctx, hasRecap }: { row: MessageRow; ctx: RowContext; hasRecap?: boolean }) {
  const sctx = slotContext(row, ctx, hasRecap);
  const footers = rowFootersFor(row, sctx);
  if (!footers.length) return null;
  return (
    <>
      {footers.map((f) => (
        <div key={f.id} className="row-footer" data-footer={f.id}>
          {f.render(row, sctx)}
        </div>
      ))}
    </>
  );
}

const RETRY_TEXT: Record<string, string> = {
  retrying: 'Request failed, retrying…',
  waiting: 'Waiting for the connection to retry…',
  recovered: 'Recovered after a retry.',
  retried: 'Retried.',
  cancelled: 'Retry cancelled.',
  failed: 'Request failed.',
};

const CONTEXT_LABEL: Record<string, string> = {
  compaction: 'Context compacted',
  modelChange: 'Model changed',
  effortChange: 'Effort changed',
  restart: 'Helm restarted',
  fork: 'Fork',
  edit: 'Edited',
  orchestrator: 'Orchestrator',
  telegram: 'Telegram',
  afk: 'AFK',
  gatekeeper: 'Answered for you',
  interruption: 'Interruption',
  signIn: 'Sign-in',
  startup: 'Startup',
  queuePause: 'Paused',
  queueStop: 'Stopped',
};

function Thinking({ text, streaming, onLink }: { text: string; streaming: boolean; onLink: RowContext['onLink'] }) {
  const preview = useThinkingPreview(text);
  const [open, setOpen] = useState(false);
  if (!text) return null;
  return (
    <div className={`thinking${open ? ' open' : ''}`} data-testid="thinking">
      <button type="button" className="thinking-toggle" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
        <Glyph name="chevron" size={12} className="thinking-chevron" />
        <span className={`thinking-label${streaming ? ' live' : ''}`}>{streaming ? 'Thinking' : 'Thought process'}</span>
        {!open && preview && <span className="thinking-preview">· {preview}</span>}
      </button>
      {open && (
        <div className="thinking-body">
          <Markdown text={text} onLink={onLink} />
        </div>
      )}
    </div>
  );
}

function AssistantBody({ row, ctx, hideText }: { row: MessageRow; ctx: RowContext; hideText?: boolean }) {
  const streaming = row.status === 'streaming';
  const paced = usePacedText(row.text, streaming);
  const { said: text, call } = splitLeakedCall(paced);
  // The host resolves file and page links against the session that wrote this row: an earlier
  // session of a roll-over window may run in a different folder than the session in the window.
  const link = (t: LinkTarget) => ctx.onLink(t, row.chatId);
  return (
    <>
      {/* A note's own thinking sits with the note, behind its own collapsed toggle: never hidden
          outright, just folded until the reader opens it. */}
      <Thinking text={row.thinking} streaming={streaming} onLink={link} />
      {text && !hideText && (
        <SpanishBody
          row={row}
          chatId={ctx.chatId}
          kind="reply"
          streaming={streaming}
          mentionRepo={ctx.mentionRepo}
          onLink={link}
          english={<Markdown text={text} streaming={streaming} interactive mentionRepo={ctx.mentionRepo} onLink={link} />}
        />
      )}
      {call && !hideText && (
        <details className="leaked-call" data-testid="leaked-call">
          <summary>A tool call came out as text, so it did not run</summary>
          <pre>{call}</pre>
        </details>
      )}
    </>
  );
}

export const Row = memo(function Row({ row, ctx, final, afterTool, indent, afterFold, beforeTool, noticeLive, recap, skills }: { row: MessageRow; ctx: RowContext; skills?: string } & RowFlags) {
  const retry = row.details?.retry;
  const rowMenu = useRowMenu(row, slotContext(row, ctx));
  const error = row.status === 'error' ? errorWords(row.details?.errorMessage, ctx.notClaude ? 'The model' : 'Claude') : null;
  const common = { 'data-testid': 'transcript-row', 'data-status': row.status, 'data-role': row.role, 'data-row-id': row.id };
  const place = `${afterTool ? ' after-tool' : ''}${final ? ' final-answer' : ''}${indent ? ' indented' : ''}${afterFold ? ' after-fold' : ''}${beforeTool ? ' before-tool' : ''}`;
  if (row.role === 'user') {
    // A roll-over's own words: one quiet line too, the text behind it.
    if (row.details?.kind === 'roll-over') {
      return (
        <div className={`row${place}`} {...common}>
          <RolloverLine row={row} ctx={ctx} />
        </div>
      );
    }
    // Helm's note to the agent: one quiet line, not a message to the person.
    if (helmLine(row)) {
      return (
        <div className={`row${place}`} {...common}>
          <HelmLine rows={[row]} ctx={ctx} />
        </div>
      );
    }
    // Whose it is comes from what the host noted; the words around it say how it got here.
    const from = row.details?.from;
    const who = attributed(senderOf(row), from, ctx.people ?? NOBODY, !!ctx.several, row.text);
    const sender = who.sender;
    // The person's own words, wherever they wrote them; a page's words are not.
    const own = !sender || (sender.side === 'me' && sender.kind !== 'page');
    const text = sender?.text ?? row.text;
    const named = from && ctx.people?.selfDevice ? who.line : !!sender && !isHere(sender, ctx.selfDevice);
    const palette = from && who.tinted ? paletteFor(ctx.people ?? NOBODY, from) : undefined;
    const tint = palette ? accentOf(palette) : null;
    const line = sender && named ? <SenderLine sender={sender} timestamp={row.timestamp} ctx={ctx} rowId={row.id} /> : null;
    const body = (
      <>
        {ctx.editing?.rowId === row.id && ctx.onResend && ctx.onCancelEdit ? (
          <EditMessage edit={ctx.editing} onResend={ctx.onResend} onCancel={ctx.onCancelEdit} />
        ) : own ? (
          <div className="bubble" title={messageTimeLabel(row.timestamp, Date.now())} data-testid="user-bubble">
            <MessageImages chatId={row.chatId} images={row.details?.images} remote={!!ctx.remoteDevice} />
            <MessageRefs refs={row.details?.refs} />
            <SpanishBody
              row={row}
              chatId={ctx.chatId}
              kind="own"
              original={text}
              onLink={(t) => ctx.onLink(t, row.chatId)}
              english={<Markdown text={text} onLink={(t) => ctx.onLink(t, row.chatId)} />}
            />
          </div>
        ) : (
          <SaidBubble row={row} sender={sender!} ctx={ctx} />
        )}
        {rowMenu.menu}
        {row.status !== 'complete' && <div className="row-meta muted">{row.status}</div>}
      </>
    );
    const actions = ctx.editing?.rowId !== row.id && (
      <UserActions row={row} sctx={slotContext(row, ctx)} onEdit={own && canEditRow(row, ctx, !!ctx.onEdit) ? () => ctx.onEdit?.(row) : undefined} />
    );
    return (
      <div className={`row row-user from-${sender?.side ?? 'me'} status-${row.status}${from && ctx.several && line ? ' named' : ''}`} data-tone={tint ? 'person' : (sender?.tone ?? 'accent')} style={tint ? ({ '--t': tint } as CSSProperties) : undefined} {...common} onContextMenu={rowMenu.onContextMenu}>
        {line ? (
          // The sender line is placed against the bubble, so they share a box as wide as the wider one.
          <div className="said-stack">
            {body}
            <Footers row={row} ctx={ctx} />
            <div className="said-foot">
              {line}
              {actions}
            </div>
          </div>
        ) : (
          <>
            {body}
            {actions}
            <Footers row={row} ctx={ctx} />
          </>
        )}
      </div>
    );
  }
  if (row.role === 'toolResult') {
    // A progress call that already gave way to a newer line or a real message folds into the
    // group with the rest of the work: there it reads as a thought-style line, not a tool card.
    const prog = progressText(row);
    if (prog) {
      return (
        <div className={`row row-progress folded${place}`} {...common}>
          <span className="progress-text">{prog}</span>
        </div>
      );
    }
    // An agent's gallery or option board is drawn as a card, not as a tool row.
    const gallery = galleryRef(row);
    const board = gallery ? null : boardRef(row);
    if (gallery || board) {
      return (
        <div className={`row row-card${place}`} {...common}>
          {gallery ? <GalleryCard chatId={row.chatId} galleryId={gallery.galleryId} remote={!!ctx.remoteDevice} round={row.details?.picture} /> : <OptionBoardCard chatId={row.chatId} boardId={board!.boardId} remote={!!ctx.remoteDevice} />}
        </div>
      );
    }
    const media = mediaRef(row);
    if (media) {
      return (
        <div className={`row row-card${place}`} {...common}>
          <MediaCard chatId={row.chatId} runId={media.runId} device={ctx.remoteDevice} />
        </div>
      );
    }
    // A finished app_send_message: the message itself, on this chat's side.
    const sent = sentRef(row);
    if (sent) {
      return (
        <div className={`row${place}`} {...common} onContextMenu={rowMenu.onContextMenu}>
          {rowMenu.menu}
          <SentBubble sent={sent} row={row} ctx={ctx} />
        </div>
      );
    }
    return (
      <div className={`row row-tool${place}`} {...common}>
        <ToolCard row={row} canStop={ctx.canStopTool(row)} onStop={ctx.onStopTool} remoteDevice={ctx.remoteDevice} action={toolAction(row, ctx)} />
      </div>
    );
  }
  if (row.role === 'context') {
    const kind = row.details?.contextKind ?? 'notice';
    // Said by the banner already.
    if (ctx.signInBannerAfter !== undefined && row.id > ctx.signInBannerAfter && (kind === 'signIn' || (kind === 'interruption' && row.text.includes('Claude is signed out')))) return null;
    if (kind === 'question' && row.details?.asked) {
      return (
        <div className={`row row-card${place}`} {...common}>
          <AskedCard row={row} asked={row.details.asked} open={ctx.openCards?.has(row.id)} setOpen={ctx.setCardOpen} />
        </div>
      );
    }
    if (kind === 'rollover') {
      return (
        <div className={`row row-context row-rollover${place}`} {...common} role={noticeLive ? 'status' : undefined}>
          <RolloverNotice row={row} />
        </div>
      );
    }
    // A Telegram row carrying its message shows it as the message it was: a bubble with the whole
    // text, the sending chat's title a link, and the file as a chip. Rows written before the
    // message was carried whole keep the muted line below.
    const telegram = kind === 'telegram' ? row.details?.telegram : undefined;
    if (telegram) {
      return (
        <div className={`row row-user from-them named${place}`} data-tone="second" {...common}>
          <TelegramSentBubble sent={telegram} row={row} ctx={ctx} />
        </div>
      );
    }
    // A checked stop that was legitimate stands on its own line: the class word (Blocker, Plan
    // limit, Failure, Stopped to ask) on a chip, with the one-line reason Helm filed.
    const stop = stopKindLabel(kind);
    // A line about a rule and a notice are whole sentences already, and no line says its label twice.
    const named = kind === 'rules' || kind === 'ruleStop' || kind === 'notice' ? '' : (stop ?? CONTEXT_LABEL[kind] ?? '');
    const label = row.text.toLowerCase().includes(named.toLowerCase()) && !stop ? '' : named;
    // A notice says why something did not happen (a local model that cannot load, say): its words are
    // plain text, not the muted side note the other context rows are.
    const notice = kind === 'notice';
    return (
      // Only the newest notice is a live region (noticeLive, set by the layout): the list mounts rows
      // as the reader scrolls, and a live region is announced when it appears, so marking every old
      // notice would re-read the chat's history of refusals each time a row scrolls into view.
      <div className={`row row-context${notice ? ' row-notice' : ''}${place}`} {...common} role={notice && noticeLive ? 'status' : undefined}>
        {label && (
          <span className={`context-label${stop ? ' stop-chip' : ''}`} data-testid={stop ? 'stop-row' : undefined} data-class={stop ? stopClass(kind) : undefined}>
            {label}
          </span>
        )}
        {row.text && (
          <span className={notice ? 'context-notice-text' : 'muted'}>
            {label && ' · '}
            <SettingsText text={row.text} />
          </span>
        )}
        {kind === 'signIn' && ctx.canSignIn !== false && <SignInAgain device={ctx.remoteDevice} message="Claude Code could not refresh its sign-in for about half an hour. Sign in again; Helm carries on by itself once it works." />}
        {/* A decision taken for you can be reviewed and changed from its own card, or from
            Settings → Gatekeeper. */}
        {kind === 'gatekeeper' && (
          <GateReview
            rowId={row.id}
            sourceKey={row.sourceKey}
            chatId={row.chatId}
            remoteDevice={ctx.remoteDevice}
            openCards={ctx.openCards}
            setCardOpen={ctx.setCardOpen}
          />
        )}
      </div>
    );
  }
  const signIn = signInRow(row, ctx);
  return (
    <div className={`row row-assistant status-${row.status}${place}`} {...common} data-final={final ? 'true' : undefined} onContextMenu={rowMenu.onContextMenu}>
      {rowMenu.menu}
      {/* An old error row wrote its error into the reply text as well; showing both reads as the
          same line twice, so a body that repeats the error below is hidden. */}
      <AssistantBody
        row={row}
        ctx={ctx}
        hideText={row.status === 'error' && !!row.text && row.text === row.details?.errorMessage}
      />
      {error && !signIn && (
        <ErrorLine {...error}>
          {ctx.onTryAgain && row.id === ctx.latestAssistantId && !ctx.running && !isSignInError(row.details?.errorMessage) && (
            <Button small onClick={ctx.onTryAgain} data-testid="error-try-again">
              Try again
            </Button>
          )}
        </ErrorLine>
      )}
      {signIn === 'offer' && <SignInAgain device={ctx.remoteDevice} />}
      {row.status === 'interrupted' && (
        <div className="interrupted-row muted" data-testid="interrupted-row">
          <Glyph name="pause" size={14} />
          <span>Interrupted</span>
        </div>
      )}
      {retry && !signIn && (
        <div className={`retry-row retry-${retry.state}`} data-testid="retry-row" data-state={retry.state}>
          {RETRY_TEXT[retry.state]} {retry.attempt > 1 ? `(attempt ${retry.attempt})` : ''}
        </div>
      )}
      {/* Run to completion checks every stop: while that check runs, this line sits under the
          reply that ended the turn, and no "finished" notice has been given yet. */}
      {ctx.stopChecking && row.id === ctx.latestAssistantId && row.status === 'complete' && (
        <div className="stop-check-row muted" data-testid="stop-check-line">
          {stopCheckLine()}
        </div>
      )}
      <ReplyActions
        row={row}
        sctx={slotContext(row, ctx, recap !== undefined)}
        skills={skills}
        showTokens={ctx.elements?.tokens !== 'hidden'}
      />
      {recap && <RecapCard recap={recap} row={row} ctx={slotContext(row, ctx, true)} />}
      <Footers row={row} ctx={ctx} hasRecap={recap !== undefined} />
    </div>
  );
});

/**
 * The progress line an agent declared (an app_progress call): one quiet line, the turn's newest
 * thing under its work group. A pinned line marks where the agent was, kept just above the
 * message the person sent mid-turn. Superseded lines fold into the group (drawn by `Row`).
 */
export function ProgressLine({ text, pinned }: { text: string; pinned?: boolean }) {
  return (
    <div className={`row row-progress${pinned ? ' pinned' : ''}`} data-testid="progress-line" data-pinned={pinned ? 'true' : undefined}>
      <span className="progress-text">{text}</span>
    </div>
  );
}

/** What went wrong, in one line. Where a sentence stands in for the raw error, "Details" shows that. */
function ErrorLine({ text, raw, children }: { text: string; raw?: string; children?: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <div className="error-row" data-testid="error-row">
        <Glyph name="alert" size={14} />
        <SettingsText text={text} />
        {children}
        {raw && (
          <Button small variant="text" aria-expanded={open} data-testid="error-details" onClick={() => setOpen((o) => !o)}>
            Details
          </Button>
        )}
      </div>
      {open && raw && (
        <pre className="error-raw mono" data-testid="error-raw">
          {raw}
        </pre>
      )}
    </>
  );
}

/** Helm's nudges to carry on, as one quiet line where they fired. */
export function NudgeLine({ rows, ctx }: { rows: MessageRow[]; ctx: RowContext }) {
  return (
    <div className="row" data-testid="transcript-row" data-status={rows[rows.length - 1]!.status} data-role="user" data-row-id={rows[0]!.id}>
      <HelmLine rows={rows} ctx={ctx} />
    </div>
  );
}

/** The turn's one work group: what it holds, how many calls failed inside it, and while the turn
 *  runs, a short line naming what the agent is doing now — the transcript's working indicator. */
export function FoldRow({ tools, elapsedMs, rules, failed, open, live, working, onToggle, firstRowId }: { firstRowId?: number | undefined; tools: number; elapsedMs: number; rules: number; failed: number; open: boolean; live: boolean; working: string; onToggle: () => void }) {
  const label = foldLabel({ tools, elapsedMs, rules, ...(live ? { working: working || 'Working' } : {}) });
  return (
    <div className={`row row-fold${open ? ' open' : ''}${live ? ' live' : ''}`} data-testid="work-fold-live" data-live={live ? 'true' : undefined} data-fold-row-id={firstRowId}>
      <button
        type="button"
        className="fold-toggle"
        // The closed variant keeps the original hook the e2e harness clicks to unfold; the open one is separate so that a loop clicking "the first fold" cannot close it again.
        data-testid={open ? 'work-fold-open' : 'work-fold'}
        aria-expanded={open}
        title={open ? 'Hide this work' : 'Show this work'}
        onClick={onToggle}
      >
        <Glyph name="chevron" size={14} className="fold-chevron" />
        <span>{label}</span>
        {failed > 0 && (
          <span className="fold-failed" data-testid="work-failed">
            {failed} failed
          </span>
        )}
      </button>
    </div>
  );
}
