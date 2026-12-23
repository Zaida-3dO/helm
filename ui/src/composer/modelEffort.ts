// The unified model and effort picker's pure parts.

import type { ImageModelInfo, LocalModelInfo, ModelCatalogue, OffServer } from '../api/types.ts';
import { prettyModelName } from '../state/localModel.ts';

const EFFORT_LABELS: Record<string, string> = {
  off: 'No thinking',
  minimal: 'Minimal',
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'Extra high',
  max: 'Max',
};

export const FALLBACK_EFFORTS = ['low', 'medium', 'high', 'xhigh', 'max'];

export function effortLabel(effort: string): string {
  return EFFORT_LABELS[effort] ?? effort;
}

/**
 * A local model has no effort setting; the same stops set how much it thinks before answering.
 * Low turns thinking off, so it reads "No thinking"; the others read as the stop plus "thinking".
 */
export function thinkingLabel(effort: string): string {
  return effort === 'low' ? 'No thinking' : `${effortLabel(effort)} thinking`;
}

/** The ids of local models start with this, then the server's id, then the server's own model name. */
const LOCAL_PREFIX = 'local/';

export function isLocalModel(id: string | null | undefined): boolean {
  return !!id && id.startsWith(LOCAL_PREFIX);
}

/** The server id inside a local model id (`local/<server>/<model>`), or null. The model part may hold `/` and `:`. */
export function localServerId(id: string | null | undefined): string | null {
  if (!isLocalModel(id)) return null;
  const rest = id!.slice(LOCAL_PREFIX.length);
  const at = rest.indexOf('/');
  return at > 0 ? rest.slice(0, at) : null;
}

/**
 * The line beside the picker's "Check servers" button. Helm asks the local servers only when the
 * user does, so the list shows what they said last time; `checked` is whether this picker has
 * asked. A server that answered but has something to say (it lists no models, say) says it here.
 */
export function localHint(catalogue: ModelCatalogue | null, checked: boolean, notes: readonly string[] = []): string {
  const note = notes.find((n) => n.trim());
  if (note) return note;
  if ((catalogue?.local?.length ?? 0) > 0) return 'Local models';
  return checked ? 'Local models: none found' : 'Local models: not checked yet';
}

/** The model's own name inside a local model id (`local/<server>/<model>`). */
export function localModelName(id: string): string {
  const rest = id.slice(LOCAL_PREFIX.length);
  const at = rest.indexOf('/');
  return at >= 0 ? rest.slice(at + 1) : rest;
}

/** A context size as people write it: 262144 → "256k", 1000000 → "1M". */
export function formatContext(tokens: number | undefined): string {
  if (!tokens || tokens <= 0) return '';
  if (tokens >= 1_000_000) return `${Math.round(tokens / 100_000) / 10}M`;
  return tokens >= 1024 ? `${Math.round(tokens / 1024)}k` : String(tokens);
}

/** The model's name without a parenthesised suffix ("Opus 4.5 (1M)" → "Opus 4.5"). */
export function shortName(name: string): string {
  return name.replace(/\s*\([^)]*\)\s*$/, '').trim() || name;
}

/**
 * The trigger's label: "Model · Effort". A local model shows its name as the user chose it (an
 * alias is kept whole) and reads the lowest stop, which turns thinking off, as "No thinking".
 */
export function triggerLabel(modelName: string, effort: string, local = false): string {
  const { name, rest } = triggerParts(modelName, effort, local);
  return `${name} · ${rest}`;
}

/** The trigger's label in two parts: the name that always shows and the effort word that gives way
 * first. A picture chat has no effort, so its label is the image model's name alone. */
export function triggerParts(modelName: string, effort: string, local = false, picture = false): { name: string; rest: string } {
  if (picture) return { name: modelName, rest: '' };
  if (local) return { name: modelName, rest: effort === 'low' ? 'No thinking' : effortLabel(effort) };
  return { name: shortName(modelName), rest: effortLabel(effort) };
}

/** One step left (-1) or right (+1) along the efforts, stopping at the ends. */
export function stepEffort(efforts: string[], current: string, dir: -1 | 1): string {
  if (efforts.length === 0) return current;
  const i = efforts.indexOf(current);
  if (i < 0) return efforts[dir > 0 ? 0 : efforts.length - 1]!;
  return efforts[Math.max(0, Math.min(efforts.length - 1, i + dir))]!;
}

