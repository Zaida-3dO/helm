// The new-chat page's state: one draft, held here and not on
// the host. Nothing is created until the first send, so leaving an untouched draft leaves nothing
// behind. Plain TypeScript, tested under node:test; `NewChatHost` connects it to the app.
//
// The draft is a stand-in chat record for the ordinary composer. Its ops (`draftOps`) keep the text,
// model, effort and pasted images here; the first send creates the real chat, moves the images
// onto it, sends, and opens it.

import { ApiError, type Api } from '../api/client.ts';
import type { ChatOps, SendExtras } from '../api/ops.ts';
import type { ProjectNode, SidebarRow } from '../api/projects.ts';
import type { ChatRecord, LocalModelInfo, SendAction, Submission } from '../api/types.ts';
import { previewPick, type SourceModels } from '../settings/localmodels/model.ts';
import { appendBlock, withItemContext } from '../tasks/context.ts';
import { deviceOps, type DevicesList, type RemoteProject } from '../devices/api.ts';
import { deviceState } from '../devices/state.ts';
import { discardUntouched } from './api.ts';
import { PLACEHOLDER } from '../composer/loginLink.ts';
import { loginOps } from '../settings/passwords/api.ts';
import { NO_DEFAULT_BOARD, type DefaultBoardState } from './boards.ts';
import { boardFor, folderProjectFor, isOpenBoard, needsFolder, pushRecent, readRecents, resolveFolder, samePath, type ResolvedFolder } from './places.ts';

export interface NewChatOptions {
  /** Start on this PC, where `projectId` is that PC's own; absent is the PC new chats start on. */
  device?: NewChatDevice;
  /** Preselect this board (a folder project stands for the one board whose folder it is). */
  projectId?: string;
  /** Start in this folder. */
  folder?: string;
  /** Text to add to the draft (after anything already typed); never sent by itself. */
  text?: string;
  /** The task-board item this chat is for: the chat is linked to it once its first message is sent. */
  itemId?: string;
  /** The item's title, kept with the link so the sidebar can name it. */
  itemTitle?: string;
}

export interface LocalImage {
  name: string;
  mime: string;
  /** Base64, as `attachment_put` takes it. */
  bytes: string;
}

/** A file, folder or chat the draft will refer to once its chat exists. */
export interface LocalRef {
  kind: 'path' | 'chat';
  target: string;
}

export interface Draft {
  /** A stand-in id for the composer; never sent to the host. */
  id: string;
  /** The board the chat will be shown on; null follows the folder (the board over it, else the
   *  default board). */
  projectId: string | null;
  /** The folder the user picked; null follows the project (folder resolution). */
  folder: string | null;
  text: string;
  revision: number;
  model: string | null;
  effort: string | null;
  /** The user picked the model or effort here. Until then both only show what the chat will open
   *  on, and the host makes the pick (the app's model list, else the new-chat default). */
  chosen?: boolean;
  images: Map<string, LocalImage>;
  /** References (files, folders, chats) added to the draft, by the id the composer holds them under. */
  refs: Map<string, LocalRef>;
  createdAt: number;
  /** The board item this chat is for (see `NewChatOptions.itemId`). */
  item?: { id: string; title?: string };
}

/** What the controller needs from the app. `NewChatHost` builds it from the shell. */
export interface NewChatEnv {
  api: Api;
  ops: ChatOps;
  /** The open chat, if any. */
  selected(): string | null;
  select(chatId: string | null): void;
  /** Calls back on every selection change; returns the unsubscribe. */
  onSelection(f: () => void): () => void;
  /** The open chat's folder and project, when the chat store knows the chat. */
  chatPlace(chatId: string): { cwd: string; projectId: string } | null;
  /** Hand a created chat to the chat store, so the chat view has it at once. */
  storeChat(chat: ChatRecord): void;
  /** A chat's title, when the chat store knows the chat; names a chat dropped into the draft. */
  chatTitle?(chatId: string): string | null;
  storage: Pick<Storage, 'getItem' | 'setItem'>;
  now(): number;
  uid(): string;
}

export const DRAFT_PREFIX = 'draft:';
export const LAST_PROJECT_KEY = 'helm.newchat.lastProject';
/** The typed text of the open draft, so it survives a restart (images and the place do not). */
export const DRAFT_TEXT_KEY = 'helm.newchat.draftText';
/** The project last used on another device (the device's uid is added). */
export const REMOTE_PROJECT_KEY = 'helm.newchat.remoteProject.';

/** Another device the new chat is aimed at. */
export interface NewChatDevice {
  uid: string;
  name: string;
}

/** The dialogs the new-chat area draws (New project, Add folder, Primary folder…). */
export type NewChatDialog =
  | { kind: 'new-project'; /** The title to start with. */ title?: string; /** Settings opens it without starting a chat after. */ noChat?: boolean }
  | { kind: 'add-project'; /** Open on the New folder tab with this name filled in. */ newName?: string; /** Start a chat in the folder once it is added. */ startChat?: boolean }
  | { kind: 'primary-folder'; projectId: string }
  /** New project on the device the page is aimed at; the dialog makes it there and picks it. */
  | { kind: 'device-project'; title?: string };

