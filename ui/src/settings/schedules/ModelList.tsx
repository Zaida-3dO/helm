// The models a schedule opens its new chats on: a first choice and backups, each with its effort.
// The same choices, names and edits as the lists for new chats in Settings > Local models.

import { useEffect, useMemo, useState } from 'react';
import type { ModelCatalogue } from '../../api/types.ts';
import { shortName } from '../../composer/modelEffort.ts';
import type { ModelChoice } from '../../schedules/api.ts';
import { useShell } from '../../shell/context.ts';
import { Button, Picker } from '../../ui/index.ts';
import { IconChevronDown, IconChevronUp, IconX } from '../../ui/icons.tsx';
import { localModelsOps } from '../localmodels/api.ts';
import { effortChoices, sourceEdit, sourceLabel, sourceOptions, type ClaudeChoice, type ModelNameView, type SourceEdit } from '../localmodels/model.ts';

/** The most models a schedule lists; the host refuses more. */
const MAX_MODELS = 4;

export function ModelList({ value, onChange }: { value: readonly ModelChoice[]; onChange: (next: ModelChoice[]) => void }) {
  const shell = useShell();
  const local = useMemo(() => localModelsOps(shell.api), [shell.api]);
  const [claude, setClaude] = useState<ClaudeChoice[]>([]);
  const [named, setNamed] = useState<readonly ModelNameView[]>([]);
  useEffect(() => {
    let live = true;
    shell
      .api<ModelCatalogue>('model_catalogue', { harness: 'claude' })
      .then((c) => live && setClaude(c.models.map((m) => ({ id: m.id, name: shortName(m.name) }))))
      .catch(() => undefined);
    local
      .state()
      .then((s) => live && setNamed(s.modelNames))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [shell, local]);

  const list = value.map((m) => ({ model: m.model, effort: m.effort ?? null }));
  const edit = (change: SourceEdit) => onChange(sourceEdit(list, change, MAX_MODELS).map((e) => (e.effort ? { model: e.model, effort: e.effort } : { model: e.model })));
  return (
    <div className="sched-field" data-testid="schedule-models">
      <span>Models (optional)</span>
      {list.length > 0 && (
        <ol className="sched-models">
          {list.map((e, i) => {
            const { title, description } = sourceLabel(e.model, claude, named);
            return (
              <li key={e.model} className="sched-model" data-testid="schedule-model">
                <span className="sched-model-name" title={description}>
                  {i + 1}. {title}
                </span>
                <Picker label={`Effort for ${title}`} value={e.effort ?? ''} options={effortChoices(e.model.startsWith('local/'))} onChange={(v: string) => edit({ effort: e.model, to: v || null })} testId="schedule-model-effort" />
                <Button variant="icon" label={`Move ${title} up`} disabled={i === 0} onClick={() => edit({ up: e.model })}>
                  <IconChevronUp size={14} />
                </Button>
                <Button variant="icon" label={`Move ${title} down`} disabled={i === list.length - 1} onClick={() => edit({ down: e.model })}>
                  <IconChevronDown size={14} />
                </Button>
                <Button variant="icon" label={`Take ${title} off the list`} onClick={() => edit({ remove: e.model })}>
                  <IconX size={14} />
                </Button>
              </li>
            );
          })}
        </ol>
      )}
      {list.length < MAX_MODELS && (
        <Picker
          label={list.length === 0 ? 'First choice of model' : 'Backup model'}
          value={null}
          options={sourceOptions(claude, named, list)}
          onChange={(v: string) => edit({ add: v })}
          searchable
          placeholder={list.length === 0 ? 'Pick a first choice' : 'Add a backup'}
          testId="schedule-model-add"
        />
      )}
      <span className="sched-fine">
        {list.length === 0 ? 'Without one: the models for schedules in Settings > Local models.' : 'Each run opens on the first one that can run then.'}
      </span>
    </div>
  );
}
