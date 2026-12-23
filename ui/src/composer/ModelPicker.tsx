// The unified model and effort picker: one compact trigger reading "Model · Effort", a searchable
// list of models and an effort row in its footer. Up/Down move through the models, Left/Right step
// the effort, Enter commits both; a click on a model or an effort stop commits it at once.
// Ctrl+Shift+M opens it. A change applies from the next turn (the host acknowledges within 10 s); a
// failed save shows an error beside the trigger.
//
// The list reads at a glance: three sections (Claude, Local, Pictures), one row per model with its
// friendly name (the user's alias or the default short name) and one short status (loaded, starts
// when you use it, not running, ComfyUI running). A picture chat has no effort, so its heading
// says only "Model". Under the list sit only the effort row, one
// folded "Replies" line (the chat's reply length, which applies when its agent next starts) and,
// in a chat, "Set as default for new chats"; the local servers' last answer with Check servers and
// the key list share one small line at the foot. Settings → Runtime uses the same picker for the
// new-chat default, without that last action, without the image models and with "Claude Code's
// default" as a model, so nothing else chooses model, effort or reply length.
//
// A chat can change its text model at any time, between Claude and a local server in either
// direction: the next turn runs on the new model with the conversation carried over. A switch that
// loads one local model over another asks first, since the loaded one is unloaded. Where the host
// says the conversation is larger than the chosen model's window, the error comes with a "Roll over
// into it" offer: a fresh chat on that model starting from a hand-off summary. A local model has no
// effort setting, so the same stops are labelled as thinking.
//
// An image model makes the chat a picture chat: each message is the picture's prompt, and the chat
// has no effort, reply length or tools. Only a chat that has not started on a text model can become
// one (its image rows are greyed with the reason); a picture chat can move to a text model.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ChatOps } from '../api/ops.ts';
import type { ChatRecord, ModelCatalogue } from '../api/types.ts';
import { DEFAULT_MODEL, VERBOSITY_OPTIONS, type RuntimeSettings } from '../settings/runtime/model.ts';
import { useShell } from '../shell/context.ts';
import { remoteChatOps } from '../api/devices.ts';
import { primeImageLabels, useModelDisplayName } from '../state/modelNames.ts';
import { rollOverChat } from '../sidebar/actions.ts';
import { ConfirmDialog, Segmented, type ConfirmSpec } from '../ui/index.ts';
import { requestPane } from '../settings/registry.ts';
import { SETTINGS_DIALOG } from '../settings/SettingsDialog.tsx';
import { useBinding } from '../ui/hooks.ts';
import { IconChevronDown, IconStar } from '../ui/icons.tsx';
import { PickerPopover, type PickerOption } from '../ui/Picker.tsx';
import { commitPatch, effortLabel, FALLBACK_EFFORTS, isLocalModel, isPictureModel, localHint, modelRows, stepEffort, thinkingLabel, triggerParts, unloadsFor, withDefaultRow } from './modelEffort.ts';

let cached: Promise<ModelCatalogue> | null = null;

/** The reply lengths, in order, for stepping with Alt+←/→. */
const LEVELS = VERBOSITY_OPTIONS.map((o) => o.value);

/** Where a picker reads its choice from and writes it to: a chat, or the new-chat default. */
export interface PickerSource {
  model: string | null;
  effort: string | null;
  /** Apply what changed; a rejection shows beside the trigger. A `model` of `DEFAULT_MODEL` is
   *  "Claude Code's default" (only offered with `allowDefaultModel`). */
  commit: (patch: { model?: string; effort?: string }) => Promise<unknown>;
  /** Offer "Claude Code's default" as a model; a null `model` then reads as that choice. */
  allowDefaultModel?: boolean;
  /** The reply length in force (`low`, `medium` or `high`), null while it is not known yet. */
  verbosity: string | null;
  /** True when the chat has its own reply length rather than following the default. */
  verbosityOwn?: boolean;
  setVerbosity: (level: string) => Promise<unknown>;
  /** Drops the chat's own reply length so it follows the default again (only in a chat). */
  followDefault?: () => Promise<unknown>;
  /** Said under the reply-length row. */
  verbosityNote?: string;
  /** "Set as default for new chats": only in a chat. `isDefault` greys it. */
  makeDefault?: { isDefault: boolean; save: () => Promise<unknown> };
}

