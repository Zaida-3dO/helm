// The one folder every background helper runs `claude` in. It lasts, so Claude Code keeps a single
// project folder for it, and it is neutral, so no project's hooks or settings are picked up.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export function helperFolder(): string {
  const dir = path.join(os.tmpdir(), "helm-helper");
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}
