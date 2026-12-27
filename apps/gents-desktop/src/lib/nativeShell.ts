/* The only app module that imports Tauri; the bridge's commands go through
   the client package. */
import { Channel, invoke } from "@tauri-apps/api/core";
import { emitTo } from "@tauri-apps/api/event";
import { homeDir } from "@tauri-apps/api/path";
import { getCurrentWindow, Window } from "@tauri-apps/api/window";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import type { ZoomAction } from "../ui/lib/zoom";

export const inNativeShell = () =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** The isolated preview webview exposes this command, not the Desktop User bridge. */
export function invokePreview<T>(verb: string, body: unknown) {
  return invoke<T>("preview", { verb, body });
}

export const windowLabel = () => getCurrentWindow().label;

/** The label of a plugin's own window, spelled as the shell spells it
    (`label_for` in `bridge/plugin_window.rs`): the id's UTF-8 bytes in hex,
    so every label matches the plugin windows' capability glob. */
export const pluginWindowLabel = (pluginId: string) =>
  `gents-plugin-${Array.from(new TextEncoder().encode(pluginId), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("")}`;

/** whether a window with this label is open */
export async function windowOpen(label: string): Promise<boolean> {
  return (await Window.getByLabel(label)) !== null;
}

/** Closes plugin `pluginId`'s own window, when one is open. */
export async function closePluginWindow(pluginId: string) {
  await (await Window.getByLabel(pluginWindowLabel(pluginId)))?.close();
}

/** Sent to the main view when a plugin's own window opens or closes
    (`PLUGIN_WINDOW_EVENT` in `bridge/plugin_window.rs`). */
export const PLUGIN_WINDOW_EVENT = "desktop://plugin-window";
export type PluginWindowChange = { pluginId: string; open: boolean };

/** Sent to the main view with a place to open, from a plugin's page in a
    window of its own or from the menu bar menu (`MAIN_NAVIGATE_EVENT` in
    `bridge/mod.rs`). */
export const MAIN_NAVIGATE_EVENT = "desktop://main-navigate";
export type MainNavigation = { path: string };

/** From a plugin's own window: opens `path` in the main view, which comes
    forward. */
export function navigateMainWindow(path: string) {
  return invoke<void>("desktop_plugin_window_navigate", { path });
}

/** From the main view, when a plugin's question is waiting: comes forward if
    a plugin's own window has focus, where the person would not see it. */
export function bringPluginPromptForward() {
  return invoke<boolean>("desktop_plugin_prompt_to_main");
}

/** Whether a window of the app that would show a notice itself has focus
    (`desktop_app_in_front`): a plugin's own window counts only with
    `pages`, since it shows one page. Only the main view and a plugin's own
    window may ask. */
export function appInFront(pages: boolean) {
  return invoke<boolean>("desktop_app_in_front", { pages });
}

export function sendAppOpened() {
  if (inNativeShell() && windowLabel() === "main") {
    void invoke("product_telemetry_app_opened").catch(() => {});
  }
}

export type ProductTelemetryStatus = { configured: boolean; enabled: boolean };

export function productTelemetryStatus(): Promise<ProductTelemetryStatus> {
  if (!inNativeShell()) return Promise.resolve({ configured: false, enabled: false });
  return invoke("product_telemetry_status");
}

export function setProductTelemetry(enabled: boolean): Promise<ProductTelemetryStatus> {
  return invoke("product_telemetry_set_enabled", { enabled });
}

export function minimizeWindow() {
  void getCurrentWindow().minimize();
}

export function toggleMaximizeWindow() {
  void getCurrentWindow().toggleMaximize();
}

export function closeWindow() {
  void getCurrentWindow().close();
}

export function onMaximizedChange(handler: (maximized: boolean) => void): () => void {
  const appWindow = getCurrentWindow();
  let unlisten: (() => void) | undefined;
  let stopped = false;
  const sync = async () => handler(await appWindow.isMaximized());
  void sync();
  void appWindow
    .onResized(() => void sync())
    .then((stop) => (stopped ? stop() : (unlisten = stop)));
  return () => {
    stopped = true;
    unlisten?.();
  };
}

/** The native window gaining focus. Focus moving between the shell and a
    plugin's frame inside it is not this, unlike the DOM's window focus. */
export function onWindowFocused(handler: () => void): () => void {
  let unlisten: (() => void) | undefined;
  let stopped = false;
  void getCurrentWindow()
    .onFocusChanged(({ payload: focused }) => {
      if (focused) handler();
    })
    .then((stop) => (stopped ? stop() : (unlisten = stop)));
  return () => {
    stopped = true;
    unlisten?.();
  };
}

