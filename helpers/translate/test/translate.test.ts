import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { checkPrompt, lessonPartsPrompt, lessonSectionPrompt, renderPrompt, SCENE_ICONS, spanPrompt, wordPrompt } from "../src/prompt.ts";
import { parseCheck, parseLessonParts, parseLessonSection, parseRender, parseSpan, parseWord, translate, unitCarries, type TranslateJob } from "../src/translate.ts";

/** A stand-in claude: answers each run with the next entry of a script (the last one repeats). */
function fakeClaude(answers: string[]): { command: string; commandArgs: string[]; runs: () => number } {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "helm-translate-"));
  const state = path.join(dir, "n.txt");
  fs.writeFileSync(state, "0");
  const script = path.join(dir, "fake.mjs");
  fs.writeFileSync(
    script,
    `import fs from "node:fs";
const n = Number(fs.readFileSync(${JSON.stringify(state)}, "utf8"));
fs.writeFileSync(${JSON.stringify(state)}, String(n + 1));
const answers = ${JSON.stringify(answers)};
process.stdin.resume();
process.stdin.on("end", () => {
  const a = answers[Math.min(n, answers.length - 1)];
  process.stdout.write(JSON.stringify({ type: "system", subtype: "init" }) + "\\n");
  process.stdout.write(JSON.stringify({ type: "result", subtype: "success", is_error: false, result: a }) + "\\n");
  setTimeout(() => process.exit(0), 10);
});
`,
  );
  return { command: process.execPath, commandArgs: [script], runs: () => Number(fs.readFileSync(state, "utf8")) };
}

const PITCH = {
  band: "A1",
  bandWords: "beginner",
  dialectRules: "Spain Spanish: tú",
  coveragePct: 95,
  maxNew: 3,
  grammar: "present tense, ser/estar",
  nextGrammar: "the preterite",
  known: ["ser", "casa", "tener"],
  targets: [{ lemma: "trabajar", gloss: "to work" }, { lemma: "hoy" }],
};

function job(over: Partial<TranslateJob>): TranslateJob {
  return {
    task: "render",
    text: "The build ⟦1⟧ passed.",
    ...PITCH,
    model: "local-model",
    localBaseUrl: "http://127.0.0.1:9999",
    timeoutMs: 5_000,
    ...over,
  };
}

test("the render answer is read leniently: tags, chatter, list lines", () => {
  const rows: { name: string; raw: string; want: unknown }[] = [
    {
      name: "well formed",
      raw: "<es>\nLa casa es grande ⟦1⟧.\n</es>\n<words>\ngrande | grande | big\n</words>",
      want: { spanish: "La casa es grande ⟦1⟧.", words: [{ surface: "grande", lemma: "grande", gloss: "big" }] },
    },
    {
      name: "chatter around the blocks and upper-case tags",
      raw: "Sure! Here you go:\n<ES>\nHola.\n</ES>\nHope that helps.\n<WORDS>\n- hola | hola | hello\n</WORDS>",
      want: { spanish: "Hola.", words: [{ surface: "hola", lemma: "hola", gloss: "hello" }] },
    },
    { name: "no words block", raw: "<es>Hola</es>", want: { spanish: "Hola", words: [] } },
    {
      name: "odd separators and bad lines",
      raw: "<es>Hola</es><words>\nuno | uno\n\njust one field\n | empty | x\ndos | dos | two | extra\n3. tres ¦ tres ¦ three\n</words>",
      want: {
        spanish: "Hola",
        words: [
          { surface: "uno", lemma: "uno", gloss: "" },
          { surface: "dos", lemma: "dos", gloss: "two" },
          { surface: "tres", lemma: "tres", gloss: "three" },
        ],
      },
    },
    { name: "a close tag is missing", raw: "<es>\nHola amigo\n<words>\nx | x | y", want: { spanish: "Hola amigo", words: [{ surface: "x", lemma: "x", gloss: "y" }] } },
    { name: "a thinking block first", raw: "<think>hmm <es>no</es></think><es>Sí</es>", want: { spanish: "Sí", words: [] } },
    { name: "empty answer", raw: "", want: null },
    { name: "no blocks", raw: "Hola, ¿qué tal?", want: null },
  ];
  for (const r of rows) assert.deepEqual(parseRender(r.raw), r.want, r.name);
});

