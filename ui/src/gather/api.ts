// Typed wrappers over the gatekeeper's gather ops (host/crates/gatekeeper, ops.rs). Every call
// still goes through api(op, args). The host generates no bindings for this one small shape; the
// interface below mirrors the host's GatherView and stays true only as long as it stays small.

import type { Api } from '../api/client.ts';

/** One chat's gather-only switch: on or off, who set it last, why and when. */
export interface GatherView {
  on: boolean;
  /** Who last changed it; null while the chat has never touched the switch. */
  setBy: 'user' | 'agent' | null;
  reason: string | null;
  /** When it was last changed (epoch ms); null while untouched. */
  since: number | null;
}

export function gatherOps(api: Api) {
  return {
    get: (chatId: string) => api<GatherView>('gather_mode_get', { chatId }),
    set: (chatId: string, on: boolean) => api<GatherView>('gather_mode_set', { chatId, on }),
  };
}

export type GatherOps = ReturnType<typeof gatherOps>;
