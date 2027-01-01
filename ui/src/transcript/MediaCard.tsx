// A run of clips and pictures the agent asked for on a paid service (app_make_media). The card shows
// what each one is and costs, waits for the yes (given on the approval card, not here), says how far
// each has got while they are made, and then plays the clips and shows the pictures. Everything is
// read from the host by the run's id, again each time it says `paid`.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { paidOps, type PaidRun, type PaidRunItem } from '../api/paid.ts';
import { panelOps } from '../api/panel.ts';
import { useNowTick } from '../composer/useNowTick.ts';
import { loadLocalImage } from '../markdown/localImages.ts';
import { useShell } from '../shell/context.ts';
import { Button, toast } from '../ui/index.ts';
import { IconExternalLink, IconFolder } from '../ui/icons.tsx';
import { WheelMark } from '../ui/status/WheelMark.tsx';
import { usdText } from '../usage/model.ts';
import { mediaFacts, mediaStep, mediaSummary } from './cards.ts';
import { ImageViewer } from './ImageViewer.tsx';
import { formatElapsed } from './workBlocks.ts';
import './cards.css';

const words = (e: unknown) => String((e as { message?: unknown })?.message ?? e);

/** The run as the host has it now; null once it cannot be read, undefined until the first answer. */
function useRun(chatId: string, runId: string): [PaidRun | null | undefined, (r: PaidRun) => void] {
  const { api, bus } = useShell();
  const [run, setRun] = useState<PaidRun | null | undefined>(undefined);
  useEffect(() => {
    let live = true;
    // Two events close together can be answered out of order: only the last question counts.
    let asked = 0;
    const read = () => {
      const mine = ++asked;
      paidOps(api)
        .run(chatId, runId)
        .then((r) => live && mine === asked && setRun(r))
        .catch(() => live && mine === asked && setRun((was) => was ?? null));
    };
    setRun(undefined);
    read();
    const off = bus.on('paid', (e) => {
      if (!e.chatId || e.chatId === chatId) read();
    });
    return () => {
      live = false;
      off();
    };
  }, [api, bus, chatId, runId]);
  return [run, setRun];
}

export function MediaCard({ chatId, runId, device }: { chatId: string; runId: string; device?: string }) {
  const { api } = useShell();
  const [run, setRun] = useRun(chatId, runId);
  const [stopping, setStopping] = useState(false);
  const making = run?.state === 'making';
  const now = useNowTick(making, 1000);
  if (run === undefined) return <div className="gallery-card gallery-card-wait" data-testid="media-card" data-state="loading" aria-busy="true" />;
  if (run === null) {
    return (
      <div className="gallery-card gallery-card-failed muted" data-testid="media-card" data-state="failed">
        {device ? `Made on ${device}. Open this chat there to see it.` : 'These clips and pictures are no longer available.'}
      </div>
    );
  }
  const stop = () => {
    setStopping(true);
    paidOps(api)
      .stopRun(chatId, runId)
      .then(setRun)
      .catch((e: unknown) => toast.show({ kind: 'error', text: words(e) }))
      .finally(() => setStopping(false));
  };
  const { line, price } = mediaSummary(run);
  // Nothing exists yet, or ever will: the plan as a list, without empty frames.
  const plan = run.state === 'waiting' || run.state === 'declined';
  return (
    <div className="gallery-card media-card" data-testid="media-card" data-state={run.state} data-run={run.runId}>
      <div className="gc-head">
        <span className="gc-title">{run.title}</span>
        {price !== null && (
          <span className="gc-count" data-testid="media-price">
            about {usdText(price)}
          </span>
        )}
      </div>
      {(line || making) && (
        <div className="media-line muted">
          <span role="status" data-testid="media-line">
            {line}
          </span>
          {making && (
            <Button small danger busy={stopping} data-testid="media-stop" title="What is already being made may still be charged" onClick={stop}>
              Stop
            </Button>
          )}
        </div>
      )}
      <div className={plan ? 'media-plan' : 'media-grid'} data-single={run.items.length === 1 || undefined}>
        {run.items.map((i) => (
          <div key={i.index} className="media-item" data-testid="media-item" data-state={i.state} data-kind={i.kind}>
            {!plan && <Stage chatId={chatId} item={i} now={now} />}
            <div className="media-about">
              <span className="media-facts">{mediaFacts(i)}</span>
              {run.items.length > 1 && i.state !== 'failed' && <span className="media-price muted">{usdText(i.priceUsd)}</span>}
              {i.state === 'ready' && i.path && !device && <FileButtons path={i.path} />}
            </div>
            {i.prompt && (
              <div className="media-prompt muted" title={i.prompt}>
                {i.prompt}
              </div>
            )}
          </div>
        ))}
      </div>
    </div>
  );
}

