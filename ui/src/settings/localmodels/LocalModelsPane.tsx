// Settings → Local models: the model servers on this machine (Strata, Ollama, llama.cpp), their keys, and how
// chats on local models run. This pane shows what Helm already holds when it opens, and contacts a
// server only for Test or "Check servers" (the model picker's Local section asks too, never starting
// a server). A key is write-only (set, replace, forget; it is never shown).
// Server fields are drafts until Save; the settings below the list save as they change.

import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useGpuActions, useLockView } from '../../gpu/GpuControl.tsx';
import { lockSentence } from '../../gpu/model.ts';
import { useShell } from '../../shell/context.ts';
import { primeLocalLabels } from '../../state/modelNames.ts';
import { Button, Picker, SettingRow, TextArea, TextInput, Switch, Tooltip} from '../../ui/index.ts';
import { shortName } from '../../composer/modelEffort.ts';
import type { ModelCatalogue } from '../../api/types.ts';
import { localModelsOps, type SettingsPatch } from './api.ts';
import {
  clampTo,
  COMPARE_OPTIONS,
  draftIssue,
  draftProblem,
  effortChoices,
  gamesProblem,
  hide,
  hiddenText,
  KIND_LABEL,
  LLAMA_ARGS_EXAMPLE,
  newDraft,
  parseGames,
  parseNames,
  ceilingText,
  rangeText,
  reachText,
  sourceEdit,
  sourceLabel,
  sourceOptions,
  SOURCES,
  withSource,
  sameDrafts,
  show,
  stepUpOptions,
  TOOLS_OPTIONS,
  toDraft,
  type CompareModel,
  type LocalModelsState,
  type ModelNameView,
  type Range,
  type ChatSource,
  type ClaudeChoice,
  type SourceEdit,
  type ServerDraft,
  type TestResult,
  type ToolsSetup,
  type DraftField,
} from './model.ts';
import './localmodels.css';
import { IconInfo } from '../../ui/icons.tsx';

/** The llama.cpp fields whose problem is said under the field itself (they show while Helm starts the server). */
const LLAMA_FIELDS: readonly DraftField[] = ['program', 'modelFile', 'draftFile', 'args', 'needGb'];

function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

