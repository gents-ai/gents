import { afterEach, expect, it } from "vitest";

import { preferences, resetPreferences } from "../src/ui/preferences";
import { dateAndTime, setSystem24Hour, timeOfDay } from "../src/ui/lib/times";

const AT = new Date(2026, 0, 2, 15, 5);
const MIDNIGHT = new Date(2026, 0, 2, 0, 5);

afterEach(() => {
  resetPreferences();
  setSystem24Hour(null);
});

it("writes times as chosen, everywhere they are written", () => {
  preferences.setTimeFormat("24");
  expect(timeOfDay(AT)).toBe("15:05");
  expect(timeOfDay(MIDNIGHT)).toMatch(/^0?0:05$/);
  expect(dateAndTime(AT, { dateStyle: "full", timeStyle: "short" })).toMatch(/15:05$/);
  preferences.setTimeFormat("12");
  expect(timeOfDay(AT)).toMatch(/^3:05\sp\.?m\.?$/i);
  expect(dateAndTime(AT)).toMatch(/3:05:00\sp\.?m\.?$/i);
});

it("follows the system's own clock where it can be read", () => {
  setSystem24Hour(true);
  expect(timeOfDay(AT)).toBe("15:05");
  preferences.setTimeFormat("12");
  expect(timeOfDay(AT)).toMatch(/^3:05\sp\.?m\.?$/i);
});
