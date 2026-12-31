// The Spanish layer's translator. The host starts this helper once per job: a rendering of a
// message, a check of the learner's own Spanish, or a selection translated on its own.
//
// - The helper is plain: it builds the prompt from the job, asks once (and once more with a
//   stricter ask when the answer is not in the form asked) and returns what it parsed. Which
//   words are protected, which mode a message gets and whether a rendering is good enough are
//   all decided by the host.
// - It runs only on a local model server. A job without a loopback address is refused, so
//   nothing here can reach any other model.
// - The launch reuses the titles helper's print-mode call: the unmodified `claude` binary in a
//   fresh empty folder, no tools, no MCP servers, thinking off, and the server's key in the
//   environment variable the host hands over.
// - The parsers are lenient: tags in any case, chatter around them dropped, a "thinking" block
//   ignored, list lines with odd separators or missing parts skipped.

import { askClaude, type TitleJob } from "../../titles/src/title.ts";
import { checkPrompt, renderPrompt, spanPrompt, wordPrompt, type Feedback, type PromptJob, type RenderMode, type TargetWord } from "./prompt.ts";

export interface TranslateJob {
  task: "render" | "check" | "span" | "word";
  /** The text: the message with placeholders, the learner's Spanish, or the selection. */
  text: string;
  /** For a word card: the sentence the word sits in, the English original of the message when
   * there is one, and the words the card is asked about. */
  sentence?: string;
  english?: string | null;
  words?: string[];
  mode?: RenderMode;
  to?: "en" | "es";
  band?: string;
  bandWords?: string;
  dialectRules?: string;
  coveragePct?: number;
  maxNew?: number;
  grammar?: string;
  nextGrammar?: string;
  known?: string[];
  targets?: TargetWord[];
  feedback?: Feedback | null;
  /** Milliseconds per attempt; the default depends on the task. */
  timeoutMs?: number;
  /** The model and the local route; the host always sets them. */
  model?: string;
  localBaseUrl?: string;
  localContextTokens?: number;
  localMaxOutputTokens?: number;
  command?: string;
  commandArgs?: string[];
}

export interface RenderWord {
  surface: string;
  lemma: string;
  gloss: string;
}

export interface CheckWord {
  written: string;
  lemma: string;
  ok: boolean;
  correct: string;
}

export type RenderAnswer = { spanish: string; words: RenderWord[] };
export type CheckAnswer = { fixed: string; words: CheckWord[]; grammar: string[] };
export type SpanAnswer = { text: string };
/** What a word means in one sentence, and the words that go with it. */
export interface WordUnit {
  key: string;
  unit: string;
  meaning: string;
  other: string[];
  en: string | null;
}
export type WordAnswer = { words: WordUnit[] };
export type Answer = RenderAnswer | CheckAnswer | SpanAnswer | WordAnswer | { error: string };

/** The tenses and forms the check may report. */
export const GRAMMAR_FEATURES = [
  "present",
  "preterite",
  "imperfect",
  "future",
  "conditional",
  "perfect",
  "subjunctive",
  "imperative",
  "ir-a",
  "reflexive",
];

export const TIMEOUTS: Record<TranslateJob["task"], number> = { render: 35_000, check: 25_000, span: 20_000, word: 20_000 };

/** Longest text the helper will send on. */
export const MAX_TEXT_CHARS = 60_000;

/** The text between `<tag>` and `</tag>` (any case). A missing close takes the rest, up to the
 * next tag of `until`; a missing open is no block. */
export function block(raw: string, tag: string, until: string[] = []): string | null {
  const open = new RegExp(`<${tag}\\s*>`, "i").exec(raw);
  if (!open) return null;
  const rest = raw.slice(open.index + open[0].length);
  const close = new RegExp(`</${tag}\\s*>`, "i").exec(rest);
  if (close) return rest.slice(0, close.index).trim();
  let end = rest.length;
  for (const t of until) {
    const m = new RegExp(`<${t}\\s*>`, "i").exec(rest);
    if (m && m.index < end) end = m.index;
  }
  return rest.slice(0, end).trim();
}

/** A reasoning block some models print before the answer is not part of it. */
export function withoutThinking(raw: string): string {
  return raw.replace(/<think(?:ing)?\s*>[\s\S]*?<\/think(?:ing)?\s*>/gi, "").replace(/^[\s\S]*?<\/think(?:ing)?\s*>/i, "");
}

/** Lines of `a | b | c`: the trimmed fields of each, skipping blank lines and lines of one field. */
export function listLines(body: string | null): string[][] {
  if (!body) return [];
  const rows: string[][] = [];
  for (const line of body.split(/\r?\n/)) {
    const clean = line.replace(/^\s*(?:[-*•]|\d+[.)])\s*/, "").trim();
    if (!clean) continue;
    const fields = clean.split(/\s*[|│¦]\s*/).map((f) => f.trim());
    if (fields.length < 2 || !fields[0] || !fields[1]) continue;
    rows.push(fields.slice(0, 4));
  }
  return rows;
}

export function parseRender(raw: string): RenderAnswer | null {
  const text = withoutThinking(raw);
  const spanish = block(text, "es", ["words"]);
  if (!spanish) return null;
  const words: RenderWord[] = listLines(block(text, "words")).map((f) => ({
    surface: f[0],
    lemma: f[1],
    gloss: f[2] ?? "",
  }));
  return { spanish, words };
}

