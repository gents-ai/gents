import { inNativeShell as inTauri, windowLabel } from "./nativeShell";

// Main stays alive while a runtime or another window still needs it. It is
// the sole automatic startup/recovery owner for the shared backend.
export function ownsAutomaticRecovery(): boolean {
  return !inTauri() || isMobileTauriShell() || windowLabel() === "main";
}

// iPadOS also reports MacIntel, so a touch screen rules macOS out.
export function isMacTauriShell(): boolean {
  return (
    inTauri() &&
    navigator.platform.toUpperCase().includes("MAC") &&
    navigator.maxTouchPoints === 0
  );
}

export function isWindowsTauriShell(): boolean {
  return inTauri() && navigator.platform.toUpperCase().startsWith("WIN");
}

export function isLinuxTauriShell(): boolean {
  return (
    inTauri() &&
    navigator.platform.toUpperCase().includes("LINUX") &&
    !isMobileTauriShell()
  );
}

export function isMobileTauriShell(): boolean {
  return inTauri() && /Android|iPhone|iPad|iPod/i.test(navigator.userAgent);
}

export function isDesktopTauriShell(): boolean {
  return inTauri() && !isMobileTauriShell();
}

export function supportsLocalManagedServer(): boolean {
  return !inTauri() || isMacTauriShell() || isLinuxTauriShell();
}

export function headerIsWindowBar(): boolean {
  return isWindowsTauriShell();
}

export function applyShellPlatform(root: HTMLElement = document.documentElement) {
  if (isMacTauriShell()) {
    root.dataset.shell = "mac";
  } else if (isWindowsTauriShell()) {
    root.dataset.shell = "windows";
  } else if (isLinuxTauriShell()) {
    root.dataset.shell = "linux";
  }
}

export function revealInFolderLabel(): string | null {
  if (isMacTauriShell()) return "Reveal in Finder";
  if (isWindowsTauriShell()) return "Show in Explorer";
  if (isLinuxTauriShell()) return "Show in folder";
  return null;
}
