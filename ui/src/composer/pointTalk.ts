// Point and talk: the shortcut the host registers with Windows starts it from any program, the
// user talks while pointing at things on the screen, and the same shortcut ends it. The host
// follows the pointer and takes the pictures; this page only hears the voice, because the
// microphone is the page's. What comes back is a text with a number at each "this" and pictures
// with the same numbers, which land in the open chat's box for the user to check and send.

import type { ShellController } from '../shell/context.ts';
import { shellOps } from '../api/shell.ts';
import { openNewChat } from '../newchat/index.ts';
import { toast } from '../ui/index.ts';
import { bytesToBase64 } from './attachments.ts';
import { dictationOps, dictationPlan, LiveWords, problemOf, Recorder } from './dictation.ts';
import { setLiveOwner } from './MicButton.tsx';
import { composerApi, openComposer } from './slots.ts';

/** How long a composer gets to open when no chat was. */
const COMPOSER_WAIT_MS = 5_000;

async function waitForComposer(): Promise<string | null> {
  if (openComposer() === null) openNewChat({});
  const until = Date.now() + COMPOSER_WAIT_MS;
  while (openComposer() === null && Date.now() < until) await new Promise((r) => setTimeout(r, 50));
  return openComposer();
}

/** The longest the host follows the pointer; the voice ends with it. */
const LONGEST_MS = 120_000;

/** Listens for the shortcut until the returned function is called. */
export function installPointTalk(shell: ShellController): () => void {
  const ops = dictationOps(shell.api);
  let busy = false;
  let end: (() => Promise<Record<string, unknown>>) | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const start = async () => {
    const [view, settings] = await Promise.all([ops.get(), shellOps(shell.api).get()]);
    const { way } = dictationPlan(view);
    if (way === 'none') throw new Error('Point and talk needs dictation. Set it up in Settings → Shell.');
    const chord = settings.settings.pointHotkey;
    const began = performance.now();
    await shell.api('point_start', { note: `Listening. Point and talk, then press ${chord ?? 'the shortcut'} again` });
    if (way === 'record') {
      const recorder = new Recorder();
      await recorder.start(settings.settings.dictationMic?.name ?? null, () => undefined);
      const offsetMs = Math.round(performance.now() - began);
      end = async () => ({ wavBase64: bytesToBase64(recorder.finish()), offsetMs });
      return;
    }
    const heard = new LiveWords();
    const off = shell.bus.on('live_transcript', (e) => heard.hear({ final: e.final === true, text: String(e.text ?? '') }, Math.round(performance.now() - began)));
    // A composer that was dictating lets go of the microphone; the words are not for its draft.
    const claim = Symbol('point');
    setLiveOwner(claim);
    try {
      await ops.live('start');
    } catch (e) {
      off();
      setLiveOwner(null);
      throw e;
    }
    end = async () => {
      try {
        await ops.live('stop');
      } finally {
        off();
        setLiveOwner(null);
      }
      return { words: heard.all() };
    };
  };

  const finish = async (stop: () => Promise<Record<string, unknown>>) => {
    const said = await stop();
    const r = await shell.api<{ text: string; pictures: { name: string; data: string }[] }>('point_finish', said);
    if (!r.text) {
      toast.show({ kind: 'info', text: "Didn't catch any words, so nothing was added." });
      return;
    }
    const chatId = await waitForComposer();
    if (!chatId) throw new Error('There was no open chat to put your words in.');
    const composer = composerApi(chatId);
    composer.insert(r.text);
    const files = r.pictures.map((p) => new File([Uint8Array.from(atob(p.data), (c) => c.charCodeAt(0))], p.name, { type: 'image/jpeg' }));
    if (files.length) await composer.attach(files);
  };

  const press = async () => {
    // A press while the last one is still being worked out changes nothing.
    if (busy) return;
    busy = true;
    clearTimeout(timer);
    try {
      const stop = end;
      end = null;
      if (stop) await finish(stop);
      else {
        await start();
        timer = setTimeout(() => void press(), LONGEST_MS);
      }
    } catch (e) {
      end = null;
      await shell.api('point_cancel').catch(() => undefined);
      const known = e instanceof Error && e.constructor === Error;
      toast.show({ kind: 'error', text: known ? e.message : problemOf(e).message.replace(' Your recording is kept: Retry.', '') });
    } finally {
      busy = false;
    }
  };
  const off = shell.bus.on('point_talk', () => void press());
  return () => {
    off();
    clearTimeout(timer);
  };
}
