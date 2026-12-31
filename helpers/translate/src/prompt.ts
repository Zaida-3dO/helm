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
 * The unit must contain the word asked about; the parser throws away an answer whose unit leaves
 * it out (a wrong hint is worse than none), and `doubted` names the words of a first answer whose
 * unit, meaning and marked English did not say the same thing. */
export function wordPrompt(sentence: string, english: string | null, words: string[], strict: boolean, doubted: string[] = []): string {
  const ask = words
    .map((w) => `- ${w}`)
    .join("\n");
  const parts = [
    "You explain Spanish words to one learner, in the sentence they appear in. You do not answer the message and you add nothing.",
    `<sentence>\n${sentence}\n</sentence>`,
    english ? `<english_original>\n${english}\n</english_original>` : "",
    `For each word or phrase below, work out the whole sentence first (the English original is what the message said before it was put into Spanish, when there is one):`,
    ask,
    [
      `- unit: the words of the sentence that together make the meaning the English has here, as written. It must contain the word asked about. Ask what the word would mean by itself: when that is what it means here, the unit is that word alone ("todavía" in "todavía no ha llegado" is "yet": the unit is not the clause around it). When the meaning only comes from several words together, take all of them: weather and feelings said with "hace" or "tener" ("hace calor" is "it is hot", not "heat"); a verb with the pronouns it needs, which includes the "me" or "le" of verbs like "encantar" ("me encanta" is "I love"); "volver a", "acabar de", "dejar de", "tener que" together with the verb that follows; "llevar" with a time and an "-ando" or "-iendo" verb ("llevo un año viviendo aquí" for "llevo": unit "llevo … viviendo", meaning "I have been living", both ends in the meaning); a set expression, a verb with its noun among them ("dar un paseo", "tener ganas de"); and a "no" that changes what they mean. An expression split by other words is one unit with an ellipsis where the gap is ("hace … calor").`,
      `- en: the whole sentence in English, with the part that stands for the unit wrapped in ⟦ and ⟧, but only when you can point at it reliably; without the marks when you cannot.`,
      `- meaning: what the unit means in this sentence, in short plain English: one wording only (no ";" or "/"), no brackets, no grammar notes, no "…". With a verb in the unit, say who does it ("I pushed", not "pushed"). It covers exactly the words of the unit, no more and no less: go through them one by one, each is in it ("dar tiempo" has the "time"). It says the same as the marked part of en.`,
      `- other: only for a unit of two or more words: at most two other natural ways to say that same meaning in English in THIS sentence, for the same person and time (as "it is windy" and "there is wind" are). Only wordings an English speaker would really say. Never another sense of the words, never a part of meaning. [] when unsure, and always [] for a single word.`,
    ].join("\n"),
    [
      "Examples:",
      `"Se me ha caído el vaso." for "caído" -> unit "se me ha caído", en "⟦I dropped⟧ the glass.", meaning "I dropped", other []`,
      `"En verano hace calor." for "calor" -> unit "hace calor", en "In summer ⟦it is hot⟧.", meaning "it is hot", other ["it gets hot"]`,
      `"No tengo por qué ir." for "tengo" -> unit "no tengo por qué", en "⟦I don't have to⟧ go.", meaning "I don't have to", other ["I don't need to"]`,
      `"Vuelve a llamarme luego." for "Vuelve" -> unit "vuelve a llamarme", en "⟦Call me again⟧ later.", meaning "call me again", other ["phone me back"]`,
      `"Todavía no ha llegado." for "Todavía" -> unit "todavía", en "He has not arrived ⟦yet⟧.", meaning "yet", other []`,
    ].join("\n"),
    [
      "Answer only JSON, no other text:",
      '{"words":[{"key": the word asked about as written above, "unit": ..., "en": ..., "meaning": ..., "other": [...]}]}',
      "One entry for each word asked about; never a word that was not asked about.",
    ].join("\n"),
  ];
  if (doubted.length) {
    parts.push(
      `In your last answer the unit, the meaning and the marked part of en did not cover the same words for: ${doubted.join(", ")}. Look again: the unit takes every word the meaning needs and no others, and the marked part says the same as the meaning.`,
    );
  }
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
