// A stand-in for both pay-as-you-go services, OpenRouter and fal.ai, on one loopback address. A
// debug build of Helm started with HELM_TEST_PAID_BASE set to its address asks it instead of them:
//
//   OpenRouter, under /openrouter/api/v1:
//     GET  /models      two models with prices
//     GET  /key         any key is good
//     POST /messages    an Anthropic Messages answer, scripted by `reply`
//   fal.ai:
//     GET  /fal/api/v1/models/pricing              list prices of the endpoints asked about
//     POST /fal/rest/storage/upload/initiate       a place for a file, then PUT /put/<n>
//     POST /fal/queue/<endpoint>                   a ticket; GET status, GET result, PUT cancel
//     GET  /files/<n>                              the finished file
//
// Nothing here is a real key or a real price list, and nothing it does costs money.
//
// CLI: `node fakes/paid/server.ts [--port N] [--clip <an mp4>]` prints its address.

import fs from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { fileURLToPath } from "node:url";
import { startFakeLocalModel, type ReplyScript } from "../local-model/server.ts";

type Json = Record<string, unknown>;

export interface PaidRequest {
  method: string;
  path: string;
  authorization?: string;
  body?: Json;
}

export interface FakePaid {
  url: string;
  requests: PaidRequest[];
  /** Until this is called, what was asked of fal.ai stays in the making. */
  finish(): void;
  close(): Promise<void>;
}

const model = (id: string, name: string, prompt: string, completion: string) => ({
  id,
  name,
  created: 1,
  context_length: 200_000,
  pricing: { prompt, completion },
  architecture: { input_modalities: ["text"], output_modalities: ["text"] },
  top_provider: { max_completion_tokens: 32_000 },
  supported_parameters: ["tools"],
  endpoints: ["/api/v1/messages"],
});
const MODELS = [model("z-ai/glm-5.4", "Z.ai: GLM 5.4", "0.0000014", "0.0000044"), model("deepseek/deepseek-v4.1-flash", "DeepSeek: DeepSeek V4.1 Flash", "0.00000013", "0.00000059")];

/** The smallest thing that is a picture: one grey pixel. */
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mOsr6//DwAFkgKApaPI5QAAAABJRU5ErkJggg==", "base64");

export async function startFakePaid(opts: { port?: number; clip?: Buffer; reply?: (request: Json) => string | ReplyScript } = {}): Promise<FakePaid> {
  const answers = await startFakeLocalModel({ models: MODELS.map((m) => ({ name: m.id, loaded: true })), reply: opts.reply ?? "Hello from the stand-in." });
  const requests: PaidRequest[] = [];
  const asked: string[] = [];
  let finished = false;
  let url = "";

  const server = createServer((req, res) => {
    void (async () => {
      const chunks: Buffer[] = [];
      for await (const c of req) chunks.push(c as Buffer);
      const raw = Buffer.concat(chunks);
      const at = new URL(req.url ?? "/", url);
      const path = at.pathname;
      const json = req.headers["content-type"]?.includes("json") ? (JSON.parse(raw.toString("utf8")) as Json) : undefined;
      requests.push({ method: req.method ?? "GET", path, authorization: req.headers.authorization, body: json });
      const send = (body: unknown, status = 200) => {
        res.writeHead(status, { "content-type": "application/json" });
        res.end(JSON.stringify(body));
      };
      if (!path.startsWith("/put/") && !path.startsWith("/files/") && !path.endsWith("/models") && !req.headers.authorization) return send({ error: { message: "No key." } }, 401);
      if (path === "/openrouter/api/v1/models") return send({ data: MODELS });
      if (path === "/openrouter/api/v1/key") return send({ data: { limit_remaining: 12.5 } });
      if (path === "/openrouter/api/v1/messages") {
        const r = await fetch(`${answers.url}/v1/messages`, { method: "POST", headers: { "content-type": "application/json" }, body: raw });
        res.writeHead(r.status, { "content-type": r.headers.get("content-type") ?? "application/json" });
        for await (const part of r.body ?? []) res.write(part);
        return void res.end();
      }
      if (path === "/fal/api/v1/models/pricing") {
        const unit = (e: string) => (e.startsWith("kling/v4/image-to-video") ? 0.157 : 0.03);
        return send({ prices: (at.searchParams.get("endpoint_id") ?? "").split(",").map((e) => ({ endpoint_id: e, unit_price: unit(e), unit: "second", currency: "USD" })) });
      }
      if (path === "/fal/rest/storage/upload/initiate") {
        const n = requests.length;
        return send({ file_url: `${url}/given/${n}`, upload_url: `${url}/put/${n}` });
      }
      if (path.startsWith("/put/")) return send({});
      if (path.startsWith("/fal/queue/")) {
        const n = asked.push(path.slice("/fal/queue/".length)) - 1;
        return send({ request_id: String(n), status_url: `${url}/fal/status/${n}`, response_url: `${url}/fal/result/${n}`, cancel_url: `${url}/fal/cancel/${n}` });
      }
      const n = Number(path.split("/").pop());
      const clip = (asked[n] ?? "").includes("video");
      if (path.startsWith("/fal/status/")) return send({ status: finished ? "COMPLETED" : "IN_PROGRESS" });
      if (path.startsWith("/fal/cancel/")) return send({ status: "CANCELLATION_REQUESTED" }, 202);
      if (path.startsWith("/fal/result/")) return send(clip ? { video: { url: `${url}/files/${n}` } } : { images: [{ url: `${url}/files/${n}` }] });
      if (path.startsWith("/files/")) {
        res.writeHead(200, { "content-type": clip ? "video/mp4" : "image/png" });
        return void res.end(clip ? (opts.clip ?? Buffer.from("not really a clip")) : PNG);
      }
      send({ error: { message: "Not found." } }, 404);
    })().catch(() => req.socket.destroy());
  });
  await new Promise<void>((r) => server.listen(opts.port ?? 0, "127.0.0.1", r));
  url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  return {
    url,
    requests,
    finish: () => void (finished = true),
    close: async () => {
      await answers.close();
      server.closeAllConnections();
      await new Promise<void>((r) => server.close(() => r()));
    },
  };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === fs.realpathSync(process.argv[1])) {
  const arg = (name: string) => (process.argv.includes(name) ? process.argv[process.argv.indexOf(name) + 1] : undefined);
  const clip = arg("--clip");
  const fake = await startFakePaid({ port: Number(arg("--port") ?? 0), clip: clip ? fs.readFileSync(clip) : undefined });
  fake.finish();
  console.log(`fake-paid listening ${fake.url}`);
}
