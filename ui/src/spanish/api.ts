// Typed wrappers over the Spanish layer's ops. Every call goes through the shared api(op, args).
// The host's own shapes are generated in `../api/generated/spanish/` and kept current by a host
// test, so a change to them shows there first; they are re-exported here for the panes.

import type { Api } from '../api/client.ts';
import type {
  EsActive,
  EsChatMode,
  EsEnglish,
  EsImportCandidate,
  EsImportResult,
  EsLessonAnswer,
  EsOffline,
  EsRenderAnswer,
  EsRendering,
  EsSettings,
  EsSpanAnswer,
  EsSpeechState,
  EsStats,
  EsWordMeaning,
  EsWordsPage,
} from '../api/generated/spanish/index.ts';

export type * from '../api/generated/spanish/index.ts';

/** Which part of the "words I know" list to page through. */
export type EsWordFilter = 'all' | 'starter' | 'learned';

export interface EsWordsQuery {
  filter?: EsWordFilter;
  query?: string;
  limit?: number;
  offset?: number;
}

export interface EsRenderRequest {
  chatId: string;
  /** At most 50 messages of one chat. */
  ids: number[];
  /** Show Spanish although the view is off for this chat (a one-off; a remote chat is always off). */
  force?: boolean;
  /** Translate again, whatever is cached. */
  again?: boolean;
  /** `full`: the whole reply rather than a short summary. */
  mode?: 'full';
}

export interface EsViewEvent {
  chatId: string;
  messageId: number;
  seen: boolean;
  /** Dictionary forms (`EsWord.lemma`) the reader looked up. */
  hovered: string[];
  /** The texts the reader selected and translated. */
  spans: string[];
  source?: 'desktop' | 'phone';
}

export interface EsImportRequest {
  /** A pasted list: one `spanish<TAB>english` or plain word per line. */
  text?: string;
  /** One of the files `importCandidates` offered. */
  path?: string;
  /** Add the bundled starter words. */
  basics?: boolean;
}

export function esOps(api: Api) {
  return {
    /** Whether the layer is on for the reader (for that chat), why, and until when. */
    state: (chatId?: string) => api<EsActive>('es_state', chatId ? { chatId } : {}),
    settingsGet: () => api<EsSettings>('es_settings_get', {}),
    /** Saves the whole record; the host refuses a bad one with its reason. */
    settingsSave: (settings: EsSettings) => api<EsSettings>('es_settings_save', { settings }),
    /** One chat's own switch; answers with the chat's state. */
    chatSet: (chatId: string, mode: EsChatMode) => api<EsActive>('es_chat_set', { chatId, mode }),
    stats: () => api<EsStats>('es_stats', {}),
    words: (q: EsWordsQuery = {}) => api<EsWordsPage>('es_words', q),
    /** The reader says they know a word, or do not; answers with the dictionary form used. */
    wordMark: (lemma: string, known: boolean) => api<{ lemma: string }>('es_word_mark', { lemma, known }),
    /** The word files the person has among their own files, each with its line count. */
    importCandidates: () => api<{ candidates: EsImportCandidate[] }>('es_import_candidates', {}).then((r) => r.candidates),
    import: (req: EsImportRequest) => api<EsImportResult>('es_import', { ...req }),
    /** Answers at once from the cache; a `pending` row is announced later by the `spanish` event. */
    render: (req: EsRenderRequest) => api<EsRenderAnswer>('es_render', { ...req }).then((r): EsRendering[] => r.renderings),
    /** What the reader did with one message while it was on screen. */
    events: (e: EsViewEvent) => api<Record<string, never>>('es_events', { ...e }),
    /** Translate a selection on its own: `en` from a Spanish text, `es` from an English one. */
    span: (text: string, to: 'en' | 'es', chatId?: string) => api<EsSpanAnswer>('es_span', { text, to, ...(chatId ? { chatId } : {}) }),
    spanGet: (id: number) => api<EsSpanAnswer>('es_span_get', { id }),
    /** What the reader typed, in English for the agent; answers once the chat's own model has. */
    english: (chatId: string, text: string) => api<EsEnglish>('es_english', { chatId, text }),
    /** Where the offline translator's download stands; `fetch` starts it now. */
    offline: (fetch = false) => api<EsOffline>('es_offline', fetch ? { fetch } : {}),
    /** The bundled word table's entries for these forms: the dictionary form, what the form is in
     * plain words, the part of speech, a noun's gender and up to three meanings. */
    wordInfo: (words: string[]) =>
      api<{ rows: EsWordInfoRow[] }>('es_word_info', { words }).then((r) => r.rows),
    /** What the asked-about words mean in one sentence: the stored entries when every word is
     * there, else `pending`; `improving` while the chat's own model is asked for better ones;
     * `again` asks past a refusal. */
    word: (req: { sentence: string; words: string[]; english?: string | null; again?: boolean; chatId?: string }) =>
      api<EsWordMeaning>('es_word', { ...req }),
    /** Whether this computer has the voice service, and the voice the card would use. */
    speechState: () => api<EsSpeechState>('es_speech_state', {}),
    /** The sound of `text`, base64 wav, or a refusal in the error. */
    speak: (text: string) => api<{ bytes: string }>('es_speak', { text }),
    /** A "Learn more" lesson about a selection: the stored one when it is ready, `pending` while
     * it is being made (look again while it is), `again` is "Make it again". */
    lesson: (req: { selection: string; sentence?: string | null; english?: string | null; again?: boolean; chatId?: string }) =>
      api<EsLessonAnswer>('es_lesson', { ...req }),
    /** The reader's up or down on one section of a lesson, with the reasons and their own words. */
    lessonVote: (req: { lessonId: number; section: number; up: boolean; reasons?: string[]; note?: string | null }) =>
      api<Record<string, never>>('es_lesson_vote', { ...req }),
  };
}

/** One row of the bundled word table (the host answers it as plain JSON, so the shape lives here). */
export interface EsWordInfoRow {
  word: string;
  lemma: string;
  rank: number;
  pos: string;
  gender: string;
  senses: string[];
  formDesc: string;
}

export type EsOps = ReturnType<typeof esOps>;

/** The `spanish` host event: `what` says which part changed. */
export type SpanishEvent =
  | { kind: 'spanish'; what: 'state'; chatId?: string }
  | { kind: 'spanish'; what: 'words' }
  | { kind: 'spanish'; what: 'rendering'; chatId: string; ids: number[] }
  | { kind: 'spanish'; what: 'span'; id: number }
  | { kind: 'spanish'; what: 'word'; sha: string }
  /** The offline translator's download moved. */
  | { kind: 'spanish'; what: 'offline' }
  | {
      kind: 'spanish';
      what: 'lesson';
      id: number;
      sha: string;
      /** `chips`: the parts are in; `section`: one more section arrived; `done`: the lesson is
       * ready; `failed`: it did not work out. */
      stage: 'chips' | 'section' | 'done' | 'failed';
    };
