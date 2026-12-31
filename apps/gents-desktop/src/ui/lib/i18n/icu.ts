/* The part of ICU message syntax the catalog uses: `{name}` placeholders,
   `{n, plural, =0 {…} one {…} other {…}}` with `#` for the count, and
   `{key, select, a {…} other {…}}`. An apostrophe before `{`, `}`, `<`, `>`,
   or `#` in a plural, quotes text up to the next one, and `''` is one
   apostrophe; any other apostrophe is text, so "isn't" needs no quoting. As
   in ICU, `#` is the count only in the plural's own options, not in a select
   within one. `<` before a letter is kept for elements within a message,
   which nothing reads yet.
   src/locales/format-tests.json holds what any reader of the catalog must write. */

export type Part =
  | { kind: "text"; text: string }
  | { kind: "arg"; name: string }
  | { kind: "pound" }
  | { kind: "plural"; name: string; options: Record<string, Part[]> }
  | { kind: "select"; name: string; options: Record<string, Part[]> };

export type Values = Record<string, string | number>;

const QUOTABLE = new Set(["{", "}", "<", ">"]);

export function parse(message: string): Part[] {
  let at = 0;
  const fail = (why: string): never => {
    throw new Error(`${why} at ${at} in ${JSON.stringify(message)}`);
  };
  const space = () => {
    while (/\s/.test(message[at] ?? "")) at += 1;
  };
  const word = () => {
    space();
    const from = at;
    while (at < message.length && /[^\s,{}]/.test(message[at]!)) at += 1;
    if (at === from) fail("expected a name");
    return message.slice(from, at);
  };
  const expect = (char: string) => {
    space();
    if (message[at] !== char) fail(`expected "${char}"`);
    at += 1;
  };
  const parts = (inPlural: boolean, closing: boolean): Part[] => {
    const out: Part[] = [];
    let text = "";
    const flush = () => {
      if (text) out.push({ kind: "text", text });
      text = "";
    };
    while (at < message.length) {
      const char = message[at]!;
      if (char === "'") {
        const next = message[at + 1] ?? "";
        at += 1;
        if (next === "'") at += 1;
        if (!QUOTABLE.has(next) && !(next === "#" && inPlural)) {
          text += "'";
          continue;
        }
        for (; at < message.length; at += 1) {
          if (message[at] !== "'") text += message[at];
          else if (message[at + 1] === "'") text += message[(at += 1)];
          else break;
        }
        at += 1;
        continue;
      }
      if (char === "<" && /[a-zA-Z/]/.test(message[at + 1] ?? ""))
        fail('"<" is kept for elements: quote it');
      if (char === "}") {
        if (!closing) fail('unexpected "}"');
        flush();
        return out;
      }
      if (char === "#" && inPlural) {
        flush();
        out.push({ kind: "pound" });
        at += 1;
        continue;
      }
      if (char === "{") {
        flush();
        at += 1;
        out.push(argument());
        continue;
      }
      text += char;
      at += 1;
    }
    if (closing) fail('expected "}"');
    flush();
    return out;
  };
  const options = (inPlural: boolean) => {
    /* no prototype, so a value such as "constructor" chooses no option */
    const found: Record<string, Part[]> = Object.create(null);
    for (;;) {
      space();
      if (message[at] === "}") break;
      const key = word();
      if (key in found) fail(`a second "${key}" option`);
      expect("{");
      found[key] = parts(inPlural, true);
      at += 1;
    }
    if (!("other" in found)) fail('expected an "other" option');
    return found;
  };
  const argument = (): Part => {
    const name = word();
    space();
    if (message[at] === "}") {
      at += 1;
      return { kind: "arg", name };
    }
    expect(",");
    const type = word();
    space();
    if (type !== "plural" && type !== "select") fail(`unknown type "${type}"`);
    expect(",");
    const found = options(type === "plural");
    expect("}");
    return { kind: type as "plural" | "select", name, options: found };
  };
  return parts(false, false);
}

const rules = new Map<
  string,
  { numbers: Intl.NumberFormat; plurals: Intl.PluralRules }
>();
const rulesOf = (locale: string) => {
  let found = rules.get(locale);
  if (!found) {
    found = {
      numbers: new Intl.NumberFormat(locale),
      plurals: new Intl.PluralRules(locale),
    };
    rules.set(locale, found);
  }
  return found;
};

/* marks that keep what is between them in its own direction: the first letter's,
   or left to right for English */
const isolate = (text: string) => `\u2068${text}\u2069`;
export const isolateEnglish = (text: string) => `\u2066${text}\u2069`;

/** The message's text with `values` in place, plurals chosen by `locale`'s
    rules. In a right-to-left language each word given is kept in its own
    direction, or a name's brackets and a shortcut's keys would change places.
    `text` rewrites each run of the message's own text, as a test
    language does, and leaves the values alone. */
export function format(
  message: Part[],
  values: Values,
  locale: string,
  direction: string = "ltr",
  text: (run: string) => string = (run) => run,
): string {
  const { numbers, plurals } = rulesOf(locale);
  const value = (name: string) => {
    const given: unknown = values[name];
    if (typeof given !== "string" && typeof given !== "number")
      throw new Error(`no value for "${name}"`);
    return given;
  };
  const write = (parts: Part[], count = 0): string =>
    parts
      .map((part) => {
        switch (part.kind) {
          case "text":
            return text(part.text);
          case "pound":
            return numbers.format(count);
          case "arg": {
            const given = value(part.name);
            if (typeof given === "number") return numbers.format(given);
            return direction === "rtl" ? isolate(given) : given;
          }
          case "plural": {
            const n = Number(value(part.name));
            const chosen =
              part.options[`=${n}`] ??
              part.options[plurals.select(n)] ??
              part.options.other!;
            return write(chosen, n);
          }
          case "select":
            return write(part.options[String(value(part.name))] ?? part.options.other!);
        }
      })
      .join("");
  return write(message);
}
