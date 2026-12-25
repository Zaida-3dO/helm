// The PR view's only door to the host. Reads go through two generic ops (`github_rest`, GET only,
// and `github_graphql`, persisted documents by id); writes are one typed op each. Every PR-view
// write needs a `Click` (see `clickFrom`), so loads, polls and typing can never send one.
//
// This file is also the one place that names the documents and their variables, so a change in
// the host's document list is a one-file fix.

import type { Api } from '../api/client.ts';
import { ApiError } from '../api/client.ts';
import { groupReactions } from './parse.ts';
import type { MergeMethod, PrRef, Reaction, ViewedState } from './types.ts';

export interface RateLimit {
  remaining?: number;
  limit?: number;
  resetAt?: string;
  pausedUntil?: string;
}

export interface Answer<T = unknown> {
  status: number;
  rateLimit?: RateLimit;
  /** The next page number of a list, when there is one. */
  nextPage?: number | null;
  data: T;
  errors?: { message?: string }[];
}

// ---- Errors ----

/** A host error `[Class] sentence`, split. A plain failure (no bracket) has class `Other`. */
export class PrError extends Error {
  readonly cls: string;
  constructor(cls: string, message: string) {
    super(message);
    this.name = 'PrError';
    this.cls = cls;
  }
}

export function toPrError(e: unknown): PrError {
  if (e instanceof PrError) return e;
  const raw = e instanceof ApiError ? e.message : e instanceof Error ? e.message : typeof e === 'string' ? e : String(e);
  const m = /^\s*\[([A-Za-z]+)\]\s*(.*)$/s.exec(raw);
  if (m) return new PrError(m[1] as string, (m[2] as string) || raw);
  return new PrError('Other', raw);
}

const CLASS_TEXT: Record<string, string> = {
  Disabled: 'The pull request view is off. Turn it on under Settings, GitHub.',
  Unauthorized: 'GitHub did not accept the sign-in. Sign in again with the GitHub command line tool.',
  Unavailable: 'The GitHub command line tool (gh) is not installed or could not run.',
  ReviewPending: 'You have a review in progress on GitHub, and Helm does not add to it. Open the pull request on GitHub to finish or discard that review.',
  RateLimited: 'GitHub is limiting requests for now. Helm will try again shortly.',
  TooLarge: 'GitHub sent more than Helm will read.',
};

/** A sentence to show for an error, with the class text only where the host sent none. */
export function errorText(e: unknown): string {
  const p = toPrError(e);
  return p.message.trim() || CLASS_TEXT[p.cls] || 'Something went wrong.';
}

export function isNotFound(e: unknown): boolean {
  return /not found|\b404\b/i.test(toPrError(e).message);
}

/** Only these mean a write may have gone through; every other class means nothing was sent and the typed text stays. */
const UNCERTAIN = new Set(['Uncertain', 'Other']);

export type WriteOutcome<T> = { ok: true; value: T } | { ok: false; kind: 'refused' | 'uncertain'; cls: string; message: string };

export const UNCERTAIN_TEXT = 'Couldn’t confirm it went through. It may have been sent; refresh to check before sending again.';

/** Runs one write and classifies a failure. Anything the host did not tag as refused may have been sent. */
export async function attempt<T>(run: () => Promise<T>): Promise<WriteOutcome<T>> {
  try {
    return { ok: true, value: await run() };
  } catch (e) {
    const p = toPrError(e);
    if (UNCERTAIN.has(p.cls)) return { ok: false, kind: 'uncertain', cls: p.cls, message: UNCERTAIN_TEXT };
    // A class the host named, with its own sentence; the standing text only fills in when it sent none.
    return { ok: false, kind: 'refused', cls: p.cls, message: p.cls === 'ReviewPending' ? CLASS_TEXT.ReviewPending! : errorText(p) };
  }
}

// ---- Clicks ----

/** Proof that a write started from a person's click (or Ctrl+Enter). Minted only by `clickFrom`. */
export interface Click {
  readonly click: true;
}

const CLICK: Click = Object.freeze({ click: true });

/**
 * A click token from a trusted event. Script-made events get none in a packaged build; a dev build
 * accepts them so automated checks can drive the page.
 */
export function clickFrom(e: { isTrusted: boolean } | null | undefined): Click | null {
  if (!e) return null;
  return e.isTrusted || import.meta.env?.DEV ? CLICK : null;
}

function need(click: Click | null | undefined): void {
  if (click !== CLICK) throw new PrError('Refused', 'This needs a click.');
}

// ---- The client ----

const refVars = (r: PrRef) => ({ owner: r.owner, repo: r.repo, number: r.number });
const repoPath = (r: PrRef, tail: string) => `/repos/${r.owner}/${r.repo}/${tail}`;

export interface ReviewCommentInput {
  head: string;
  path: string;
  line: number;
  side: 'LEFT' | 'RIGHT';
  startLine?: number;
  body: string;
}

export type ReviewEvent = 'COMMENT' | 'APPROVE' | 'REQUEST_CHANGES';

