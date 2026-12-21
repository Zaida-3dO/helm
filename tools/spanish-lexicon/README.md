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
