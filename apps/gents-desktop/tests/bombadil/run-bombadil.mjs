#!/usr/bin/env node
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { chmod, mkdir, writeFile } from "node:fs/promises";
import { basename, delimiter, dirname, extname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { chooseLoopbackPort } from "../loopback-port.mjs";
import { runWithWatchdogRetry, stopProcess } from "./runner-control.mjs";

const rootDir = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const args = process.argv.slice(2);
if (hasOption(args, "--seed")) {
  console.error(
    [
      "[bombadil] Bombadil has no PRNG seed; exploration randomness lives in the",
      "[bombadil] host binary and cannot be replayed from a number. Exact replay uses the",
      "[bombadil] recorded trace instead — every run writes one and prints it when it exits:",
      "[bombadil]",
      "[bombadil]   npm run test:ui:fuzz -- --reproduce <trace-file>",
      "[bombadil]",
      "[bombadil] CI uploads every run's trace as the 'desktop-ui-bombadil-trace' artifact",
      "[bombadil] (on success too, so failures can be bisected against a known-good trace).",
    ].join("\n"),
  );
  process.exit(2);
}
const headed = consumeFlag(args, "--headed");
const keepRunning = consumeFlag(args, "--no-exit-on-violation");
const replayRequested = hasOption(args, "--reproduce");
const port = await chooseLoopbackPort(
  process.env.BOMBADIL_VITE_PORT,
  "BOMBADIL_VITE_PORT",
);
const origin = `http://127.0.0.1:${port}`;
const harnessUrl = `${origin}/tests/ui-harness/harness.html`;
const defaultOutputPath = normalizeTraceOutputPath(
  process.env.BOMBADIL_OUTPUT_PATH
    ? resolve(process.env.BOMBADIL_OUTPUT_PATH)
    : resolve(rootDir, "test-results", "bombadil", String(Date.now())),
);
let bombadilProcess = null;
let lastAttemptOutputPath = null;

const vite = spawn(
  process.execPath,
  [
    resolve(
      dirname(createRequire(import.meta.url).resolve("vite/package.json")),
      "bin/vite.js",
    ),
    "--host",
    "127.0.0.1",
    "--port",
    String(port),
    "--strictPort",
    "--clearScreen",
    "false",
    "--mode",
    "browser-test",
  ],
  {
    cwd: rootDir,
    stdio: ["ignore", "pipe", "pipe"],
  },
);

const viteOutput = [];
vite.stdout.on("data", (chunk) => bufferViteOutput(viteOutput, chunk));
vite.stderr.on("data", (chunk) => bufferViteOutput(viteOutput, chunk));
installSignalHandlers();

try {
  await waitForVite(vite, harnessUrl);

  const bombadilArgs = ["browser", "test", harnessUrl, "tests/bombadil/spec.ts"];
  if (!headed) {
    bombadilArgs.push("--headless");
  }
  if (!keepRunning && !replayRequested) {
    bombadilArgs.push("--exit-on-violation");
  }
  if (!hasOption(args, "--time-limit") && !hasOption(args, "--reproduce")) {
    bombadilArgs.push("--time-limit", process.env.BOMBADIL_TIME_LIMIT ?? "20s");
  }
  if (!hasOption(args, "--output-path")) {
    bombadilArgs.push("--output-path", defaultOutputPath);
  }
  bombadilArgs.push(...args);

  const outputPath = normalizeTraceOutputPath(outputPathFromArgs(bombadilArgs));
  if (outputPath !== "(bombadil default)") {
    setOutputPath(bombadilArgs, outputPath);
  }
  const chromeEnv = await chromePathEnvironment(runDirectoryForOutput(outputPath));
  const useProcessGroup = process.platform !== "win32";
  const runnerTimeoutMs = runnerTimeoutMillis(bombadilArgs);
  const result = await runWithWatchdogRetry({
    timeoutMs: runnerTimeoutMs,
    maxWatchdogRetries: 1,
    startAttempt: async (attempt) => {
      const attemptArgs = bombadilArgs.slice();
      if (attempt > 1 && outputPath !== "(bombadil default)") {
        setOutputPath(attemptArgs, retryOutputPath(outputPath, attempt - 1));
      }
      const attemptOutputPath = outputPathFromArgs(attemptArgs);
      lastAttemptOutputPath = attemptOutputPath;
      await writeRunReadme(attemptOutputPath, harnessUrl, attemptArgs);

      console.log(`[bombadil] harness: ${harnessUrl}`);
      console.log(`[bombadil] output: ${attemptOutputPath}`);
      bombadilProcess = spawn(resolveBin("bombadil"), attemptArgs, {
        cwd: rootDir,
        detached: useProcessGroup,
        env: {
          ...process.env,
          ...chromeEnv,
          RUST_LOG: process.env.BOMBADIL_RUST_LOG ?? "error",
        },
        stdio: "inherit",
      });
      return bombadilProcess;
    },
    stopTimedOutChild: (child) =>
      stopProcess(child, { killProcessGroup: useProcessGroup }),
    onRetry: ({ nextAttempt }) => {
      console.warn(
        `[bombadil] runner watchdog expired; retrying once with a fresh browser process (attempt ${nextAttempt}/2)`,
      );
    },
  });
  if (result.kind === "timeout") {
    throw new Error(
      `Bombadil did not exit before the runner watchdog (${runnerTimeoutMs}ms) after ${result.attempts} attempts`,
    );
  }
  process.exitCode = result.code ?? 1;
} catch (error) {
  process.exitCode = 1;
  console.error(`[bombadil] ${error instanceof Error ? error.message : String(error)}`);
  if (viteOutput.length > 0) {
    console.error("[vite output]");
    console.error(viteOutput.join(""));
  }
} finally {
  await stopProcess(bombadilProcess, {
    killProcessGroup: process.platform !== "win32",
  });
  await stopProcess(vite);
  printReproductionHandle(lastAttemptOutputPath, process.exitCode ?? 0);
}

function printReproductionHandle(outputPath, exitCode) {
  if (!outputPath || outputPath === "(bombadil default)" || replayRequested) {
    return;
  }
  const traceFile = resolve(rootDir, outputPath);
  const verdict = exitCode === 0 ? "PASSED" : `FAILED (exit ${exitCode})`;
  const lines = [
    "",
    "============== BOMBADIL REPRODUCTION HANDLE ==============",
    `Result: ${verdict}`,
    `Trace:  ${traceFile}`,
    "",
    "Replay this exact run (Bombadil has no --seed; the trace is the seed):",
    "",
    `  npm run test:ui:fuzz -- --reproduce ${shellQuote(traceFile)}`,
    "",
  ];
  if (process.env.CI) {
    lines.push(
      "This trace is uploaded as a CI artifact — 'desktop-ui-bombadil-trace'",
      "in the desktop-ui job, inside 'desktop-ui-qa-artifacts' in the QA sweep —",
      "kept on success too, so a failure can be bisected against a known-good",
      "trace. Download it, then point --reproduce at the extracted trace.bin.",
      "",
    );
  }
  lines.push("==========================================================");
  console.log(lines.join("\n"));
}

async function resolveChromeExecutable() {
  const explicit =
    process.env.BOMBADIL_CHROME_EXECUTABLE ??
    process.env.CHROME ??
    process.env.CHROME_PATH ??
    process.env.CHROME_BIN;
  if (explicit) {
    if (!existsSync(explicit)) {
      throw new Error(`configured Chrome executable does not exist: ${explicit}`);
    }
    return explicit;
  }

  try {
    const { chromium } = await import("playwright");
    const executablePath = chromium.executablePath();
    if (existsSync(executablePath)) {
      return executablePath;
    }
  } catch {}

  if (process.env.CI) {
    throw new Error(
      "Playwright Chromium is not installed; run `npx playwright install chromium` before Bombadil.",
    );
  }
  return null;
}

async function chromePathEnvironment(outputPath) {
  const chromeExecutable = await resolveChromeExecutable();
  if (!chromeExecutable) {
    return {};
  }

  const binDir = resolve(outputPath, "chrome-bin");
  await mkdir(binDir, { recursive: true });
  for (const name of ["chromium-browser", "chromium", "google-chrome", "chrome"]) {
    const wrapper = resolve(binDir, name);
    await writeFile(wrapper, `#!/bin/sh\nexec ${shellQuote(chromeExecutable)} "$@"\n`);
    await chmod(wrapper, 0o755);
  }

  console.log(`[bombadil] chrome: ${chromeExecutable}`);
  return {
    PATH: `${binDir}${delimiter}${process.env.PATH ?? ""}`,
    CHROME: process.env.CHROME ?? chromeExecutable,
    CHROME_PATH: process.env.CHROME_PATH ?? chromeExecutable,
    CHROME_BIN: process.env.CHROME_BIN ?? chromeExecutable,
  };
}

function shellQuote(value) {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

function resolveBin(name) {
  const suffix = process.platform === "win32" ? ".cmd" : "";
  const candidates = [
    resolve(rootDir, "node_modules", ".bin", `${name}${suffix}`),
    resolve(rootDir, "../..", "node_modules", ".bin", `${name}${suffix}`),
  ];
  return candidates.find((path) => existsSync(path)) ?? candidates[0];
}

function consumeFlag(values, flag) {
  const index = values.indexOf(flag);
  if (index < 0) {
    return false;
  }
  values.splice(index, 1);
  return true;
}

function hasOption(values, option) {
  return values.some((value) => value === option || value.startsWith(`${option}=`));
}

function outputPathFromArgs(values) {
  const index = values.indexOf("--output-path");
  if (index >= 0 && values[index + 1]) {
    return values[index + 1];
  }
  const assigned = values.find((value) => value.startsWith("--output-path="));
  return assigned ? assigned.slice("--output-path=".length) : "(bombadil default)";
}

function setOutputPath(values, outputPath) {
  const index = values.indexOf("--output-path");
  if (index >= 0) {
    values[index + 1] = outputPath;
    return;
  }
  const assigned = values.findIndex((value) => value.startsWith("--output-path="));
  if (assigned >= 0) {
    values[assigned] = `--output-path=${outputPath}`;
    return;
  }
  values.push("--output-path", outputPath);
}

function normalizeTraceOutputPath(outputPath) {
  if (!outputPath || outputPath === "(bombadil default)") {
    return outputPath;
  }
  const resolved = resolve(rootDir, outputPath);
  return extname(resolved) ? resolved : resolve(resolved, "trace.bin");
}

function runDirectoryForOutput(outputPath) {
  if (!outputPath || outputPath === "(bombadil default)") {
    return resolve(rootDir, "test-results", "bombadil", String(Date.now()));
  }
  return dirname(resolve(rootDir, outputPath));
}

function retryOutputPath(outputPath, retryNumber) {
  const resolved = resolve(rootDir, outputPath);
  return resolve(
    `${dirname(resolved)}-watchdog-retry-${retryNumber}`,
    basename(resolved),
  );
}

async function writeRunReadme(outputPath, harnessUrl, bombadilArgs) {
  if (outputPath === "(bombadil default)") {
    return;
  }
  const traceFile = resolve(rootDir, outputPath);
  const outputDir = dirname(traceFile);
  await mkdir(outputDir, { recursive: true });
  const inspectCommand = `npx bombadil browser inspect ${shellQuote(traceFile)}`;
  const reproduceCommand = `npm run test:ui:fuzz -- --reproduce ${shellQuote(traceFile)}`;
  const directCommand = `npx bombadil ${bombadilArgs.map(shellQuote).join(" ")}`;
  await writeFile(
    resolve(outputDir, "README.md"),
    [
      "# Bombadil Desktop UI Run",
      "",
      `Created: ${new Date().toISOString()}`,
      `Harness: ${harnessUrl}`,
      "",
      "Inspect the run:",
      "",
      "```bash",
      inspectCommand,
      "```",
      "",
      "Reproduce through the desktop npm wrapper:",
      "",
      "```bash",
      reproduceCommand,
      "```",
      "",
      "Direct Bombadil command used by the wrapper:",
      "",
      "```bash",
      directCommand,
      "```",
      "",
      "Notes:",
      "",
      "- The npm wrapper starts Vite on a fresh local port before replaying.",
      "- A watchdog retry writes to the adjacent `-watchdog-retry-1` directory so both attempts remain inspectable.",
      "- Use this directory path in GitHub bug issues as the artifact reference.",
      "- Bombadil has no --seed; `trace.bin` here IS the reproduction handle.",
      "- CI uploads this directory as the `desktop-ui-bombadil-trace` artifact on every run (success included), so failures can be bisected against a known-good trace.",
      "",
    ].join("\n"),
  );
}

function bufferViteOutput(buffer, chunk) {
  buffer.push(String(chunk));
  while (buffer.length > 20) {
    buffer.shift();
  }
}

function runnerTimeoutMillis(values) {
  if (process.env.BOMBADIL_RUNNER_TIMEOUT_MS) {
    const value = Number(process.env.BOMBADIL_RUNNER_TIMEOUT_MS);
    if (Number.isFinite(value) && value > 0) {
      return value;
    }
    throw new Error(
      `invalid BOMBADIL_RUNNER_TIMEOUT_MS: ${process.env.BOMBADIL_RUNNER_TIMEOUT_MS}`,
    );
  }

  const timeLimitMs = timeLimitMillis(values);
  if (timeLimitMs === null) {
    return null;
  }
  return Math.max(timeLimitMs * 3, timeLimitMs + 30_000);
}

function timeLimitMillis(values) {
  const index = values.indexOf("--time-limit");
  if (index >= 0) {
    return parseDurationMillis(values[index + 1]);
  }
  const assigned = values.find((value) => value.startsWith("--time-limit="));
  if (assigned) {
    return parseDurationMillis(assigned.slice("--time-limit=".length));
  }
  return null;
}

function parseDurationMillis(value) {
  const match = /^(\d+(?:\.\d+)?)([smhd])$/.exec(value ?? "");
  if (!match) {
    throw new Error(`invalid --time-limit: ${value}`);
  }
  const amount = Number(match[1]);
  const unit = match[2];
  const scale =
    unit === "s"
      ? 1_000
      : unit === "m"
        ? 60_000
        : unit === "h"
          ? 3_600_000
          : 86_400_000;
  return amount * scale;
}

async function waitForVite(process, url) {
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    if (process.exitCode !== null) {
      throw new Error(`Vite exited early with status ${process.exitCode}`);
    }
    try {
      const response = await fetch(url, { method: "HEAD" });
      if (response.ok) {
        return;
      }
    } catch {}
    await delay(200);
  }
  throw new Error(`timed out waiting for Vite at ${url}`);
}

function delay(ms) {
  return new Promise((resolveDelay) => setTimeout(resolveDelay, ms));
}

function installSignalHandlers() {
  for (const signal of ["SIGINT", "SIGTERM"]) {
    process.once(signal, () => {
      void (async () => {
        await stopProcess(bombadilProcess, {
          killProcessGroup: process.platform !== "win32",
        });
        await stopProcess(vite);
        process.exit(signal === "SIGINT" ? 130 : 143);
      })();
    });
  }
}