/** The title of a reply length: "Short", "Medium" or "Full". */
function verbosityTitle(level: string | null): string {
  return VERBOSITY_OPTIONS.find((o) => o.value === level)?.title ?? '';
}

/** The reply length a picker shows when the device's saved default is all that is known. */
function defaultsAsSettings(d: { model?: string | null; effort?: string; responseVerbosity?: string }): RuntimeSettings {
  return { model: d.model ?? null, effort: d.effort ?? null, responseVerbosity: d.responseVerbosity ?? null } as RuntimeSettings;
}

/** The profile a chat belongs to, for the calls that read or save its new-chat defaults; a chat with
 *  no profile leaves the host to use the one acting now. */
function ownerArgs(chat: ChatRecord): { profileId?: string } {
  return chat.profileId ? { profileId: chat.profileId } : {};
}

/** The chat's model and effort picker. A chat can change its model at any time; where the host
 *  says the conversation will not fit the chosen model's window, the offer beside the error rolls
 *  the chat over into it. */
export function ModelPicker({ chat, ops, loading = false, deviceUid }: { chat: ChatRecord; ops: ChatOps; loading?: boolean; deviceUid?: string }) {
  const shell = useShell();
  const [verbosity, setVerbosity] = useState<{ level: string; own: boolean } | null>(null);
  const [saved, setSaved] = useState<RuntimeSettings | null>(null);
  useEffect(() => {
    // The reply length and the saved default belong to the PC the chat runs on. For a chat there
    // the same `chat_verbosity_get` answers over the wire (intercepted read), and the saved
    // default is read with `devices_composer_defaults`.
    let live = true;
    shell
      .api<{ level: string; own: boolean }>('chat_verbosity_get', { chatId: chat.id })
      .then((v) => live && setVerbosity(v))
      .catch(() => undefined);
    const readSaved = deviceUid
      ? remoteChatOps(shell.api)
          .composerDefaults(chat.id)
          .then((d) => defaultsAsSettings(d))
      : shell.api<RuntimeSettings>('runtime_settings_get', ownerArgs(chat));
    readSaved.then((s) => live && setSaved(s)).catch(() => undefined);
    return () => {
      live = false;
    };
  }, [shell, chat.id, chat.profileId, deviceUid]);
  const isDefault =
    !!saved &&
    !!chat.model &&
    saved.model === chat.model &&
    saved.effort === (chat.effort ?? saved.effort) &&
    (!verbosity || saved.responseVerbosity === verbosity.level);
  const source: PickerSource = {
    model: chat.model ?? null,
    effort: chat.effort ?? null,
    commit: (patch) => ops.setModel(chat.id, patch.model, patch.effort),
    verbosity: verbosity?.level ?? null,
    verbosityOwn: verbosity?.own,
    setVerbosity: (level) => shell.api<{ level: string; own: boolean }>('chat_verbosity_set', { chatId: chat.id, level }).then(setVerbosity),
    followDefault: () => shell.api<{ level: string; own: boolean }>('chat_verbosity_set', { chatId: chat.id, level: null }).then(setVerbosity),
    verbosityNote: 'Applies when this chat’s agent next starts.',
    makeDefault: chat.model
      ? {
          isDefault,
          // "Set as default for new chats" changes the default on the PC that runs the chat,
          // not on this one, and for the profile the chat belongs to (on another PC, the person
          // acting there).
          save: () => {
            const patch = {
              ...(chat.model ? { model: chat.model } : {}),
              ...(chat.effort ? { effort: chat.effort } : {}),
              ...(verbosity ? { responseVerbosity: verbosity.level } : {}),
            };
            return deviceUid
              ? remoteChatOps(shell.api)
                  .composerDefaults(chat.id, patch)
                  .then((d) => setSaved(defaultsAsSettings(d)))
              : shell.api<RuntimeSettings>('runtime_settings_save', { ...patch, ...ownerArgs(chat) }).then(setSaved);
          },
        }
      : undefined,
  };
  return <ModelEffortPicker chat={chat} ops={ops} source={source} shortcut={!chat.sideSourceId} loading={loading} deviceUid={deviceUid} />;
}

