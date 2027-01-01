// The Spanish layer's translator. The host starts this helper once per job: a rendering of a
// message, a check of the learner's own Spanish, what they typed put into English, a word or a
// selection explained, or a part of a lesson.
//
// - The helper is plain: it builds the prompt from the job, asks once (and once more with a
//   stricter ask when the answer is not in the form asked) and returns what it parsed. Which
//   words are protected, which mode a message gets and whether a rendering is good enough are
//   all decided by the host.
// - The host names where a job runs: a local model server by its loopback address, or `claude: true`
//   for what belongs to a chat on Claude. A job with neither is refused, so nothing leaves this
//   computer by mistake. With no model to ask, the host uses `offline.ts`.
// - The launch reuses the titles helper's print-mode call: the unmodified `claude` binary in a
//   fresh empty folder, one line in the place of its own instructions, no tools, no MCP servers,
//   no history, thinking off, and the sign-in or the server's key in the environment variable the
//   host hands over.
// - The parsers are lenient: tags in any case, chatter around them dropped, a "thinking" block
//   ignored, list lines with odd separators or missing parts skipped.

import { askClaude, type TitleJob } from "../../titles/src/title.ts";
import {
  checkPrompt,
  englishPrompt,
  lessonPartsPrompt,
  lessonSectionPrompt,
  renderPrompt,
  spanPrompt,
  SYSTEM,
  wordPrompt,
  type Feedback,
  type LessonFeedback,
  type LessonSectionInput,
  type PromptJob,
  type RenderMode,
  type TargetWord,
} from "./prompt.ts";

export interface TranslateJob {
  task: "render" | "check" | "english" | "span" | "word" | "lesson_parts" | "lesson_section";
  /** The text: the message with placeholders, the learner's Spanish, the selection, or the part
   * a lesson section explains. */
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
  grammar?: string;
  nextGrammar?: string;
  known?: string[];
  targets?: TargetWord[];
  feedback?: Feedback | LessonFeedback | null;
  /** For a lesson section: the whole selection, the dictionary data for the part's words, and the
   * word bound the section stays under. */
  selection?: string;
  dictionary?: string;
  maxWords?: number;
  /** Milliseconds per attempt; the default depends on the task. */
  timeoutMs?: number;
  /** Milliseconds for all the attempts together: past it the job answers with what it has. */
  wholeMs?: number;
  /** The model, and where it is: a local server's address, or `claude`. The host always says. A
   * Claude chat that names no model leaves it out. */
  model?: string;
  claude?: boolean;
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
  /** What the word asked about means by itself, when the unit is more than it. */
  own?: string;
  other: string[];
  en: string | null;
}
/** `unsure`: the words whose unit, meaning and marked English do not say the same thing. */
export type WordAnswer = { words: WordUnit[]; unsure?: string[] };
/** The parts a selection splits into: the chips on top of a lesson. */
export interface LessonPart {
  text: string;
  kind: "word" | "unit" | "phrase" | "sentence";
}
export type LessonPartsAnswer = { parts: LessonPart[] };
/** One section of a lesson: the blocks, as the model wrote them. The host checks them. */
/** `en` is what the part says in English; `strict` says the form had to be asked for twice. */
export type LessonSectionAnswer = { blocks: unknown[]; en?: string; strict?: true };
export type Answer =
  | RenderAnswer
  | CheckAnswer
  | SpanAnswer
  | WordAnswer
  | LessonPartsAnswer
  | LessonSectionAnswer
  | { error: string };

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

export const TIMEOUTS: Record<TranslateJob["task"], number> = {
  render: 35_000,
  check: 25_000,
  english: 15_000,
  span: 20_000,
  word: 20_000,
  // A lesson section thinks (the quick parts call does not): 25 to 40 s on an idle server, with
  // room for one that is also answering a chat. The dialog is open and shows each section as it
  // arrives, so a slow one is better than none.
  // Short: with no parts in time the selection is explained whole, which beats a longer wait.
  lesson_parts: 45_000,
  lesson_section: 240_000,
};

