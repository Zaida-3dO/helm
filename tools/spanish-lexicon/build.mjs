// Builds the Spanish word-form lexicon the app embeds (host/crates/spanish/data/es-lexicon.tsv.gz)
// and its NOTICE.md. Run by hand when the list should change; it is not part of any build.
//
//   node tools/spanish-lexicon/build.mjs [--cache <folder>] [--top 10000]
//
// Sources (downloaded into the cache folder when not already there):
//   - the English Wiktionary Spanish extract from kaikki.org (CC BY-SA 4.0): forms, lemmas, glosses;
//   - the Spanish subtitle frequency list of the FrequencyWords project (CC BY-SA 4.0): ranking.
//
// Output rows: form <TAB> lemma <TAB> rank <TAB> gloss. The gloss is only on the lemma's own row.
//
// The hand-written host/crates/spanish/data/es-overrides.tsv (form <TAB> lemma <TAB> gloss) is read
// too: a form it names counts only towards its lemma when the lemmas are ranked, and a lemma it names
// is kept even when the dictionary only lists it as a form of another word. The app applies the same
// file again when it reads the list, so a fix to a form or a gloss needs no rebuild.

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import zlib from 'node:zlib';
import { Readable } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const dataDir = path.resolve(here, '../../host/crates/spanish/data');

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : fallback;
};
const cache = opt('cache', path.join(os.tmpdir(), 'helm-es-lexicon'));
const TOP = Number(opt('top', '10000'));

const SOURCES = {
  kaikki: {
    url: 'https://kaikki.org/dictionary/Spanish/kaikki.org-dictionary-Spanish.jsonl',
    file: 'kaikki-es.jsonl',
  },
  freq: {
    url: 'https://raw.githubusercontent.com/hermitdave/FrequencyWords/master/content/2018/es/es_50k.txt',
    file: 'es_50k.txt',
  },
};

async function fetchTo(src) {
  const file = path.join(cache, src.file);
  if (fs.existsSync(file)) return file;
  fs.mkdirSync(cache, { recursive: true });
  console.log(`downloading ${src.url}`);
  const res = await fetch(src.url);
  if (!res.ok || !res.body) throw new Error(`${src.url}: ${res.status}`);
  const part = `${file}.part`;
  await pipeline(Readable.fromWeb(res.body), fs.createWriteStream(part));
  fs.renameSync(part, file);
  return file;
}

const WORD = /^[\p{L}]+$/u;
// Parts of speech that are not words a learner reads in a chat.
const SKIP_POS = new Set([
  'name', 'prefix', 'suffix', 'infix', 'circumfix', 'phrase', 'proverb', 'symbol',
  'character', 'punct', 'abbrev', 'letter',
]);
// Tags on a `forms` entry or a sense that mark something a learner should not be taught as a form:
// old, rare, regional or misspelt variants.
const SKIP_FORM_TAGS = new Set([
  'romanization', 'table-tags', 'inflection-template', 'class', 'multiword-construction',
  'obsolete', 'archaic', 'rare', 'dialectal', 'nonstandard', 'misspelling',
  'alternative', 'with-voseo', 'voseo', 'vos-form', 'proscribed',
]);

function shortGloss(text) {
  if (!text) return '';
  let g = text.split(/[;\n]/)[0].replace(/\s+/g, ' ').trim();
  g = g.replace(/^\([^)]*\)\s*/, '').replace(/\.$/, '');
  if (g.length > 40) {
    const cut = g.slice(0, 40);
    const sp = cut.lastIndexOf(' ');
    g = sp > 20 ? cut.slice(0, sp) : cut;
  }
  // Never leave a bracket open.
  if ((g.match(/\(/g) ?? []).length > (g.match(/\)/g) ?? []).length) g = g.slice(0, g.lastIndexOf('(')).trim();
  g = g.replace(/[,\s]+$/, '');
  return g.replace(/\t/g, ' ');
}

// Senses that describe how a word is used rather than what it means: never a gloss.
const NOT_A_GLOSS = /^(used |form of|apocopic|(\w+ )?senses\b|substitutes|prepositional form)/i;
// The same for the card's list of meanings, which is stricter: a note that names the part of speech
// ("a pronoun used with…") is not a meaning a learner wants in a card.
const NOT_A_SENSE = /^(used |form of|apocopic|(\w+ )?senses\b|substitutes|prepositional form|(a|an|the)?\s*(pronoun|reflexive|reciprocal|article|preposition|conjunction|suffix|prefix|abbrev|contraction)\b)|\bpronoun\b/i;

