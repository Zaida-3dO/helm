// The prompts for the translate helper. The host decides everything that varies (the reader's
// level and known words, the dialect, how many unknown words are allowed) and sends it on the
// job; this file only turns that data into text.

/** A word offered to the translator to use when it fits. */
export interface TargetWord {
  lemma: string;
  gloss?: string | null;
}

/** What the host knows about the reader, for a rendering. */
export interface Pitch {
  band: string;
  bandWords: string;
  dialectRules: string;
  /** The percentage of every 100 words that should come from the known list (95, not 0.95). */
  coveragePct: number;
  maxNew: number;
  grammar: string;
  nextGrammar: string;
  known: string[];
  targets: TargetWord[];
}

/** Why the last attempt was not good enough, for a second try. */
export interface Feedback {
  hard: string[];
  knownPct: number;
  /** The last version lost, repeated or changed a placeholder, or added markup of its own. */
  placeholders?: boolean;
}

export type RenderMode = "full" | "summary" | "own";

export interface PromptJob extends Partial<Pitch> {
  mode?: RenderMode;
  text: string;
  feedback?: Feedback | null;
  /** For a span: the language to translate into. */
  to?: "en" | "es";
}

/** The system part: stable for one reader profile, so a server's prefix cache can help. */
export function systemPrompt(p: Pitch): string {
  const targets = p.targets.map((t) => (t.gloss ? `${t.lemma} (${t.gloss})` : t.lemma)).join(", ");
  return [
    "You rewrite English chat messages as Spanish for one learner to read. You do not answer the message and you add nothing:",
    "you only say the same thing in Spanish.",
    `Learner level: ${p.band} (${p.bandWords}). Dialect: ${p.dialectRules}.`,
    "Rules:",
    `1. About ${p.coveragePct} of every 100 words must come from KNOWN WORDS (any form of a word counts: conjugations, plurals,`,
    `   gender). Use at most ${p.maxNew} words that are not in KNOWN WORDS.`,
    "2. Use a TARGET WORD when it fits naturally. Never force one in.",
    `3. Grammar: use ${p.grammar}. You may use ${p.nextGrammar} once or twice. Nothing harder.`,
    "4. Short sentences. Keep the meaning; drop nuance before you reach for a hard word. Never invent facts.",
    "5. Keep names, product names and technical terms (commit, branch, bug, API, pull request...) exactly as written.",
    "6. Keep every placeholder such as ⟦3⟧ exactly once and unchanged. They stand for code, paths, links, numbers and ids.",
    "7. Keep the Markdown structure: headings, list items, bold, line breaks.",
    "8. Write accents, ñ, ¿ and ¡ correctly.",
    `KNOWN WORDS: ${p.known.join(", ")}`,
    `TARGET WORDS: ${targets}`,
    "Answer in exactly this form and nothing else:",
    "<es>",
    "the Spanish",
    "</es>",
    "<words>",
    "one line for each word you used that is not in KNOWN WORDS: word as written | dictionary form | short English meaning here",
    "</words>",
  ].join("\n");
}

/** The user turn for a rendering. `strict` is the retry after an answer in the wrong form. */
export function renderPrompt(job: PromptJob, strict: boolean): string {
  const pitch = pitchOf(job);
  const mode = job.mode ?? "full";
  const parts = [systemPrompt(pitch)];
  if (mode === "own") {
    parts.push("The learner wrote this in English. Write what they would say, in the simplest correct Spanish.");
  } else if (mode === "summary") {
    parts.push("Write only a short summary in Spanish: 2 to 5 sentences saying what the message says and what it needs from the reader.");
  }
  if (job.feedback) {
    const f = job.feedback;
    if (f.placeholders) {
      parts.push(
        "Your last version lost, repeated or changed a placeholder, or added a link or code of its own. Keep every placeholder such as ⟦1⟧ exactly once and exactly as written, and add no links, addresses, HTML or code.",
      );
    }
    if (f.hard.length > 0) {
      parts.push(
        `Your last version used too many hard words: ${f.hard.join(", ")}. Only ${f.knownPct}% were known; aim for ${pitch.coveragePct}%. Rewrite it with simpler words from KNOWN WORDS.`,
      );
    }
  }
  parts.push(`<message>\n${job.text}\n</message>`);
  if (strict) parts.push("Answer only in the form asked: <es>the Spanish</es> then <words>…</words>. No other text.");
  return parts.join("\n\n");
}

