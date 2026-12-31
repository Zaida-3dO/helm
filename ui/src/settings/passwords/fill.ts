// What the Passwords page is asked to open with filled in (a chat asked for a login to be added).

export interface PasswordFill {
  site: string;
  username: string;
}

let pending: PasswordFill | null = null;
const listeners = new Set<() => void>();

/** Ask for the add form to hold these; the user types the password. */
export function requestPasswordFill(fill: PasswordFill): void {
  pending = fill;
  for (const l of [...listeners]) l();
}

/** The waiting fill, once. */
export function takePasswordFill(): PasswordFill | null {
  const f = pending;
  pending = null;
  return f;
}

export function onPasswordFill(l: () => void): () => void {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
}
