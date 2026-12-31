import { cleanup, render, screen } from "@testing-library/react";
import { act } from "react";
import { afterEach, expect, it } from "vitest";

import { preferences, resetPreferences } from "@/ui/preferences";
import { dateAndTime, messageTime, setSystem24Hour, timeOfDay } from "@/ui/lib/times";
import { TranscriptMarker } from "@/ui/screens/TranscriptMarker";

const AT = new Date(2026, 0, 2, 15, 5);
const MIDNIGHT = new Date(2026, 0, 2, 0, 5);

afterEach(() => {
  cleanup();
  resetPreferences();
  setSystem24Hour(null);
});

it("writes times as chosen, everywhere they are written", () => {
  preferences.setTimeFormat("24");
  expect(timeOfDay(AT)).toBe("15:05");
  expect(timeOfDay(MIDNIGHT)).toMatch(/^0?0:05$/);
  expect(dateAndTime(AT, { dateStyle: "full", timeStyle: "short" })).toMatch(/15:05$/);
  expect(messageTime(AT.toISOString())).toMatch(/15:05$/);
  preferences.setTimeFormat("12");
  expect(timeOfDay(AT)).toMatch(/^3:05\sp\.?m\.?$/i);
  expect(dateAndTime(AT)).toMatch(/3:05:00\sp\.?m\.?$/i);
  expect(messageTime(AT.toISOString())).toMatch(/0?3:05\sp\.?m\.?$/i);
});

it("writes nothing for a message time that can't be read", () => {
  expect(messageTime("yesterday-ish")).toBeNull();
  expect(messageTime("")).toBeNull();
});

it("follows the system's own clock where it can be read", () => {
  setSystem24Hour(true);
  expect(timeOfDay(AT)).toBe("15:05");
  preferences.setTimeFormat("12");
  expect(timeOfDay(AT)).toMatch(/^3:05\sp\.?m\.?$/i);
});

it("changes the times already shown", () => {
  render(<TranscriptMarker label="Compacted" time={AT.toISOString()} />);
  act(() => preferences.setTimeFormat("24"));
  expect(screen.getByText(/15:05/)).toBeTruthy();
  act(() => preferences.setTimeFormat("12"));
  expect(screen.getByText(/3:05\sp\.?m/i)).toBeTruthy();
  /* the system's clock is read after the first draw */
  act(() => preferences.setTimeFormat("system"));
  act(() => setSystem24Hour(true));
  expect(screen.getByText(/15:05/)).toBeTruthy();
});

it("is followed by every view that shows a time", () => {
  const sources = import.meta.glob<string>("/src/**/*.tsx", {
    query: "?raw",
    import: "default",
    eager: true,
  });
  const shows = /\b(timeOfDay|dateAndTime|messageTime|fullTime|shortTime|runAt)\(/;
  const still = Object.entries(sources)
    .filter(([, text]) => shows.test(text) && !text.includes("useTimeFormat();"))
    .map(([file]) => file);
  expect(still).toEqual([]);
});
