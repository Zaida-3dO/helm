// The composer's context gauge: how full the chat is against the size it rolls over at. It opens
// the slider that gives this chat a size of its own.

import { useEffect, useState } from 'react';
import type { ChatOps } from '../api/ops.ts';
import { compactCount, rollFill, rollSlider, type RollSize } from '../transcript/rowMeta.ts';
import { AnchoredDialog, Button, toast } from '../ui/index.ts';

/** A dial, open at the bottom: the arc fills from the left and the needle points where it ends. */
function GaugeMark({ fill }: { fill: number }) {
  const arc = { cx: 8, cy: 8, r: 6.25, pathLength: 100, transform: 'rotate(135 8 8)' };
  return (
    <svg className="ui-icon context-gauge-mark" width={16} height={16} viewBox="0 0 16 16" aria-hidden="true">
      <circle {...arc} strokeDasharray="75 100" className="track" />
      {fill > 0 && <circle {...arc} strokeDasharray={`${fill * 75} 100`} />}
      <path d="M8 8h3" transform={`rotate(${135 + fill * 270} 8 8)`} />
    </svg>
  );
}

const rollsAt = (tokens: number | null) => (tokens === null ? 'Never rolls over by itself' : `Rolls over at ${compactCount(tokens)}`);

export interface ContextGaugeProps {
  chatId: string;
  ops: ChatOps;
  /** What the chat holds now; null before its first reply. */
  tokens: number | null;
  size: RollSize;
}

export function ContextGauge({ chatId, ops, tokens, size }: ContextGaugeProps) {
  const [anchor, setAnchor] = useState<DOMRect | null>(null);
  // The slider's place from the first drag until the chat's size has followed it.
  const [dragged, setDragged] = useState<number | null>(null);
  useEffect(() => setDragged(null), [size.at, size.own]);
  const fill = rollFill(tokens, size);
  const holds = `Holds ${compactCount(tokens ?? 0)} now`;
  const save = (next: number | null) => {
    void ops.setRollover(chatId, next).catch((e: unknown) => {
      setDragged(null);
      toast.show({ kind: 'error', text: String((e as Error).message ?? e) });
    });
  };
  const slider = rollSlider(size);
  const at = dragged === null ? size.at : slider.tokens(dragged);
  const letGo = () => {
    if (dragged !== null && at !== size.own) save(at);
  };
  return (
    <>
      <Button
        variant="icon"
        className="context-gauge"
        label="Context"
        title={`${holds}. ${rollsAt(size.at)}.`}
        data-testid="context-gauge"
        data-level={fill >= 1 ? 'over' : fill >= 0.8 ? 'near' : undefined}
        aria-haspopup="dialog"
        aria-expanded={anchor !== null}
        onClick={(e) => setAnchor(e.currentTarget.getBoundingClientRect())}
      >
        <GaugeMark fill={fill} />
      </Button>
      {anchor && (
        <AnchoredDialog title={rollsAt(at)} anchor={anchor} onClose={() => setAnchor(null)} testId="roll-size">
          <div className="roll-size">
            {slider.to > slider.from && (
              <div className="roll-size-range">
                <span>{compactCount(size.min)}</span>
                <input
                  type="range"
                  aria-label="Roll over at"
                  aria-valuetext={rollsAt(at)}
                  data-testid="roll-size-slider"
                  min={slider.from}
                  max={slider.to}
                  step={slider.step}
                  value={dragged ?? size.at ?? slider.to}
                  onChange={(e) => setDragged(Number(e.target.value))}
                  onPointerUp={letGo}
                  onKeyUp={letGo}
                  onBlur={letGo}
                />
                <span>{compactCount(size.max)}</span>
              </div>
            )}
            <div className="roll-size-foot">
              <span>{at !== null && (tokens ?? 0) >= at ? `${holds}: rolls over when its next turn ends` : holds}</span>
              {size.own !== null && (
                <Button variant="secondary" data-testid="roll-size-usual" onClick={() => save(null)}>
                  Use the usual size ({size.usual === 0 ? 'never' : compactCount(size.usual)})
                </Button>
              )}
            </div>
          </div>
        </AnchoredDialog>
      )}
    </>
  );
}