// Which part of speech gives a word its gloss when it has several (small words first; an adverb
// before the rarer conjunction or interjection reading of the same word, as in "bien").
const POS_ORDER = ['article', 'det', 'pron', 'prep', 'contraction', 'adv', 'conj', 'num', 'intj', 'noun', 'verb', 'adj', 'particle'];
const posRank = (p, word) => {
  // A word that looks like an infinitive is a verb first.
  if (p === 'verb' && /[aeiíá]r$/.test(word)) return -1;
  const i = POS_ORDER.indexOf(p);
  return i < 0 ? POS_ORDER.length : i;
};

const lemmas = new Map(); // lemma -> { gloss, pos, forms: Set, senses: [], gender, formTags: Map }
const formOf = new Map(); // form -> Set(lemma), from entries that only say "form of X"

// What an inflected form is, in plain words: who and when ("we, present"), or what kind of form.
const PERSON = { 'first-person': ['I', 'we'], 'second-person': ['you', 'you all'], 'third-person': ['he, she or it', 'they'] };
// The tags come one word each ("imperfect", "subjunctive"), so the tense is put back together.
function tenseOf(t) {
  const sub = t.has('subjunctive') ? ' subjunctive' : '';
  for (const w of ['present', 'preterite', 'imperfect', 'future', 'conditional']) if (t.has(w)) return w + sub;
  if (t.has('imperative')) return 'imperative';
  return null;
}
const PLAIN_EXTRA = ['plural', 'singular', 'comparative', 'superlative', 'masculine', 'feminine', 'neuter'];
function formDesc(tags) {
  const t = new Set(tags);
  const plural = t.has('plural');
  let subj = null;
  for (const p of Object.keys(PERSON)) if (t.has(p)) subj = PERSON[p][plural ? 1 : 0];
  const tense = tenseOf(t);
  const parts = [];
  if (subj) parts.push(subj);
  else if (t.has('participle')) parts.push('past participle');
  else if (t.has('gerund')) parts.push('gerund');
  if (tense) parts.push(tense);
  if (!parts.length) for (const x of PLAIN_EXTRA) if (t.has(x)) parts.push(x);
  // A person without a tense or a form kind is a tag leftover ("they" for an infinitive): no note.
  if (subj && !tense && !t.has('participle') && !t.has('gerund')) return '';
  return parts.slice(0, 3).join(', ');
}

function addForm(form, lemma) {
  if (form === lemma || !WORD.test(form)) return;
  let set = formOf.get(form);
  if (!set) formOf.set(form, (set = new Set()));
  set.add(lemma);
}

async function readKaikki(file) {
  const rl = readline.createInterface({ input: fs.createReadStream(file), crlfDelay: Infinity });
  let n = 0;
  for await (const line of rl) {
    if (!line) continue;
    n++;
    if (n % 200000 === 0) console.log(`  ${n} entries read`);
    let e;
    try {
      e = JSON.parse(line);
    } catch {
      continue;
    }
    if (e.lang_code !== 'es' || typeof e.word !== 'string' || SKIP_POS.has(e.pos)) continue;
    const word = e.word;
    if (!WORD.test(word) || word !== word.toLowerCase()) continue;
    const senses = e.senses ?? [];
    // Contractions are kept for "al" and "del"; the old and rare ones are not words to learn.
    if (e.pos === 'contraction' && senses.every((s) => (s.tags ?? []).some((t) => SKIP_FORM_TAGS.has(t)))) continue;
    // Forms with an attached pronoun (dámelo) are left to the app, which strips pronouns itself.
    const usable = senses.filter(
      (s) => !(s.tags ?? []).some((t) => SKIP_FORM_TAGS.has(t)) && !/combined with/.test((s.glosses ?? []).join(' ')),
    );
    const pointers = usable.flatMap((s) => (s.form_of ?? []).concat(s.alt_of ?? [])).map((f) => f.word);
    // Senses that define the word itself, leaving out the sense that names a letter.
    const own = senses.filter(
      (s) => !s.form_of && !s.alt_of && !/^The (name of the|\w+ letter)/.test(s.glosses?.[0] ?? ''),
    );
    if (own.length === 0) {
      for (const lemma of pointers) if (typeof lemma === 'string') addForm(word, lemma.toLowerCase());
      continue;
    }
    let entry = lemmas.get(word);
    if (!entry) {
      lemmas.set(word, (entry = { gloss: '', pos: '', forms: new Set(), senses: [], gender: '', formTags: new Map() }));
    }
    const meaning = own.find((s) => !NOT_A_GLOSS.test(s.glosses?.[0] ?? ''));
    const gloss = shortGloss(meaning?.glosses?.[0] ?? '');
    if (gloss && (!entry.gloss || posRank(e.pos, word) < posRank(entry.pos, word))) {
      entry.gloss = gloss;
      entry.pos = e.pos;
    }
    // The card's three meanings and the noun's gender: the first senses that define the word.
    for (const s of own) {
      if (entry.senses.length >= 3) break;
      const g = shortGloss(s.glosses?.[0] ?? '');
      if (g && !NOT_A_SENSE.test(g) && !entry.senses.includes(g)) entry.senses.push(g);
    }
    if (!entry.gender) {
      const tagged = own.find((s) => (s.tags ?? []).some((t) => t === 'feminine' || t === 'masculine'));
      const gender = (tagged?.tags ?? []).find((t) => t === 'feminine' || t === 'masculine');
      if (gender) entry.gender = gender;
      else {
        const arg = e.head_templates?.find((t) => t.name === 'es-noun')?.args?.['1'];
        if (arg === 'f') entry.gender = 'feminine';
        else if (arg === 'm') entry.gender = 'masculine';
      }
    }
    for (const f of e.forms ?? []) {
      const tags = f.tags ?? [];
      // Forms with a pronoun attached (dámelo) are left to the app, which strips pronouns itself.
      if (tags.some((t) => SKIP_FORM_TAGS.has(t) || t.startsWith('object-'))) continue;
      if (typeof f.form === 'string') {
        const form = f.form.toLowerCase();
        entry.forms.add(form);
        if (tags.length) {
          let set = entry.formTags.get(form);
          if (!set) entry.formTags.set(form, (set = new Set()));
          for (const t of tags) set.add(t);
        }
      }
    }
  }
  console.log(`  ${n} entries read, ${lemmas.size} lemmas, ${formOf.size} form pointers`);
}

