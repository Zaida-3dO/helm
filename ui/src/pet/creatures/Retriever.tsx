// Sunny, a grown golden retriever seen from the side, standing and facing right: one flowing
// outline from the plumed tail over the back to a soft muzzle, a floppy ear, a feathered chest and
// a red collar with a little ship's wheel tag. Drawn here, moved by pet.css.

import { Bang, Sparks, Zs, eyeState, type CreatureProps } from './shared.tsx';

const COAT = '#dd9a3c';
const COAT_DARK = '#b97526';
const COAT_LIGHT = '#ebb45a';
const CREAM = '#f3d49b';
const LINE = '#7d4c17';
const NOSE = '#33221a';

const PLUME = 'M17 35.200C13.800 34.400 12.600 30.600 11.700 26.600C10.400 21.200 7 17.800 2.200 17.800C3 20.800 1 23.800 1 27.400C1.900 28.200 3 28.200 3.900 27.800C2.500 30.800 2.800 34 4.200 35.800C5.200 36 6.200 35.700 7 35.100C6.400 38.400 7.800 41 9.800 42C10.800 42 11.500 41.600 12.100 41C13.500 42.200 15.800 41.800 17.500 40Z';
const DROOPED = 'M14 35.800C8.500 35.500 4.200 38.800 2.900 44C2 48 2.400 52 0.800 56.200C3.200 55.700 4.100 54.400 4.300 52.600C5 53.200 5.900 53 6.600 52.400C5.700 49.800 6 47.200 7 45C8 43 9.500 42 12 42Z';
const FRINGE = 'M2.400 21.500C1.800 23.500 1 25.400 1 27.400C1.900 28.200 3 28.200 3.900 27.800C2.500 30.800 2.800 34 4.200 35.800C5.200 36 6.200 35.700 7 35.100C6.400 38.400 7.800 41 9.800 42C10.800 42 11.500 41.600 12.100 41C13 41.800 14 41.900 15 41.600C9 38 4.200 30 2.400 21.500Z';
const FRINGE_DROOPED = 'M5 40C3 43 2.800 47 2.500 50C2.200 52.500 1.800 54 0.800 56.200C3.200 55.700 4.100 54.400 4.300 52.600C5 53.200 5.900 53 6.600 52.400C4.800 49 4 45 5 40Z';

const BODY =
  'M11.500 36.800C15 33 21 33.200 26.500 34.500C31 35.500 33.800 34 35.500 30.500L47 33C49.800 34.600 52.600 37.400 52 40.200C52.600 42.800 50.800 45.600 47.800 46C45 48.200 41 47.800 37 47C32.500 46 28.500 45.600 25.500 46.800C22.500 48.200 20 50 19 52.500C18.200 54.500 18 55.800 18.800 56.800C21.500 57.400 21.800 60 18.800 60L13.500 60C11.200 60 10.800 58.400 11.500 57C12.400 55 12 52.800 11.600 51C11 48 8.300 46.500 8.300 42C8.300 39.600 9.600 38.200 11.500 36.800Z';
const HEAD =
  'M33.500 34C35.800 29.800 34 26 34.200 21C34.500 14.800 39 10.800 44.500 10.800C49.800 10.800 53.200 13.500 54.300 17.500C54.800 19.300 56.200 20 58.800 20.200C62 20.500 63.400 22.800 63 25.600C62.500 28.800 59.400 31 55.400 31.200C52.600 31.400 50.800 31.800 50 34C49.400 35.600 49.200 36.200 48.600 37L40 40Z';

const FRONT_LEG = 'M39 40C39 45 40.600 49 40.600 53C40.600 55.500 39.700 56.800 39.900 58.200C40.100 59.500 41.100 60 42.600 60L47 60C49.600 60 48.800 57 46 56.400C45.600 53 46 49 47.800 45L48.500 40Z';
/** The same leg raised and bent at the wrist, for asking. */
const LIFTED_LEG = 'M39 40C39.500 45 42.500 49 47.500 50C50 50.500 51.500 51.500 51.800 53.800C52.200 56.800 55.200 57.200 56.400 55C57.600 52.800 57 49.800 54.800 48.200C52 46.500 49.500 44.500 48.500 40Z';

