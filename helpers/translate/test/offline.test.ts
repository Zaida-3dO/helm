import assert from "node:assert/strict";
import { test } from "node:test";
import { lineHolds, offlineMarked, offlineText, type Engine } from "../src/offline.ts";

/** An engine that swaps words by a table and leaves the rest; `spoil` gets each answer last. */
function engineOf(table: Record<string, string>, spoil: (out: string, html: boolean) => string = (o) => o): Engine & { asked: string[] } {
  const asked: string[] = [];
  const run = (texts: string[], html: boolean) =>
    texts.map((t) => {
      asked.push(t);
      return spoil(
        t.replace(/<[^>]*>|&\w+;|\p{L}+/gu, (w) => table[w] ?? w),
        html,
      );
    });
  return Object.assign(run, { asked });
}

const WORDS = { the: "la", house: "casa", is: "es", big: "grande", run: "ejecuta", see: "mira", notes: "notas", then: "luego" };

test("a text keeps its lines, marks, emphasis, links and placeholders", () => {
  const rows: [name: string, text: string, want: string][] = [
    ["heading, lists, quote and blank lines", "## the house\n\n- the house\n  1. big house\n> - [ ] see\n", "## la casa\n\n- la casa\n  1. grande casa\n> - [ ] mira\n"],
    ["bold, italic, struck", "**the house** is *big* and ~~see~~ _run_ __notes__", "**la casa** es *grande* and ~~mira~~ *ejecuta* **notas**"],
    ["marks that are no emphasis", "run 2 * 3 * 4, snake_big_name", "ejecuta 2 * 3 * 4, snake_grande_name"],
    ["escaped for the engine and back", "the **house** & 1 < 2 > 0", "la **casa** & 1 < 2 > 0"],
    ["placeholders and a link", "run ⟦1⟧ then [the notes](⟦2⟧)", "ejecuta ⟦1⟧ luego [la notas](⟦2⟧)"],
    ["a line that is only a placeholder or a rule", "⟦1⟧\n---\n⟦2⟧: ⟦3⟧", "⟦1⟧\n---\n⟦2⟧: ⟦3⟧"],
  ];
  for (const [name, text, want] of rows) assert.equal(offlineText(text, engineOf(WORDS)), want, name);
  const e = engineOf(WORDS);
  offlineText("⟦1⟧\n\n---", e);
  assert.deepEqual(e.asked, [], "nothing to translate is not asked about");
});

test("a line that comes back broken is done again, and never loses anything", () => {
  // HTML mode pulls a link apart: the line is done again without its emphasis.
  const torn = engineOf(WORDS, (o, html) => (html ? o.replace("](", "] (") : o));
  assert.equal(offlineText("**see** [the notes](⟦1⟧)", torn), "mira [la notas](⟦1⟧)");
  // The engine drops placeholders: the pieces between them are done on their own.
  const lost = engineOf(WORDS, (o) => o.replace(/⟦\d+⟧/, ""));
  assert.equal(offlineText("- run ⟦1⟧ then see [the **notes**](⟦2⟧).", lost), "- ejecuta ⟦1⟧ luego mira [la notas](⟦2⟧).");
  // It makes up a link, or repeats itself for ever: the words stay as they were.
  for (const spoil of ["https://x.y", "`", "<img src=x>", "⟦9⟧", "", "casa ".repeat(40)]) {
    assert.equal(offlineText("the house ⟦1⟧", engineOf(WORDS, () => spoil)), "the house ⟦1⟧", JSON.stringify(spoil));
  }
  assert.ok(lineHolds("the http server", "el servidor http"), "a word the text itself had is no new address");
  // A tag the engine split is one again, and its blanks are outside.
  const split = engineOf({}, () => "los<b> elementos </b><b>del menú</b><b></b> no");
  assert.equal(offlineText("the **menu items** did not", split), "los **elementos del menú** no");
});

test("a part of a sentence is followed through its translation", () => {
  const table = { la: "the", casa: "house", es: "is", muy: "very", grande: "big" };
  assert.deepEqual(offlineMarked("La casa es muy grande.", "muy grande", engineOf(table)), {
    text: "La house is very big.",
    meaning: "very big",
    marked: "La house is ⟦very big⟧.",
  });
  // Only half of it was found, or it came apart: said on its own, and nothing is marked.
  for (const out of ["You don't <b>have</b> to.", "<b>You</b> don't <b>have</b> to."]) {
    const half = engineOf({ hace: "is", falta: "needed" }, (o, html) => (html ? out : o));
    assert.deepEqual(offlineMarked("No hace falta.", "hace falta", half), { text: "You don't have to.", meaning: "is needed" });
  }
  // Not in the sentence as whole words.
  assert.deepEqual(offlineMarked("La casa", "cas", engineOf(table)), { text: "La house", meaning: "cas" });
});
