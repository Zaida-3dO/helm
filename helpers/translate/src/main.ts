// Entry point: read one translate job (JSON) from stdin, write one JSON answer to stdout, exit.

import { offline, type OfflineJob } from "./offline.ts";
import { translate, type TranslateJob } from "./translate.ts";

const MAX_JOB_BYTES = 512 * 1024;

let input = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (d: string) => {
  input += d;
  if (input.length > MAX_JOB_BYTES) {
    process.stdout.write(JSON.stringify({ error: "job too large" }) + "\n");
    process.exit(2);
  }
});
process.stdin.on("end", () => {
  let job: TranslateJob | OfflineJob;
  try {
    job = JSON.parse(input) as TranslateJob | OfflineJob;
    if (typeof job.text !== "string") throw new Error("bad job");
  } catch {
    process.stdout.write(JSON.stringify({ error: "the job is not valid JSON" }) + "\n");
    process.exit(2);
  }
  void (job.task === "offline" ? offline(job) : translate(job)).then((r) => {
    process.stdout.write(JSON.stringify(r) + "\n");
    process.exit(0);
  });
});
