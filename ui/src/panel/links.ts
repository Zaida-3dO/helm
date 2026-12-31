// The link gate: `handleLink` is the only place a click on a link turns into an action.
//
// It re-validates every target from scratch, whatever `classifyHref` decided when the Markdown was
// rendered, because a target can also arrive from data attributes, another component or a
// restored tab. Network shares and device paths are refused from the string alone (opening one on
// Windows offers the user's NTLM credentials to that server); so is the drive-relative "C:x" form
// that "C:javascript:..." hides behind. Only http, https and mailto ever leave the app, and only
// through the host's `open_external` op. Helm's own `helm://` links (chats, files, pages, panel
// views) are read again here by the same strict parser, and never leave the app.

import type { LinkTarget } from '../markdown/links.ts';
import { driveForm, isRemoteOrDevicePath } from '../markdown/paths.ts';
import { splitPathSuffix } from '../markdown/pathrefs.ts';
import { parseChatLink, parseHelmLink, type PanelView } from '../markdown/links.ts';

export const MAX_LINK_BYTES = 8 * 1024;

// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f]/;

export type GateResult =
  | { action: 'external'; url: string }
  | { action: 'file'; path: string; line?: number; endLine?: number; column?: number }
  /** A path written in a reply that the host must resolve (`~`, chat-relative, Git Bash `/c/`).
   *  `folders` are the absolute paths named in the same message: the host looks near them for a
   *  relative path the chat's folder does not hold. */
  | { action: 'path'; path: string; line?: number; endLine?: number; column?: number; folders?: string[] }
  | { action: 'vault'; note: string; heading?: string; block?: string; vault?: string }
  | { action: 'anchor'; heading?: string; block?: string }
  /** A chat link from a reply or a tool result: opens that chat. */
  | { action: 'chat'; chatId: string; messageId?: number }
  /** A pinned page, by its pin id: opens on this PC, or on the PC the chat runs on. */
  | { action: 'page'; pageId: string }
  /** A view of the side panel for the chat. */
  | { action: 'panel'; view: PanelView }
  /** A page of Settings, by its id. */
  | { action: 'settings'; pane: string }
  | { action: 'refuse'; reason: string };

export const REFUSED = {
  share: 'Links to network shares and device paths are blocked.',
  scheme: 'This link uses a kind of address Helm does not open.',
  relative: 'Relative file links open only from inside a document.',
  driveRelative: 'This link is not a complete file path, so it was not opened.',
  malformed: 'This link is malformed, so it was not opened.',
  empty: 'This link does not point anywhere.',
} as const;

const refuse = (reason: string): GateResult => ({ action: 'refuse', reason });

function decodeStrict(s: string): string | null {
  try {
    return decodeURIComponent(s);
  } catch {
    return null;
  }
}

/** `path:line[:col]`, read before percent-decoding so an encoded colon stays part of the name. */
function splitLine(raw: string): { path: string; line?: number; column?: number } {
  const m = /:(\d+)(?::(\d+))?$/.exec(raw);
  if (!m) return { path: raw };
  const path = raw.slice(0, m.index);
  // "C:" alone is a drive, not a path with a line.
  if (path.length <= 2) return { path: raw };
  const line = Number(m[1]);
  const column = m[2] === undefined ? undefined : Number(m[2]);
  if (!(line >= 1) || (column !== undefined && !(column >= 1))) return { path: raw };
  return column === undefined ? { path, line } : { path, line, column };
}

