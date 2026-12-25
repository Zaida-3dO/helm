// Settings → Usage. Tab one: plan usage cards and how big new chats start. Tab two: feedback threads about Helm. Tab three: what agents said about Helm's features. Every empty state names its reason.

import { useEffect, useState } from 'react';
import type { UsageSnapshot } from '../../api/usage.ts';
import { SignInAgain } from '../../transcript/SignInAgain.tsx';
import { askedLine, ESTIMATE_TITLE, expired, isEstimate, readLine, resetLine, windowText } from '../../usage/model.ts';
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

function PlanCards({ snap, now }: { snap: UsageSnapshot | null; now: number }) {
  const r = snap?.reading;
  if (!r) {
    return (
      <p className="usage-notice" data-testid="usage-empty" data-state="inactive">
        No plan usage yet. {snap ? '' : 'Helm is asking Claude Code.'}
      </p>
    );
  }
  const asked = askedLine(snap, now);
  const card = (id: string, title: string, w: { pct?: number; resetsAt?: number; at: number; source: 'control' | 'rate_limit_event' }) => {
    const stale = r.stale || expired(w, now);
    return (
      <div className="usage-card" key={id} data-testid={`usage-card-${id}`} data-stale={stale ? 'true' : undefined}>
        <div className="usage-card-title">{title}</div>
        <div className="usage-card-value" data-testid={`usage-card-${id}-pct`} title={isEstimate(w) ? ESTIMATE_TITLE : undefined}>
          {windowText(w)}
        </div>
        <div className="usage-card-meta">{resetLine(w, now)}</div>
        <div className="usage-card-meta">{readLine(w, now)}</div>
        {asked && typeof w.pct === 'number' ? (
          <div className="usage-card-meta" data-testid="usage-card-asked">
            {asked}
          </div>
        ) : null}
      </div>
    );
  };
  return (
    <div className="usage-cards" data-testid="usage-cards">
      {r.fiveHour && card('five_hour', '5-hour window', r.fiveHour)}
      {r.weekly && card('weekly', 'Weekly window', r.weekly)}
      {r.perModel.map((m) => card(`model-${m.model}`, `Weekly · ${m.model}`, m))}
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
      <PlanCards snap={snap} now={now} />
      {snap?.reading?.plan && <p className="usage-fine">Plan: {snap.reading.plan}. Numbers come from Claude Code itself; Helm reads no account data.</p>}
    </section>
  );
}
