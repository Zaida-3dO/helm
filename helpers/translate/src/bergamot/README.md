# Bergamot, the offline translation engine

`bergamot-translator.js` is the loader script of Mozilla's Bergamot translator, unmodified, as Firefox ships it
(`toolkit/components/translations/bergamot-translator/`, version v0.6.0+eea6e5a8). It is licensed under the Mozilla Public
License 2.0 (`LICENSE`); its source is at https://github.com/mozilla/translations.

The engine itself (WebAssembly) and the language models are not in this repository. Helm downloads them once from Mozilla,
each pinned by size and sha256: see `host/crates/spanish/src/render/offline.rs`.
