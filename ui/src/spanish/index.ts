// Registrations for the Spanish layer: the composer chip, the right-click items of a message and the
// Translate button of the selected-text toolbar. The transcript itself draws a message through
// `SpanishBody`; nothing else here touches it.

import { createElement } from 'react';
import { registerComposerAccessory } from '../composer/slots.ts';
import type { MessageRow } from '../api/types.ts';
import { registerRowMenuItem, registerSelectionAction, type SlotContext } from '../transcript/slots.ts';
import { ComposerChip } from './ComposerChip.tsx';
import { chipModel, ROW_MENU_LABEL, rowMenuIds, type RowMenuId } from './model.ts';
import { inSpanishBody, spanRequest } from './selection.ts';
import { installSelectionCard } from './select-card.ts';
import { showSpanPopover } from './SpanPopover.tsx';
import { currentSpanishStore, type SpanishStore } from './store.ts';
import { toast } from '../ui/index.ts';

registerComposerAccessory({
  id: 'spanish-chip',
  placement: 'toolbar',
  side: 'start',
  render: (ctx) => createElement(ComposerChip, { ctx }),
});

// The selection inside a Spanish message opens the word card by itself.
installSelectionCard();

/** Whether the person has the layer in play for this chat at all (the chip's rule): otherwise no menu item shows. */
function available(store: SpanishStore, chatId: string): boolean {
  return chipModel(store.settings(), store.state(chatId), Date.now()).visible;
}

/** The message rows the layer can put into Spanish: a reply with text, or the reader's own plain message. */
function candidate(row: MessageRow): boolean {
  return (row.role === 'assistant' || row.role === 'user') && row.status === 'complete' && row.text.trim() !== '';
}

function menuIdsFor(row: MessageRow, ctx: SlotContext): RowMenuId[] {
  const store = currentSpanishStore();
  if (!store || ctx.remote || !candidate(row) || !available(store, ctx.chatId)) return [];
  return rowMenuIds(store.state(ctx.chatId), store.rendering(row.id), store.flags(row.id));
}

const RUN: Record<RowMenuId, (store: SpanishStore, row: MessageRow, ctx: SlotContext) => void> = {
  'show-original': (s, row) => s.showOriginal(row.id),
  'show-spanish': (s, row, ctx) => s.showSpanish(row.id, row.chatId, ctx.chatId),
  'translate-again': (s, row, ctx) => s.again(row.id, row.chatId, ctx.chatId),
  'copy-spanish': (s, row) => s.copySpanish(row.id),
  'translate-all': (s, row, ctx) => s.translateAll(row.id, row.chatId, ctx.chatId),
};

(Object.keys(ROW_MENU_LABEL) as RowMenuId[]).forEach((id, i) => {
  registerRowMenuItem({
    id: `es-${id}`,
    label: ROW_MENU_LABEL[id],
    order: 10 + i,
    appliesTo: (row, ctx) => menuIdsFor(row, ctx).includes(id),
    run: (row, ctx) => {
      const store = currentSpanishStore();
      if (store) RUN[id](store, row, ctx);
    },
  });
});

registerSelectionAction({
  id: 'es-translate',
  label: 'Translate',
  // Inside a Spanish message the word card opens by itself when the selection is let go, so the
  // button stays for the English, where it works as now.
  appliesTo: (sel) => {
    const store = currentSpanishStore();
    if (!store || !available(store, sel.chatId)) return false;
    return !inSpanishBody(document.getSelection()?.anchorNode ?? null);
  },
  run: (sel) => {
    const store = currentSpanishStore();
    if (!store) return;
    const s = document.getSelection();
    const req = spanRequest(sel.text, inSpanishBody(s?.anchorNode ?? null));
    if (!req.ok) {
      toast.show({ kind: 'error', text: req.error });
      return;
    }
    const box = s && s.rangeCount > 0 ? s.getRangeAt(0).getBoundingClientRect() : null;
    store.noteSpan(sel.rowIds, req.text);
    showSpanPopover(store, { text: req.text, to: req.to, chatId: sel.chatId, rect: { left: box?.left ?? 80, bottom: box?.bottom ?? 80 } });
  },
});
