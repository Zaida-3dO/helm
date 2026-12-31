// The end-to-end runner: every `*.e2e.ts` runs in its own `node --test` process, with a time limit,
// a results record to resume from, and two tiers. Files on the POOL list run side by side, two at a
// time unless --pool or HELM_E2E_POOL says otherwise; all others run one at a time once the pool has
// drained, so a new file is serial until listed.
//
//   node e2e/run.mjs [--files a,b] [--pool N] [--serial-only] [--resume] [--budget <ms>] [--list]
//
// Exit codes: 0 all passed, 1 a file failed or timed out, 2 a file lacked a prerequisite,
// 3 the time budget ran out (run again with --resume).

import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const here = path.dirname(fileURLToPath(import.meta.url));
const checks = path.resolve(here, "..");
const repo = path.resolve(checks, "..");

// Files that assert nothing about real time and share nothing but the machine.
const POOL = ["gatekeeper", "m1", "voice-bench", "w3-chats", "w3-leaf", "w3-panel", "w3-sidebar", "w3-visual", "w4-hosttools", "w4-mcp", "w4-usage", "w5-installer"];
// Serial files that go first, in this order: the latency budgets want the machine at its idlest.
const SERIAL_FIRST = ["v02-latency", "w5-visual", "w7-schedules", "w7-afk", "w5-reliability"];

const MINUTE = 60_000;
// Above the sum of the file's own describe timeouts, so a file reports its own failure first.
const LIMITS = { gatekeeper: 24 * MINUTE, "w3-chats": 22 * MINUTE, "w5-visual": 22 * MINUTE };
const DEFAULT_LIMIT = Number(process.env.HELM_E2E_FILE_TIMEOUT_MS ?? 12 * MINUTE);
const RESUME_TTL = Number(process.env.HELM_E2E_RESUME_TTL_MS ?? 6 * 60 * MINUTE);

const { values: args } = parseArgs({
  options: {
    files: { type: "string" },
    pool: { type: "string" },
    "serial-only": { type: "boolean", default: false },
    resume: { type: "boolean", default: false },
    budget: { type: "string" },
    list: { type: "boolean", default: false },
  },
});
const width = args["serial-only"] ? 1 : Math.max(1, Math.floor(Number(args.pool ?? process.env.HELM_E2E_POOL ?? 2)) || 1);
const budget = Number(args.budget ?? process.env.HELM_E2E_BUDGET_MS ?? 0);

const all = fs
  .readdirSync(here)
  .filter((f) => f.endsWith(".e2e.ts"))
  .map((f) => f.slice(0, -".e2e.ts".length))
  .sort();
const wanted = args.files?.split(",").map((f) => f.trim().replace(/^.*[\\/]/, "").replace(/\.e2e\.ts$/, "")).filter(Boolean);
const unknown = wanted?.filter((f) => !all.includes(f)) ?? [];
if (unknown.length > 0 || wanted?.length === 0) {
  console.error(`no such end-to-end file: ${unknown.join(", ") || "(none given)"}; there are: ${all.join(", ")}`);
  process.exit(1);
}
const chosen = wanted ? all.filter((f) => wanted.includes(f)) : all;

// A build in CARGO_TARGET_DIR is the one to check; the files read these variables.
const env = { ...process.env };
const exe = (name) => (process.platform === "win32" ? `${name}.exe` : name);
const target = process.env.CARGO_TARGET_DIR ? path.resolve(process.env.CARGO_TARGET_DIR) : path.join(repo, "target");
env.HELM_EXE ??= path.join(target, "debug", exe("helm"));
env.HELM_E2E_LAUNCHER_EXE ??= path.join(target, "debug", exe("helm-launcher"));
// The hub is its own workspace: a build made with CARGO_TARGET_DIR set lands beside the rest,
// and one made without it lands in the hub's own folder. Take whichever build is there.
const hubSpots = process.env.CARGO_TARGET_DIR
  ? [path.join(target, "debug", exe("helm-hub")), path.join(repo, "hub", "target", "debug", exe("helm-hub"))]
  : [path.join(repo, "hub", "target", "debug", exe("helm-hub"))];
env.HELM_E2E_HUB_EXE ??= hubSpots.find((p) => fs.existsSync(p)) ?? hubSpots[0];

const HUB = [env.HELM_E2E_HUB_EXE, "`cargo build` in hub/"];
const NEEDS = {
  "w7-relay": [HUB, [env.HELM_E2E_LAUNCHER_EXE, "`cargo build -p helm-launcher`"]],
  "w7-telegram-seam": [HUB],
  "w8-screens": [HUB],
  "w10-two-pcs": [HUB],
};

const rank = (f) => (SERIAL_FIRST.indexOf(f) + 1 || SERIAL_FIRST.length + 1);
const pooled = width > 1 ? chosen.filter((f) => POOL.includes(f)) : [];
const serial = chosen.filter((f) => !pooled.includes(f)).sort((a, b) => rank(a) - rank(b));

if (args.list) {
  console.log(`pool (${width} wide): ${pooled.join(", ") || "-"}\nserial: ${serial.join(", ") || "-"}`);
  process.exit(0);
}

const results = process.env.HELM_E2E_RESULTS ?? path.join(os.tmpdir(), `helm-e2e-results-${createHash("sha1").update(repo).digest("hex").slice(0, 8)}.jsonl`);
const mtime = (f) => (fs.existsSync(f) ? Math.round(fs.statSync(f).mtimeMs) : 0);
/** What a result was measured on: a rebuilt app or an edited check is run again. */
const stamp = (name) => `${mtime(env.HELM_EXE)}/${mtime(path.join(here, `${name}.e2e.ts`))}`;

