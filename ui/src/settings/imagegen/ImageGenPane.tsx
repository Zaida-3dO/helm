// Settings → Image generation: picture chats make their pictures through ComfyUI on this PC. With
// ComfyUI's program named here Helm starts it when a picture chat needs it and stops only what it
// started; without one, Helm uses a ComfyUI the person runs and never starts or stops it. Each
// control saves on its own (a text field when it loses focus or on Enter); Test reaches ComfyUI
// once and shows its version, the graphics card and how much memory is free to it, and any node
// the default model needs that this ComfyUI lacks. Image models are ComfyUI workflows with a name:
// Ming-Image is built in, and any workflow exported with "Export (API)" can be added beside it.
// Each image model is offered under Pictures in a new chat's model picker.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { useShell } from '../../shell/context.ts';
import { Button, SettingRow, TextInput, Switch, Tooltip} from '../../ui/index.ts';
import { imageGenOps, type ImageGenSettings, type ImageGenTest, type ImageGenView, type ImageModel } from './api.ts';
import './imagegen.css';
import { IconInfo } from '../../ui/icons.tsx';

function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

/** A model id from a typed name: small letters, digits and dashes, unique among `taken`. */
export function modelIdFor(name: string, taken: readonly string[]): string {
  const base =
    name
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .slice(0, 28) || 'workflow';
  let id = base;
  for (let n = 2; taken.includes(id); n++) id = `${base}-${n}`;
  return id;
}