export function LocalModelsPane() {
  const shell = useShell();
  const ops = useMemo(() => localModelsOps(shell.api), [shell.api]);
  const [state, setState] = useState<LocalModelsState | null>(null);
  const [drafts, setDrafts] = useState<ServerDraft[]>([]);
  const [keyDrafts, setKeyDrafts] = useState<Record<string, string>>({});
  const [tests, setTests] = useState<Record<string, TestResult | 'running'>>({});
  const [checking, setChecking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  /** Why the host refused the last Save servers, said beside the button. */
  const [saveError, setSaveError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  /** Claude's models, which the per-source lists offer beside the local ones. */
  const [claude, setClaude] = useState<ClaudeChoice[]>([]);
  useEffect(() => {
    let live = true;
    shell
      .api<ModelCatalogue>('model_catalogue', { harness: 'claude' })
      .then((c) => live && setClaude(c.models.map((m) => ({ id: m.id, name: shortName(m.name) }))))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [shell]);
  const [gamesText, setGamesText] = useState<string | null>(null);
  const [hiddenDraft, setHiddenDraft] = useState<string | null>(null);
  const lock = useLockView();
  const gpu = useGpuActions(lock.view, lock.set);

  const baseline = useMemo(() => (state?.servers ?? []).map(toDraft), [state]);
  const dirty = !sameDrafts(drafts, baseline);
  const dirtyRef = useRef(false);
  dirtyRef.current = dirty;

  /** Takes in the host's state; the server cards follow it unless the user is in the middle of editing them. */
  const adopt = useCallback((s: LocalModelsState) => {
    setState(s);
    // The same names feed the top bar chip and the composer's model line everywhere else.
    primeLocalLabels(s);
    if (!dirtyRef.current) setDrafts(s.servers.map(toDraft));
  }, []);

  useEffect(() => {
    let live = true;
    // Opening shows what Helm holds, and asks no server anything.
    void ops
      .state()
      .then((s) => live && adopt(s))
      .catch((e: unknown) => live && setError(errorText(e)));
    // Other changes (an agent's settings tool, another window) refresh the view without asking the servers.
    const off = shell.bus.on('local_models', () => void ops.state().then((s) => live && adopt(s)).catch(() => undefined));
    return () => {
      live = false;
      off();
    };
  }, [shell, ops, adopt]);

  /** Run one action: clear the old messages, show its error if it fails. */
  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      await action();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const patchDraft = (key: string, patch: Partial<ServerDraft>) => setDrafts((list) => list.map((d) => (d.key === key ? { ...d, ...patch } : d)));
  const problem = drafts.map(draftProblem).find((p) => p !== null) ?? null;

  const saveServers = () =>
    run(async () => {
      setSaveError(null);
      try {
        const s = await ops.saveServers(drafts);
        setState(s);
        setDrafts(s.servers.map(toDraft));
        setNote('Saved.');
      } catch (e) {
        // Said next to the button that was pressed, not at the foot of the pane.
        setSaveError(errorText(e));
      }
    });

  const saveSettings = (patch: SettingsPatch) =>
    run(async () => {
      adopt(await ops.saveSettings(patch));
    });

  const setKey = (id: string) =>
    run(async () => {
      adopt(await ops.setKey(id, keyDrafts[id] ?? ''));
      setKeyDrafts((k) => ({ ...k, [id]: '' }));
      setNote('Key saved.');
    });

  const forgetKey = (id: string) =>
    run(async () => {
      adopt(await ops.forgetKey(id));
      setNote('Key forgotten.');
    });

  const test = async (id: string) => {
    setTests((t) => ({ ...t, [id]: 'running' }));
    try {
      const r = await ops.test(id);
      setTests((t) => ({ ...t, [id]: r }));
      void ops.state().then(adopt).catch(() => undefined);
    } catch (e) {
      setTests((t) => ({ ...t, [id]: { ok: false, message: errorText(e) } }));
    }
  };

  /** Asks every enabled server what it has; the one thing besides Test that contacts them. */
  const checkServers = async () => {
    setChecking(true);
    setError(null);
    setNote(null);
    try {
      await ops.refresh();
      adopt(await ops.state());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setChecking(false);
    }
  };

  const remove = (key: string) => setDrafts((list) => list.filter((d) => d.key !== key));

  const s = state;
  const sources = s?.sourceModels;
  const sourceMax = s?.sourceMax ?? 4;
  const named = s?.modelNames ?? [];
  // Every save sends all five lists, so what the page shows is exactly what is saved.
  const editSource = (key: ChatSource, edit: SourceEdit) => s && void saveSettings({ sourceModels: withSource(sources, key, sourceEdit(sources?.[key] ?? [], edit, sourceMax)) });
  return (
    <div className="lm-pane" data-testid="settings-localmodels">
      <section className="lm-section" data-testid="localmodels-sources">
        <h3>Models for new chats</h3>
        <p className="lm-help">
          A new chat opens on the first model of its list already loaded on the graphics card, else the first that is installed or that Helm can start, at the effort beside it; checking never starts a server or loads a model. Telegram, speakers, voice and schedules
          use their list where their own settings name no model. Each lists up to {sourceMax}, tried in order; an empty list keeps the behaviour without one, said beside it. When the plan’s usage allowance stops a Telegram, speaker, voice or schedule chat, it moves to the first local model of its list that can hold the conversation; with none, it waits for the reset.
        </p>
        {SOURCES.map((src) => {
          const list = sources?.[src.key] ?? [];
          const choices = sourceOptions(claude, named, list);
          const roomy = list.length < sourceMax;
          const note = list.length === 0 ? src.empty : roomy && choices.length === 0 ? 'No other models listed yet: use Check servers.' : undefined;
          return (
            <div key={src.key} className="lm-source" data-testid={`localmodels-source-${src.key}`}>
              <SettingRow title={src.title} description={note}>
                {roomy && (
                  <Picker
                    settings
                    searchable
                    label={`Add a model ${src.phrase}`}
                    testId="localmodels-source-add"
                    value={null}
                    placeholder="Pick a model"
                    options={choices}
                    disabled={!s || busy || choices.length === 0}
                    onChange={(v: string) => v && editSource(src.key, { add: v })}
                  />
                )}
              </SettingRow>
              {list.map((e, i) => {
                const label = sourceLabel(e.model, claude, named);
                return (
                  <SettingRow key={e.model} testId="localmodels-source-row" title={`${i + 1}. ${label.title}`} description={label.description}>
                    <Picker
                      settings
                      label={`Effort for ${label.title}`}
                      testId="localmodels-source-effort"
                      value={e.effort ?? ''}
                      options={effortChoices(e.model.startsWith('local/'))}
                      disabled={!s || busy}
                      onChange={(v: string) => editSource(src.key, { effort: e.model, to: v || null })}
                    />
                    <Button variant="text" aria-label={`Move ${label.title} up`} disabled={!s || busy || i === 0} onClick={() => editSource(src.key, { up: e.model })}>
                      Up
                    </Button>
                    <Button variant="text" aria-label={`Move ${label.title} down`} disabled={!s || busy || i === list.length - 1} onClick={() => editSource(src.key, { down: e.model })}>
                      Down
                    </Button>
                    <Button variant="text" danger aria-label={`Take ${label.title} off the list ${src.phrase}`} disabled={!s || busy} onClick={() => editSource(src.key, { remove: e.model })}>
                      Remove
                    </Button>
                  </SettingRow>
                );
              })}
            </div>
          );
        })}
      </section>

      <section className="lm-section">
        <div className="lm-section-head">
          <h3>Servers</h3>
          {checking && (
            <span className="lm-checking" role="status" data-testid="localmodels-checking">
              Checking the servers…
            </span>
          )}
          <Button variant="secondary" data-testid="localmodels-check" disabled={checking || !s || s.servers.length === 0} onClick={() => void checkServers()}>
            Check servers
          </Button>
        </div>
        <p className="lm-help">
          Local models run on this machine, behind a model server. Helm talks to a server when you press Check servers or Test, when you open the Local section of the model picker (at most every 15 seconds,
          never starting a server), and when a local chat sends a message. Opening this page asks nothing. A server must be on this machine (127.0.0.1, localhost or ::1) and use plain http.
        </p>
        {drafts.length === 0 && s && <p className="lm-help">No servers yet. Add one below.</p>}
        {drafts.map((d) => {
          const view = s?.servers.find((v) => v.id === d.id);
          const saved = baseline.find((b) => b.id === d.id);
          const edited = !saved || !sameDrafts([d], [saved]);
          const reach = reachText(view);
          const t = d.id ? tests[d.id] : undefined;
          const issue = draftIssue(d);
          const p = issue?.text ?? null;
          // A llama.cpp field's problem is said under that field; the card's foot says the rest.
          const atField = d.kind === 'llamacpp' && d.autoStart && issue !== null && LLAMA_FIELDS.includes(issue.field);
          return (
            <div className="lm-server" key={d.key} data-testid={`localmodels-server-${d.id || d.key}`} data-server-id={d.id}>
              <div className="lm-server-head">
                <TextInput className="lm-name" aria-label="Server name" data-testid="localmodels-name" value={d.name} onChange={(e) => patchDraft(d.key, { name: e.target.value })} />
                <span className="lm-kind" data-testid="localmodels-kind">
                  {KIND_LABEL[d.kind]}
                </span>
                <Switch text="Enabled" label={`Use ${d.name || 'this server'}`} checked={d.enabled} onChange={(on) => patchDraft(d.key, { enabled: on })} testId="localmodels-enabled" />
                <Button variant="text" danger data-testid="localmodels-remove" onClick={() => remove(d.key)}>
                  Remove
                </Button>
              </div>
              <div className="lm-field">
                <label>
                  <span className="lm-label">Address</span>
                  <TextInput
                    aria-label="Server address"
                    data-testid="localmodels-url"
                    spellCheck={false}
                    placeholder="e.g. http://127.0.0.1:8080"
                    value={d.baseUrl}
                    onChange={(e) => patchDraft(d.key, { baseUrl: e.target.value })}
                  />
                </label>
              </div>
              {d.kind === 'strata' && (
                <>
                  <div className="lm-field">
                    <label>
                      <span className="lm-label">Model name</span>
                      <TextInput
                        aria-label="Model name"
                        data-testid="localmodels-model"
                        spellCheck={false}
                        placeholder="Used when the server does not list its models"
                        value={d.model}
                        onChange={(e) => patchDraft(d.key, { model: e.target.value })}
                      />
                    </label>
                  </div>
                  <SettingRow title="Start Strata when needed">
                    <Switch checked={d.autoStart} onChange={(on) => patchDraft(d.key, { autoStart: on })} label="Start Strata when needed" testId="localmodels-autostart" />
                  </SettingRow>
                  {d.autoStart && (
                    <div className="lm-field">
                      <label>
                        <span className="lm-label">Strata folder</span>
                        <TextInput
                          aria-label="Strata folder"
                          data-testid="localmodels-folder"
                          spellCheck={false}
                          placeholder="%LOCALAPPDATA%\Strata\terminal\current"
                          value={d.folder}
                          onChange={(e) => patchDraft(d.key, { folder: e.target.value })}
                        />
                      </label>
                      <label>
                        <span className="lm-label">Preset</span>
                        <TextInput
                          aria-label="Preset"
                          data-testid="localmodels-preset"
                          spellCheck={false}
                          placeholder="Solo"
                          value={d.preset}
                          onChange={(e) => patchDraft(d.key, { preset: e.target.value })}
                        />
                      </label>
                    </div>
                  )}
                </>
              )}
              {d.kind === 'llamacpp' && <LlamaFields d={d} patch={(p) => patchDraft(d.key, p)} issue={edited ? issue : null} />}
              {(d.kind !== 'ollama' || view?.hasKey) && (
                <div className="lm-field lm-key">
                  <span className="lm-label">Key</span>
                  {d.id ? (
                    <>
                      <TextInput
                        type="password"
                        autoComplete="off"
                        spellCheck={false}
                        aria-label="Server key"
                        data-testid="localmodels-key-input"
                        placeholder={view?.hasKey ? 'Paste a new key to replace it' : 'Paste the key'}
                        value={keyDrafts[d.id] ?? ''}
                        onChange={(e) => setKeyDrafts((k) => ({ ...k, [d.id]: e.target.value }))}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' && (keyDrafts[d.id] ?? '').trim() && !busy) void setKey(d.id);
                        }}
                      />
                      <Button variant="primary" data-testid="localmodels-key-save" disabled={busy || !(keyDrafts[d.id] ?? '').trim()} onClick={() => void setKey(d.id)}>
                        {view?.hasKey ? 'Replace' : 'Save key'}
                      </Button>
                      {view?.hasKey && (
                        <Button variant="text" danger data-testid="localmodels-key-forget" disabled={busy} onClick={() => void forgetKey(d.id)}>
                          Forget
                        </Button>
                      )}
                      <span className="lm-key-state" data-testid="localmodels-key-state" data-has-key={view?.hasKey ?? false}>
                        {view?.hasKey ? 'A key is set. It is kept in the Windows credential store and never shown.' : 'No key is set.'}
                      </span>
                    </>
                  ) : (
                    <span className="lm-key-state">Save the server first, then add its key.</span>
                  )}
                </div>
              )}
              <div className="lm-server-foot">
                <span className={`lm-reach lm-reach-${reach.tone}`} data-testid="localmodels-reach" data-tone={d.id ? reach.tone : 'idle'}>
                  {d.id ? reach.text : 'Not saved yet'}
                </span>
                {t && t !== 'running' && (
                  <span className={`lm-result ${t.ok ? 'lm-result-ok' : 'lm-result-bad'}`} role="status" data-testid="localmodels-test-result" data-ok={t.ok}>
                    {t.message}
                  </span>
                )}
                <Button
                  variant="secondary"
                  data-testid="localmodels-test"
                  disabled={!d.id || edited || t === 'running'}
                  title={!d.id || edited ? 'Save your changes first: Test uses what is saved.' : 'Ask this server what it has'}
                  onClick={() => void test(d.id)}
                >
                  {t === 'running' ? 'Testing…' : 'Test'}
                </Button>
              </div>
              {p && edited && !atField && (
                <div className="ui-field-error" role="alert" data-testid="localmodels-draft-problem">
                  {p}
                </div>
              )}
            </div>
          );
        })}
        <div className="lm-actions">
          <Button variant="secondary" data-testid="localmodels-add-strata" onClick={() => setDrafts((l) => [...l, newDraft('strata')])}>
            Add a Strata server
          </Button>
          <Button variant="secondary" data-testid="localmodels-add-ollama" onClick={() => setDrafts((l) => [...l, newDraft('ollama')])}>
            Add an Ollama server
          </Button>
          <Button variant="secondary" data-testid="localmodels-add-llamacpp" onClick={() => setDrafts((l) => [...l, newDraft('llamacpp')])}>
            Add a llama.cpp server
          </Button>
          <span className="lm-spacer" />
          {dirty && (
            <Button variant="text" data-testid="localmodels-discard" disabled={busy} onClick={() => setDrafts(baseline)}>
              Discard changes
            </Button>
          )}
          <Button variant="primary" data-testid="localmodels-save" disabled={busy || !dirty || problem !== null} title={problem ?? undefined} onClick={() => void saveServers()}>
            Save servers
          </Button>
        </div>
        {saveError && (
          <div className="ui-field-error lm-save-error" role="alert" data-testid="localmodels-save-error">
            {saveError}
          </div>
        )}
      </section>

      <section className="lm-section" data-testid="localmodels-names">
        <h3>Model names</h3>
        <p className="lm-help">
          What each model is called in the model picker and on a chat's chip. The grey text is the name Helm makes from the model's own; type a name of your own to replace it, or clear the field to go back. The list is what the servers last said: use Check servers to refresh it.
        </p>
        <p className="lm-help">
          The line under a model in the model picker says what it is best for. Helm ships one for the models it knows; for any other the picker shows "Runs on this PC" until you write one here.
        </p>
        <p className="lm-help">
          The largest context a model can hold is what a chat moving to it is held to: a chat already bigger is offered a roll over instead. Until you set it, Helm takes what the server says (the model's training maximum, or the window it runs with when that is larger). Set it for a model stretched past its native length, whose server reports less than it can hold.
        </p>
        {(s?.modelNames ?? []).length === 0 && <p className="lm-help">No models listed yet.</p>}
        {(s?.modelNames ?? []).map((m) => (
          <ModelNameBlock key={m.id} m={m} s={s} busy={busy} save={(patch) => void saveSettings(patch)} />
        ))}
      </section>

      <section className="lm-section" data-testid="localmodels-visibility">
        <h3>Hidden models</h3>
        <p className="lm-help">
          Models kept out of every model picker: the chat's, and the speaker, voice and Telegram settings. A hidden model stays listed here, and a chat already on it keeps working. A model its server says only makes embeddings is hidden on its own; memory search still uses it.
        </p>
        {(s?.modelNames ?? []).length === 0 && <p className="lm-help">No models listed yet.</p>}
        {(s?.modelNames ?? []).map((m) => (
          <SettingRow key={m.id} testId={`localmodels-hide-${m.id}`} title={m.model} description={[m.server, hiddenText(m)].filter(Boolean).join(' · ')}>
            {m.hiddenBy !== 'cannot-chat' && (
              <Button
                variant="secondary"
                data-testid={`localmodels-hide-${m.id}-toggle`}
                disabled={!s || busy}
                onClick={() => s && void saveSettings({ hidden: m.hidden ? show(s.hidden, m) : hide(s.hidden, m) })}
              >
                {m.hidden ? 'Show' : 'Hide'}
              </Button>
            )}
          </SettingRow>
        ))}
        <SettingRow testId="localmodels-hidden-row" title="Names to hide" description="One per line: a model's name as its server gives it, or the name you gave it. Saved when you leave the box.">
          <TextArea
            className="lm-games"
            rows={3}
            spellCheck={false}
            placeholder="model-name"
            aria-label="Names to hide"
            data-testid="localmodels-hidden"
            disabled={!s || busy}
            value={hiddenDraft ?? (s?.hidden ?? []).join('\n')}
            onChange={(e) => setHiddenDraft(e.target.value)}
            onBlur={() => {
              if (hiddenDraft === null || !s) return;
              const names = parseNames(hiddenDraft);
              setHiddenDraft(null);
              if (names.join('\n') !== s.hidden.join('\n')) void saveSettings({ hidden: names });
            }}
          />
        </SettingRow>
      </section>

      <section className="lm-section" data-testid="localmodels-scripts">
        <h3>Scripts</h3>
        <p className="lm-help">
          An optional script for a model, in PowerShell. The first runs when a message needs the model loaded (not when it already is), ahead of Helm's own memory check: use it to make room on the card. The second runs when the last chat working on the model finishes a turn. The model's name is in HELM_LOCAL_MODEL, its server in HELM_LOCAL_SERVER, the phase (before or after) in HELM_LOCAL_PHASE and the chat in HELM_LOCAL_CHAT. A script that fails or takes over 90 seconds only shows a notice and the chat carries on. A chat that changes a script needs your approval, since it runs a program.
        </p>
        <p className="lm-help">
          For example, a before script can ask a tool of your own to free graphics memory (<code>Invoke-RestMethod http://127.0.0.1:PORT/make-room -Method Post</code>), and the after script can tell it the memory is free again (<code>Invoke-RestMethod http://127.0.0.1:PORT/release -Method Post</code>). Use whatever your setup has: the address and any token are yours to fill in.
        </p>
        {(s?.modelNames ?? []).length === 0 && <p className="lm-help">No models listed yet.</p>}
        {(s?.modelNames ?? []).map((m) => (
          <ScriptRow key={m.id} m={m} max={s?.scriptMax} busy={busy || !s} onSave={(before, after) => void saveSettings({ scripts: { [m.id]: { before, after } } })} />
        ))}
      </section>

      <section className="lm-section" data-testid="localmodels-fit">
        <h3>When a chat outgrows its model</h3>
        <p className="lm-help">
          A small local model slows and loses track of the thread well before its window is full. Set how large a chat each model still works well with; until you set it, Helm takes 70% of the model's window. Name another listed model to suggest in its place, and a chat that passes the size offers "Switch to" that model first — keeping the conversation — then Roll over. Suggestion is never guessed: only what you name here is offered.
        </p>
        {(s?.modelNames ?? []).length === 0 && <p className="lm-help">No models listed yet.</p>}
        {(s?.modelNames ?? []).map((m) => (
          <Fragment key={m.id}>
            <ComfortRow
              testId={`localmodels-comfort-${m.id}`}
              title={`${m.model} works well up to`}
              description={`${m.server}: the chat size this model handles well.`}
              value={m.comfortTokens}
              range={s?.comfortRange}
              busy={busy || !s}
              onSave={(n) => void saveSettings({ comfort: { [m.id]: n } })}
            />
            <SettingRow
              testId={`localmodels-step-up-${m.id}`}
              title={`Suggest instead for ${m.model}`}
              description="The model offered when a chat on this one passes its size. Unset offers no switch, only Roll over."
            >
              <Picker
                settings
                      label={`Model suggested when ${m.model} is outgrown`}
                testId={`localmodels-step-up-${m.id}-picker`}
                value={m.stepUp ?? ''}
                options={[{ value: '', title: 'None' }, ...stepUpOptions(s?.modelNames ?? [], m.id)]}
                disabled={!s || busy}
                onChange={(v: string) => void saveSettings({ stepUp: { [m.id]: v } })}
              />
            </SettingRow>
          </Fragment>
        ))}
      </section>

      <section className="lm-section" data-testid="localmodels-gpu">
        <h3>Graphics card</h3>
        <p className="lm-help">
          Free the graphics card for a game or other work: unloading stops local-model chats, unloads Strata and Ollama, stops the llama.cpp servers Helm started, pauses the restart task below, and refuses every attempt to load a model until you turn them back on.
        </p>
        <SettingRow
          testId="localmodels-gpu-row"
          title={lock.view && lock.view.state !== 'on' ? 'Local models are unloaded' : 'Unload local models'}
          description={lock.view && lock.view.state !== 'on' ? `${lockSentence(lock.view)}.` : 'Frees the graphics card now. Asks first.'}
        >
          {lock.view && lock.view.state !== 'on' ? (
            <Button variant="primary" data-testid="localmodels-gpu-reload" busy={gpu.turningOn} disabled={gpu.turningOn} onClick={() => void gpu.turnOn()}>
              Turn local models back on
            </Button>
          ) : (
            <Button variant="secondary" danger data-testid="localmodels-gpu-unload" disabled={!lock.view || lock.view.working || !lock.view.anyLocal} onClick={gpu.askUnload}>
              Unload local models
            </Button>
          )}
        </SettingRow>
        <SettingRow
          testId="localmodels-games-row"
          title={<>Games that unload local models <Tooltip text="While one of them is running Helm unloads local models, and brings them back after it closes. Empty means Helm does not watch for games."><IconInfo size={13} /></Tooltip></>}
          description="One program name per line, such as game.exe."
        >
          <TextArea
            className="lm-games"
            rows={3}
            spellCheck={false}
            placeholder="game.exe"
            aria-label="Games that unload local models"
            data-testid="localmodels-games"
            disabled={!s || busy}
            value={gamesText ?? (s?.games ?? []).join('\n')}
            onChange={(e) => setGamesText(e.target.value)}
            onBlur={() => {
              if (gamesText === null || !s) return;
              const games = parseGames(gamesText);
              const bad = gamesProblem(games);
              if (bad) return;
              setGamesText(null);
              if (games.join('\n') !== s.games.join('\n')) void saveSettings({ games });
            }}
          />
        </SettingRow>
        {gamesText !== null && gamesProblem(parseGames(gamesText)) && (
          <div className="ui-field-error" role="alert" data-testid="localmodels-games-problem">
            {gamesProblem(parseGames(gamesText))}
          </div>
        )}
        <NumberRow
          testId="localmodels-game-lift"
          title="Bring local models back after a game closes"
          unit="minutes"
          description="How long after the last listed game closes Helm waits before it lets local models load again."
          value={s?.gameLiftMinutes}
          range={s?.gameLiftRange}
          busy={busy}
          onSave={(n) => void saveSettings({ gameLiftMinutes: n })}
        />
        <TextRow
          testId="localmodels-restart-task"
          title="Restart task to pause"
          description="A Windows scheduled task that restarts your model server. Helm ends it while local models are unloaded and starts it again after."
          placeholder="None"
          value={s?.restartTask ?? ''}
          disabled={!s || busy}
          onSave={(v) => void saveSettings({ restartTask: v })}
        />
        <TextRow
          testId="localmodels-pause-file"
          title="Pause file"
          description="Helm writes this file while local models are unloaded, for a restart script of your own to check."
          placeholder="None"
          value={s?.pauseFile ?? ''}
          disabled={!s || busy}
          onSave={(v) => void saveSettings({ pauseFile: v })}
        />
        {gpu.dialog}
      </section>

      <section className="lm-section">
        <h3>Chats on local models</h3>
        <SettingRow
          testId="localmodels-tools"
          title={<>Tools in local chats <Tooltip text="Full gives it everything a Claude chat has. A chat sees the change from its next start."><IconInfo size={13} /></Tooltip></>}
          description="Lean gives a chat Helm's own tools and leaves your Claude Code MCP servers off, which a small local model copes with better."
        >
          <Picker
            settings
                      label="Tools in local chats"
            testId="localmodels-tools-picker"
            value={s?.tools ?? null}
            options={TOOLS_OPTIONS}
            disabled={!s || busy}
            onChange={(v: string) => void saveSettings({ tools: v as ToolsSetup })}
          />
        </SettingRow>
        <SettingRow
          testId="localmodels-compare"
          title={<>Compare local chats with <Tooltip text="It is an estimate for comparison; local chats cost nothing and never count toward your plan."><IconInfo size={13} /></Tooltip></>}
          description="The cost dialog shows what the tokens of local chats would have cost on this Claude model, at API prices."
        >
          <Picker
            settings
                      label="Compare local chats with"
            testId="localmodels-compare-picker"
            value={s?.compareWith ?? null}
            options={COMPARE_OPTIONS}
            disabled={!s || busy}
            onChange={(v: string) => void saveSettings({ compareWith: v as CompareModel })}
          />
        </SettingRow>
      </section>

      <section className="lm-section">
        <h3>Memory and context</h3>
        <NumberRow
          testId="localmodels-context"
          title="Ollama context size"
          unit="tokens"
          description="How much a chat on an Ollama model can hold. Claude Code cannot tell Ollama this itself, so Helm makes its own copy of each model with this context size (same weights, no extra disk) and chats use the copy. Ollama's own settings and its other users are not touched. A larger context uses more memory."
          value={s?.ollamaContext}
          range={s?.ollamaContextRange}
          busy={busy}
          onSave={(n) => void saveSettings({ ollamaContext: n })}
        />
        <NumberRow
          testId="localmodels-keepalive"
          title="Keep an Ollama model loaded"
          unit="minutes"
          description="How long Ollama keeps the model in memory after a turn. Helm sets this for its own turns only."
          value={s?.keepAliveMinutes}
          range={s?.keepAliveRange}
          busy={busy}
          onSave={(n) => void saveSettings({ keepAliveMinutes: n })}
        />
        <NumberRow
          testId="localmodels-strata-need"
          title="Memory a Strata model needs"
          unit="GB"
          description="Before a model that is not loaded starts a turn, Helm compares this with the free graphics memory. If it will not fit, it unloads idle models on the other servers first; if one of them is answering a chat, the turn waits and you are told."
          value={s?.strataNeedGb}
          range={s?.strataNeedRange}
          busy={busy}
          onSave={(n) => void saveSettings({ strataNeedGb: n })}
        />
      </section>

      {note && (
        <div className="setting-desc" role="status" data-testid="localmodels-note">
          {note}
        </div>
      )}
      {error && (
        <div className="ui-field-error" role="alert" data-testid="localmodels-error">
          {error}
        </div>
      )}
    </div>
  );
}

/** A llama.cpp server's own fields. Without a program Helm only talks to whatever answers at the address; with one (and a model
 * file) it starts the server when a chat needs it and stops only the process it started. A problem with one of these fields is said
 * under that field, where the person is typing. */
function LlamaFields({ d, patch, issue }: { d: ServerDraft; patch: (p: Partial<ServerDraft>) => void; issue: { field: DraftField; text: string } | null }) {
  const problemAt = (field: DraftField) =>
    issue?.field === field ? (
      <div className="ui-field-error" role="alert" data-testid="localmodels-field-problem" data-field={field}>
        {issue.text}
      </div>
    ) : null;
  const text = (label: string, testId: string, field: 'model' | 'program' | 'modelFile' | 'draftFile' | 'args', placeholder: string, hint?: string) => (
    <div className="lm-field">
      <label>
        <span className="lm-label">{label}</span>
        <TextInput aria-label={label} aria-invalid={issue?.field === field ? true : undefined} data-testid={testId} spellCheck={false} placeholder={placeholder} value={d[field]} onChange={(e) => patch({ [field]: e.target.value })} />
      </label>
      {field !== 'model' && problemAt(field)}
      {hint && <p className="lm-help">{hint}</p>}
    </div>
  );
  return (
    <>
      {text('Model name', 'localmodels-model', 'model', 'Used while it is not running')}
      <SettingRow title="Start it when needed">
        <Switch label="Start it when needed" checked={d.autoStart} onChange={(on) => patch({ autoStart: on })} testId="localmodels-autostart" />
      </SettingRow>
      {d.autoStart && (
        <>
          {text('Program', 'localmodels-program', 'program', 'e.g. C:\\llama.cpp\\llama-server.exe')}
          {text('Model file', 'localmodels-model-file', 'modelFile', 'e.g. C:\\models\\model.gguf (a llama.cpp GGUF model)')}
          {text('Draft model file', 'localmodels-draft-file', 'draftFile', 'Optional: a smaller GGUF model for faster answers')}
          {text(
            'Launch options',
            'localmodels-args',
            'args',
            `e.g. ${LLAMA_ARGS_EXAMPLE}`,
            'Options that set the model, address or key, or that download a model, are refused. Thinking is set when the server starts: for a version that does not think, add a second llama.cpp server on another port with LLAMA_ARG_THINK_BUDGET=0 at the start of its launch options. Only one of the two fits on the card at a time, so starting one stops the other.',
          )}
          <div className="lm-field">
            <label>
              <span className="lm-label">Memory it needs</span>
              <span className="lm-with-unit">
                <TextInput
                  aria-label="Memory it needs (GB)"
                  aria-invalid={issue?.field === 'needGb' ? true : undefined}
                  data-testid="localmodels-need"
                  inputMode="numeric"
                  placeholder="Leave empty to work it out"
                  value={d.needGb == null ? '' : String(d.needGb)}
                  onChange={(e) => {
                    const t = e.target.value.trim();
                    const n = Number(t);
                    patch({ needGb: t === '' || !Number.isFinite(n) ? null : Math.round(n) });
                  }}
                />
                <span className="lm-unit">GB</span>
              </span>
            </label>
            {problemAt('needGb')}
          </div>
        </>
      )}
      <p className="lm-help lm-llama-help">
        With no program, Helm only talks to the server at this address and never starts or stops it. With a program and a model file, Helm starts it when a chat needs it (freeing graphics memory first) and stops only the
        process it started.
      </p>
    </>
  );
}

/** One model's two scripts, each saved when its box is left; two empty ones clear the model's. */
function ScriptRow({
  m,
  max,
  busy,
  onSave,
}: {
  m: ModelNameView;
  max: number | undefined;
  busy: boolean;
  onSave: (before: string, after: string) => void;
}) {
  const [draft, setDraft] = useState<{ before?: string; after?: string }>({});
  const commit = () => {
    const before = draft.before ?? m.beforeScript;
    const after = draft.after ?? m.afterScript;
    setDraft({});
    if (before !== m.beforeScript || after !== m.afterScript) onSave(before, after);
  };
  const box = (which: 'before' | 'after', label: string) => (
    <TextArea
      className="lm-script"
      rows={2}
      spellCheck={false}
      placeholder={label}
      aria-label={`${label} for ${m.model}`}
      data-testid={`localmodels-script-${m.id}-${which}`}
      maxLength={max}
      disabled={busy}
      value={draft[which] ?? (which === 'before' ? m.beforeScript : m.afterScript)}
      onChange={(e) => setDraft((d) => ({ ...d, [which]: e.target.value }))}
      onBlur={commit}
    />
  );
  return (
    <SettingRow testId={`localmodels-script-${m.id}`} title={m.model} description={[m.server, m.scriptNote].filter(Boolean).join(' · ')}>
      <div className="lm-scripts">
        {box('before', 'Before the first message')}
        {box('after', 'When finished')}
      </div>
    </SettingRow>
  );
}

/** A text setting, saved when committed (Enter or leaving the field); an empty value clears it. */
function TextRow({
  testId,
  title,
  description,
  placeholder,
  value,
  maxLength,
  disabled,
  onSave,
}: {
  testId: string;
  title: string;
  description: string;
  placeholder: string;
  value: string;
  maxLength?: number;
  disabled: boolean;
  onSave: (v: string) => void;
}) {
  const [text, setText] = useState<string | null>(null);
  const commit = () => {
    if (text === null) return;
    const v = text.trim();
    setText(null);
    if (v !== value) onSave(v);
  };
  return (
    <SettingRow testId={testId} title={title} description={description}>
      <TextInput
        className="lm-wide"
        spellCheck={false}
        placeholder={placeholder}
        aria-label={title}
        data-testid={`${testId}-input`}
        maxLength={maxLength}
        disabled={disabled}
        value={text ?? value}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === 'Enter') commit();
          if (e.key === 'Escape') setText(null);
        }}
      />
    </SettingRow>
  );
}

