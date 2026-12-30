// The offer under a failed turn whose cause is an expired Claude sign-in: one button that runs the
// unmodified `claude setup-token` (when chats sign in with a saved token) or `claude auth login` in
// the terminal dock, where the user finishes it themselves.

import { useState } from 'react';
import { terminalOps } from '../api/terminal.ts';
import { useShell } from '../shell/context.ts';
import { useClaudeToken } from '../settings/runtime/useClaudeToken.ts';
import { adoptSession } from '../terminal/adopt.ts';
import { Button, toast } from '../ui/index.ts';
import './signin.css';

/** `message` replaces the default words when the cause is not an expired sign-in (a token refresh
 * that kept failing, say); a chat that signs in with a saved token never refreshes one, so the
 * saved token's own words stand there whatever the row said. `login` asks for the normal sign-in even when chats have a saved token
 * (the usage meter reads usage through the normal one). */
export function SignInAgain({ message, login, device }: { message?: string; login?: boolean; device?: string }) {
  const shell = useShell();
  const [busy, setBusy] = useState(false);
  const saved = useClaudeToken()?.saved === true;
  const token = saved && !login;
  const start = () => {
    setBusy(true);
    terminalOps(shell.api)
      .claudeSignIn(100, 24, token)
      .then(adoptSession)
      .catch((e: unknown) => toast.show({ kind: 'error', text: e instanceof Error ? e.message : String(e) }))
      .finally(() => setBusy(false));
  };
  // The chat runs on another PC: the sign-in is that PC's, and a button here would sign in this one.
  if (device) {
    return (
      <div className="signin-offer" data-testid="error-signin-offer">
        <span className="signin-offer-title">Claude is signed out on {device}.</span>
        <span className="muted">Sign in on {device}, then send your message again.</span>
      </div>
    );
  }
  // A question card with one button: the ask card's look, not a line of red text in the chat.
  const title = token ? 'The saved Claude token was refused.' : (message ?? "Claude's sign-in has expired.");
  const detail = token
    ? 'Sign in again to make a new one, then send your message again.'
    : message
      ? undefined
      : 'Sign in again, then send your message again.';
  return (
    <div className="signin-offer" data-testid="error-signin-offer">
      <span className="signin-offer-title">{title}</span>
      {detail && <span className="muted">{detail}</span>}
      <Button variant="primary" busy={busy} onClick={start} data-testid="error-signin">
        Sign in again
      </Button>
    </div>
  );
}
