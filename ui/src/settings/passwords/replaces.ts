// Whether saving a shared login would replace a saved password, for a site the person typed on the
// card. The host decides the same for a site the page named.

/** A typed address as the name a saved login goes by. */
function siteName(typed: string): string {
  return typed
    .trim()
    .toLowerCase()
    .replace(/^https?:\/\//, '')
    .replace(/[/?#].*$/, '')
    .replace(/^www\.(?=.+\.)/, '');
}

export function replacesSaved(saved: readonly { site: string; username: string }[], site: string, username: string): boolean {
  const name = siteName(site);
  const who = username.trim().toLowerCase();
  return !!name && saved.some((l) => l.site === name && l.username.toLowerCase() === who);
}