/** A text field that saves when it is left or Enter is pressed, and puts back what was saved on Escape. */
function useDraft(value: string, onSave: (v: string) => void) {
  const [text, setText] = useState<string | null>(null);
  const commit = () => {
    if (text === null) return;
    const v = text.trim();
    setText(null);
    if (v !== value) onSave(v);
  };
  return {
    value: text ?? value,
    onChange: (e: { target: { value: string } }) => setText(e.target.value),
    onBlur: commit,
    onKeyDown: (e: { key: string }) => {
      if (e.key === 'Enter') commit();
      if (e.key === 'Escape') setText(null);
    },
  };
}

/**
 * One model in the Model names card: headed by the name the picker shows, with the server's own
 * id small beside it, and its three fields labelled on one line (its name, what it is best for, the
 * largest context it can hold).
 */
function ModelNameBlock({ m, s, busy, save }: { m: ModelNameView; s: LocalModelsState | null; busy: boolean; save: (patch: SettingsPatch) => void }) {
  const name = useDraft(m.alias ?? '', (v) => save({ aliases: { [m.id]: v } }));
  const best = useDraft(m.bestFor ?? '', (v) => save({ bestFor: { [m.id]: v } }));
  const ceiling = useDraft(m.ceilingTokens === undefined ? '' : String(m.ceilingTokens), (v) => {
    const range = s?.ceilingRange;
    if (!range) return;
    if (!v) {
      if (m.ceilingTokens !== undefined) save({ ceilings: { [m.id]: 0 } });
      return;
    }
    const n = clampTo(range, v);
    if (n !== null && n !== m.ceilingTokens) save({ ceilings: { [m.id]: n } });
  });
  const off = !s || busy;
  return (
    <div className="lm-name-block" data-testid={`localmodels-name-${m.id}`}>
      <div className="lm-name-head">
        <span className="lm-name-title">{m.alias || m.defaultName}</span>
        <span className="lm-name-id" title={`${m.model} on ${m.server}`}>
          {m.model} · {m.server}
        </span>
      </div>
      <div className="lm-name-fields">
        <label className="lm-field">
          <span>Name</span>
          <TextInput spellCheck={false} placeholder={m.defaultName} aria-label={`Name for ${m.model}`} data-testid={`localmodels-name-${m.id}-input`} maxLength={s?.aliasMax} disabled={off} {...name} />
        </label>
        <label className="lm-field" data-testid={`localmodels-bestfor-${m.id}`}>
          <span>Best for</span>
          <TextInput
            spellCheck={false}
            placeholder={m.defaultBestFor || 'Runs on this PC'}
            aria-label={`What ${m.model} is best for`}
            data-testid={`localmodels-bestfor-${m.id}-input`}
            maxLength={s?.bestForMax}
            disabled={off}
            {...best}
          />
        </label>
        <label className="lm-field" data-testid={`localmodels-ceiling-${m.id}`} title={s?.ceilingRange ? ceilingText(s.ceilingRange) : undefined}>
          <span>Largest context</span>
          <span className="lm-with-unit">
            <TextInput
              className="lm-number"
              inputMode="numeric"
              spellCheck={false}
              placeholder="From the server"
              aria-label={`Largest context for ${m.model} (tokens)`}
              data-testid={`localmodels-ceiling-${m.id}-input`}
              disabled={off}
              {...ceiling}
            />
            <span className="lm-unit">tokens</span>
          </span>
        </label>
      </div>
      {!m.bestFor && !m.defaultBestFor && <div className="lm-name-note">No line yet: the model picker says "Runs on this PC" until you write what it is best for.</div>}
    </div>
  );
}

