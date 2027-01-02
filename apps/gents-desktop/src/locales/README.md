# Interface languages

One folder per language, one file per area of the app. `en` is the source.
Files are plain JSON, an id and its message, so any client can read them.

## Add a language

1. Make a folder named by the language's code, such as `de` or `pt-BR`.
2. For each file in `en`, add one of the same name with the messages you have
   translated. Leave the others out: English shows instead, now and after it
   changes. A copy of the English would stay as it is.
3. Add it to `languages.json`: its own name for itself, and its direction.
4. In `apps/gents-desktop`, run `npx vitest run tests/i18n.test.tsx`. It names
   any message that can't be read, that lacks a value or plural form it needs,
   or that English no longer has.

It then shows in Settings, under General, while the Languages experimental
feature is on. `"sample": true` marks one that no speaker has checked.

What `pt-BR` lacks shows in English, not from `pt`: each folder stands alone.

## Messages

Messages are ICU messages. What each part writes is in `format-tests.json`, which
every reader of these files must pass; `null` there is a message to refuse.

- `{name}` is a value. Keep its name; move it where the sentence needs it.
- `{n, plural, one {# file} other {# files}}` chooses by count, and `#` is the
  count. Write every form your language has: Polish has `one`, `few`, `many` and
  `other`; French, Spanish, Italian and Portuguese have `many` too, for millions.
  In English, write every count as a plural, even where both forms read the same:
  another language may need them apart.
- `{key, select, mod {…} other {…}}` chooses by value. Translate only what is
  inside the inner braces, not `mod`.
- In a right-to-left language a reader keeps each word it is given in its own
  direction, and English that stands in for a missing message too. A translation
  needs no direction marks for them.
- An apostrophe is written as is, but doubled right before a brace: `d''{name}`.
- `<` before a letter is kept for elements, such as a link within a sentence.
  Nothing reads them yet.

## Ids

An id starts with the name of its file, then the page, and says where the text
appears, not what it says: `settings.general.spelling`. Text that several pages
share leaves out the page. Don't use an id again for another meaning:
translations of the old one would stay. Keys that differ by system, such as ⌘,
are values and not part of an id or a message.

After a change to `en`, run `npx vitest run tests/i18n.test.tsx -u` in
`apps/gents-desktop` to write the values each message takes to
`src/ui/lib/i18n/messages.ts`.

A new file in `en` also needs its import in `src/ui/lib/i18n/index.ts`.
