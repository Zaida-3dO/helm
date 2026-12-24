// The padlock beside the model picker's Local heading while the graphics card is reserved. Its
// tooltip says why, who holds the card and until when; a click offers to turn local models back on
// where they are unloaded.

import { IconLock } from '../ui/icons.tsx';
import { Tooltip } from '../ui/index.ts';
import type { PadlockView } from './model.ts';
import './gpu.css';

export function GpuPadlock({ view, onTurnOn }: { view: PadlockView; onTurnOn: () => void }) {
  const label = `GPU reserved. ${view.lines.join(' ')}`;
  const tip = (
    <span className="gpu-padlock-tip" data-testid="gpu-padlock-tip">
      <strong>GPU reserved</strong>
      {view.lines.map((l) => (
        <span key={l}>{l}</span>
      ))}
      {view.canTurnOn && <span>Click to turn them back on.</span>}
    </span>
  );
  return (
    <Tooltip text={tip} delayMs={150}>
      {view.canTurnOn ? (
        <button
          type="button"
          className="gpu-padlock"
          data-testid="gpu-padlock"
          aria-label={`${label} Turn local models back on`}
          // The search box keeps the focus, so the keys still move through the list.
          onMouseDown={(e) => e.preventDefault()}
          onClick={onTurnOn}
        >
          <IconLock size={12} />
        </button>
      ) : (
        <span className="gpu-padlock" data-testid="gpu-padlock">
          <IconLock size={12} label={label} />
        </span>
      )}
    </Tooltip>
  );
}
