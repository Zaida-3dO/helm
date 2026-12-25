// The recap's one-line summary, e.g. "5 of 6 done · 3 files edited · 2 pictures".

import { stepsDone } from './checklist.ts';
import { pictureCount, type Recap } from './recap.ts';

export const filesEdited = (n: number): string => `${n} ${n === 1 ? 'file' : 'files'} edited`;

export function recapLine(recap: Recap): string {
  const parts: string[] = [];
  if (recap.checklist) parts.push(`${stepsDone(recap.checklist)} of ${recap.checklist.length} done`);
  if (recap.files > 0) parts.push(filesEdited(recap.files));
  const pictures = pictureCount(recap);
  if (pictures > 0) parts.push(`${pictures} ${pictures === 1 ? 'picture' : 'pictures'}`);
  return parts.join(' · ');
}