/** A number setting: typed, kept inside its range when committed (Enter or leaving the field), and saved. */
function NumberRow({
  testId,
  title,
  description,
  unit,
  value,
  range,
  busy,
  onSave,
}: {
  testId: string;
  title: string;
  description: string;
  unit: string;
  value: number | undefined;
  range: Range | undefined;
  busy: boolean;
  onSave: (n: number) => void;
}) {
  const [text, setText] = useState<string | null>(null);
  const shown = text ?? (value === undefined ? '' : String(value));
  const commit = () => {
    if (text === null || !range) return;
    const n = clampTo(range, text);
    setText(null);
    if (n !== null && n !== value) onSave(n);
  };
  return (
    <SettingRow testId={testId} title={title} description={`${description}${range ? ` ${rangeText(range)}.` : ''}`}>
      <TextInput
        className="lm-number"
        inputMode="numeric"
        aria-label={`${title} (${unit})`}
        data-testid={`${testId}-input`}
        disabled={value === undefined || busy}
        value={shown}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === 'Enter') commit();
          if (e.key === 'Escape') setText(null);
        }}
      />
      <span className="lm-unit">{unit}</span>
    </SettingRow>
  );
}

/** A per-model size in tokens (a comfort size, a largest context): typed, kept inside its range
 * when committed; leaving the field empty clears it again, so the model falls back to the default
 * the placeholder names (70% of its window unless told otherwise). */