test("the check answer carries the fix, per-word verdicts and the tenses", () => {
  const got = parseCheck(
    "<fixed>\nYo quiero un café.\n</fixed>\n<words>\nYo | yo | ok | yo\nquiero | querer | ok\ncafe | café | wrong | café\n</words>\n<grammar>\nPresent, subjunctive, banana\n</grammar>",
  );
  assert.deepEqual(got, {
    fixed: "Yo quiero un café.",
    words: [
      { written: "Yo", lemma: "yo", ok: true, correct: "yo" },
      { written: "quiero", lemma: "querer", ok: true, correct: "quiero" },
      { written: "cafe", lemma: "café", ok: false, correct: "café" },
    ],
    grammar: ["present", "subjunctive"],
  });
  assert.equal(parseCheck("nothing useful"), null);
  assert.deepEqual(parseCheck("<fixed>Hola</fixed>"), { fixed: "Hola", words: [], grammar: [] });
});

test("a span answer is the bare text", () => {
  assert.deepEqual(parseSpan('  "the house"  '), { text: "the house" });
  assert.deepEqual(parseSpan("<text>la casa</text>"), { text: "la casa" });
  assert.deepEqual(parseSpan("<think>x</think>Hello"), { text: "Hello" });
  assert.equal(parseSpan("   "), null);
});

test("the prompts carry the pitch, the placeholder rule and the feedback line", () => {
  const p = renderPrompt({ mode: "full", text: "Hello ⟦1⟧", ...PITCH }, false);
  assert.match(p, /Learner level: A1 \(beginner\)\. Dialect: Spain Spanish: tú\./);
  assert.match(p, /About 95 of every 100 words/);
  assert.match(p, /at most 3 words that are not in KNOWN WORDS/);
  assert.match(p, /Keep every placeholder such as ⟦3⟧ exactly once/);
  assert.match(p, /KNOWN WORDS: ser, casa, tener/);
  assert.match(p, /TARGET WORDS: trabajar \(to work\), hoy/);
  assert.match(p, /<message>\nHello ⟦1⟧\n<\/message>/);
  assert.ok(!p.includes("Your last version"));
  assert.ok(!p.includes("Answer only in the form asked"));

  const again = renderPrompt({ mode: "full", text: "Hi", ...PITCH, feedback: { hard: ["compilar", "fusionar"], knownPct: 88 } }, true);
  assert.match(again, /Your last version used too many hard words: compilar, fusionar\. Only 88% were known; aim for 95%\./);
  assert.match(again, /Answer only in the form asked/);
  assert.ok(!again.includes("placeholder, or added"));
  const lost = renderPrompt({ mode: "full", text: "Hi ⟦1⟧", ...PITCH, feedback: { hard: [], knownPct: 97, placeholders: true } }, false);
  assert.match(lost, /Your last version lost, repeated or changed a placeholder/);
  assert.ok(!lost.includes("too many hard words"));

  assert.match(renderPrompt({ mode: "own", text: "Hi", ...PITCH }, false), /The learner wrote this in English/);
  assert.match(renderPrompt({ mode: "summary", text: "Hi", ...PITCH }, false), /2 to 5 sentences/);

  assert.match(checkPrompt("Hola", false), /<fixed>/);
  assert.match(spanPrompt("la casa", "en", "A1", false), /into English\. Answer with only the translation/);
  assert.match(spanPrompt("the house", "es", "A2", false), /simple Spanish at level A2/);
});

test("a render job runs twice when the first answer is not in the form, and says so when neither is", async () => {
  const f = fakeClaude(["Hola amigo, aquí está.", "<es>La casa es grande.</es><words>grande | grande | big</words>"]);
  const r = await translate(job({ command: f.command, commandArgs: f.commandArgs }));
  assert.deepEqual(r, { spanish: "La casa es grande.", words: [{ surface: "grande", lemma: "grande", gloss: "big" }] });
  assert.equal(f.runs(), 2);

  const bad = fakeClaude(["no tags", "still none"]);
  const e = await translate(job({ command: bad.command, commandArgs: bad.commandArgs }));
  assert.ok("error" in e && typeof e.error === "string");
  assert.equal(bad.runs(), 2);

  const ok = fakeClaude(["<fixed>Hola.</fixed><grammar>present</grammar>"]);
  const c = await translate(job({ task: "check", text: "hola", command: ok.command, commandArgs: ok.commandArgs }));
  assert.deepEqual(c, { fixed: "Hola.", words: [], grammar: ["present"] });
  assert.equal(ok.runs(), 1);
});

