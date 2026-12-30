// Sunny, a golden retriever puppy sitting and facing you: big soft head, hanging ears, a cream
// bib, a plumed tail that sweeps out to one side and a collar with a little ship's wheel tag.
// Drawn here, moved by pet.css.

import { Bang, Sparks, Zs, eyeState, type CreatureProps } from './shared.tsx';

const COAT = '#e2a447';
const COAT_DARK = '#c4822f';
const CREAM = '#f7ddaa';
const LINE = '#8a561c';
const NOSE = '#3a271a';

export function Retriever({ pose, blink }: CreatureProps) {
  const eyes = eyeState(pose, blink);
  const tongue = pose === 'working' || pose === 'celebrate' || pose === 'idle';
  return (
    <svg viewBox="0 0 64 64" className={`pet-svg pet-retriever pet-pose-${pose}`} aria-hidden="true" focusable="false">
      <g className="pet-all">
        <g className="pet-tail">
          <path d="M43 56 C55 58 63 49 59 38 C58 43 56 45 53 45 C55 48 50 51 43 49 Z" fill={COAT} stroke={LINE} strokeWidth="0.9" strokeLinejoin="round" />
        </g>
        <path d="M19 59 C15 46 21 33 32 33 C43 33 49 46 45 59 Z" fill={COAT} stroke={LINE} strokeWidth="0.9" />
        <ellipse cx="19.5" cy="53.5" rx="7" ry="6.5" fill={COAT} stroke={LINE} strokeWidth="0.9" />
        <ellipse cx="44.5" cy="53.5" rx="7" ry="6.5" fill={COAT} stroke={LINE} strokeWidth="0.9" />
        <path d="M24 37 C22 46 26 49 27.5 48 C28 52 31 53 32 51 C33 53 36 52 36.5 48 C38 49 42 46 40 37 Z" fill={CREAM} />
        <g className="pet-paw pet-paw-l">
          <rect x="24.2" y="45" width="6.6" height="14" rx="3.3" fill={COAT} stroke={LINE} strokeWidth="0.9" />
          <ellipse cx="27" cy="58.6" rx="4.6" ry="2.8" fill={CREAM} stroke={LINE} strokeWidth="0.9" />
        </g>
        <g className="pet-paw pet-paw-r">
          <rect x="33.2" y="45" width="6.6" height="14" rx="3.3" fill={COAT} stroke={LINE} strokeWidth="0.9" />
          <ellipse cx="37" cy="58.6" rx="4.6" ry="2.8" fill={CREAM} stroke={LINE} strokeWidth="0.9" />
        </g>
        <g className="pet-head">
          <path d="M22 35 Q32 41 42 35" fill="none" stroke="var(--accent)" strokeWidth="3" strokeLinecap="round" />
          <g fill="#eebd6c" stroke="#5e3d0c" strokeWidth="0.7">
            <circle cx="32" cy="40.6" r="2.5" />
            <path d="M32 37.4 V43.8 M28.8 40.6 H35.2 M29.8 38.4 L34.2 42.8 M34.2 38.4 L29.8 42.8" fill="none" />
            <circle cx="32" cy="40.6" r="0.9" />
          </g>
          <ellipse cx="32" cy="22" rx="14" ry="13" fill={COAT} stroke={LINE} strokeWidth="0.9" />
          <g className="pet-ear pet-ear-l">
            <path d="M22.5 12.5 C14 10.5 9.5 20 9.5 28 C9.5 34 15 35.5 17.5 31 C19.5 27 19 21 23.5 17 Z" fill={COAT_DARK} stroke={LINE} strokeWidth="0.9" strokeLinejoin="round" />
          </g>
          <g className="pet-ear pet-ear-r">
            <path d="M41.5 12.5 C50 10.5 54.5 20 54.5 28 C54.5 34 49 35.5 46.5 31 C44.5 27 45 21 40.5 17 Z" fill={COAT_DARK} stroke={LINE} strokeWidth="0.9" strokeLinejoin="round" />
          </g>
          <ellipse cx="32" cy="28.5" rx="8.6" ry="6.4" fill={CREAM} />
          <g className={`pet-eyes ${eyes}`}>
            <circle cx="26.4" cy="20.5" r="2.3" fill="var(--pet-ink)" />
            <circle cx="37.6" cy="20.5" r="2.3" fill="var(--pet-ink)" />
            <circle cx="27.1" cy="19.7" r="0.7" fill="#fff" />
            <circle cx="38.3" cy="19.7" r="0.7" fill="#fff" />
          </g>
          {pose === 'failed' && <path d="M23.5 17.8 L28.5 16 M35.5 16 L40.5 17.8" stroke={LINE} strokeWidth="1.1" strokeLinecap="round" />}
          {tongue && <path className="pet-tongue" d="M29.6 31 Q29.8 36.6 32 36.6 Q34.2 36.6 34.4 31 Z" fill="#ee7a86" stroke="#b84a5a" strokeWidth="0.6" />}
          <path d="M32 27.5 V30.4 M32 30.4 Q29.6 33 27.4 30.8 M32 30.4 Q34.4 33 36.6 30.8" fill="none" stroke={NOSE} strokeWidth="1" strokeLinecap="round" />
          <path d="M28.4 25.4 Q32 23.6 35.6 25.4 Q35 28.6 32 28.8 Q29 28.6 28.4 25.4 Z" fill={NOSE} />
        </g>
        {pose === 'waiting' && <Bang x={55} y={9} />}
        {pose === 'celebrate' && (
          <Sparks
            spots={[
              [7, 14],
              [56, 16],
              [32, 4],
              [5, 42],
              [61, 30],
              [17, 6],
            ]}
          />
        )}
        {pose === 'sleeping' && <Zs x={47} y={13} />}
      </g>
      {pose === 'failed' && (
        <g className="pet-cloud" fill="#9aa3ad">
          <circle cx="51" cy="9" r="3.6" />
          <circle cx="55.5" cy="7" r="4.4" />
          <circle cx="60" cy="9.5" r="3.2" />
          <rect x="49" y="9" width="14" height="4.4" rx="2.2" />
        </g>
      )}
    </svg>
  );
}