function readFrequencies(file) {
  const out = [];
  for (const line of fs.readFileSync(file, 'utf8').split(/\r?\n/)) {
    const [w, c] = line.trim().split(/\s+/);
    if (w && c && WORD.test(w)) out.push([w.toLowerCase(), Number(c)]);
  }
  return out;
}

function readOverrides() {
  const out = new Map(); // form -> { lemma, gloss }
  for (const line of fs.readFileSync(path.join(dataDir, 'es-overrides.tsv'), 'utf8').split(/\r?\n/)) {
    if (!line || line.startsWith('#')) continue;
    const [form, lemma, gloss = ''] = line.split('\t');
    if (form && lemma) out.set(form, { lemma, gloss });
  }
  return out;
}

const kaikkiFile = await fetchTo(SOURCES.kaikki);
const freqFile = await fetchTo(SOURCES.freq);
await readKaikki(kaikkiFile);
const freq = readFrequencies(freqFile);
const overrides = readOverrides();
for (const { lemma } of overrides.values()) {
  if (!lemmas.has(lemma)) {
    lemmas.set(lemma, { gloss: '', pos: '', forms: new Set(), senses: [], gender: '', formTags: new Map() });
  }
}

// The forms each lemma's own entry lists, by form (conjugations the pointer entries may not name).
const listed = new Map();
for (const [lemma, e] of lemmas) {
  for (const f of e.forms) {
    if (f === lemma || !WORD.test(f)) continue;
    let s = listed.get(f);
    if (!s) listed.set(f, (s = new Set()));
    s.add(lemma);
  }
}

// A lemma's weight is the frequency of all its forms; a form that could belong to several lemmas
// shares its count between them.
const weight = new Map();
for (const [w, c] of freq) {
  // A word that is a dictionary form itself (casa) keeps all its count, even when it is also a
  // conjugated form of something else (casar). Otherwise the count is shared between the
  // lemmas that point at it, and failing that the ones whose own entries list it.
  const override = overrides.get(w)?.lemma;
  const candidates = new Set(override ? [override] : lemmas.has(w) ? [w] : (formOf.get(w) ?? []));
  if (candidates.size === 0) for (const l of listed.get(w) ?? []) candidates.add(l);
  const keep = [...candidates].filter((l) => lemmas.has(l));
  if (keep.length === 0) continue;
  for (const l of keep) weight.set(l, (weight.get(l) ?? 0) + c / keep.length);
}

const ranked = [...weight.entries()]
  .sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1))
  .slice(0, TOP);
const rankOf = new Map(ranked.map(([l], i) => [l, i + 1]));

