import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { resetSessionViews, sessionViews } from "../src/ui/app/sessionViews";

const at = (offset: number) => ({ key: "row", offset, sequence: 3 });

beforeEach(resetSessionViews);
afterEach(() => vi.restoreAllMocks());

it("saves where a session was left only when that changed", () => {
  const save = vi.spyOn(Storage.prototype, "setItem");
  sessionViews.setPlace("a", null);
  expect(save).not.toHaveBeenCalled();

  sessionViews.setPlace("a", at(10));
  save.mockClear();
  sessionViews.setPlace("a", at(10));
  expect(save).not.toHaveBeenCalled();

  sessionViews.setPlace("a", at(20));
  expect(save).toHaveBeenCalledOnce();
  expect(sessionViews.placeOf("a")).toEqual(at(20));

  /* read again after another session, it is the latest once more */
  sessionViews.setPlace("b", at(1));
  save.mockClear();
  sessionViews.setPlace("a", at(20));
  expect(save).toHaveBeenCalledOnce();

  sessionViews.setPlace("a", null);
  expect(sessionViews.placeOf("a")).toBeNull();
});
