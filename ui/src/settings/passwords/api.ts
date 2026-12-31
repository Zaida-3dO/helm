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

/** A login shared as a link, held until its card is answered. */
export interface LoginCard {
  id: string;
  chatId: string;
  /**
   * `waiting` to be read, `ready` to save, `gone` (the page gave no login), `empty` (no password) or
   * `stuck` (the PC that runs its chat will not take it).
   */
  stage: 'waiting' | 'ready' | 'gone' | 'empty' | 'stuck';
  /** Why a `stuck` link stays here. */
  why?: string;
  site: string;
  username: string;
  /** Saving replaces a password already saved for this site and user name. */
  replaces: boolean;
}

export function loginOps(api: Api) {
  return {
    list: () => api<{ logins: SavedLogin[] }>('logins_list', {}),
    save: (site: string, username: string, password: string) =>
      api<{ login: SavedLogin; note: string | null }>('logins_save', { site, username, password }),
    setEnabled: (id: string, enabled: boolean) => api<Record<string, never>>('logins_set_enabled', { id, enabled }),
    remove: (id: string) => api<Record<string, never>>('logins_delete', { id }),
    undo: (id: string) => api<Record<string, never>>('logins_undo', { id }),
    /** Hand caught share links to the host, which seals them. */
    keepLinks: (chatId: string, links: string[]) => api<{ kept: number }>('login_link_keep', { chatId, links }),
    /** Give the links kept for `from` (a draft id, or `draft:` for every draft) to the chat `to`. */
    moveLinks: (from: string, to: string) => api<{ kept: number }>('login_link_keep', { chatId: to, links: [], from }),
    cards: () => api<{ cards: LoginCard[] }>('login_cards', {}),
    openImport: (id: string) => api<Record<string, never>>('login_import_open', { id }),
    saveCard: (id: string, site: string, username: string) => api<{ note: string | null }>('login_card_save', { id, site, username }),
    refuseCard: (id: string) => api<Record<string, never>>('login_card_refuse', { id }),
  };
}
