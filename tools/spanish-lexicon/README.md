# spanish-lexicon

Generates the word-form list the Spanish layer embeds: `host/crates/spanish/data/es-lexicon.tsv.gz`, with
`NOTICE.md` naming its sources and licences. It is run by hand when the list should change and is not part
of any build. Node 22 or later, no packages.

```
node tools/spanish-lexicon/build.mjs [--cache <folder>] [--top 10000]
```

The sources are downloaded into the cache folder (the system temp folder by default; the Spanish
Wiktionary extract is about 1 GB) and reused on later runs. Each output row is
`form<TAB>lemma<TAB>rank<TAB>gloss`, with the gloss only on the dictionary form's own row. The app reads it
in `host/crates/spanish/src/lexicon.rs`.

`host/crates/spanish/data/es-overrides.tsv` is written by hand: it corrects the dictionary form and gloss of
the most common words (articles, pronouns, common verb forms), which a list ranked by frequency alone gets
wrong. The build counts a form it names only towards that dictionary form, and the app applies it again
when it reads the list, so a correction there needs no rebuild.
