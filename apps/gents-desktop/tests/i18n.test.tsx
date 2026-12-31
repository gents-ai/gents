import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { act, renderHook, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import ts from "typescript";
import { afterEach, describe, expect, it, vi } from "vitest";

import * as nativeShell from "@/lib/nativeShell";
import * as shellPlatform from "@/lib/shellPlatform";
import { format, parse, type Part, type Values } from "@/ui/lib/i18n/icu";
import { translator, useDocumentLanguage, useT, type MessageId } from "@/ui/lib/i18n";
import { LISTED, type Language } from "@/ui/lib/i18n/languages";
import { accent } from "@/ui/lib/i18n/pseudo";
import { GeneralPanel } from "@/ui/screens/settings/GeneralPanel";
import { preferences, resetPreferences } from "@/ui/preferences";
import { deployment } from "./config-panel-wiring/fixtures";
import { node, renderIn, testApp, withFlags } from "./app-fixture";

type FormatTest = {
  name: string;
  message: string;
  values: Values;
  language: string;
  /* left to right unless given */
  direction?: "rtl";
  /* null where the message must be refused */
  text: string | null;
};

afterEach(() => {
  vi.restoreAllMocks();
  act(() => resetPreferences());
});

const locales = join(__dirname, "../src/locales");
const read = (path: string) => JSON.parse(readFileSync(join(locales, path), "utf8"));
const areasOf = (lang: string) =>
  readdirSync(join(locales, lang)).filter((file) => file.endsWith(".json"));
const catalog = (lang: string): Record<string, string> =>
  Object.assign({}, ...areasOf(lang).map((area) => read(`${lang}/${area}`)));

const en = catalog("en");
const ids = Object.keys(en) as MessageId[];

/* every placeholder and choice in a message, those within a choice included */
type Argument = Exclude<Part, { kind: "text" } | { kind: "pound" }>;
const argumentsOf = (parts: Part[]): Argument[] =>
  parts.flatMap((part) => {
    if (part.kind === "text" || part.kind === "pound") return [];
    if (part.kind === "arg") return [part];
    return [part, ...Object.values(part.options).flatMap(argumentsOf)];
  });
const kinds = (source: string) => {
  const found: Record<string, "number" | "string"> = {};
  for (const { kind, name } of argumentsOf(parse(source)))
    found[name] = kind === "plural" ? "number" : (found[name] ?? "string");
  return found;
};

/* a whole message in a test language: bracketed, with an accented letter */
const DRAWN = /^\[[^[\]]*[À-ʯḀ-ỿ][^[\]]*\]$/;

describe("the format", () => {
  it.each(read("format-tests.json") as FormatTest[])(
    "$name",
    ({ message, values, language, direction, text }) => {
      const write = () => format(parse(message), values, language, direction);
      if (text === null) expect(write).toThrow();
      else expect(write()).toBe(text);
    },
  );
});

describe("English", () => {
  it("starts each id with its file's name", () => {
    const astray = areasOf("en").flatMap((area) =>
      Object.keys(read(`en/${area}`)).filter(
        (id) => !id.startsWith(`${area.replace(".json", "")}.`),
      ),
    );
    expect(astray).toEqual([]);
  });

  it("holds no message the interface doesn't use", () => {
    const ui = join(__dirname, "../src/ui");
    const sources = readdirSync(ui, { recursive: true, encoding: "utf8" })
      .filter((file) => /\.tsx?$/.test(file) && !file.endsWith("i18n/messages.ts"))
      .map((file) => readFileSync(join(ui, file), "utf8"))
      .join("\n");
    expect(ids.filter((id) => !sources.includes(`"${id}"`))).toEqual([]);
  });

  it("has its values written out as types", async () => {
    const lines = ids.map((id) => {
      const values = Object.entries(kinds(en[id]!)).map(
        ([name, kind]) => `${name}: ${kind}`,
      );
      return `  "${id}": ${values.length ? `{ ${values.join("; ")} }` : "null"};\n`;
    });
    await expect(
      `/** The values each message takes. Written from src/locales/en by\n    tests/i18n.test.tsx; run it with -u after a change there. */\n// oxfmt-ignore\nexport type MessageValues = {\n${lines.join("")}};\n`,
    ).toMatchFileSnapshot("../src/ui/lib/i18n/messages.ts");
  });
});

/* what is wrong with a language's files, by message */
function faults(lang: string, own: Record<string, string>) {
  const forms = new Intl.PluralRules(lang).resolvedOptions().pluralCategories;
  const fault = (id: string, source: string) => {
    if (en[id] === undefined) return "not in English";
    if (!source.trim()) return "empty";
    const english = argumentsOf(parse(en[id]));
    const given = argumentsOf(parse(source));
    const names = (all: Argument[]) =>
      [...new Set(all.map((a) => a.name))].sort().join();
    if (names(given) !== names(english)) return `names "${names(given)}"`;
    for (const part of given) {
      if (part.kind === "arg") {
        if (english.some((a) => a.kind === "select" && a.name === part.name))
          return `shows ${part.name}, which only chooses`;
        /* one wording for every count fits a language with one form */
        const counts = (all: Argument[]) =>
          all.some((a) => a.kind === "plural" && a.name === part.name);
        if (forms.length > 1 && counts(english) && !counts(given))
          return `no plural on ${part.name}`;
        continue;
      }
      const like = english.find((a) => a.kind === part.kind && a.name === part.name);
      if (!like || like.kind === "arg")
        return `no ${part.kind} on ${part.name} in English`;
      const needed = part.kind === "plural" ? forms : Object.keys(like.options);
      const lacks = needed.filter((key) => !(key in part.options));
      if (lacks.length) return `no ${lacks.join(", ")}`;
    }
    return null;
  };
  return Object.entries(own).flatMap(([id, source]) => {
    let wrong: string | null;
    try {
      wrong = fault(id, source);
    } catch (error) {
      wrong = (error as Error).message;
    }
    return wrong ? [`${id}: ${wrong}`] : [];
  });
}

it("takes the values a message names, and no others", () => {
  const t = translator("en");
  expect(t("settings.general.hidden.showNamed", { name: "Juno" })).toBe("Show Juno");
  expect(t("settings.general.startupNode.searchCount", { count: 1 })).toBe(
    "Search 1 node",
  );
  // @ts-expect-error a message that names no value takes none
  t("settings.general.privacy", { name: "Juno" });
  // @ts-expect-error a count is a number
  t("settings.general.startupNode.searchCount", { count: "2" });
  const either = "settings.general.privacy" as
    | "settings.general.privacy"
    | "settings.general.hidden.showNamed";
  // @ts-expect-error one of the two takes no value
  t(either, { name: "Juno" });
  vi.spyOn(console, "error").mockImplementation(() => {});
  // @ts-expect-error the value it names is needed
  expect(t("settings.general.hidden.showNamed")).toBe("Show {name}");
});

describe("translations", () => {
  const folders = readdirSync(locales, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name);

  it("are listed, each with a folder", () => {
    expect(folders.sort()).toEqual(Object.keys(LISTED).sort());
  });

  it.each(Object.entries(LISTED))("name %s by a code and direction", (code, listed) => {
    expect(Intl.getCanonicalLocales(code)).toEqual([code]);
    expect(Intl.PluralRules.supportedLocalesOf(code)).toEqual([code]);
    expect(["ltr", "rtl"]).toContain(listed.direction);
  });

  it.each(folders)("in %s fit the English", (lang) => {
    expect(areasOf("en")).toEqual(expect.arrayContaining(areasOf(lang)));
    expect(faults(lang, catalog(lang))).toEqual([]);
  });

  it("may drop a count's forms only where the language has one", () => {
    const own = { "settings.general.startupNode.searchCount": "{count}" };
    expect(faults("ja", own)).toEqual([]);
    expect(faults("pl", own)).toEqual([
      "settings.general.startupNode.searchCount: no plural on count",
    ]);
  });

  it("are told apart from English by a check that sees each fault", () => {
    expect(
      faults("pl", {
        "settings.gone": "x",
        "settings.general.privacy": " ",
        "settings.general.hidden.showNamed": "Pokaż",
        "settings.general.hidden.agent": "{node, plural, other {#}}",
        "settings.general.unnamedNode": "{id",
        "settings.general.sendKey.description":
          "{sendKey, select, modyfikator {Enter} other {Shift+Enter}}",
        "settings.general.startupNode.searchCount":
          "{count, plural, one {#} other {#}}",
        "settings.general.sendKey.mod": "{mod}Enter",
      }),
    ).toEqual([
      "settings.gone: not in English",
      "settings.general.privacy: empty",
      'settings.general.hidden.showNamed: names ""',
      "settings.general.hidden.agent: no plural on node in English",
      expect.stringMatching(/^settings\.general\.unnamedNode: /),
      "settings.general.sendKey.description: no mod",
      "settings.general.startupNode.searchCount: no few, many",
    ]);
  });

  it("give way to English where one is missing or can't be written", () => {
    const said = vi.spyOn(console, "error").mockImplementation(() => {});
    const t = translator("fr", {
      "settings.general.privacy": "Confidentialité",
      "settings.general.system": "",
      "settings.general.sessions": "{",
      "settings.general.hidden.showNamed": "Afficher {nom}",
    });
    expect(t("settings.general.privacy")).toBe("Confidentialité");
    expect(t("settings.general.nodes")).toBe("Nodes");
    expect(t("settings.general.system")).toBe("System");
    expect(said).not.toHaveBeenCalled();
    expect(t("settings.general.sessions")).toBe("Sessions");
    expect(t("settings.general.sessions")).toBe("Sessions");
    expect(said).toHaveBeenCalledOnce();
    expect(t("settings.general.hidden.showNamed", { name: "Juno" })).toBe("Show Juno");
    expect(t("settings.general.hidden.showNamed", { name: "Ada" })).toBe("Show Ada");
    expect(said).toHaveBeenCalledTimes(2);
  });
});

it("keeps names and stand-in English in order in a right-to-left language", () => {
  const t = translator("ar-XB");
  expect(t("settings.general.hidden.showNamed", { name: "Juno (2)" })).toContain(
    "\u2068Juno (2)\u2069",
  );
  vi.spyOn(LISTED.fr, "direction", "get").mockReturnValue("rtl");
  expect(translator("fr", {})("settings.unread")).toBe(
    "\u2066Couldn't read this setting.\u2069",
  );
  const ltr = translator("en-XA");
  expect(ltr("settings.general.hidden.showNamed", { name: "Juno (2)" })).not.toMatch(
    /[\u2066-\u2069]/,
  );
});

it("accents every letter in a test language, each its own way", () => {
  const letters = [..."abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"];
  const accented = letters.map(accent);
  expect(accented.filter((c) => /^[a-zA-Z]$/.test(c))).toEqual([]);
  expect(new Set(accented).size).toBe(letters.length);
});

describe("the language setting", () => {
  const choose = (lang: Language) => act(() => preferences.setLanguage(lang));

  it("is offered only while the experimental feature is on", () => {
    withFlags({ languages: false });
    const { unmount } = renderIn(testApp(), <GeneralPanel />);
    expect(screen.queryByText("Language")).toBeNull();
    unmount();
    withFlags({ languages: true });
    renderIn(testApp(), <GeneralPanel />);
    expect(screen.getByText("Language")).toBeVisible();
  });

  it("changes the page when a language is chosen", async () => {
    withFlags({ languages: true });
    renderIn(testApp(), <GeneralPanel />);
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    await user.click(document.getElementById("settings-language")!);
    await user.click(await screen.findByRole("option", { name: "Test language" }));
    expect(
      screen.getByText(translator("en-XA")("settings.general.privacy")),
    ).toBeVisible();
  });

  it("applies a test language only while the feature is on", () => {
    withFlags({ languages: false });
    choose("en-XA");
    renderIn(testApp(), <GeneralPanel />);
    expect(screen.getByText("Privacy")).toBeVisible();
  });

  it("turns the document right to left for the right-to-left test language", () => {
    withFlags({ languages: true });
    renderHook(() => useDocumentLanguage());
    choose("ar-XB");
    expect(document.documentElement.dir).toBe("rtl");
    choose("en");
    expect(document.documentElement.dir).toBe("ltr");
    expect(document.documentElement.lang).toBe("en");
  });
});

describe("a language with its own files", () => {
  it("loads when chosen, and keeps one reader until the language changes", async () => {
    withFlags({ languages: true });
    renderHook(() => useDocumentLanguage());
    const { result, rerender } = renderHook(() => useT());
    const english = result.current;
    rerender();
    expect(result.current).toBe(english);
    act(() => preferences.setLanguage("fr"));
    await waitFor(() => expect(result.current("settings.general.nodes")).toBe("Nœuds"));
    expect(document.documentElement.lang).toBe("fr");
    expect(
      result.current("settings.general.startupNode.searchCount", { count: 0 }),
    ).toBe("Rechercher parmi 0 nœud");
    /* left out of the sample */
    expect(result.current("settings.general.keyTips")).toBe("Key tips");
  });
});

/* in a test language every word of the catalog is bracketed and accented,
   so text still plain English was written into the component instead */
function plainText(root: HTMLElement, allowed: string[] = []) {
  const plain: string[] = [];
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    const text = n.textContent?.trim() ?? "";
    if (/[a-zA-Z]{2,}/.test(text) && !DRAWN.test(text) && !allowed.includes(text))
      plain.push(text);
  }
  for (const el of root.querySelectorAll("[aria-label], [placeholder], [title]"))
    for (const attribute of ["aria-label", "placeholder", "title"]) {
      const value = el.getAttribute(attribute);
      if (
        value &&
        /[a-zA-Z]{2,}/.test(value) &&
        !DRAWN.test(value) &&
        !allowed.includes(value)
      )
        plain.push(`${attribute}=${value}`);
    }
  return plain;
}