export function parseCheck(raw: string): CheckAnswer | null {
  const text = withoutThinking(raw);
  const fixed = block(text, "fixed", ["words", "grammar"]);
  if (!fixed) return null;
  const words: CheckWord[] = [];
  for (const f of listLines(block(text, "words", ["grammar"]))) {
    const verdict = (f[2] ?? "").toLowerCase();
    const wrong = /^(wrong|no|incorrect|mal|error)/.test(verdict);
    words.push({ written: f[0], lemma: f[1], ok: !wrong, correct: f[3] || (wrong ? "" : f[0]) });
  }
  const grammarBody = block(text, "grammar") ?? "";
  const grammar = [
    ...new Set(
      grammarBody
        .split(/[,;\n]/)
        .map((g) => g.trim().toLowerCase())
        .filter((g) => GRAMMAR_FEATURES.includes(g)),
    ),
  ];
  return { fixed, words, grammar };
}

/** Whether `unit` carries `key` as one of its words, accents and case kept aside. A unit that
 * leaves the word out is a wrong hint, so the parser throws it away. */
export function unitCarries(unit: string, key: string): boolean {
  const words = unit
    .toLocaleLowerCase()
    .split(/[^\p{L}\p{M}ñ']+/u)
    .filter(Boolean);
  return words.includes(key.toLocaleLowerCase());
}

/** The word call's answer: only the entries asked about, with a unit that carries the word and a
 * meaning; an answer with nothing left is not an answer. */
export function parseWord(raw: string, asked: string[]): WordAnswer | null {
  let text = withoutThinking(raw).trim();
  const open = text.indexOf("{");
  if (open < 0) return null;
  text = text.slice(open);
  let json: unknown;
  try {
    json = JSON.parse(text);
  } catch {
    return null;
  }
  const list = (json as { words?: unknown })?.words;
  if (!Array.isArray(list)) return null;
  const out: WordUnit[] = [];
  for (const e of list) {
    if (typeof e !== "object" || e === null) continue;
    const o = e as Record<string, unknown>;
    const key = typeof o.key === "string" ? o.key.trim() : "";
    const unit = typeof o.unit === "string" ? o.unit.trim() : "";
    const meaning = typeof o.meaning === "string" ? o.meaning.trim() : "";
    if (!key || !unit || !meaning) continue;
    if (!asked.some((w) => w.toLocaleLowerCase() === key.toLocaleLowerCase())) continue;
    if (!unitCarries(unit, key)) continue;
    const other = Array.isArray(o.other)
      ? o.other
          .filter((x): x is string => typeof x === "string")
          .map((x) => x.trim())
          .filter((x) => x !== "" && x.toLocaleLowerCase() !== meaning.toLocaleLowerCase())
          .slice(0, 3)
      : [];
    const en = typeof o.en === "string" && o.en.trim() ? o.en.trim() : null;
    if (!out.some((u) => u.key.toLocaleLowerCase() === key.toLocaleLowerCase())) {
      out.push({ key, unit, meaning, other, en });
    }
  }
  return out.length ? { words: out } : null;
}

export function parseSpan(raw: string): SpanAnswer | null {
  let t = withoutThinking(raw).trim();
  const inside = block(t, "text") ?? block(t, "translation");
  if (inside) t = inside;
  t = t.replace(/<\/?[a-z]+\s*>/gi, "").replace(/^["'“”‘’«»\s]+|["'“”‘’«»\s]+$/g, "");
  return t ? { text: t } : null;
}

/** Ask the model, then once more with a stricter ask when the answer was not in the form asked. */
export async function translate(job: TranslateJob): Promise<Answer> {
  try {
    if (!job.localBaseUrl || !String(job.localBaseUrl).trim()) {
      return { error: "the translator only runs on a local model server" };
    }
    if (!job.model || !String(job.model).trim()) return { error: "the translator needs a local model name" };
    if (typeof job.text !== "string" || !job.text.trim()) return { error: "there is nothing to translate" };
    if (job.text.length > MAX_TEXT_CHARS) return { error: "the text is too long to translate" };
    const task = job.task;
    if (task !== "render" && task !== "check" && task !== "span" && task !== "word") return { error: "unknown task" };
    const asked = { ...job, timeoutMs: job.timeoutMs ?? TIMEOUTS[task] } as TranslateJob;
    const prompt = (strict: boolean): string => {
      if (task === "check") return checkPrompt(job.text, strict);
      if (task === "span") return spanPrompt(job.text, job.to === "en" ? "en" : "es", job.band ?? "A1", strict);
      if (task === "word") return wordPrompt(asked.sentence ?? asked.text, asked.english ?? null, asked.words ?? [], strict);
      return renderPrompt(job as PromptJob, strict);
    };
    let last = "the answer was not in the form asked";
    for (const strict of [false, true]) {
      try {
        const raw = await askClaude(asked as unknown as TitleJob, prompt(strict));
        const parsed =
          task === "render"
            ? parseRender(raw)
            : task === "check"
              ? parseCheck(raw)
              : task === "span"
                ? parseSpan(raw)
                : parseWord(raw, asked.words ?? []);
        if (parsed) return parsed;
      } catch (e) {
        last = e instanceof Error ? e.message : String(e);
        // A model that is not there, or a timeout, will not be better a second time in a row.
        if (/timed out/.test(last)) break;
      }
    }
    return { error: last };
  } catch (e) {
    return { error: e instanceof Error ? e.message : String(e) };
  }
}
