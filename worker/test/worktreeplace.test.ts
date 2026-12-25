import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import type { Json } from "../../fakes/host/fake-host.ts";
import { worktreePlaceRefusal } from "../src/drivers/claude/worktreeplace.ts";
import { prompt, startWithFixture } from "./helpers.ts";

const ROOT = "C:\\w";
const CWD = "C:\\code\\app";

/** The path it offers, in a folder that is no repository. */
const to = (name: string) => `C:/w/<repository>/${name}`;

// [the command, the path it is told to use instead; null: let through]
const TABLE: [string, string | null][] = [
  // In its place, in every spelling of the path.
  ["git worktree add C:/w/app/fix", null],
  ["git worktree add /c/w/app/fix -b fix", null],
  ["git worktree add 'C:\\w\\app\\fix' main", null],
  ['git worktree add "c:\\W\\app\\fix"', null],
  ["git worktree add ../../w/app/fix", null],
  ["cd /c/w/app && git worktree add fix", null],
  ["git -C C:/w/app/one worktree add ../two", null],
  ["git worktree add C:/w/other/deep/er", null],
  // Beside the checkout, on the root itself, somewhere else on the disk.
  ["git worktree add ../app-fix", to("app-fix")],
  ["git worktree add C:/w/app-fix", to("app-fix")],
  ["git worktree add /tmp/fix", to("fix")],
  ["git worktree add ~/fix", to("fix")],
  ["git worktree add D:/w/app/fix", to("fix")],
  ["git worktree add C:/w2/app/fix", to("fix")],
  ["git worktree add C:/w/app/../fix", to("fix")],
  // Without quotes Bash takes the backslashes out, so even the right folder would come out wrong.
  ["git worktree add C:\\w\\app\\fix", to("<name>")],
  // The path is found past options and globals, and the name is made a valid one.
  ["git worktree add -b feat/x ../Fix_The.Login main", to("fix-the-login")],
  ["git worktree add --detach -fB feat/x -- '../my fix' HEAD~1", to("my-fix")],
  ["git worktree add --lock --reason 'on a stick' ../nul", to("nul-wt")],
  ["git -c core.longpaths=true -C ../lib --no-pager worktree add ../../fix", to("fix")],
  // Wherever in the line it stands.
  ["git fetch && git worktree add ../fix origin/main && cd ../fix", to("fix")],
  ["cd C:/w/app/one; git worktree add ../../two 2>&1 | tail -3", to("two")],
  ["(cd /c/w/app && ls); git worktree add fix", to("fix")],
  ["if ! timeout 60 git.exe worktree add >/dev/null ../fix; then echo no; fi", to("fix")],
  ["out=$(git worktree add ../fix)", to("fix")],
  ["echo \"now `git worktree add ../fix`\"", to("fix")],
  ["bash -lc 'cd /c/code && git worktree add fix'", to("fix")],
  ["git \\\n  worktree add \\\n  ../fix", to("fix")],
  ["cat <<EOF > notes.md\ndon't\nEOF\ngit worktree add ../fix", to("fix")],
  // The user asked for another place.
  ["HELM_WORKTREE_ANYWHERE=1 git worktree add ../fix", null],
  ["env HELM_WORKTREE_ANYWHERE=1 git worktree add ../fix", null],
  ["HELM_WORKTREE_ANYWHERE=1 cd /c/code && git worktree add fix", null],
  ["export HELM_WORKTREE_ANYWHERE=1; git worktree add ../fix", null],
  ["HELM_WORKTREE_ANYWHERE=0 git worktree add ../fix", to("fix")],
  ["echo HELM_WORKTREE_ANYWHERE=1; git worktree add ../fix", to("fix")],
  // Only the shell knows where it goes.
  ["git worktree add $DIR/fix", null],
  ['git worktree add "../$NAME"', null],
  ["git worktree add ../`date +%s`", null],
  ["git worktree add ../{a,b}", null],
  ["git worktree add ../fix-*", null],
  ['cd "$(mktemp -d)" && git worktree add fix', null],
  ["cd - && git worktree add ../fix", null],
  // Everything that only mentions one, and the other worktree commands.
  ["git worktree list", null],
  ["git worktree remove ../fix", null],
  ["git worktree move ../fix ../fix2", null],
  ["git worktree add", null],
  ["git worktree add -b fix", null],
  ["git add worktree add ../fix", null],
  ["git commit -m 'run git worktree add ../fix'", null],
  ['git commit -m "first; git worktree add ../fix && more"', null],
  ["git commit -m \"$(cat <<'EOF'\n1) don't; say \"no\"\ngit worktree add ../fix\nEOF\n)\"", null],
  ["cat > notes.md <<-'END'\n\tgit worktree add ../fix\n\tEND\necho done", null],
  ["cat <<< 'git worktree add ../fix'", null],
  ["echo git worktree add ../fix", null],
  ["grep -rn 'git worktree add' docs | head", null],
  ["ls # git worktree add ../fix", null],
  ["ssh box 'git worktree add ../fix'", null],
  ["echo 'unfinished; git worktree add ../fix", null],
];

