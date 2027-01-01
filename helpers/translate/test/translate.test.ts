import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { checkPrompt, lessonPartsPrompt, lessonSectionPrompt, renderPrompt, SCENE_ICONS, spanPrompt, wordPrompt } from "../src/prompt.ts";
import { answerWord, disagrees, parseCheck, parseEnglish, parseLessonParts, parseLessonSection, parseRender, parseSpan, parseWord, translate, unitCarries, type TranslateJob } from "../src/translate.ts";

/** A stand-in claude: answers each run with the next entry of a script (the last one repeats);
 * `SILENT` gives no answer. */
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
  if (a === "SILENT") return void setTimeout(() => process.exit(0), 3_000);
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
  // In the tags asked for, and the last of them when a model thinks aloud first.
  assert.deepEqual(parseSpan("The user wants <translation>x</translation>... so\n<translation>What size are they?</translation>"), { text: "What size are they?" });
  // Without them, never a model thinking aloud: it says so, or it is far longer than the text was.
  for (const aloud of ['(Thinking) The user wants me to translate "De qué tamaño son?"', "The user wants me to translate this.", "Okay, let me translate this.", "size ".repeat(40)]) {
    assert.equal(parseSpan(aloud, "De qué tamaño son?"), null, aloud.slice(0, 30));
  }
  assert.deepEqual(parseSpan("What size are they?", "De qué tamaño son?"), { text: "What size are they?" });
  // What goes to an agent as the reader's words is only ever what stands in its tags.
  assert.deepEqual(parseEnglish("Sure:\n<english>\nYes, it is paired.\n</english>"), { text: "Yes, it is paired." });
  assert.equal(parseEnglish("Yes, it is paired."), null);
});