/** A local `file:` URL to a path, or a refusal reason. */
function fileUrlPath(href: string): { path: string; line?: number; column?: number } | string {
  if (/[?#]/.test(href) || href.includes('\\')) return REFUSED.malformed;
  let rest = href.slice(5);
  if (rest.startsWith('//')) {
    const after = rest.slice(2);
    const slash = after.indexOf('/');
    const authority = slash < 0 ? after : after.slice(0, slash);
    const tail = slash < 0 ? '' : after.slice(slash);
    // `file://C:/x` is a common misspelling of `file:///C:/x`: a lone drive letter is not a host.
    if (/^[a-z]:$/i.test(authority)) rest = `/${authority}${tail}`;
    else if (authority !== '' && authority.toLowerCase() !== 'localhost') return REFUSED.share;
    else rest = tail;
  }
  if (rest.startsWith('//')) return REFUSED.share;
  const { path: encoded, line, column } = splitLine(rest);
  const decoded = decodeStrict(encoded);
  if (decoded === null || CONTROL.test(decoded)) return REFUSED.malformed;
  // file:///C:/x → C:/x
  const path = /^\/[a-z]:[\\/]/i.test(decoded) ? decoded.slice(1) : decoded;
  if (isRemoteOrDevicePath(path)) return REFUSED.share;
  if (driveForm(path) !== 'absolute') return REFUSED.relative;
  const out: { path: string; line?: number; column?: number } = { path };
  if (line !== undefined) out.line = line;
  if (column !== undefined) out.column = column;
  return out;
}

/** The most folders one written path may carry: the same cap the host puts on a lookup. */
const MAX_FOLDERS = 8;

/** The folders a target carries, each checked like a path of its own: no control characters, not
 *  a share or device path, not drive-relative, within the link size, at most {@link MAX_FOLDERS}.
 *  Undefined when nothing sane survives. */
function gateFolders(folders: unknown): string[] | undefined {
  if (!Array.isArray(folders)) return undefined;
  const kept = folders
    .filter(
      (f) =>
        typeof f === 'string' &&
        f.length > 0 &&
        !CONTROL.test(f) &&
        new TextEncoder().encode(f).length <= MAX_LINK_BYTES &&
        !isRemoteOrDevicePath(f) &&
        driveForm(f) !== 'relative',
    )
    .slice(0, MAX_FOLDERS);
  return kept.length ? kept : undefined;
}

/**
 * Decides what a link may do. Pure: no host call and no filesystem access, so every branch is
 * tested.
 */
export function gateTarget(target: unknown): GateResult {
  if (!target || typeof target !== 'object') return refuse(REFUSED.empty);
  const t = target as Partial<LinkTarget>;

  if (t.kind === 'url') {
    const href = typeof t.href === 'string' ? t.href.trim() : '';
    if (!href) return refuse(REFUSED.empty);
    if (CONTROL.test(href) || new TextEncoder().encode(href).length > MAX_LINK_BYTES) return refuse(REFUSED.malformed);
    if (isRemoteOrDevicePath(href)) return refuse(REFUSED.share);
    const drive = driveForm(href);
    if (drive === 'relative') return refuse(REFUSED.driveRelative);
    if (drive === 'absolute') {
      if (href.includes('?') || href.includes('#')) return refuse(REFUSED.malformed);
      return { action: 'file', ...splitLine(href) };
    }
    const scheme = /^([a-z][a-z0-9+.-]*):/i.exec(href)?.[1]?.toLowerCase();
    if (scheme === 'http' || scheme === 'https') {
      let url: URL;
      try {
        url = new URL(href);
      } catch {
        return refuse(REFUSED.malformed);
      }
      if (url.username || url.password) return refuse(REFUSED.malformed);
      return { action: 'external', url: url.href };
    }
    if (scheme === 'mailto') return { action: 'external', url: href };
    if (scheme === 'file') {
      const r = fileUrlPath(href);
      return typeof r === 'string' ? refuse(r) : { action: 'file', ...r };
    }
    if (scheme) return refuse(REFUSED.scheme);
    // A relative link to a file (`[report](data/report.txt)`) is a written path like any other.
    if (/^[\\/]/.test(href) || href.includes('?')) return refuse(REFUSED.relative);
    const { path: written, line, endLine } = splitPathSuffix(href);
    const path = decodeStrict(written);
    if (path === null || CONTROL.test(path) || isRemoteOrDevicePath(path) || driveForm(path) === 'relative') return refuse(REFUSED.malformed);
    return { action: 'path', path, ...(line === undefined ? {} : { line }), ...(endLine === undefined ? {} : { endLine }) };
  }

  if (t.kind === 'chat') {
    const chat = typeof t.href === 'string' ? parseChatLink(t.href.trim()) : null;
    return chat ? { action: 'chat', ...chat } : refuse(REFUSED.malformed);
  }

  if (t.kind === 'helm') {
    const href = typeof t.href === 'string' ? t.href.trim() : '';
    if (!href) return refuse(REFUSED.empty);
    if (CONTROL.test(href) || new TextEncoder().encode(href).length > MAX_LINK_BYTES) return refuse(REFUSED.malformed);
    const link = parseHelmLink(href);
    if (!link) return refuse(REFUSED.malformed);
    switch (link.form) {
      case 'chat':
        return link.messageId === undefined ? { action: 'chat', chatId: link.chatId } : { action: 'chat', chatId: link.chatId, messageId: link.messageId };
      case 'page':
        return { action: 'page', pageId: link.pageId };
      case 'settings':
        return { action: 'settings', pane: link.pane };
      case 'panel':
        return { action: 'panel', view: link.view };
      case 'file': {
        // Checked once more here, on the decoded path, before the host is asked to resolve it.
        if (CONTROL.test(link.path) || isRemoteOrDevicePath(link.path)) return refuse(REFUSED.share);
        if (driveForm(link.path) === 'relative') return refuse(REFUSED.driveRelative);
        const out: { path: string; line?: number; column?: number } = { path: link.path };
        if (link.line !== undefined) out.line = link.line;
        if (link.column !== undefined) out.column = link.column;
        // Always the host's resolve, which reads the chat's own PC for a chat that runs elsewhere.
        return { action: 'path', ...out };
      }
    }
  }

  if (t.kind === 'path') {
    const raw = typeof t.href === 'string' ? t.href.trim() : '';
    if (!raw) return refuse(REFUSED.empty);
    if (CONTROL.test(raw) || new TextEncoder().encode(raw).length > MAX_LINK_BYTES) return refuse(REFUSED.malformed);
    if (isRemoteOrDevicePath(raw)) return refuse(REFUSED.share);
    const { path, line, endLine, column } = splitPathSuffix(raw);
    if (isRemoteOrDevicePath(path)) return refuse(REFUSED.share);
    const drive = driveForm(path);
    if (drive === 'relative') return refuse(REFUSED.driveRelative);
    const out: { path: string; line?: number; endLine?: number; column?: number } = { path };
    if (line !== undefined) out.line = line;
    if (endLine !== undefined) out.endLine = endLine;
    if (column !== undefined) out.column = column;
    if (drive === 'absolute') return { action: 'file', ...out };
    // The folders named in the same message ride a written path: the host looks for a bare name
    // under each before the chat's own folder. Each is checked here like a path of its own, and
    // the host checks them again before it looks under one; nothing here opens a file.
    const folders = gateFolders(t.folders);
    return folders ? { action: 'path', ...out, folders } : { action: 'path', ...out };
  }

  if (t.kind === 'vault') {
    const note = typeof t.note === 'string' ? t.note : '';
    const heading = typeof t.heading === 'string' && t.heading ? t.heading : undefined;
    const block = typeof t.block === 'string' && t.block ? t.block : undefined;
    const vault = typeof t.vault === 'string' && t.vault ? t.vault : undefined;
    for (const s of [note, heading ?? '', block ?? '', vault ?? '']) {
      if (CONTROL.test(s) || new TextEncoder().encode(s).length > MAX_LINK_BYTES) return refuse(REFUSED.malformed);
    }
    if (isRemoteOrDevicePath(note)) return refuse(REFUSED.share);
    if (driveForm(note) === 'relative') return refuse(REFUSED.driveRelative);
    if (vault !== undefined && /[\\/]/.test(vault)) return refuse(REFUSED.malformed);
    if (!note) {
      if (!heading && !block) return refuse(REFUSED.empty);
      return { action: 'anchor', heading, block };
    }
    const out: GateResult = { action: 'vault', note };
    if (heading) out.heading = heading;
    if (block) out.block = block;
    if (vault) out.vault = vault;
    return out;
  }

  return refuse(REFUSED.scheme);
}

type ChatRoute = (req: Extract<GateResult, { action: 'chat' }>, ctx: LinkContext) => Promise<boolean | string> | boolean | string;
type PageRoute = (req: Extract<GateResult, { action: 'page' }>, ctx: LinkContext) => Promise<boolean | string> | boolean | string;
type SettingsRoute = (req: Extract<GateResult, { action: 'settings' }>) => boolean | string;
type PanelRoute = (req: Extract<GateResult, { action: 'panel' }>, ctx: LinkContext) => Promise<boolean | string> | boolean | string;

export type LinkOutcome = { ok: true; action: GateResult['action'] } | { ok: false; reason: string };

export interface LinkContext {
  chatId: string | null;
  /**
   * The session the link was written by, when it differs from the chat shown in the window: an
   * earlier session of a roll-over window. Path resolution and host lookup run against it, since
   * its files live where that session ran; tabs still open in `chatId`'s panel set, which is the
   * one the window shows. Without this the tab would land in the archived session's own set.
   */
  resolveIn?: string | null;
  /** Set when the link sits inside a vault note shown in the panel. */
  from?: { vault: string; path: string };
}

type FileRoute = (req: Extract<GateResult, { action: 'file' }>, ctx: LinkContext) => Promise<boolean> | boolean;
/** What a path route answers when the host found nothing at the path; `message` is the host's own words. */
export interface PathMiss {
  notFound: true;
  message: string;
}
/** What a path route answers when several files match: the user picks one. */
export interface PathChoice {
  choose: string[];
}
type PathAnswer = boolean | string | PathMiss | PathChoice;
type PathRoute = (req: Extract<GateResult, { action: 'path' }>, ctx: LinkContext) => Promise<PathAnswer> | PathAnswer;
type VaultRoute = (
  req: Extract<GateResult, { action: 'vault' | 'anchor' }>,
  ctx: LinkContext,
) => Promise<boolean | string> | boolean | string;

interface LinkDeps {
  openExternal: (url: string) => Promise<unknown>;
  notify: (message: string) => void;
}

const routes: { file?: FileRoute; vault?: VaultRoute; path?: PathRoute; chat?: ChatRoute; page?: PageRoute; panel?: PanelRoute; settings?: SettingsRoute } = {};
let deps: LinkDeps = {
  openExternal: () => Promise.reject(new Error('The link handler is not connected yet.')),
  notify: (m) => console.warn(m),
};

/** The side panel connects the gate to the host when it mounts. */
export function configureLinks(next: Partial<LinkDeps>): void {
  deps = { ...deps, ...next };
}

/** The file viewer and the vault doc tab register where their links go. Returns an unregister. */
export function registerLinkRoute(kind: 'file', route: FileRoute): () => void;
export function registerLinkRoute(kind: 'vault', route: VaultRoute): () => void;
export function registerLinkRoute(kind: 'path', route: PathRoute): () => void;
export function registerLinkRoute(kind: 'chat', route: ChatRoute): () => void;
export function registerLinkRoute(kind: 'page', route: PageRoute): () => void;
export function registerLinkRoute(kind: 'panel', route: PanelRoute): () => void;
export function registerLinkRoute(kind: 'settings', route: SettingsRoute): () => void;
export function registerLinkRoute(
  kind: 'file' | 'vault' | 'path' | 'chat' | 'page' | 'panel' | 'settings',
  route: FileRoute | VaultRoute | PathRoute | ChatRoute | PageRoute | PanelRoute | SettingsRoute,
): () => void {
  (routes as Record<string, unknown>)[kind] = route;
  return () => {
    if ((routes as Record<string, unknown>)[kind] === route) delete (routes as Record<string, unknown>)[kind];
  };
}

interface WebRoute {
  match: (url: string) => unknown;
  open: (matched: unknown, ctx: LinkContext) => Promise<boolean> | boolean;
}
const webRoutes: WebRoute[] = [];

/**
 * A web address may open inside the app instead of the browser. `match` reads the address (null
 * means not mine); `open` shows it and answers false when it could not, so the address falls
 * through to the browser. Routes are asked in the order they registered.
 */
export function registerWebRoute<T>(match: (url: string) => T | null, open: (matched: T, ctx: LinkContext) => Promise<boolean> | boolean): () => void {
  const route: WebRoute = { match, open: open as WebRoute['open'] };
  webRoutes.push(route);
  return () => {
    const i = webRoutes.indexOf(route);
    if (i >= 0) webRoutes.splice(i, 1);
  };
}

/** What Go to file is opened with besides a name. */
export interface QuickOpenRequest {
  /** Why it opened: shown until the query is changed. */
  note?: string;
  /** The files a clicked name matched, listed alone until the query is changed. */
  matches?: string[];
  line?: number;
  endLine?: number;
  column?: number;
}
type QuickOpenListener = (query: string, request: QuickOpenRequest) => void;

const quickOpenListeners = new Set<QuickOpenListener>();

/** Quick-open listens here (while the panel is mounted); a path link that missed asks it to open on the name. */
export function onQuickOpenRequest(listener: QuickOpenListener): () => void {
  quickOpenListeners.add(listener);
  return () => {
    quickOpenListeners.delete(listener);
  };
}

/** Asks Go to file to open with `query` filled in. False when nothing is listening. */
export function requestQuickOpen(query: string, request: QuickOpenRequest = {}): boolean {
  for (const l of [...quickOpenListeners]) l(query, request);
  return quickOpenListeners.size > 0;
}

/** The last name in a path, without the surrounding separators. */
function lastSegment(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

const NOT_AVAILABLE = 'This kind of link cannot be opened in this version of Helm yet.';

/**
 * The gate itself: validate, then act. Never navigates the webview. A refusal shows a notice and
 * changes nothing else.
 */
export async function handleLink(target: LinkTarget, ctx: LinkContext, opts: { skipWebRoutes?: boolean } = {}): Promise<LinkOutcome> {
  const gate = gateTarget(target);
  const fail = (reason: string): LinkOutcome => {
    deps.notify(reason);
    return { ok: false, reason };
  };
  try {
    switch (gate.action) {
      case 'refuse':
        return fail(gate.reason);
      case 'external':
        if (!opts.skipWebRoutes && gate.url.startsWith('http')) {
          for (const r of webRoutes) {
            const m = r.match(gate.url);
            if (m !== null && (await r.open(m, ctx))) return { ok: true, action: 'external' };
          }
        }
        await deps.openExternal(gate.url);
        return { ok: true, action: 'external' };
      case 'file': {
        const route = routes.file;
        if (!route) return fail(NOT_AVAILABLE);
        return (await route(gate, ctx)) ? { ok: true, action: 'file' } : fail('The file could not be opened.');
      }
      case 'path': {
        const route = routes.path;
        if (!route) return fail(NOT_AVAILABLE);
        const r = await route(gate, ctx);
        if (r === true) return { ok: true, action: 'path' };
        // A miss is not an error: the name is probably close, so Go to file offers the nearest files.
        if (typeof r === 'object' && 'choose' in r) {
          const { line, endLine, column } = gate;
          if (requestQuickOpen(lastSegment(gate.path), { matches: r.choose, line, endLine, column })) return { ok: true, action: 'path' };
          return fail(`Several files match: ${r.choose.join(', ')}`);
        }
        if (typeof r === 'object') {
          if (requestQuickOpen(lastSegment(gate.path), { note: r.message })) return { ok: false, reason: r.message };
          return fail(r.message);
        }
        return fail(typeof r === 'string' ? r : 'The file could not be opened.');
      }
      case 'chat': {
        const route = routes.chat;
        if (!route) return fail(NOT_AVAILABLE);
        const r = await route(gate, ctx);
        if (r === true) return { ok: true, action: 'chat' };
        return fail(typeof r === 'string' ? r : 'The chat could not be opened.');
      }
      case 'page':
      case 'panel':
      case 'settings': {
        const route = routes[gate.action];
        if (!route) return fail(NOT_AVAILABLE);
        const r = await (route as (req: GateResult, ctx: LinkContext) => Promise<boolean | string> | boolean | string)(gate, ctx);
        if (r === true) return { ok: true, action: gate.action };
        return fail(typeof r === 'string' ? r : gate.action === 'page' ? 'The page could not be opened.' : 'That view could not be shown.');
      }
      case 'vault':
      case 'anchor': {
        const route = routes.vault;
        if (!route) return gate.action === 'anchor' && !ctx.from ? { ok: true, action: 'anchor' } : fail(NOT_AVAILABLE);
        const r = await route(gate, ctx);
        if (r === true) return { ok: true, action: gate.action };
        return fail(typeof r === 'string' ? r : 'The note could not be opened.');
      }
    }
  } catch (e) {
    return fail(e instanceof Error && e.message ? e.message : 'The link could not be opened.');
  }
}