const FAR_HIND = 'M20 42C26 44 25.500 50 24.200 53C23.400 55 23.800 56.400 25.200 57.200C28.200 57.600 28.600 60 25.600 60L21.600 60C19.400 60 19.400 58 20 56.500C20.600 54 18.500 51 18.500 47Z';
const FAR_FRONT = 'M44 40C45 46 46.200 50 46.200 55C46.200 58 46.600 60 49 60L52 60C55 60 54.600 57.200 51.800 56.600C51.200 52 51.600 46 52 41Z';

export function Retriever({ pose, blink }: CreatureProps) {
  const eyes = eyeState(pose, blink);
  const tail = pose === 'failed' ? DROOPED : PLUME;
  const leg = pose === 'waiting' ? LIFTED_LEG : FRONT_LEG;
  // The parts that make up the outline are drawn twice, as thick lines and then as fills on top,
  // so the lines between them vanish and the dog reads as one shape, also while a part moves.
  const silhouette = (
    <>
      <g className="pet-tail">
        <path d={tail} />
      </g>
      <path d={BODY} />
      <path d={leg} />
      <g className="pet-head">
        <path d={HEAD} />
      </g>
    </>
  );
  return (
    <svg viewBox="0 0 64 64" className={`pet-svg pet-retriever pet-pose-${pose}`} aria-hidden="true" focusable="false">
      <g className="pet-all">
        <g fill={COAT_DARK} stroke={LINE} strokeWidth="0.8" strokeLinejoin="round">
          <path d={FAR_HIND} />
          <path d={FAR_FRONT} />
        </g>
        <g fill={LINE} stroke={LINE} strokeWidth="1.6" strokeLinejoin="round">
          {silhouette}
        </g>
        <g fill={COAT}>{silhouette}</g>

        <g className="pet-tail">
          {/* the lighter feathering along the tail's underside */}
          <path d={pose === 'failed' ? FRINGE_DROOPED : FRINGE} fill={COAT_LIGHT} />
        </g>
        <g fill="none" stroke={COAT_DARK} strokeWidth="0.8" strokeLinecap="round">
          <path d="M19.500 38.500C24.500 40.500 25.500 45 22.500 48.500" />
          <path d="M39.400 43C39.500 45.200 40 46.600 40.400 48" />
          <path d="M15.200 58.200V59.600M17.200 58.200V59.600" />
          <path d={pose === 'waiting' ? 'M53.600 55.400L54.200 56.600M55.400 54L56.400 54.900' : 'M43.800 58.200V59.600M45.900 58.200V59.600'} />
        </g>
        {/* the feathered chest */}
        <path d="M48 33.700C50.300 35.200 52.600 37.600 52 40.200C52.600 42.800 50.800 45.600 47.800 46C47.400 47.400 45.400 47.400 44.800 45.800C43.200 46.200 41.800 45.200 42 43.600C40.600 43.200 40.400 42 41 41.400C44.800 40 47.200 37.500 48 33.700Z" fill={CREAM} />

        <g className="pet-head">
          {/* the muzzle: its outer edge is the head's own */}
          <path d="M54.800 19C55.800 19.900 57 20.100 58.800 20.200C62 20.500 63.400 22.800 63 25.600C62.500 28.800 59.400 31 55.400 31.200C52.600 31.400 50.800 31.800 50 34C47.500 31.500 46.800 27.500 49.500 25.200C52.200 23.200 53.800 21.500 54.800 19Z" fill={CREAM} />
          <path d="M34.800 29.200C38 35.800 45 37.600 49.600 34.200" fill="none" stroke="var(--accent)" strokeWidth="2.8" strokeLinecap="round" />
          <g fill="#f2c45f" stroke="#6b4610" strokeWidth="0.55">
            <circle cx="45" cy="38.4" r="1.8" />
            <path d="M45 36.600V40.200M43.200 38.400H46.800M43.700 37.100L46.300 39.700M46.300 37.100L43.700 39.700" fill="none" />
            <circle cx="45" cy="38.4" r="0.55" />
          </g>
          {(pose === 'working' || pose === 'celebrate') && (
            <path d="M55.200 29C54.600 33 56.200 35.600 58 34.800C59.800 34 59.600 30.800 59 28.600Z" fill="#ee7a86" stroke="#b84a5a" strokeWidth="0.5" strokeLinejoin="round" />
          )}
          {/* a smile, turned down after a failure */}
          <path d={pose === 'failed' ? 'M61.600 25C61.400 27.800 57.500 26.400 55 29' : 'M61.600 25C61.800 28.200 57 30 53.600 27.400'} fill="none" stroke={NOSE} strokeWidth="0.8" strokeLinecap="round" />
          <path d="M59.400 21.200C61.200 20.300 64 21.400 63.700 23.300C63.400 25.200 61.600 25.900 60.400 24.900C59.200 23.900 58.400 21.900 59.400 21.200Z" fill={NOSE} />
          <g className="pet-ear pet-ear-l">
            <path d="M43.500 13.200C39 11.600 35.300 15.200 34.600 20.500C34 25 31.800 28 32.900 30.800C34 33.400 37.600 33.600 39.900 32C42 30.400 42 27.400 43 24.800C44.200 21.800 46.600 20 46.600 17C46.600 14.800 45.400 13.800 43.500 13.200Z" fill={COAT_DARK} stroke={LINE} strokeWidth="0.6" strokeLinejoin="round" />
          </g>
          {pose === 'sleeping' ? (
            <path d="M47.400 19.200Q49.400 21 51.400 19.200" fill="none" stroke={NOSE} strokeWidth="0.9" strokeLinecap="round" />
          ) : pose === 'failed' ? (
            // Heavy lids: only the lower half of the eye shows under a drooping line.
            <g className={`pet-eyes ${blink ? 'shut' : ''}`}>
              <path d="M47.500 20.100L51.200 18.600C51.900 21.400 48.400 22.400 47.500 20.100Z" fill="var(--pet-ink)" />
              <path d="M46.800 20.400L51.800 18.300" fill="none" stroke={NOSE} strokeWidth="0.7" strokeLinecap="round" />
            </g>
          ) : (
            <g className={`pet-eyes ${eyes}`}>
              <circle cx="49.4" cy="19" r="1.9" fill="var(--pet-ink)" />
              <circle cx="50" cy="18.3" r="0.65" fill="#fff" />
            </g>
          )}
          <path d={pose === 'failed' ? 'M47.400 16.400Q49.600 16.200 51.200 14.800' : 'M47.500 15.600Q49.400 14.400 51.300 15.400'} fill="none" stroke={COAT_DARK} strokeWidth="0.9" strokeLinecap="round" />
        </g>
        {pose === 'waiting' && <Bang x={29} y={13} />}
        {pose === 'celebrate' && (
          <Sparks
            spots={[
              [12, 9],
              [58, 8],
              [30, 6],
              [3, 46],
              [60, 42],
              [22, 22],
            ]}
          />
        )}
        {pose === 'sleeping' && <Zs x={53} y={12} />}
      </g>
      {pose === 'failed' && (
        <g className="pet-cloud" fill="#9aa3ad">
          <circle cx="22" cy="13" r="3.8" />
          <circle cx="27" cy="11" r="4.6" />
          <circle cx="32.5" cy="13.5" r="3.4" />
          <rect x="20" y="13" width="15" height="4.6" rx="2.3" />
        </g>
      )}
    </svg>
  );
}
