// The unified model and effort picker: one compact trigger reading "Model · Effort" and a searchable
// list of models. Up/Down move through the list, Left/Right step the effort, Enter commits both (or
// opens or closes the section heading it is on); a click on a model or an effort stop commits it at
// once. Ctrl+Shift+M (or whatever it is rebound to) opens it. A change applies from the next turn
// (the host acknowledges within 10 s); a failed save shows an error beside the trigger.
//
// The list reads at a glance: sections (Claude, Local, Pay as you go, Pictures) that fold, and only
// the one holding the current model is open when the picker opens. Each row is the model's friendly name
// (a Claude model's with its version, a local one's alias or default short name), a line saying
// what it is best for, a small status tag where there is one (loaded, starts when you use it,
// ComfyUI running, a pay-as-you-go model's price) and a star: filled on the model new chats open on,
// shown on hover on the others, and a click makes that model the default with the effort last picked
// for it. Picture models and pay-as-you-go models have no star: they can never be the default. The
// current model's row opens to show its effort stops, only for a model that takes one (not an older
// Haiku, not an image model); the stops of a model that is not Claude set how much it thinks. Picking another model starts it at the effort last picked for it. The key list
// sits behind "Keys" beside the esc hint. Settings → Runtime uses the same picker for the new-chat
// default, without the image models, without stars (the ticked model is the default there) and
// with "Claude Code's default" while that is still the choice, so nothing else chooses model and
// effort.
//
// The local servers are asked what they have, and which model is loaded, when the Local section
// opens (or the picker opens on it), at most once every 15 seconds; a list that has no Local
// section yet is checked when the picker opens, so servers never seen can appear, but only where a
// local server is set up and switched on. The check never starts a server, and a closed section
// asks nothing. While the graphics card is reserved a padlock beside the Local heading says why, who
// holds it and until when, and offers to turn local models back on where they are unloaded.
//
// A chat can change its text model at any time, between Claude and a local server in either
// direction: the next turn runs on the new model with the conversation carried over. A switch that
// loads one local model over another asks first, since the loaded one is unloaded. Where the host
// says the conversation is larger than the chosen model's window, the error comes with a "Roll over
// into it" offer: a fresh chat on that model starting from a hand-off summary.
//
// An image model makes the chat a picture chat: each message is the picture's prompt, and the chat
// has no effort or tools. Only a chat that has not started on a text model can become one (its
// image rows are greyed with the reason); a picture chat can move to a text model.
//
// A pay-as-you-go model costs money each time it is used. Its row shows the price per million
// tokens; until its key is saved the rows are greyed and open the Settings page where it is typed.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ChatOps } from '../api/ops.ts';
import type { ChatRecord, ModelCatalogue } from '../api/types.ts';
import { DEFAULT_MODEL, type RuntimeSettings } from '../settings/runtime/model.ts';
import { useShell } from '../shell/context.ts';
import { remoteChatOps } from '../api/devices.ts';
import { primeCatalogueLabels, useModelDisplayName } from '../state/modelNames.ts';
import { isPaidModelId } from '../state/localModel.ts';
import { rollOverChat } from '../sidebar/actions.ts';
import { ConfirmDialog, Tooltip, type ConfirmSpec } from '../ui/index.ts';
import { useGpuActions, useLockView } from '../gpu/GpuControl.tsx';
import { GpuPadlock } from '../gpu/GpuPadlock.tsx';
import { padlock } from '../gpu/model.ts';
import { requestPane } from '../settings/registry.ts';
import { localModelsOps } from '../settings/localmodels/api.ts';
import { SETTINGS_DIALOG } from '../settings/SettingsDialog.tsx';
import { useBinding, useChord } from '../ui/hooks.ts';
import { IconChevronDown, IconStar } from '../ui/icons.tsx';
import { PickerPopover, type PickerOption } from '../ui/Picker.tsx';
import {
  commitPatch,
  effortKind,
  effortLabel,
  FALLBACK_EFFORTS,
  isLocalModel,
  isPictureModel,
  LOCAL_CHECK_MS,
  localNote,
  modelRows,
  nextChoice,
  openGroupsFor,
  PAID_GROUP,
  PAID_KEY_HINT,
  resolveModel,
  rowSearchText,
  starFor,
  stepEffort,
  thinkingLabel,
  triggerParts,
  unloadsFor,
  withDefaultRow,
} from './modelEffort.ts';

