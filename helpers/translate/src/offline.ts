// The offline translator: a small engine on the processor (Mozilla's Bergamot, the one in Firefox)
// that puts a text into the other language at once, before a model has answered or when none can be asked. It needs no model
// server, no graphics card and no network: the host names the folder its files are in.
//
// - The engine knows nothing of Markdown, so a text goes through it line by line: list, heading
//   and quote marks stay outside, bold and italic travel as HTML tags (the engine moves those with
//   the words they belong to) and come back as Markdown.
// - Every line is checked for its placeholders and links. One that lost something is done again
//   without its emphasis, then in the pieces between its placeholders, where nothing can be lost.
//   What still does not come out right stays as it was written.
// - With `mark`, a part of the text is followed through the translation: the answer says which
//   words of it that part became.

import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import zlib from "node:zlib";

export interface OfflineJob {
  task: "offline";
  text: string;
  /** The language to put it in; the text is in the other one. */
  to: "en" | "es";
  /** The folder with the engine and its models. */
  dir: string;
  /** A part of `text` whose own translation is asked for. */
  mark?: string;
}

export type OfflineAnswer = {
  text: string;
  /** What the marked part says. */
  meaning?: string;
  /** `text` with the words of the marked part between ⟦ and ⟧, when they stand together. */
  marked?: string;
};

/** Translates texts, in HTML mode or as plain text. The answers are in the order asked. */
export type Engine = (texts: string[], html: boolean) => string[];

