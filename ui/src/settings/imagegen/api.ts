// The image generation ops (host/crates/imagegen) that Settings → Image generation uses.

import type { Api } from '../../api/client.ts';

/** One image model: a ComfyUI workflow with a name. The built-in Ming-Image has no workflow file. */
export interface ImageModel {
  id: string;
  name: string;
  /** One line saying what the model is best for: the picker's subtitle. Every model needs one. */
  bestFor: string;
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
  /** The full path of ComfyUI's server program (a real .exe). Empty: Helm never starts ComfyUI and
   * only uses one that is already running. */
  program: string;
  /** The program's launch options, one line passed as given; empty for none. */
  args: string;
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