/** The frame an item shows in: how far it has got, why it failed, or the clip or picture itself. */
function Stage({ chatId, item, now }: { chatId: string; item: PaidRunItem; now: number }) {
  if (item.state === 'ready' && item.path) {
    return item.kind === 'video' ? <Clip chatId={chatId} path={item.path} name={item.prompt || item.modelName} /> : <Picture path={item.path} name={item.prompt || item.modelName} />;
  }
  if (item.state === 'failed') {
    return (
      <div className="media-stage media-stage-note" role="note" data-testid="media-error">
        <span>{item.error || 'It could not be made.'}</span>
      </div>
    );
  }
  const busy = item.state === 'uploading' || item.state === 'submitting' || item.state === 'queued' || item.state === 'making';
  return (
    <div className="media-stage media-stage-note muted" data-testid="media-step">
      {busy && <WheelMark size={28} state="working" simple />}
      <span>{mediaStep(item.state, item.startedAt ? formatElapsed(Math.max(0, now - item.startedAt)) : null)}</span>
    </div>
  );
}

/** A finished clip, played from the short-lived address the host serves the file at. */
function Clip({ chatId, path, name }: { chatId: string; path: string; name: string }) {
  const { api } = useShell();
  const [url, setUrl] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  // The address can lapse while the card stays on screen: one that stops working is asked for once more.
  const [again, setAgain] = useState(false);
  useEffect(() => {
    let live = true;
    panelOps(api)
      .fileRead(path, chatId)
      .then((v) => live && (v.url ? setUrl(v.url) : setFailed(true)))
      .catch(() => live && setFailed(true));
    return () => {
      live = false;
    };
  }, [api, chatId, path, again]);
  if (failed) return <div className="media-stage media-stage-note muted">This clip could not be played here.</div>;
  return (
    <div className="media-stage">
      {url && <video src={url} controls preload="metadata" aria-label={name} data-testid="media-video" onError={() => (again ? setFailed(true) : setAgain(true))} />}
    </div>
  );
}

/** A finished picture; a click opens it full size. */
function Picture({ path, name }: { path: string; name: string }) {
  const [url, setUrl] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  const [viewing, setViewing] = useState(false);
  const images = useMemo(() => [{ key: path, name }], [path, name]);
  useEffect(() => {
    let live = true;
    loadLocalImage(path)
      .then((u) => live && setUrl(u))
      .catch(() => live && setFailed(true));
    return () => {
      live = false;
    };
  }, [path]);
  if (failed) return <div className="media-stage media-stage-note muted">This picture could not be shown here.</div>;
  return (
    <div className="media-stage">
      {url && (
        <button type="button" className="gc-open" aria-label={`Open ${name} full size`} title="Open full size" data-testid="media-picture" onClick={() => setViewing(true)}>
          <img src={url} alt={name} draggable={false} />
        </button>
      )}
      {viewing && <ImageViewer images={images} index={0} onIndex={() => undefined} onClose={() => setViewing(false)} src={url} />}
    </div>
  );
}

/** The finished file on this PC: open it, or show where it is. */
function FileButtons({ path }: { path: string }) {
  const { api } = useShell();
  const run = useCallback((what: Promise<null>) => void what.catch((e: unknown) => toast.show({ kind: 'error', text: words(e) })), []);
  return (
    <span className="media-file">
      <Button variant="icon" label="Open in its own app" data-testid="media-open" onClick={() => run(panelOps(api).openDefault(path))}>
        <IconExternalLink size={14} />
      </Button>
      <Button variant="icon" label="Show in its folder" data-testid="media-reveal" onClick={() => run(panelOps(api).reveal(path))}>
        <IconFolder size={14} />
      </Button>
    </span>
  );
}
