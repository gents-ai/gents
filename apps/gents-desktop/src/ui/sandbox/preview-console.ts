import type { PreviewConsoleEntry } from "./protocol";

function describe(value: unknown): string {
  try {
    return String(value);
  } catch {
    return "[unprintable]";
  }
}

/* The opaque frame's errors do not bubble to the preview window. Bound them
   on both sides of the port, before shipping them to the node. */
export function capturePreviewConsole(emit: (entry: PreviewConsoleEntry) => void) {
  const seen = new Set<string>();
  const record = ({ level, text }: PreviewConsoleEntry) => {
    const line = text.slice(0, 600);
    if (seen.size >= 40 || seen.has(line)) return;
    seen.add(line);
    emit({ level, text: line });
  };
  const error = console.error;
  console.error = (...args) => {
    record({ level: "error", text: args.map(describe).join(" ") });
    error(...args);
  };
  window.addEventListener("error", (event) =>
    record({ level: "exception", text: event.message }),
  );
  window.addEventListener("unhandledrejection", (event) =>
    record({ level: "exception", text: describe(event.reason) }),
  );
  return record;
}