/** How much a lesson section may think. Enough to get the grammar right, not enough to wander. */
export const LESSON_THINKING_TOKENS = 1_200;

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

/** The last whole `<tag>…</tag>`: one written while thinking aloud comes before the answer's own. */
function lastBlock(raw: string, tag: string): string | null {
  const all = [...raw.matchAll(new RegExp(`<${tag}\\s*>([\\s\\S]*?)</${tag}\\s*>`, "gi"))];
  return all.at(-1)?.[1]?.trim() || null;
}

/** What the reader typed, in English. Only in the tags asked for: it goes to an agent as their
 * words, so nothing else a model said may pass for it. */
export function parseEnglish(raw: string): SpanAnswer | null {
  const text = lastBlock(withoutThinking(raw), "english");
  return text ? { text } : null;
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

/** The words of a Spanish text, lower case. */
function spanishWords(text: string): string[] {
  return text
    .toLocaleLowerCase()
    .split(/[^\p{L}\p{M}ñ']+/u)
    .filter(Boolean);
}

/** Whether `unit` carries every word of `key`, accents and case kept. A unit that leaves a word
 * out is a wrong hint, so the parser throws it away. */
export function unitCarries(unit: string, key: string): boolean {
  const words = spanishWords(unit);
  const asked = spanishWords(key);
  return asked.length > 0 && asked.every((w) => words.includes(w));
}

/** The words of an English phrase as they are compared: contractions written out, no marks. */
function englishWords(text: string): string[] {
  return text
    .toLocaleLowerCase()
    .replace(/[’]/g, "'")
    .replace(/\bcan't\b|\bcannot\b/g, "can not")
    .replace(/\bwon't\b/g, "will not")
    .replace(/n't\b/g, " not")
    .replace(/'m\b/g, " am")
    .replace(/'re\b/g, " are")
    .replace(/'ve\b/g, " have")
    .replace(/'ll\b/g, " will")
    .replace(/'s\b/g, " is")
    .split(/[^\p{L}\p{N}]+/u)
    .filter(Boolean);
}

/** The Spanish words an English "not" can come from. */
const SPANISH_NEGATIONS = new Set(["no", "nunca", "jamás", "nada", "nadie", "ni", "sin", "tampoco", "ningún", "ninguno", "ninguna"]);
const NEGATIONS = new Set(["no", "not", "never", "nothing", "nobody", "none", "neither", "nor", "without", "nowhere"]);
const FILLERS = new Set("a an the to of i you he she we they it me him her us them my your is am are was were be been have has had do does did will would that this there".split(" "));
/** Enough of a word to know it again in another form ("forgot", "forgotten"). */
const stem = (w: string): string => w.slice(0, 4);
const negated = (words: string[]): boolean => words.some((w) => NEGATIONS.has(w));

/** Whether two English phrases share a word that carries meaning (any word, when one of them is
 * all small words). */
function overlaps(a: string[], b: string[]): boolean {
  const content = (ws: string[]) => ws.filter((w) => !FILLERS.has(w) && !NEGATIONS.has(w));
  const [ca, cb] = [content(a), content(b)];
  const [x, y] = ca.length && cb.length ? [ca, cb] : [a, b];
  const stems = new Set(y.map(stem));
  return x.some((w) => stems.has(stem(w)));
}

/** Whether `part` says nothing `whole` does not: it is a run of its words, or the other way round. */
function repeats(part: string, whole: string): boolean {
  const norm = (t: string) => englishWords(t.replace(/^\s*to\s+/i, "")).map(stem);
  const [a, b] = [norm(part), norm(whole)];
  const run = (x: string[]) => ` ${x.join(" ")} `;
  if (a.length === 0 || run(a).includes(run(b)) || run(b).includes(run(a))) return true;
  // The whole of it with something added ("have only just finished").
  let next = 0;
  for (const w of a) if (w === b[next]) next += 1;
  return b.length > 1 && next === b.length;
}

/** A meaning without the grammar notes a model likes to add in brackets. */
function plain(meaning: string): string {
  const bare = meaning
    .replace(/\s*[([][^()[\]]*[)\]]/g, "")
    .replace(/\s+/g, " ")
    .trim();
  return bare || meaning;
}

/** English words too common to show what a meaning covers. */
const FILLER = new Set(
  "i you he she it we they me him her us them my your his its our their a an the to of is am are was were be been have has had do does did will would can could there".split(" "),
);
/** A meaning that opens with a question word needs its Spanish one in the unit. */
const ASKING: Record<string, RegExp> = { how: /^c[oó]mo$/, where: /^d[oó]nde$/, when: /^cu[aá]ndo$/, why: /^por/, who: /^qui[eé]n|^que$/, what: /^qu[eé]$/ };

/** The words of the English sentence on either side of its marked part. */
function around(en: string | null): string[][] {
  return en && en.includes("⟦") ? en.split(/⟦[^⟦⟧]*⟧/).map(englishWords) : [];
}

/** Another wording that drags in two words of the rest of the sentence says more than the unit. */
function strays(alt: string, meaning: string, en: string | null): boolean {
  const pairs = (words: string[]) => words.slice(1).map((w, i) => `${words[i]} ${w}`);
  const own = new Set(pairs(englishWords(meaning)));
  const rest = new Set(around(en).flatMap(pairs));
  return pairs(englishWords(alt)).some((p) => rest.has(p) && !own.has(p));
}

/** A meaning that says "not" takes the "no" standing right before its unit. */
function withNo(unit: string, meaning: string, sentence: string): string {
  const parts = spanishWords(unit);
  if (!negated(englishWords(meaning)) || parts.some((w) => SPANISH_NEGATIONS.has(w))) return unit;
  const words = spanishWords(sentence);
  const at = words.findIndex((_, i) => parts.every((p, j) => words[i + j] === p));
  return at > 0 && words[at - 1] === "no" ? `no ${unit}` : unit;
}

/** Whether unit, meaning and marked English plainly do not cover the same thing. */
export function disagrees(unit: string, meaning: string, en: string | null, sentence: string): boolean {
  if (/…|\.\.\./.test(meaning) && !/…|\.\.\./.test(unit)) return true;
  const said = englishWords(meaning);
  const marked = /⟦([^⟦⟧]*)⟧/.exec(en ?? "")?.[1];
  if (marked !== undefined) {
    const shown = englishWords(marked);
    if (negated(shown) !== negated(said) || !overlaps(said, shown)) return true;
    // A word of the meaning that stands beside the mark ("try it again", "try" marked).
    const beside = around(en).flat();
    if (said.some((w) => !FILLER.has(w) && !shown.includes(w) && beside.includes(w))) return true;
  }
  const parts = spanishWords(unit);
  const asking = ASKING[said[0] ?? ""];
  if (asking && !parts.some((w) => asking.test(w))) return true;
  // "I still need to" for a unit that goes on to say what.
  if (parts.length > 1 && said.at(-1) === "to" && /(ar|er|ir)(me|te|se|lo|la|le|nos)?$/.test(parts.at(-1) ?? "")) return true;
  // "llevo … esperando" is "have been waiting": a gerund in the unit is in the meaning too.
  if (parts.length > 1 && parts.some((w) => /(ando|iendo|yendo)(me|te|se|lo|la|le|nos)?$/.test(w)) && !said.some((w) => /ing$/.test(w))) return true;
  // An English "not" comes from a Spanish one, which the unit then has to hold.
  if (negated(said) && !parts.some((w) => SPANISH_NEGATIONS.has(w))) return true;
  // A "no" right before a longer unit that the meaning knows nothing of was left out of it.
  if (parts.length > 1 && parts[0] !== "no" && !negated(said)) {
    const words = spanishWords(sentence);
    const at = words.findIndex((_, i) => parts.every((p, j) => words[i + j] === p));
    if (at > 0 && words[at - 1] === "no") return true;
  }
  return false;
}

/** The longest a word's own meaning may be, in words: past it, it explains rather than translates. */
const MAX_OWN_WORDS = 6;

/** The word call's answer: only the entries asked about, with a unit made of the sentence's words
 * that carries the word, and a meaning; an answer with nothing left is not an answer. */
export function parseWord(raw: string, asked: string[], sentence = ""): WordAnswer | null {
  let text = withoutThinking(raw).trim();
  const open = text.indexOf("{");
  const close = text.lastIndexOf("}");
  if (open < 0 || close < open) return null;
  text = text.slice(open, close + 1);
  let json: unknown;
  try {
    json = JSON.parse(text);
  } catch {
    return null;
  }
  const list = (json as { words?: unknown })?.words;
  if (!Array.isArray(list)) return null;
  const inSentence = new Set(spanishWords(sentence));
  const out: WordUnit[] = [];
  const unsure: string[] = [];
  for (const e of list) {
    if (typeof e !== "object" || e === null) continue;
    const o = e as Record<string, unknown>;
    const given = typeof o.key === "string" ? spanishWords(o.key).join(" ") : "";
    let unit = typeof o.unit === "string" ? o.unit.trim() : "";
    const said = typeof o.meaning === "string" ? o.meaning.trim() : "";
    const key = asked.find((w) => spanishWords(w).join(" ") === given)?.trim();
    if (!key || !unit || !said) continue;
    if (!unitCarries(unit, key)) continue;
    if (inSentence.size && !spanishWords(unit).every((w) => inSentence.has(w))) continue;
    if (out.some((u) => u.key === key)) continue;
    // An ellipsis between words that stand next to each other marks no gap.
    const joined = unit.replace(/\s*(…|\.\.\.)\s*/g, " ").trim();
    if (joined !== unit && ` ${spanishWords(sentence).join(" ")} `.includes(` ${spanishWords(joined).join(" ")} `)) unit = joined;
    // One wording is the answer; a second one joined on with ";" or " / " is another way to say it.
    const [meaning = "", ...more] = plain(said).split(/\s*;\s*|\s+\/\s+/).filter(Boolean);
    if (!meaning) continue;
    unit = withNo(unit, meaning, sentence);
    const en = typeof o.en === "string" && o.en.trim() ? o.en.trim() : null;
    // Other wordings belong to a phrase. A single word's other meanings are the dictionary's.
    const other: string[] = [];
    if (spanishWords(unit).length > 1) {
      for (const x of [...more, ...(Array.isArray(o.other) ? o.other : [])]) {
        if (typeof x !== "string") continue;
        const alt = plain(x.trim());
        if (other.length < 2 && !repeats(alt, meaning) && !strays(alt, meaning, en) && !other.some((k) => repeats(alt, k))) other.push(alt);
      }
    }
    if (disagrees(unit, meaning, en, sentence)) unsure.push(key);
    const own = typeof o.word === "string" ? plain(o.word.trim()).split(/\s*;\s*|\s+\/\s+/)[0]!.trim() : "";
    const wider = spanishWords(unit).length > spanishWords(key).length;
    out.push({ key, unit, meaning, ...(wider && own && own.split(/\s+/).length <= MAX_OWN_WORDS ? { own } : {}), other, en });
  }
  if (!out.length) return null;
  return unsure.length ? { words: out, unsure } : { words: out };
}

/** What is left of an answer still unsure after the second ask: the meaning stays, the English is
 * not marked, since the mark is what disagreed. */
function unmarked(answer: WordAnswer): WordUnit[] {
  return answer.words.map((w) => (answer.unsure?.includes(w.key) && w.en ? { ...w, en: w.en.replace(/[⟦⟧]/g, "") } : w));
}

/** The word call: ask, and ask once more when the answer is not in the form asked or its parts do
 * not cover the same words. `ask` is one call to the model. */
export async function answerWord(
  job: Pick<TranslateJob, "text" | "sentence" | "english" | "words">,
  ask: (prompt: string) => Promise<string>,
): Promise<WordAnswer | { error: string }> {
  const sentence = job.sentence ?? job.text;
  const words = job.words ?? [];
  let first: WordAnswer | null = null;
  let last = "the answer was not in the form asked";
  for (const strict of [false, true]) {
    try {
      const raw = await ask(wordPrompt(sentence, job.english ?? null, words, strict, first?.unsure));
      const parsed = parseWord(raw, words, sentence);
      if (!parsed) continue;
      if (parsed.unsure && !strict) {
        first = parsed;
        continue;
      }
      const got = unmarked(parsed);
      // A word the second answer left out keeps what the first said of it.
      const kept = first ? unmarked(first).filter((w) => !got.some((g) => g.key === w.key)) : [];
      return { words: [...got, ...kept] };
    } catch (e) {
      last = e instanceof Error ? e.message : String(e);
      // A model that is not there, or a timeout, will not be better a second time in a row.
      if (/timed out/.test(last)) break;
    }
  }
  return first ? { words: unmarked(first) } : { error: last };
}

/** How a model that thinks aloud opens, without the tags that would say so. */
const THINKING_ALOUD = /^\W*(thinking\b|the user (wants|is asking|asks|wrote)|(okay|ok|alright|let me|i need to|we need to)\b[^.]*\b(translat|user))/i;

/** A selection's translation: what stands in the tags asked for. An answer with no tags is taken only
 * when it can be one: `source` says how long the text was, and a model thinking aloud writes more. */
export function parseSpan(raw: string, source = ""): SpanAnswer | null {
  let t = withoutThinking(raw).trim();
  const inside = lastBlock(t, "translation") ?? block(t, "text");
  if (inside) t = inside;
  else if (THINKING_ALOUD.test(t) || (source && t.length > source.length * 3 + 60)) return null;
  t = t.replace(/<\/?[a-z]+\s*>/gi, "").replace(/^["'“”‘’«»\s]+|["'“”‘’«»\s]+$/g, "");
  return t ? { text: t } : null;
}

/** The JSON object in a model's answer: the first `{` to the last `}`, chatter dropped. The host
 * does the checking; this only gets the object out. */
export function jsonIn(raw: string): unknown | null {
  const t = withoutThinking(raw).trim();
  const open = t.indexOf("{");
  const close = t.lastIndexOf("}");
  if (open < 0 || close <= open) return null;
  try {
    return JSON.parse(t.slice(open, close + 1));
  } catch {
    return null;
  }
}

/** The lesson parts call's answer: the parts asked for, with a kind; an answer with none is not
 * an answer. */
export function parseLessonParts(raw: string): LessonPartsAnswer | null {
  const j = jsonIn(raw) as { parts?: unknown } | null;
  if (!j || !Array.isArray(j.parts)) return null;
  const parts: LessonPart[] = [];
  for (const p of j.parts) {
    if (typeof p !== "object" || p === null) continue;
    const o = p as Record<string, unknown>;
    const text = typeof o.text === "string" ? o.text.trim() : "";
    if (!text) continue;
    const kind =
      o.kind === "word" || o.kind === "unit" || o.kind === "sentence" ? (o.kind as LessonPart["kind"]) : "phrase";
    if (!parts.some((x) => x.text.toLocaleLowerCase() === text.toLocaleLowerCase())) {
      parts.push({ text, kind });
    }
  }
  return parts.length ? { parts } : null;
}

/** The lesson section call's answer: the blocks, as the model wrote them. An answer with no
 * blocks is not an answer. */
export function parseLessonSection(raw: string): LessonSectionAnswer | null {
  const j = jsonIn(raw) as { en?: unknown; blocks?: unknown } | null;
  if (!j || !Array.isArray(j.blocks) || j.blocks.length === 0) return null;
  return { blocks: j.blocks, ...(typeof j.en === "string" ? { en: j.en } : {}) };
}

/** Ask the model, then once more with a stricter ask when the answer was not in the form asked. */
export async function translate(job: TranslateJob): Promise<Answer> {
  try {
    const local = !!job.localBaseUrl && !!String(job.localBaseUrl).trim();
    if (!local && job.claude !== true) return { error: "the job does not say where it runs" };
    if (local && !String(job.model ?? "").trim()) return { error: "the translator needs a local model name" };
    if (typeof job.text !== "string" || !job.text.trim()) return { error: "there is nothing to translate" };
    if (job.text.length > MAX_TEXT_CHARS) return { error: "the text is too long to translate" };
    const task = job.task;
    if (
      task !== "render" &&
      task !== "check" &&
      task !== "english" &&
      task !== "span" &&
      task !== "word" &&
      task !== "lesson_parts" &&
      task !== "lesson_section"
    )
      return { error: "unknown task" };
    const asked = { ...job, timeoutMs: job.timeoutMs ?? TIMEOUTS[task] } as TranslateJob;
    const ends = job.wholeMs ? Date.now() + job.wholeMs : Infinity;
    const ask = (sent: TranslateJob, prompt: string, opts: { think?: boolean } = {}): Promise<string> => {
      const timeoutMs = Math.min(asked.timeoutMs ?? Infinity, ends - Date.now());
      if (timeoutMs <= 0) return Promise.reject(new Error("timed out"));
      return askClaude({ ...sent, timeoutMs } as unknown as TitleJob, prompt, { ...opts, system: SYSTEM });
    };
    if (task === "word") return await answerWord(asked, (prompt) => ask(asked, prompt));
    const prompt = (strict: boolean): string => {
      if (task === "check") return checkPrompt(job.text, strict);
      if (task === "english") return englishPrompt(job.text, strict);
      if (task === "span") return spanPrompt(job.text, job.to === "en" ? "en" : "es", job.band ?? "A1", strict);
      if (task === "lesson_parts") return lessonPartsPrompt(asked.text, asked.sentence ?? null, asked.english ?? null, strict);
      if (task === "lesson_section") {
        const inp: LessonSectionInput = {
          part: asked.text,
          selection: asked.selection ?? asked.text,
          sentence: asked.sentence ?? null,
          english: asked.english ?? null,
          dictionary: asked.dictionary ?? "",
          grammar: asked.grammar ?? "",
          band: asked.band ?? "A1",
          dialectRules: asked.dialectRules ?? "Spain Spanish",
          maxWords: asked.maxWords ?? 85,
        };
        return lessonSectionPrompt(inp, (asked.feedback as LessonFeedback | null) ?? null, strict);
      }
      return renderPrompt(job as PromptJob, strict);
    };
    let last = "the answer was not in the form asked";
    for (const strict of [false, true]) {
      try {
        // A lesson section thinks: without it the model said "se" stands in for "le", which is
        // wrong. The quick parts call does not.
        const think = task === "lesson_section";
        const sent = think ? { ...asked, localThinkingTokens: LESSON_THINKING_TOKENS } : asked;
        const raw = await ask(sent, prompt(strict), { think });
        const parsed =
          task === "render"
            ? parseRender(raw)
            : task === "check"
              ? parseCheck(raw)
              : task === "english"
                ? parseEnglish(raw)
                : task === "span"
                ? parseSpan(raw, job.text)
                : task === "lesson_parts"
                  ? parseLessonParts(raw)
                  : parseLessonSection(raw);
        if (parsed) return task === "lesson_section" && strict ? { ...(parsed as LessonSectionAnswer), strict: true } : parsed;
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
