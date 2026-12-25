import type { Json } from "../../protocol/types.ts";

// A chat whose local model cannot view pictures: a Read of a picture file would put an image in the
// next request, which the model's server refuses, and Claude Code retries that request again and
// again. The hook is registered only for such a chat, and the worker decides alone: no host call.

export const IMAGE_READ_HOOK_ID = "helm-image-read";
/** The picture files Claude Code's Read hands to the model as an image. */
export const IMAGE_EXTENSIONS = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

/** The PreToolUse registration for Read. */
export function imageReadHook(): Json {
  return { matcher: "Read", hookCallbackIds: [IMAGE_READ_HOOK_ID] };
}

/** The refusal for a Read of a picture file, naming the file; null lets any other Read through. */
export function imageReadRefusal(input: Json): string | null {
  const file = typeof input.file_path === "string" ? input.file_path.trim() : "";
  if (!file || !IMAGE_EXTENSIONS.some((e) => file.toLowerCase().endsWith(e))) return null;
  return `${file} is a picture, and the model this chat runs on cannot view pictures: reading it would put an image in a request its server refuses. Work from the file's path and name instead, or ask the person what it shows.`;
}