/* text on the page that is the person's or a value, not the app's */
const APP_DID = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
const GIVEN = ["Laptop", "Juno", "L", "J", APP_DID, `title=${APP_DID}`];

/* the files whose text has all moved to the catalog; add each one as it moves */
const MOVED = [
  "AppIdentityRow",
  "GeneralPanel",
  "NodesGroup",
  "StartFreshRow",
  "SystemGroup",
];

/* every piece of capitalized text in a source file, whichever state of the
   page it is for */
function written(name: string, source: string) {
  const found: string[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isImportDeclaration(node)) return;
    if (
      ts.isStringLiteralLike(node) ||
      ts.isJsxText(node) ||
      ts.isTemplateHead(node) ||
      ts.isTemplateMiddleOrTemplateTail(node)
    )
      if (/(^|\s)[A-Z][a-z]/.test(node.text)) found.push(node.text.trim());
    /* a value compared with or a type, not text to show */
    if (ts.isCaseClause(node)) return node.statements.forEach(visit);
    if (ts.isLiteralTypeNode(node)) return;
    if (ts.isBinaryExpression(node) && /^[!=]==?$/.test(node.operatorToken.getText()))
      return;
    ts.forEachChild(node, visit);
  };
  visit(
    ts.createSourceFile(name, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX),
  );
  return found;
}

