// The saved-logins ops (host/crates/logins) that Settings → Passwords uses. A password only goes
// in: no op returns one.

import type { Api } from '../../api/client.ts';

export interface SavedLogin {
  id: string;
  label: string;
  site: string;
  username: string;
  enabled: boolean;
  /** Why chats may not use it: the site refused the password, or two sign-ins failed. */
  paused: 'wrong_password' | 'failed' | null;
  lastUsed: number | null;
}

export function loginOps(api: Api) {
  return {
    list: () => api<{ logins: SavedLogin[] }>('logins_list', {}),
    save: (site: string, username: string, password: string) =>
      api<{ login: SavedLogin; note: string | null }>('logins_save', { site, username, password }),
    setEnabled: (id: string, enabled: boolean) => api<Record<string, never>>('logins_set_enabled', { id, enabled }),
    remove: (id: string) => api<Record<string, never>>('logins_delete', { id }),
    undo: (id: string) => api<Record<string, never>>('logins_undo', { id }),
  };
}