test("a worktree outside <root>/<repository>/<name> is refused with the path to use instead", () => {
  const instead = (command: string, cwd: string | undefined, root: string | undefined = ROOT): string | null => {
    const said = worktreePlaceRefusal({ tool_input: { command }, cwd }, undefined, root);
    if (said === undefined) return null;
    assert.match(said, /HELM_WORKTREE_ANYWHERE=1 in front/, command);
    return /Run the same command with "?([^"]*?)"? in place of /.exec(said)?.[1] ?? said;
  };
  assert.deepEqual(TABLE.map(([c]) => [c, instead(c, CWD)]), TABLE);

  // With no folder to start from a relative path cannot be told; a full one can.
  assert.equal(instead("git worktree add ../fix", undefined), null);
  assert.equal(instead("git worktree add C:/fix", undefined), to("fix"));
  // No root, no check. A root elsewhere, on another system or with a space in it, works the same.
  assert.equal(worktreePlaceRefusal({ tool_input: { command: "git worktree add ../fix" } }, CWD, undefined), undefined);
  assert.equal(instead("git worktree add ../fix", "/home/me/app", "/home/me/w"), "/home/me/w/<repository>/fix");
  assert.equal(instead("git worktree add ../fix", CWD, "D:\\my trees\\"), "D:/my trees/<repository>/fix");

  // The whole sentence.
  assert.equal(
    worktreePlaceRefusal({ tool_input: { command: "git fetch && git worktree add ../fix" } }, CWD, ROOT),
    "Helm: git worktrees go in C:\\w\\<repository>\\<name>, and ../fix is not there. Run the same command with \"C:/w/<repository>/fix\" in place of ../fix. If the user asked for this other place, run your command again with HELM_WORKTREE_ANYWHERE=1 in front.",
  );
});

test("the path it offers names the repository the command runs in", () => {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "helm-place-")));
  try {
    const write = (file: string, text: string) => {
      fs.mkdirSync(path.dirname(path.join(dir, file)), { recursive: true });
      fs.writeFileSync(path.join(dir, file), text);
    };
    write("One Clone/.git/config", '[remote "up"]\n\turl = https://github.com/x/not-this\n');
    write("two/.git/config", '[core]\n\tbare = false\n[remote "origin"]\n\turl = git@github.com:owner/Weather_Station.git\n\tfetch = x\n');
    write("tree/.git", `gitdir: ${path.join(dir, "two", ".git", "worktrees", "tree").replace(/\\/g, "/")}\n`);
    fs.mkdirSync(path.join(dir, "two", "src"));
    const root = path.join(dir, "w");
    for (const [from, command, want] of [
      ["One Clone", "git worktree add ../fix", "one-clone"],
      ["two/src", "git worktree add ../../fix", "weather-stat"],
      ["tree", "git worktree add ../fix", "weather-stat"],
      ["One Clone", "cd ../two && git worktree add ../fix", "weather-stat"],
      ["One Clone", "git -C ../tree worktree add ../fix", "weather-stat"],
    ]) {
      const said = worktreePlaceRefusal({ tool_input: { command }, cwd: path.join(dir, from) }, undefined, root) ?? "";
      assert.ok(said.includes(`/w/${want}/fix`), `${from}: ${command}: ${said}`);
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("a chat whose launch names a worktree root has the hook, and is answered by it", async () => {
  for (const root of [undefined, "/src/w"]) {
    const s = startWithFixture("worktree-place", { env: { HELM_WORKTREE_ROOT: root } });
    try {
      await s.host.ready();
      await prompt(s.host, "make a worktree");
      await s.host.waitForType("agent_settled", 8000, 0);
      const init = s.received().find((r) => (r.request as Json | undefined)?.subtype === "initialize");
      assert.equal(JSON.stringify(init).includes("helm-worktree-place"), root !== undefined);
      const reply = s.received().find((r) => String((r.response as Json | undefined)?.request_id ?? "").startsWith("fake-hook-"));
      const said = ((reply?.response as Json | undefined)?.response as Json | undefined)?.hookSpecificOutput as Json | undefined;
      assert.equal(said?.permissionDecision, root && "deny");
    } finally {
      await s.done();
    }
  }
});
