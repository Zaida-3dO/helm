// Settings → Spanish → Settings: the switch, the hours, Off for today, dialect, level, how close to
// the reader's level the Spanish is pitched, long replies, the phone, the model that makes it, and
// the known words. Each control saves at once; the host refuses a bad record with its reason.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useShell } from '../../shell/context.ts';
import { esOps } from '../../spanish/api.ts';
import type { EsOffline, EsSettings, EsStats } from '../../spanish/api.ts';
import { nextFourAm } from '../../spanish/model.ts';
import { localModelsOps } from '../localmodels/api.ts';
import type { LocalModelsState } from '../localmodels/model.ts';
import { Button, Checkbox, Segmented, SettingRow, TextInput , Tooltip} from '../../ui/index.ts';
import { ImportWords } from './ImportWords.tsx';
import { DEFAULT_WINDOW, DIALECTS, LEVELS, LONG_REPLIES, STRICTNESS, levelNote, modelOptions, offTodayLabel, offlineLine, sameSettings, windowLabel, windowProblem } from './model.ts';
import { IconInfo } from '../../ui/icons.tsx';

function errText(e: unknown): string {
  return String((e as Error).message ?? e);
}

export function SettingsTab({ onOpenProgress }: { onOpenProgress: () => void }) {
  const shell = useShell();
  const ops = useMemo(() => esOps(shell.api), [shell]);
  const [saved, setSaved] = useState<EsSettings | null>(null);
  const latest = useRef<EsSettings | null>(null);
  const [stats, setStats] = useState<EsStats | null>(null);
  const [models, setModels] = useState<LocalModelsState | null>(null);
  const [offline, setOffline] = useState<EsOffline | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [from, setFrom] = useState(DEFAULT_WINDOW.from);
  const [to, setTo] = useState(DEFAULT_WINDOW.to);
  const [imports, setImports] = useState(0);
  const [imported, setImported] = useState(false);

  const take = useCallback((s: EsSettings) => {
    latest.current = s;
    setSaved(s);
    if (s.window) {
      setFrom(s.window.from);
      setTo(s.window.to);
    }
  }, []);

  useEffect(() => {
    let live = true;
    const readStats = () =>
      void ops
        .stats()
        .then((s) => live && setStats(s))
        .catch(() => undefined);
    const readSettings = () =>
      void ops
        .settingsGet()
        .then((s) => live && take(s))
        .catch((e) => live && setError(errText(e)));
    const readOffline = () =>
      void ops
        .offline()
        .then((o) => live && setOffline(o))
        .catch(() => undefined);
    readSettings();
    readStats();
    readOffline();
    localModelsOps(shell.api)
      .state()
      .then((m) => live && setModels(m))
      .catch(() => undefined);
    const off = shell.bus.on('spanish', (e) => {
      const what = (e as unknown as { what?: string }).what;
      if (what === 'state') readSettings();
      if (what === 'state' || what === 'words') readStats();
      if (what === 'state' || what === 'offline') readOffline();
    });
    return () => {
      live = false;
      off();
    };
  }, [ops, shell, take]);

  /** Save the record with one change. Rapid changes build on each other through `latest`. */
  const change = (patch: Partial<EsSettings>) => {
    const base = latest.current;
    if (!base) return;
    const next = { ...base, ...patch };
    if (sameSettings(base, next)) return;
    latest.current = next;
    setSaved(next);
    ops
      .settingsSave(next)
      .then((s) => {
        take(s);
        setError(null);
      })
      .catch((e) => {
        setError(errText(e));
        ops
          .settingsGet()
          .then(take)
          .catch(() => undefined);
      });
  };

  if (!saved) {
    return error ? (
      <p className="es-error" role="alert" data-testid="es-settings-error">
        {error}
      </p>
    ) : (
      <p className="es-note">Reading your settings…</p>
    );
  }

  const now = Date.now();
  const allDay = saved.window === null;
  const problem = allDay ? null : windowProblem(from, to);
  const paused = offTodayLabel(saved.offUntil, now);
  const strictness = STRICTNESS.find((s) => s.value === saved.strictness);
  const offlineNow = offlineLine(saved, offline);
  const options = modelOptions(models?.modelNames ?? [], saved.model);
  const editWindow = (f: string, t: string) => {
    setFrom(f);
    setTo(t);
    if (windowProblem(f, t) === null) change({ window: { from: f, to: t } });
  };

  return (
    <div className="es-settings" data-testid="es-settings">
      <p className="es-note">
        Spanish shows your chats, and what you write, in Spanish pitched just above your level. What you write here in Spanish is put into English on its way
        to the agent; if that fails, Helm tells you and sends it as you typed it. Messages are put into Spanish on this computer. What you look up, and what you write in Spanish, goes to the chat’s own model, which reads that chat anyway; in a pay-as-you-go chat it stays on this computer, so it costs nothing. Only messages that arrive while it is on are put into Spanish; the ones already there stay in English unless you
        ask for one.
      </p>
      {error && (
        <p className="es-error" role="alert" data-testid="es-settings-error">
          {error}
        </p>
      )}

      <SettingRow title="Show chats in Spanish" description="Turn the Spanish view on. Each chat can also be set to always or never from its ES button." testId="es-row-enabled">
        <Checkbox label="On" checked={saved.enabled} onChange={(enabled) => change({ enabled })} data-testid="es-enabled" />
      </SettingRow>

      <SettingRow
        title="Turn on in"
        description={saved.everyChat ? 'Every chat turns Spanish on by itself, except the ones set to never.' : 'Nothing turns on by itself. Use a chat’s ES button and choose “always”.'}
        testId="es-row-every-chat"
      >
        <Segmented
          label="Turn on in"
          value={saved.everyChat ? 'every' : 'chosen'}
          options={[
            { value: 'every', label: 'Every chat' },
            { value: 'chosen', label: 'Only chats I choose' },
          ]}
          onChange={(v) => change({ everyChat: v === 'every' })}
          testId="es-every-chat"
        />
      </SettingRow>

      {saved.everyChat && (
        <SettingRow title="Hours" description={windowLabel(saved.window)} testId="es-row-window">
          <div className="es-window">
            <Checkbox label="All day" checked={allDay} onChange={(on) => change({ window: on ? null : { from, to } })} data-testid="es-window-all-day" />
            {!allDay && (
              <span className="es-window-times">
                <TextInput type="time" aria-label="From" value={from} onChange={(e) => editWindow(e.target.value, to)} data-testid="es-window-from" />
                <span>to</span>
                <TextInput type="time" aria-label="To" value={to} onChange={(e) => editWindow(from, e.target.value)} data-testid="es-window-to" />
              </span>
            )}
          </div>
        </SettingRow>
      )}
      {saved.everyChat && problem && (
        <p className="es-error" role="alert" data-testid="es-window-problem">
          {problem}
        </p>
      )}

      {saved.everyChat && (
        <SettingRow title={paused ? 'Off for today' : 'Pause for today'} description={paused || 'Turns the Spanish view off until 04:00, then it comes back by itself.'} testId="es-row-off-today">
          <Button
            variant="secondary"
            onClick={() => change({ offUntil: paused ? null : nextFourAm(Date.now()) })}
            data-testid="es-off-today"
            data-paused={paused ? 'true' : 'false'}
          >
            {paused ? 'Back on' : 'Off for today'}
          </Button>
        </SettingRow>
      )}

      <SettingRow title="Spanish" description="Which Spanish the words and spelling follow." testId="es-row-dialect">
        <Segmented label="Dialect" value={saved.dialect} options={DIALECTS} onChange={(dialect) => change({ dialect })} testId="es-dialect" />
      </SettingRow>

      <SettingRow title="Level" description={levelNote(saved.level, stats?.band ?? null, stats?.reason ?? null)} testId="es-row-level">
        <select className="ui-input" aria-label="Level" value={saved.level} onChange={(e) => change({ level: e.target.value as EsSettings['level'] })} data-testid="es-level">
          {LEVELS.map((l) => (
            <option key={l.value} value={l.value}>
              {l.label}
            </option>
          ))}
        </select>
      </SettingRow>

      <SettingRow title="How close to your level" description={strictness?.note} testId="es-row-strictness">
        <Segmented label="Strictness" value={saved.strictness} options={STRICTNESS.map((s) => ({ value: s.value, label: s.label }))} onChange={(strictness) => change({ strictness })} testId="es-strictness" />
      </SettingRow>

      <SettingRow title="Long technical replies" description="A long reply with code or tables can be a short Spanish summary with the English under it, or all of it in Spanish." testId="es-row-long">
        <select
          className="ui-input"
          aria-label="Long technical replies"
          value={saved.longReplies}
          onChange={(e) => change({ longReplies: e.target.value as EsSettings['longReplies'] })}
          data-testid="es-long-replies"
        >
          {LONG_REPLIES.map((l) => (
            <option key={l.value} value={l.value}>
              {l.label}
            </option>
          ))}
        </select>
      </SettingRow>

      <SettingRow title="Show Spanish on the phone" description="The phone's voice chat shows its text in Spanish too, whenever the chat does. What it says aloud stays English." testId="es-row-phone">
        <Checkbox label="On" checked={saved.phone} onChange={(phone) => change({ phone })} data-testid="es-phone" />
      </SettingRow>

      <SettingRow
        title={<>Model that makes the Spanish <Tooltip text="Pick one here if you like its Spanish better. It is always a model on this computer. Words you look up go to the chat’s own model, unless this one had their meaning ready."><IconInfo size={13} /></Tooltip></>}
        description="Automatic uses the model that is already loaded, or the smallest one that can be reached."
        testId="es-row-model"
      >
        <select className="ui-input" aria-label="Model" value={saved.model ?? ''} onChange={(e) => change({ model: e.target.value === '' ? null : e.target.value })} data-testid="es-model">
          <option value="">Automatic</option>
          {options.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      </SettingRow>

      <SettingRow
        title={<>Model that makes the lessons <Tooltip text="A lesson thinks before it answers, so it may suit a different model. It is always a model on this computer."><IconInfo size={13} /></Tooltip></>}
        description="Automatic uses the model that makes the Spanish."
        testId="es-row-lesson-model"
      >
        <select className="ui-input" aria-label="Lesson model" value={saved.lessonModel ?? ''} onChange={(e) => change({ lessonModel: e.target.value === '' ? null : e.target.value })} data-testid="es-lesson-model">
          <option value="">Automatic</option>
          {options.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      </SettingRow>

      <SettingRow
        title={<>Offline translator <Tooltip text="A small translator from Mozilla that runs on the processor. Its files (54 MB) are downloaded once; no text is sent."><IconInfo size={13} /></Tooltip></>}
        description="Answers at once when you look something up, and puts messages into Spanish while the local model is busy or off. It is rougher, like any machine translation, and a model’s own replaces it. Lessons always need the model."
        testId="es-row-offline"
      >
        <div className="es-offline">
          <Checkbox label="On" checked={saved.offline} onChange={(on) => change({ offline: on })} data-testid="es-offline" />
          {offlineNow && (
            <span className="es-note" data-testid="es-offline-state">
              {offlineNow}
            </span>
          )}
          {saved.offline && offline?.reason && (
            <Button variant="secondary" onClick={() => void ops.offline(true).then(setOffline).catch((e) => setError(errText(e)))} data-testid="es-offline-retry">
              Try again
            </Button>
          )}
        </div>
      </SettingRow>

      <h3 className="settings-section">Known words</h3>
      <ImportWords
        ops={ops}
        refreshKey={imports}
        onImported={() => {
          setImports((n) => n + 1);
          setImported(true);
        }}
      />
      {imported && (
        <p className="es-note" data-testid="es-check-starter">
          Check your starter words.{' '}
          <Button variant="text" onClick={onOpenProgress} data-testid="es-check-starter-open">
            Open Progress
          </Button>
        </p>
      )}
    </div>
  );
}
