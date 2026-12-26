// The menu a right-click on a message opens: the items the row-menu slot offers for that row. A
// click a child already handled (the picture menu, say) is left alone, and so is one over selected
// text, where the browser's own menu copies the selection.

import { useState } from 'react';
import type { MouseEvent, ReactNode } from 'react';
import type { MessageRow } from '../api/types.ts';
import { rowMenuItemsFor, type SlotContext } from './slots.ts';
import { ContextMenu, type MenuItem } from '../ui/index.ts';

const OWN_MENU = 'img, button, input, textarea, a[href], [contenteditable="true"]';

export function useRowMenu(row: MessageRow, sctx: SlotContext): { onContextMenu: (e: MouseEvent<HTMLElement>) => void; menu: ReactNode } {
  const [at, setAt] = useState<{ x: number; y: number; items: MenuItem[] } | null>(null);
  const onContextMenu = (e: MouseEvent<HTMLElement>) => {
    if (e.defaultPrevented || (e.target as Element).closest?.(OWN_MENU) || getSelection()?.toString()) return;
    const items = rowMenuItemsFor(row, sctx);
    if (items.length === 0) return;
    e.preventDefault();
    setAt({ x: e.clientX, y: e.clientY, items: items.map((i) => ({ id: i.id, label: i.label, onSelect: () => i.run(row, sctx) })) });
  };
  const menu = at ? <ContextMenu x={at.x} y={at.y} items={at.items} label="Message" testId="row-menu" onClose={() => setAt(null)} /> : null;
  return { onContextMenu, menu };
}