export type RowGroup = 'Claude' | 'Local' | 'Pictures';

export interface ModelRow {
  id: string;
  /** The model's friendly name: the user's alias, else the default short name. Never a raw id. */
  title: string;
  /** The name the trigger and the chip use (the same friendly name). */
  name: string;
  /** One short status under the name ("loaded", "starts when you use it"); empty when there is
   * nothing worth saying (a Claude model). */
  detail: string;
  disabled: boolean;
  /** The section the row sits in: Claude, Local or Pictures. Left out when the list has only one. */
  group?: RowGroup;
  /** Why the row is disabled, shown as its tooltip. */
  hint?: string;
  /** A greyed row that can still be clicked: it opens the Settings page it names (where the server
   * or image generation is turned on). It is never chosen as the model. */
  opensSettings?: 'localmodels' | 'imagegen';
  /** What a search matches besides the title and status: the id, the server, the model's own name. */
  search: string;
  /** The row is an image model: picking it makes the chat a picture chat. */
  picture?: boolean;
  /** The model is ready on the graphics card now (a loaded local model, a running ComfyUI): the
   * status wears a small mark so it stands out at a glance. */
  ready?: boolean;
}

/** The ids of image models start with this; a chat on one is a picture chat. */
const IMAGE_PREFIX = 'image/';

/** True for an image model id (`image/<modelId>`): a chat on it is a picture chat, which makes
 * pictures from each message and has no effort, tools or system prompt. */
export function isPictureModel(id: string | null | undefined): boolean {
  return !!id && id.startsWith(IMAGE_PREFIX);
}

/**
 * The user's own name for a model, when the row carries one. The app names an unaliased model by
 * its default short name (which a clash may lengthen with the model's next distinguishing word —
 * that still starts with the short name); any other name is one the user typed.
 */
function userAlias(name: string, model: string): string | null {
  const pretty = prettyModelName(model);
  if (!pretty || name === pretty || name.startsWith(`${pretty} `) || pretty === model) return null;
  return name;
}

/** A local model's one status in the picker. */
function localStatus(m: LocalModelInfo): string {
  if (!m.reachable) return m.startable ? 'starts when you use it' : 'not running';
  return m.loaded === true ? 'loaded' : 'loads when you use it';
}

/**
 * How a local model reads in a plain list (Settings → Runtime, the speaker, voice and Telegram
 * pickers): the model's own name when it differs, the server, the context size, and the status
 * when there is one worth saying.
 */
function localDescription(m: LocalModelInfo): string {
  const parts = [m.model !== m.name ? m.model : '', m.server, formatContext(m.contextTokens)].filter(Boolean);
  if (!m.reachable) parts.push(m.startable ? 'not running, starts when you use it' : 'not answering');
  else if (m.loaded === true) parts.push('loaded');
  return parts.join(' · ');
}

function localRow(m: LocalModelInfo): ModelRow {
  const alias = userAlias(m.name, m.model);
  const down = !m.reachable && !m.startable;
  return {
    id: m.id,
    title: m.name,
    name: m.name,
    detail: localStatus(m),
    ready: m.reachable && m.loaded === true,
    disabled: down,
    // A server that did not answer and that Helm cannot start: the tooltip says what to do.
    hint: down ? `${m.server} did not answer. Check that it is running, or look in Settings → Local models.` : undefined,
    group: 'Local',
    // An alias is searchable by the default name it stands for, so nobody has to remember which
    // pet name belongs to which model.
    search: [m.id, m.model, m.server, alias ? prettyModelName(m.model) : ''].filter(Boolean).join(' '),
  };
}

/** What a server that is switched off says, in every list: one row for the server, no models. */
export const OFF_HINT = 'Turn it on in Settings → Local models';

function offRow(s: OffServer): ModelRow {
  return { id: `local-off/${s.id}`, title: `${s.name} is off`, name: s.name, detail: 'turn it on in Settings', disabled: false, hint: OFF_HINT, group: 'Local', opensSettings: 'localmodels', search: s.id };
}

/** How ComfyUI stands for an image model, in a few words. */
const IMAGE_STATUS: Record<ImageModelInfo['status'], string> = {
  running: 'ComfyUI running',
  startable: 'starts ComfyUI when you use it',
  stopped: 'ComfyUI not running',
  off: 'turn it on in Settings',
};

