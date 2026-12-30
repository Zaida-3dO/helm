// Settings → Runtime: whether Node and Claude Code are set up, how Claude
// Code is launched, and what new chats start with. Each control saves at once
// (`runtime_settings_save`); the executable saves with its button.

import { useCallback, useEffect, useState } from 'react';
import { DefaultModelPicker } from '../../composer/ModelPicker.tsx';
import { parsePermissionMenu } from '../../composer/permission.ts';
import { usePref } from '../appearance/usePref.ts';
import { useShell } from '../../shell/context.ts';
import { Button, Picker, SettingRow, TextInput, toast, Switch, Tooltip} from '../../ui/index.ts';
import {
  DEFAULT_MODEL,
  newChatMode,
  outsideLine,
  PERMISSION_OPTIONS,
  replyLength,
  statusLine,
  SUBAGENT_SCOPE_OPTIONS,
  turnOptions,
  VERBOSITY_OPTIONS,
  repoSummary,
  type Found,
  type RepoRow,
  type RuntimeSettings,
  type RuntimeStatus,
  type SettingsPatch,
  type SubagentScope,
} from './model.ts';
import { ClaudeTokenRow } from './ClaudeTokenRow.tsx';
import { ClaudeUpdateRow } from './ClaudeUpdateRow.tsx';
import { UpgradeCommand } from './UpgradeCommand.tsx';
import './runtime.css';
import { IconInfo } from '../../ui/icons.tsx';

/** How often the open pane asks again while Node or Claude Code is not ready. */
const RECHECK_MS = 4000;

function Component({ name, found, testId }: { name: string; found: Found | null; testId: string }) {
  const line = found ? statusLine(found) : null;
  return (
    <div className="rt-component" data-testid={testId} data-ready={line ? String(line.ready) : undefined}>
      <span className={`rt-dot${line ? (line.ready ? ' rt-dot-ok' : ' rt-dot-bad') : ''}`} aria-hidden="true" />
      <div className="rt-component-text">
        <div className="rt-component-name">
          {name}
          <span className="rt-component-state">{line ? (line.ready ? 'Ready' : 'Setup needed') : 'Checking…'}</span>
        </div>
        {line && <div className={line.ready ? 'rt-component-line' : 'rt-component-line rt-problem'}>{line.text}</div>}
        {found?.path && <div className="rt-component-path">{found.path}</div>}
        {found?.upgradeCommand && !line?.ready && <UpgradeCommand command={found.upgradeCommand} />}
      </div>
    </div>
  );
}

/** What stands under a repository's name: its folder, then what is out of the ordinary. */
function RepoLines({ repo }: { repo: RepoRow }) {
  const outside = outsideLine(repo);
  return (
    <>
      {repo.pushGuardProblem ? `${repoSummary(repo)}. ${repo.pushGuardProblem}` : repoSummary(repo)}
      {outside && (
        <details className="rt-outside" data-testid={`runtime-repo-outside-${repo.repoId}`}>
          <summary>{outside}</summary>
          {repo.worktreesOutside!.paths.map((p) => (
            <div key={p} className="rt-component-path">
              {p}
            </div>
          ))}
        </details>
      )}
    </>
  );
}

