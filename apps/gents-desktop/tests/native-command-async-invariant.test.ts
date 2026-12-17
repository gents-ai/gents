import { readFileSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";

const COMMANDS_DIR = resolve(
  process.cwd(),
  "../../crates/gents-desktop-bridge/src/tauri_commands",
);

const STARTUP_SOURCE = join(COMMANDS_DIR, "lifecycle", "core_start.rs");

function rustSources(directory: string): string[] {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return rustSources(path);
    return entry.name.endsWith(".rs") ? [path] : [];
  });
}

describe("native command async invariants", () => {
  it("never blocks async work on a Tauri command thread", () => {
    const offenders = rustSources(COMMANDS_DIR).filter((path) => {
      const content = readFileSync(path, "utf8");
      return (
        content.includes("tauri::async_runtime::block_on") ||
        content.includes("desktop_edge().block_on")
      );
    });

    expect(offenders).toEqual([]);
  });

  it("starts the runtime on the desktop edge and awaits it through a oneshot", () => {
    const source = readFileSync(STARTUP_SOURCE, "utf8");

    expect(source).toContain("start_client_core_async");
    expect(source).toContain("tokio::sync::oneshot::channel()");
    expect(source).toContain("crate::runtime_setup::desktop_edge().spawn(async move {");
    expect(source).toContain(
      "ClientRuntime::start_with_paths_reporting_stages(paths, options, stage_tx).await",
    );
    expect(source).toContain("bounded_client_start(rx, ");
    expect(source).not.toContain("std::thread::");
    expect(source).not.toContain(".join()");
    const coordinator = readFileSync(
      join(COMMANDS_DIR, "lifecycle", "single_flight.rs"),
      "utf8",
    );
    expect(coordinator).toContain("single-flight");
    expect(coordinator).toContain("start_client_core_async(");
  });
});
