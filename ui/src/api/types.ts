// Record shapes the UI consumes, re-exported from the generated bindings
// (ui/src/api/generated/, ts-rs). The UI imports from here so the generated folder stays the one
// source of truth, plus the few names the UI adds on top.

import type { ModelCatalogue as GeneratedCatalogue, SendBehavior } from './generated/index.ts';

export type {
  AttentionKind,
  AttentionRow,
  AttentionSummary,
  BackgroundTask,
  Capabilities,
  ChatEvent,
  ChatRecord,
  ChatState,
  ChatStatus,
  Completion,
  ContextKind,
  Interaction,
  LiveTool,
  LocalModelInfo,
  LocalServerKind,
  MessageDetails,
  MessageRole,
  MessageRow,
  MessageStatus,
  MutedKind,
  MutedRow,
  OffServer,
  RetryState,
  RunSummary as Run,
  SendAction,
  SendBehavior,
  SendMode,
  SendOrigin,
  SessionMark,
  SidebarState,
  ChatStack,
  StackFound,
  StackFindResult,
  StackSession,
  Submission,
  SubmissionActionKind as SubmissionAction,
  SubmissionState,
  ThreadState,
  TitleState,
  TranscriptPage,
  TriageRow,
  UnreadState,
} from './generated/index.ts';

/**
 * One image model in the catalogue, listed under Pictures in the model picker. `id` is
 * `image/<modelId>`: a chat on it is a picture chat. `status` is how ComfyUI stands for it:
 * running, not running but Helm starts it on use (`startable`), not running (`stopped`), or image
 * generation switched off (`off`).
 */
export interface ImageModelInfo {
  id: string;
  name: string;
  status: 'running' | 'startable' | 'stopped' | 'off';
}

/** The model catalogue, with the image models a chat can make pictures with. A PC on an older
 * version sends none, so readers treat a missing list as empty. */
export type ModelCatalogue = GeneratedCatalogue & { images: ImageModelInfo[] };

/**
 * The default send behaviour, mirroring host/crates/chats send_behavior.rs. The host always
 * fills them in; the UI uses them only before the first thread state arrives.
 */
export const HOME_SEND_BEHAVIOR: SendBehavior = {
  mode: 'asap',
  showChoices: true,
  waitLimitSeconds: 30,
  toolStop: true,
  longCommands: 'redirect',
};
