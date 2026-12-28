// Settings → Usage. Tab one: plan usage cards and how big new chats start. Tab two: feedback threads about Helm. Tab three: what agents said about Helm's features. Every empty state names its reason.

import { useEffect, useState } from 'react';
import type { UsageSnapshot } from '../../api/usage.ts';
import { SignInAgain } from '../../transcript/SignInAgain.tsx';
import { askedLine, expired, level, readLine, resetLine, windowText } from '../../usage/model.ts';
import { useUsageStore } from '../../usage/UsageMeter.tsx';
import { Button, PillTabs } from '../../ui/index.ts';
import { FeedbackTab } from './FeedbackTab.tsx';
import { HelmFeedbackTab } from './HelmFeedbackTab.tsx';
import { StartSizes } from './StartSizes.tsx';
import '../../usage/usage.css';

type TabId = 'usage' | 'helm-feedback' | 'feedback';

function errorText(e: unknown): string {
  return String((e as Error)?.message ?? e);
}

export function UsagePane() {
  const [tab, setTab] = useState<TabId>('usage');
  return (
    <div className="usage-pane" data-testid="usage-pane">
      <PillTabs<TabId>
        label="Usage views"
        value={tab}
        onChange={setTab}
        testId="usage-tabs"
        tabs={[
          { id: 'usage', label: 'Usage' },
          { id: 'helm-feedback', label: 'Helm feedback' },
          { id: 'feedback', label: 'Agent feedback' },
        ]}
      />
      {tab === 'usage' ? (
        <>
          <UsageTab />
          <StartSizes />
        </>
      ) : tab === 'helm-feedback' ? <HelmFeedbackTab /> : <FeedbackTab />}
    </div>
  );
}

function Readiness({ snap, error }: { snap: UsageSnapshot | null; error: string | null }) {
  if (error && !snap) {
    return (
      <p className="usage-notice" data-testid="usage-readiness" data-state="inactive">
        Plan usage could not be read from Helm: {error}
      </p>
    );
  }
  if (!snap) return <p className="usage-notice" data-testid="usage-readiness" data-state="inactive">Reading plan usage…</p>;
  const r = snap.readiness;
  // A ready reading with nothing to say needs no notice.
  if (r.state === 'ready' && snap.reading && !snap.reading.stale && r.reason === 'Plan usage is up to date.') return null;
  return (
    <>
      <p className="usage-notice" data-testid="usage-readiness" data-state={r.state}>
        {r.reason}
        {r.state === 'ready' && snap.reading?.stale ? ' The numbers below are out of date.' : ''}
      </p>
      {r.actionTarget === 'signin' && <SignInAgain login />}
    </>
  );
}

/** The plan's windows as the top bar's bars: the number beside the bar, the reset under it. */
function PlanBars({ snap, now }: { snap: UsageSnapshot | null; now: number }) {
  const r = snap?.reading;
  if (!r) {
    return (
      <p className="usage-notice" data-testid="usage-empty" data-state="inactive">
        No plan usage yet. {snap ? '' : 'Helm is asking Claude Code.'}
      </p>
    );
  }
  const asked = askedLine(snap, now);
  const windows: { id: string; title: string; w: { pct?: number; resetsAt?: number; at: number } }[] = [
    ...(r.fiveHour ? [{ id: 'five_hour', title: '5-hour window', w: r.fiveHour }] : []),
    ...(r.weekly ? [{ id: 'weekly', title: 'Weekly window', w: r.weekly }] : []),
    ...r.perModel.map((m) => ({ id: `model-${m.model}`, title: `Weekly · ${m.model}`, w: m })),
  ];
  return (
    <div className="usage-bars" data-testid="usage-cards">
      {windows.map(({ id, title, w }) => {
        const stale = r.stale || expired(w, now);
        const pct = typeof w.pct === 'number' ? Math.max(0, Math.min(100, w.pct)) : 0;
        return (
          <div
            className="usage-bar"
            key={id}
            data-testid={`usage-card-${id}`}
            data-stale={stale ? 'true' : undefined}
            data-unknown={typeof w.pct === 'number' ? undefined : 'true'}
            title={readLine(w, now)}
          >
            <div className="usage-bar-head">
              <span className="usage-bar-title">{title}</span>
              <span className="usage-bar-pct tabular" data-testid={`usage-card-${id}-pct`}>
                {windowText(w)}
              </span>
            </div>
            <span className="usage-bar-track" aria-hidden="true">
              <span className="usage-bar-fill" data-level={level(w.pct ?? null)} style={{ width: `${pct}%` }} />
            </span>
            <span className="usage-bar-meta">{resetLine(w, now)}</span>
          </div>
        );
      })}
      {asked && (
        <p className="usage-fine" data-testid="usage-card-asked">
          {asked}
        </p>
      )}
    </div>
  );
}

function UsageTab() {
  const { store, snap, error } = useUsageStore();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(t);
  }, []);
  useEffect(() => setNow(Date.now()), [snap]);
  const waiting = snap?.nextRefreshAt !== undefined && snap.nextRefreshAt > now;
  return (
    <section data-testid="plan-usage">
      <div className="usage-pane-head">
        <h3>Plan usage</h3>
        <Button
          variant="text"
          onClick={() => void store.refresh()}
          disabled={snap?.refreshing === true}
          title={waiting ? 'Read a moment ago; Refresh asks again after a minute' : undefined}
          data-testid="usage-refresh"
        >
          {snap?.refreshing ? 'Reading…' : 'Refresh'}
        </Button>
      </div>
      <Readiness snap={snap} error={error} />
      <PlanBars snap={snap} now={now} />
      {snap?.reading?.plan && <p className="usage-fine">Plan: {snap.reading.plan}. Numbers come from Claude Code itself; Helm reads no account data.</p>}
    </section>
  );
}
