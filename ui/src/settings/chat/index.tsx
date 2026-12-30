// Settings → Chat: the transcript element toggles. Each switch saves at
// once through the generic `preference` op, writing the whole object.

import { useEffect, useRef, useState } from 'react';
import { useShell } from '../../shell/context.ts';
import { Picker, SettingRow, TextArea, TextInput, toast, Switch, Tooltip} from '../../ui/index.ts';
import type { SendBehavior } from '../../api/generated/index.ts';
import { HOME_SEND_BEHAVIOR } from '../../api/types.ts';
import { parseSendShortcut } from '../../hosttools/sendShortcut.ts';
import { useScrollOnSend } from '../../composer/scrollOnSend.ts';
import { useDoubleShift } from '../../panel/quickopen/doubleShift.ts';
import type { SendShortcut } from '../../composer/keymap.ts';
import { compactCount, parseRolloverSize, ROLL_OVER_TOKENS } from '../../transcript/rowMeta.ts';
import { registerSettingsPane } from '../registry.ts';
import { ELEMENTS, isShown, parseChatElements, type ChatElements } from './elements.ts';
import { parseSendBehavior, SEND_MODES, sendBehaviorDiff, WAIT_LIMITS, waitLimitLabel, type SendMode } from './sendBehavior.ts';
import { parseNameList } from '../applied.ts';
import { RolloverByModel } from './RolloverByModel.tsx';
import './chat.css';
import { IconInfo } from '../../ui/icons.tsx';

/** A stored roll-over size as its box shows it; none stored is the default. */
const sizeText = (tokens: number | null) => compactCount(tokens ?? ROLL_OVER_TOKENS);

