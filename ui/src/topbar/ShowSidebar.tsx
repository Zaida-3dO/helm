import { useSyncExternalStore } from 'react';
import { sidebarLayout } from '../shell/layout.ts';
import { Button, useHint } from '../ui/index.ts';
import { IconPanelLeft } from '../ui/icons.tsx';

/** While the sidebar is hidden, whatever is the window's top bar starts with this button. */
export function ShowSidebar() {
  const hint = useHint('Show sidebar', 'sidebar.toggle');
  const visible = useSyncExternalStore(sidebarLayout.subscribe, () => sidebarLayout.get().visible);
  if (visible) return null;
  return (
    <Button variant="icon" label={hint} data-testid="show-sidebar" onClick={() => sidebarLayout.setVisible(true)}>
      <IconPanelLeft size={16} />
    </Button>
  );
}
