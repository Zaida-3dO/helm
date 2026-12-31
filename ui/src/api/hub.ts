// The hub line, its Telegram chat and its voice chat (host/crates/relay), for Settings → Hub.

import type { Api } from './client.ts';

/** `off`: not set up (no address or no token). */
export type LineState = 'off' | 'connecting' | 'online' | 'offline';

/** What Settings may see of the connection: whether each part is set, never a value. */
export interface HubConnection {
  hasAddress: boolean;
  hasFallback: boolean;
  hasToken: boolean;
  state: LineState;
  /** Who this PC is paired as, once it has paired with a code. */
  personName?: string | null;
  machineName?: string | null;
  /** Set when a saved connection exists but could not be read: the reason, in words. */
  configProblem?: string;
  /** Why the last attempt to reach the hub failed; absent while connected. */
  lineRefusal?: string;
}

/** What `launcher_get` and `launcher_set` answer about the small always-on launcher: the two
 * switches, whether its process runs, whether it registers at logon, and whether the hub could
 * wake this PC through it. `startAtSignIn` only has effect while `enabled` is on: it is the
 * launcher that opens Helm at sign-in. */
export interface LauncherState {
  enabled: boolean;
  startAtSignIn: boolean;
  running: boolean;
  registered: boolean;
  wakeReady: boolean;
}

/** What pairing with a code answered: who this PC now is on the hub. */
export interface HubPairResult {
  connection: HubConnection;
  personId: string;
  personName: string;
  machineId: string;
  machineName: string;
  memoryServer: string;
  profileId: string;
}

/** Each field absent keeps the stored value; an empty string clears it. */
export interface HubConnectionSave {
  lanUrl?: string;
  fallbackUrl?: string;
  token?: string;
}

/** The chat Telegram messages go to while its tag holds. */
export interface TelegramChat {
  id: string;
  title: string;
  startedAt: number;
  /** Tokens used since it became the Telegram chat (what the token limit counts). */
  tokensUsed: number;
}

export interface TelegramSettings {
  /** `null`: the next Telegram message starts a new chat. */
  chat: TelegramChat | null;
  maxAgeHours: number;
  maxTokens: number;
  /** While the user is away, a chat that newly needs them sends one line on Telegram. */
  awayAlerts: boolean;
  /** Permission prompts and plan approvals can be answered with Telegram buttons. */
  approvals: boolean;
  /** Waiting prompts can be answered from the hub's Remote page. */
  remoteAnswers: boolean;
  /** What chats and Helm send this person go through their Telegram chat first, which decides
   * for each item whether it reaches the phone now, waits for the digest or is dropped. Off:
   * straight to the phone. */
  gate: boolean;
  /** Only what a person asked for reaches this phone: no chat writes on its own, no away alerts. */
  askedOnly: boolean;
  /** Items the Telegram chat holds are gathered into a daily digest at `digestAt`. */
  digest: boolean;
  /** The local time of the daily digest, `HH:MM`. */
  digestAt: string;
  /** From `quietFrom` to `quietUntil` (local, `HH:MM`) only what is urgent or was asked for
   * reaches the phone; the rest comes in one message when they end. Needs `gate`. */
  quiet: boolean;
  quietFrom: string;
  quietUntil: string;
  /** The model a new Telegram chat starts with; `null`: the same as any other new chat. */
  model: string | null;
  /** The effort a new Telegram chat starts with; `null`: the same as any other new chat. */
  effort: string | null;
  /** The board new Telegram chats, groups included, are shown on; blank: the speaker chats' board. */
  boardId: string;
  /** Whether this PC takes this person's Telegram: always, never, or `null` while nobody has
   *  chosen (see `homeProfile` for what happens then). Saved back as it came. */
  takeTelegram: boolean | null;
  /** The home profile takes it by default; any other only while none of the person's PCs is on. */
  homeProfile: boolean;
}

/** One profile's Telegram account on the hub, as the link row shows it. */
export interface TelegramLink {
  linked: boolean;
  /** The bot's handle, e.g. `@myhelm` — set when linked and the hub knows the bot's name. */
  handle?: string | null;
}

/** What `relay_tg_link` answered: the one-tap address and when its code stops working. */
export interface TelegramLinkOffer {
  url: string;
  /** Epoch milliseconds; the code stops working then. */
  expiresAt: number;
}

