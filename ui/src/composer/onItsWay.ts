// Sends the host has not answered yet, by chat. A send can take seconds (what was typed in Spanish is
// put into English first), and the reader may leave the chat and come back to it meanwhile: the
// composer that opens then finds its send here, so it does not offer the same words again as unsent.

export interface OnItsWay {
  text: string;
  attachments: readonly string[];
  /** Settles when the send has: true once the host has the message. */
  sent: Promise<boolean>;
}

const byChat = new Map<string, OnItsWay>();

export function onItsWay(chatId: string): OnItsWay | undefined {
  return byChat.get(chatId);
}

/** Note a send; call the answer with how it ended. */
export function beginOnItsWay(chatId: string, text: string, attachments: readonly string[]): (sent: boolean) => void {
  let settle: (sent: boolean) => void = () => undefined;
  const entry: OnItsWay = { text, attachments, sent: new Promise<boolean>((r) => (settle = r)) };
  byChat.set(chatId, entry);
  return (sent) => {
    if (byChat.get(chatId) === entry) byChat.delete(chatId);
    settle(sent);
  };
}
