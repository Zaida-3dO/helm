// The picker for the PC a chat runs on, as a pill: the new-chat page and the top bar show the same
// one. Drawn only when there is another PC. A PC that cannot take a chat now is greyed and says why.
// Without `onChange` it only says which PC it is.

import { Picker } from '../ui/index.ts';
import { IconMonitor } from '../ui/icons.tsx';
import type { DevicesList } from './api.ts';
import { menuOrder, otherDevices, stateText } from './model.ts';
import { deviceState } from './state.ts';
import './pc-pill.css';

export function PcPicker({
  list,
  value,
  onChange,
  heading,
  anyPc,
  title,
  className,
  testId,
}: {
  list: DevicesList | null;
  /** The uid of the PC shown; this PC's own when the chat runs here. */
  value: string;
  /** Called with a PC other than the one shown. */
  onChange?: (uid: string) => void;
  heading?: string;
  /** Offer a PC that is off too (a choice for later, not for a chat now). */
  anyPc?: boolean;
  title?: string;
  className?: string;
  testId: string;
}) {
  if (!list || otherDevices(list).length === 0) return null;
  const now = Date.now();
  const name = list.devices.find((d) => d.uid === value)?.name ?? 'Another PC';
  const cls = `pc-pill${className ? ` ${className}` : ''}`;
  const display = (
    <>
      <IconMonitor size={13} />
      <span className="pc-pill-name">{name}</span>
    </>
  );
  if (!onChange) {
    return (
      <span className={cls} data-static="true" data-testid={testId} role="img" aria-label={`Runs on ${name}`} title={title ?? `Runs on ${name}`}>
        {display}
      </span>
    );
  }
  return (
    <Picker
      className={cls}
      value={value}
      options={menuOrder(list).map((d) => {
        const takes = anyPc || d.isSelf || deviceState(d) === 'live';
        return { value: d.uid, title: d.name, text: d.name, subtitle: stateText(d, now) ?? undefined, disabled: !takes && d.uid !== value };
      })}
      onChange={(uid) => uid !== value && onChange(uid)}
      label={`Runs on ${name}`}
      title={title ?? `Runs on ${name}`}
      heading={heading}
      display={display}
      testId={testId}
    />
  );
}
