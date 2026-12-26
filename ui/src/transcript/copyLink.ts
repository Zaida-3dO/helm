// "Copy link" in the menu of every message: the link opens the chat at that message, and an agent
// it is given to can read from there. It names the session that wrote the message, which holds it
// for good; opening it lands in the window the chat lives in now.

import { chatHref } from '../markdown/links.ts';
import { toast } from '../ui/index.ts';
import { registerRowMenuItem } from './slots.ts';

registerRowMenuItem({
  id: 'copy-link',
  label: 'Copy link',
  order: 1,
  appliesTo: () => true,
  run: (row, ctx) => {
    navigator.clipboard.writeText(chatHref(ctx.sessionId, row.id)).then(
      () => toast.show({ kind: 'info', text: 'Link copied', key: 'copy-link' }),
      () => toast.show({ kind: 'error', text: 'The link could not be copied.', key: 'copy-link' }),
    );
  },
});
