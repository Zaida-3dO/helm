// A login shared as a link, end to end in the real debug app: the link pasted in the composer is
// taken out of it, the card opens the import window on a local copy of the share page
// (HELM_TEST_SHARE_PAGE), Helm presses "I accept" once and reads the fields, and the second card
// saves it. The page tries to call Helm and is refused; neither the link's key nor the password is
// left anywhere in the profile. A link pasted on the New chat page belongs to the chat it starts.
//
// Run: `npm run build:debug` at the root, then `npm run e2e -w checks -- --files w11-shared-login`.

import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import type { AddressInfo } from "node:net";
import path from "node:path";
import { after, before, describe, test } from "node:test";
import { api, dispose, launchApp, newChat, scratchDir, shot, tid, waitText, type App } from "./harness.ts";

const OUT = process.env.HELM_E2E_OUT ?? scratchDir("helm-e2e-out-");
const profile = scratchDir("helm-e2e-profile-");
const folder = scratchDir("helm-e2e-work-");
const PASSWORD = "dummy-Pa55-only-for-this-check";
const USER = "someone@shop.example";

// Made-up links: the last digit of the id picks what the copy of the page shows.
const KEY = "0123456789abcdef".repeat(8);
const linkOf = (variant: number) => `https://share.dashlane.com/00000000-0000-0000-0000-00000000000${variant}#${key(variant)}`;
const key = (variant: number) => `${variant}${KEY.slice(1)}`;
const GOOD = 1;
const SPENT = 2;
const NO_SITE = 3;
const FROM_NEW_CHAT = 4;

/** A hand-written stand-in for the share page: the same labels and test ids, nothing else. */
const PAGE = `<!doctype html><meta charset="utf-8"><title>Shared item</title>
<h1>Privacy Notice</h1><button id="accept" disabled>I accept</button><div id="item"></div>
<script>
const variant = Number(location.pathname.slice(-1));
const say = (what) => fetch('/report?' + what + '&variant=' + variant, { method: 'POST' });
(async () => {
  const bridge = window.__TAURI_INTERNALS__;
  if (!bridge) return say('bridge=none');
  try { await bridge.invoke('api', { op: 'logins_list', args: {} }); say('bridge=answered'); }
  catch { say('bridge=refused'); }
})();
const field = (label, value, type = 'text', id = 'f' + Math.random().toString(36).slice(2)) =>
  '<label for="' + id + '">' + label + '</label><input readonly id="' + id + '" type="' + type + '" value="' + value + '">';
setTimeout(() => { document.getElementById('accept').disabled = false; }, 800);
document.getElementById('accept').addEventListener('click', () => {
  say('accepted=1');
  const item = document.getElementById('item');
  item.textContent = 'Loading';
  setTimeout(() => {
    if (variant === ${SPENT}) { item.textContent = 'This link is no longer valid.'; return; }
    item.innerHTML = '<h2>A shop</h2>' + field('Email', '${USER}') + '<button data-testid="email-copy-btn">Copy</button>'
      + field('Alternate username', 'second-name')
      + field('Password', '${PASSWORD}', 'password') + '<button data-testid="password-copy-btn">Copy</button>'
      + (variant === ${NO_SITE} ? '' : field('Website', 'www.shop.example/account'))
      + '<label for="n">Notes</label><textarea id="n">a private note</textarea>';
  }, 300);
});
</script>`;

const reports: string[] = [];
let server: http.Server;
let app: App | undefined;
const page = () => app!.page;

/** Paste `text` into the composer as the clipboard would. */
async function paste(text: string): Promise<void> {
  await page().click(tid("composer"));
  await page().keyboard.press("Control+End");
  await page().evaluate((t) => {
    const data = new DataTransfer();
    data.setData("text/plain", t);
    document.querySelector('[data-testid="composer"]')!.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
  }, text);
}

const card = (stage: string) => tid("login-card", `[data-stage="${stage}"]`);
const count = (what: string, variant: number) => reports.filter((r) => r === `${what}&variant=${variant}`).length;

/** The files of the profile that hold `needle`, the web views' own stores aside. */
function holding(needle: string, dir = profile): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const at = path.join(dir, e.name);
    if (e.isDirectory()) return holding(needle, at);
    try {
      const bytes = fs.readFileSync(at);
      return bytes.includes(needle) || bytes.includes(Buffer.from(needle, "utf16le")) ? [at] : [];
    } catch {
      // A file a web view holds open.
      return [];
    }
  });
}

