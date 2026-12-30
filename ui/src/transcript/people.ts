// Whose message a row is, and in which colour: each person keeps, on every PC that reads the chat,
// the colour they have on the PC they wrote from. The host lists each person's colour settings per
// PC (`palettes`); the colour is solved here, against this window's light or dark page.

import { useEffect, useSyncExternalStore } from 'react';
import type { SentBy } from '../api/types.ts';
import { COLOUR_VARS, parseColours, readBase, solveColours, toHex } from '../shell/colours.ts';
import { parseSkin } from '../shell/theme.ts';
import type { Sender } from './sender.ts';

export interface Palette {
  profileId: string;
  personId: string;
  name: string;
  deviceId: string;
  deviceName: string;
  theme: string;
  accentHue: number | null;
  secondHue: number | null;
  tint: string;
  contrast: string;
  lastUsedAt: number | null;
}

/** The palettes, and who is reading: this PC and the profile the window is on. */
export interface People {
  palettes: Palette[];
  selfDevice: string | null;
  selfProfile: string | null;
  selfPerson: string;
}

export const NOBODY: People = { palettes: [], selfDevice: null, selfProfile: null, selfPerson: '' };

/** Whether `who` is this person: by the hub person when both have one, else by the profile. */
const same = (who: { profileId: string; personId?: string }, profileId: string | null, personId: string): boolean =>
  who.personId && personId ? who.personId === personId : who.profileId === profileId;

export const isMe = (from: SentBy, p: People): boolean => same(from, p.selfProfile, p.selfPerson);

/** The colours of the person on the PC they wrote from. The phone sends none: theirs last used. */
export function paletteFor(p: People, from: SentBy): Palette | undefined {
  const theirs = p.palettes.filter((x) => same(x, from.profileId, from.personId ?? ''));
  const exact = theirs.find((x) => x.deviceId === from.deviceId);
  if (exact || from.deviceId !== 'phone') return exact;
  return theirs.sort((a, b) => (b.lastUsedAt ?? 0) - (a.lastUsedAt ?? 0))[0];
}

/** Whether more than one person wrote in these rows, so each message has to say who. */
export function severalWrote(rows: readonly { details?: { from?: SentBy } | null }[]): boolean {
  const seen = new Set<string>();
  for (const r of rows) {
    const from = r.details?.from;
    if (from) seen.add(from.personId || from.profileId);
    if (seen.size > 1) return true;
  }
  return false;
}

/**
 * The sender line of a person's message, from what the row's text says (`sender`) and who the host
 * noted (`from`). A message typed at the reader's own PC by the reader needs none while they are
 * the only one writing.
 */
export function attributed(sender: Sender | null, from: SentBy | undefined, p: People, several: boolean, text: string): { sender: Sender | null; line: boolean; tinted: boolean } {
  if (!from) return { sender, line: true, tinted: false };
  const mine = isMe(from, p);
  const here = from.deviceId === p.selfDevice;
  // Until the palettes are read nothing is known about the reader: the row stays as its text says.
  if (p.selfDevice === null) return { sender, line: true, tinted: false };
  const name = mine ? 'You' : from.name;
  const tinted = !(mine && here);
  const line = several || !(mine && here);
  if (sender) {
    const personal = sender.side === 'me' || sender.kind === 'person';
    return { sender: personal ? { ...sender, name } : sender, line: personal ? line : true, tinted: tinted && personal };
  }
  if (!line) return { sender: null, line: false, tinted };
  const rest = here ? '' : `on ${from.deviceName}`;
  return { sender: { kind: 'pc', side: 'me', tone: 'accent', name, rest, tip: `${mine ? 'You' : from.name} wrote this on ${from.deviceName}`, text }, line, tinted };
}

const hues = new Map<string, string | null>();

/**
 * The palette's accent as this window shows it: its own hue if it set one, else its theme's, both
 * against the light or dark page in use. A theme is read by putting it on the root for the moment
 * of the read; nothing is painted in between.
 */
export function accentOf(palette: Palette, root: HTMLElement = document.documentElement): string | null {
  const mode = root.dataset.theme === 'dark' ? 'dark' : 'light';
  const key = [palette.theme, mode, root.dataset.skin, palette.accentHue, palette.contrast, palette.tint].join('|');
  const known = hues.get(key);
  if (known !== undefined) return known;
  const skin = root.dataset.skin;
  const style = root.style.cssText;
  root.dataset.skin = parseSkin(palette.theme);
  for (const name of COLOUR_VARS) root.style.removeProperty(name);
  const computed = getComputedStyle(root);
  const base = readBase((name) => computed.getPropertyValue(name));
  const solved = base ? (solveColours(parseColours(palette), mode, base).vars['--accent'] ?? toHex(base.accent)) : null;
  if (skin === undefined) delete root.dataset.skin;
  else root.dataset.skin = skin;
  root.style.cssText = style;
  hues.set(key, solved);
  return solved;
}

type Api = <T = unknown>(op: string, args?: unknown) => Promise<T>;
type Bus = { on: (kind: string, h: (e: Record<string, unknown>) => void) => () => void };

let held: People = NOBODY;
const listeners = new Set<() => void>();
let watching: Bus | null = null;

function load(api: Api): void {
  api<Partial<People>>('palettes')
    .then((r) => {
      held = { ...NOBODY, ...r, palettes: r?.palettes ?? [] };
      for (const l of [...listeners]) l();
    })
    .catch(() => undefined);
}

function watch(api: Api, bus: Bus): void {
  if (watching === bus) return;
  watching = bus;
  held = NOBODY;
  load(api);
  // Another PC's colours, a new profile, or the reader's own switch.
  bus.on('devices_changed', () => load(api));
  bus.on('profiles_changed', () => load(api));
  bus.on('preferences', (e) => {
    const changed = (e.changed ?? {}) as Record<string, unknown>;
    if (['customColours', 'interfaceTheme', 'activeProfile', 'appearance'].some((k) => k in changed)) load(api);
  });
}

/** The people and their colours, read once for the window and kept up to date. */
export function usePeople(api: Api, bus: Bus): People {
  useEffect(() => watch(api, bus), [api, bus]);
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => held,
  );
}
