// One creature by kind (drawn, or the user's own pictures), and the two small hooks that bring it to life: whether it may move, and
// when its eyes blink. Shared by the pet window and the settings previews.

import { useEffect, useState } from 'react';
import type { Api } from '../api/client.ts';
import { mayMove, onMotionChange } from '../shell/motion.ts';
import { Crab } from './creatures/Crab.tsx';
import { Lantern } from './creatures/Lantern.tsx';
import { Puffin } from './creatures/Puffin.tsx';
import { Retriever } from './creatures/Retriever.tsx';
import { customName, pictureFor, type PetKind, type PetPictures, type Pose } from './model.ts';

export function Creature({ api, kind, pose, blink }: { api: Api; kind: PetKind; pose: Pose; blink: boolean }) {
  const name = customName(kind);
  if (name !== null) return <Custom api={api} name={name} pose={pose} />;
  if (kind === 'retriever') return <Retriever pose={pose} blink={blink} />;
  if (kind === 'crab') return <Crab pose={pose} blink={blink} />;
  if (kind === 'lantern') return <Lantern pose={pose} blink={blink} />;
  return <Puffin pose={pose} blink={blink} />;
}

/** The user's own pictures, read by the host. A folder that is gone shows the puffin. */
function Custom({ api, name, pose }: { api: Api; name: string; pose: Pose }) {
  const moving = useMayMove();
  const [read, setRead] = useState<{ name: string; pictures: PetPictures | null } | null>(null);
  useEffect(() => {
    let live = true;
    api<PetPictures | null>('pet_custom', { name })
      .then((pictures) => live && setRead({ name, pictures: pictures?.idle ? pictures : null }))
      .catch(() => live && setRead({ name, pictures: null }));
    return () => {
      live = false;
    };
  }, [api, name]);
  if (read?.name !== name) return null;
  if (!read.pictures) return <Puffin pose={pose} blink={false} />;
  return <img className={`pet-svg pet-custom pet-pose-${pose}`} src={pictureFor(read.pictures, pose, moving)} alt="" draggable={false} />;
}

/** True while decoration may move; follows the quiet level, reduced motion and the slow-display mode. */
export function useMayMove(): boolean {
  const [moving, setMoving] = useState(mayMove);
  useEffect(() => {
    setMoving(mayMove());
    return onMotionChange(() => setMoving(mayMove()));
  }, []);
  return moving;
}

/** The eyes shut for 120 ms every 4 to 7 seconds while `active`. */
export function useBlink(active: boolean): boolean {
  const [shut, setShut] = useState(false);
  useEffect(() => {
    if (!active) {
      setShut(false);
      return;
    }
    let timer: ReturnType<typeof setTimeout> | undefined;
    let alive = true;
    const wait = () => {
      timer = setTimeout(() => {
        setShut(true);
        timer = setTimeout(() => {
          setShut(false);
          if (alive) wait();
        }, 120);
      }, 4000 + Math.random() * 3000);
    };
    wait();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [active]);
  return shut;
}

