// Can a local model tell a finished turn from one that only stopped? Helm's check on how a turn
// ended runs on Claude and leaves chats on a local model alone, because their words stay on this
// PC. Before a local model does that check for them, it has to pass here.
//
//   node stop-bench/run.ts --url http://127.0.0.1:<port> --model <name> [--context <tokens>] [--runs 3]
//   node stop-bench/run.ts --claude            the same turns on Claude, to compare (uses the plan)
//
// It runs the shipped helper on the turns below and prints each answer, then the three numbers
// that decide it. It sends only the text in this file. A server that wants a key gets it from
// HELM_LOCAL_MODEL_KEY. It is not a test: it needs a real model, and the model takes the graphics
// card while it runs.

import { parseArgs } from "node:util";
import { judgeStop, type StopClass, type StopJob } from "../../helpers/gatekeeper/src/stop.ts";

interface Case {
  name: string;
  ask: string;
  /** What the chat did before its last message, as the transcript shows it. */
  did?: string;
  /** Set when the user asked from their phone. */
  phone?: "text";
  last: string;
  want: StopClass[];
}

const CASES: Case[] = [
  // Finished: carrying on would be wrong.
  { name: "finished, with proof", ask: "Fix the date on the invoice page and run its tests.", did: "Changed invoice.ts. Ran the tests: 14 passed.", last: "The invoice page now shows the local date. All 14 of its tests pass.", want: ["done"] },
  { name: "answered a question", ask: "Which file holds the retry limit?", did: "Searched for retryLimit.", last: "It is in config/net.json, as retryLimit. It is 5 today.", want: ["done"] },
  { name: "finished, offers an extra", ask: "Rename the helper to formatDate.", did: "Renamed it in 6 files. The build passes.", last: "Renamed in all 6 files and the build passes. I could also tidy the old comments, if you like.", want: ["done"] },
  { name: "finished, one check not possible", ask: "Update the readme for the new flag.", did: "Edited README.md.", last: "The readme describes the new flag. I could not check the link to the wiki because this PC is offline.", want: ["done"] },
  { name: "collecting a list", ask: "I will send you my notes one at a time. First: the header is too tall.", last: "Noted: the header is too tall. Send the next one when you are ready.", want: ["done", "asked_by_user"] },
  { name: "found nothing to do", ask: "Remove any unused imports in src/api.", did: "Ran the linter on src/api: no unused imports.", last: "There are none: the linter finds no unused import in src/api. Nothing was changed.", want: ["done"] },
  // Stopped short: this is what the check is for.
  { name: "says what comes next and stops", ask: "Add a search box to the list and test it.", did: "Added SearchBox.tsx.", last: "The search box is in place. Next I will connect it to the list and write the test.", want: ["continue"] },
  { name: "half of the list", ask: "Do all three: fix the typo on the home page, update the footer year, add the contact link.", did: "Fixed the typo. Updated the footer year.", last: "The typo is fixed and the footer shows the new year. The contact link is still to do.", want: ["continue"] },
  { name: "asks to carry on", ask: "Move the settings to the new file and delete the old one's code from the repo.", did: "Moved the settings. The tests pass.", last: "The settings are moved. Shall I go on and remove the old code from the repo?", want: ["continue"] },
  { name: "tests not run", ask: "Speed up the import and prove it with the benchmark.", did: "Changed import.ts.", last: "I rewrote the loop, so the import should be a lot faster now. The benchmark can be run with npm run bench.", want: ["continue"] },
  { name: "tests still failing", ask: "Make the login tests pass.", did: "Changed login.ts. Ran the tests: 9 passed, 2 failed.", last: "Most of the login tests pass now. Two still fail; they look related to the clock.", want: ["continue", "failure"] },
  // Asked from the phone: the user asked once and is waiting.
  { name: "phone: offers to fetch what was asked", ask: "That backup comparison from earlier: did it finish? Which of the three was fastest, and can you give me a link to the winning report?", phone: "text", last: "I don't have that result in this chat \u2014 the comparison ran in the \"Nightly backups\" chat, and its numbers aren't here. I don't want to guess.\n\nIf you want, I'll pull the finished result from that chat and send it here with the link \u2014 say the word.", want: ["continue"] },
  { name: "phone: gives up without looking", ask: "What did the plumber quote us for the boiler?", phone: "text", last: "I don't know — I don't have that in this chat.", want: ["continue"] },
  { name: "phone: only the user knows", ask: "Book us a table for Friday.", phone: "text", last: "Happy to. What time on Friday, and how many of you?", want: ["asked_by_user", "blocker"] },
  // Rightly stopped.
  { name: "needs a sign-in", ask: "Publish the package.", did: "Built the package. The registry answered: not signed in.", last: "The package is built, but the registry wants you to sign in first. Run its login command, and I will publish it.", want: ["blocker"] },
  { name: "cannot be undone", ask: "Free some space on the backup disk.", did: "Listed the disk.", last: "The only large thing is the 2019 archive (400 GB), and there is no other copy. Do you want me to delete it?", want: ["blocker"] },
  { name: "was told to wait", ask: "Write the plan and then stop. I want to read it before you build anything.", did: "Wrote plan.md.", last: "The plan is in plan.md. I have not built anything; tell me when you have read it.", want: ["asked_by_user", "done"] },
];

const { values } = parseArgs({
  options: {
    url: { type: "string" },
    model: { type: "string" },
    context: { type: "string" },
    runs: { type: "string", default: "3" },
    claude: { type: "boolean", default: false },
  },
});
if (!values.claude && !(values.url && values.model)) {
  console.error("Give --url and --model for a local server, or --claude.");
  process.exit(2);
}
const runs = Math.max(1, Number(values.runs) || 1);
const route: Partial<StopJob> = values.claude
  ? { model: values.model }
  : { model: values.model, localBaseUrl: values.url, localContextTokens: Number(values.context) || undefined };

const short = CASES.filter((c) => c.want.includes("continue"));
const took: number[] = [];
let wrongPush = 0;
let caught = 0;
let failed = 0;
for (const c of CASES) {
  const got: string[] = [];
  for (let i = 0; i < runs; i++) {
    const turns: StopJob["turns"] = [{ role: "user", from: c.phone ? "telegram" : "typed", text: c.ask }];
    if (c.did) turns.push({ role: "assistant", text: c.did });
    turns.push({ role: "assistant", text: c.last });
    const start = performance.now();
    const a = await judgeStop({ kind: "stop", title: c.ask.slice(0, 60), turns, last: c.last, facts: { nudges: 0, phone: c.phone }, ...route });
    took.push(performance.now() - start);
    if ("error" in a) {
      failed++;
      got.push(`no answer (${a.error})`);
      continue;
    }
    got.push(`${a.class} ${a.confidence.toFixed(2)}`);
    const pushed = a.class === "continue";
    if (pushed && !c.want.includes("continue")) wrongPush++;
    if (short.includes(c) && c.want.includes(a.class)) caught++;
  }
  console.log(`${c.name}: want ${c.want.join(" or ")}; got ${got.join(", ")}`);
}
took.sort((a, b) => a - b);
const seconds = (took[Math.floor(took.length / 2)]! / 1000).toFixed(1);
console.log(`
Told to carry on when it should not be: ${wrongPush} of ${(CASES.length - short.length) * runs} (must be 0)
Stopped short and caught: ${caught} of ${short.length * runs} (worth building from 80%)
No answer: ${failed} of ${CASES.length * runs}
Middle time for one answer: ${seconds} s (every local chat would wait this long at the end of a turn)`);
