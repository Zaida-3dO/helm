import { Place } from '../panel/Place.tsx';
import { SchedulesPane } from '../settings/schedules/SchedulesPane.tsx';
import { IconClock } from '../ui/icons.tsx';

export function SchedulesPlace() {
  return (
    <Place id="schedules" icon={<IconClock size={15} />}>
      <SchedulesPane />
    </Place>
  );
}
