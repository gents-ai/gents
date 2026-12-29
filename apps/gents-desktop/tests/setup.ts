import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterAll, afterEach, beforeAll } from "vitest";

const originalConsoleError = console.error.bind(console);

afterEach(async () => {
  cleanup();
  (await import("@/ui/preferences")).resetPreferences();
  (await import("@/ui/app/listViews")).resetListViews();
  (await import("@/ui/app/mailboxSeen")).resetMailboxSeen();
});

beforeAll(() => {
  console.error = (...args: unknown[]) => {
    if (
      typeof args[0] === "string" &&
      (args[0].includes("Expected static flag was missing") ||
        args[0].includes('Each child in a list should have a unique "key" prop.'))
    ) {
      return;
    }
    originalConsoleError(...args);
  };
});

afterAll(() => {
  console.error = originalConsoleError;
});
