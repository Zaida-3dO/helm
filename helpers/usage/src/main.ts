// Entry point: read one usage job (JSON) from stdin, write one JSON answer to stdout, exit.

import { readControlUsage, type ControlJob } from "./control.ts";

const MAX_JOB_BYTES = 64 * 1024;

interface Job extends ControlJob {
  kind?: string;
}

let input = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (d: string) => {
  input += d;
  if (input.length > MAX_JOB_BYTES) {
    process.stdout.write(JSON.stringify({ ok: false, reason: "error", message: "job too large" }) + "\n");
    process.exit(2);
  }
});
process.stdin.on("end", () => {
  let job: Job;
  try {
    job = JSON.parse(input) as Job;
  } catch {
    process.stdout.write(JSON.stringify({ ok: false, reason: "error", message: "the job is not valid JSON" }) + "\n");
    process.exit(2);
  }
  if (job.kind !== "plan") {
    process.stdout.write(JSON.stringify({ ok: false, reason: "error", message: `unknown job kind: ${String(job.kind)}` }) + "\n");
    process.exit(2);
  }
  void readControlUsage(job).then((r) => {
    process.stdout.write(JSON.stringify(r) + "\n");
    process.exit(0);
  });
});
