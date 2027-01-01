// Where a model id's display name comes from: the name the user gave it in Settings → Local
// models, else the short name Helm makes from the model's own. One read feeds every label — the
// top bar chip, the composer's model line and the picker — and the same read reaches another PC:
// for a chat that runs elsewhere the labels come from that PC's own catalogue, so its aliases show
// there as they do there.
//
// Names live in the local-model settings, saved by the Settings page or by a chat (which shows a
// notice with Undo). Either way the host says `local_models` and the labels are read again.

import { useEffect, useSyncExternalStore } from 'react';
import type { Api } from '../api/client.ts';
import type { EventBus } from '../api/events.ts';
import type { LocalModelsState } from '../settings/localmodels/model.ts';
import { isLocalModelId, isPaidModelId, isPictureModelId, prettyLocalModelId, prettyModelName } from './localModel.ts';

type Labels = Map<string, string>;

const caches = new Map<string, Labels>();
/** The names of the image models and the pay-as-you-go models by id, from the catalogue: a chat's
 * lines name its model with them. */
const catalogueNames: Labels = new Map();
const loading = new Map<string, Promise<void>>();
let version = 0;
const listeners = new Set<() => void>();

function bump(): void {
  version += 1;
  for (const l of listeners) l();
}

export function subscribe(l: () => void): () => void {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
}

export function snapshotVersion(): number {
  return version;
}

const keyOf = (deviceUid?: string): string => (deviceUid ? `device:${deviceUid}` : 'local');

/** Take in this PC's Local models settings: the alias a model has, else its default short name. */
export function primeLocalLabels(s: LocalModelsState): void {
  const m: Labels = new Map();
  for (const n of s.modelNames) {
    const label = n.alias ?? n.defaultName;
    if (label) m.set(n.id, label);
  }
  caches.set('local', m);
  loading.delete('local');
  bump();
}

/** What a catalogue says about the models whose names come from nowhere else. */
interface NamedModels {
  images?: readonly { id: string; name: string }[];
  paid?: readonly { id: string; name: string }[];
}

/** Take in the image and pay-as-you-go models a catalogue lists, by name. */
export function primeCatalogueLabels(c: NamedModels | null | undefined): void {
  let changed = false;
  for (const m of [...(c?.images ?? []), ...(c?.paid ?? [])]) {
    if (m.name && catalogueNames.get(m.id) !== m.name) {
      catalogueNames.set(m.id, m.name);
      changed = true;
    }
  }
  if (changed) bump();
}

/** This PC's labels went stale (an agent changed the local-model settings); read them again. */
export function invalidateLocalLabels(): void {
  caches.delete('local');
  loading.delete('local');
  bump();
}

/** Read one PC's labels once; repeats while it is loading share the read. A failed read leaves
 * the fallback (the name made from the model id) and tries again next time. */
export function ensureLabels(api: Api, deviceUid?: string): Promise<void> {
  const key = keyOf(deviceUid);
  const now = loading.get(key);
  if (now) return now;
  const p = (
    deviceUid
      ? api<NamedModels & { local?: { id: string; name: string }[] }>('model_catalogue', { harness: 'claude', deviceUid }).then((c) => {
          primeCatalogueLabels({ paid: c.paid });
          const m: Labels = new Map();
          for (const r of c.local ?? []) if (r.name) m.set(r.id, r.name);
          caches.set(key, m);
        })
      : api<LocalModelsState>('local_models_state', {}).then((s) => {
          primeLocalLabels(s);
          // These models' names come with the catalogue; a failed read only leaves them out.
          void api<NamedModels>('model_catalogue', { harness: 'claude' })
            .then(primeCatalogueLabels)
            .catch(() => undefined);
        })
  ).then(
    () => bump(),
    () => {
      loading.delete(key);
    },
  );
  loading.set(key, p);
  return p;
}

/** The display name of a model id right now: the label on record if it has one, else (for a
 * local or a pay-as-you-go id) the short name made from the id. null when the name is only in a catalogue that is
 * not read yet (a Claude id). */
export function modelDisplayName(id: string | null | undefined, deviceUid?: string): string | null {
  if (!id) return null;
  if (isPictureModelId(id)) return catalogueNames.get(id) ?? null;
  if (isPaidModelId(id)) return catalogueNames.get(id) ?? prettyModelName(id);
  const hit = caches.get(keyOf(deviceUid))?.get(id);
  if (hit) return hit;
  if (isLocalModelId(id)) return prettyLocalModelId(id);
  return null;
}

/**
 * A Claude model as a person would say it, read from the name the API gives a reply:
 * `claude-haiku-4-5-20251001` is "Haiku 4.5", `claude-3-5-sonnet-20241022` is "Sonnet 3.5",
 * `claude-opus-5-5` is "Opus 5.5". Null for a name that is not a Claude one.
 */
export function claudeModelName(id: string | null | undefined): string | null {
  if (!id) return null;
  const parts = id.toLowerCase().replace(/\[[^\]]*\]$/, '').split('-').filter(Boolean);
  if (parts.shift() !== 'claude') return null;
  const small = (p: string) => /^\d{1,2}$/.test(p);
  const at = parts.findIndex((p) => /^[a-z]+$/.test(p) && p !== 'latest');
  if (at < 0) return null;
  // The version is the small numbers beside the family: after it (`opus-4-5`), or before it in
  // the older names (`3-5-sonnet`). A date or `latest` is not part of it.
  let after = parts.slice(at + 1);
  const stop = after.findIndex((p) => !small(p));
  if (stop >= 0) after = after.slice(0, stop);
  const version = (after.length > 0 ? after : parts.slice(0, at).filter(small)).slice(0, 2).join('.');
  const family = parts[at]!;
  return `${family.charAt(0).toUpperCase()}${family.slice(1)}${version ? ` ${version}` : ''}`;
}

/** The React view of one model id's display name: the label on record (reading it in the first
 * time), upgraded in place once it arrives. */
export function useModelDisplayName(
  api: Api,
  bus: EventBus,
  model: string | null,
  deviceUid: string | null = null,
): string | null {
  useSyncExternalStore(subscribe, snapshotVersion);
  useEffect(() => {
    if (!model) return;
    void ensureLabels(api, deviceUid ?? undefined);
    if (deviceUid) return;
    // A chat changed the local-model settings: this PC's labels may have gone stale.
    return bus.on('local_models', () => {
      invalidateLocalLabels();
      void ensureLabels(api);
    });
  }, [api, bus, model, deviceUid]);
  return modelDisplayName(model, deviceUid ?? undefined);
}
