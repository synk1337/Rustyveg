# Translating Rustyveg

Rustyveg is written in English, and translated into the languages below. Each translation is a
plain text file in this folder (gettext `.po` format). You don't need to be a programmer to fix
a mistake: if a word sounds wrong in your language, you can correct it right here on GitHub.

| Language | File |
|---|---|
| French — Français | [`fr.po`](fr.po) |
| Spanish — Español | [`es.po`](es.po) |
| Portuguese (Brazil) — Português (Brasil) | [`pt-BR.po`](pt-BR.po) |
| German — Deutsch | [`de.po`](de.po) |
| Italian — Italiano | [`it.po`](it.po) |
| Polish — Polski | [`pl.po`](pl.po) |
| Turkish — Türkçe | [`tr.po`](tr.po) |
| Russian — Русский | [`ru.po`](ru.po) |
| Japanese — 日本語 | [`ja.po`](ja.po) |
| Korean — 한국어 | [`ko.po`](ko.po) |
| Simplified Chinese — 简体中文 | [`zh-CN.po`](zh-CN.po) |

The first versions were drafted with the help of an AI model and have not all been reviewed by
native speakers yet. Corrections are very welcome, from a single word to a whole language.

## Fix a mistake in two minutes (no tools needed)

1. Open the file of your language above, then click the pencil icon (“Edit this file”).
   GitHub makes a copy of the project for you if needed.
2. Find the English text with your browser's search (Ctrl+F). Each entry looks like this:

   ```po
   msgid "Delete point"
   msgstr "Supprimer le point"
   ```

   `msgid` is the English text: **never change it**. `msgstr` is the translation: change it.
3. Click “Commit changes…”, then “Propose changes”, and open the pull request. Say in a few words
   what was wrong. That's all.

## Bigger work: use a translation editor

For many changes, a dedicated editor is more comfortable than GitHub. [Poedit](https://poedit.net/)
(free) opens `.po` files directly, shows what is missing, and checks the format for you. Any
gettext tool works (Lokalize, Virtaal, Weblate…).

## Rules that keep the program working

- **Fields in braces stay as they are**: `{name}`, `{n}`, `{count}`… are replaced by the program.
  Keep them, spelled exactly the same, but move them where your grammar wants them:

  ```po
  msgid "“{name}” added to the audio track"
  msgstr "« {name} » ajouté à la piste audio"
  ```

- **Plurals**: an entry with `msgid_plural` has one `msgstr[i]` per plural form of your language
  (one form in Japanese, Korean and Chinese; two in most European languages; three in Polish and
  Russian). The header of the file (`Plural-Forms`) says which form is which.
- `\n` is a line break, `\"` a quote: keep them.
- `msgctxt` says in which sense a word is used, when English uses the same word twice.
- An entry marked `#, fuzzy` is a draft: the program ignores it and shows English. Remove the
  `fuzzy` line once the translation is right.
- An empty `msgstr ""` shows the English text.

## Style

- Use the words video editors in your language already know: the vocabulary of Vegas Pro,
  Premiere Pro or DaVinci Resolve in your language is a good reference (“event”, “track”,
  “envelope”, “crossfade”, “ripple editing”, “render region”…).
- Each catalog starts with a glossary, in `#` comments: the words chosen for the main terms. Keep
  to it, or change it there first if a better word should be used everywhere.
- Keep it short: most texts are buttons, menus and tooltips, with little room.
- Name keys as they are printed on keyboards in your country (Shift, Strg, Maj, Entf…).
- Follow the typography of your language (spaces before `:` and `%` in French, «» quotes…).

## Check your translation in the program

Choose the language in the 🌐 menu at the top right of Rustyveg (it changes at once, no restart).
If you build Rustyveg yourself, the catalogs are built into the program:

```powershell
cargo run --release -p rustyveg-app -- --demo
```

`RUSTYVEG_LANG=de` (any code of the table) forces a language at start-up.

## For developers

- Every string the user sees is English in the code and goes through the translation functions of
  `rveg_core::i18n`: `tr!("Delete point")`, `tr!("“{name}” added", name = media.name)`,
  `trn!("{n} event", "{n} events", count)`, and `n_("…")` for strings stored in `static` items,
  translated where they are displayed with `tr(…)`.
- After adding or changing strings, update the template and the catalogs:

  ```powershell
  cargo test -p rveg-core --lib update_catalogs -- --ignored
  ```

  This rewrites [`rustyveg.pot`](rustyveg.pot) (all the strings, untranslated) and adds the new
  strings to every `.po`, untranslated. The test `catalogs_cover_every_string` then lists what
  each language is missing, and checks that every translation keeps the `{fields}` of its
  English text.
- Adding a language: add it to `Lang` in `crates/rveg-core/src/i18n.rs` (code, native name,
  plural rule, decimal separator), create its `.po` with a header like the others, run
  `update_catalogs`, translate.

Translations are released under the same license as Rustyveg (MIT OR Apache-2.0).