/** Why an image row is greyed in a chat that already talks to a text model. */
export const PICTURES_NEW_CHAT_HINT = 'A chat that has started on a text model cannot switch to pictures. Start a new chat to make pictures.';

/**
 * An image model's row: an ordinary row under Pictures, marked "image only" with how ComfyUI
 * stands. While a local text model is loaded the row says that model is unloaded while pictures
 * are made, since both cannot share the graphics card. A text chat that has started cannot become
 * a picture chat: its rows are greyed with the reason in view.
 */
function imageRow(m: ImageModelInfo, loadedText: string | null, locked: boolean): ModelRow {
  const parts = ['Image only'];
  if (locked) parts.push('only in a new chat');
  else {
    parts.push(IMAGE_STATUS[m.status] ?? m.status);
    if (loadedText && m.status !== 'off') parts.push(`unloads ${loadedText} while it runs`);
  }
  const off = !locked && m.status === 'off';
  return {
    id: m.id,
    title: m.name,
    name: m.name,
    detail: parts.join(' · '),
    ready: !locked && m.status === 'running',
    disabled: locked,
    hint: locked ? PICTURES_NEW_CHAT_HINT : off ? 'Turn on image generation in Settings → Image generation' : undefined,
    group: 'Pictures',
    opensSettings: off ? 'imagegen' : undefined,
    search: `${m.id} pictures image`,
    picture: true,
  };
}

/** The name of the local text model loaded on the graphics card now, as the last check saw it. */
export function loadedLocalName(catalogue: Pick<ModelCatalogue, 'local'> | null): string | null {
  return catalogue?.local?.find((m) => m.reachable && m.loaded === true)?.name ?? null;
}

/**
 * Whether switching to `target` unloads another local model first, and which: the name of the
 * local model loaded now when the target is a different local model that is not loaded itself.
 * The picker asks before such a switch; any other change goes straight through.
 */
export function unloadsFor(catalogue: Pick<ModelCatalogue, 'local'> | null, target: string): string | null {
  if (!isLocalModel(target)) return null;
  const loaded = catalogue?.local?.find((m) => m.reachable && m.loaded === true);
  if (!loaded || loaded.id === target) return null;
  if (catalogue?.local?.find((m) => m.id === target)?.loaded === true) return null;
  return loaded.name;
}

/**
 * The local models every model list offers: the ones not hidden (a model on the hide list, or one
 * its server says cannot chat), plus `keep`, the model a chat or a setting already holds, which
 * stays listed so the choice never vanishes. One place decides it, for every picker.
 */
export function visibleLocal(local: readonly LocalModelInfo[] | undefined, keep?: Keep): LocalModelInfo[] {
  const kept: readonly (string | null | undefined)[] = typeof keep === 'object' && keep !== null ? keep : [keep];
  return (local ?? []).filter((m) => !m.hidden || kept.includes(m.id));
}

/** The model (or models) a chat or setting already holds, which a list keeps even when hidden. */
export type Keep = string | null | undefined | readonly (string | null | undefined)[];

/** The local models as `{id, name, description}` choices, for a plain model list (Settings → Runtime's new-chat model). */
export function localModelChoices(local: readonly LocalModelInfo[] | undefined, keep?: Keep): { id: string; name: string; description: string }[] {
  return visibleLocal(local, keep).map((m) => ({ id: m.id, name: m.name, description: localDescription(m) }));
}

export interface ModelChoice {
  id: string;
  name: string;
  description?: string;
  /** Greyed and not choosable, with the reason as `description`. */
  disabled?: boolean;
}

/**
 * Every model a plain list offers (the speaker, voice and Telegram settings, the per-source lists):
 * Claude's models, then the visible local ones, then one greyed line per local server that is
 * switched off. The composer's picker reads the same catalogue the same way (`modelRows`). Image
 * models are never offered here: only a chat in the app can be a picture chat.
 */
export function catalogueChoices(c: { models: readonly { id: string; name: string; description?: string }[]; local?: readonly LocalModelInfo[]; offServers?: readonly OffServer[] }, keep?: Keep): ModelChoice[] {
  return [
    ...c.models.map((m) => ({ id: m.id, name: m.name, description: m.description })),
    ...localModelChoices(c.local, keep),
    ...(c.offServers ?? []).map((s) => ({ id: `local-off/${s.id}`, name: `${s.name} is off`, description: OFF_HINT, disabled: true })),
  ];
}