const rows = [];
const seen = new Set();
const push = (form, lemma, gloss = '') => {
  const key = `${form}\t${lemma}`;
  if (seen.has(key)) return;
  seen.add(key);
  rows.push(`${form}\t${lemma}\t${rankOf.get(lemma)}\t${gloss}`);
};
for (const [lemma] of ranked) push(lemma, lemma, lemmas.get(lemma).gloss);
for (const [form, set] of formOf) for (const l of set) if (rankOf.has(l)) push(form, l);
for (const [lemma] of ranked) for (const f of lemmas.get(lemma).forms) if (WORD.test(f)) push(f, lemma);
for (const [form, { lemma }] of overrides) if (rankOf.has(lemma)) push(form, lemma);
rows.sort((a, b) => {
  const [fa, , ra] = a.split('\t');
  const [fb, , rb] = b.split('\t');
  return Number(ra) - Number(rb) || (fa < fb ? -1 : fa > fb ? 1 : 0);
});

fs.mkdirSync(dataDir, { recursive: true });
const text = `${rows.join('\n')}\n`;
fs.writeFileSync(path.join(dataDir, 'es-lexicon.tsv.gz'), zlib.gzipSync(Buffer.from(text, 'utf8'), { level: 9 }));

// The word card's table: the dictionary forms with their part of speech, a noun's gender and up to
// three meanings, and the inflected forms whose tags say plainly what they are ("we, present").
// Columns: form, lemma, rank, pos, gender, meanings (one per line of this cell's \x1f), form note.
const wordRows = [];
const wseen = new Set();
const pushWord = (form, lemma, pos, gender, senses, desc) => {
  const key = `${form}\t${lemma}`;
  if (wseen.has(key)) return;
  wseen.add(key);
  wordRows.push([form, lemma, rankOf.get(lemma) ?? '', pos, gender, senses.join('\x1f'), desc].join('\t'));
};
for (const [lemma] of ranked) {
  const e = lemmas.get(lemma);
  pushWord(lemma, lemma, e.pos, e.gender, e.senses, '');
  for (const [form, tags] of e.formTags) {
    const desc = formDesc([...tags]);
    if (desc) pushWord(form, lemma, '', '', [], desc);
  }
}
wordRows.sort((a, b) => {
  const [fa, , ra] = a.split('\t');
  const [fb, , rb] = b.split('\t');
  return Number(ra) - Number(rb) || (fa < fb ? -1 : fa > fb ? 1 : 0);
});
const wordsGz = zlib.gzipSync(Buffer.from(`${wordRows.join('\n')}\n`, 'utf8'), { level: 9 });
fs.writeFileSync(path.join(dataDir, 'es-words.tsv.gz'), wordsGz);
console.log(`word table: ${wordRows.length} rows, ${(wordsGz.length / 1024).toFixed(0)} KB compressed`);

const today = new Date().toISOString().slice(0, 10);
const notice = `# Spanish word list: sources and licences

\`es-lexicon.tsv.gz\` maps Spanish word forms to their dictionary form, with a frequency rank and a short
English gloss for each dictionary form. It is generated by \`tools/spanish-lexicon/build.mjs\` (${today}) and
holds ${ranked.length} dictionary forms and ${rows.length} rows.

\`es-words.tsv.gz\`, from the same build, is the word card's table: for each dictionary form its part of
speech, a noun's gender and up to three short meanings; and for an inflected form, plainly what it is
("we, present", "plural"). Columns are form, lemma, rank, part of speech, gender, meanings and the form
note; it holds ${wordRows.length} rows.

It is built from two sources, both licensed under Creative Commons Attribution-ShareAlike 4.0
(https://creativecommons.org/licenses/by-sa/4.0/):

- **English Wiktionary**, Spanish entries, as extracted by the wiktextract project and published at
  https://kaikki.org/dictionary/Spanish/ . The forms, the dictionary forms and the glosses come from it.
  Text (c) Wiktionary contributors.
- **FrequencyWords** (https://github.com/hermitdave/FrequencyWords), the Spanish list built from the
  OpenSubtitles corpus. It only decides the order (the rank) of the dictionary forms.

The share-alike condition applies to this data file and to files derived from it, not to the rest of the
application. The glosses were shortened and the entries filtered and re-ordered; nothing else was changed.

\`es-overrides.tsv\`, \`es-variants.tsv\`, \`es-basics.txt\` and \`english-common.txt\` are written by hand and
are not derived from the sources above. \`es-overrides.tsv\` corrects the dictionary form and the gloss of the
most common words (articles, pronouns, possessives, demonstratives, contractions, common verb forms).
`;
fs.writeFileSync(path.join(dataDir, 'NOTICE.md'), notice);
console.log(`wrote ${rows.length} rows for ${ranked.length} lemmas`);
