// Record shapes the UI consumes, re-exported from the generated bindings
// (ui/src/api/generated/, ts-rs). The UI imports from here so the generated folder stays the one
// source of truth, plus the few names the UI adds on top.

import type { SendBehavior } from './generated/index.ts';

export type {
  AttentionKind,
  AskRow,
  AskedRecord,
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
  ImageModelInfo,
  ImageStatus,
  Interaction,
  LiveTool,
  LocalModelInfo,
  LocalServerKind,
  MessageDetails,
  MessageRole,
  MessageRow,
  MessageStatus,
  SentBy,
  ModelCatalogue,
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
  TelegramSent,
  ThreadState,
  TitleState,
  TranscriptPage,
  TriageRow,
  UnreadState,
} from './generated/index.ts';

/**
 * The default send behaviour, mirroring host/crates/chats send_behavior.rs. The host always
 * fills them in; the UI uses them only before the first thread state arrives.
 */
export const HOME_SEND_BEHAVIOR: SendBehavior = {
  mode: 'asap',
  showChoices: true,
  waitLimitSeconds: 30,
  toolStop: true,
};
