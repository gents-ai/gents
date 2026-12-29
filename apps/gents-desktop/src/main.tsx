import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { applyChosenAppearance } from "./ui/preferences";
import { sendAppOpened, system24HourClock } from "./lib/nativeShell";
import { isMacTauriShell } from "./lib/shellPlatform";
import { setSystem24Hour } from "./ui/lib/times";

applyChosenAppearance();
sendAppOpened();
if (isMacTauriShell())
  void system24HourClock().then(setSystem24Hour, (error: unknown) =>
    console.warn("system clock not read", error),
  );

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