/** The "check" call: fix the learner's Spanish and say which words and tenses were right. */
export function checkPrompt(text: string, strict: boolean): string {
  const parts = [
    "You check Spanish written by a learner. You do not answer it and you add nothing.",
    `The learner wrote this Spanish:\n<text>\n${text}\n</text>`,
    [
      "Answer exactly in this form and nothing else:",
      "<fixed>",
      "the same message in correct Spanish with the smallest changes, accents added",
      "</fixed>",
      "<words>",
      "one line per word the learner wrote: as written | dictionary form | ok or wrong | correct form",
      "</words>",
      "<grammar>",
      "comma-separated tenses used correctly, from: present, preterite, imperfect, future, conditional, perfect, subjunctive, imperative, ir-a, reflexive",
      "</grammar>",
    ].join("\n"),
  ];
  if (strict) parts.push("Answer only in the form asked. No other text.");
  return parts.join("\n\n");
}

/** The "word" call: what a word or phrase means in this one sentence, and the words that go with it.
 * The unit must contain the word asked about, so the prompt says it and gives examples; an answer
 * whose unit leaves the word out is thrown away by the parser (a wrong hint is worse than none). */
export function wordPrompt(sentence: string, english: string | null, words: string[], strict: boolean): string {
  const ask = words
    .map((w) => `- ${w}`)
    .join("\n");
  const parts = [
    "You explain Spanish words to one learner, in the sentence they appear in. You do not answer the message and you add nothing.",
    `<sentence>\n${sentence}\n</sentence>`,
    english ? `<english_original>\n${english}\n</english_original>` : "",
    `For each word below, working out the whole sentence first (the English original is what the message said before it was put into Spanish, when there is one):`,
    ask,
    [
      `- unit: the words of the sentence that belong together with it and carry its meaning here. It must contain the word asked about, as written in the sentence. A verb with its pronouns and its little words is one unit ("se me ha olvidado", "tengo que darme cuenta"); an expression split by other words is one unit with an ellipsis where the gap is ("hace … viento"); a single word that stands alone is itself.`,
      `- meaning: what the unit means in this sentence, in English, a few words. Read the sentence, not the word on its own: "hace viento" is "it is windy", not "it makes wind".`,
      "- other: up to three other meanings the unit can have in a different sentence, never repeating meaning. Fewer or none is fine.",
      "- en: the whole sentence in English, with the part standing for the unit wrapped in ⟦ and ⟧, but only when you can point at it reliably; without the marks when you cannot.",
    ].join("\n"),
    [
      "Examples of the answer (the units shown are the ones a learner would see):",
      `sentence "Se me ha olvidado la llave." for "olvidado" -> unit "se me ha olvidado", meaning "I forgot (it slipped my mind)", en "⟦I forgot⟧ the key."`,
      `sentence "Hace viento en otoño." for "viento" -> unit "hace … viento" or "hace viento", meaning "it is windy", en "It ⟦is windy⟧ in autumn."`,
      `sentence "Tengo que darme cuenta." for "darme" -> unit "tengo que darme cuenta", meaning "I have to realize", en "I ⟦have to realize⟧ it."`,
    ].join("\n"),
    [
      "Answer only JSON, no other text:",
      '{"words":[{"key": the word asked about as written above, "unit": ..., "meaning": ..., "other": [...], "en": ...}]}',
      "One entry for each word asked about; never a word that was not asked about.",
    ].join("\n"),
  ];
  if (strict) parts.push("Answer only the JSON asked for: nothing before it, nothing after it.");
  return parts.filter(Boolean).join("\n\n");
}

/** The "span" call: a selection translated on its own. */
export function spanPrompt(text: string, to: "en" | "es", band: string, strict: boolean): string {
  const target = to === "en" ? "English" : `simple Spanish at level ${band}`;
  const parts = [`Translate this into ${target}. Answer with only the translation.`, `<text>\n${text}\n</text>`];
  if (strict) parts.push("Reply with the translation alone: no quotes, no notes, no tags.");
  return parts.join("\n\n");
}

function pitchOf(job: PromptJob): Pitch {
  return {
    band: job.band ?? "A1",
    bandWords: job.bandWords ?? "beginner",
    dialectRules: job.dialectRules ?? "Spain Spanish",
    coveragePct: job.coveragePct ?? 95,
    maxNew: job.maxNew ?? 3,
    grammar: job.grammar ?? "the present tense",
    nextGrammar: job.nextGrammar ?? "the next tense",
    known: job.known ?? [],
    targets: job.targets ?? [],
  };
}
