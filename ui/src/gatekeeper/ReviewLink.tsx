// The "(Review)" link after an "Answered for you" transcript row. On a row that names a record
// it opens the decision card below the row; on any other it opens Settings → Gatekeeper, where
// the review list and the History wait.

import { SETTINGS_DIALOG } from '../settings/index.ts';
import { requestPane } from '../settings/registry.ts';
import { useShell, type ShellController } from '../shell/context.ts';

export const GATEKEEPER_PANE = 'gatekeeper';

/** What the link does when it has no card of its own to open: Settings → Gatekeeper. */
export function openGatekeeperSettings(shell: ShellController): void {
  requestPane(GATEKEEPER_PANE);
  shell.openDialog(SETTINGS_DIALOG);
}

interface GatekeeperReviewLinkProps {
  /** With one, the click runs it (the row's card toggles) instead of opening Settings. */
  onClick?: () => void;
  /** Whether that click opens the card; carried as `aria-expanded` when there is an onClick. */
  expanded?: boolean;
}

export function GatekeeperReviewLink({ onClick, expanded }: GatekeeperReviewLinkProps = {}) {
  const shell = useShell();
  return (
    <button
      type="button"
      className="gk-review-link"
      data-testid="gate-review-link"
      aria-expanded={onClick ? expanded : undefined}
      onClick={onClick ?? (() => openGatekeeperSettings(shell))}
    >
      Review
    </button>
  );
}