test("the prompts carry the pitch, the placeholder rule and the feedback line", () => {
  const p = renderPrompt({ mode: "full", text: "Hello ⟦1⟧", ...PITCH }, false);
  assert.match(p, /Learner level: A1 \(beginner\)\. Dialect: Spain Spanish: tú\./);
  assert.match(p, /1\. The meaning comes first\./);
  // No quota of known words: a model keeps to one by changing the story. The setting picks the words instead.
  assert.ok(!/of every 100|at most \d+ words/.test(p));
  assert.match(p, /use the most common Spanish word/);
  assert.match(renderPrompt({ mode: "full", text: "Hi", ...PITCH, coveragePct: 97 }, false), /use the plainest everyday Spanish word/);
  assert.match(renderPrompt({ mode: "full", text: "Hi", ...PITCH, coveragePct: 90 }, false), /naturally choose, even a less common one/);
  assert.match(p, /Keep every placeholder such as ⟦3⟧ exactly once/);
  assert.match(p, /KNOWN WORDS: ser, casa, tener/);
  assert.match(p, /TARGET WORDS: trabajar \(to work\), hoy/);
  assert.match(p, /<message>\nHello ⟦1⟧\n<\/message>/);
  assert.ok(!p.includes("Your last version"));
  assert.ok(!p.includes("Answer only in the form asked"));

  const lost = renderPrompt({ mode: "full", text: "Hi ⟦1⟧", ...PITCH, feedback: { placeholders: true } }, true);
  assert.match(lost, /Your last version lost, repeated or changed a placeholder/);
  assert.match(lost, /Answer only in the form asked/);

  assert.match(renderPrompt({ mode: "own", text: "Hi", ...PITCH }, false), /The learner wrote this in English/);
  assert.match(renderPrompt({ mode: "summary", text: "Hi", ...PITCH }, false), /2 to 5 sentences/);

  assert.match(checkPrompt("Hola", false), /<fixed>/);
  assert.match(spanPrompt("la casa", "en", "A1", false), /into English\. Answer in exactly this form/);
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

test("a job that does not say where it runs is refused, and nothing is started", async () => {
  const f = fakeClaude(["<english>Yes.</english>"]);
  for (const over of [{ localBaseUrl: "" }, { localBaseUrl: undefined }, { localBaseUrl: "https://elsewhere.example" }, { model: "" }, { text: "  " }]) {
    const r = await translate(job({ ...over, command: f.command, commandArgs: f.commandArgs }));
    assert.ok("error" in r, JSON.stringify(over));
  }
  assert.equal(f.runs(), 0);
  // One for a chat on Claude says so, with or without a model of its own.
  for (const model of ["sonnet", undefined]) {
    const on = { task: "english", text: "si", claude: true, localBaseUrl: undefined, model } as const;
    assert.deepEqual(await translate(job({ ...on, command: f.command, commandArgs: f.commandArgs })), { text: "Yes." });
  }
});

test("the word answer keeps the entries asked about, with a unit that carries the word", () => {
  const good = JSON.stringify({
    words: [
      { key: "olvidado", unit: "se me ha olvidado", meaning: "I forgot it", word: "forgotten (past form)", other: ["it slipped my mind"], en: "⟦I forgot⟧ the key." },
      { key: "viento", unit: "hace viento", meaning: "it is windy", other: [], en: "It ⟦is windy⟧ in autumn." },
    ],
  });
  const got = parseWord(good, ["olvidado", "viento"]);
  assert.equal(got?.words.length, 2);
  assert.deepEqual(got?.words[0], { key: "olvidado", unit: "se me ha olvidado", meaning: "I forgot it", own: "forgotten", other: ["it slipped my mind"], en: "⟦I forgot⟧ the key." });
  // A word that stands alone has one meaning, said once.
  const alone = JSON.stringify({ words: [{ key: "casa", unit: "casa", meaning: "house", word: "house", other: [], en: null }] });
  assert.equal("own" in parseWord(alone, ["casa"])!.words[0]!, false);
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
  assert.deepEqual(kept?.words.map((w) => w.key), ["olvidado"], "the key is the word as it was asked");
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

test("a phrase keeps two other wordings at most, a single word none, and no note in brackets", () => {
  const answer = (unit: string, meaning: string, other: string[]) => JSON.stringify({ words: [{ key: unit, unit, meaning, other, en: null }] });
  const rows: { unit: string; meaning: string; other: string[]; want: [string, string[]] }[] = [
    { unit: "se me ha olvidado", meaning: "I forgot (it slipped my mind)", other: [], want: ["I forgot", []] },
    { unit: "se me ha olvidado", meaning: "it slipped my mind", other: ["slipped my mind", "I forgot", "it got away from me", "it escaped me"], want: ["it slipped my mind", ["I forgot", "it got away from me"]] },
    { unit: "hace viento", meaning: "it is windy", other: ["it's windy", "windy", "there is wind"], want: ["it is windy", ["there is wind"]] },
    { unit: "acabo de terminar", meaning: "have just finished", other: ["have only just finished", "just finished up"], want: ["have just finished", ["just finished up"]] },
    { unit: "no hace falta", meaning: "there is no need; you don't have to", other: [], want: ["there is no need", ["you don't have to"]] },
    { unit: "lista", meaning: "clever", other: ["tall", "a shopping list"], want: ["clever", []] },
  ];
  for (const r of rows) {
    const got = parseWord(answer(r.unit, r.meaning, r.other), [r.unit])?.words[0];
    assert.deepEqual([got?.meaning, got?.other], r.want, r.unit);
  }
  assert.equal(unitCarries("se me ha olvidado", "me ha"), true, "a selection of several words is carried word by word");
});

test("unit, meaning and marked English must cover the same thing", () => {
  const rows: [string, string, string | null, string, boolean][] = [
    ["hace falta que", "it is necessary that", "You ⟦don't need to⟧ change it.", "No hace falta que lo cambies.", true],
    ["no hace falta", "there is no need", "You ⟦don't need to⟧ change it.", "No hace falta que lo cambies.", false],
    ["hace falta que", "you need to", null, "No hace falta que lo cambies.", true],
    ["aún no lo he publicado", "have not … yet", "I ⟦have not published it yet⟧.", "Aún no lo he publicado.", true],
    ["aún", "yet", "I have not published it ⟦yet⟧.", "Aún no lo he publicado.", false],
    ["hace", "it makes", "It ⟦is windy⟧.", "Hace viento.", true],
    ["llevo … esperando", "I have been", "⟦I have been⟧ waiting.", "Llevo dos horas esperando.", true],
    ["llevo … esperando", "I have been waiting", "⟦I have been waiting⟧.", "Llevo dos horas esperando.", false],
    ["he publicado", "have not published", "I ⟦have not published⟧ it yet.", "Aún no lo he publicado.", true],
    ["no lo he publicado", "I have not published it", "⟦I have not published it⟧ yet.", "Aún no lo he publicado.", false],
    ["se me ha olvidado", "I forgot", "⟦I've already forgotten⟧ how.", "Se me ha olvidado cómo.", false],
    ["vuelve a intentarlo", "try it again", "⟦Try⟧ again later.", "Vuelve a intentarlo.", true],
    ["se hacía", "how it was done", null, "Cómo se hacía.", true],
    ["cómo se hacía", "how it was done", null, "Cómo se hacía.", false],
    ["me falta probar", "I still need to", null, "Me falta probar la pantalla.", true],
  ];
  for (const [unit, meaning, en, sentence, want] of rows) assert.equal(disagrees(unit, meaning, en, sentence), want, `${unit} = ${meaning}`);
  const made = JSON.stringify({ words: [{ key: "viento", unit: "hace un viento", meaning: "it is windy", other: [], en: null }] });
  assert.equal(parseWord(made, ["viento"], "Hace viento."), null, "a unit with words the sentence has not is no answer");
  const gap = JSON.stringify({ words: [{ key: "subido", unit: "He … subido", meaning: "I pushed", other: ["the changes went up to it", "I put them up"], en: "⟦I pushed⟧ the changes to it." }] });
  const read = parseWord(gap, ["subido"], "He subido los cambios.")?.words[0];
  assert.equal(read?.unit, "He subido", "neighbours have no gap between them");
  const not = JSON.stringify({ words: [{ key: "dado", unit: "me ha dado", meaning: "I have not had", other: [], en: null }] });
  assert.equal(parseWord(not, ["dado"], "No me ha dado tiempo.")?.words[0]?.unit, "no me ha dado");
  assert.deepEqual(read?.other, ["I put them up"], "one that brings in the rest of the sentence says too much");
});

test("an answer whose parts disagree is asked once more; still unsure, its English loses the mark", async () => {
  const say = (unit: string, meaning: string) => JSON.stringify({ words: [{ key: "falta", unit, meaning, other: [], en: "You ⟦don't need to⟧ change it." }] });
  const run = async (answers: string[]) => {
    const prompts: string[] = [];
    const got = await answerWord({ text: "No hace falta que lo cambies.", words: ["falta"] }, async (p) => {
      prompts.push(p);
      const a = answers[prompts.length - 1];
      if (a === undefined) throw new Error("timed out");
      return a;
    });
    assert.ok("words" in got);
    return { prompts, word: got.words[0] };
  };
  const good = await run([say("hace falta que", "it is necessary"), say("no hace falta", "you don't need to")]);
  assert.match(good.prompts[1] ?? "", /did not cover the same words for: falta/);
  assert.deepEqual([good.word?.unit, good.word?.en], ["no hace falta", "You ⟦don't need to⟧ change it."]);
  for (const answers of [[say("hace falta que", "it is necessary"), say("hace falta que", "it is necessary")], [say("hace falta que", "it is necessary")]]) {
    const still = await run(answers);
    assert.equal(still.word?.en, "You don't need to change it.");
  }

  // The limit for the whole job ends the second ask, and the first answer is what there is.
  const f = fakeClaude([say("hace falta que", "it is necessary"), "SILENT"]);
  const got = await translate(job({ task: "word", text: "No hace falta que lo cambies.", words: ["falta"], timeoutMs: 20_000, wholeMs: 2_000, ...f }));
  assert.ok("words" in got && f.runs() === 2);
  assert.equal((got.words[0] as { en?: string }).en, "You don't need to change it.");
});

test("the word prompt says the unit must carry the word and gives examples", () => {
  const p = wordPrompt("Hace viento en otoño.", "It is windy in autumn.", ["viento"], false);
  assert.match(p, /must contain the word asked about/);
  assert.match(p, /hace … calor/);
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
  assert.deepEqual(parseLessonSection('chatter {"en":"hi","blocks":[{"kind":"meaning","text":"x"}]} trailing'), {
    en: "hi",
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
    { dropped: ["A form of the table is not in the word list."] },
    true,
  );
  assert.match(retry, /dropped or missing: A form of the table is not in the word list\./);
  assert.match(retry, /only the JSON/);
});
