import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { applyChosenAppearance } from "./ui/preferences";
import { sendAppOpened } from "./lib/nativeShell";

applyChosenAppearance();
sendAppOpened();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