test("a job with no local model server is refused, and nothing is started", async () => {
  const f = fakeClaude(["<es>Hola</es>"]);
  for (const over of [{ localBaseUrl: "" }, { localBaseUrl: undefined }, { localBaseUrl: "https://elsewhere.example" }, { model: "" }, { text: "  " }]) {
    const r = await translate(job({ ...over, command: f.command, commandArgs: f.commandArgs }));
    assert.ok("error" in r, JSON.stringify(over));
  }
  assert.equal(f.runs(), 0);
});

test("the word answer keeps the entries asked about, with a unit that carries the word", () => {
  const good = JSON.stringify({
    words: [
      { key: "olvidado", unit: "se me ha olvidado", meaning: "I forgot it", other: ["it slipped my mind"], en: "⟦I forgot⟧ the key." },
      { key: "viento", unit: "hace viento", meaning: "it is windy", other: [], en: "It ⟦is windy⟧ in autumn." },
    ],
  });
  const got = parseWord(good, ["olvidado", "viento"]);
  assert.equal(got?.words.length, 2);
  assert.deepEqual(got?.words[0], { key: "olvidado", unit: "se me ha olvidado", meaning: "I forgot it", other: ["it slipped my mind"], en: "⟦I forgot⟧ the key." });
  // A word it did not answer simply has no line; an answer left with nothing is no answer.
  assert.equal(parseWord(good, ["llave"]), null);
  const wrong = JSON.stringify({ words: [{ key: "viento", unit: "hace", meaning: "it makes", other: [], en: null }] });
  assert.equal(parseWord(wrong, ["viento"]), null, "a unit that does not carry the word is no answer");
  // Chatter around the JSON, a repeated word, an unasked word and a meaning equal to another.
  const messy = `<think>hmm</think>\n` + JSON.stringify({
    words: [
      { key: "Olvidado", unit: "se me ha olvidado", meaning: "I forgot", other: ["I forgot", "it slipped"], en: "" },
      { key: "casa", unit: "casa", meaning: "house", other: [], en: "the ⟦house⟧" },
    ],
  });
  const kept = parseWord(messy, ["olvidado"]);
  assert.deepEqual(kept?.words.map((w) => w.key), ["Olvidado"]);
  assert.deepEqual(kept?.words[0].other, ["it slipped"], "the repeated meaning goes, and so does a word not asked about");
  assert.equal(kept?.words[0].en, null, "an empty English is no English");
  // Bad JSON and nothing useful are no answers.
  assert.equal(parseWord("{words:", ["casa"]), null);
  assert.equal(parseWord("I think it means house", ["casa"]), null);
  assert.equal(parseWord('{"words": "not a list"}', ["casa"]), null);
  // The unit check reads the words, not the letters: "casa" is not carried by "casas".
  assert.equal(unitCarries("las casas blancas", "casa"), false);
  assert.equal(unitCarries("HACE … viento", "viento"), true);
});

test("the word prompt says the unit must carry the word and gives examples", () => {
  const p = wordPrompt("Hace viento en otoño.", "It is windy in autumn.", ["viento"], false);
  assert.match(p, /must contain the word asked about/);
  assert.match(p, /hace … viento/);
  assert.match(p, /<sentence>\nHace viento en otoño\.\n<\/sentence>/);
  assert.match(p, /<english_original>\nIt is windy in autumn\.\n<\/english_original>/);
  assert.match(wordPrompt("x.", null, ["x"], true), /only the JSON/);
  assert.equal(wordPrompt("x.", null, ["x"], false).includes("<english_original>"), false);
});