/** Brings this view forward. The main view asks the shell, which first
    unhides an app the system hid whole (a quiet login launch, Hide Gents);
    a window alone cannot. */
export async function showAndFocusWindow() {
  const appWindow = getCurrentWindow();
  if (appWindow.label === "main") return invoke<void>("desktop_show_main");
  await appWindow.show();
  await appWindow.setFocus();
}

export function setWindowTitle(title: string) {
  void getCurrentWindow().setTitle(title);
}

/** null leaves the window to follow the system's appearance */
export function setWindowTheme(theme: "light" | "dark" | null) {
  void getCurrentWindow()
    .setTheme(theme)
    .catch(() => {});
}

export function listenToWindow<T>(
  event: string,
  handler: (payload: T) => void,
): Promise<() => void> {
  return getCurrentWindow().listen<T>(event, ({ payload }) => handler(payload));
}

/** Sent to the main view when the system opens the app with links; it
    takes them with `takeOpenedLinks`. */
export const OPEN_LINK_EVENT = "desktop://open-link";

/** The `gents:` links the system has opened the app with since the last
    take. Only the main view takes them. */
export function takeOpenedLinks(): Promise<string[]> {
  return invoke<string[]>("desktop_take_links");
}

export function reportSwipeScrollEdges(edges: { left: boolean; right: boolean }) {
  return invoke<void>("swipe_scroll_edges", edges);
}

export function announceWindowSetupComplete() {
  return invoke<void>("desktop_window_setup_complete");
}

/** a UX plugin's page in a window of its own, or that window brought
    forward when it is already open */
export function openPluginWindow(request: {
  pluginId: string;
  nodeDid: string | null;
  title: string;
}) {
  return invoke<void>("desktop_open_plugin_window", request);
}

type DirectoryDialog = (options: {
  defaultPath?: string | null;
  title?: string;
}) => Promise<string | null>;

/* the browser test harness has no shell, and stands in its own folder dialog */
let directoryDialogForTests: DirectoryDialog | null = null;

export function setDirectoryDialogForTests(dialog: DirectoryDialog | null) {
  directoryDialogForTests = dialog;
}

export const canPickDirectory = () =>
  inNativeShell() || directoryDialogForTests !== null;

export async function confirmPluginMessage(
  plugin: string,
  content: string,
): Promise<boolean> {
  const message = `${plugin} wants to send this message to the selected chat:\n\n${content}`;
  if (!inNativeShell()) return window.confirm(message);
  const { confirm } = await import("@tauri-apps/plugin-dialog");
  return confirm(message, {
    title: `Message from ${plugin}`,
    okLabel: "Send message",
    cancelLabel: "Cancel",
  });
}

export interface EvalOAuthConfirmProfile {
  profileId: string;
  displayName?: string | null;
  providerKind?: string | null;
  modelName: string;
  authKind?: string | null;
  oauthAccountsReady: number;
}

export interface EvalOAuthConfirmRunSummary {
  definitionId: string;
  split: string;
  caseCount: number | null;
  cellCount: number;
  trialsPerCase: number;
  concurrency: number;
  plannedSlots: number | null;
}

export interface EvalOAuthConfirmDetail {
  /** Trusted verified page listing (`page/<id>`). */
  pageListing: string;
  nodeLabel: string;
  nodeDid: string;
  profiles: readonly EvalOAuthConfirmProfile[];
  runs: readonly EvalOAuthConfirmRunSummary[];
  totalPlannedSlots: number | null;
}

function sanitizeDialogLabel(value: string, maxLength = 80): string {
  const cleaned = value.replace(/[\p{Cc}\p{Cf}]+/gu, " ").trim();
  if (!cleaned) return "unknown";
  return cleaned.length > maxLength ? `${cleaned.slice(0, maxLength - 1)}…` : cleaned;
}

