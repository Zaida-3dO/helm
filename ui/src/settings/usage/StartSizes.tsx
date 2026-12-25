// Settings → Usage: how many tokens a new chat starts with, per kind of model, and what they go to.

import { useEffect, useState } from 'react';
import type { StartSize } from '../../api/generated/index.ts';
import { useShell } from '../../shell/context.ts';
import { compactCount } from '../../transcript/rowMeta.ts';

/** A part's change is worth its number from here. */
const SHOWN_CHANGE = 500;

const signed = (n: number) => `${n < 0 ? '−' : '+'}${compactCount(Math.abs(n))}`;

function StartCard({ size }: { size: StartSize }) {
  const most = Math.max(1, ...size.parts.map((p) => p.tokens));
  return (
    <div className="usage-card" data-testid="start-size" data-kind={size.kind}>
      <div className="usage-card-title">{size.kind}</div>
      <div className="usage-card-value">{compactCount(size.tokens)}</div>
      <div className="usage-card-meta">
        {size.changePct === null ? `From ${size.chats} new ${size.chats === 1 ? 'chat' : 'chats'}` : `${size.changePct < 0 ? '−' : '+'}${Math.abs(size.changePct)}% on the two weeks before`}
      </div>
      <dl className="start-parts">
        {size.parts
          .filter((p) => p.tokens > 0)
          .sort((a, b) => b.tokens - a.tokens)
          .map((p) => {
            const change = p.before === null ? 0 : p.tokens - p.before;
            return (
              <div key={p.name}>
                <dt>{p.name}</dt>
                <dd>
                  <span className="start-bar" style={{ width: `${(p.tokens / most) * 100}%` }} />
                </dd>
                <dd>{compactCount(p.tokens)}</dd>
                <dd className="start-change">{Math.abs(change) >= SHOWN_CHANGE && signed(change)}</dd>
              </div>
            );
          })}
      </dl>
    </div>
  );
}

export function StartSizes() {
  const { api } = useShell();
  const [sizes, setSizes] = useState<StartSize[]>([]);
  useEffect(() => {
    void api<StartSize[]>('chat_start_sizes', {}).then(setSizes, () => undefined);
  }, [api]);
  if (sizes.length === 0) return null;
  return (
    <section data-testid="start-sizes">
      <h3>Tokens a new chat starts with</h3>
      {sizes.map(
        (s) =>
          s.warning && (
            <p key={s.kind} className="usage-notice" data-testid="start-size-warning">
              {s.warning}
            </p>
          ),
      )}
      <div className="start-cards">
        {sizes.map((s) => (
          <StartCard key={s.kind} size={s} />
        ))}
      </div>
      <p className="usage-fine">The parts are estimates.</p>
    </section>
  );
}