export function ImageGenPane() {
  const shell = useShell();
  const ops = useMemo(() => imageGenOps(shell.api), [shell.api]);
  const [view, setView] = useState<ImageGenView | null>(null);
  /** Text fields as typed; `null` follows the host's value until the person edits it. */
  const [urlDraft, setUrlDraft] = useState<string | null>(null);
  const [folderDraft, setFolderDraft] = useState<string | null>(null);
  const [needDraft, setNeedDraft] = useState<string | null>(null);
  const [programDraft, setProgramDraft] = useState<string | null>(null);
  const [argsDraft, setArgsDraft] = useState<string | null>(null);
  const [addName, setAddName] = useState('');
  const [addPath, setAddPath] = useState('');
  const [addBest, setAddBest] = useState('');
  /** Each model's best-for line as typed, by model id; a model not here follows the host. */
  const [bestDrafts, setBestDrafts] = useState<Record<string, string>>({});
  const [tested, setTested] = useState<ImageGenTest | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(
    () =>
      ops
        .get()
        .then(setView)
        .catch((e: unknown) => setError(errorText(e))),
    [ops],
  );

  useEffect(() => {
    void load();
    return shell.bus.on('image_gen', () => void load());
  }, [shell, load]);

  /** Save some fields; a refusal shows under the pane and keeps what was typed. */
  const save = async (patch: Partial<ImageGenSettings>, after?: () => void) => {
    setBusy(true);
    setError(null);
    try {
      setView(await ops.save(patch));
      after?.();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const test = async () => {
    setBusy(true);
    setError(null);
    setTested(null);
    try {
      setTested(await ops.test());
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const s = view?.settings;
  const url = urlDraft ?? s?.baseUrl ?? '';
  const folder = folderDraft ?? s?.outputFolder ?? '';
  const need = needDraft ?? String(s?.needGb ?? '');
  const program = programDraft ?? s?.program ?? '';
  const args = argsDraft ?? s?.args ?? '';
  const models = s?.models ?? [];

  const saveUrl = () => {
    if (urlDraft !== null && urlDraft !== s?.baseUrl) void save({ baseUrl: urlDraft }, () => setUrlDraft(null));
  };
  const saveFolder = () => {
    if (folderDraft !== null && folderDraft !== s?.outputFolder) void save({ outputFolder: folderDraft }, () => setFolderDraft(null));
  };
  const saveProgram = () => {
    if (programDraft !== null && programDraft !== (s?.program ?? '')) void save({ program: programDraft.trim() }, () => setProgramDraft(null));
  };
  const saveArgs = () => {
    if (argsDraft !== null && argsDraft !== (s?.args ?? '')) void save({ args: argsDraft.trim() }, () => setArgsDraft(null));
  };
  const saveNeed = () => {
    if (needDraft === null || needDraft === String(s?.needGb)) return;
    const n = Number(needDraft);
    if (!Number.isInteger(n) || n < 0) {
      setError('Graphics memory is a whole number of GB from 0 to 48.');
      return;
    }
    void save({ needGb: n }, () => setNeedDraft(null));
  };
  const onEnter = (run: () => void) => (e: { key: string }) => {
    if (e.key === 'Enter' && !busy) run();
  };

  const removeModel = (m: ImageModel) => {
    const rest = models.filter((x) => x.id !== m.id);
    void save({ models: rest, defaultModel: s?.defaultModel === m.id ? rest[0]?.id : s?.defaultModel });
  };
  const saveBest = (m: ImageModel) => {
    const typed = bestDrafts[m.id]?.trim();
    if (typed === undefined) return;
    const dropDraft = () => setBestDrafts((d) => Object.fromEntries(Object.entries(d).filter(([id]) => id !== m.id)));
    // The line is required: an emptied field goes back to the saved line instead of being saved.
    if (typed === m.bestFor || typed === '') return dropDraft();
    void save({ models: models.map((x) => (x.id === m.id ? { ...x, bestFor: typed } : x)) }, dropDraft);
  };
  const addModel = () => {
    const name = addName.trim();
    const workflow = addPath.trim();
    const bestFor = addBest.trim();
    if (!name || !workflow || !bestFor) return;
    const id = modelIdFor(
      name,
      models.map((m) => m.id),
    );
    void save({ models: [...models, { id, name, bestFor, workflow }] }, () => {
      setAddName('');
      setAddPath('');
      setAddBest('');
    });
  };

  return (
    <div className="imagegen-pane" data-testid="settings-imagegen">
      <SettingRow
        testId="imagegen-enabled"
        title={<>Make pictures with ComfyUI <Tooltip text="The pictures are saved in the folder below and shown in the chat."><IconInfo size={13} /></Tooltip></>}
        description="Lets a picture chat make pictures with an image model in ComfyUI on this PC: pick the image model in a new chat's model picker, and each message is the picture's prompt."
      >
        <Switch checked={s?.enabled ?? false} disabled={busy || !s} label="Make pictures with ComfyUI"  onChange={(on) => void save({ enabled: on })} testId="imagegen-enabled-box" />
      </SettingRow>
      <SettingRow testId="imagegen-address" title="ComfyUI address" description="Where your ComfyUI listens, on this PC only. Test checks it answers and has what the default model needs.">
        <div className="imagegen-field">
          <TextInput
            aria-label="ComfyUI address"
            data-testid="imagegen-url"
            spellCheck={false}
            value={url}
            onChange={(e) => setUrlDraft(e.target.value)}
            onBlur={saveUrl}
            onKeyDown={onEnter(saveUrl)}
          />
          <Button variant="secondary" data-testid="imagegen-test-button" disabled={busy || !s} onClick={() => void test()}>
            Test
          </Button>
        </div>
      </SettingRow>
      <SettingRow
        testId="imagegen-program-row"
        title={<>ComfyUI program <Tooltip text="With it, Helm starts ComfyUI when a picture chat needs it and stops only a ComfyUI it started itself. Empty: Helm uses a ComfyUI you start yourself."><IconInfo size={13} /></Tooltip></>}
        description="The full path of ComfyUI's server program (a real .exe, not a script)."
      >
        <TextInput
          aria-label="ComfyUI program"
          data-testid="imagegen-program"
          className="imagegen-path"
          spellCheck={false}
          placeholder="e.g. C:\ComfyUI\python_embeded\python.exe"
          value={program}
          onChange={(e) => setProgramDraft(e.target.value)}
          onBlur={saveProgram}
          onKeyDown={onEnter(saveProgram)}
        />
      </SettingRow>
      <SettingRow testId="imagegen-args-row" title="Launch options" description="One line passed to the program as written, such as the script to run and its options. Empty for none.">
        <TextInput
          aria-label="ComfyUI launch options"
          data-testid="imagegen-args"
          className="imagegen-path"
          spellCheck={false}
          placeholder="e.g. -s ComfyUI\main.py"
          value={args}
          onChange={(e) => setArgsDraft(e.target.value)}
          onBlur={saveArgs}
          onKeyDown={onEnter(saveArgs)}
        />
      </SettingRow>
      {tested && (
        <div className={`imagegen-result ${tested.ok ? 'imagegen-result-ok' : 'imagegen-result-bad'}`} role="status" data-testid="imagegen-test-result" data-ok={tested.ok}>
          {tested.message}
        </div>
      )}
      <SettingRow
        testId="imagegen-folder-row"
        title={<>Save pictures in <Tooltip text="Synced folders (such as OneDrive), links and network shares are refused, because Helm reads the pictures back to show them. Leave it empty for the default."><IconInfo size={13} /></Tooltip></>}
        description="A plain folder on this PC."
      >
        <TextInput
          aria-label="Save pictures in"
          data-testid="imagegen-folder"
          className="imagegen-path"
          spellCheck={false}
          placeholder={view?.defaultOutputFolder ?? ''}
          value={folder}
          onChange={(e) => setFolderDraft(e.target.value)}
          onBlur={saveFolder}
          onKeyDown={onEnter(saveFolder)}
        />
      </SettingRow>
      <SettingRow
        testId="imagegen-need-row"
        title="Graphics memory needed (GB)"
        description="A picture chat unloads the loaded local text model first; a picture is then refused, with the figures, while less than this is free to ComfyUI. 0 skips the check."
      >
        <TextInput
          aria-label="Graphics memory needed in GB"
          data-testid="imagegen-need"
          className="imagegen-number"
          inputMode="numeric"
          value={need}
          onChange={(e) => setNeedDraft(e.target.value)}
          onBlur={saveNeed}
          onKeyDown={onEnter(saveNeed)}
        />
      </SettingRow>
      <SettingRow testId="imagegen-free-after-row" title="Give the card back after each request" description="Asks ComfyUI to unload its models when the pictures are done, so the graphics card is free for local models again.">
        <Switch checked={s?.freeAfter ?? true} disabled={busy || !s} label="Give the card back after each request"  onChange={(on) => void save({ freeAfter: on })} testId="imagegen-free-after" />
      </SettingRow>
      <SettingRow testId="imagegen-models-row" title="Image models" description="Each is offered under Pictures in a new chat's model picker; the default is the one Test checks. Ming-Image is built in.">
        <div className="imagegen-models" data-testid="imagegen-models" role="radiogroup" aria-label="Default image model">
          {models.map((m) => (
            <div key={m.id} className="imagegen-model" data-testid="imagegen-model-row" data-model={m.id}>
              <label className="ui-check">
                <input type="radio" name="imagegen-default" checked={s?.defaultModel === m.id} disabled={busy} onChange={() => void save({ defaultModel: m.id })} />
                <span>{m.name}</span>
              </label>
              <TextInput
                aria-label={`What ${m.name} is best for`}
                data-testid="imagegen-model-bestfor"
                className="imagegen-bestfor"
                maxLength={80}
                placeholder="What it is best for"
                value={bestDrafts[m.id] ?? m.bestFor}
                disabled={busy}
                onChange={(e) => setBestDrafts((d) => ({ ...d, [m.id]: e.target.value }))}
                onBlur={() => saveBest(m)}
                onKeyDown={onEnter(() => saveBest(m))}
              />
              <span className="imagegen-model-source" title={m.workflow || undefined}>
                {m.workflow || 'Built-in'}
                {m.steps ? ` · ${m.steps} steps` : ''}
              </span>
              {m.workflow && (
                <Button variant="text" danger disabled={busy} onClick={() => removeModel(m)}>
                  Remove
                </Button>
              )}
            </div>
          ))}
        </div>
      </SettingRow>
      <SettingRow
        testId="imagegen-add"
        title={<>Add a workflow <Tooltip text="Put {{prompt}} where the prompt goes, and optionally {{negative}}, {{width}}, {{height}}, {{seed}}, {{steps}} and {{prefix}} (the save node's file name)."><IconInfo size={13} /></Tooltip></>}
        description="A ComfyUI workflow saved with Export (API)."
      >
        {/* Three fields and a button do not fit beside the text: they take their own two lines under it. */}
        <div className="imagegen-add-fields">
          <div className="imagegen-field">
            <TextInput aria-label="Workflow name" data-testid="imagegen-add-name" className="imagegen-name" placeholder="Name" value={addName} onChange={(e) => setAddName(e.target.value)} />
            <TextInput aria-label="What the workflow is best for" data-testid="imagegen-add-bestfor" className="imagegen-bestfor" maxLength={80} placeholder="What it is best for" value={addBest} onChange={(e) => setAddBest(e.target.value)} />
          </div>
          <div className="imagegen-field">
            <TextInput
              aria-label="Workflow file"
              data-testid="imagegen-add-path"
              className="imagegen-path"
              spellCheck={false}
              placeholder="Full path of the .json file"
              value={addPath}
              onChange={(e) => setAddPath(e.target.value)}
              onKeyDown={onEnter(addModel)}
            />
            <Button variant="secondary" data-testid="imagegen-add-button" disabled={busy || !addName.trim() || !addPath.trim() || !addBest.trim()} onClick={addModel}>
              Add
            </Button>
          </div>
        </div>
      </SettingRow>
      <div className="setting-desc imagegen-note">Helm stops ComfyUI only when it started it, by the process it started, and never a ComfyUI you started yourself.</div>
      {error && (
        <div className="ui-field-error" role="alert" data-testid="imagegen-error">
          {error}
        </div>
      )}
    </div>
  );
}
