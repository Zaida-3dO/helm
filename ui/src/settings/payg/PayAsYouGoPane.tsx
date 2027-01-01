// Settings → Pay as you go: models that cost money each time they are used. Text models come
// through OpenRouter, clips and pictures through fal.ai, each with the person's own key. A key field
// is write-only: what is typed is read from the field when it is saved, never kept in state, and the
// field is emptied once the host has it. Everything here counts against one monthly limit.

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { paidOps, type PaidModelInfo, type PaidPatch, type PaidService, type PaidView } from '../../api/paid.ts';
import { shellOps } from '../../api/shell.ts';
import { paidFacts, paidPrice } from '../../composer/modelEffort.ts';
import { useShell } from '../../shell/context.ts';
import { agoText } from '../../transcript/rowMeta.ts';
import { Button, Progress, SettingRow, Switch, TextInput, toast } from '../../ui/index.ts';
import { IconX } from '../../ui/icons.tsx';
import { limitText, parseLimit, spendPrice, spentText } from './model.ts';
import './payg.css';

function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

/** How long typing pauses before the model list is searched. */
const SEARCH_MS = 300;

/** A refusal, shown under the row it is about. */
type Problem = { at: string; text: string } | null;

const KEYS: Record<PaidService, { title: string; what: string; site: string; url: string }> = {
  openrouter: { title: 'OpenRouter key', what: 'For text models in the model picker.', site: 'openrouter.ai', url: 'https://openrouter.ai/settings/keys' },
  fal: { title: 'fal.ai key', what: 'For clips and pictures a chat makes.', site: 'fal.ai', url: 'https://fal.ai/dashboard/keys' },
};