export function prClient(api: Api) {
  const rest = <T = unknown>(path: string, query?: Record<string, string | number>) => api<Answer<T>>('github_rest', query ? { path, query } : { path });
  const gql = async <T = unknown>(id: string, variables: Record<string, unknown>): Promise<Answer<T>> => {
    const a = await api<Answer<T>>('github_graphql', { id, variables });
    const msgs = (a.errors ?? []).map((x) => x.message).filter(Boolean);
    // Errors next to usable data (one field GitHub could not resolve) keep the data.
    const d = a.data as unknown;
    const partial = d !== null && typeof d === 'object' && Object.values(d as object).some((v) => v !== null && v !== undefined);
    if (msgs.length > 0 && !partial) throw new PrError('GitHub', msgs.slice(0, 3).join('; '));
    return a;
  };

  return {
    // reads
    pull: (r: PrRef) => rest(repoPath(r, `pulls/${r.number}`)),
    summary: (r: PrRef) => gql('pullRequestSummary', refVars(r)),
    issueComments: (r: PrRef, page: number) => rest(repoPath(r, `issues/${r.number}/comments`), { per_page: 100, page }),
    reviews: (r: PrRef, page: number) => rest(repoPath(r, `pulls/${r.number}/reviews`), { per_page: 100, page }),
    timeline: (r: PrRef, after: string | null) => gql('pullRequestTimeline', { ...refVars(r), after }),
    threads: (r: PrRef, after: string | null) => gql('reviewThreads', { ...refVars(r), after }),
    commits: (r: PrRef, after: string | null) => gql('pullRequestCommits', { ...refVars(r), after }),
    checks: (r: PrRef, after: string | null) => gql('statusCheckRollup', { ...refVars(r), after }),
    files: (r: PrRef, page: number) => rest(repoPath(r, `pulls/${r.number}/files`), { per_page: 100, page }),
    viewed: (r: PrRef, after: string | null) => gql('pullRequestFileViewedStates', { ...refVars(r), after }),

    // writes: each needs a click and is sent once
    markViewed: async (click: Click | null, pullRequestId: string, path: string, state: ViewedState): Promise<void> => {
      need(click);
      await gql(state === 'VIEWED' ? 'markFileAsViewed' : 'unmarkFileAsViewed', { pullRequestId, path });
    },
    comment: async (click: Click | null, r: PrRef, body: string) => {
      need(click);
      return api('github_comment', { ...refVars(r), body });
    },
    reviewComment: async (click: Click | null, r: PrRef, c: ReviewCommentInput) => {
      need(click);
      return api('github_review_comment', { ...refVars(r), ...c });
    },
    reply: async (click: Click | null, r: PrRef, threadId: string, body: string) => {
      need(click);
      return api('github_review_reply', { ...refVars(r), threadId, body });
    },
    commentEdit: async (click: Click | null, r: PrRef, commentId: string, body: string) => {
      need(click);
      return api('github_comment_edit', { ...refVars(r), commentId, body });
    },
    commentDelete: async (click: Click | null, r: PrRef, commentId: string) => {
      need(click);
      return api('github_comment_delete', { ...refVars(r), commentId });
    },
    /** Adds your reaction, or takes it back when you already have it; answers the comment's reactions as they now stand. */
    react: async (click: Click | null, r: PrRef, commentId: string, content: string): Promise<Reaction[]> => {
      need(click);
      const a = await api<Answer<{ subject?: { reactionGroups?: unknown } }>>('github_react', { ...refVars(r), commentId, content });
      return groupReactions(a.data?.subject?.reactionGroups);
    },
    resolve: async (click: Click | null, threadId: string, resolve: boolean) => {
      need(click);
      return api('github_review_resolve', { threadId, resolve });
    },
    review: async (click: Click | null, r: PrRef, head: string, event: ReviewEvent, body: string) => {
      need(click);
      return api('github_review', { ...refVars(r), head, event, body });
    },

    /** A picture from this pull request's own text, fetched by the host: `{contentType, data}` with `data` in base64. */
    image: (r: PrRef, url: string) => api<{ contentType: string; data: string }>('github_image', { ...refVars(r), url }),

    /** Merges at the head the page showed. Answers whether GitHub already shows it merged. */
    merge: async (click: Click | null, r: PrRef, head: string, method: MergeMethod): Promise<boolean> => {
      need(click);
      const a = await api<Answer<{ pullRequest?: { merged?: boolean } }>>('github_merge', { ...refVars(r), head, method });
      return a.data?.pullRequest?.merged === true;
    },
    /** Marks it a draft, or (`draft` false) ready for review. */
    draft: async (click: Click | null, r: PrRef, draft: boolean) => {
      need(click);
      return api('github_draft', { ...refVars(r), draft });
    },

    // settings and search
    viewer: () => api<Answer<{ login?: string }>>('github_viewer', {}),
    settings: () => api<{ enabled: boolean; revision: number }>('github_settings_get', {}),
    search: (query: string) => api<Answer<unknown>>('github_search_prs', { query }),
  };
}

export type PrClient = ReturnType<typeof prClient>;

export const METHOD_LABEL: Record<MergeMethod, string> = {
  SQUASH: 'Squash and merge',
  MERGE: 'Create a merge commit',
  REBASE: 'Rebase and merge',
};
