// Settings → Chat: the roll-over size of single models. A model that is not listed follows the
// general size in the row above.

import { useEffect, useState } from 'react';
import type { Api } from '../../api/client.ts';
import type { ModelCatalogue } from '../../api/generated/index.ts';
import { useShell } from '../../shell/context.ts';
import { compactCount, parseRolloverSize, ROLL_OVER_TOKENS } from '../../transcript/rowMeta.ts';
import { Button, Icon, Picker, SettingRow, TextInput, toast } from '../../ui/index.ts';
import { modelOptions } from '../runtime/model.ts';

type Sizes = Record<string, number>;
const KEY = 'rolloverTokensByModel';

const readSizes = (api: Api) => api<Sizes | null>('preference_get', { key: KEY }).then((v) => v ?? {});

function SizeInput({ name, tokens, onSave }: { name: string; tokens: number; onSave: (tokens: number) => void }) {
  const shown = compactCount(tokens);
  const [text, setText] = useState(shown);
  useEffect(() => setText(shown), [shown]);
  return (
    <TextInput
      aria-label={`${name} rolls over at`}
      spellCheck={false}
      value={text}
      onChange={(e) => setText(e.target.value)}
      onBlur={() => {
        const next = parseRolloverSize(text);
        setText(shown);
        if (next !== null && text.trim() !== shown) onSave(next);
      }}
    />
  );
}

export function RolloverByModel() {
  const { api, bus } = useShell();
  const [sizes, setSizes] = useState<Sizes>({});
  const [models, setModels] = useState<{ id: string; name: string }[]>([]);
  useEffect(() => {
    void readSizes(api).then(setSizes, () => undefined);
    void api<ModelCatalogue>('model_catalogue', { harness: 'claude', refresh: false }).then(
      (c) => setModels([...c.models, ...(c.local ?? [])]),
      () => undefined,
    );
    return bus.on('preferences', (e) => {
      const changed = (e as { changed?: Record<string, unknown> }).changed ?? {};
      if (KEY in changed) setSizes((changed[KEY] as Sizes | null) ?? {});
    });
  }, [api, bus]);
  const save = (next: Sizes) => {
    const before = sizes;
    setSizes(next);
    void api('preference', { key: KEY, value: Object.keys(next).length ? next : null }).catch((e: unknown) => {
      setSizes(before);
      toast.show({ kind: 'error', text: `Could not save: ${String((e as Error).message ?? e)}` });
    });
  };
  const options = modelOptions(models, null);
  const nameOf = (id: string) => options.find((o) => o.value === id)?.title ?? id;
  return (
    <SettingRow title="Another size for one model" testId="setting-rollover-by-model">
      <div className="rollover-models">
        {Object.entries(sizes).map(([id, tokens]) => (
          <div key={id} className="rollover-model" data-testid="rollover-model">
            <span title={id}>{nameOf(id)}</span>
            <SizeInput name={nameOf(id)} tokens={tokens} onSave={(n) => save({ ...sizes, [id]: n })} />
            <Button
              variant="icon"
              label={`Remove ${nameOf(id)}`}
              onClick={() => save(Object.fromEntries(Object.entries(sizes).filter(([other]) => other !== id)))}
            >
              <Icon name="x" size={14} />
            </Button>
          </div>
        ))}
        <Picker
          settings
          label="Add a model"
          testId="rollover-model-add"
          value=""
          options={options.filter((o) => !(o.value in sizes))}
          placeholder="Add a model"
          onChange={(id) => save({ ...sizes, [id]: ROLL_OVER_TOKENS })}
        />
      </div>
    </SettingRow>
  );
}