export function PayAsYouGoPane() {
  const shell = useShell();
  const ops = useMemo(() => paidOps(shell.api), [shell.api]);
  const [view, setView] = useState<PaidView | null>(null);
  /** Text fields as typed; `null` follows the host's value until the person edits it. */
  const [limitDraft, setLimitDraft] = useState<string | null>(null);
  const [folderDraft, setFolderDraft] = useState<string | null>(null);
  const [problem, setProblem] = useState<Problem>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(
    () =>
      ops
        .get()
        .then(setView)
        .catch((e: unknown) => setProblem({ at: 'page', text: errorText(e) })),
    [ops],
  );
  useEffect(() => {
    void load();
    return shell.bus.on('paid', () => void load());
  }, [shell, load]);

  /** Run one change; a refusal shows under its row. Answers whether it went through. */
  const run = async (at: string, change: () => Promise<PaidView>): Promise<boolean> => {
    setBusy(true);
    setProblem(null);
    try {
      setView(await change());
      return true;
    } catch (e) {
      setProblem({ at, text: errorText(e) });
      return false;
    } finally {
      setBusy(false);
    }
  };
  const save = (at: string, patch: PaidPatch) => run(at, () => ops.save(patch));
  const problemAt = (at: string) =>
    problem?.at === at && (
      <div className="ui-field-error payg-problem" role="alert" data-testid="payg-error">
        {problem.text}
      </div>
    );

  const limit = limitDraft ?? String(view?.monthlyLimitUsd ?? '');
  const saveLimit = () => {
    if (!view || limitDraft === null) return;
    const usd = parseLimit(limitDraft);
    if (usd === null) return setProblem({ at: 'limit', text: 'Type an amount from $0 to $1,000.' });
    if (usd === view.monthlyLimitUsd) return setLimitDraft(null);
    void save('limit', { monthlyLimitUsd: usd }).then((ok) => ok && setLimitDraft(null));
  };
  const folder = folderDraft ?? view?.outputFolder ?? '';
  const saveFolder = () => {
    if (!view || folderDraft === null) return;
    if (folderDraft.trim() === view.outputFolder) return setFolderDraft(null);
    void save('folder', { outputFolder: folderDraft.trim() }).then((ok) => ok && setFolderDraft(null));
  };
  const onEnter = (act: () => void) => (e: { key: string }) => {
    if (e.key === 'Enter' && !busy) act();
  };
  const models = view?.models ?? [];
  const setModels = (next: PaidModelInfo[]) => void save('models', { models: next.map((m) => m.id) });

  return (
    <div className="payg-pane" data-testid="settings-payg">
      {problemAt('page')}
      {(['openrouter', 'fal'] as const).map((service) => (
        <KeyRow key={service} service={service} saved={view ? (service === 'fal' ? view.hasMediaKey : view.hasTextKey) : null} busy={busy} run={run} problem={problemAt(service)} />
      ))}
      <SettingRow
        testId="payg-limit"
        title="Monthly limit"
        description={
          <>
            <span data-testid="payg-spent">{view ? spentText(view) : ''}</span>
            {view && <Progress value={view.spentUsd + view.reservedUsd} max={view.monthlyLimitUsd} label={`Spent of the ${limitText(view.monthlyLimitUsd)} monthly limit`} />}
            {problemAt('limit')}
          </>
        }
      >
        <span className="payg-amount">
          $
          <TextInput aria-label="Monthly limit in US dollars" data-testid="payg-limit-input" inputMode="decimal" value={limit} disabled={!view} onChange={(e) => setLimitDraft(e.target.value)} onBlur={saveLimit} onKeyDown={onEnter(saveLimit)} />
        </span>
      </SettingRow>
      <SettingRow
        testId="payg-chats"
        title="Chats may use paid models without asking"
        description={
          <>
            Lets a chat start another chat on one of these models by itself, up to the limit. Clips and pictures always wait for your yes.
            {problemAt('chats')}
          </>
        }
      >
        <Switch checked={view?.chatsMayUse ?? false} disabled={busy || !view} label="Chats may use paid models without asking" onChange={(on) => void save('chats', { chatsMayUse: on })} testId="payg-chats-switch" />
      </SettingRow>
      <SettingRow
        testId="payg-models"
        title="Models in the picker"
        description="Prices are per million tokens: in is what the model reads, out is what it writes. These models run through Claude Code, which OpenRouter guarantees only for Claude's own, so some may trip over its tools."
      >
        <div className="payg-wide">
          {models.length > 0 && (
            <div className="payg-models">
              {models.map((m) => (
                <ModelLine key={m.id} model={m} testId="payg-model">
                  <Button variant="icon" label={`Remove ${m.name} from the picker`} disabled={busy} data-testid="payg-model-remove" onClick={() => setModels(models.filter((x) => x.id !== m.id))}>
                    <IconX size={14} />
                  </Button>
                </ModelLine>
              ))}
            </div>
          )}
          <ModelSearch search={ops.search} chosen={models} disabled={busy || !view} onAdd={(m) => setModels([...models, m])} />
          {problemAt('models')}
        </div>
      </SettingRow>
      <SettingRow
        testId="payg-folder"
        title="Save clips and pictures in"
        description={
          <>
            {view && `Empty: clips go to ${view.defaultVideoFolder}, pictures to ${view.defaultPictureFolder}.`}
            {problemAt('folder')}
          </>
        }
      >
        <TextInput aria-label="Save clips and pictures in" data-testid="payg-folder-input" className="payg-path" spellCheck={false} placeholder="A folder on this PC" value={folder} disabled={!view} onChange={(e) => setFolderDraft(e.target.value)} onBlur={saveFolder} onKeyDown={onEnter(saveFolder)} />
      </SettingRow>
      {view && view.recent.length > 0 && (
        <SettingRow testId="payg-recent" title="Last spends">
          <ul className="payg-wide payg-recent">
            {view.recent.map((s, i) => (
              <li key={`${s.at}-${i}`} data-testid="payg-spend">
                <span className="payg-spend-what">
                  {s.what}
                  {s.chatTitle && <span className="muted"> in {s.chatTitle}</span>}
                </span>
                <span className="muted">{agoText(Date.now() - s.at)}</span>
                <span className="payg-spend-usd">{spendPrice(s)}</span>
              </li>
            ))}
          </ul>
        </SettingRow>
      )}
    </div>
  );
}

