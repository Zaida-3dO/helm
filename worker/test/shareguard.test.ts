import assert from "node:assert/strict";
import { test } from "node:test";
import { parseNetUse, ShareGuard } from "../src/drivers/claude/shareguard.ts";

const NET_USE = `Status       Local     Remote                    Network

-------------------------------------------------------------------------------
OK           X:        \\\\10.0.0.2\\Box             Microsoft Windows Network
Disconnected Z:        \\\\nas\\My Files             Microsoft Windows Network
                       \\\\nas\\IPC$                 Microsoft Windows Network
`;
const drives = parseNetUse(NET_USE);

// [tool, input, cwd, true = held]
const CALLS: [string, Record<string, unknown>, string, boolean][] = [
  ["Bash", { command: "git status" }, "X:\\app", true],
  ["Bash", { command: "git -C /x/app log -1" }, "C:\\repo", true],
  ["Bash", { command: "cd //nas/web && git pull" }, "C:\\repo", true],
  ["PowerShell", { command: "Set-Location Z:\\a; git diff" }, "C:\\repo", true],
  ["PowerShell", { command: "git -C \\\\nas\\web\\site status" }, "C:\\repo", true],
  ["Bash", { command: "find . -name '*.ts'" }, "X:/app", true],
  ["Bash", { command: "grep -rn TODO /x/app" }, "C:/repo", true],
  ["Bash", { command: "rg TODO" }, "//nas/web", true],
  ["Bash", { command: "ls -lR x:/app" }, "C:/repo", true],
  ["PowerShell", { command: "Get-ChildItem Z:\\ -Recurse -Filter *.log" }, "C:\\repo", true],
  ["Bash", { command: "bash -c 'npm ci'" }, "X:/app", true],
  ["Bash", { command: "python -m pip install -r req.txt" }, "X:/app", true],
  ["Bash", { command: "docker build -t a /x/app" }, "C:/repo", true],
  ["Bash", { command: "sqlite3 data.db .tables" }, "X:/app", true],
  ["Bash", { command: "python -c \"import sqlite3; sqlite3.connect('X:/a/live.db-wal')\"" }, "C:/repo", true],
  ["Grep", { pattern: "x", path: "X:\\app" }, "C:\\repo", true],
  ["Glob", { pattern: "X:/app/**/*.ts" }, "C:\\repo", true],
  // left alone
  ["Bash", { command: "git status" }, "C:\\repo", false],
  ["Bash", { command: "git -C C:/repo status" }, "X:/app", false],
  ["Bash", { command: "git --version" }, "X:/app", false],
  ["Bash", { command: "ssh box \"cd /share/app && git status\"" }, "X:/app", false],
  ["Bash", { command: "cat notes.txt; ls -l; cp a X:/b" }, "X:/app", false],
  ["Bash", { command: "cat a | grep -r x" }, "X:/app", false],
  ["Bash", { command: "grep -r x X:/app/one.txt" }, "C:/repo", false],
  ["Bash", { command: "npm --version" }, "X:/app", false],
  ["Grep", { pattern: "x", path: "X:/app/one.ts" }, "C:/repo", false],
  ["Read", { file_path: "X:/app/a.db" }, "X:/app", false],
  ["Bash", { command: "echo 'unclosed" }, "X:/app", false],
];

test(`network share guard: table of ${CALLS.length} calls, held once, with the SSH call to make`, async () => {
  assert.deepEqual([...drives], [["X", "//10.0.0.2/Box"], ["Z", "//nas/My Files"]]);
  const wrong: string[] = [];
  for (const [tool, input, cwd, held] of CALLS) {
    const reason = await new ShareGuard([], async () => drives).decide({ tool, input, cwd });
    if ((reason !== undefined) !== held) wrong.push(`${held ? "missed" : "false hit"}: ${tool} ${JSON.stringify(input)} in ${cwd}`);
  }
  assert.deepEqual(wrong, []);

  const guard = new ShareGuard(["X: = box:/share/x", "\\\\nas\\web=box:/share/web/"], async () => drives);
  const call = { tool: "Bash", input: { command: "git status" }, cwd: "X:\\my app" };
  const first = await guard.decide(call);
  assert.match(first!, /X:\/my app is \/share\/x\/my app on host box: run ssh box "cd '\/share\/x\/my app' && git status"/);
  assert.equal(await guard.decide({ ...call, input: { command: "git status", description: "again" } }), undefined);
  assert.match((await guard.decide({ ...call, input: { command: "git status" }, cwd: "//nas/web/site" }))!, /ssh box "cd \/share\/web\/site && git status"/);
  assert.match((await new ShareGuard([], async () => drives).decide(call))!, /No SSH host is set for X: yet/);
});
