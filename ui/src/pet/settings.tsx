// Settings → Appearance → Desktop pet. Adds its section to the pane through the pane's registry,
// so the Appearance pane itself does not change. Every control saves at once (usePref).

import { useEffect, useState } from 'react';
import { AppearanceSection, registerAppearanceSection } from '../settings/index.ts';
import { usePref } from '../settings/appearance/usePref.ts';
import { useShell } from '../shell/context.ts';
import { Checkbox, Segmented, SettingRow } from '../ui/index.ts';
import { Creature, useMayMove } from './Creature.tsx';
import { customName, parsePet, PET_KINDS, type BuiltinPet, type PetKind, type PetPref, type PetSize } from './model.ts';
import './pet.css';

const NAMES: Record<BuiltinPet, { name: string; what: string }> = {
  puffin: { name: 'Pip', what: 'puffin' },
  crab: { name: 'Dock', what: 'hermit crab' },
  lantern: { name: 'Glim', what: 'lantern' },
  retriever: { name: 'Sunny', what: 'golden retriever' },
};

const label = (kind: PetKind): string => {
  const own = customName(kind);
  return own ?? `${NAMES[kind as BuiltinPet].name}, the ${NAMES[kind as BuiltinPet].what}`;
};

/** Walking is offered where the host can do it. */
const WINDOWS = typeof navigator !== 'undefined' && navigator.userAgent.includes('Windows');

/** What is stored: the choices, and the spot the window was left at (the host keeps that one). */
export function petToStored(p: PetPref): unknown {
  const { enabled, kind, size, bubble, second, roams, position } = p;
  return { enabled, kind, size, bubble, second, roams, ...(position ? { position } : {}) };
}

/** The names of the pets in the profile folder, read when the pane opens. */
function useOwnPets(): string[] {
  const { api } = useShell();
  const [names, setNames] = useState<string[]>([]);
  useEffect(() => {
    let live = true;
    api<{ names?: unknown } | null>('pet_custom_list', {})
      .then((v) => live && Array.isArray(v?.names) && setNames(v.names.filter((n): n is string => typeof n === 'string')))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [api]);
  return names;
}

/** One card per choice; `null` is the "none" card. */
function Cards({ name, prefix, kinds, chosen, moving, onChoose }: { name: string; prefix: string; kinds: (PetKind | null)[]; chosen: PetKind | null; moving: boolean; onChoose: (kind: PetKind | null) => void }) {
  const { api } = useShell();
  return (
    <div className="pet-cards" role="radiogroup" aria-label={name} data-pet-motion={moving ? 'on' : 'off'}>
      {kinds.map((kind) => (
        <button
          key={kind ?? 'none'}
          type="button"
          role="radio"
          aria-checked={chosen === kind}
          className="ui-tile pet-card"
          data-testid={`${prefix}-${kind ?? 'none'}`}
          onClick={() => onChoose(kind)}
        >
          <span className="pet-preview">{kind && <Creature api={api} kind={kind} pose="idle" blink={false} />}</span>
          <span>{kind ? label(kind) : 'None'}</span>
        </button>
      ))}
    </div>
  );
}

function PetSection() {
  const [pet, setPet] = usePref<PetPref>('desktopPet', parsePet, petToStored);
  const moving = useMayMove();
  const patch = (p: Partial<PetPref>) => setPet({ ...pet, ...p });
  const own = useOwnPets();
  const kinds: PetKind[] = [...PET_KINDS, ...own.map((n): PetKind => `custom:${n}`)];
  return (
    <AppearanceSection id="pet" title="Desktop pet">
      <SettingRow
        title="Show pet"
        description="A small companion that sits on your desktop and reacts to your chats. Click it to jump to what needs you. It rests when motion is reduced."
        testId="setting-pet"
      >
        <Checkbox data-testid="pet-toggle" checked={pet.enabled} onChange={(enabled) => patch({ enabled })} />
      </SettingRow>
      <SettingRow
        title="Companion"
        description="Pip, Dock, Glim, Sunny, or your own: a folder in pets inside Helm's profile folder with idle.png, and working, waiting, celebrate, failed or sleeping pictures if you like."
        testId="setting-pet-kind"
      >
        <Cards name="Companion" prefix="pet-kind" kinds={kinds} chosen={pet.kind} moving={moving} onChoose={(kind) => kind && patch({ kind })} />
      </SettingRow>
      <SettingRow title="Second companion" description="Another one beside the first. It stays away while the first walks around." testId="setting-pet-second">
        <Cards name="Second companion" prefix="pet-second" kinds={[null, ...kinds]} chosen={pet.second} moving={moving} onChoose={(second) => patch({ second })} />
      </SettingRow>
      {WINDOWS && (
        <SettingRow
          title="Walks around the screen"
          description="The first companion wanders along the bottom of your screens and can be picked up and thrown. It has no speech bubble and one size; right-click it for these settings."
          testId="setting-pet-roams"
        >
          <Checkbox data-testid="pet-roams-toggle" checked={pet.roams} onChange={(roams) => patch({ roams })} />
        </SettingRow>
      )}
      <SettingRow title="Size" description="How big the companion is on the desktop." testId="setting-pet-size">
        <Segmented<PetSize>
          label="Size"
          testId="pet-size"
          value={pet.size}
          options={[
            { value: 's', label: 'Small' },
            { value: 'm', label: 'Medium' },
            { value: 'l', label: 'Large' },
          ]}
          onChange={(size) => patch({ size })}
        />
      </SettingRow>
      <SettingRow title="Speech bubble" description="Say how many chats need you, or have finished, above the companion." testId="setting-pet-bubble">
        <Checkbox data-testid="pet-bubble-toggle" checked={pet.bubble} onChange={(bubble) => patch({ bubble })} />
      </SettingRow>
    </AppearanceSection>
  );
}

registerAppearanceSection('pet', 50, () => <PetSection />);