test("the lesson parts and section answers are read leniently", () => {
  const parts = parseLessonParts(
    JSON.stringify({
      parts: [
        { text: "se me ha olvidado", kind: "unit" },
        { text: "Se me ha olvidado", kind: "word" },
        { text: "  ", kind: "word" },
        { text: "la llave", kind: "nonsense" },
      ],
    }),
  );
  assert.deepEqual(parts, {
    parts: [
      { text: "se me ha olvidado", kind: "unit" },
      { text: "la llave", kind: "phrase" },
    ],
  });
  assert.equal(parseLessonParts('{"parts": "no"}'), null);
  assert.equal(parseLessonParts("nothing here"), null);
  // Chatter around the JSON is dropped; an answer with no blocks is no answer.
  assert.deepEqual(parseLessonSection('chatter {"blocks":[{"kind":"meaning","text":"x"}]} trailing'), {
    blocks: [{ kind: "meaning", text: "x" }],
  });
  assert.equal(parseLessonSection('{"blocks":[]}'), null);
  assert.equal(parseLessonSection("no json"), null);
});

test("a lesson job runs through the lesson tasks", async () => {
  const parts = fakeClaude(['{"parts":[{"text":"se me ha olvidado","kind":"unit"}]}']);
  const r = await translate(
    job({
      task: "lesson_parts",
      text: "Se me ha olvidado la llave.",
      sentence: "Se me ha olvidado la llave.",
      english: "I forgot the key.",
      command: parts.command,
      commandArgs: parts.commandArgs,
    }),
  );
  assert.deepEqual(r, { parts: [{ text: "se me ha olvidado", kind: "unit" }] });
  assert.equal(parts.runs(), 1);

  const sec = fakeClaude(['{"blocks":[{"kind":"meaning","text":"It slipped your mind."}]}']);
  const s = await translate(
    job({
      task: "lesson_section",
      text: "se me ha olvidado",
      selection: "Se me ha olvidado la llave.",
      sentence: "Se me ha olvidado la llave.",
      dictionary: "olvidar — olvidar, verb: to forget",
      grammar: "## se\n- one unit with the verb.",
      band: "A1",
      dialectRules: "Spain Spanish",
      maxWords: 85,
      command: sec.command,
      commandArgs: sec.commandArgs,
    }),
  );
  assert.deepEqual(s, { blocks: [{ kind: "meaning", text: "It slipped your mind." }] });
  assert.equal(sec.runs(), 1);
});

test("the lesson prompts carry the blocks, the pictures and the retry reasons", () => {
  const p = lessonPartsPrompt("Se me ha olvidado la llave.", "Se me ha olvidado la llave.", "I forgot the key.", false);
  assert.match(p, /<selection>\nSe me ha olvidado la llave\.\n<\/selection>/);
  assert.match(p, /At most 6 parts/);
  assert.match(lessonPartsPrompt("casa", null, null, true), /only the JSON/);

  const s = lessonSectionPrompt(
    {
      part: "se me ha olvidado",
      selection: "Se me ha olvidado la llave.",
      sentence: "Se me ha olvidado la llave.",
      english: "I forgot the key.",
      dictionary: "olvidar — olvidar, verb: to forget",
      grammar: "## se\n- one unit with the verb.",
      band: "A1",
      dialectRules: "Spain Spanish",
      maxWords: 85,
    },
    null,
    false,
  );
  assert.match(s, /meaning first, always/);
  assert.match(s, /Keep the person of the sentence/);
  assert.match(s, /"kind":"table"/);
  for (const icon of SCENE_ICONS) assert.ok(s.includes(icon), `the scene set names ${icon}`);
  assert.match(s, /Keep the whole section under 85 words/);
  assert.match(s, /Grammar guide entries that match/);

  const retry = lessonSectionPrompt(
    { part: "x", selection: "x", sentence: null, english: null, dictionary: "", grammar: "", band: "A1", dialectRules: "Spain Spanish", maxWords: 60 },
    { dropped: ["A form of the table is not in the word list."], tooLong: 60 },
    true,
  );
  assert.match(retry, /blocks that were dropped: A form of the table is not in the word list\./);
  assert.match(retry, /keep it under 60 words/);
  assert.match(retry, /only the JSON/);
});