const PLACEHOLDER = /⟦\d+⟧/g;
const LINK = /\]\(⟦\d+⟧\)/g;
/** Quote marks, then a heading, a list mark or a task box: what a line starts with. */
const LEAD = /^(\s*(?:>\s?)*(?:#{1,6}\s+|(?:[-*+•]|\d{1,4}[.)])\s+(?:\[[ xX]\]\s+)?)?)/;
/** What the host refuses in a translation that the text did not have. */
const MARKUP = /https?|:\/\/|www\.|mailto:|`|~~~|<[a-z/!]/i;

const EMPHASIS: { tag: string; mark: string; find: RegExp }[] = [
  { tag: "b", mark: "**", find: /\*\*(?=\S)(.+?)(?<=\S)\*\*/g },
  { tag: "b", mark: "**", find: /(?<![\p{L}\p{N}_])__(?=\S)(.+?)(?<=\S)__(?![\p{L}\p{N}_])/gu },
  { tag: "s", mark: "~~", find: /~~(?=\S)(.+?)(?<=\S)~~/g },
  { tag: "i", mark: "*", find: /(?<![\p{L}\p{N}*])\*(?=[^\s*])([^*]+?)(?<=[^\s*])\*(?![\p{L}\p{N}*])/gu },
  { tag: "i", mark: "*", find: /(?<![\p{L}\p{N}_])_(?=[^\s_])([^_]+?)(?<=[^\s_])_(?![\p{L}\p{N}_])/gu },
];

const sorted = (text: string, what: RegExp): string => (text.match(what) ?? []).sort().join("");
const words = (text: string): number => text.match(/[\p{L}\p{M}\p{N}]+/gu)?.length ?? 0;
const hasWords = (text: string): boolean => /\p{L}/u.test(text.replace(PLACEHOLDER, ""));
const escape = (text: string): string => text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const unescape = (text: string): string =>
  text.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&#39;|&apos;/g, "'").replace(/&nbsp;/g, " ").replace(/&amp;/g, "&");

/** Emphasis as HTML tags, the rest escaped; null when the line has none. */
function toHtml(line: string): string | null {
  const start = escape(line);
  let out = start;
  for (const e of EMPHASIS) out = out.replace(e.find, `<${e.tag}>$1</${e.tag}>`);
  return out === start ? null : out;
}

/** The line without its emphasis marks. */
function bare(line: string): string {
  return EMPHASIS.reduce((t, e) => t.replace(e.find, "$1"), line);
}

/** The engine's HTML with each tag closed up: neighbours joined, blanks moved outside, empty ones
 * dropped. */
function tidy(html: string, tag: string): string {
  return html
    .replace(new RegExp(`</${tag}>(\\s*)<${tag}>`, "g"), "$1")
    .replace(new RegExp(`<${tag}>(\\s*)([\\s\\S]*?)(\\s*)</${tag}>`, "g"), (_, a: string, inner: string, b: string) => (inner ? `${a}<${tag}>${inner}</${tag}>${b}` : a + b));
}

function fromHtml(html: string): string {
  let out = html;
  for (const tag of ["b", "s", "i"]) {
    const mark = EMPHASIS.find((e) => e.tag === tag)?.mark ?? "";
    out = tidy(out, tag).replace(new RegExp(`</?${tag}>`, "g"), mark);
  }
  return unescape(out);
}

/** Whether a translated line still has everything its original had, and nothing it must not. */
export function lineHolds(original: string, translated: string): boolean {
  if (!translated.trim()) return false;
  if (sorted(original, PLACEHOLDER) !== sorted(translated, PLACEHOLDER)) return false;
  if (sorted(original, LINK) !== sorted(translated, LINK)) return false;
  if (sorted(original, /[[\]⟦⟧]/g) !== sorted(translated, /[[\]⟦⟧]/g)) return false;
  if (MARKUP.test(translated) && !MARKUP.test(original)) return false;
  // An engine that lost its way says the same thing over and over.
  return words(translated) <= words(original) * 3 + 6;
}

/** A line done in the pieces between its placeholders and links: nothing can be lost. */
function inPieces(line: string, engine: Engine): string {
  const parts = bare(line).split(/(\]\(⟦\d+⟧\)|⟦\d+⟧|[[\]])/);
  const asked = parts.map((p) => (/^(\]\(|⟦|[[\]]$)/.test(p) || !hasWords(p) ? null : p.trim()));
  const answers = engine(
    asked.filter((p): p is string => p !== null),
    false,
  );
  let n = 0;
  return parts
    .map((p, i) => {
      const a = asked[i];
      if (a === null || a === undefined) return p;
      const got = answers[n++]?.trim() ?? "";
      return lineHolds(a, got) ? (/^\s*/.exec(p)?.[0] ?? "") + got + (/\s*$/.exec(p)?.[0] ?? "") : p;
    })
    .join("");
}

/** Put a text into the other language, its Markdown and placeholders kept. */
export function offlineText(text: string, engine: Engine): string {
  const lines = text.split("\n").map((raw) => {
    const lead = LEAD.exec(raw)?.[0] ?? "";
    const rest = raw.slice(lead.length);
    const body = rest.trim();
    return { lead, body, end: rest.slice(rest.trimEnd().length), html: toHtml(body), skip: !hasWords(body), out: body };
  });
  const wanted = lines.filter((l) => !l.skip);
  const pass = (some: typeof lines, html: boolean, input: (l: (typeof lines)[number]) => string, read: (s: string) => string) => {
    if (!some.length) return some;
    const answers = engine(some.map(input), html);
    return some.filter((l, i) => {
      const got = read(answers[i] ?? "").trim();
      if (!lineHolds(l.body, got)) return true;
      l.out = got;
      return false;
    });
  };
  const styled = pass(wanted.filter((l) => l.html !== null), true, (l) => l.html ?? "", fromHtml);
  const plain = pass([...wanted.filter((l) => l.html === null), ...styled], false, (l) => bare(l.body), (s) => s);
  for (const l of plain) l.out = inPieces(l.body, engine);
  return lines.map((l) => l.lead + l.out + l.end).join("\n");
}

/** Translate a sentence and say what one part of it became. */
export function offlineMarked(text: string, mark: string, engine: Engine): OfflineAnswer {
  const alone = engine([mark], false)[0]?.trim() ?? "";
  const at = placeOf(text, mark);
  if (at < 0) return { text: offlineText(text, engine), ...(alone ? { meaning: alone } : {}) };
  const end = at + mark.length;
  const html = tidy(engine([`${escape(text.slice(0, at))}<b>${escape(text.slice(at, end))}</b>${escape(text.slice(end))}`], true)[0] ?? "", "b").trim();
  const plain = unescape(html.replace(/<\/?b>/g, ""));
  const runs = [...html.matchAll(/<b>([\s\S]*?)<\/b>/g)].map((m) => unescape(m[1] ?? "").replace(/^[\s.,;:]+|[\s.,;:]+$/g, ""));
  const together = runs.length === 1 && hasWords(runs[0] ?? "");
  const shown = together ? unescape(html.replace("<b>", "⟦").replace("</b>", "⟧")) : plain;
  // The words found in the sentence are the better meaning, unless they are only half of what was
  // asked about ("have" for "hace falta"): then the part is better said on its own.
  const found = together && words(runs[0] ?? "") * 2 > words(mark) ? runs[0] : undefined;
  const meaning = found ?? alone;
  return { text: plain, ...(meaning ? { meaning } : {}), ...(together && found ? { marked: shown } : {}) };
}

/** Where a part stands in its sentence, as whole words, whatever its capitals; -1 when nowhere. */
function placeOf(text: string, mark: string): number {
  const [hay, needle] = [text.toLocaleLowerCase(), mark.toLocaleLowerCase()];
  if (!needle || hay.length !== text.length) return -1;
  const letter = (c: string | undefined) => c !== undefined && /[\p{L}\p{M}\p{N}]/u.test(c);
  for (let i = hay.indexOf(needle); i >= 0; i = hay.indexOf(needle, i + 1)) {
    if (!(letter(hay[i - 1]) && letter(needle[0])) && !(letter(hay[i + needle.length]) && letter(needle.at(-1)))) return i;
  }
  return -1;
}

// ---- The engine ----

/** What is used of the engine's module. */
interface Memory {
  getByteArrayView(): Uint8Array;
}
interface List<T> {
  push_back(v: T): void;
  delete(): void;
}
interface Bergamot {
  AlignedMemory: new (size: number, alignment: number) => Memory;
  AlignedMemoryList: new () => List<Memory>;
  TranslationModel: new (from: string, to: string, config: string, model: Memory, shortlist: Memory, vocabs: List<Memory>, quality: null) => unknown;
  BlockingService: new (config: { cacheSize: number }) => {
    translate(model: unknown, texts: List<string>, options: List<object>): { size(): number; get(i: number): { getTranslatedText(): string }; delete(): void };
  };
  VectorString: new () => List<string>;
  VectorResponseOptions: new () => List<object>;
}
type Loader = (module: object) => Bergamot;

/** How the engine is set up for these models: the settings Firefox uses. */
const CONFIG = {
  "beam-size": "1",
  normalize: "1.0",
  "word-penalty": "0",
  "max-length-break": "128",
  "mini-batch-words": "1024",
  workspace: "128",
  "max-length-factor": "2.0",
  "skip-cost": "true",
  "cpu-threads": "0",
  quiet: "true",
  "quiet-translation": "true",
  "gemm-precision": "int8shiftAlphaAll",
  alignment: "soft",
};

/** Start the engine with the models for one direction. */
export async function startEngine(dir: string, to: "en" | "es"): Promise<Engine> {
  const loader = fs.readFileSync(new URL("./bergamot/bergamot-translator.js", import.meta.url), "utf8");
  const load = vm.runInThisContext(`${loader}\nloadBergamot`, { filename: "bergamot-translator.js" }) as Loader;
  const wasm = fs.readFileSync(path.join(dir, "bergamot-translator.wasm"));
  const engine = await new Promise<Bergamot>((resolve, reject) => {
    const made = load({
      wasmBinary: new Uint8Array(wasm).buffer,
      INITIAL_MEMORY: 41_943_040,
      print: () => undefined,
      printErr: () => undefined,
      onAbort: () => reject(new Error("the offline translator did not start")),
      // The module is whole only once this call is over.
      onRuntimeInitialized: () => queueMicrotask(() => resolve(made)),
    });
  });
  const pair = to === "es" ? "enes" : "esen";
  const memory = (file: string, alignment: number): Memory => {
    const bytes = zlib.zstdDecompressSync(fs.readFileSync(path.join(dir, file)));
    const m = new engine.AlignedMemory(bytes.length, alignment);
    m.getByteArrayView().set(bytes);
    return m;
  };
  const vocabs = new engine.AlignedMemoryList();
  vocabs.push_back(memory("vocab.spm.zst", 64));
  const config = `\n${Object.entries(CONFIG)
    .map(([k, v]) => `            ${k}: ${v}\n`)
    .join("")}            `;
  const model = new engine.TranslationModel(to === "es" ? "en" : "es", to, config, memory(`model.${pair}.zst`, 256), memory(`lex.${pair}.zst`, 64), vocabs, null);
  const service = new engine.BlockingService({ cacheSize: 0 });
  return (texts, html) => {
    // The engine fails on an empty text, so it is never given one.
    const asked = texts.map((t, i) => ({ t, i })).filter((x) => x.t.trim());
    const out = texts.map(() => "");
    if (!asked.length) return out;
    const list = new engine.VectorString();
    const options = new engine.VectorResponseOptions();
    for (const x of asked) {
      list.push_back(x.t);
      options.push_back({ qualityScores: false, alignment: html, html });
    }
    const answers = service.translate(model, list, options);
    asked.forEach((x, n) => (out[x.i] = answers.get(n).getTranslatedText()));
    answers.delete();
    list.delete();
    options.delete();
    return out;
  };
}

export async function offline(job: OfflineJob): Promise<OfflineAnswer | { error: string }> {
  try {
    if (job.to !== "en" && job.to !== "es") return { error: "a text is translated to en or es" };
    const engine = await startEngine(job.dir, job.to);
    return job.mark ? offlineMarked(job.text, job.mark, engine) : { text: offlineText(job.text, engine) };
  } catch (e) {
    return { error: e instanceof Error ? e.message : "the offline translator failed" };
  }
}
