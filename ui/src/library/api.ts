// Typed wrappers over the Library's window ops and the names of its events and preferences. The
// Library is the household's shared shelf of pictures and files: the phone app sends to it, chats
// file things in it, and every computer keeps a copy of its list. The shapes are written by hand
// (the host's are plain JSON); every op name, argument and answer the UI uses is in this file.

import { ApiError, type Api } from '../api/client.ts';

export type LibraryScope = 'everyone' | 'me';

/** An album as an item names it. `builtin` is `inbox` for "Sent from mobile", null otherwise. */
export interface LibraryAlbumRef {
  id: string;
  name: string;
  builtin: string | null;
}

export interface LibraryOwner {
  personId: string | number;
  name: string;
}

/** Where an item came from: the phone, a computer (its name) or a chat (its title). */
export interface LibrarySource {
  kind: 'phone' | 'pc' | 'chat';
  label: string;
  chatId?: string | null;
}

/** One picture or file in the Library, as the ops answer it. */
export interface LibraryItem {
  id: string;
  /** The cleaned original file name. */
  name: string;
  caption: string;
  albums: LibraryAlbumRef[];
  owner: LibraryOwner;
  /** Owned by this computer's person. */
  mine: boolean;
  scope: LibraryScope;
  mime: string;
  size: number;
  width?: number | null;
  height?: number | null;
  /** When it arrived: an ISO 8601 time (Unix ms is read too). */
  createdAt: string | number;
  source: LibrarySource;
  /** The original is already on this computer. */
  local: boolean;
  /** Claude Code's Read can show the item's readable copy. */
  readable: boolean;
  /** Only on an item whose one album is "Sent from mobile": when it will be removed. */
  expiresAt?: string | number | null;
  /** Whether a small preview picture exists. When absent the UI guesses from the type. */
  preview?: boolean;
}

/** One picture of a cover. */
export interface LibraryCover {
  id: string;
  preview?: boolean;
}

/** How much there is of something, and its newest pictures (three at most). */
export interface LibrarySummary {
  count: number;
  covers: LibraryCover[];
}

/** An album, with how many live items it holds and its newest pictures. */
export interface LibraryAlbum {
  id: string;
  name: string;
  builtin: string | null;
  scope: LibraryScope;
  owner: LibraryOwner;
  mine: boolean;
  count: number;
  /** Not on the answer to a change; the list of albums has them. */
  covers?: LibraryCover[];
}

export interface LibraryAlbums {
  albums: LibraryAlbum[];
  /** Everything in the Library, and what chats filed. */
  all: LibrarySummary;
  chats: LibrarySummary;
}

/** Whether the Library can be reached, and the hub's own numbers. */
export interface LibraryStatus {
  /** A hub is set up on this computer. */
  configured: boolean;
  /** The hub answered the last time it was asked. */
  reachable: boolean;
  /** False when the hub refuses this computer's token for the household's library. */
  peerAccess: boolean;
  seq: number;
  /** Items that arrived since the Library was last opened. */
  unseen: number;
  /** Days an item kept only in "Sent from mobile" stays; 0 keeps it until removed. */
  inboxDays?: number;
  maxItemBytes?: number;
  quotaBytes?: number;
  usedBytes?: number;
}

/** `person`: `me`, `any` or a person's name; none shows Shared items plus this person's own. */
export interface LibraryListArgs {
  album?: string;
  query?: string;
  person?: string;
  kind?: 'image' | 'file';
  source?: LibrarySource['kind'];
  since?: string;
  limit?: number;
  cursor?: string;
}

/** Albums are named by id or name. */
export interface LibraryUpdateArgs {
  ids: string[];
  caption?: string;
  scope?: LibraryScope;
  moveTo?: string;
  copyTo?: string;
  removeFrom?: string;
}

export interface LibraryAlbumUpdateArgs {
  albumId: string;
  name?: string;
  scope?: LibraryScope;
  delete?: boolean;
}

