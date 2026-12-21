// Settings → Spanish, "Known words": a word list the person already has among their own files,
// a box to paste any list, and the bundled basic words. Every import says what it did in a line.

import { useEffect, useState } from 'react';
import type { EsOps, EsImportCandidate, EsImportRequest } from '../../spanish/api.ts';
import { Button, TextArea } from '../../ui/index.ts';
import { countText, importResultText } from './model.ts';

function errText(e: unknown): string {
  return String((e as Error).message ?? e);
}

export function ImportWords({ ops, refreshKey, onImported }: { ops: EsOps; refreshKey: number; onImported: () => void }) {
  const [candidates, setCandidates] = useState<EsImportCandidate[]>([]);
  const [pasted, setPasted] = useState('');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    ops
      .importCandidates()
      .then((c) => live && setCandidates(c))
      .catch(() => live && setCandidates([]));
    return () => {
      live = false;
    };
  }, [ops, refreshKey]);

  const run = (req: EsImportRequest, then?: () => void) => {
    setBusy(true);
    setError(null);
    ops
      .import(req)
      .then((r) => {
        setResult(importResultText(r));
        then?.();
        onImported();
      })
      .catch((e) => {
        setResult(null);
        setError(errText(e));
      })
      .finally(() => setBusy(false));
  };

  return (
    <div className="es-import" data-testid="es-import">
      <p className="es-note">
        Words you already know are what Helm builds its Spanish from. Add a list you have, paste one (one word per line, or the word, a tab, then its meaning), or add the
        basic words. After a list goes in, look it over on the Progress tab: anything you do not really know can be taken out there.
      </p>
      {candidates.map((c) => (
        <div className="es-import-row" key={c.path} data-testid="es-import-candidate" data-path={c.path}>
          <span className="es-import-name">{c.label}</span>
          <Button variant="secondary" disabled={busy || c.lines === 0} onClick={() => run({ path: c.path })} data-testid="es-import-file">
            Import {countText(c.lines, 'word', 'words')}
          </Button>
        </div>
      ))}
      <label className="es-field">
        <span>Paste a list</span>
        <TextArea rows={5} value={pasted} onChange={(e) => setPasted(e.target.value)} placeholder={'hola\ngracias\ncasa\tthe house'} data-testid="es-import-paste" />
      </label>
      <div className="es-import-actions">
        <Button variant="secondary" disabled={busy || pasted.trim() === ''} onClick={() => run({ text: pasted }, () => setPasted(''))} data-testid="es-import-pasted">
          Add pasted words
        </Button>
        <Button variant="secondary" disabled={busy} onClick={() => run({ basics: true })} data-testid="es-import-basics">
          Add basic words
        </Button>
      </div>
      {result && (
        <p className="es-result" role="status" data-testid="es-import-result">
          {result}
        </p>
      )}
      {error && (
        <p className="es-error" role="alert" data-testid="es-import-error">
          {error}
        </p>
      )}
    </div>
  );
}
