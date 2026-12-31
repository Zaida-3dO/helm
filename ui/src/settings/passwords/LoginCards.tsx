// The cards for a login shared as a link: that one is waiting, whether to save it, or that the
// link gave nothing. Helm's own window draws them; the window that reads the page never does.

import { useCallback, useEffect, useMemo, useState } from 'react';
import { useShell } from '../../shell/context.ts';
import { Button, TextInput, toast } from '../../ui/index.ts';
import { requestPane } from '../registry.ts';
import { SETTINGS_DIALOG } from '../index.ts';
import { loginOps, type LoginCard, type SavedLogin } from './api.ts';
import { requestPasswordFill } from './fill.ts';
import { replacesSaved } from './replaces.ts';
import './passwords.css';

function errorText(e: unknown): string {
  return String((e as { message?: unknown })?.message ?? e);
}

export function LoginCards() {
  const shell = useShell();
  const ops = useMemo(() => loginOps(shell.api), [shell.api]);
  const [cards, setCards] = useState<LoginCard[]>([]);
  const [saved, setSaved] = useState<SavedLogin[]>([]);

  const load = useCallback(() => {
    // A host without saved logins has no cards.
    void ops.cards().then(
      (v) => {
        setCards(v.cards);
        if (v.cards.some((c) => c.stage === 'ready')) void ops.list().then((l) => setSaved(l.logins), () => undefined);
      },
      () => undefined,
    );
  }, [ops]);

  useEffect(() => {
    load();
    const off = [shell.bus.on('login_cards', load), shell.bus.on('logins', load)];
    return () => off.forEach((f) => f());
  }, [shell.bus, load]);

  if (cards.length === 0) return null;
  const typeIt = (c: LoginCard) => {
    requestPane('passwords');
    requestPasswordFill({ site: c.site, username: c.username });
    shell.openDialog(SETTINGS_DIALOG);
  };
  // The oldest is answered first; the rest wait behind it.
  const [first, ...rest] = cards;
  return (
    <div className="login-cards">
      <Card key={`${first!.id}:${first!.stage}`} card={first!} saved={saved} ops={ops} typeIt={typeIt} />
      {rest.length > 0 && <div className="login-cards-more">and {rest.length} more shared</div>}
    </div>
  );
}

function Card({ card, saved, ops, typeIt }: { card: LoginCard; saved: SavedLogin[]; ops: ReturnType<typeof loginOps>; typeIt: (c: LoginCard) => void }) {
  const [site, setSite] = useState(card.site);
  const [username, setUsername] = useState(card.username);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const replaces = card.replaces || replacesSaved(saved, site, username);
  const refuse = () => run(() => ops.refuseCard(card.id));
  return (
    <section className="login-card" data-testid="login-card" data-stage={card.stage} aria-label="Shared login">
      {(card.stage === 'waiting' || card.stage === 'stuck') && <p className="login-card-title">A shared login is waiting</p>}
      {card.stage === 'stuck' && <p className="login-card-note">{card.why}</p>}
      {card.stage === 'empty' && <p className="login-card-title">This link holds no password</p>}
      {card.stage === 'gone' && (
        <>
          <p className="login-card-title">This link could not be read</p>
          <p className="login-card-note">It may be used up, or this PC offline.</p>
        </>
      )}
      {card.stage === 'ready' && (
        <form
          id={`login-card-${card.id}`}
          onSubmit={(e) => {
            e.preventDefault();
            void run(async () => {
              const r = await ops.saveCard(card.id, site, username);
              toast.show(r.note ? { kind: 'info', text: r.note } : { kind: 'info', text: 'Login saved', tone: 'ok' });
            });
          }}
        >
          <p className="login-card-title">
            {card.site ? (
              <>
                Save this login for <strong>{card.site}</strong> and let chats sign in with it?
              </>
            ) : (
              'Save this shared login and let chats sign in with it?'
            )}
          </p>
          {card.username && <p className="login-card-user">{card.username}</p>}
          {!card.site && <TextInput aria-label="Site" placeholder="Site, such as shop.example" spellCheck={false} data-testid="login-card-site" value={site} onChange={(e) => setSite(e.target.value)} />}
          {!card.username && <TextInput aria-label="Email or user name" placeholder="Email" spellCheck={false} autoComplete="off" data-testid="login-card-username" value={username} onChange={(e) => setUsername(e.target.value)} />}
          {replaces && (
            <p className="login-card-note" data-testid="login-card-replaces">
              This replaces the password saved now.
            </p>
          )}
        </form>
      )}
      {error && (
        <div className="ui-field-error" role="alert">
          {error}
        </div>
      )}
      <div className="login-card-buttons">
        {card.stage === 'stuck' && (
          <Button variant="text" data-testid="login-card-refuse" disabled={busy} onClick={() => void refuse()}>
            Discard
          </Button>
        )}
        {card.stage === 'waiting' && (
          <>
            <Button variant="text" data-testid="login-card-refuse" disabled={busy} onClick={() => void refuse()}>
              Discard
            </Button>
            <Button variant="primary" data-testid="login-card-open" disabled={busy} onClick={() => void run(() => ops.openImport(card.id))}>
              Open
            </Button>
          </>
        )}
        {card.stage === 'ready' && (
          <>
            <Button variant="text" data-testid="login-card-refuse" disabled={busy} onClick={() => void refuse()}>
              Don't save
            </Button>
            <Button type="submit" form={`login-card-${card.id}`} variant="primary" data-testid="login-card-save" disabled={busy || !site.trim() || !username.trim()}>
              Save
            </Button>
          </>
        )}
        {card.stage === 'gone' && (
          <>
            <Button variant="text" data-testid="login-card-refuse" disabled={busy} onClick={() => void refuse()}>
              Dismiss
            </Button>
            <Button variant="primary" data-testid="login-card-open" disabled={busy} onClick={() => void run(() => ops.openImport(card.id))}>
              Try again
            </Button>
          </>
        )}
        {card.stage === 'empty' && (
          <>
            <Button variant="text" data-testid="login-card-refuse" disabled={busy} onClick={() => void refuse()}>
              Dismiss
            </Button>
            <Button
              variant="primary"
              data-testid="login-card-type"
              disabled={busy}
              onClick={() => {
                typeIt(card);
                void refuse();
              }}
            >
              Type it in
            </Button>
          </>
        )}
      </div>
    </section>
  );
}