/** A picture's bytes, base64, in the shape the message-image op answers. */
export interface LibraryBytes {
  mime: string;
  bytes: string;
}

export const LIBRARY_EVENTS = {
  /** `{seq}`: the copy of the list changed (a sync page was applied). */
  changed: 'library_changed',
  /** `{text, undoToken}`: something was changed, by the user or a chat; offer Undo. */
  notice: 'library_notice',
  /** `{count, album, ids}`: new items of this computer's people arrived and a notice is wanted. */
  arrived: 'library_arrived',
} as const;

export interface LibraryNoticeEvent {
  text: string;
  undoToken: string;
}

export interface LibraryArrivedEvent {
  count: number;
  /** The album's name, for the notice. */
  album: string;
  ids: string[];
}

/** The Library's preferences, saved through the generic preference ops. */
export const LIBRARY_PREFS = {
  /** `off` | `notify` | `chat`: what happens when new items arrive. */
  onArrival: 'libraryOnArrival',
  /** The chat the `chat` arrival note goes to; empty starts a new chat. */
  arrivalChat: 'libraryArrivalChat',
  /** Fetch new arrivals of 25 MB or less to this computer at once. */
  prefetch: 'libraryPrefetch',
} as const;

export type ArrivalAction = 'off' | 'notify' | 'chat';

/** The host has no Library here (an older host, or a build without it): the view says so plainly. */
export function libraryUnavailable(e: unknown): boolean {
  return e instanceof ApiError && (e.code === 'refused' || e.code === 'unknown_op');
}

export function libraryOps(api: Api) {
  return {
    status: () => api<LibraryStatus>('library_status', {}),
    list: (args: LibraryListArgs) => api<{ items: LibraryItem[]; cursor?: string | null }>('library_list', args),
    albums: (person?: string) => api<LibraryAlbums>('library_albums', person ? { person } : {}),
    item: (id: string) => api<{ item: LibraryItem }>('library_item', { id }),
    /** The Library was looked at: the tile's count starts again from nothing. */
    seen: () => api<Record<string, never>>('library_seen', {}),
    preview: (id: string) => api<LibraryBytes>('library_preview', { id }),
    /** The picture to view: the readable copy or the original, up to 25 MB. */
    image: (id: string) => api<LibraryBytes>('library_image', { id }),
    /** Fetches the original if needed, then shows it selected in File Explorer. */
    reveal: (id: string) => api<Record<string, never>>('library_reveal', { id }),
    /** Fetches the original if needed, then opens it in its default app (refused for programs). */
    open: (id: string) => api<Record<string, never>>('library_open', { id }),
    /** The system's own file picker; empty when it was cancelled. */
    pickFiles: () => api<{ paths: string[] }>('files_pick', { title: 'Add to the Library' }),
    /** Uploads files of this computer, into an album (by id or name) when one is given. */
    add: (paths: string[], album?: string) => api<{ items: { id?: string }[] }>('library_add', { paths, ...(album ? { album } : {}) }),
    update: (args: LibraryUpdateArgs) => api<{ items: LibraryItem[]; undoToken: string }>('library_update', args),
    remove: (ids: string[]) => api<{ deleted: number; undoToken: string }>('library_delete', { ids }),
    undo: (token: string) => api<Record<string, never>>('library_undo', { token }),
    albumCreate: (name: string, scope?: LibraryScope) =>
      api<{ album: LibraryAlbum; undoToken: string }>('library_album_create', { name, ...(scope ? { scope } : {}) }),
    albumUpdate: (args: LibraryAlbumUpdateArgs) => api<{ album: LibraryAlbum; undoToken: string }>('library_album_update', args),
    /** Puts the items in the chat's message box as file references; the user writes and sends. */
    sendToChat: (ids: string[], chatId: string) => api<{ attached: number }>('library_send_to_chat', { ids, chatId }),
  };
}

export type LibraryOps = ReturnType<typeof libraryOps>;
