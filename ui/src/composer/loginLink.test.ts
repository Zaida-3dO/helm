import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { pasteLinks, PLACEHOLDER, redactLinks } from './loginLink.ts';

const table = JSON.parse(readFileSync(new URL('./loginLink.examples.json', import.meta.url), 'utf8')) as {
  placeholder: string;
  matches: { name: string; text: string; redacted: string; links: string[] }[];
  misses: { name: string; text: string }[];
};

test('the shared examples', () => {
  assert.equal(table.placeholder, PLACEHOLDER);
  for (const row of table.matches) assert.deepEqual(redactLinks(row.text), { text: row.redacted, links: row.links }, row.name);
  for (const row of table.misses) assert.equal(redactLinks(row.text), null, row.name);
});

test('a link behind a label in pasted HTML is kept too', () => {
  const link = table.matches[0]!.links[0]!;
  assert.deepEqual(pasteLinks('my login', `<a href="${link}">my login</a>`), { text: `my login ${PLACEHOLDER}`, links: [link] });
  assert.equal(pasteLinks('nothing here', '<a href="https://shop.example">nothing here</a>'), null);
});
