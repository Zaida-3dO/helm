// Progress → Words I know: every word the reader knows, searchable, with All / Starter list / Learned
// here, a strength bar on each, "I don't know this" and an input to add a word they know.

import { useEffect, useState } from 'react';
import type { EsOps, EsWordRow } from '../../spanish/api.ts';
import { Button, PillTabs, TextInput } from '../../ui/index.ts';
import { WORD_FILTERS, sourceLabel, strengthPct, type WordFilter } from './model.ts';

const PAGE = 50;

function errText(e: unknown): string {
  return String((e as Error).message ?? e);
}

export function WordsList({
  ops,
  filter,
  onFilter,
  refreshKey,
  onChanged,
}: {
  ops: EsOps;
  filter: WordFilter;
  onFilter: (f: WordFilter) => void;
  /** Changes when the words changed somewhere (the `spanish` event), so the list reads again. */
  refreshKey: number;
  /** After this list marks a word, so the page's other figures read again too. */
  onChanged: () => void;
}) {
  const [query, setQuery] = useState('');
  const [typed, setTyped] = useState('');
  const [limit, setLimit] = useState(PAGE);
  const [rows, setRows] = useState<EsWordRow[]>([]);
  const [total, setTotal] = useState(0);
  const [adding, setAdding] = useState('');
  const [error, setError] = useState<string | null>(null);

  // The search waits for a pause in typing.
  useEffect(() => {
    const t = setTimeout(() => {
      setQuery(typed.trim());
      setLimit(PAGE);
    }, 250);
    return () => clearTimeout(t);
  }, [typed]);

  useEffect(() => {
    let live = true;
    ops
      .words({ filter, query, limit, offset: 0 })
      .then((p) => {
        if (!live) return;
        setRows(p.rows);
        setTotal(p.total);
      })
      .catch((e) => live && setError(errText(e)));
    return () => {
      live = false;
    };
  }, [ops, filter, query, limit, refreshKey]);

  const mark = (lemma: string, known: boolean) => {
    ops
      .wordMark(lemma, known)
      .then(() => {
        setError(null);
        onChanged();
      })
      .catch((e) => setError(errText(e)));
  };
  const add = () => {
    const word = adding.trim();
    if (!word) return;
    ops
      .wordMark(word, true)
      .then(() => {
        setAdding('');
        setError(null);
        onChanged();
      })
      .catch((e) => setError(errText(e)));
  };

  return (
    <section className="es-panel" data-testid="es-words">
      <h3>Words I know</h3>
      <div className="es-words-head">
        <PillTabs<WordFilter>
          label="Which words"
          value={filter}
          onChange={(f) => {
            onFilter(f);
            setLimit(PAGE);
          }}
          testId="es-words-filter"
          tabs={WORD_FILTERS}
        />
        <TextInput className="es-words-search" value={typed} onChange={(e) => setTyped(e.target.value)} placeholder="Search words…" aria-label="Search words" data-testid="es-words-search" />
      </div>
      <form
        className="es-words-add"
        onSubmit={(e) => {
          e.preventDefault();
          add();
        }}
      >
        <TextInput value={adding} onChange={(e) => setAdding(e.target.value)} placeholder="Add a word I know" aria-label="Add a word I know" maxLength={60} data-testid="es-word-add-input" />
        <Button type="submit" variant="secondary" disabled={adding.trim() === ''} data-testid="es-word-add">
          Add
        </Button>
      </form>
      {error && (
        <p className="es-error" role="alert" data-testid="es-words-error">
          {error}
        </p>
      )}
      {rows.length === 0 && (
        <p className="es-empty" data-testid="es-words-empty">
          {query ? 'No word matches that.' : filter === 'starter' ? 'No starter words here. Add a list in Settings.' : 'No words yet. They come from what you read, look up and write.'}
        </p>
      )}
      <ul className="es-word-list">
        {rows.map((r) => (
          <li className="es-word-row" key={r.lemma} data-testid="es-word-row" data-lemma={r.lemma}>
            <span className="es-word-main">
              <span className="es-word-lemma">{r.lemma}</span>
              {r.gloss && <span className="es-word-gloss">{r.gloss}</span>}
            </span>
            <span className="es-word-source">{sourceLabel(r.source)}</span>
            <span className="es-bar-track" role="img" aria-label={`Strength ${strengthPct(r.strength)} of 100`}>
              <span className="es-bar-fill" style={{ width: `${strengthPct(r.strength)}%` }} />
            </span>
            <span className="es-word-strength">{strengthPct(r.strength)}</span>
            <Button variant="text" onClick={() => mark(r.lemma, false)} data-testid="es-word-unknown">
              I don’t know this
            </Button>
          </li>
        ))}
      </ul>
      <div className="es-words-foot">
        <span data-testid="es-words-total">{total === 1 ? '1 word' : `${total} words`}</span>
        {rows.length < total && (
          <Button variant="secondary" onClick={() => setLimit((n) => n + PAGE)} data-testid="es-words-more">
            Show more
          </Button>
        )}
      </div>
    </section>
  );
}