type Listener = () => void;
export type ReadyListener = (place: { projectId: string | null; folder: string | null }) => void;

export class NewChatController {
  private env: NewChatEnv | null = null;
  private pendingOpen: NewChatOptions | null = null;
  private readonly listeners = new Set<Listener>();
  private readonly ready = new Set<ReadyListener>();
  private offSelection: (() => void) | null = null;
  private lastSelected: string | null = null;
  private sending: Promise<{ submission: Submission; chat: ChatRecord }> | null = null;
  /**
   * A chat the first send created but could not send to, with the place it was made for and the
   * images already uploaded to it. The next try in the same place reuses it; any other outcome
   * asks the host to discard it, which it does only while the chat is still untouched.
   */
  private made: { chat: ChatRecord; key: string; uploads: Map<string, string>; linked?: boolean } | null = null;
  /** The same for a chat made on another device: the next try sends to it instead of making another. */
  private madeRemote: { chatId: string; key: string; uploads: Map<string, string>; moded?: boolean } | null = null;

  open = false;
  dialog: NewChatDialog | null = null;
  draft: Draft | null = null;
  projects: ProjectNode[] = [];
  /** The project list has made its first attempt, however it went. */
  projectsLoaded = false;
  /** The default board and the boards pickers leave out. */
  boards: DefaultBoardState = NO_DEFAULT_BOARD;
  /** Whether a task board is connected. Without one a new project cannot be made there, so
   *  "New project" adds a folder instead. */
  boardConnected = false;
  /** The folder of the chat that was open when the page opened (folder resolution step 4). */
  openChatFolder: string | null = null;
  /** The device the chat will run on, when it is not this PC. */
  device: NewChatDevice | null = null;
  private defaultDevice: NewChatDevice | null = null;
  /** The household's PCs, once the list is read: a project's device is looked up in it. */
  private pcs: DevicesList | null = null;
  /** The project the page was asked for; null for a folder, undefined to go by `board()`. */
  private asked: string | null | undefined;
  /** A project's device that turned out not to have it, as "uid project". */
  private lacking: string | null = null;
  /** The person (or whoever opened the page) named the PC, so the default no longer moves it. */
  private devicePicked = false;
  /** The project to start in on `device`, by the id shown here, until that PC's list is read. */
  private want: string | null = null;
  /** Start here instead when `device` does not have the project in `want`. */
  private orHere = false;
  /** That device's folder projects, as it last listed them. */
  deviceProjects: RemoteProject[] = [];
  /** The device's project the chat is made in. */
  remoteProjectId: string | null = null;
  private remoteModel: string | null = null;
  private remoteEffort: string | null = null;
  version = 0;

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => {
      this.listeners.delete(l);
    };
  };

  getVersion = (): number => this.version;

  private changed(): void {
    this.version++;
    for (const l of [...this.listeners]) l();
  }

  /** Connect to the app. An `open` made before this is applied now. */
  attach(env: NewChatEnv): () => void {
    this.env = env;
    this.lastSelected = env.selected();
    this.offSelection = env.onSelection(() => {
      const now = env.selected();
      if (now === this.lastSelected) return;
      this.lastSelected = now;
      // Opening any chat leaves the page (the chat the first send just made is left alone).
      if (now !== null && this.open) this.leave(now);
    });
    if (this.pendingOpen) {
      const o = this.pendingOpen;
      this.pendingOpen = null;
      this.show(o);
    }
    return () => {
      this.offSelection?.();
      this.offSelection = null;
      if (this.env === env) this.env = null;
    };
  }

  openDialog(d: NewChatDialog): void {
    this.dialog = d;
    this.changed();
  }

  closeDialog(): void {
    if (!this.dialog) return;
    this.dialog = null;
    this.changed();
  }

  setProjects(list: ProjectNode[]): void {
    this.projects = list;
    this.projectsLoaded = true;
    this.followProject();
    this.changed();
  }

  /** The list could not be read: the home gate falls back to the open-a-project page. */
  projectsSettled(): void {
    this.projectsLoaded = true;
    this.changed();
  }

  /**
   * The PC new chats start on when nothing says otherwise (null for this one). A page that is open
   * with nothing typed, and no PC picked, follows it.
   */
  setDefaultDevice(d: NewChatDevice | null): void {
    this.defaultDevice = d;
    if (!this.open || this.devicePicked || !this.untouched()) return;
    const own = this.projectChoice();
    if (own) this.follow(own.device);
    else this.aim(d);
  }

  /** The household's PCs changed: a page nobody has touched goes where its project says. */
  setDevices(list: DevicesList | null): void {
    this.pcs = list;
    this.followProject();
    this.changed();
  }

  /**
   * Where the project's own default device puts a new chat: that PC, or this one (`device` null)
   * with a `note` when that PC cannot take it. Null when the project names none.
   */
  private projectChoice(): { device: NewChatDevice | null; note: string | null } | null {
    const id = this.asked === undefined ? this.board() : this.asked;
    const find = (x: string | null) => this.projects.find((p) => p.id === x);
    const uid = id ? (find(id)?.defaultDevice ?? find(boardFor(id, this.projects))?.defaultDevice) : null;
    if (!uid || !this.pcs) return null;
    if (uid === this.pcs.self) return { device: null, note: null };
    const pc = this.pcs.devices.find((d) => d.uid === uid);
    const here = (why: string) => ({ device: null, note: `${why}, so this chat starts on this PC.` });
    if (!pc) return here('This project’s device has left the household');
    if (deviceState(pc) !== 'live') return here(`${pc.name}, this project’s device, ${pc.online && !pc.run ? 'does not run chats for other PCs' : 'cannot be reached'}`);
    if (this.lacking === `${uid} ${id}`) return here(`${pc.name}, this project’s device, does not have this project`);
    return { device: { uid: pc.uid, name: pc.name }, note: null };
  }

  /** What to tell the person when the project's device could not be used. */
  deviceNote(): string | null {
    return this.device || this.devicePicked ? null : (this.projectChoice()?.note ?? null);
  }

  /** Aim at a project's device (or back here), wanting the same project over there. */
  private follow(d: NewChatDevice | null): void {
    this.orHere = true;
    this.aim(d);
    if (d && this.asked) this.want = boardFor(this.asked, this.projects) ?? this.asked;
  }

  private followProject(): void {
    if (!this.open || this.devicePicked || !this.untouched()) return;
    const own = this.projectChoice();
    if (own) this.follow(own.device);
  }

  /** The person picked a project on this PC: its default device comes with it. */
  pickProject(id: string): void {
    const before = this.projectChoice();
    this.asked = id;
    this.move(id);
    if (this.devicePicked) return;
    const own = this.projectChoice();
    if (!own && !before) return;
    this.follow(own ? own.device : this.defaultDevice);
    this.changed();
  }

  /** The person picked the PC the chat will run on; the project stays when that PC has it. */
  pickDevice(d: NewChatDevice | null): void {
    this.devicePicked = true;
    this.orHere = false;
    this.aim(d);
  }

  /** Aim the page at a PC. The model and effort chosen for one mean nothing on another. */
  private aim(d: NewChatDevice | null): void {
    if ((this.device?.uid ?? null) === (d?.uid ?? null)) {
      if (this.device && d && this.device.name !== d.name) {
        this.device = d;
        this.changed();
      }
      return;
    }
    const shown = this.shownProject();
    this.device = d;
    this.deviceProjects = [];
    this.remoteProjectId = null;
    this.remoteModel = null;
    this.remoteEffort = null;
    this.madeRemote = null;
    this.want = d ? shown : null;
    if (!d && shown && isOpenBoard(this.projects.find((p) => p.id === shown))) this.move(shown, null, false);
    this.changed();
  }

  /** The project the chat will be in, by the id this PC's lists show it under. */
  private shownProject(): string | null {
    if (!this.device) return this.board();
    const p = this.deviceProjects.find((x) => x.id === this.remoteProjectId);
    return p ? (p.shownId ?? p.id) : this.want;
  }

  /** The device's projects: its boards first (that is where its chats are shown), then its folders,
   *  each by name; keeps the choice while it is still listed. */
  setDeviceProjects(list: RemoteProject[]): void {
    const dev = this.device;
    if (!dev) return;
    const byName = (a: RemoteProject, b: RemoteProject) => a.name.localeCompare(b.name);
    this.deviceProjects = [...list.filter((p) => p.kind === 'board').sort(byName), ...list.filter((p) => p.kind === 'folder').sort(byName)];
    if (!this.deviceProjects.some((p) => p.id === this.remoteProjectId)) {
      const wanted = this.deviceProjects.find((p) => p.shownId === this.want || p.id === this.want);
      // A project asked for by name decides: one the usual PC does not have starts here.
      if (!wanted && this.orHere && this.want !== null) return this.startHere(dev.uid, this.want);
      let last: string | null = null;
      try {
        last = this.env?.storage.getItem(REMOTE_PROJECT_KEY + dev.uid) ?? null;
      } catch {
        // Storage off: the first project is used.
      }
      this.remoteProjectId = (wanted ?? this.deviceProjects.find((p) => p.id === last) ?? this.deviceProjects[0])?.id ?? null;
    }
    this.changed();
  }

  /** `uid` does not have the project asked for: start in it on this PC. */
  private startHere(uid: string, wanted: string): void {
    const id = this.asked === undefined ? this.board() : this.asked;
    this.lacking = `${uid} ${id ?? wanted}`;
    this.aim(null);
    const here = boardFor(wanted, this.projects) ?? wanted;
    if (this.projects.some((p) => p.id === here)) this.move(here);
  }

  pickRemoteProject(id: string): void {
    this.remoteProjectId = id;
    this.changed();
  }

  /** The folder the chat will run in on the other PC; null when its board has none there yet. */
  remoteFolder(): string | null {
    const p = this.deviceProjects.find((x) => x.id === this.remoteProjectId);
    const folder = p?.kind === 'board' ? this.deviceProjects.find((x) => x.id === p.folderId) : p;
    return folder?.path || null;
  }

  setBoards(s: DefaultBoardState): void {
    this.boards = s;
    this.changed();
  }

  setBoardConnected(on: boolean): void {
    if (this.boardConnected === on) return;
    this.boardConnected = on;
    this.changed();
  }

  /** "New project" (Ctrl+O, the empty state, the picker's row, Settings): the New project form when
   *  a task board is connected; without one, the Add folder dialog, which then starts a chat in the
   *  new folder (unless `noChat`). */
  newProject(opts: { title?: string; noChat?: boolean } = {}): void {
    const title = opts.title?.trim() || undefined;
    // Aimed at another device the project is made there, whatever this PC's task board says.
    if (this.device) {
      this.openDialog({ kind: 'device-project', ...(title ? { title } : {}) });
      return;
    }
    if (this.boardConnected) {
      this.openDialog({ kind: 'new-project', ...(title ? { title } : {}), ...(opts.noChat ? { noChat: true } : {}) });
    } else {
      this.openDialog({ kind: 'add-project', ...(title ? { newName: title } : {}), ...(opts.noChat ? {} : { startChat: true }) });
    }
  }

  /** The `chat.new` command (Ctrl+N), the sidebar's New chat and a project's "+". */
  show(opts: NewChatOptions = {}): void {
    const env = this.env;
    if (!env) {
      this.pendingOpen = opts;
      return;
    }
    const from = env.selected();
    const place = from ? env.chatPlace(from) : null;
    if (from) this.openChatFolder = place?.cwd ?? this.openChatFolder;
    const explicit = opts.projectId !== undefined || opts.folder !== undefined;
    // The chat the user came from: its board, as far as the project list can tell (its folder's
    // board), then the board it is really shown on once the host answers.
    const fromBoard = place ? boardFor(place.projectId, this.projects) : null;
    let follow = false;
    if (!this.draft) {
      this.draft = this.newDraft(env, explicit ? null : place ? fromBoard : this.lastProject(env));
      follow = !explicit && !!place;
    } else if (!explicit && place && this.untouched()) {
      // An untouched draft is reused, and follows the chat the user came from.
      this.draft.projectId = fromBoard;
      this.draft.folder = null;
      follow = true;
    }
    if (follow && from) this.followBoardOf(env, from, this.draft);
    // Which PC: the one named, else this one for a folder (it is a folder here), else the usual one
    // unless a PC was picked for a draft that still waits.
    // A project that names a device goes before the usual PC.
    const usual = opts.folder === undefined ? this.defaultDevice : null;
    if (opts.device || explicit || this.untouched()) {
      this.devicePicked = !!opts.device;
      this.asked = opts.projectId ?? (opts.folder !== undefined ? null : undefined);
      this.lacking = null;
      const own = opts.device ? null : this.projectChoice();
      this.orHere = !opts.device && (opts.projectId !== undefined || !!own?.device);
      this.aim(opts.device ?? (own ? own.device : usual));
    }
    if (explicit && this.device) {
      this.remoteProjectId = null;
      this.want = (opts.device ? null : boardFor(opts.projectId, this.projects)) ?? opts.projectId ?? null;
      if (this.deviceProjects.length > 0) this.setDeviceProjects(this.deviceProjects);
    } else if (explicit) this.move(opts.projectId !== undefined ? (boardFor(opts.projectId, this.projects) ?? opts.projectId) : this.projectForFolder(opts.folder), opts.folder ?? null, false);
    if (opts.itemId) {
      const title = opts.itemTitle ?? (this.draft.item?.id === opts.itemId ? this.draft.item.title : undefined);
      this.draft.item = { id: opts.itemId, ...(title ? { title } : {}) };
    }
    // Task details go in once: a draft that already holds the item's id is left as it is.
    if (opts.text && this.draft) {
      const next = opts.itemId ? withItemContext(this.draft.text, opts.itemId, opts.text) : appendBlock(this.draft.text, opts.text);
      if (next !== this.draft.text) {
        this.draft.text = next;
        this.draft.revision += 1;
        try {
          env.storage.setItem(DRAFT_TEXT_KEY, next);
        } catch {
          // Storage full or off: the draft still lives in memory.
        }
      }
    }
    this.open = true;
    this.lastSelected = null;
    if (from) env.select(null);
    this.changed();
    this.announce();
  }

  /**
   * Close the page. An untouched draft is discarded; a typed one waits for the next New chat. Pasted
   * images go either way (the composer forgets them when it closes), and so does a chat made by a
   * refused first send, if it is still empty.
   */
  leave(opening: string | null = null): void {
    if (!this.open) return;
    this.open = false;
    this.draft?.images.clear();
    this.draft?.refs.clear();
    if (this.made && this.made.chat.id === opening) this.made = null;
    this.dropMade();
    this.madeRemote = null;
    if (this.untouched()) this.draft = null;
    this.changed();
  }

  /** Nothing typed and nothing pasted (a model or effort change alone does not count). */
  untouched(): boolean {
    const d = this.draft;
    return !d || (d.text.trim() === '' && d.images.size === 0 && d.refs.size === 0);
  }

  /** Forget the chat a refused send made, asking the host to discard it if it is still untouched. */
  private dropMade(): void {
    const m = this.made;
    // A send still running owns the chat it made; it clears or keeps it when it settles.
    if (!m || this.sending) return;
    this.made = null;
    if (!this.env) return;
    // Its login links wait for the next chat the page makes.
    if (m.linked) void this.moveLinks(this.env, m.chat.id, this.draft?.id ?? DRAFT_PREFIX);
    void discardUntouched(this.env.api, m.chat.id).catch(() => undefined);
  }

  /** A link pasted on the page is kept under the draft: hand it to the chat made from it. */
  private async moveLinks(env: NewChatEnv, from: string, to: string): Promise<void> {
    // A card that could not be moved still works; only the chat goes untold.
    await loginOps(env.api).moveLinks(from, to).catch(() => undefined);
  }

  /** Where the draft would be created: the board and the resolved folder. */
  private placeKey(): string {
    return JSON.stringify([this.board(), this.place().folder]);
  }

  /**
   * Change the draft's board; the folder follows the new board unless `folder` is given. A board
   * with no folder yet asks for one first (the Primary folder dialog).
   */
  move(projectId: string | null, folder: string | null = null, notify = true): void {
    if (!this.draft) return;
    this.draft.projectId = projectId;
    this.draft.folder = folder;
    if (this.made && this.made.key !== this.placeKey()) this.dropMade();
    const p = this.projects.find((x) => x.id === projectId);
    if (p && !folder && needsFolder(p, this.projects)) this.dialog = { kind: 'primary-folder', projectId: p.id };
    if (notify) {
      this.changed();
      this.announce();
    }
  }

  /**
   * The board the chat will be shown on: the one chosen, else the one board over the folder it will
   * run in, else the default board. Null only when there is no board at all (the host then keeps the
   * chat under its folder).
   */
  board(): string | null {
    const chosen = this.draft?.projectId ?? null;
    if (chosen) return boardFor(chosen, this.projects) ?? this.boards.boardId;
    const folder = this.place().folder;
    const over = folder ? this.projects.find((p) => p.kind === 'folder' && !p.archived && !!p.path && samePath(p.path, folder)) : undefined;
    // With "ask each time" there is no default to fall back on: the user picks.
    return (over ? boardFor(over.id, this.projects) : null) ?? (this.boards.ask ? null : this.boards.boardId);
  }

  /** Ask the host which board the chat the user came from is shown on, and follow it while the user
   *  has not picked another. */
  private followBoardOf(env: NewChatEnv, chatId: string, d: Draft): void {
    const before = d.projectId;
    const remoteBefore = this.remoteProjectId;
    void env
      .api<SidebarRow[] | null>('sidebar_rows', { chatIds: [chatId] })
      .then((rows) => {
        const group = rows?.find((r) => r.chatId === chatId)?.groupProjectId;
        if (!group || group === before || this.draft !== d || d.projectId !== before || d.folder !== null) return;
        if (!isOpenBoard(this.projects.find((p) => p.id === group))) return;
        d.projectId = group;
        if (this.made && this.made.key !== this.placeKey()) this.dropMade();
        if (this.device && (remoteBefore === null || this.remoteProjectId === remoteBefore)) {
          this.want = group;
          this.remoteProjectId = null;
          if (this.deviceProjects.length > 0) this.setDeviceProjects(this.deviceProjects);
        }
        this.followProject();
        this.changed();
        this.announce();
      })
      .catch(() => undefined);
  }

  setFolder(folder: string): void {
    if (!this.draft) return;
    this.draft.folder = folder;
    if (this.made && this.made.key !== this.placeKey()) this.dropMade();
    this.changed();
    this.announce();
  }

  place(): ResolvedFolder {
    return resolveFolder(this.draft?.projectId ?? null, this.draft?.folder ?? null, this.projects, this.openChatFolder);
  }

  /** The stand-in record the composer renders. */
  record(): ChatRecord | null {
    const d = this.draft;
    if (!d) return null;
    const folder = this.place().folder ?? '';
    return {
      id: d.id,
      projectId: d.projectId ?? '',
      cwd: folder,
      title: 'New chat',
      status: 'idle',
      stackId: null,
      prevSessionId: null,
      nextSessionId: null,
      fastMode: null,
      error: null,
      harness: 'claude',
      model: this.device ? this.remoteModel : d.model,
      effort: this.device ? this.remoteEffort : d.effort,
      draft: d.text,
      draftRevision: d.revision,
      createdAt: d.createdAt,
      updatedAt: d.createdAt,
      revision: this.version,
      pinned: false,
      archived: false,
      parentChatId: null,
      sideSourceId: null,
      titleState: 'fallback',
      unread: { markToken: null, completionId: null },
      muted: false,
      lastActivityAt: d.createdAt,
      stalled: false,
      localAhead: null,
      state: null,
      started: false,
      queueReason: null,
      profileId: '',
      hostDeviceId: this.device?.uid ?? '',
      sharedWith: [],
      listHidden: false,
    };
  }

  // ---- What the composer's ops do on a draft -------------------------------------------------

  saveText(text: string, revision: number): void {
    const d = this.draft;
    if (!d || revision <= d.revision) return;
    const wasUntouched = this.untouched();
    d.text = text;
    d.revision = revision;
    try {
      this.env?.storage.setItem(DRAFT_TEXT_KEY, text);
    } catch {
      // Storage full or off: the draft still lives in memory.
    }
    // Re-render only when the page's "untouched" state flips (nothing on screen shows the text).
    if (wasUntouched !== this.untouched()) this.changed();
  }

  setModel(model?: string, effort?: string): ChatRecord {
    const d = this.draft;
    if (d) {
      // On another device the choice is made from that device's list and kept apart from this PC's.
      if (this.device) {
        if (model !== undefined) this.remoteModel = model;
        if (effort !== undefined) this.remoteEffort = effort;
      } else {
        if (model !== undefined) d.model = model;
        if (effort !== undefined) d.effort = effort;
        if (model !== undefined || effort !== undefined) d.chosen = true;
      }
      this.changed();
    }
    const r = this.record();
    if (!r) throw new ApiError('not_found', 'The new chat was closed.');
    return r;
  }

  addImage(img: LocalImage): string {
    const d = this.draft;
    if (!d) throw new ApiError('not_found', 'The new chat was closed.');
    const id = `${DRAFT_PREFIX}img:${this.env?.uid() ?? String(d.images.size)}`;
    d.images.set(id, img);
    return id;
  }

  /**
   * Refer to a file, folder or chat from the draft. There is no chat yet to hold the reference, so
   * it is kept here and attached to the chat the first send creates. What the chip shows is read
   * the same way the host will read it: a chat by its title, a path by its last part and whether it
   * is a folder.
   */
  async addRef(kind: 'path' | 'chat', target: string): Promise<{ attachmentId: string; kind: 'file' | 'folder' | 'chat'; name: string }> {
    const d = this.draft;
    const env = this.env;
    if (!d || !env) throw new ApiError('not_found', 'The new chat was closed.');
    let shown: 'file' | 'folder' | 'chat' = 'chat';
    let name = env.chatTitle?.(target) ?? 'Chat';
    if (kind === 'path') {
      if (!/^(?:[A-Za-z]:[\\/]|[\\/])/.test(target)) throw new ApiError('bad_args', 'Only an absolute path can be attached.');
      const found = await env.api<{ kind?: string } | null>('path_resolve', { path: target }).catch(() => null);
      shown = found?.kind === 'dir' ? 'folder' : 'file';
      name = target.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || target;
    }
    for (const [id, r] of d.refs) if (r.kind === kind && r.target === target) return { attachmentId: id, kind: shown, name };
    const id = `${DRAFT_PREFIX}ref:${env.uid()}`;
    d.refs.set(id, { kind, target });
    return { attachmentId: id, kind: shown, name };
  }

  /** The composer took an attachment out of the draft. */
  dropAttachment(id: string): void {
    this.draft?.images.delete(id);
    this.draft?.refs.delete(id);
  }

  /**
   * The first send: create the chat in the chosen folder and project, move the pasted images onto
   * it, send, then open it. A second press while this runs gets the same promise. When the send is
   * refused after the chat was made, the next try sends to that chat rather than making another.
   */
  firstSend(submissionId: string, text: string, action: SendAction, extras: SendExtras = {}): Promise<{ submission: Submission; chat: ChatRecord }> {
    if (this.sending) return this.sending;
    const run = this.doFirstSend(submissionId, text, action, extras);
    this.sending = run;
    const clear = () => {
      if (this.sending === run) this.sending = null;
    };
    run.then(clear, () => {
      clear();
      // Refused after the page was left: nothing else will ever come back for the chat it made.
      if (!this.open) this.dropMade();
    });
    return run;
  }

  private async doFirstSend(submissionId: string, text: string, action: SendAction, extras: SendExtras): Promise<{ submission: Submission; chat: ChatRecord }> {
    const env = this.env;
    const d = this.draft;
    if (!env || !d) throw new ApiError('not_found', 'The new chat was closed.');
    if (this.device) return this.doFirstSendRemote(env, this.device, submissionId, text, action, extras);
    const { folder } = this.place();
    if (!folder) throw new ApiError('needs_folder', 'Choose a folder for this chat first.');
    if (this.boards.ask && !this.board()) throw new ApiError('needs_board', 'Choose a project for this chat first.');
    const key = this.placeKey();
    if (this.made && this.made.key !== key) this.dropMade();
    let made = this.made;
    if (!made) {
      // The exact folder project when the chosen one is a folder project over this folder
      // (several projects may share a folder); otherwise the host finds or makes the folder's own.
      // The board goes with it, and the host shows the chat there.
      const projectId = folderProjectFor(d.projectId, folder, this.projects);
      const boardId = this.board();
      const chat = await env.api<ChatRecord>('chat_create', {
        cwd: folder,
        ...(projectId ? { projectId } : {}),
        ...(boardId ? { boardId } : {}),
        // A model or effort the user picked is sent as chosen. Otherwise the host picks, from the
        // app's own model list (the first loaded on the graphics card, else the first usable),
        // else the new-chat default: what the chip showed was only a preview of that.
        ...(d.chosen && d.model ? { model: d.model } : {}),
        ...(d.chosen && d.effort ? { effort: d.effort } : {}),
        // The user starts this chat: it begins in the permission mode they last picked.
        startInLastMode: true,
      });
      made = { chat, key, uploads: new Map() };
      this.made = made;
      env.storeChat(chat);
    }
    const chat = made.chat;
    if (text.includes(PLACEHOLDER)) {
      made.linked = true;
      await this.moveLinks(env, DRAFT_PREFIX, chat.id);
    }
    const ids: string[] = [];
    for (const id of extras.attachments ?? []) {
      const ref = d.refs.get(id);
      if (ref) {
        // Attached once per made chat, like the images.
        let held = made.uploads.get(id);
        if (!held) {
          held = (await env.ops.attachRef(chat.id, ref.kind, ref.target)).attachmentId;
          made.uploads.set(id, held);
        }
        ids.push(held);
        continue;
      }
      const img = d.images.get(id);
      if (!img) {
        ids.push(id);
        continue;
      }
      // Uploaded once per made chat: a retry after a refused send sends the same images again.
      let up = made.uploads.get(id);
      if (!up) {
        up = (await env.ops.attach(chat.id, img.name, img.mime, img.bytes)).attachmentId;
        made.uploads.set(id, up);
      }
      ids.push(up);
    }
    const result = await env.ops.send(chat.id, submissionId, text, action, 0, { ...extras, attachments: ids });
    const shownOn = this.board();
    if (shownOn) env.storage.setItem(LAST_PROJECT_KEY, shownOn);
    pushRecent(env.storage, folder);
    // A chat made for a board item is linked to it here, in Helm only. A failure here is not the
    // send's failure: the chat exists and was sent.
    if (d.item) await env.api('item_link_add', { itemId: d.item.id, chatId: chat.id, ...(d.item.title ? { title: d.item.title } : {}) }).catch(() => undefined);
    this.draft = null;
    this.made = null;
    const here = this.open;
    this.open = false;
    try {
      env.storage.setItem(DRAFT_TEXT_KEY, '');
    } catch {
      // As above.
    }
    // Left while it was being sent: the reader stays where they went.
    if (here) {
      this.lastSelected = chat.id;
      env.select(chat.id);
    }
    this.changed();
    return result;
  }

  /** Stage the draft's pictures and files for a chat made on another device, once per made chat. */
  private async uploadRemote(env: NewChatEnv, made: { chatId: string; uploads: Map<string, string> }, ids: readonly string[]): Promise<string[]> {
    const out: string[] = [];
    for (const id of ids) {
      let up = made.uploads.get(id);
      const img = this.draft?.images.get(id);
      const ref = this.draft?.refs.get(id);
      if (!up && (img || ref)) {
        const a = img
          ? { kind: 'image' as const, name: img.name, mime: img.mime, data: img.bytes }
          : { kind: 'file' as const, name: ref!.target.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || ref!.target, path: ref!.target };
        up = (await deviceOps(env.api).attach({ chatId: made.chatId, ...a })).attachmentId;
        made.uploads.set(id, up);
      }
      if (up) out.push(up);
    }
    return out;
  }

  /**
   * The first send aimed at another device: it makes the chat there, then sends. When the send is
   * refused after the chat was made, the next try sends to that chat.
   */
  private async doFirstSendRemote(env: NewChatEnv, dev: NewChatDevice, submissionId: string, text: string, action: SendAction, extras: SendExtras): Promise<{ submission: Submission; chat: ChatRecord }> {
    const projectId = this.remoteProjectId;
    if (!projectId) throw new ApiError('needs_folder', `Choose a project on ${dev.name} first.`);
    const key = `${dev.uid}:${projectId}`;
    if (this.madeRemote && this.madeRemote.key !== key) this.madeRemote = null;
    let made = this.madeRemote;
    if (!made) {
      const r = await deviceOps(env.api).createChat({
        deviceUid: dev.uid,
        projectId,
        ...(this.remoteModel ? { model: this.remoteModel } : {}),
        ...(this.remoteEffort ? { effort: this.remoteEffort } : {}),
      });
      made = { chatId: r.chatId, key, uploads: new Map() };
      this.madeRemote = made;
    }
    // A chat starts in the permission mode last picked on this PC, wherever it runs. Set before
    // the first send; when it cannot be set the send waits for the next try.
    if (!made.moded) {
      const picked = await env.api<{ permissionMode?: string | null } | null>('runtime_settings_get', {}).catch(() => null);
      if (picked?.permissionMode) await env.api('chat_set_permission_mode', { chatId: made.chatId, mode: picked.permissionMode });
      made.moded = true;
    }
    if (text.includes(PLACEHOLDER)) await this.moveLinks(env, DRAFT_PREFIX, made.chatId);
    const attachments = await this.uploadRemote(env, made, extras.attachments ?? []);
    const result = await env.ops.send(made.chatId, submissionId, text, action, 0, { ...extras, attachments });
    try {
      env.storage.setItem(REMOTE_PROJECT_KEY + dev.uid, projectId);
    } catch {
      // As above.
    }
    // Linked on the PC that runs the chat, as a chat made here is.
    const item = this.draft?.item;
    if (item) await env.api('item_link_add', { itemId: item.id, chatId: made.chatId, ...(item.title ? { title: item.title } : {}) }).catch(() => undefined);
    this.draft = null;
    this.madeRemote = null;
    const here = this.open;
    this.open = false;
    try {
      env.storage.setItem(DRAFT_TEXT_KEY, '');
    } catch {
      // As above.
    }
    if (here) {
      this.lastSelected = made.chatId;
      env.select(made.chatId);
    }
    this.changed();
    return result;
  }

  // ---- The page's prewarm hook (for a later speed-up) ---------------------------------------

  /** Called with the page's project and folder whenever it opens or they change. */
  onReady(f: ReadyListener): () => void {
    this.ready.add(f);
    return () => {
      this.ready.delete(f);
    };
  }

  private announce(): void {
    if (!this.open) return;
    const place = { projectId: this.draft?.projectId ?? null, folder: this.place().folder };
    for (const f of [...this.ready]) {
      try {
        f(place);
      } catch {
        // A listener's failure never stops the page.
      }
    }
  }

  recents(): string[] {
    return this.env ? readRecents(this.env.storage) : [];
  }

  // ---- helpers -----------------------------------------------------------------------------------

  private newDraft(env: NewChatEnv, projectId: string | null): Draft {
    const d = this.makeDraft(env, projectId);
    // The chat opens on the app's model list (Settings > Local models) when it has one, else on
    // Settings > Runtime's default model, so the chip reads the same, as far as the last check of
    // the servers knows. A list or catalogue that cannot be read leaves the default.
    void Promise.all([
      env.api<{ model?: string | null } | null>('runtime_settings_get', {}),
      env.api<{ sourceModels?: Partial<SourceModels> } | null>('local_models_state', {}).catch(() => null),
      env.api<{ local?: LocalModelInfo[] } | null>('model_catalogue', { harness: 'claude' }).catch(() => null),
    ])
      .then(([r, lists, cat]) => {
        if (this.draft !== d || d.model !== null || d.chosen) return;
        const pick = previewPick(lists?.sourceModels?.app ?? [], cat?.local ?? []);
        const model = pick?.model ?? r?.model ?? null;
        if (!model) return;
        d.model = model;
        if (pick?.effort) d.effort = pick.effort;
        this.changed();
      })
      .catch(() => undefined);
    return d;
  }

  private makeDraft(env: NewChatEnv, projectId: string | null): Draft {
    return { id: `${DRAFT_PREFIX}${env.uid()}`, projectId, folder: null, text: this.savedText(env), revision: 0, model: null, effort: null, images: new Map(), refs: new Map(), createdAt: env.now() };
  }

  private savedText(env: NewChatEnv): string {
    try {
      return env.storage.getItem(DRAFT_TEXT_KEY) ?? '';
    } catch {
      return '';
    }
  }

  private lastProject(env: NewChatEnv): string | null {
    // "Ask each time" starts every new chat with nothing chosen.
    if (this.boards.ask) return null;
    const id = env.storage.getItem(LAST_PROJECT_KEY);
    return id && isOpenBoard(this.projects.find((p) => p.id === id)) ? id : null;
  }

  /** The board over `folder`: the one board whose folder it is, if there is exactly one. */
  private projectForFolder(folder: string | undefined): string | null {
    if (!folder) return null;
    for (const p of this.projects) {
      if (folderProjectFor(p.id, folder, this.projects) === null) continue;
      const b = boardFor(p.id, this.projects);
      if (b) return b;
    }
    return null;
  }

}

