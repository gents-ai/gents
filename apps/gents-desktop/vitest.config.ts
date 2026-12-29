import { fileURLToPath } from "node:url";
import { configDefaults, defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  resolve: {
    alias: {
      "@": fileURLToPath(new URL("./src", import.meta.url)),
      "@gents/ux-sdk": fileURLToPath(new URL("./src/ui/sdk/index.ts", import.meta.url)),
    },
  },
  test: {
    environment: "jsdom",
    exclude: [...configDefaults.exclude, "tests/lean-conformance/**"],
    include: [
      "tests/**/*.test.ts",
      "tests/**/*.test.tsx",
      "src/**/*.test.ts",
      "src/**/*.test.tsx",
    ],
    setupFiles: ["./tests/polyfills.ts", "./tests/setup.ts"],
    // Put back whatever a test spied on or stubbed before the next one runs,
    // even when it failed before its own cleanup. That includes the first test,
    // so set them in a test or beforeEach, not at the top of a file.
    restoreMocks: true,
    unstubGlobals: true,
    unstubEnvs: true,
    expect: { requireAssertions: true },
  },
});