/** Settings → Runtime's "Model and effort for new chats": the same picker, saving the default. */
export function DefaultModelPicker({
  ops,
  settings,
  save,
}: {
  ops: ChatOps;
  settings: RuntimeSettings | null;
  save: (patch: { model?: string; effort?: string; responseVerbosity?: string }) => Promise<unknown>;
}) {
  const source: PickerSource = {
    model: settings?.model ?? null,
    effort: settings?.effort ?? null,
    commit: (patch) => save(patch),
    allowDefaultModel: true,
    verbosity: settings?.responseVerbosity ?? null,
    verbosityOwn: true,
    setVerbosity: (level) => save({ responseVerbosity: level }),
    verbosityNote: 'The reply length a new chat starts with.',
  };
  return <ModelEffortPicker ops={ops} source={source} settingsRow />;
}

function ModelEffortPicker({
  chat,
  ops,
  source,
  shortcut = false,
  settingsRow = false,
  loading = false,
  deviceUid,
}: {
  chat?: ChatRecord;
  ops: ChatOps;
  source: PickerSource;
  /** Only the main chat's composer takes Ctrl+Shift+M. */
  shortcut?: boolean;
  /** Drawn as a Settings row's control rather than a composer chip. */
  settingsRow?: boolean;
  /** The app is still checking its runtimes: the chip says so, muted, instead of a model name. */
  loading?: boolean;
  /** The chat runs on another device: its models, reply length and saved default are read and set
   * there, over the wire; the local servers and this PC's own default are left out. */
  deviceUid?: string;
}) {
  const shell = useShell();
  const [catalogue, setCatalogue] = useState<ModelCatalogue | null>(null);
  const [error, setError] = useState<string | null>(null);
  // A model change the host refused as too large for the target's window: the id it refused, so
  // the offer can roll the chat over into that model.
  const [tooLarge, setTooLarge] = useState<string | null>(null);
  // The one question the picker may ask: a roll over, or a switch that unloads another local model.
  const [confirm, setConfirm] = useState<ConfirmSpec | null>(null);
  const working = chat?.status === 'running' || chat?.status === 'starting' || chat?.status === 'stopping';
  const [open, setOpen] = useState(false);
  const [checking, setChecking] = useState(false);
  const [checked, setChecked] = useState(false);
  const [notes, setNotes] = useState<string[]>([]);
  const [effortDraft, setEffortDraft] = useState('');
  // The reply-length row and the key list sit folded behind one line each, so the list keeps the room.
  const [repliesOpen, setRepliesOpen] = useState(false);
  const [keysOpen, setKeysOpen] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    let live = true;
    if (deviceUid) {
      // Another device's list is kept apart from this PC's cached one.
      remoteChatOps(shell.api)
        .catalogue(deviceUid)
        .then((c) => live && setCatalogue(c))
        .catch((e: unknown) => live && setError(String((e as Error).message ?? e)));
      return () => {
        live = false;
      };
    }
    cached ??= ops.catalogue();
    cached
      .then((c) => {
        primeImageLabels(c.images);
        if (live) setCatalogue(c);
      })
      .catch(() => {
        cached = null;
      });
    return () => {
      live = false;
    };
  }, [ops, deviceUid, shell.api]);

  const efforts = catalogue?.efforts?.length ? catalogue.efforts : FALLBACK_EFFORTS;
  // A chat with no model of its own shows the catalogue's first; the new-chat default with none
  // is "Claude Code's default".
  const model = source.model ?? (source.allowDefaultModel ? DEFAULT_MODEL : catalogue?.models[0]?.id) ?? '';
  const effort = source.effort ?? catalogue?.defaultEffort ?? 'xhigh';
  const started = chat?.started ?? false;
  const rows = useMemo(() => {
    // Only a chat's own picker lists the image models: the new-chat default stays a text model.
    const listed = modelRows(catalogue, model === DEFAULT_MODEL ? null : model || null, { pictures: !settingsRow, started });
    return source.allowDefaultModel ? withDefaultRow(listed, DEFAULT_MODEL) : listed;
  }, [catalogue, model, source.allowDefaultModel, settingsRow, started]);
  const options: PickerOption<string>[] = useMemo(
    () =>
      rows.map((r) => ({
        value: r.id,
        title: r.title,
        text: `${r.title} ${r.detail} ${r.search}`,
        subtitle: r.detail ? <span className={`model-picker-status${r.ready ? ' ready' : ''}`}>{r.detail}</span> : undefined,
        disabled: r.disabled,
        muted: !!r.opensSettings,
        group: r.group,
        hint: r.hint,
      })),
    [rows],
  );
  const current = rows.find((r) => r.id === model);
  // The chat's effort is a thinking level when the model is a local one; a picture chat has none.
  const local = isLocalModel(model);
  const picture = isPictureModel(model);
  const stopLabel = local ? thinkingLabel : effortLabel;
  // While the app is still checking its runtimes the chip says so, muted, instead of a model name.
  // The trigger wears the model's own name (the alias when it has one). Before the catalogue has
  // been read, the shared label store answers, so a local model never shows its raw id.
  const labelName = useModelDisplayName(shell.api, shell.bus, source.model, deviceUid ?? null);
  const parts = loading ? null : triggerParts(current?.name ?? labelName ?? (model || 'Default'), effort, local, picture);
  const label = parts ? (parts.rest ? `${parts.name} · ${parts.rest}` : parts.name) : 'Loading…';
  // A chat with its own reply length says so after the effort.
  const shown = !loading && !picture && source.verbosityOwn && !settingsRow && source.verbosity ? `${label} · ${verbosityTitle(source.verbosity)}` : label;

  const close = (focus = true) => {
    setOpen(false);
    if (focus) trigger.current?.focus();
  };
  const openPicker = () => {
    setEffortDraft(effort);
    setRepliesOpen(false);
    setKeysOpen(false);
    setOpen(true);
  };
  const failed = useCallback((e: unknown) => setError(String((e as Error).message ?? e)), []);
  const setLength = (level: string) => {
    setError(null);
    source.setVerbosity(level).catch(failed);
  };

  /**
   * The only thing here that contacts the local servers, once per click: opening the picker never
   * does. The list shows what they said the last time they were asked.
   */
  const checkServers = () => {
    setChecking(true);
    setError(null);
    ops
      .refreshLocalModels()
      .then(({ models, notes: seen }) => {
        setChecked(true);
        setNotes(seen ?? []);
        cached = (cached ?? ops.catalogue()).then((c) => ({ ...c, local: models }));
        return cached.then(setCatalogue);
      })
      .catch(failed)
      .finally(() => setChecking(false));
  };

  /** Hand a change to the host; a refusal shows beside the trigger. */
  const apply = (patch: { model?: string; effort?: string }) => {
    setError(null);
    setTooLarge(null);
    return source.commit(patch).catch((e: unknown) => {
      failed(e);
      // The host measured the conversation against the new model's window and refused: offer
      // the roll over, which starts a fresh chat on that model from a hand-off summary.
      if ((e as { code?: unknown })?.code === 'too_large' && patch.model) setTooLarge(patch.model);
    });
  };

  const commit = (id: string | undefined, chosenEffort = effortDraft) => {
    const row = rows.find((r) => r.id === id);
    if (row?.opensSettings) {
      // A local server or image generation that is switched off: take the person to where it is
      // turned on, change nothing.
      close(false);
      requestPane(row.opensSettings);
      shell.openDialog(SETTINGS_DIALOG);
      return;
    }
    const target = row && !row.disabled ? row : current;
    // An image model has no effort: the chat keeps the one it had for when it moves back to text.
    const next = { model: target?.id ?? model, effort: target?.picture ? effort : chosenEffort || effort };
    close();
    const patch = commitPatch({ model, effort }, next);
    if (!patch) return;
    // A switch in a chat that loads one local model over another asks first: the loaded one is
    // unloaded from the graphics card, which other chats on it will feel.
    const unloads = chat && patch.model ? unloadsFor(catalogue, patch.model) : null;
    if (unloads) {
      setConfirm({
        title: `This will unload ${unloads}`,
        body: `${target?.name ?? 'The chosen model'} loads in its place on the graphics card. Other chats on ${unloads} wait until it is loaded again.`,
        confirm: 'Switch',
        onConfirm: () => void apply(patch),
      });
      return;
    }
    void apply(patch);
  };

  /** The roll over this chat's too-large refusal points at, confirmed before anything runs. */
  const offerRollOver = () => {
    const target = tooLarge;
    if (!target || !chat) return;
    const name = rows.find((r) => r.id === target)?.title ?? target;
    setConfirm({
      title: 'Roll over into this model?',
      body:
        `The conversation is larger than ${name} can take into its window. The agent in “${chat.title || 'Untitled chat'}” ` +
        'writes a short hand-off, a new chat on the chosen model starts from it, and this chat is archived. ' +
        'Running work in this chat is not carried over.',
      confirm: 'Roll over',
      onConfirm: () =>
        rollOverChat(ops, chat.id, (m) => setError(m), target).then((ok) => {
          if (ok) setTooLarge(null);
        }),
    });
  };

  const length = source.verbosity ?? 'low';
  return (
    <span
      className="model-picker"
      onKeyDown={(e) => {
        // Left and Right step the effort while the popover is open (its own keys cover the list);
        // with Alt they step the reply length. A key the reply-length control already took is not
        // taken twice. A picture chat has neither.
        if (open && !picture && !e.defaultPrevented && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
          e.preventDefault();
          const dir = e.key === 'ArrowRight' ? 1 : -1;
          if (e.altKey) {
            const next = stepEffort(LEVELS, length, dir);
            if (next !== source.verbosity) setLength(next);
          } else {
            setEffortDraft((x) => stepEffort(efforts, x || effort, dir));
          }
        }
      }}
    >
      {/* One registration per binding id: only the main chat's composer takes the shortcut, so a
          side chat closing cannot remove it. */}
      {shortcut && <PickerShortcut run={() => (open ? close() : openPicker())} />}
      <button
        ref={trigger}
        type="button"
        className={settingsRow ? 'ui-picker-trigger settings' : `ui-picker-trigger compact${loading ? ' loading' : ''}`}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={`Model and effort: ${shown}`}
        title={`${shown} · ${picture ? 'Picture chat' : local ? 'Local model' : 'Claude Code'}${shortcut ? ' · Ctrl+Shift+M' : ''}`}
        data-testid={settingsRow ? 'runtime-model' : 'model-picker'}
        onClick={() => (open ? close() : openPicker())}
        onKeyDown={(e) => {
          if (e.key === 'ArrowDown' && !open) {
            e.preventDefault();
            openPicker();
          }
        }}
      >
        <span className="ui-picker-value">
          {parts && !settingsRow ? parts.name : shown}
          {/* The effort and reply length give way before the model's name does (see composer.css). */}
          {parts && !settingsRow && shown.length > parts.name.length && <span className="ui-picker-extra">{shown.slice(parts.name.length)}</span>}
        </span>
        <span className={`ui-picker-chevron${open ? ' open' : ''}`}>
          <IconChevronDown size={12} />
        </span>
      </button>
      {error && (
        <span className="model-picker-error" role="alert">
          {error}
        </span>
      )}
      {tooLarge && chat && (
        // A roll over asks the agent for a hand-off, which needs a chat with no turn running: the
        // offer waits, and comes alive as soon as the turn ends.
        <button
          type="button"
          className="model-picker-link"
          data-testid="model-roll-over-offer"
          disabled={working}
          title={working ? 'A roll over can start when the current turn ends.' : undefined}
          onClick={offerRollOver}
        >
          {working ? 'Roll over after this turn' : 'Roll over into it'}
        </button>
      )}
      {confirm && <ConfirmDialog spec={confirm} onClose={() => setConfirm(null)} />}
      {open && (
        <PickerPopover
          // Placed once when it mounts: a list that grows after a check (more rows), or a folded
          // line that opens, must be placed again.
          key={`${options.length}-${repliesOpen}-${keysOpen}`}
          anchor={trigger}
          value={model}
          options={options}
          label="Model"
          heading={picture ? 'Model' : 'Model and effort'}
          searchable
          searchPlaceholder="Find a model…"
          className="model-picker-pop"
          alignEnd={settingsRow}
          testId="model-picker-pop"
          hideHints
          onClose={() => close()}
          onPick={(id) => commit(id)}
          footer={
            <>
              {!picture && (
                <div className="model-picker-effort" data-testid="effort-picker">
                  <span className="model-picker-caption">{local ? 'Thinking' : 'Effort'}</span>
                  <span className="model-picker-stops" role="radiogroup" aria-label={local ? 'Thinking' : 'Effort'}>
                    {efforts.map((x, i) => {
                      const at = efforts.indexOf(effortDraft || effort);
                      return (
                        <button
                          key={x}
                          type="button"
                          role="radio"
                          aria-checked={i === at}
                          aria-label={stopLabel(x)}
                          title={stopLabel(x)}
                          className={`model-picker-stop${i <= at ? ' lit' : ''}${i === at ? ' on' : ''}`}
                          onClick={() => commit(model, x)}
                        >
                          <span />
                        </button>
                      );
                    })}
                  </span>
                  <span className="model-picker-effort-value">{stopLabel(effortDraft || effort)}</span>
                </div>
              )}
              {/* A picture chat has no agent, so neither a reply length nor a default to save. */}
              {!picture &&
                (repliesOpen ? (
                  <>
                    <div className="model-picker-verbosity" data-testid="verbosity-picker">
                      <span className="model-picker-caption">Replies</span>
                      <Segmented<string>
                        label="Reply length"
                        testId="verbosity-segments"
                        value={length}
                        options={VERBOSITY_OPTIONS.map((o) => ({ value: o.value, label: o.title }))}
                        onChange={setLength}
                      />
                      {source.followDefault && source.verbosityOwn && (
                        <button
                          type="button"
                          className="model-picker-link"
                          data-testid="verbosity-follow-default"
                          onClick={() => {
                            setError(null);
                            source.followDefault?.().catch(failed);
                          }}
                        >
                          Follow default
                        </button>
                      )}
                    </div>
                    {source.verbosityNote && <div className="model-picker-note">{source.verbosityNote}</div>}
                  </>
                ) : (
                  <button type="button" className="model-picker-line" data-testid="verbosity-open" aria-expanded={false} onClick={() => setRepliesOpen(true)}>
                    <span className="model-picker-caption">Replies</span>
                    <span className="model-picker-line-value">
                      {verbosityTitle(length)}
                      {source.followDefault && source.verbosityOwn ? ' · this chat only' : ''}
                    </span>
                    <IconChevronDown size={12} />
                  </button>
                ))}
              {source.makeDefault && !picture && (
                <div className="model-picker-default">
                  <button
                    type="button"
                    className="model-picker-link"
                    data-testid="make-default"
                    aria-pressed={source.makeDefault.isDefault}
                    disabled={source.makeDefault.isDefault}
                    onClick={() => {
                      setError(null);
                      source.makeDefault?.save().catch(failed);
                    }}
                  >
                    <IconStar size={12} filled={source.makeDefault.isDefault} />{' '}
                    {source.makeDefault.isDefault ? 'This is the default for new chats' : 'Set as default for new chats'}
                  </button>
                </div>
              )}
              {/* One small line at the foot: the local servers' last answer with Check servers, and
                  the keys, folded. */}
              <div className="model-picker-foot" data-testid="local-check">
                {!deviceUid ? (
                  <span className="model-picker-foot-local">
                    <span className="model-picker-local-hint" data-testid="local-hint">
                      {localHint(catalogue, checked, notes)}
                    </span>
                    <button type="button" className="model-picker-link" data-testid="check-servers" disabled={checking} onClick={checkServers}>
                      {checking ? 'Checking…' : 'Check servers'}
                    </button>
                  </span>
                ) : (
                  <span />
                )}
                <button type="button" className="model-picker-link model-picker-keys-toggle" data-testid="picker-keys" aria-expanded={keysOpen} onClick={() => setKeysOpen((x) => !x)}>
                  Keys
                </button>
              </div>
              {keysOpen && (
                <div className="model-picker-keys" data-testid="picker-keys-help">
                  <span>
                    <kbd>↑</kbd> <kbd>↓</kbd> model
                  </span>
                  {!picture && (
                    <span>
                      <kbd>←</kbd> <kbd>→</kbd> {local ? 'thinking' : 'effort'}
                    </span>
                  )}
                  {!picture && !deviceUid && (
                    <span>
                      <kbd>Alt</kbd> <kbd>←</kbd> <kbd>→</kbd> replies
                    </span>
                  )}
                  <span>
                    <kbd>↵</kbd> choose
                  </span>
                  {shortcut && (
                    <span>
                      <kbd>Ctrl+Shift+M</kbd> open
                    </span>
                  )}
                </div>
              )}
            </>
          }
        />
      )}
    </span>
  );
}

function PickerShortcut({ run }: { run: () => void }) {
  useBinding({ id: 'composer.modelPicker', title: 'Open the model and effort picker', defaultKeys: 'Ctrl+Shift+M', run });
  return null;
}