/** The app's one controller. */
export const newChat = new NewChatController();

/**
 * The composer's ops for a draft: the text, model, effort and images stay in the controller, and
 * the first send creates the chat. Everything else goes to the real ops.
 */
export function draftOps(real: ChatOps, ctl: NewChatController): ChatOps {
  return {
    ...real,
    saveDraft: async (_id: string, text: string, revision: number) => {
      ctl.saveText(text, revision);
      return { revision };
    },
    setModel: async (_id: string, model?: string, effort?: string) => ctl.setModel(model, effort),
    attach: async (_id: string, name: string, mime: string, bytes: string) => ({ attachmentId: ctl.addImage({ name, mime, bytes }) }),
    attachRef: (_id: string, kind: 'path' | 'chat', target: string) => ctl.addRef(kind, target),
    discardAttachment: async (_id: string, attachmentId: string) => {
      ctl.dropAttachment(attachmentId);
      return { discarded: true };
    },
    stagedAttachments: async () => ({ images: [], refs: [] }),
    skills: async () => [],
    autocomplete: async () => ({ completion: '', retryAfterMs: null }),
    send: (_id: string, submissionId: string, text: string, action: SendAction, _rev: number, extras: SendExtras = {}) => ctl.firstSend(submissionId, text, action, extras),
    stop: async () => ({ status: 'idle' }),
  };
}
