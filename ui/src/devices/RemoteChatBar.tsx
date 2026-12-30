// The strip at the top of a chat that runs on another device: why it cannot be changed from here.
// Mounted by ChatView for a chat whose home PC is not this PC; this PC is the seat the person is
// typing at. A chat that can be changed has no strip (the pill in the top bar says where it runs).

import type { RemoteChatState } from './state.ts';
import './remote.css';

export function RemoteChatBar({ state }: { state: RemoteChatState }) {
  if (!state.text) return null;
  return (
    <div className="remote-bar" data-testid="remote-chat-bar" data-state={state.state} data-tone={state.tone}>
      <span className="remote-bar-state" data-testid="remote-chat-state" title={state.text}>
        {state.text}
      </span>
    </div>
  );
}