export async function confirmEvalOAuthLaunch(
  detail: EvalOAuthConfirmDetail,
): Promise<boolean> {
  const profileLines = detail.profiles.map((profile) => {
    const label = sanitizeDialogLabel(profile.displayName || profile.profileId);
    const provider = profile.providerKind
      ? `${sanitizeDialogLabel(profile.providerKind, 32)} · `
      : "";
    const model = sanitizeDialogLabel(profile.modelName, 64);
    const accounts =
      profile.oauthAccountsReady === 1
        ? "1 OAuth account"
        : `${profile.oauthAccountsReady} OAuth accounts`;
    return `• ${label} (${provider}${model}, ${accounts})`;
  });
  const runLines = detail.runs.map((run) => {
    const def = sanitizeDialogLabel(run.definitionId, 64);
    const cases =
      run.caseCount !== null
        ? `${run.caseCount} case${run.caseCount === 1 ? "" : "s"}`
        : `${run.split} split`;
    const slots =
      run.plannedSlots !== null ? ` · ${run.plannedSlots} planned slots` : "";
    return `• ${def} (${cases} × ${run.cellCount} cell${run.cellCount === 1 ? "" : "s"} × ${run.trialsPerCase} trial${run.trialsPerCase === 1 ? "" : "s"}, concurrency ${run.concurrency}${slots})`;
  });
  const runPhrase =
    detail.runs.length === 1
      ? "an evaluation run"
      : `${detail.runs.length} evaluation runs`;
  const totalSlotsLine =
    detail.totalPlannedSlots !== null
      ? `Total planned trial slots: ${detail.totalPlannedSlots}\n\n`
      : "";
  const page = sanitizeDialogLabel(detail.pageListing, 80);
  const nodeLabel = sanitizeDialogLabel(detail.nodeLabel, 64);
  const nodeDid = sanitizeDialogLabel(detail.nodeDid, 64);
  const nodeDisplay = nodeLabel === nodeDid ? nodeDid : `${nodeLabel} (${nodeDid})`;
  const message =
    `Page ${page} wants to launch ${runPhrase} on ${nodeDisplay} using subscription OAuth credentials:\n\n` +
    `Runs:\n${runLines.join("\n")}\n\n` +
    totalSlotsLine +
    `OAuth profiles:\n${profileLines.join("\n")}\n\n` +
    `This will spend usage from those signed-in provider accounts. Continue?`;
  if (!inNativeShell()) return window.confirm(message);
  const { confirm } = await import("@tauri-apps/plugin-dialog");
  return confirm(message, {
    title: "Confirm OAuth eval launch",
    okLabel: "Launch eval",
    cancelLabel: "Cancel",
  });
}

export async function pickDirectory(options: {
  defaultPath?: string | null;
  title?: string;
}): Promise<string | null> {
  if (directoryDialogForTests) return directoryDialogForTests(options);
  if (!canPickDirectory()) return null;
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({
    directory: true,
    multiple: false,
    defaultPath: options.defaultPath ?? undefined,
    title: options.title,
  });
  return typeof picked === "string" ? picked : null;
}

/** Whether the desktop app may post notifications: the plugin answers
    only granted or not, so asking again is what tells a refusal from a
    question never asked. */
export async function notificationsGranted(): Promise<boolean> {
  return (await import("@tauri-apps/plugin-notification")).isPermissionGranted();
}

export function macNotificationPermission() {
  return invoke<"granted" | "denied" | "default">("desktop_notification_permission");
}

export function requestMacNotifications() {
  return invoke<"granted" | "denied" | "default">("desktop_request_notifications");
}

export function openNotificationSettings(): Promise<void> {
  return invoke<void>("desktop_open_notification_settings");
}

export async function requestNotifications() {
  return (await import("@tauri-apps/plugin-notification")).requestPermission();
}

/** Posts a notification, settling once the system took it or failing with
    why it didn't. The plugin's sendNotification neither waits for nor
    returns the native call, so a refusal would vanish; this is the call it
    makes. */
export async function postNotification(options: { title: string; body?: string }) {
  await invoke("plugin:notification|notify", { options });
}

/** Tells a view its notification was clicked, with the id it posted it under
    and the view the click opens in, which the shell brought forward. */
export const NOTIFICATION_CLICKED_EVENT = "desktop://notification-clicked";
export type NotificationClick = { id: string; window?: string };

/** Sent to a view to open one of the app's places there, from the window
    that heard a notification's click. */
export const OPEN_PLACE_EVENT = "desktop://open-place";
export type OpenPlace = { path: string; nodeDid: string | null };

/** Opens `path` in the view labelled `label`, on node `nodeDid`: each view
    has a node of its own, and a place that names none is read against it. */
export function openPlaceIn(label: string, path: string, nodeDid: string | null) {
  return emitTo(label, OPEN_PLACE_EVENT, { path, nodeDid } satisfies OpenPlace);
}

/** Posts a notification whose click this view hears about, on macOS:
    `reportsClick` says whether it will. */