function ChatPane() {
  const shell = useShell();
  const [els, setEls] = useState<ChatElements>({});
  const [ac, setAc] = useState(false);
  // Whether agents may read the code editor's open file and selection (off by default).
  const [ide, setIde] = useState(false);
  // Whether Helm archives a chat that has sent its completed report and gone quiet (on by default).
  const [archiveFinished, setArchiveFinished] = useState(true);
  const [clearBuild, setClearBuild] = useState(true);
  // Read live (and updated through the preference event this page dispatches on a change).
  const scrollOnSend = useScrollOnSend();
  const doubleShift = useDoubleShift();
  const [sendKey, setSendKey] = useState<SendShortcut>('mod-enter');
  const [sb, setSb] = useState<SendBehavior>(HOME_SEND_BEHAVIOR);
  const [hiddenSkills, setHiddenSkills] = useState('');
  // The list as last saved, so a failed save can put the box and the window back.
  const savedSkills = useRef<string[]>([]);
  // The size a chat rolls over at, as typed.
  const [rollTokens, setRollTokens] = useState('');
  const savedRoll = useRef<number | null>(null);
  useEffect(() => {
    void shell
      .api<unknown>('preference_get', { key: 'sendShortcut' })
      .then((v) => setSendKey(parseSendShortcut(v)))
      .catch(() => undefined);
    void shell
      .api<unknown>('preference_get', { key: 'sendBehavior' })
      .then((v) => setSb(parseSendBehavior(v)))
      .catch(() => undefined);
    void shell
      .api<unknown>('preference_get', { key: 'hiddenSkills' })
      .then((v) => {
        savedSkills.current = parseNameList(v);
        setHiddenSkills(savedSkills.current.join('\n'));
      })
      .catch(() => undefined);
    void shell
      .api<unknown>('preference_get', { key: 'chatElements' })
      .then((v) => setEls(parseChatElements(v)))
      .catch(() => undefined);
    void shell
      .api<unknown>('preference_get', { key: 'archiveFinishedChats' })
      .then((v) => setArchiveFinished(v !== false))
      .catch(() => undefined);
    void shell
      .api<unknown>('preference_get', { key: 'clearBuildFilesOnArchive' })
      .then((v) => setClearBuild(v !== false))
      .catch(() => undefined);
    void shell
      .api<unknown>('preference_get', { key: 'ideContext' })
      .then((v) => setIde(v === true))
      .catch(() => undefined);
    void shell
      .api<unknown>('preference_get', { key: 'autocomplete' })
      .then((v) => setAc(Boolean(v && typeof v === 'object' && (v as { enabled?: unknown }).enabled === true)))
      .catch(() => undefined);
    void shell
      .api<unknown>('preference_get', { key: 'rolloverTokens' })
      .then((v) => {
        savedRoll.current = typeof v === 'number' ? v : null;
        setRollTokens(sizeText(savedRoll.current));
      })
      .catch(() => undefined);
  }, [shell]);
  const saveError = (err: unknown) => toast.show({ kind: 'error', text: `Could not save: ${String((err as Error).message ?? err)}` });
  // Each send-behaviour control saves the whole setting (only the keys that differ from the defaults).
  const setSendBehavior = (patch: Partial<SendBehavior>) => {
    const before = sb;
    const next = { ...sb, ...patch };
    setSb(next);
    void shell.api('preference', { key: 'sendBehavior', value: sendBehaviorDiff(next) }).catch((err: unknown) => {
      setSb(before);
      saveError(err);
    });
  };
  const saveHiddenSkills = () => {
    const before = savedSkills.current;
    const list = parseNameList(hiddenSkills.split('\n').map((n) => n.trim().replace(/^[$/]/, '')));
    if (list.join('\n') === before.join('\n')) return setHiddenSkills(list.join('\n'));
    savedSkills.current = list;
    setHiddenSkills(list.join('\n'));
    shell.bus.dispatch({ kind: 'preferences', changed: { hiddenSkills: list } });
    void shell.api('preference', { key: 'hiddenSkills', value: list }).catch((err: unknown) => {
      savedSkills.current = before;
      setHiddenSkills(before.join('\n'));
      shell.bus.dispatch({ kind: 'preferences', changed: { hiddenSkills: before } });
      saveError(err);
    });
  };
  const saveRolloverTokens = () => {
    const before = savedRoll.current;
    const n = parseRolloverSize(rollTokens);
    if (n === null || n === (before ?? ROLL_OVER_TOKENS)) return setRollTokens(sizeText(before));
    savedRoll.current = n;
    setRollTokens(sizeText(n));
    shell.bus.dispatch({ kind: 'preferences', changed: { rolloverTokens: n } });
    // The default is stored as no value at all, so the host's own default stays the truth.
    const value = n === ROLL_OVER_TOKENS ? null : n;
    void shell.api('preference', { key: 'rolloverTokens', value }).catch((err: unknown) => {
      savedRoll.current = before;
      setRollTokens(sizeText(before));
      shell.bus.dispatch({ kind: 'preferences', changed: { rolloverTokens: before } });
      saveError(err);
    });
  };
  return (
    <div data-testid="settings-chat">
      {/* The Send key. App.tsx follows the preference live. */}
      <SettingRow title="Send message with" description="Ctrl+Enter sends and Enter starts a new line, or Enter sends and Shift+Enter starts a new line.">
        <Picker
          settings
          label="Send message with"
          testId="settings-send-key"
          value={sendKey}
          options={[
            { value: 'mod-enter', title: 'Ctrl+Enter' },
            { value: 'enter', title: 'Enter' },
          ]}
          onChange={(v: SendShortcut) => {
            const before = sendKey;
            setSendKey(v);
            shell.bus.dispatch({ kind: 'preferences', changed: { sendShortcut: v } });
            void shell.api('preference', { key: 'sendShortcut', value: v }).catch((err: unknown) => {
              setSendKey(before);
              shell.bus.dispatch({ kind: 'preferences', changed: { sendShortcut: before } });
              toast.show({ kind: 'error', text: `Could not save: ${String((err as Error).message ?? err)}` });
            });
          }}
        />
      </SettingRow>
      <SettingRow
        title="A message sent while Claude is working"
        description="Send soon hands it to Claude as it works, and Claude reads it at the next step. Interrupt stops the turn and sends it at once."
        testId="setting-send-mode"
      >
        <Picker<SendMode>
          settings
          label="A message sent while Claude is working"
          testId="settings-send-mode"
          value={sb.mode}
          options={SEND_MODES.map((m) => ({ value: m, title: { asap: 'Send soon (default)', interrupt: 'Interrupt' }[m] }))}
          onChange={(mode) => setSendBehavior({ mode })}
        />
      </SettingRow>
      <SettingRow title="Show send choices" description="Offer extra send keys and buttons for a message sent while Claude is working: Send now, or Steer in Interrupt mode." testId="setting-send-choices">
        <Switch checked={sb.showChoices} onChange={(showChoices) => setSendBehavior({ showChoices })} label="Show send choices" />
      </SettingRow>
      <SettingRow
        title="Scroll to the latest message when I send"
        description="Sending jumps the chat to the bottom. Off: the chat stays where you are reading, and the Latest button brings you back."
        testId="setting-scroll-on-send"
      >
        <Switch
          checked={scrollOnSend}
          onChange={(on) => {
            shell.bus.dispatch({ kind: 'preferences', changed: { scrollOnSend: on } });
            void shell.api('preference', { key: 'scrollOnSend', value: on }).catch((err: unknown) => {
              shell.bus.dispatch({ kind: 'preferences', changed: { scrollOnSend: !on } });
              saveError(err);
            });
          }}
          label="Scroll to the latest message when I send"
          testId="settings-scroll-on-send"
        />
      </SettingRow>
      <SettingRow
        title="Tap Shift twice to go to a file"
        description="Opens Go to file from anywhere in the window, as Ctrl+P does. Typing a capital letter never counts."
        testId="setting-double-shift"
      >
        <Switch
          checked={doubleShift}
          onChange={(on) => {
            shell.bus.dispatch({ kind: 'preferences', changed: { doubleShift: on } });
            void shell.api('preference', { key: 'doubleShift', value: on }).catch((err: unknown) => {
              shell.bus.dispatch({ kind: 'preferences', changed: { doubleShift: !on } });
              saveError(err);
            });
          }}
          label="Tap Shift twice to go to a file"
          testId="settings-double-shift"
        />
      </SettingRow>
      <SettingRow
        title="Wait limit"
        description="How long a message sent mid-turn may wait to be picked up before it is sent right away."
        testId="setting-wait-limit"
      >
        <Picker<string>
          settings
          label="Wait limit"
          testId="settings-wait-limit"
          value={String(sb.waitLimitSeconds)}
          options={WAIT_LIMITS.map((s) => ({ value: String(s), title: waitLimitLabel(s) }))}
          onChange={(v) => setSendBehavior({ waitLimitSeconds: v === 'null' ? null : Number(v) })}
        />
      </SettingRow>
      <SettingRow title="Stop one tool" description="Show a Stop button on a running tool, to end it without ending the whole turn." testId="setting-tool-stop">
        <Switch checked={sb.toolStop} onChange={(toolStop) => setSendBehavior({ toolStop })} label="Stop one tool" />
      </SettingRow>
      <SettingRow title={<>Autocomplete <Tooltip text="Uses Claude's small model, or a loaded local model while Claude's limit is reached and for chats on a local model."><IconInfo size={13} /></Tooltip></>} description="Suggest the rest of the word you are typing; Tab accepts.">
        <Switch
          checked={ac}
          onChange={(on) => {
            setAc(on);
            shell.bus.dispatch({ kind: 'preferences', changed: { autocomplete: { enabled: on } } });
            void shell.api('preference', { key: 'autocomplete', value: { enabled: on } }).catch((err: unknown) => {
              setAc(!on);
              shell.bus.dispatch({ kind: 'preferences', changed: { autocomplete: { enabled: !on } } });
              toast.show({ kind: 'error', text: `Could not save: ${String((err as Error).message ?? err)}` });
            });
          }}
          label="Autocomplete"
        />
      </SettingRow>
      <SettingRow
        title="Agents can read your editor selection"
        description="Lets agents ask for the file open in VS Code and the text selected in it. This needs Helm's small VS Code extension to be installed. Off until you turn it on."
        testId="setting-ide-context"
      >
        <Switch
          checked={ide}
          onChange={(on) => {
            setIde(on);
            void shell.api('preference', { key: 'ideContext', value: on }).catch((err: unknown) => {
              setIde(!on);
              saveError(err);
            });
          }}
          label="Agents can read your editor selection"
          testId="settings-ide-context"
        />
      </SettingRow>
      <SettingRow
        title="Roll a chat over by itself"
        description="The size, in tokens, at which a chat hands its work to a fresh one. 0: never. The gauge beside a chat's message box sets another size for that chat."
        testId="setting-rollover-tokens"
      >
        <TextInput
          aria-label="Roll a chat over at"
          data-testid="settings-rollover-tokens"
          spellCheck={false}
          value={rollTokens}
          onChange={(e) => setRollTokens(e.target.value)}
          onBlur={saveRolloverTokens}
        />
      </SettingRow>
      <RolloverByModel />
      <SettingRow
        title={<>Archive finished chats <Tooltip text="Chats that are waiting on anything, pinned chats and the chat you have open are left alone."><IconInfo size={13} /></Tooltip></>}
        description="A chat that has sent its completed report to the chat that started it, and has then been quiet for ten minutes, is archived, with a note in the chat."
        testId="setting-archive-finished"
      >
        <Switch
          checked={archiveFinished}
          onChange={(on) => {
            setArchiveFinished(on);
            void shell.api('preference', { key: 'archiveFinishedChats', value: on }).catch((err: unknown) => {
              setArchiveFinished(!on);
              saveError(err);
            });
          }}
          label="Archive finished chats"
          testId="settings-archive-finished"
        />
      </SettingRow>
      <SettingRow
        title={<>Clear build files of archived chats <Tooltip text="Work that is not pushed, main checkouts and folders another chat uses are left alone."><IconInfo size={13} /></Tooltip></>}
        description="A few minutes after a chat is archived, the build output it made is removed, with a note in the chat."
        testId="setting-clear-build-files"
      >
        <Switch
          checked={clearBuild}
          onChange={(on) => {
            setClearBuild(on);
            void shell.api('preference', { key: 'clearBuildFilesOnArchive', value: on }).catch((err: unknown) => {
              setClearBuild(!on);
              saveError(err);
            });
          }}
          label="Clear build files of archived chats"
          testId="settings-clear-build-files"
        />
      </SettingRow>
      {ELEMENTS.map((e) => (
        <SettingRow key={e.id} title={e.title} description={e.description}>
          <Switch
            checked={isShown(els, e.id)}
            onChange={(on) => {
              const before = els;
              const next: ChatElements = { ...els, [e.id]: on ? 'shown' : 'hidden' };
              setEls(next);
              shell.bus.dispatch({ kind: 'preferences', changed: { chatElements: next } });
              void shell.api('preference', { key: 'chatElements', value: next }).catch((err: unknown) => {
                setEls(before);
                shell.bus.dispatch({ kind: 'preferences', changed: { chatElements: before } });
                toast.show({ kind: 'error', text: `Could not save: ${String((err as Error).message ?? err)}` });
              });
            }}
            label={e.title}
          />
        </SettingRow>
      ))}
      <SettingRow title="Hidden skills" description="Skills to leave out of the / menu, one name per line, without the slash." testId="setting-hidden-skills">
        <TextArea
          aria-label="Hidden skills"
          data-testid="settings-hidden-skills"
          rows={3}
          spellCheck={false}
          value={hiddenSkills}
          onChange={(e) => setHiddenSkills(e.target.value)}
          onBlur={saveHiddenSkills}
        />
      </SettingRow>
    </div>
  );
}

registerSettingsPane({ id: 'chat', title: 'Chat', order: 30, render: () => <ChatPane /> });
