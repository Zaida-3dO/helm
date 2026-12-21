import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { checkPrompt, renderPrompt, spanPrompt } from "../src/prompt.ts";
import { parseCheck, parseRender, parseSpan, translate, type TranslateJob } from "../src/translate.ts";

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