describe("moved files", () => {
  it.each(MOVED)("%s holds no text of its own", (file) => {
    const path = join(__dirname, `../src/ui/screens/settings/${file}.tsx`);
    expect(written(file, readFileSync(path, "utf8"))).toEqual([]);
  });

  it("are read by a check that sees text, attributes and choices", () => {
    const source =
      'const a = <p title="Copy it">Not saved{key === "Enter" ? "On" : `Off`} {`Node ${id} Gone`}</p>;';
    expect(written("a", source)).toEqual([
      "Copy it",
      "Not saved",
      "On",
      "Off",
      "Node",
      "Gone",
    ]);
  });
});

describe("General settings", () => {
  it("shows no English from outside the catalog", async () => {
    vi.spyOn(shellPlatform, "isMacTauriShell").mockReturnValue(true);
    vi.spyOn(nativeShell, "menuBarShown").mockRejectedValue(new Error("denied"));
    vi.spyOn(nativeShell, "runOnStartup").mockResolvedValue(false);
    vi.spyOn(nativeShell, "productTelemetryStatus").mockResolvedValue({
      configured: true,
      enabled: true,
    });
    withFlags({ languages: true });
    const remote = "did:key:z6MkJuno";
    act(() => {
      preferences.setLanguage("en-XA");
      preferences.setNodeHidden(remote, true);
      preferences.setNodeHidden("did:key:z6MkGone12345678", true);
      preferences.setAgentHidden(remote, "did:key:z6MkAgent", true);
    });
    const app = testApp({
      snapshot: {
        bootstrap: {},
        client: {
          clientDid: APP_DID,
          deployments: [
            node({ node: { ...deployment.node, displayName: "Laptop" } }),
            node({
              nodeDid: remote,
              label: "Juno",
              source: "enrollment",
              node: { ...deployment.node, nodeDid: remote, displayName: null },
            }),
          ],
        },
      },
    });
    const { container } = renderIn(app, <GeneralPanel />);
    await screen.findByRole("switch", {
      name: translator("en-XA")("settings.general.runOnStartup"),
    });
    const given = [...GIVEN, "did:key:z6Mkha…ta2doK", "did:key:z6MkAgent"];
    expect(plainText(container, given)).toEqual([]);

    const user = userEvent.setup({ pointerEventsCheck: 0 });
    await user.click(document.getElementById("settings-open-on")!);
    const nodes = await screen.findByRole("dialog");
    expect(plainText(nodes, given)).toEqual([]);

    /* the check itself sees the page's text: in English it all reads plain */
    act(() => preferences.setLanguage("en"));
    expect(plainText(container)).toContain("Privacy");
    expect(plainText(container)).toContain("aria-label=Copy this app's identity");
  });
});