export function RuntimePane() {
  const shell = useShell();
  const [status, setStatus] = useState<RuntimeStatus | null>(null);
  const [checking, setChecking] = useState(false);
  const [settings, setSettings] = useState<RuntimeSettings | null>(null);
  const [exe, setExe] = useState('');
  const [repos, setRepos] = useState<RepoRow[] | null>(null);
  const [showMenu, setShowMenu] = usePref('showPermissionMenu', parsePermissionMenu);

  const check = useCallback(() => {
    setChecking(true);
    void shell
      .api<RuntimeStatus>('runtime_status', {})
      .then(setStatus)
      .catch((e: unknown) => toast.show({ kind: 'error', text: `Could not check the runtime: ${String((e as Error).message ?? e)}` }))
      .finally(() => setChecking(false));
  }, [shell]);

  // While this pane is open and something is not ready, ask again every few seconds and when the
  // window comes back, so an upgrade done in a terminal shows up without a click.
  const unready = !status || !statusLine(status.node).ready || !statusLine(status.claude).ready;
  useEffect(() => {
    if (!unready) return;
    // One at a time: while Claude Code is being updated, an answer waits for the update to end.
    let asking = false;
    const quiet = () => {
      if (asking) return;
      asking = true;
      void shell
        .api<RuntimeStatus>('runtime_status', {})
        .then(setStatus)
        .catch(() => undefined)
        .finally(() => (asking = false));
    };
    const timer = setInterval(quiet, RECHECK_MS);
    window.addEventListener('focus', quiet);
    return () => {
      clearInterval(timer);
      window.removeEventListener('focus', quiet);
    };
  }, [shell, unready]);

  useEffect(() => {
    check();
    void shell
      .api<RuntimeSettings>('runtime_settings_get', {})
      .then((s) => {
        setSettings(s);
        setExe(s.executable);
      })
      .catch(() => undefined);
  }, [shell, check]);

  // The repository list loads now and again when a chat edits an entry or the user undoes that.
  useEffect(() => {
    const load = (failed: () => void) =>
      void shell
        .api<{ entries: RepoRow[] }>('repo_list', {})
        .then((r) => setRepos(r.entries))
        .catch(failed);
    load(() => setRepos([]));
    const reload = () => load(() => undefined);
    const offs = [shell.bus.on('external_settings', reload), shell.bus.on('repositories', reload)];
    return () => offs.forEach((off) => off());
  }, [shell]);

  const save = (patch: SettingsPatch, after?: () => void) => {
    const before = settings;
    if (settings) setSettings({ ...settings, ...patch, model: patch.model === undefined ? settings.model : patch.model || null });
    void shell
      .api<RuntimeSettings>('runtime_settings_save', patch)
      .then((s) => {
        setSettings(s);
        after?.();
      })
      .catch((e: unknown) => {
        setSettings(before);
        toast.show({ kind: 'error', text: `Could not save: ${String((e as Error).message ?? e)}` });
      });
  };

  /** Save new-chat defaults from the picker: shown at once, put back and rethrown if the save fails. */
  const saveNow = (patch: { model?: string; effort?: string; responseVerbosity?: string }) => {
    const before = settings;
    // The picker's "default" model is Claude Code's own choice, stored as empty.
    const body: SettingsPatch = { ...patch, ...(patch.model === undefined ? {} : { model: patch.model === DEFAULT_MODEL ? '' : patch.model }) };
    if (settings) setSettings({ ...settings, ...body, model: body.model === undefined ? settings.model : body.model || null });
    return shell
      .api<RuntimeSettings>('runtime_settings_save', body)
      .then(setSettings)
      .catch((e: unknown) => {
        setSettings(before);
        throw e;
      });
  };

  const setWorktrees = (repo: RepoRow, allowed: boolean) => {
    setRepos((list) => list && list.map((r) => (r.repoId === repo.repoId ? { ...r, worktreesAllowed: allowed } : r)));
    void shell.api<RepoRow>('repo_set_worktrees', { repoId: repo.repoId, allowed }).catch((e: unknown) => {
      setRepos((list) => list && list.map((r) => (r.repoId === repo.repoId ? { ...r, worktreesAllowed: !allowed } : r)));
      toast.show({ kind: 'error', text: `Could not save: ${String((e as Error).message ?? e)}` });
    });
  };

  const setPushGuard = (repo: RepoRow, on: boolean) => {
    const put = (row: RepoRow) => setRepos((list) => list && list.map((r) => (r.repoId === repo.repoId ? row : r)));
    put({ ...repo, pushGuard: on, pushGuardProblem: undefined });
    void shell.api<RepoRow>('repo_set_push_guard', { repoId: repo.repoId, on }).then(put, (e: unknown) => {
      put(repo);
      toast.show({ kind: 'error', text: `Could not save: ${String((e as Error).message ?? e)}` });
    });
  };

  const s = settings;
  return (
    <div className="rt-pane" data-testid="settings-runtime">
      <section className="rt-section">
        <div className="rt-section-head">
          <h3>Setup</h3>
          <Button variant="secondary" onClick={check} disabled={checking} data-testid="runtime-recheck">
            {checking ? 'Checking…' : 'Check again'}
          </Button>
        </div>
        <div className="rt-components">
          <Component name="Node.js" found={status?.node ?? null} testId="runtime-node" />
          <Component name="Claude Code" found={status?.claude ?? null} testId="runtime-claude" />
        </div>
        {s?.problem && (
          <p className="rt-problem" data-testid="runtime-file-problem">
            {s.problem}. The defaults apply until you save a setting below.
          </p>
        )}
      </section>

      <section className="rt-section">
        <h3>New chats</h3>
        <SettingRow
          title={<>Model and effort <Tooltip text="Change them for one chat from its composer, where the star beside a model makes it this default."><IconInfo size={13} /></Tooltip></>}
          description="The model and how hard it thinks for a new chat, for the profile you are in."
        >
          <DefaultModelPicker ops={shell.ops} settings={s} save={saveNow} />
        </SettingRow>
        <SettingRow title="Reply length" description="How long a new chat's replies are: Short is the result in a sentence or two, Full is Claude Code's own length. It applies when a chat's agent next starts.">
          <Picker
            settings
            label="Reply length"
            testId="runtime-reply-length"
            value={s ? replyLength(s.responseVerbosity) : null}
            options={VERBOSITY_OPTIONS}
            disabled={!s}
            onChange={(v: string) => save({ responseVerbosity: v })}
          />
        </SettingRow>
        <SettingRow
          title="Permission mode for new chats"
          description="The mode a new chat starts in. Bypass permissions stays available in every chat, from the composer's permission menu when it is shown."
        >
          <Picker
            settings
            label="Permission mode for new chats"
            testId="runtime-permission"
            value={s ? newChatMode(s) : null}
            options={PERMISSION_OPTIONS}
            disabled={!s}
            onChange={(v: string) => save({ permissionMode: v })}
          />
        </SettingRow>
        <SettingRow title={<>Fast mode for new chats <Tooltip text="This is what new chats start with; each chat can set its own pick with the composer's lightning bolt."><IconInfo size={13} /></Tooltip></>} description="Quicker replies from the same model, at a higher token price.">
          <Switch checked={s?.fastMode ?? false} disabled={!s} onChange={(on) => save({ fastMode: on })} label="Fast mode for new chats" testId="runtime-fast-mode" />
        </SettingRow>
        <SettingRow
          title={<>Show the permission menu in the composer <Tooltip text="Turn it on to switch a chat's mode, or to use Plan mode, from its composer."><IconInfo size={13} /></Tooltip></>}
          description="Off by default: no chat's composer has the menu, and every chat stays in the mode set above."
        >
          <Switch checked={showMenu} onChange={setShowMenu} label="Show the permission menu in the composer" testId="runtime-permission-menu" />
        </SettingRow>
      </section>

      <section className="rt-section">
        <h3>Claude Code</h3>
        <p className="rt-help">These apply when a chat's worker next starts; a chat that is working keeps what it started with.</p>
        <ClaudeTokenRow />
        <ClaudeUpdateRow onUpdated={check} />
        <SettingRow title="Claude Code executable" description="Leave empty and Helm finds it (claude on PATH, ~/.local/bin, or the VS Code extension). A wrapper script such as claude.cmd is refused.">
          <TextInput
            className="rt-exe"
            value={exe}
            placeholder="Found automatically"
            onChange={(e) => setExe(e.target.value)}
            data-testid="runtime-executable"
            aria-label="Claude Code executable"
          />
          <Button
            variant="secondary"
            disabled={!s || exe.trim() === s.executable}
            onClick={() => save({ executable: exe.trim() }, check)}
            data-testid="runtime-executable-save"
          >
            Save
          </Button>
        </SettingRow>
        <SettingRow
          title="Use Claude Code's worktree tools"
          description="Lets Claude Code enter and leave its own worktrees. Off by default, and it stays off while any repository below has worktrees switched off."
        >
          <Switch
            checked={s?.worktreeTools ?? false}
            disabled={!s}
            onChange={(on) => save({ worktreeTools: on })}
            label="Use Claude Code's worktree tools"
            testId="runtime-worktree-tools"
          />
        </SettingRow>
        <SettingRow title="Sub-agent limits" description="A sub-agent that has used its tool calls, or about 300k tokens of context, is told to write a short hand-off and stop. Your chat's own agent is never limited.">
          <Picker
            settings
            label="Sub-agent limits"
            testId="runtime-subagent-limits"
            value={s?.subagentLimits ?? null}
            options={SUBAGENT_SCOPE_OPTIONS}
            disabled={!s}
            onChange={(v: string) => save({ subagentLimits: v as SubagentScope })}
          />
          <Picker
            settings
            label="Sub-agent tool calls"
            testId="runtime-subagent-turns"
            value={s ? String(s.subagentSoftTurns) : null}
            options={turnOptions(s?.subagentSoftTurns ?? null)}
            disabled={!s || s.subagentLimits === 'off'}
            onChange={(v: string) => save({ subagentSoftTurns: Number(v) })}
          />
        </SettingRow>
        <SettingRow title="Refuse tool calls past the limit" description="Off: a sub-agent past its limit is only reminded to hand off. On: its tool calls are refused from 30% over, so it has to reply.">
          <Switch checked={s?.subagentHardStop ?? false} disabled={!s || s.subagentLimits === 'off'} onChange={(on) => save({ subagentHardStop: on })} label="Refuse tool calls past the limit" testId="runtime-subagent-hard-stop" />
        </SettingRow>
        <SettingRow title="Cut long tool output" description="The output of Helm's own tools past about 5,000 characters is cut to its start and end, with the whole text saved to a file the agent can read.">
          <Switch checked={s?.toolOutputCap ?? true} disabled={!s} onChange={(on) => save({ toolOutputCap: on })} label="Cut long tool output" testId="runtime-output-cap" />
        </SettingRow>
        <SettingRow
          title={<>Record files that shell commands change <Tooltip text="On by default; it costs a quick git status either side of each command. Chats pick it up when they next start."><IconInfo size={13} /></Tooltip></>}
          description="Compares your git checkout before and after each shell command a chat runs, so the turn's change card lists files changed by sed, formatters and git."
        >
          <Switch checked={s?.shellChanges ?? true} disabled={!s} onChange={(on) => save({ shellChanges: on })} label="Record files that shell commands change" testId="runtime-shell-changes" />
        </SettingRow>
        <SettingRow
          title={<>Run agents at lower priority <Tooltip text="Applies when a chat's agent next starts."><IconInfo size={13} /></Tooltip></>}
          description="Chats' agents, their tools and Helm's helpers run at Windows' below-normal priority, so games and the rest of the PC stay responsive."
        >
          <Switch checked={s?.lowPriority ?? true} disabled={!s} onChange={(on) => save({ lowPriority: on })} label="Run agents at lower priority" testId="runtime-low-priority" />
        </SettingRow>
        <SettingRow
          title={<>Offer Claude Code's schedule tools <Tooltip text="They never run: Helm turns each call down and points the chat at Helm's schedules, where you can see, pause and cancel them. Off by default."><IconInfo size={13} /></Tooltip></>}
          description="Claude Code's own cron, wake-up and remote-trigger tools."
        >
          <Switch
            checked={s?.scheduleTools ?? false}
            disabled={!s}
            onChange={(on) => save({ scheduleTools: on })}
            label="Offer Claude Code's schedule tools"
            testId="runtime-schedule-tools"
          />
        </SettingRow>
        <SettingRow
          title={<>Network shares and their SSH hosts <Tooltip text="Git, searches, installs and builds on a share are held once, with the SSH command to run instead. The same call made again runs."><IconInfo size={13} /></Tooltip></>}
          description="One line each, such as X:=myhost:/srv/x."
        >
          <textarea
            key={s?.shareHosts.join('\n') ?? ''}
            rows={3}
            defaultValue={s?.shareHosts.join('\n') ?? ''}
            disabled={!s}
            aria-label="Network shares and their SSH hosts"
            data-testid="runtime-share-hosts"
            onBlur={(e) => {
              const lines = e.target.value.split('\n').map((l) => l.trim()).filter(Boolean);
              if (lines.join('\n') !== s?.shareHosts.join('\n')) save({ shareHosts: lines });
            }}
          />
        </SettingRow>
      </section>

      {repos && repos.length > 0 && (
        <section className="rt-section" data-testid="runtime-repos">
          <h3>Repositories</h3>
          <p className="rt-help">
            The git clones of your projects. With worktrees off, chats are stopped from making one there; they pick it up when they next start. With the main branch guarded, agents push branches and open pull requests, and your own pushes go through as always; leave it off for a repository that uses Git LFS, which needs the same git hook. Both guard against accidents; neither is a lock.
          </p>
          {repos.map((r) => (
            <SettingRow key={r.repoId} title={r.repoId} description={<RepoLines repo={r} />}>
              <div className="rt-repo-switches">
                <Switch
                  checked={r.worktreesAllowed}
                  onChange={(on) => setWorktrees(r, on)}
                  text="Worktrees"
                  label={`Agents may create worktrees in ${r.repoId}`}
                  testId={`runtime-repo-worktrees-${r.repoId}`}
                />
                <Switch
                  checked={r.pushGuard ?? false}
                  onChange={(on) => setPushGuard(r, on)}
                  text="Guard main branch"
                  label={`Guard main branch of ${r.repoId}: agents cannot push to it`}
                  testId={`runtime-repo-guard-${r.repoId}`}
                />
              </div>
            </SettingRow>
          ))}
        </section>
      )}
    </div>
  );
}