/** What the attention watch wakes the voice chat for. */
export type VoiceWatch = 'off' | 'flags' | 'flags+done';

/** The chat the phone's voice screen talks to while its tag holds. */
export interface VoiceChat {
  id: string;
  title: string;
  startedAt: number;
  /** Tokens used since it became the voice chat (what the token limit counts). */
  tokensUsed: number;
}

export interface VoiceSettings {
  /** `null`: the next voice message starts a new chat. */
  chat: VoiceChat | null;
  /** The model a new voice chat starts with; blank: the same as any other new chat. */
  model: string;
  /** The effort a new voice chat starts with; blank: the same as any other new chat. */
  effort: string;
  /** A message arriving this long after the last one starts a new chat. */
  idleMinutes: number;
  maxAgeHours: number;
  maxTokens: number;
  watch: VoiceWatch;
  /** Whether this PC takes this profile's person's voice (default: on for the home profile). */
  takeVoice: boolean;
  /** The model a quick turn opens its chat with; blank: no quick lane — quick turns open like deep ones. */
  quickModel: string;
  /** The effort a quick turn opens its chat with; blank: the same as any other new chat. */
  quickEffort: string;
  /** The context size at which each lane's chat rolls over when the next turn arrives; 0 is off. */
  quickRollAt: number;
  deepRollAt: number;
}

/** One talk open on a room speaker: the chat its turns go to, and when the talk started. */
export interface SpeakerTalk {
  /** The hub's id for the talk; a new one starts a new chat. */
  session: string;
  chatId: string;
  title: string;
  startedAt: number;
  /** What the speaker called its room, when it named one. */
  room: string | null;
}

export interface SpeakerSettings {
  /** The talks open on this PC, oldest first. */
  talks: SpeakerTalk[];
  /** The model a new room-speaker chat starts with; blank: the same as any other new chat. */
  model: string;
  /** The effort a new room-speaker chat starts with; blank: the same as any other new chat. */
  effort: string;
  /** Whether this PC takes this profile's person's room speakers (default: on for the home profile). */
  takeSpeaker: boolean;
  /** How long a talk that just ended may be named to the next one; 0 never names it. */
  previousHours: number;
  /** Lean speaker chats: a short prompt of its own and a small tool set. */
  lean: boolean;
  /** The lean prompt in force; blank: the built-in speaker prompt (`leanPromptDefault`). */
  leanPrompt: string;
  /** The built-in lean prompt, for showing and resetting to it. */
  leanPromptDefault: string;
  /** What a lean chat may use: host-tool names and MCP server names or ids; resolved to the
   * defaults when nothing custom is saved. `memory_search` means the connected memory server. */
  leanTools: string[];
  /** The app's default lean tool set, for the chips. */
  leanToolsDefault: string[];
  /** Whether the saved list is a custom one. Only a custom list is stored: saving other speaker
   * settings must not pin the defaults, or later changes to them would never reach this person. */
  leanToolsCustom: boolean;
  /** The board new room-speaker and phone-voice chats are shown on, and Telegram's while it has
   * none of its own; blank: the app's own choice. */
  boardId: string;
  /** The model a quick turn opens its talk's chat with; blank: no quick lane — quick turns open like deep ones. */
  quickModel: string;
  /** The effort a quick turn opens its talk's chat with; blank: the same as any other new chat. */
  quickEffort: string;
  /** The context size at which each lane's chat rolls over when the next turn arrives; 0 is off. */
  quickRollAt: number;
  deepRollAt: number;
  /** Talks kept open past their close because something was still held in their chat. */
  kept: SpeakerKept[];
}

/** A speaker chat its talk ended with something left in it; it archives itself once nothing
 * holds it and it has been quiet for half an hour. */
export interface SpeakerKept {
  chatId: string;
  title: string;
  /** When the talk ended (epoch milliseconds). */
  closedAt: number;
}

/** One channel's prompt for one profile, as the host holds it. */
export interface ChannelPrompt {
  channel: 'speaker' | 'household' | 'voice' | 'telegram';
  label: string;
  /** What applies when nothing is saved. */
  default: string;
  /** What a new conversation is told now: the saved text, else the default. */
  text: string;
  /** Whether a saved replacement is in force. */
  custom: boolean;
}

