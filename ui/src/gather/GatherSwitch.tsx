// The composer toolbar's Gather only switch: icon-only, like the fast-mode bolt. On means the
// chat only collects what the user sends and lists it back; Helm sends no go-ahead when a turn
// ends asking. It is hidden for a chat that runs on another device (the answer there belongs to
// that PC), on the new-chat draft (no chat exists yet to switch), and while the op is absent or
// has not answered. A host refusal shows as a toast.

import { useEffect, useSyncExternalStore } from 'react';
import { useDevices } from '../devices/hooks.ts';
import { remoteHostOf } from '../devices/state.ts';
import { gatherHiddenFor, type AccessoryContext } from '../composer/slots.ts';
import { DRAFT_PREFIX } from '../newchat/controller.ts';
import { useShell } from '../shell/context.ts';
import { Button } from '../ui/controls.tsx';
import { IconHand } from '../ui/icons.tsx';
import { toast } from '../ui/index.ts';
import { gatherStoreFor } from './store.ts';

const TIP = 'Gather only: the agent collects your requests and only lists them. Turn off to actually execute.';

export function GatherSwitch({ ctx }: { ctx: AccessoryContext }) {
  const shell = useShell();
  const { snap } = useDevices(shell.api, shell.bus);
  const store = gatherStoreFor(shell.api, shell.bus);
  const chatId = ctx.chat.id;
  useEffect(() => store.ensure(chatId), [store, chatId]);
  useSyncExternalStore(store.subscribe, () => store.version);
  const view = store.view(chatId);
  // A picture chat has no agent to collect requests for, and its messages are picture prompts.
  if (gatherHiddenFor(ctx) || !view || chatId.startsWith(DRAFT_PREFIX) || remoteHostOf(ctx.chat, snap.list, snap.selfUid)) return null;
  const title =
    view.on && view.setBy === 'agent'
      ? `${TIP} The agent switched it on.`
      : TIP;
  const toggle = () => {
    void store.set(chatId, !view.on).then((v) => {
      if (v === undefined) toast.show({ kind: 'error', text: store.error(chatId) ?? 'Gather only could not be switched.' });
    });
  };
  return (
    <Button
      variant="icon"
      className="composer-gather"
      label="Gather only"
      data-testid="composer-gather"
      pressed={view.on}
      data-set-by={view.setBy ?? ''}
      title={title}
      onClick={toggle}
    >
      <IconHand size={16} />
    </Button>
  );
}