/** What the picker's rows depend on besides the catalogue and the current model. */
export interface RowOptions {
  /** List the image models under Pictures (a chat's picker only). */
  pictures?: boolean;
  /** The chat's first turn has run: a text chat that has started cannot become a picture chat. */
  started?: boolean;
}

/**
 * The rows, in three sections: Claude's models, the local ones, and (in a chat's picker) the image
 * models. When the chat's model is not among them it gets a disabled row, so the current choice is
 * never silently replaced. A chat can change its text model at any time, in either direction: the
 * conversation carries over. A local server that did not answer greys its rows with the reason.
 * Each row carries one friendly name and one short status; where two local models share a name,
 * the server is added to tell them apart.
 */
export function modelRows(catalogue: ModelCatalogue | null, current: string | null, opts: RowOptions = {}): ModelRow[] {
  const claude: ModelRow[] = (catalogue?.models ?? []).map((m) => ({
    id: m.id,
    title: shortName(m.name),
    name: shortName(m.name),
    detail: '',
    disabled: false,
    group: 'Claude',
    search: `${m.id} ${m.name} claude`,
  }));
  const shownLocal = visibleLocal(catalogue?.local, current);
  const local = shownLocal.map(localRow);
  for (const [i, r] of local.entries()) {
    if (local.some((o, j) => j !== i && o.title === r.title)) r.detail = `${shownLocal[i]!.server} · ${r.detail}`;
  }
  local.push(...(catalogue?.offServers ?? []).map(offRow));
  const locked = !!opts.started && !isPictureModel(current);
  const loadedText = loadedLocalName(catalogue);
  const pictures = opts.pictures ? (catalogue?.images ?? []).map((m) => imageRow(m, loadedText, locked)) : [];
  if (current && ![...claude, ...local, ...pictures].some((r) => r.id === current)) {
    // A local model not listed (yet: the servers are only asked when the picker opens) reads as the
    // short name made from its id, never as the raw id.
    if (isLocalModel(current)) {
      const pretty = prettyModelName(localModelName(current));
      local.push({ id: current, title: pretty, name: pretty, detail: 'not in the list now', disabled: true, group: 'Local', search: current });
    } else if (isPictureModel(current)) {
      const name = current.slice(IMAGE_PREFIX.length);
      pictures.push({ id: current, title: name, name, detail: 'Image only · not in the list now', disabled: true, group: 'Pictures', search: current, picture: true });
    } else claude.push({ id: current, title: current, name: current, detail: 'not in the list now', disabled: true, group: 'Claude', search: current });
  }
  const rows = [...claude, ...local, ...pictures];
  // Headings only help when there is more than one section.
  if (new Set(rows.map((r) => r.group)).size < 2) for (const r of rows) delete r.group;
  return rows;
}

/**
 * "Claude Code's default" as the first row, under Claude when the list has headings. The new-chat
 * default offers it: choosing it stores no model, so Claude Code picks its own.
 */
export function withDefaultRow(rows: ModelRow[], id: string): ModelRow[] {
  const row: ModelRow = { id, title: "Claude Code's default", name: "Claude Code's default", detail: 'Claude Code picks the model', disabled: false, search: id };
  if (rows.some((r) => r.group)) row.group = 'Claude';
  return [row, ...rows];
}

/** Rows whose title, status or search words contain the query (case-insensitive). */
export function filterRows(rows: ModelRow[], q: string): ModelRow[] {
  const s = q.trim().toLowerCase();
  if (!s) return rows;
  return rows.filter((r) => `${r.title} ${r.detail} ${r.search}`.toLowerCase().includes(s));
}

/** What a commit changes: only the parts that differ from the chat's current choice. */
export function commitPatch(
  current: { model: string; effort: string },
  next: { model: string; effort: string },
): { model?: string; effort?: string } | null {
  const patch: { model?: string; effort?: string } = {};
  if (next.model && next.model !== current.model) patch.model = next.model;
  if (next.effort && next.effort !== current.effort) patch.effort = next.effort;
  return patch.model === undefined && patch.effort === undefined ? null : patch;
}
