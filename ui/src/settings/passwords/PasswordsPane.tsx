// Settings → Passwords: the website logins chats may have the built-in browser sign in with. The
// password is typed here once and never shown again.

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useShell } from '../../shell/context.ts';
import { Button, SettingRow, Switch, TextInput, toast } from '../../ui/index.ts';
import { loginOps, type SavedLogin } from './api.ts';
import { onPasswordFill, takePasswordFill } from './fill.ts';
import './passwords.css';

function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

/** The muted line under a login's name. */
function loginLine(l: SavedLogin): string {
  const state = l.paused === 'wrong_password' ? 'Paused: the password was refused' : l.paused ? 'Paused: sign-in failed twice' : null;
  const used = l.lastUsed ? `Last used ${new Date(l.lastUsed).toLocaleDateString()}` : 'Not used yet';
  return [l.username, state ?? used].join(' · ');
}

export function PasswordsPane() {
  const shell = useShell();
  const ops = useMemo(() => loginOps(shell.api), [shell.api]);
  const [logins, setLogins] = useState<SavedLogin[]>([]);
  const [site, setSite] = useState('');
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const passwordRef = useRef<HTMLInputElement>(null);

  const load = useCallback(
    () =>
      ops
        .list()
        .then((v) => setLogins(v.logins))
        .catch((e: unknown) => setError(errorText(e))),
    [ops],
  );

  useEffect(() => {
    void load();
    return shell.bus.on('logins', () => void load());
  }, [shell, load]);

  useEffect(() => {
    const fill = () => {
      const f = takePasswordFill();
      if (!f) return;
      setSite(f.site);
      setUsername(f.username);
      setPassword('');
      // After the dialog has placed its own focus.
      setTimeout(() => passwordRef.current?.focus(), 50);
    };
    fill();
    return onPasswordFill(fill);
  }, []);

  /** Run one action: clear the old messages, show its error if it fails. */
  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      await action();
    } catch (e) {
      setError(errorText(e));
    } finally {
      await load();
      setBusy(false);
    }
  };

  const ready = !busy && !!site.trim() && !!username.trim() && !!password;

  const save = () =>
    run(async () => {
      const r = await ops.save(site, username, password);
      setSite('');
      setUsername('');
      setPassword('');
      setNote(r.note ?? `Saved ${r.login.label}.`);
    });

  const remove = (l: SavedLogin) =>
    run(async () => {
      await ops.remove(l.id);
      toast.show({
        kind: 'undo',
        text: `Deleted the login for ${l.label}`,
        action: { label: 'Undo', run: () => void ops.undo(l.id).then(load, (e: unknown) => toast.show({ kind: 'error', text: errorText(e) })) },
      });
    });

  return (
    <div className="passwords-pane" data-testid="settings-passwords">
      <div className="passwords-add">
        <SettingRow
          testId="passwords-add"
          title="Add a login"
          description="Chats can have your browser sign in with it, without seeing the password. Not for bank or email logins yet."
        >
          <form
            className="passwords-form"
            onSubmit={(e) => {
              e.preventDefault();
              if (ready) void save();
            }}
          >
            <TextInput aria-label="Site" placeholder="shop.example" spellCheck={false} data-testid="passwords-site" value={site} onChange={(e) => setSite(e.target.value)} />
            <TextInput aria-label="Email or user name" placeholder="Email" spellCheck={false} autoComplete="off" data-testid="passwords-username" value={username} onChange={(e) => setUsername(e.target.value)} />
            <TextInput ref={passwordRef} type="password" aria-label="Password" placeholder="Password" autoComplete="new-password" spellCheck={false} data-testid="passwords-password" value={password} onChange={(e) => setPassword(e.target.value)} />
            <Button type="submit" variant="primary" data-testid="passwords-save" disabled={!ready}>
              Save
            </Button>
          </form>
        </SettingRow>
      </div>
      {note && (
        <div className="setting-desc" role="status" data-testid="passwords-note">
          {note}
        </div>
      )}
      {error && (
        <div className="ui-field-error" role="alert" data-testid="passwords-error">
          {error}
        </div>
      )}
      {logins.map((l) => (
        <div key={l.id} data-login-id={l.id} data-testid="passwords-row">
          <SettingRow title={l.label} description={loginLine(l)}>
            <Switch checked={l.enabled && !l.paused} disabled={busy} label={`Chats may use ${l.label}`} testId="passwords-switch" onChange={(on) => void run(async () => void (await ops.setEnabled(l.id, on)))} />
            <Button variant="text" danger data-testid="passwords-delete" disabled={busy} onClick={() => void remove(l)}>
              Delete
            </Button>
          </SettingRow>
        </div>
      ))}
    </div>
  );
}
