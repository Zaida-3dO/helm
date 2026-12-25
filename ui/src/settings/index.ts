// Settings frame entry. Each area imports `registerSettingsPane` from './registry.ts' in its own
// pane module and add one side-effect import line below.
export { registerSettingsPane, requestPane, settingsPanes } from './registry.ts';
export { SettingsDialog, SETTINGS_DIALOG } from './SettingsDialog.tsx';
export { AppearanceSection, registerAppearanceSection } from './appearance/AppearancePane.tsx';
