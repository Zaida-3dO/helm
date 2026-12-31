import assert from "node:assert/strict";
import { test } from "node:test";
import { dangerLine } from "../src/drivers/claude/dangerlog.ts";
import { callWords, killRefusal } from "../src/drivers/claude/killbyname.ts";

// [command, true = refused as ending Node or Claude Code by name]
const KILLS: [string, boolean][] = [
  ["taskkill /F /IM node.exe", true],
  ["taskkill //F //IM node.exe", true],
  ["taskkill /im NODE.EXE /f /t", true],
  ["taskkill -f -im node*", true],
  ["taskkill /F /IM claude.exe", true],
  ['taskkill /F /FI "IMAGENAME eq node.exe"', true],
  ['cmd /c "taskkill /F /IM node.exe"', true],
  ["Stop-Process -Name node -Force", true],
  ["Stop-Process -ProcessName node,chrome", true],
  ['powershell -Command "Stop-Process -Name node"', true],
  ['powershell -NoProfile -Exec Bypass -Command "Stop-Process -Name node -Force"', true],
  ['powershell -nop -exec bypass -c "taskkill /F /IM node.exe"', true],
  ["kill -Name claude", true],
  ["Get-Process node | Stop-Process -Force", true],
  ["Get-Process -Name node | Stop-Process", true],
  ["gps node | kill", true],
  ["pkill node", true],
  ["pkill -9 -f node", true],
  ["killall node.exe", true],
  ['wmic process where name="node.exe" delete', true],
  ["cd x && taskkill /F /IM node.exe", true],
  ["taskkill /F /IM node.exe &", true],
  // ending one process, or a process that is not shared
  ["taskkill /F /PID 4242", false],
  ["taskkill /F /T /PID 4242", false],
  ["taskkill /F /IM vite.exe", false],
  ["Stop-Process -Id 4242", false],
  ["kill 4242", false],
  ["kill -9 4242", false],
  ["pkill -f 'node server.js'", false],
  ["Get-Process node", false],
  ["Get-Process node | Select-Object Id", false],
  ["gps node; kill 4242", false],
  ["echo taskkill /IM node.exe", false],
  ["grep -n 'taskkill /IM node.exe' notes.md", false],
  // reached through other commands, wrappers and nested shells
  ["for d in a b; do pkill node; done", true],
  ["if true; then pkill node; fi", true],
  ["FOO=1 sudo -u builder pkill node", true],
  ["timeout -s KILL 30 pkill node", true],
  ["echo $(pkill node)", true],
  ["bash -c 'npm test; pkill node'", true],
  ["bash -lc 'pkill node'", true],
  ["& taskkill.exe /F /IM node.exe", true],
  // text, not commands: heredoc bodies and comments
  ["cat <<EOF > notes.txt\npkill node\nEOF\necho done", false],
  ["# pkill node\nls", false],
  // a command that cannot be read is let through
  ["pkill node 'oops", false],
  [`${"echo $(".repeat(20)}pkill node${")".repeat(20)}`, false],
];

test(`kill by name: table of ${KILLS.length} commands, and the refusal says what to do instead`, () => {
  const wrong = KILLS.filter(([command, kill]) => (killRefusal({ command }) !== undefined) !== kill).map(([command, kill]) => `${kill ? "missed" : "false hit"}: ${command}`);
  assert.deepEqual(wrong, []);
  const text = killRefusal({ command: "npm test; taskkill /IM node.exe /F" })!;
  assert.match(text, /ends every node process by name/);
  assert.match(text, /taskkill \/PID <pid> \/F/);
  assert.equal(killRefusal({}), undefined);
});

test("callWords gives every command a line runs, from the word that runs it", () => {
  const rows: [string, string[][], "powershell"?][] = [
    ["env", [["env"]]],
    ["env | grep X", [["env"], ["grep", "X"]]],
    ["env FOO=1 cmd", [["cmd"]]],
    ["git -C x add -A", [["git", "-C", "x", "add", "-A"]]],
    ['git commit -m "add . and -A"', [["git", "commit", "-m", "add . and -A"]]],
    ["cat <<EOF > notes.txt\nenv\nEOF", [["cat", ">", "notes.txt"]]],
    ["cat <<\\EOF\nenv\nEOF", [["cat"]]],
    ["cmd /c set", [["set"]]],
    ["bash -lc 'printenv'", [["printenv"]]],
    // A lookup and a sourced file are not the command they name.
    ["command -v env", [["command", "-v", "env"]]],
    ['. "$HOME/.cargo/env"', [[".", "$HOME/.cargo/env"]]],
    ["echo 'unreadable", []],
    ["Get-ChildItem Env:\\", [["Get-ChildItem", "Env:/"]], "powershell"],
    ["@'\n# don't\nset\n'@ | Set-Content x.sh", [[""], ["Set-Content", "x.sh"]], "powershell"],
    ["Write-Host `\n  set `\n  done", [["Write-Host", "set", "done"]], "powershell"],
  ];
  for (const [command, words, shell] of rows) assert.deepEqual(callWords(command, shell === "powershell"), words, command);
});

test("the danger log names what a shell command could take down, and never quotes the command", () => {
  const at = new Date(0);
  const rows: [string, string, string | undefined][] = [
    ["Bash", "taskkill /F /IM node.exe", "taskkill /IM, node.exe"],
    ["PowerShell", "Stop-Process -Name helm -Force", "Stop-Process -Name"],
    ["Bash", "pkill -f worker", "pkill"],
    ["Bash", "helm.exe --version", "helm.exe"],
    ["Bash", "git status", undefined],
  ];
  for (const [tool, command, names] of rows) {
    const want = names && `danger log: chat c1's ${tool} command names ${names} at 1970-01-01T00:00:00.000Z; logged only, never blocked here`;
    assert.equal(dangerLine("c1", tool, { command }, at), want, command);
  }
  assert.equal(dangerLine("c1", "Bash", {}, at), undefined);
});
