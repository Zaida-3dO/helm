// Settings → Hub's Groups block: the Telegram groups the bot takes part in for this profile. Each
// group has a mode and a private instruction text, and is answered by one long-lived chat. The
// hub decides which groups it forwards; this list decides what the chat does with them. Saving
// sends the whole list, and the host refuses it all when one entry is wrong.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { hubOps, type GroupMode, type GroupsView, type TelegramGroup } from '../../api/hub.ts';
import { useShell } from '../../shell/context.ts';
import { Button, Segmented, SettingRow, TextArea, TextInput, Switch} from '../../ui/index.ts';
import { SETTINGS_DIALOG } from '../SettingsDialog.tsx';
import { GROUPS_MAX, GROUP_INSTRUCTIONS_MAX, GROUP_NAME_MAX, MODES, blankGroup, groupFromSeen, groupProblem, mayUseMemoryAndBoard, modeLabel, modeText, noteLogFields, noteLogFromFields, tidyGroup, unsetSeen, withGroup, withoutGroup, type NoteLogFields } from './groups.ts';

function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

/** The form: `was` is the id of the group being edited, or null for a new one. */
interface Editing {
  was: string | null;
  draft: TelegramGroup;
}

export function GroupsBlock({ profileId }: { profileId: string | null }) {
  const shell = useShell();
  const ops = useMemo(() => hubOps(shell.api), [shell.api]);
  const [view, setView] = useState<GroupsView | null>(null);
  const [editing, setEditing] = useState<Editing | null>(null);
  /** The log note's fields as the form holds them; `null`: the group has no log note. */
  const [noteText, setNoteText] = useState<NoteLogFields | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    // Another profile's groups, and a half-filled form, must not stay on screen.
    setView(null);
    setEditing(null);
    setNoteText(null);
    setError(null);
    if (!profileId) return;
    let live = true;
    const read = () =>
      void ops
        .groups({ profileId })
        .then((v) => live && setView(v))
        .catch((e: unknown) => live && setError(errorText(e)));
    read();
    // A chat that changes the list through its settings tools, or a group's chat that starts: re-read.
    const off = shell.bus.on('relay_telegram_groups', read);
    return () => {
      live = false;
      off();
    };
  }, [ops, shell, profileId]);

  /** Run one call that answers the whole view; true when it went through. */
  const run = useCallback(async (p: Promise<GroupsView>): Promise<boolean> => {
    setBusy(true);
    try {
      setView(await p);
      setError(null);
      return true;
    } catch (e) {
      setError(errorText(e));
      return false;
    } finally {
      setBusy(false);
    }
  }, []);

  const saveList = (list: TelegramGroup[]) => (profileId ? run(ops.saveGroups({ profileId, groups: list })) : Promise.resolve(false));

  const groups = view?.groups ?? [];
  const offered = view ? unsetSeen(view.seen, groups) : [];
  const chatOf = (groupId: string) => view?.chats.find((c) => c.groupId === groupId);

  const openForm = (next: Editing) => {
    setError(null);
    // The log note's fields come from the saved note; a group without one opens with none.
    setNoteText(next.draft.noteLog ? noteLogFields(next.draft.noteLog) : null);
    setEditing(next);
  };

  const submit = async () => {
    if (!editing) return;
    const note = noteText ? noteLogFromFields(noteText) : null;
    const entry = tidyGroup({ ...editing.draft, noteLog: note });
    const problem = groupProblem(
      entry,
      groups.filter((g) => g.groupId !== editing.was),
    );
    if (problem) {
      setError(problem);
      return;
    }
    if (await saveList(withGroup(groups, editing.was, entry))) setEditing(null);
  };

  const patch = (p: Partial<TelegramGroup>) => setEditing((e) => (e ? { ...e, draft: { ...e.draft, ...p } } : e));

  /** The log note's fields: typing into one of them starts the note when the group had none. */
  const setNote = (p: Partial<NoteLogFields>) => setNoteText((t) => ({ ...(t ?? { path: '', people: '', scores: '' }), ...p }));

  return (
    <div data-testid="hub-groups">
      <h3 className="hub-heading">Telegram groups</h3>
      <div className="hub-offer">
        The hub must list this group for this person, and the bot needs Telegram&apos;s group privacy turned off to read messages that do not mention it. Changes apply to the group&apos;s next chat start.
      </div>
      {view && groups.length === 0 && !editing && <div className="hub-offer">No groups yet.</div>}
      {groups.map((g) => {
        const chat = chatOf(g.groupId);
        return (
          <SettingRow
            key={g.groupId}
            testId={`hub-group-row-${g.groupId}`}
            title={g.name}
            description={
              <>
                <span data-testid="hub-group-row-mode" data-mode={g.mode}>
                  {modeLabel(g.mode)}
                </span>
                {` · ${g.groupId} · ${modeText(g.mode)}`}
                {mayUseMemoryAndBoard(g) && ' · may use memory and the board'}
              </>
            }
          >
            <Switch
              checked={g.enabled}
              disabled={busy}
              aria-label={`${g.name} is on`}
              
              onChange={(on) => void saveList(groups.map((x) => (x.groupId === g.groupId ? { ...x, enabled: on } : x)))}
              label={`${g.name} is on`} testId="hub-group-enabled" />
            <Button variant="secondary" disabled={busy} data-testid="hub-group-edit" onClick={() => openForm({ was: g.groupId, draft: { ...g } })}>
              Edit
            </Button>
            {chat && (
              <>
                <Button
                  variant="secondary"
                  data-testid="hub-group-open"
                  onClick={() => {
                    shell.chooseChat(chat.chatId);
                    shell.closeDialog(SETTINGS_DIALOG);
                  }}
                >
                  Open chat
                </Button>
                <Button variant="text" data-testid="hub-group-reset" disabled={busy} onClick={() => profileId && void run(ops.resetGroup({ profileId, groupId: g.groupId }))}>
                  Start a new chat
                </Button>
              </>
            )}
            <Button variant="text" danger data-testid="hub-group-remove" disabled={busy} onClick={() => void saveList(withoutGroup(groups, g.groupId))}>
              Remove
            </Button>
          </SettingRow>
        );
      })}
      {editing && (
        <div data-testid="hub-group-form">
          <SettingRow title="Group id" description="Telegram's number for the group; it starts with a minus sign.">
            <TextInput aria-label="Group id" data-testid="hub-group-id" value={editing.draft.groupId} disabled={busy} onChange={(e) => patch({ groupId: e.target.value })} />
          </SettingRow>
          <SettingRow title="Name" description={`Shown here and in the group chat's title. At most ${GROUP_NAME_MAX} characters.`}>
            <TextInput aria-label="Group name" data-testid="hub-group-name" value={editing.draft.name} disabled={busy} onChange={(e) => patch({ name: e.target.value })} />
          </SettingRow>
          <SettingRow title="Mode" description={modeText(editing.draft.mode)}>
            <Segmented<GroupMode>
              label="Group mode"
              testId="hub-group-mode"
              value={editing.draft.mode}
              options={MODES.map((m) => ({ value: m, label: modeLabel(m) }))}
              // Mention and archive modes never have memory and the board, so the switch goes off
              // with them; a log note only works in capture mode, so its fields go with any other.
              onChange={(m) => {
                patch(m === 'mention' || m === 'archive' ? { mode: m, memoryAndBoard: false } : { mode: m });
                if (m !== 'capture') setNoteText(null);
              }}
            />
          </SettingRow>
          <SettingRow
            title="Instructions"
            description={`What the group's chat is told about this group: its purpose, what to record, what to leave alone. Private to you. At most ${GROUP_INSTRUCTIONS_MAX.toLocaleString('en-US')} characters.`}
          >
            <TextArea
              rows={8}
              aria-label="Group instructions"
              data-testid="hub-group-instructions"
              value={editing.draft.instructions}
              disabled={busy}
              onChange={(e) => patch({ instructions: e.target.value })}
            />
          </SettingRow>
          <SettingRow
            title="May use memory and the board"
            description={
              editing.draft.mode === 'mention'
                ? 'Never in mention mode, where people outside your household address the bot.'
                : editing.draft.mode === 'archive'
                  ? 'Never in archive mode, where every message is kept for search and the bot never answers.'
                  : 'The chat can search and save shared memories and use the board. Anyone in the group can ask it to, so turn this on only for a group you trust.'
            }
          >
            <Switch
              checked={mayUseMemoryAndBoard(editing.draft)}
              disabled={busy || editing.draft.mode === 'mention' || editing.draft.mode === 'archive'}
              aria-label="Group may use memory and the board"
              
              onChange={(on) => patch({ memoryAndBoard: on })}
              label="Group may use memory and the board" testId="hub-group-memory" />
          </SettingRow>
          {editing.draft.mode === 'capture' && (
            <>
              <SettingRow title="Log note path" description="Where the group's log note lives: an absolute path to a .md file. Helm never creates the file.">
                <TextInput aria-label="Log note path" data-testid="hub-group-note-path" value={noteText?.path ?? ''} disabled={busy} onChange={(e) => setNote({ path: e.target.value })} />
              </SettingRow>
              <SettingRow title="Log note names" description="The names the note's lines hold, in order, comma-separated: 1 to 4, each 1 to 20 characters.">
                <TextInput aria-label="Log note names" data-testid="hub-group-note-people" value={noteText?.people ?? ''} disabled={busy} onChange={(e) => setNote({ people: e.target.value })} />
              </SettingRow>
              <SettingRow title="Log note scores" description="The scores an entry may hold, comma-separated: 1 to 5 values, each between 0 and 10. Blank takes 0, 0.5 and 1.">
                <TextInput aria-label="Log note scores" data-testid="hub-group-note-scores" value={noteText?.scores ?? ''} disabled={busy} onChange={(e) => setNote({ scores: e.target.value })} />
                <Button variant="text" disabled={busy || !noteText} data-testid="hub-group-note-clear" onClick={() => setNoteText(null)}>
                  No log note
                </Button>
              </SettingRow>
            </>
          )}
          <SettingRow title="On" description="Off, the group's messages are set aside without a reply.">
            <Switch checked={editing.draft.enabled} disabled={busy} label="Group is on"  onChange={(on) => patch({ enabled: on })} testId="hub-group-form-enabled" />
          </SettingRow>
          <div className="hub-actions">
            <Button variant="text" disabled={busy} data-testid="hub-group-cancel" onClick={() => { setError(null); setEditing(null); }}>
              Cancel
            </Button>
            <Button variant="primary" disabled={busy} data-testid="hub-group-save" onClick={() => void submit()}>
              Save
            </Button>
          </div>
        </div>
      )}
      {view && !editing && (
        <div className="hub-actions">
          <Button variant="secondary" disabled={busy || groups.length >= GROUPS_MAX} data-testid="hub-group-add" onClick={() => openForm({ was: null, draft: blankGroup() })}>
            Add a group
          </Button>
        </div>
      )}
      {offered.length > 0 && !editing && (
        <>
          <div className="hub-offer">Groups the hub sent that are not set up here</div>
          {offered.map((s) => (
            <SettingRow
              key={s.groupId}
              testId={`hub-group-seen-${s.groupId}`}
              title={s.title || s.groupId}
              description={`${s.groupId} · last message ${new Date(s.lastAt).toLocaleString()}`}
            >
              <Button variant="secondary" disabled={busy || groups.length >= GROUPS_MAX} onClick={() => openForm({ was: null, draft: groupFromSeen(s) })}>
                Add
              </Button>
            </SettingRow>
          ))}
        </>
      )}
      {error && (
        <div className="ui-field-error" role="alert" data-testid="hub-groups-error">
          {error}
        </div>
      )}
    </div>
  );
}
