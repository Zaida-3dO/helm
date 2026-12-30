// Whether a failed turn's message means Claude's own sign-in has expired or is missing, so the
// row can offer to sign in again. Pure, so the list of texts is tested as a table.

/** Lower-case fragments that, on their own, mean the sign-in is the problem. */
const SIGN_IN_TEXTS = [
  'failed to authenticate',
  'oauth session expired',
  'oauth token has expired',
  'oauth access token has expired',
  'not logged in',
  'please run /login',
  'authentication_error',
  'authentication_failed',
];

/** What a failed row shows for a lapsed sign-in. The same failure reaches the chat as an error
 * line, a retry line, an interruption mark and the banner over the message box: one notice is
 * enough. `banner` = the banner is saying it, so the rows after the person's last message
 * (`after`) say nothing; `offer` = the latest failure, which carries the one card. */
export function signInRow(row: { id: number; status: string; details?: { errorMessage?: string | null } | null }, ctx: { canSignIn?: boolean; signInBannerAfter?: number; latestAssistantId: number | null }): 'banner' | 'offer' | null {
  if (ctx.canSignIn === false || row.status !== 'error' || !isSignInError(row.details?.errorMessage)) return null;
  if (ctx.signInBannerAfter !== undefined && row.id > ctx.signInBannerAfter) return 'banner';
  return row.id === ctx.latestAssistantId ? 'offer' : null;
}

export function isSignInError(text: string | null | undefined): boolean {
  if (!text) return false;
  const t = text.toLowerCase();
  if (SIGN_IN_TEXTS.some((s) => t.includes(s))) return true;
  return t.includes('invalid api key') && t.includes('/login');
}
