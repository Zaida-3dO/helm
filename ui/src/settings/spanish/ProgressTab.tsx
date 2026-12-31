// Settings → Spanish → Progress: the level card, how strong the words are, this week, the words
// looked up most and the list of words the reader knows. It reads again when the words change.

import { useEffect, useMemo, useState } from 'react';
import { useShell } from '../../shell/context.ts';
import { esOps } from '../../spanish/api.ts';
import type { EsStats } from '../../spanish/api.ts';
import { Button } from '../../ui/index.ts';
import { WordsList } from './WordsList.tsx';
import { activeLine, barModels, countText, strengthPct, type WordFilter } from './model.ts';

export function ProgressTab() {
  const shell = useShell();
  const ops = useMemo(() => esOps(shell.api), [shell]);
  const [stats, setStats] = useState<EsStats | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [rev, setRev] = useState(0);
  const [filter, setFilter] = useState<WordFilter>('all');

  useEffect(() => {
    let live = true;
    ops
      .stats()
      .then((s) => {
        if (!live) return;
        setStats(s);
        setError(null);
      })
      .catch((e) => live && setError(String((e as Error).message ?? e)));
    return () => {
      live = false;
    };
  }, [ops, rev]);

  useEffect(() => {
    const off = shell.bus.on('spanish', (e) => {
      const what = (e as unknown as { what?: string }).what;
      if (what === 'words' || what === 'state') setRev((n) => n + 1);
    });
    return off;
  }, [shell]);

  if (!stats) {
    return error ? (
      <p className="es-error" role="alert" data-testid="es-progress-error">
        {error}
      </p>
    ) : (
      <p className="es-note">Reading your progress…</p>
    );
  }

  const bars = barModels(stats.buckets);
  const week = stats.week;
  return (
    <div className="es-progress" data-testid="es-progress">
      {stats.starterWords > 0 && (
        <div className="es-banner" data-testid="es-starter-banner">
          <span>Check your starter words: {countText(stats.starterWords, 'word', 'words')} came from a list. Take out any you do not really know.</span>
          <Button variant="secondary" onClick={() => setFilter('starter')} data-testid="es-starter-review">
            Review
          </Button>
        </div>
      )}

      <section className="es-panel es-level" data-testid="es-level-card">
        <div className="es-level-band" data-testid="es-band">
          {stats.band}
        </div>
        <div className="es-level-text">
          <div data-testid="es-band-reason">{stats.reason}</div>
          <div className="es-muted" data-testid="es-known-count">
            {countText(stats.knownWords, 'word', 'words')} you know
            {stats.tenses.length > 0 ? ` · you write: ${stats.tenses.join(', ')}` : ''}
          </div>
          <div className="es-muted" data-testid="es-active-line">
            {activeLine(stats.active, Date.now())}
          </div>
        </div>
      </section>

      <section className="es-panel" data-testid="es-strength">
        <h3>How well you know the words you have met</h3>
        <div className="es-bars">
          {bars.map((b) => (
            <div className="es-bar" key={b.label} data-testid="es-bar" data-count={b.count}>
              <span className="es-bar-count">{b.count}</span>
              <span className="es-bar-col">
                <span className="es-bar-col-fill" style={{ height: `${b.pct}%` }} />
              </span>
              <span className="es-bar-label">{b.label}</span>
            </div>
          ))}
        </div>
      </section>

      <section className="es-panel" data-testid="es-week">
        <h3>This week</h3>
        <div className="es-week-figures">
          <span data-testid="es-week-learned-count">{countText(week.learned.length, 'word learned', 'words learned')}</span>
          <span data-testid="es-week-lookups">{countText(week.lookups, 'lookup', 'lookups')}</span>
          <span data-testid="es-week-written">{countText(week.wordsWritten, 'word written', 'words written')}</span>
          <span data-testid="es-week-messages">{countText(week.messages, 'message', 'messages')} in Spanish</span>
        </div>
        {week.learned.length > 0 && (
          <div className="es-chips">
            {week.learned.map((w) => (
              <span className="es-chip-word" key={w.lemma} title={w.gloss ?? undefined} data-testid="es-learned-word">
                {w.lemma}
              </span>
            ))}
          </div>
        )}
      </section>

      <section className="es-panel" data-testid="es-looked-up">
        <h3>Looked up most, last 30 days</h3>
        {stats.mostLookedUp.length === 0 && <p className="es-empty">Nothing yet. Hover a word to see its meaning.</p>}
        <ul className="es-word-list">
          {stats.mostLookedUp.map((r) => (
            <li className="es-word-row es-looked-row" key={r.lemma} data-testid="es-looked-up-row" data-lemma={r.lemma}>
              <span className="es-word-main">
                <span className="es-word-lemma">{r.lemma}</span>
                {r.gloss && <span className="es-word-gloss">{r.gloss}</span>}
              </span>
              <span className="es-word-source">{countText(r.count, 'time', 'times')}</span>
              <span className="es-bar-track" role="img" aria-label={`Strength ${strengthPct(r.strength)} of 100`}>
                <span className="es-bar-fill" style={{ width: `${strengthPct(r.strength)}%` }} />
              </span>
              <span className="es-word-strength">{strengthPct(r.strength)}</span>
            </li>
          ))}
        </ul>
      </section>

      <WordsList ops={ops} filter={filter} onFilter={setFilter} refreshKey={rev} onChanged={() => setRev((n) => n + 1)} />
    </div>
  );
}