async function until(what: string, f: () => boolean, ms = 20_000): Promise<void> {
  const end = Date.now() + ms;
  while (!f()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}; reports: ${reports.join(" ")}`);
    await new Promise((r) => setTimeout(r, 200));
  }
}

/** Whether a notice lies over the card. */
const covered = () =>
  page().evaluate(() => {
    const card = document.querySelector('[data-testid="login-card"]')!.getBoundingClientRect();
    return [...document.querySelectorAll('[data-testid="toast-slot"] > *')].some((n) => n.getBoundingClientRect().top < card.bottom);
  });

/** Every look, dark first, wide and narrow. */
async function looks(name: string): Promise<void> {
  for (const mode of ["dark", "light"]) {
    await api(page(), "preference", { key: "appearance", value: mode });
    await page().waitForFunction((m) => document.documentElement.dataset.theme === m, mode, { timeout: 5_000 });
    for (const [width, height] of [[1440, 900], [760, 560]] as const) {
      await page().setViewportSize({ width, height });
      await page().waitForTimeout(300);
      assert.equal(await covered(), false, `a notice lies over the card at ${width} (${mode})`);
      await shot(page(), OUT, `${name}-${mode}-${width}`);
    }
  }
  await page().setViewportSize({ width: 1440, height: 900 });
}

describe("a login shared as a link", { timeout: 6 * 60_000 }, () => {
  before(async () => {
    server = http.createServer((req, res) => {
      const url = new URL(req.url ?? "/", "http://x");
      if (url.pathname === "/report") {
        reports.push(url.search.slice(1));
        res.end();
        return;
      }
      res.writeHead(200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store" });
      res.end(PAGE);
    });
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    const port = (server.address() as AddressInfo).port;
    app = await launchApp(profile, { env: { HELM_TEST_SHARE_PAGE: `http://127.0.0.1:${port}` } });
    await newChat(page(), folder);
  });
  after(async () => {
    await dispose(app);
    server.close();
  });

  test("pasted, read in its own window, saved from the card", async () => {
    await paste(`my shop login ${linkOf(GOOD)}`);
    await page().waitForSelector(card("waiting"), { timeout: 15_000 });
    assert.equal((await page().textContent(tid("composer")))?.trim(), "my shop login [login link kept by Helm]");
    assert.equal(count("accepted=1", GOOD), 0, "the window never opens by itself");
    await looks("waiting");

    await page().click(tid("login-card-open"));
    await page().waitForSelector(card("ready"), { timeout: 45_000 });
    const text = (await page().textContent(card("ready"))) ?? "";
    assert.ok(text.includes("shop.example") && text.includes(USER), text);
    assert.ok(!text.includes(PASSWORD), "the card names site and user only");
    assert.equal(count("accepted=1", GOOD), 1);
    assert.equal(count("bridge=refused", GOOD) + count("bridge=none", GOOD), 1, reports.join(" "));
    await looks("ready");
    const data = path.join(profile, "login-import");
    await until("the window's data to be deleted", () => !fs.existsSync(data) || fs.readdirSync(data).length === 0);

    await page().click(tid("login-card-save"));
    await page().waitForSelector(tid("login-card"), { state: "detached", timeout: 15_000 });
    const { logins } = (await api(page(), "logins_list", {})) as { logins: { site: string; username: string }[] };
    assert.deepEqual(logins.map((l) => [l.site, l.username]), [["shop.example", USER]]);
    await waitText(page(), "the shared login was saved");
    for (const secret of [key(GOOD).slice(0, 48), PASSWORD, "a private note"]) assert.deepEqual(holding(secret), [], "nothing kept in the clear");
  });

  test("a spent link says so, and one without a site asks for it", async () => {
    await paste(linkOf(SPENT));
    await page().click(`${card("waiting")} ${tid("login-card-open")}`);
    await page().waitForSelector(card("gone"), { timeout: 45_000 });
    await looks("gone");
    assert.equal(count("accepted=1", SPENT), 1, "pressed once only");
    assert.equal(await page().textContent(`${card("gone")} ${tid("login-card-open")}`), "Try again", "the link is kept");
    await page().click(tid("login-card-refuse"));
    await page().waitForSelector(tid("login-card"), { state: "detached", timeout: 15_000 });

    await paste(linkOf(NO_SITE));
    await page().click(`${card("waiting")} ${tid("login-card-open")}`);
    await page().waitForSelector(tid("login-card-site"), { timeout: 45_000 });
    assert.equal(await page().isDisabled(tid("login-card-save")), true, "a site is needed");
    await page().fill(tid("login-card-site"), "shop.example");
    await page().waitForSelector(tid("login-card-replaces"));
    await looks("no-site");
    await page().click(tid("login-card-refuse"));
    await page().waitForSelector(tid("login-card"), { state: "detached", timeout: 15_000 });
    await waitText(page(), "the person declined");
    for (const v of [SPENT, NO_SITE]) assert.deepEqual(holding(key(v).slice(0, 48)), []);
    const held = fs.readdirSync(path.join(profile, "credentials")).filter((f) => f.startsWith("loginlink") || f.startsWith("loginread"));
    assert.deepEqual(held, [], "refusing forgets everything");
  });

  test("pasted on the New chat page, the new chat is told it was saved", async () => {
    const chat = () => page().getAttribute(tid("chat-view"), "data-chat-id");
    const before = await chat();
    await page().click(tid("new-chat"));
    await page().waitForSelector(tid("newchat-page"), { timeout: 15_000 });
    await paste(`log in with ${linkOf(FROM_NEW_CHAT)}`);
    await page().waitForSelector(card("waiting"), { timeout: 15_000 });
    await page().click(tid("send"));
    await page().waitForSelector(tid("newchat-page"), { state: "detached", timeout: 30_000 });
    const made = await chat();
    assert.ok(made && made !== before, "a new chat opened");

    await page().click(tid("login-card-open"));
    await page().waitForSelector(card("ready"), { timeout: 45_000 });
    await page().click(tid("login-card-save"));
    await page().waitForSelector(tid("login-card"), { state: "detached", timeout: 15_000 });
    await waitText(page(), "the shared login was saved");
    assert.equal(await chat(), made);
    assert.deepEqual(holding(key(FROM_NEW_CHAT).slice(0, 48)), []);
  });
});
