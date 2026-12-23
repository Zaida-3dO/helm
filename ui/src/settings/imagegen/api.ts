// The image generation ops (host/crates/imagegen) that Settings → Image generation uses, and the
// composer's "Pictures" line reads.

import type { Api } from '../../api/client.ts';

/** One image model: a ComfyUI workflow with a name. The built-in Ming-Image has no workflow file. */
export interface ImageModel {
  id: string;
  name: string;
  /** The path of a ComfyUI API workflow; empty for the built-in model. */
  workflow: string;
  steps?: number;
}

export interface ImageGenSettings {
  enabled: boolean;
  baseUrl: string;
  /** Empty: the default folder. */
  outputFolder: string;
  /** Graphics memory a picture needs, in GB; 0 skips the check. */
  needGb: number;
  freeAfter: boolean;
  defaultModel: string;
  models: ImageModel[];
}

export interface ImageGenView {
  settings: ImageGenSettings;
  defaultOutputFolder: string;
}

/** What Test found: a failure is an answer, shown beside the button. */
export interface ImageGenTest {
  ok: boolean;
  message: string;
  version?: string;
  device?: string;
  freeGb?: number;
  totalGb?: number;
  missingNodes: string[];
}

export function imageGenOps(api: Api) {
  return {
    get: () => api<ImageGenView>('image_gen_get', {}),
    /** Save only the fields given; the host checks them as a chat's change would be checked. */
    save: (settings: Partial<ImageGenSettings>) => api<ImageGenView>('image_gen_save', { settings }),
    test: () => api<ImageGenTest>('image_gen_test', {}),
  };
}

/** The default image model's name, or null while image generation is off. */
export function picturesModelName(s: ImageGenSettings | null | undefined): string | null {
  if (!s?.enabled) return null;
  return s.models.find((m) => m.id === s.defaultModel)?.name ?? null;
}
