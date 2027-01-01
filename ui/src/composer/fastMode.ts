// The composer's fast-mode bolt. Fast mode is Claude Code's launch switch: quicker replies on
// models that support it, at a higher token price. A chat can hold its own pick (the record's
// `fastMode`); without one it follows the new-chat default of the PC that runs it. The value
// reaches the chat's agent when its worker next starts, so a working chat keeps what it started
// with. A chat on a local or pay-as-you-go model has no fast mode at all: the control is not shown there.

import { isNotClaudeId } from '../state/localModel.ts';

/** The bolt belongs to Claude chats only: any other model ignores fast mode, so its chat hides
 *  the control entirely rather than showing a switch that does nothing. */
export function fastModeVisible(model: string | null | undefined): boolean {
  return !isNotClaudeId(model);
}

/** What the bolt shows pressed: the chat's own pick when it has one, else the PC's default.
 *  `null` — the default is not known yet — says "hold the bolt back" rather than guess. */
export function fastModeShown(own: boolean | null, defaultOn: boolean | null): boolean | null {
  return own ?? defaultOn;
}

/** The bolt's tooltip: what it does and what it costs. Whether it is on shows through the pressed state. */
export const FAST_MODE_TITLE = 'Fast mode: quicker responses, but cost more in usage';