export function postClickableNotification(options: {
  title: string;
  body?: string;
  id: string;
}): Promise<{ reportsClick: boolean }> {
  return invoke("desktop_post_notification", options);
}

/** Removes this view's notifications posted under `ids` from the system's
    notification centre, delivered or still pending, on macOS; the system
    doesn't confirm it. */
export function withdrawNotifications(ids: string[]): Promise<void> {
  return invoke<void>("desktop_withdraw_notifications", { ids });
}

/** What the menu bar icon and its menu show: how many things wait on the
    person, which also marks the icon, and how many sessions are working. */
export type MenuBarStatus = { waiting: number; working: number };

export function setMenuBarStatus(status: MenuBarStatus) {
  return invoke<void>("desktop_set_menu_bar_status", status);
}

/** Whether the Gents icon shows in the menu bar, a setting the macOS shell
    keeps itself (`bridge/menu_bar.rs`). */
export function menuBarShown() {
  return invoke<boolean>("desktop_menu_bar_shown");
}

/** Shows or hides the menu bar icon at once and keeps the choice. */
export function setMenuBarShown(shown: boolean) {
  return invoke<void>("desktop_set_menu_bar_shown", { shown });
}

/** Whether Gents starts when the person signs in, read from the system's
    login entry (`bridge/run_on_startup.rs`); null where this build can't. */
export function runOnStartup() {
  return invoke<boolean | null>("desktop_run_on_startup");
}

/** Makes or removes the login entry at once. */
export function setRunOnStartup(on: boolean) {
  return invoke<void>("desktop_set_run_on_startup", { on });
}

export async function homeFolder(): Promise<string | null> {
  if (!inNativeShell()) return null;
  return homeDir();
}

export function revealInFolder(path: string): Promise<void> {
  return invoke<void>("desktop_reveal_in_folder", { path });
}

export function openWithOpener(url: string): Promise<void> {
  return invoke<void>("desktop_open_url", { url });
}

let currentZoom = 1;

export function setWebviewZoom(level: number) {
  currentZoom = level;
  void getCurrentWebview()
    .setZoom(level)
    .catch((error) => console.warn("could not zoom the window", error));
}

/** Calls `handle` with each step the shell's View menu asks of this window. */
export function onZoomMenu(handle: (action: ZoomAction) => void) {
  const stop = getCurrentWebviewWindow().listen<string>("zoom", (event) => {
    if (event.payload === "in" || event.payload === "out" || event.payload === "reset")
      handle(event.payload);
  });
  return () => void stop.then((unlisten) => unlisten());
}

export async function pickFiles(): Promise<string[]> {
  if (!inNativeShell()) return [];
  const { open } = await import("@tauri-apps/plugin-dialog");
  const selected = await open({
    multiple: true,
    directory: false,
    title: "Attach files",
  });
  return typeof selected === "string" ? [selected] : (selected ?? []);
}

/** A `.pack` file the person picks to install, or null when they cancel. */
export async function pickPackFile(): Promise<string | null> {
  if (!inNativeShell()) return null;
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({
    multiple: false,
    directory: false,
    title: "Install from file",
    filters: [{ name: "Pack", extensions: ["pack"] }],
  });
  return typeof picked === "string" ? picked : null;
}

export async function listenFileDrop(
  handler: (event: { type: string; paths?: string[]; x: number; y: number }) => void,
): Promise<() => void> {
  if (!inNativeShell()) return () => {};
  let sequence = 0;
  return getCurrentWebview().onDragDropEvent(({ payload }) => {
    const observed = ++sequence;
    if (payload.type === "leave") {
      handler({ type: "leave", x: 0, y: 0 });
      return;
    }
    void getCurrentWindow()
      .scaleFactor()
      .then((scale) => {
        if (payload.type !== "drop" && observed !== sequence) return;
        handler({
          type: payload.type,
          paths: "paths" in payload ? payload.paths : undefined,
          x: payload.position.x / scale / currentZoom,
          y: payload.position.y / scale / currentZoom,
        });
      })
      .catch(() => {
        if (observed === sequence) handler({ type: "leave", x: 0, y: 0 });
      });
  });
}

/* ---- the browser panel's pages, native views beneath the app's webview
   (bridge/browser.rs). A command that changes what shows carries the
   window's increasing `seq`, so one arriving late is dropped. ---- */

