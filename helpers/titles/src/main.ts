// Entry point: read one title job (JSON) from stdin, write one JSON answer to stdout, exit. A job
// with `picture` is a picture chat's follow-up prompt instead (picture.ts).

import { makePicturePrompt, type PictureMergeJob } from "./picture.ts";
import { makeSuggestions, makeTitle, type TitleJob } from "./title.ts";

const MAX_JOB_BYTES = 256 * 1024;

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
  let job: TitleJob & { picture?: PictureMergeJob };
  try {
    job = JSON.parse(input) as TitleJob & { picture?: PictureMergeJob };
    if (typeof job.firstRequest !== "string") throw new Error("bad job");
  } catch {
    process.stdout.write(JSON.stringify({ error: "the job is not valid JSON" }) + "\n");
    process.exit(2);
  }
  const picture = job.picture;
  const run = picture ? makePicturePrompt({ ...job, picture }) : job.suggest ? makeSuggestions(job) : makeTitle(job);
  void (run as Promise<unknown>).then((r) => {
    process.stdout.write(JSON.stringify(r) + "\n");
    process.exit(0);
  });
});