function passedBefore() {
  if (!args.resume || !fs.existsSync(results)) return new Set();
  const latest = new Map();
  for (const line of fs.readFileSync(results, "utf8").split("\n")) {
    try {
      const r = JSON.parse(line);
      latest.set(r.file, r);
    } catch {
      // a line cut short by a killed run
    }
  }
  return new Set([...latest.values()].filter((r) => r.status.startsWith("passed") && r.stamp === stamp(r.file) && Date.now() - r.at < RESUME_TTL).map((r) => r.file));
}

const running = new Set();
/** Ends a file's process tree: its test process, the app, the web view and the fake servers. */
function killTree(child) {
  if (child.exitCode !== null) return;
  if (process.platform === "win32") spawnSync("taskkill", ["/pid", String(child.pid), "/T", "/F"], { stdio: "ignore" });
  else
    try {
      process.kill(-child.pid, "SIGKILL");
    } catch {
      // already gone
    }
}
for (const signal of ["SIGINT", "SIGTERM", "SIGBREAK"]) {
  process.on(signal, () => {
    for (const child of running) killTree(child);
    process.exit(130);
  });
}

function runFile(name) {
  const started = Date.now();
  return new Promise((resolve) => {
    const child = spawn(process.execPath, ["--test", "--test-reporter=spec", `e2e/${name}.e2e.ts`], {
      cwd: checks,
      env: { ...env, HELM_E2E_FILE: name },
      stdio: ["ignore", "pipe", "pipe"],
      detached: process.platform !== "win32",
    });
    running.add(child);
    for (const stream of [child.stdout, child.stderr]) {
      let rest = "";
      stream.setEncoding("utf8");
      stream.on("data", (d) => {
        const lines = (rest + d).split("\n");
        rest = lines.pop();
        for (const l of lines) console.log(`[${name}] ${l}`);
      });
      stream.on("end", () => rest && console.log(`[${name}] ${rest}`));
    }
    let timedOut = false;
    const limit = LIMITS[name] ?? DEFAULT_LIMIT;
    const timer = setTimeout(() => {
      timedOut = true;
      killTree(child);
    }, limit);
    child.once("close", (code) => {
      clearTimeout(timer);
      running.delete(child);
      resolve({ status: timedOut ? "timed-out" : code === 0 ? "passed" : "failed", ms: Date.now() - started });
    });
  });
}

const seconds = (ms) => `${(ms / 1000).toFixed(1)} s`;
const done = new Map();
const notStarted = [];
const skipDone = passedBefore();
const began = Date.now();

function record(name, status, ms) {
  done.set(name, { status, ms });
  fs.appendFileSync(results, `${JSON.stringify({ file: name, status, ms, at: Date.now(), stamp: stamp(name) })}\n`);
  console.log(`== ${name}: ${status.toUpperCase()} (${seconds(ms)})`);
}

/** False when the file is not to be run now; says why. */
function ready(name) {
  if (skipDone.has(name)) {
    console.log(`== ${name}: passed earlier, not run again`);
    return false;
  }
  const missing = (NEEDS[name] ?? []).find(([file]) => !fs.existsSync(file));
  if (missing) {
    done.set(name, { status: "skipped", ms: 0 });
    console.log(`== ${name}: SKIPPED, ${missing[0]} is missing (build it with ${missing[1]})`);
    return false;
  }
  if (budget > 0 && Date.now() - began > budget) {
    notStarted.push(name);
    return false;
  }
  return true;
}

if (!fs.existsSync(env.HELM_EXE)) {
  console.error(`${env.HELM_EXE} not found: run \`npm run build:debug\` first`);
  process.exit(2);
}

const queue = [...pooled];
const failedInPool = [];
await Promise.all(
  Array.from({ length: Math.min(width, queue.length) }, async () => {
    for (let name = queue.shift(); name; name = queue.shift()) {
      if (!ready(name)) continue;
      const r = await runFile(name);
      if (r.status === "passed") record(name, r.status, r.ms);
      else failedInPool.push([name, r]);
    }
  }),
);
// A file that failed beside others gets one run alone. A pass then is reported as such, never
// folded into the plain passes.
for (const [name, first] of failedInPool) {
  console.log(`== ${name}: ${first.status} in the pool (${seconds(first.ms)}), running it again alone`);
  const r = await runFile(name);
  record(name, r.status === "passed" ? "passed-after-retry" : r.status, first.ms + r.ms);
}
for (const name of serial) {
  if (!ready(name)) continue;
  const r = await runFile(name);
  record(name, r.status, r.ms);
}

const of = (status) => [...done].filter(([, r]) => r.status === status).map(([name]) => name);
console.log(`\n${done.size} file(s) in ${seconds(Date.now() - began)}, pool ${width} wide. Results: ${results}`);
for (const [name, r] of done) console.log(`  ${r.status.padEnd(18)} ${seconds(r.ms).padStart(8)}  ${name}`);
if (of("passed-after-retry").length > 0) console.log(`WARNING, contention suspected (passed only alone), look before trusting: ${of("passed-after-retry").join(", ")}`);
if (notStarted.length > 0) console.log(`out of time, not run: ${notStarted.join(", ")} (run again with --resume)`);
process.exitCode = of("failed").length + of("timed-out").length > 0 ? 1 : of("skipped").length > 0 ? 2 : notStarted.length > 0 ? 3 : 0;
