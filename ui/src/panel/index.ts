// The side panel's public surface. Import from here, not from the files.
// The built-in kinds (file tabs, the Files slot) register themselves on import.
import './viewer/kinds.tsx';
import './changes/register.tsx';
import './vault/kind.tsx';
import './context/register.tsx';
import './turns/register.tsx';
import '../tasks/register.tsx';
import '../settings/vaults/index.tsx';
import '../pr/register.tsx';
import '../library/register.tsx';
export { SidePanel } from './SidePanel.tsx';
export type { SidePanelProps } from './SidePanel.tsx';
export {
  isPanelVisible,
  openInPanel,
  panelStore,
  registerPanelKind,
  registerPanelSlot,
  showSlot,
  togglePanel,
} from './registry.ts';
export type { PanelKind, PanelSlot, TabContext } from './registry.ts';
export type { CloseReason, Intent, PanelTab, SlotId } from './model.ts';
export { gateTarget, handleLink, registerLinkRoute, registerWebRoute } from './links.ts';
export { applyPanelOpen } from './push.ts';
export type { PanelOpenDeps } from './push.ts';
export type { GateResult, LinkContext, LinkOutcome } from './links.ts';