function ComfortRow({
  testId,
  title,
  description,
  placeholder = '70% of the window',
  value,
  range,
  busy,
  onSave,
}: {
  testId: string;
  title: string;
  description: string;
  placeholder?: string;
  value: number | undefined;
  range: Range | undefined;
  busy: boolean;
  onSave: (n: number) => void;
}) {
  const [text, setText] = useState<string | null>(null);
  const shown = text ?? (value === undefined ? '' : String(value));
  const commit = () => {
    if (text === null || !range) return;
    const trimmed = text.trim();
    setText(null);
    if (!trimmed) {
      if (value !== undefined) onSave(0);
      return;
    }
    const n = clampTo(range, trimmed);
    if (n !== null && n !== value) onSave(n);
  };
  return (
    <SettingRow testId={testId} title={title} description={`${description}${range ? ` ${rangeText(range)}.` : ''}`}>
      <TextInput
        className="lm-number"
        inputMode="numeric"
        spellCheck={false}
        placeholder={placeholder}
        aria-label={`${title} (tokens)`}
        data-testid={`${testId}-input`}
        disabled={busy}
        value={shown}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === 'Enter') commit();
          if (e.key === 'Escape') setText(null);
        }}
      />
      <span className="lm-unit">tokens</span>
    </SettingRow>
  );
}
