import { describe, expect, it } from "vitest";
import { REPLY_MATCH_MIN, normaliseReplyText, replyRowMatch } from "./reply-identity";

/* The rule that finds the reply's row after the live row is gone (variant b: the saved row is
   drawn under its own key, see reply-identity.ts).
   Pure: no browser. The probe repeats this rule in-page (probe.ts). */

const LATCHED = "The export route writes a CSV file next to the source.";

describe("reply-identity: finding the reply row by its text", () => {
  it("one candidate whose own text contains the latched text is the reply", () => {
    const hit = replyRowMatch(LATCHED, [
      { key: "large-reply", text: `${LATCHED} It keeps the header row.` },
      { key: "other", text: "An unrelated message about the weather." },
    ]);
    expect(hit).toBe("large-reply");
  });

  it("zero candidates containing the text: no reply row (null, never a guess)", () => {
    expect(
      replyRowMatch(LATCHED, [{ key: "other", text: "Nothing to see here at all." }]),
    ).toBeNull();
  });

  it("two candidates containing the text: ambiguous, so null", () => {
    expect(
      replyRowMatch(LATCHED, [
        { key: "a", text: LATCHED },
        { key: "b", text: `${LATCHED} And more.` },
      ]),
    ).toBeNull();
  });

  it("latched text shorter than REPLY_MATCH_MIN identifies nothing", () => {
    const short = "Too short".slice(0, REPLY_MATCH_MIN - 1);
    expect(
      replyRowMatch(short, [{ key: "a", text: `${short} and then more` }]),
    ).toBeNull();
  });

  it("whitespace differences between the latched text and the row do not matter", () => {
    const hit = replyRowMatch(LATCHED, [
      {
        key: "a",
        text: `  The export route\n writes a CSV   file next to the source.  `,
      },
    ]);
    expect(hit).toBe("a");
  });

  it("the reasoning trigger is not reply text: a row matches on its own text only", () => {
    /* the probe passes ownText (the trigger is excluded there); a row whose text is only the trigger does not match */
    expect(
      replyRowMatch(LATCHED, [{ key: "a", text: "Thinking · 12 words" }]),
    ).toBeNull();
  });

  it("paragraphs drawn as blocks vs as soft breaks differ by a space, not by whitespace runs: no match", () => {
    /* ownText joins the text nodes of two <p> blocks with nothing between them; the same text saved with
       \n\n collapsed to \n renders one <p> with a soft break, a space. Normalising whitespace cannot
       make an absent space present, so the fixture saves the live text exactly. */
    const liveBlocks =
      "The export route writes a CSV file.It keeps the header row in place.";
    const savedSoft =
      "The export route writes a CSV file.\nIt keeps the header row in place.";
    expect(
      replyRowMatch(liveBlocks, [{ key: "large-reply", text: savedSoft }]),
    ).toBeNull();
    expect(replyRowMatch(liveBlocks, [{ key: "large-reply", text: liveBlocks }])).toBe(
      "large-reply",
    );
  });

  it("normaliseReplyText collapses whitespace and trims", () => {
    expect(normaliseReplyText("  a \n\t b  ")).toBe("a b");
  });
});