export type BrowserRect = { x: number; y: number; width: number; height: number };
export type BrowserPlacement = {
  bounds: BrowserRect;
  open: BrowserRect;
  solids: BrowserRect[];
  radius: number;
};

/** Loads an address, a search result or a local file into a tab, making
    the tab if it's new; rejects with why it can't, such as a missing file. */
export function browserOpen(tab: string, url: string): Promise<void> {
  return invoke("browser_open", { tab, url });
}

export function browserSelect(tab: string | null, seq: number): Promise<void> {
  return invoke("browser_select", { tab, seq });
}

export function browserPlace(placement: BrowserPlacement, seq: number): Promise<void> {
  return invoke("browser_place", { placement, seq });
}

export function browserHide(seq: number): Promise<void> {
  return invoke("browser_hide", { seq });
}

export function browserGo(
  tab: string,
  action: "back" | "forward" | "reload" | "stop",
): Promise<void> {
  return invoke("browser_go", { tab, action });
}

export function browserCloseTab(tab: string, seq: number): Promise<void> {
  return invoke("browser_close_tab", { tab, seq });
}

export function browserClose(seq: number): Promise<void> {
  return invoke("browser_close", { seq });
}

/** The program in front in a shell, and the folder the shell is in. */
export type TerminalNow = { program: string | null; cwd: string | null };

/** Bytes a shell wrote, or its end. */
export type TerminalEvent = ArrayBuffer | { exit: number };

/** Whether the person allows a terminal, asking them in a system dialog if
    they haven't yet. The answer is kept until `terminalDisallow`. */
export function terminalAllow(): Promise<boolean> {
  return invoke("terminal_allow");
}

/** Forgets that they allowed it, and ends every shell. */
export function terminalDisallow(): Promise<void> {
  return invoke("terminal_disallow");
}

/** Starts a shell on this computer (`bridge/terminal.rs`). It asks as
    `terminalAllow` does, and rejects if they decline. Answers with the folder it started in, the home folder when
    `cwd` isn't there. */
export function terminalOpen(
  request: { id: string; cwd: string | null; cols: number; rows: number },
  onEvent: (event: TerminalEvent) => void,
): Promise<TerminalNow> {
  const events = new Channel<TerminalEvent>();
  events.onmessage = onEvent;
  return invoke("terminal_open", { ...request, events });
}

export function terminalNow(id: string): Promise<TerminalNow> {
  return invoke("terminal_now", { id });
}

export function terminalInput(id: string, data: string): Promise<void> {
  return invoke("terminal_input", { id, data });
}

/** Reports output as drawn; the shell waits when too much is not. */
export function terminalDrawn(id: string, bytes: number): Promise<void> {
  return invoke("terminal_drawn", { id, bytes });
}

export function terminalResize(id: string, cols: number, rows: number): Promise<void> {
  return invoke("terminal_resize", { id, cols, rows });
}

/** Ends a shell and what still runs in it. */
export function terminalClose(id: string): Promise<void> {
  return invoke("terminal_close", { id });
}

/** Ends every shell, such as those a reloaded page left. */
export function terminalReset(): Promise<void> {
  return invoke("terminal_reset");
}

/** One file to open, picked in the system's dialog. */
export async function pickFile(title: string): Promise<string | null> {
  if (!inNativeShell()) return null;
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({ multiple: false, directory: false, title });
  return typeof picked === "string" ? picked : null;
}

export class CameraRefusedError extends Error {
  constructor() {
    super(
      "Gents can't use the camera. Allow it in the phone's settings for Gents, or type the address.",
    );
  }
}

/** Whether a scan ended because the person closed the scanner. External
    premise: the barcode scanner plugin rejects a cancelled scan with the
    message `cancelled` on Android and iOS. */
function scanCancelled(cause: unknown) {
  const message = cause instanceof Error ? cause.message : cause;
  return message === "cancelled";
}

/** Opens the camera until it reads a QR code and returns what the code holds:
    the node address a computer running Gents shows under Other devices, or
    `null` when the person closes the scanner. */
export async function scanNodeAddress(): Promise<string | null> {
  const { checkPermissions, Format, requestPermissions, scan } =
    await import("@tauri-apps/plugin-barcode-scanner");
  let permission = await checkPermissions();
  if (permission !== "granted") permission = await requestPermissions();
  if (permission !== "granted") throw new CameraRefusedError();
  try {
    const scanned = await scan({ formats: [Format.QRCode] });
    return scanned.content.trim();
  } catch (cause) {
    if (scanCancelled(cause)) return null;
    throw cause;
  }
}