export interface ChannelPrompts {
  channels: ChannelPrompt[];
  maxChars: number;
}

/** How the bot takes part in one Telegram group: only when addressed, reading everything and
 * speaking when it should, reading everything and recording what it should, or reading everything
 * and keeping it all for search. */
export type GroupMode = 'mention' | 'listen' | 'capture' | 'archive';

/** Where a group's log note lives: the file, the names its lines hold, and the scores they may
 * take. The owner sets it in the group's settings; the file is never created by Helm. */
export interface NoteLog {
  path: string;
  people: string[];
  scores: number[];
}

/** One Telegram group the profile's chat takes part in. */
export interface TelegramGroup {
  /** Telegram's id for the group: a negative whole number, as text. */
  groupId: string;
  name: string;
  mode: GroupMode;
  /** The private text that tells the group's chat how to behave there. */
  instructions: string;
  enabled: boolean;
  /** Whether a listen or capture group's chat may use the shared memories and the board (off by
   * default). A mention or archive group's chat never may, whatever this says. */
  memoryAndBoard: boolean;
  /** The log note a capture group keeps; absent or `null`: none. */
  noteLog?: NoteLog | null;
}

/** A group the hub forwarded a message from that is not set up here. */
export interface SeenGroup {
  groupId: string;
  title: string;
  /** Epoch milliseconds of its latest message. */
  lastAt: number;
}

/** The long-lived chat that answers one group. */
export interface GroupChat {
  groupId: string;
  chatId: string;
  title: string;
}

export interface GroupsView {
  groups: TelegramGroup[];
  seen: SeenGroup[];
  chats: GroupChat[];
}

/** The profile a channel op acts on; absent: the home profile (the host's own default). */
export interface ChannelScope {
  profileId?: string | null;
}

function scope(s: ChannelScope): { profileId?: string } {
  return s.profileId ? { profileId: s.profileId } : {};
}

