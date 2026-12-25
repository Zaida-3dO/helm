import { Place } from '../panel/Place.tsx';
import { IconImage } from '../ui/icons.tsx';
import { LibraryView } from './LibraryView.tsx';

export function LibraryPlace() {
  return (
    <Place id="library" icon={<IconImage size={15} />} bare>
      <LibraryView />
    </Place>
  );
}