/** When any picker last asked the local servers: the 15-second spacing holds across pickers. */
let lastCheckAt = 0;

const BINDING = 'composer.modelPicker';

/** Where a picker reads its choice from and writes it to: a chat, or the new-chat default. */
export interface PickerSource {
  model: string | null;
  effort: string | null;
  /** Apply what changed; a rejection shows beside the trigger. A `model` of `DEFAULT_MODEL` is
   *  "Claude Code's default" (only offered with `allowDefaultModel`). */
  commit: (patch: { model?: string; effort?: string }) => Promise<unknown>;
  /** Offer "Claude Code's default" as a model while it is the choice; a null `model` reads as it. */
  allowDefaultModel?: boolean;
  /** The model new chats open on, when the source knows it better than the catalogue (another
   *  PC's chat, Settings' own value); undefined reads the catalogue's. */
  defaultModel?: string | null;
  /** Make a model the default for new chats with the effort it starts at; answers the default
   *  model as saved. Without it the rows have no stars. */
  saveDefault?: (model: string, effort: string) => Promise<string | null>;
  /** The person whose new-chat default and last efforts the catalogue answers for. */
  profileId?: string;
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
  // A chat on another PC: the default for new chats is that PC's, read and saved there over the
  // wire. On this PC the catalogue answers it for the chat's own person.
  const [remoteDefault, setRemoteDefault] = useState<string | null | undefined>(undefined);
  useEffect(() => {
    if (!deviceUid) return;
    let live = true;
    remoteChatOps(shell.api)
      .composerDefaults(chat.id)
      .then((d) => live && setRemoteDefault(d.model ?? null))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [shell, chat.id, deviceUid]);
  const source: PickerSource = {
    model: chat.model ?? null,
    effort: chat.effort ?? null,
    commit: (patch) => ops.setModel(chat.id, patch.model, patch.effort),
    profileId: chat.profileId || undefined,
    defaultModel: deviceUid ? remoteDefault : undefined,
    // The star changes the default on the PC that runs the chat, for the person the chat belongs to.
    saveDefault: (model, effort) =>
      deviceUid
        ? remoteChatOps(shell.api)
            .composerDefaults(chat.id, { model, effort })
            .then((d) => {
              setRemoteDefault(d.model ?? null);
              return d.model ?? null;
            })
        : shell.api<RuntimeSettings>('runtime_settings_save', { model, effort, ...ownerArgs(chat) }).then((s) => s.model ?? null),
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
  save: (patch: { model?: string; effort?: string }) => Promise<unknown>;
}) {
  const source: PickerSource = {
    model: settings?.model ?? null,
    effort: settings?.effort ?? null,
    commit: (patch) => save(patch),
    allowDefaultModel: true,
    defaultModel: settings?.model ?? DEFAULT_MODEL,
    // No stars here: the chosen model is the default for new chats, and its tick already says so.
  };
  return <ModelEffortPicker ops={ops} source={source} settingsRow />;
}

/** The star at a row's right: filled on the default for new chats, a click makes the row it. */
function StarButton({ on, name, onPick }: { on: boolean; name: string; onPick: () => void }) {
  const label = on ? `${name} is the default for new chats` : `Make ${name} the default for new chats`;
  return (
    <button
      type="button"
      className={`model-star${on ? ' on' : ''}`}
      data-testid="model-star"
      aria-pressed={on}
      aria-label={label}
      title={label}
      // The search box keeps the focus, so the keys still move through the list.
      onMouseDown={(e) => e.preventDefault()}
      onClick={(e) => {
        // The row itself would pick the model.
        e.stopPropagation();
        if (!on) onPick();
      }}
    >
      <IconStar size={13} filled={on} />
    </button>
  );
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
  /** Only the main chat's composer takes the open shortcut. */
  shortcut?: boolean;
  /** Drawn as a Settings row's control rather than a composer chip. */
  settingsRow?: boolean;
  /** The app is still checking its runtimes: the chip says so, muted, instead of a model name. */
  loading?: boolean;
  /** The chat runs on another device: its models and saved default are read and set there, over
   * the wire; the local servers of this PC are not asked. */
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
  const [openGroups, setOpenGroups] = useState<ReadonlySet<string>>(() => new Set());
  const [checking, setChecking] = useState(false);
  const [checked, setChecked] = useState(false);
  const [notes, setNotes] = useState<string[]>([]);
  const [effortDraft, setEffortDraft] = useState('');
  // A star just clicked, shown at once and kept until the catalogue is read again.
  const [starred, setStarred] = useState<string | null | undefined>(undefined);
  const trigger = useRef<HTMLButtonElement>(null);
  const openChord = useChord(BINDING);

  /** The models as the host lists them now; read on mount and again each time the picker opens, so
   *  the stars, the last efforts and the local models' states are current. */
  const read = useCallback((): Promise<ModelCatalogue> => {
    if (deviceUid) return remoteChatOps(shell.api).catalogue(deviceUid);
    return ops.catalogue(false, source.profileId).then((c) => {
      primeCatalogueLabels(c);
      return c;
    });
  }, [deviceUid, shell.api, ops, source.profileId]);

  useEffect(() => {
    let live = true;
    read()
      .then((c) => live && setCatalogue(c))
      // Another device's list failing is worth saying; this PC's simply leaves the list empty.
      .catch((e: unknown) => live && deviceUid && setError(String((e as Error).message ?? e)));
    return () => {
      live = false;
    };
  }, [read, deviceUid]);

  // The graphics card's lock, read while the list is open. Another PC's chat uses that PC's card.
  const lock = useLockView(open && !deviceUid);
  const gpu = useGpuActions(lock.view, lock.set);
  const held = padlock(lock.view, Date.now());
  const unloaded = held?.canTurnOn ?? false;

  const efforts = catalogue?.efforts?.length ? catalogue.efforts : FALLBACK_EFFORTS;
  // A chat with no model of its own, or one on Claude Code's `default`, shows the model that
  // resolves to; the new-chat default with none is "Claude Code's default".
  const model = source.allowDefaultModel ? (source.model ?? DEFAULT_MODEL) : (resolveModel(catalogue, source.model ?? DEFAULT_MODEL) ?? '');
  const effort = source.effort ?? catalogue?.defaultEffort ?? 'xhigh';
  const started = chat?.started ?? false;
  const rows = useMemo(() => {
    // Only a chat's own picker lists the image and pay-as-you-go models: the new-chat default is neither.
    const listed = modelRows(catalogue, model === DEFAULT_MODEL ? null : model || null, { ownChat: !settingsRow, started, unloaded });
    return source.allowDefaultModel && model === DEFAULT_MODEL ? withDefaultRow(listed, DEFAULT_MODEL) : listed;
  }, [catalogue, model, source.allowDefaultModel, settingsRow, started, unloaded]);
  // The model new chats open on, as a row: a default still on Claude Code's own reads as the model
  // it resolves to, except in Settings, where that choice is a row of its own.
  const savedDefault = starred !== undefined ? starred : source.defaultModel !== undefined ? source.defaultModel : (catalogue?.defaultModel ?? null);
  const starModel = settingsRow ? savedDefault : resolveModel(catalogue, savedDefault ?? DEFAULT_MODEL);
  const current = rows.find((r) => r.id === model);
  const picture = isPictureModel(model);
  const runsOn = picture ? 'Picture chat' : isLocalModel(model) ? 'Local model' : isPaidModelId(model) ? PAID_GROUP : 'Claude Code';
  const kind = effortKind(model);
  const stopLabel = kind === 'thinking' ? thinkingLabel : effortLabel;
  // While the app is still checking its runtimes the chip says so, muted, instead of a model name.
  // The trigger wears the model's own name (the alias when it has one). Before the catalogue has
  // been read, the shared label store answers, so a local model never shows its raw id.
  const labelName = useModelDisplayName(shell.api, shell.bus, source.model, deviceUid ?? null);
  const parts = loading ? null : triggerParts(current?.name ?? labelName ?? (model && model !== DEFAULT_MODEL ? model : 'Claude'), effort, kind === 'thinking', picture || !kind);
  const label = parts ? (parts.rest ? `${parts.name} · ${parts.rest}` : parts.name) : 'Loading…';

  const failed = useCallback((e: unknown) => setError(String((e as Error).message ?? e)), []);

  /** Ask the local servers what they have now and which model is loaded (never starting one), at
   *  most once every 15 seconds across pickers; another PC's chat asks nothing here. */
  const check = useCallback(() => {
    if (deviceUid || Date.now() - lastCheckAt < LOCAL_CHECK_MS) return;
    lastCheckAt = Date.now();
    setChecking(true);
    ops
      .checkLocalModels()
      .then(({ models, notes: said }) => {
        setChecked(true);
        setNotes(said ?? []);
        setCatalogue((c) => (c ? { ...c, local: models } : c));
      })
      .catch(() => setNotes(['The local servers could not be checked.']))
      .finally(() => setChecking(false));
  }, [deviceUid, ops]);

  // Local models came back while the list is open: ask the servers again.
  const wasUnloaded = useRef(false);
  useEffect(() => {
    if (open && wasUnloaded.current && lock.view && !unloaded) {
      lastCheckAt = 0;
      if (openGroups.has('Local')) check();
    }
    wasUnloaded.current = unloaded;
  }, [open, unloaded, lock.view, openGroups, check]);

  const close = (focus = true) => {
    setOpen(false);
    if (focus) trigger.current?.focus();
  };
  /** A list with no Local section asks on opening, so a server never seen can appear, but only
   *  where a local server is set up and switched on: a PC with none never asks. */
  const checkIfServers = () => {
    if (deviceUid) return;
    localModelsOps(shell.api)
      .state()
      .then((s) => s.servers.some((x) => x.enabled) && check())
      .catch(() => undefined);
  };
  const openPicker = () => {
    const groups = openGroupsFor(rows, model);
    // The Local section asks the servers when it opens (or the picker opens on it).
    const asks = groups.includes('Local');
    const unseen = !rows.some((r) => r.group === 'Local');
    setEffortDraft(effort);
    setOpenGroups(new Set(groups));
    setError(null);
    setOpen(true);
    read()
      .then((c) => {
        setCatalogue(c);
        setStarred(undefined);
        if (asks) check();
        else if (!c.local?.length && !c.offServers?.length) checkIfServers();
      })
      .catch(() => (asks ? check() : unseen ? checkIfServers() : undefined));
  };
  const toggleGroup = (group: string) => {
    const opening = !openGroups.has(group);
    const next = new Set(openGroups);
    if (opening) next.add(group);
    else next.delete(group);
    setOpenGroups(next);
    if (opening && group === 'Local') check();
  };

  /** Make a model the default for new chats, starting at the effort last picked for it. */
  const makeDefault = (id: string) => {
    if (!source.saveDefault) return;
    setError(null);
    const at = id === model ? effortDraft || effort : (catalogue?.lastEfforts?.[id] ?? effort);
    setStarred(id);
    source
      .saveDefault(id, at)
      .then((saved) => setStarred(saved))
      .catch((e: unknown) => {
        setStarred(undefined);
        failed(e);
      });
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

  const openPane = (pane: string) => {
    close(false);
    requestPane(pane);
    shell.openDialog(SETTINGS_DIALOG);
  };

  const commit = (id: string | undefined, chosenEffort = effortDraft) => {
    const row = rows.find((r) => r.id === id);
    if (row?.opensSettings) {
      // A local server or image generation that is switched off, or a model whose key is missing:
      // take the person to where that is put right, change nothing.
      openPane(row.opensSettings);
      return;
    }
    const target = row && !row.disabled ? row : current;
    const next = nextChoice({ model, effort }, target?.id ?? model, chosenEffort, catalogue?.lastEfforts);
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

  /** The padlock's offer: what is holding the card, and turning local models back on. */
  const offerTurnOn = () => {
    if (!held) return;
    close(false);
    setConfirm({
      title: 'Turn local models back on?',
      body: held.lines.join(' '),
      confirm: 'Turn back on',
      onConfirm: () =>
        gpu.turnOn().then(() => {
          // The next look at the list asks the servers afresh.
          lastCheckAt = 0;
        }),
    });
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

  const options: PickerOption<string>[] = rows.map((r) => {
    const star = source.saveDefault ? starFor(r, starModel) : null;
    return {
      value: r.id,
      title: r.title,
      text: rowSearchText(r),
      subtitle: r.bestFor,
      disabled: r.disabled,
      muted: !!r.opensSettings,
      group: r.group,
      hint: r.hint,
      trailing:
        r.detail || star ? (
          <span className="model-picker-trail">
            {r.detail && <span className={`model-picker-tag${r.ready ? ' ready' : ''}`}>{r.detail}</span>}
            {star ? (
              <StarButton on={star === 'on'} name={r.title} onPick={() => makeDefault(r.id)} />
            ) : (
              // A row with no star keeps its tag in line with the others.
              source.saveDefault && <span className="model-star-slot" aria-hidden="true" />
            )}
          </span>
        ) : undefined,
    };
  });

  // The current model's row opens to show its effort stops, when it takes an effort.
  const stops = (o: PickerOption<string>) =>
    o.value === model && kind ? (
      <div className="model-picker-effort" data-testid="effort-picker">
        <span className="model-picker-caption">{kind === 'thinking' ? 'Thinking' : 'Effort'}</span>
        <span className="model-picker-stops" role="radiogroup" aria-label={kind === 'thinking' ? 'Thinking' : 'Effort'}>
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
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => commit(model, x)}
              >
                <span />
              </button>
            );
          })}
        </span>
        <span className="model-picker-effort-value">{stopLabel(effortDraft || effort)}</span>
      </div>
    ) : null;

  const note = localNote(catalogue, checking, checked, notes);
  const keys = (
    <span className="model-picker-keys" data-testid="picker-keys-help">
      <span>
        <kbd>↑</kbd> <kbd>↓</kbd> move through the list
      </span>
      {kind && (
        <span>
          <kbd>←</kbd> <kbd>→</kbd> {kind === 'thinking' ? 'thinking' : 'effort'}
        </span>
      )}
      <span>
        <kbd>↵</kbd> choose, or open a section
      </span>
      {shortcut && openChord && (
        <span>
          <kbd>{openChord}</kbd> open this picker
        </span>
      )}
    </span>
  );

  return (
    <span
      className="model-picker"
      onKeyDown={(e) => {
        // Left and Right step the effort while the popover is open (its own keys cover the list),
        // for a model that takes one.
        if (open && kind && !e.defaultPrevented && !e.altKey && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
          e.preventDefault();
          setEffortDraft((x) => stepEffort(efforts, x || effort, e.key === 'ArrowRight' ? 1 : -1));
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
        aria-label={`Model and effort: ${label}`}
        title={`${label} · ${runsOn}${shortcut && openChord ? ` · ${openChord}` : ''}`}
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
          {parts && !settingsRow ? parts.name : label}
          {/* The effort gives way before the model's name does (see composer.css). */}
          {parts && !settingsRow && label.length > parts.name.length && <span className="ui-picker-extra">{label.slice(parts.name.length)}</span>}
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
          anchor={trigger}
          value={model}
          options={options}
          label="Model"
          heading={picture ? 'Model' : 'Model and effort'}
          headingExtra={
            <Tooltip text={keys} delayMs={150}>
              <span className="model-picker-keys-label" tabIndex={0} data-testid="picker-keys">
                Keys
              </span>
            </Tooltip>
          }
          searchable
          searchPlaceholder="Find a model…"
          className="model-picker-pop"
          alignEnd={settingsRow}
          testId="model-picker-pop"
          hideHints
          openGroups={openGroups}
          onToggleGroup={toggleGroup}
          groupTestId="model-group-toggle"
          groupNote={(g) =>
            g === 'Local' && !deviceUid && note && !checking ? (
              <span data-testid="local-note">{note}</span>
            ) : g === PAID_GROUP && rows.some((r) => r.paid && r.opensSettings) ? (
              <button type="button" className="text-link" data-testid="paid-note" onMouseDown={(e) => e.preventDefault()} onClick={() => openPane('payg')}>
                {PAID_KEY_HINT}
              </button>
            ) : null
          }
          groupExtra={(g) =>
            g === PAID_GROUP && openGroups.has(g) ? (
              <span className="model-picker-group-end">
                <span className="model-picker-checking">per million tokens</span>
              </span>
            ) : g === 'Local' && !deviceUid ? (
              <span className="model-picker-group-end">
                {/* A check comes and goes in a moment: beside the heading it moves no rows. */}
                {checking && openGroups.has(g) && (
                  <span className="model-picker-checking" data-testid="local-note">
                    {note}
                  </span>
                )}
                {held && <GpuPadlock view={held} onTurnOn={offerTurnOn} />}
              </span>
            ) : null
          }
          rowExtra={stops}
          onClose={() => close()}
          onPick={(id) => commit(id)}
        />
      )}
    </span>
  );
}

function PickerShortcut({ run }: { run: () => void }) {
  useBinding({ id: BINDING, title: 'Open the model and effort picker', defaultKeys: 'Ctrl+Shift+M', run });
  return null;
}