export function hubOps(api: Api) {
  return {
    connection: () => api<HubConnection>('relay_connection_get', {}),
    /** Trade a one-time code for this PC's token; sets up the line and the memory server. */
    pair: (a: { address: string; fallback?: string; code: string }) => api<HubPairResult>('hub_pair', a),
    saveConnection: (a: HubConnectionSave) => api<HubConnection>('relay_connection_save', a),
    /** Restart the hub line now: reconnect at once instead of waiting out the retry pause. */
    reconnect: () => api<HubConnection>('relay_reconnect', {}),
    /** The always-on launcher that lets the hub start this PC's Helm when a message arrives. */
    launcher: () => api<LauncherState>('launcher_get', {}),
    /** Switch the launcher; the answer is the same state as `launcher_get`. */
    saveLauncher: (enabled: boolean) => api<LauncherState>('launcher_set', { enabled }),
    /** Switch opening Helm at sign-in; the answer is the same state as `launcher_get`. */
    saveLauncherSignIn: (startAtSignIn: boolean) =>
      api<LauncherState>('launcher_set', { startAtSignIn }),
    telegram: (s: ChannelScope = {}) => api<TelegramSettings>('relay_telegram_get', scope(s)),
    saveTelegram: (
      s: Pick<TelegramSettings, 'maxAgeHours' | 'maxTokens' | 'awayAlerts' | 'approvals' | 'remoteAnswers' | 'gate' | 'askedOnly' | 'digest' | 'digestAt' | 'quiet' | 'quietFrom' | 'quietUntil' | 'model' | 'effort' | 'boardId' | 'takeTelegram'> & ChannelScope,
    ) =>
      api<TelegramSettings>('relay_telegram_save', {
        maxAgeHours: s.maxAgeHours,
        maxTokens: s.maxTokens,
        awayAlerts: s.awayAlerts,
        approvals: s.approvals,
        remoteAnswers: s.remoteAnswers,
        gate: s.gate,
        askedOnly: s.askedOnly,
        digest: s.digest,
        digestAt: s.digestAt,
        quiet: s.quiet,
        quietFrom: s.quietFrom,
        quietUntil: s.quietUntil,
        model: s.model,
        effort: s.effort,
        boardId: s.boardId,
        takeTelegram: s.takeTelegram,
        ...scope(s),
      }),
    resetTelegram: (s: ChannelScope = {}) => api<TelegramSettings>('relay_telegram_reset', scope(s)),
    voice: (s: ChannelScope = {}) => api<VoiceSettings>('relay_voice_get', scope(s)),
    saveVoice: (s: Omit<VoiceSettings, 'chat'> & ChannelScope) =>
      api<VoiceSettings>('relay_voice_save', {
        model: s.model,
        effort: s.effort,
        idleMinutes: s.idleMinutes,
        maxAgeHours: s.maxAgeHours,
        maxTokens: s.maxTokens,
        watch: s.watch,
        takeVoice: s.takeVoice,
        quickModel: s.quickModel,
        quickEffort: s.quickEffort,
        quickRollAt: s.quickRollAt,
        deepRollAt: s.deepRollAt,
        ...scope(s),
      }),
    resetVoice: (s: ChannelScope = {}) => api<VoiceSettings>('relay_voice_reset', scope(s)),
    speaker: (s: ChannelScope = {}) => api<SpeakerSettings>('relay_speaker_get', scope(s)),
    /** `leanToolsEdited`: set only when this save is an edit of the lean tool chips. Any other
     * save omits the list entirely, so it never pins the built-in defaults into the file. */
    saveSpeaker: (s: SpeakerSettings & ChannelScope & { leanToolsEdited?: boolean }) =>
      api<SpeakerSettings>('relay_speaker_save', {
        model: s.model,
        effort: s.effort,
        takeSpeaker: s.takeSpeaker,
        previousHours: s.previousHours,
        lean: s.lean,
        leanPrompt: s.leanPrompt,
        ...(s.leanToolsEdited ? { leanTools: s.leanTools } : {}),
        boardId: s.boardId,
        quickModel: s.quickModel,
        quickEffort: s.quickEffort,
        quickRollAt: s.quickRollAt,
        deepRollAt: s.deepRollAt,
        ...scope(s),
      }),
    /** End every talk this PC holds: each of its chats is put away, and the next word on a speaker starts a new one. */
    resetSpeaker: (s: ChannelScope = {}) => api<SpeakerSettings & { ended: number }>('relay_speaker_reset', scope(s)),
    prompts: (s: ChannelScope = {}) => api<ChannelPrompts>('relay_prompts_get', scope(s)),
    /** Replace one channel's prompt; blank puts the default back. Applies to new conversations. */
    savePrompt: (s: ChannelScope & { channel: ChannelPrompt['channel']; text: string }) =>
      api<ChannelPrompts>('relay_prompts_save', { ...scope(s), channel: s.channel, text: s.text }),
    /** Ask the hub for a one-tap address that links this profile's person's Telegram account. */
    tgLink: (s: ChannelScope = {}) => api<TelegramLinkOffer>('relay_tg_link', scope(s)),
    /** Whether the profile's person already has a linked Telegram account, and the bot's handle. */
    tgStatus: (s: ChannelScope = {}) => api<TelegramLink>('relay_tg_status', scope(s)),
    /** Drop the profile's person's Telegram link from the hub. */
    tgUnlink: (s: ChannelScope = {}) => api<{ unlinked: number }>('relay_tg_unlink', scope(s)),
    /** The Telegram groups this profile's person has set up, the unlisted ones the hub has sent, and each group's chat. */
    groups: (s: ChannelScope = {}) => api<GroupsView>('relay_groups_get', scope(s)),
    /** Replace the whole list; a bad entry refuses everything. */
    saveGroups: (s: ChannelScope & { groups: TelegramGroup[] }) => api<GroupsView>('relay_groups_save', { ...scope(s), groups: s.groups }),
    /** Drop one group's chat tag, so the group's next message starts a new chat. */
    resetGroup: (s: ChannelScope & { groupId: string }) => api<GroupsView>('relay_groups_reset', { ...scope(s), groupId: s.groupId }),
    /** Ask the hub to send this profile's person's channel to this PC ("Use this PC"). */
    routePin: (s: ChannelScope & { channel: 'telegram' | 'voice' }) => api<{ pinned: boolean }>('relay_route_pin', { ...scope(s), channel: s.channel }),
  };
}