/** One service's key: typed, saved, tried and removed here, and never shown again. */
function KeyRow({ service, saved, busy, run, problem }: { service: PaidService; saved: boolean | null; busy: boolean; run: (at: string, change: () => Promise<PaidView>) => Promise<boolean>; problem: ReactNode }) {
  const shell = useShell();
  const ops = useMemo(() => paidOps(shell.api), [shell.api]);
  const { title, what, site, url } = KEYS[service];
  const field = useRef<HTMLInputElement>(null);
  /** Whether the field holds anything: all that is known about it outside the field itself. */
  const [typed, setTyped] = useState(false);
  const [testing, setTesting] = useState(false);
  const [tested, setTested] = useState<{ ok: boolean; message: string } | null>(null);
  const saveKey = async () => {
    const input = field.current;
    if (!input?.value.trim()) return;
    setTested(null);
    if (!(await run(service, () => ops.setKey(service, input.value.trim())))) return;
    input.value = '';
    setTyped(false);
  };
  const test = () => {
    setTesting(true);
    setTested(null);
    ops
      .test(service)
      .then(setTested)
      .catch((e: unknown) => setTested({ ok: false, message: errorText(e) }))
      .finally(() => setTesting(false));
  };
  const openSite = () => void shellOps(shell.api).openExternal(url).catch((e: unknown) => toast.show({ kind: 'error', text: errorText(e) }));
  return (
    <SettingRow
      testId={`payg-key-${service}`}
      title={title}
      description={
        <>
          {what}{' '}
          {saved === false && (
            <button type="button" className="text-link" data-testid="payg-key-site" onClick={openSite}>
              Make one at {site}
            </button>
          )}
        </>
      }
    >
      <div className="payg-wide">
        <div className="payg-field">
          <TextInput
            ref={field}
            type="password"
            autoComplete="off"
            spellCheck={false}
            aria-label={title}
            data-testid="payg-key-input"
            placeholder={saved ? 'Saved. Paste a new one to replace it' : 'Paste the key'}
            disabled={saved === null}
            onChange={(e) => setTyped(e.target.value.trim() !== '')}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && typed && !busy) void saveKey();
            }}
          />
          {(typed || !saved) && (
            <Button variant="primary" data-testid="payg-key-save" disabled={busy || !typed} onClick={() => void saveKey()}>
              {saved ? 'Replace' : 'Save'}
            </Button>
          )}
          {saved && (
            <>
              <Button data-testid="payg-key-test" disabled={busy} busy={testing} onClick={test}>
                Test
              </Button>
              <Button
                variant="text"
                danger
                data-testid="payg-key-remove"
                disabled={busy}
                onClick={() => {
                  setTested(null);
                  void run(service, () => ops.forgetKey(service));
                }}
              >
                Remove
              </Button>
            </>
          )}
        </div>
        {tested && (
          <div className={tested.ok ? 'payg-tested' : 'payg-tested ui-field-error'} role="status" data-testid="payg-key-tested" data-ok={tested.ok}>
            {tested.message}
          </div>
        )}
        {problem}
      </div>
    </SettingRow>
  );
}

/** A model with what it can take in and what it costs, and one thing to do with it at the right. */
function ModelLine({ model: m, testId, children }: { model: PaidModelInfo; testId: string; children: ReactNode }) {
  return (
    <div className="payg-model" data-testid={testId} data-model={m.id}>
      <span className="payg-model-text">
        <span>{m.name}</span>
        <span className="muted">
          {paidFacts(m)}
          {m.vision && ' · sees pictures'}
        </span>
      </span>
      <span className="payg-model-price">{paidPrice(m)}</span>
      {children}
    </div>
  );
}

/** Find a model in OpenRouter's list and add it to the picker. */
function ModelSearch({ search, chosen, disabled, onAdd }: { search: (query: string) => Promise<{ models: PaidModelInfo[] }>; chosen: readonly PaidModelInfo[]; disabled: boolean; onAdd: (m: PaidModelInfo) => void }) {
  const [query, setQuery] = useState('');
  const [found, setFound] = useState<PaidModelInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const q = query.trim();
  useEffect(() => {
    setError(null);
    if (!q) return setFound(null);
    let live = true;
    const t = setTimeout(() => {
      search(q)
        .then((r) => live && setFound(r.models))
        .catch((e: unknown) => {
          if (!live) return;
          setFound(null);
          setError(errorText(e));
        });
    }, SEARCH_MS);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [q, search]);
  const fresh = found?.filter((m) => !chosen.some((c) => c.id === m.id));
  return (
    <>
      <TextInput type="search" aria-label="Find a model to add" placeholder="Find a model to add" data-testid="payg-model-search" value={query} disabled={disabled && !q} onChange={(e) => setQuery(e.target.value)} />
      {fresh && fresh.length > 0 && (
        <div className="payg-models payg-found" data-testid="payg-found">
          {fresh.map((m) => (
            <ModelLine key={m.id} model={m} testId="payg-found-model">
              <Button small disabled={disabled} aria-label={`Add ${m.name} to the picker`} data-testid="payg-model-add" onClick={() => onAdd(m)}>
                Add
              </Button>
            </ModelLine>
          ))}
        </div>
      )}
      {fresh && fresh.length === 0 && (
        <div className="muted payg-tested" role="status">
          {found!.length > 0 ? 'Every match is in the picker already.' : `No model on OpenRouter that can use a chat's tools matches "${q}".`}
        </div>
      )}
      {error && (
        <div className="ui-field-error" role="alert">
          {error}
        </div>
      )}
    </>
  );
}
