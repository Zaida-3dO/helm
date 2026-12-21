// Transcript slots: other areas add message actions, row footers and selection
// actions without editing the transcript. Registration is module-level and happens once, at
// import time of the registering module; the transcript reads the lists on render.
//
// - registerMessageAction: a button in a row's hover actions (Save for later, Explain
//   plainly).
// - registerRowMenuItem: an item in the menu a right-click on a message opens (Show original,
//   Translate again; nothing else adds one yet). The menu opens only when an item applies.
// - registerRowFooter: content drawn under a row (the turn change card after a completed turn).
// - registerRecapSection: a part of the recap card under a turn's final reply.
// - registerSelectionAction: a button in the selected-text toolbar (Side
//   chat and Quote; Save and Remind me).

import type { ComponentType, ReactNode } from 'react';
import type { MessageRow } from '../api/types.ts';
import type { IconProps } from '../ui/iconBase.ts';

/** What a slot sees of the transcript around a row. */
export interface SlotContext {
  /** The chat in the window: where a message the action sends goes. */
  chatId: string;
  /**
   * The session that owns the row. A chat that rolled over is one window over several sessions, and
   * everything the host keeps about a row (its pictures, its turn changes, a fork point, a saved
   * copy) belongs to the session that wrote it, so an action that addresses the row uses this id,
   * not `chatId`. The two are equal for a row of the session in the window.
   */
  sessionId: string;
  /** True for the newest assistant row of the chat. */
  isLatestAssistant: boolean;
  /** True while the chat runs a turn. */
  running: boolean;
  /** True while an interaction card (approval, question, plan) is open. */
  interactionOpen: boolean;
  /** True for a reply that has a recap card under it, which carries the turn's recap sections instead of the row footers. */
  hasRecap?: boolean;
  /** True for a chat that runs on another device. */
  remote?: boolean;
}

export interface MessageAction {
  id: string;
  /** The button's tooltip and accessible name; also its text when there is no icon. */
  label: string;
  /** A kit icon (ui/icons.tsx) drawn at 13 px in a 24 × 23 button. Without one the label shows. */
  icon?: ComponentType<IconProps>;
  /** Place in the row after Copy, lowest first; default 100. Fork 10, Save 20, Remind 30. */
  order?: number;
  appliesTo: (row: MessageRow) => boolean;
  /** Left out on a chat that runs on another device: what it does can only be done there. */
  localOnly?: boolean;
  run: (row: MessageRow, ctx: SlotContext) => void;
}

export interface RowMenuItem {
  id: string;
  label: string;
  /** Place in the menu, lowest first; default 100. */
  order?: number;
  appliesTo: (row: MessageRow, ctx: SlotContext) => boolean;
  run: (row: MessageRow, ctx: SlotContext) => void;
}

export interface RowFooter {
  id: string;
  appliesTo: (row: MessageRow, ctx: SlotContext) => boolean;
  render: (row: MessageRow, ctx: SlotContext) => ReactNode;
}

/** The selected text and where it came from. */
export interface Selection {
  chatId: string;
  text: string;
  /** The rows the selection touches, oldest first; the last is the anchor. */
  rowIds: number[];
}

/** A part of the recap card under a turn's final reply (the edited files, for one). */
export interface RecapSection {
  id: string;
  render: (row: MessageRow, ctx: SlotContext) => ReactNode;
}

export interface SelectionAction {
  id: string;
  label: string;
  appliesTo?: (sel: Selection) => boolean;
  run: (sel: Selection) => void;
}

const messageActions: MessageAction[] = [];
const rowMenuItems: RowMenuItem[] = [];
const rowFooters: RowFooter[] = [];
const selectionActions: SelectionAction[] = [];
const recapSections: RecapSection[] = [];

function upsert<T extends { id: string }>(list: T[], item: T): () => void {
  const i = list.findIndex((x) => x.id === item.id);
  if (i >= 0) list[i] = item;
  else list.push(item);
  return () => {
    const j = list.indexOf(item);
    if (j >= 0) list.splice(j, 1);
  };
}

/** Registering the same id again replaces the earlier one (hot reload). Returns an unregister. */
export function registerMessageAction(a: MessageAction): () => void {
  return upsert(messageActions, a);
}

export function registerRowMenuItem(i: RowMenuItem): () => void {
  return upsert(rowMenuItems, i);
}

export function registerRowFooter(f: RowFooter): () => void {
  return upsert(rowFooters, f);
}

export function registerRecapSection(s: RecapSection): () => void {
  return upsert(recapSections, s);
}

export function registerSelectionAction(a: SelectionAction): () => void {
  return upsert(selectionActions, a);
}

export function messageActionsFor(row: MessageRow, ctx?: Pick<SlotContext, 'remote'>): MessageAction[] {
  return messageActions.filter((a) => !(a.localOnly && ctx?.remote) && safe(() => a.appliesTo(row)));
}

export function rowMenuItemsFor(row: MessageRow, ctx: SlotContext): RowMenuItem[] {
  return rowMenuItems
    .filter((i) => safe(() => i.appliesTo(row, ctx)))
    .sort((a, b) => (a.order ?? 100) - (b.order ?? 100));
}

export function rowFootersFor(row: MessageRow, ctx: SlotContext): RowFooter[] {
  return rowFooters.filter((f) => safe(() => f.appliesTo(row, ctx)));
}

export function recapSectionsFor(): readonly RecapSection[] {
  return recapSections;
}

export function selectionActionsFor(sel: Selection): SelectionAction[] {
  return selectionActions.filter((a) => !a.appliesTo || safe(() => a.appliesTo!(sel)));
}

/** A slot that throws is left out rather than breaking the transcript. */
function safe(f: () => boolean): boolean {
  try {
    return f();
  } catch (e) {
    console.error('a transcript slot failed', e);
    return false;
  }
}
