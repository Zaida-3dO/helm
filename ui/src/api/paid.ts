// The pay-as-you-go ops (host/crates/paid): Settings → Pay as you go, and the card of a run of
// clips and pictures. Keys are write-only: no op returns one, only whether it is saved. The host
// says `paid {chatId?}` when a run, the money spent or the settings change.

import type { Api } from './client.ts';
import type { PaidModelInfo, PaidRun, PaidView } from './generated/paid/index.ts';

export type { PaidModelInfo, PaidRun, PaidView };
export type PaidRunItem = PaidRun['items'][number];

/** The two services a key can be for: text models, and clips and pictures. */
export type PaidService = 'openrouter' | 'fal';

export interface PaidPatch {
  monthlyLimitUsd?: number;
  chatsMayUse?: boolean;
  /** Replaces the list of models the picker offers, in order. */
  models?: string[];
  outputFolder?: string;
}

export function paidOps(api: Api) {
  return {
    get: () => api<PaidView>('paid_get', {}),
    save: (patch: PaidPatch) => api<PaidView>('paid_save', { ...patch }),
    setKey: (service: PaidService, key: string) => api<PaidView>('paid_set_key', { service, key }),
    forgetKey: (service: PaidService) => api<PaidView>('paid_forget_key', { service }),
    test: (service: PaidService) => api<{ ok: boolean; message: string }>('paid_test', { service }),
    search: (query: string) => api<{ models: PaidModelInfo[] }>('paid_models_search', { query }),
    run: (chatId: string, runId: string) => api<PaidRun>('paid_run_get', { chatId, runId }),
    stopRun: (chatId: string, runId: string) => api<PaidRun>('paid_run_stop', { chatId, runId }),
  };
}
