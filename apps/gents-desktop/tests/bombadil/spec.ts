import { always, eventually } from "@antithesishq/bombadil";
import { actions, extract } from "@antithesishq/bombadil/browser";
import { defaultActions as browserActions } from "@antithesishq/bombadil/browser/defaults";
export * from "@antithesishq/bombadil/browser/defaults";

/* Bombadil puts a line that uses `window` at the top of every script, for
   its coverage. A worker has no window, so the one that colors code stops on
   that line, and the app shows the code uncolored. Any other console error
   still fails the run. */
const BOMBADILS_OWN_LINE = /^Error: window is not defined\n\s+at \S+:1:1$/;
const consoleErrors = extract((state) =>
  state.console.filter(
    ({ level, args }) => level === "error" && !BOMBADILS_OWN_LINE.test(String(args[0])),
  ),
);
export const noConsoleErrors = always(() => consoleErrors.current.length === 0);

const shellState = extract((state) => {
  const document = state.document;
  const errorBanner = document.querySelector('[data-testid="error-banner"]');
  const surfaceSelectors = [
    '[data-testid="app-shell"]',
    '[data-testid="setup-screen"]',
    '[data-testid="startup-screen"]',
  ];
  return {
    shellMounted: Boolean(document.querySelector('[data-testid="app-shell"]')),
    errorBanner: {
      visible: Boolean(errorBanner),
      message: normalizeText(
        errorBanner?.querySelector(".error-banner-message")?.textContent ?? "",
      ),
      isAlert: errorBanner?.getAttribute("role") === "alert",
      copyActionCount: errorBanner?.querySelectorAll("button.copy-button").length ?? 0,
      dismissActionCount:
        errorBanner?.querySelectorAll('[data-testid="error-banner-dismiss"]').length ??
        0,
    },
    documentWidth: Math.max(
      document.documentElement.scrollWidth,
      document.body?.scrollWidth ?? 0,
    ),
    viewportWidth: document.defaultView?.innerWidth ?? 0,
    primarySurfaceCount: surfaceSelectors.filter((selector) =>
      document.querySelector(selector),
    ).length,
  };
});

export const defaultActions = actions(() =>
  shellState.current.shellMounted ? browserActions.generate() : ["Wait"],
);

const transcriptCards = extract((state) => {
  return Array.from(
    state.document.querySelectorAll('[data-testid="transcript-panel"] .message-card'),
  ).map((card) => {
    const role = normalizeText(card.querySelector(".message-role")?.textContent ?? "");
    const content = normalizeText(
      card.querySelector(".message-content")?.textContent ?? "",
    );
    return { role, content };
  });
});

const unnamedButtons = extract((state) => {
  return Array.from(state.document.querySelectorAll("button"))
    .filter((button) => !button.disabled)
    .map((button) => {
      const label =
        button.getAttribute("aria-label") ??
        button.getAttribute("title") ??
        button.textContent ??
        "";
      return normalizeText(label);
    })
    .filter((label) => label.length === 0);
});

const tablistSelectionProblems = extract((state) => {
  return Array.from(state.document.querySelectorAll('[role="tablist"]'))
    .map((tablist) => {
      const tabs = Array.from(tablist.querySelectorAll('[role="tab"]'));
      const selected = tabs.filter(
        (tab) => tab.getAttribute("aria-selected") === "true",
      );
      const hasInteractiveControls = Boolean(
        tablist.querySelector("button, a, input, select, textarea, [tabindex]"),
      );
      return {
        label:
          tablist.getAttribute("aria-label") ??
          normalizeText(tablist.textContent ?? ""),
        hasInteractiveControls,
        tabCount: tabs.length,
        selectedCount: selected.length,
      };
    })
    .filter(
      (entry) =>
        (entry.hasInteractiveControls || entry.tabCount > 0) &&
        (entry.tabCount === 0 || entry.selectedCount !== 1),
    );
});

const tabPanelRelationshipProblems = extract((state) => {
  const issues: string[] = [];
  for (const tab of Array.from(state.document.querySelectorAll('[role="tab"]'))) {
    if (tab.getAttribute("aria-selected") !== "true") {
      continue;
    }
    const panelId = tab.getAttribute("aria-controls") ?? "";
    const tabId = tab.getAttribute("id") ?? "";
    const label = normalizeText(tab.textContent ?? tabId);
    if (!panelId) {
      issues.push(`${label}: selected tab is missing aria-controls`);
      continue;
    }
    const panel = state.document.getElementById(panelId);
    if (!panel) {
      issues.push(`${label}: controlled panel ${panelId} is missing`);
      continue;
    }
    if (panel.getAttribute("role") !== "tabpanel") {
      issues.push(`${label}: controlled element ${panelId} is not a tabpanel`);
    }
    if (tabId && panel.getAttribute("aria-labelledby") !== tabId) {
      issues.push(`${label}: panel ${panelId} does not point back to ${tabId}`);
    }
  }
  return issues;
});

const duplicateDomIds = extract((state) => {
  const counts = new Map<string, number>();
  for (const element of Array.from(state.document.querySelectorAll("[id]"))) {
    const id = element.getAttribute("id") ?? "";
    counts.set(id, (counts.get(id) ?? 0) + 1);
  }
  return Array.from(counts.entries())
    .filter(([, count]) => count > 1)
    .map(([id, count]) => `${id} (${count})`);
});

const dialogProblems = extract((state) => {
  const dialogs = Array.from(state.document.querySelectorAll('[role="dialog"]'));
  const issues: string[] = [];
  /* a list opened from a dialog is drawn inside that dialog's own layer, and
     each dialog may have one */
  const openedFrom = (dialog: Element) =>
    dialog.getAttribute("data-slot") === "popover-content"
      ? dialogs.find(
          (other) =>
            other !== dialog &&
            other.closest("[data-base-ui-portal]")?.contains(dialog),
        )
      : undefined;
  if (new Set(dialogs.map(openedFrom)).size < dialogs.length) {
    const named = dialogs.map(
      (dialog) =>
        `${dialog.getAttribute("data-slot") ?? dialog.tagName.toLowerCase()} "${accessibleName(dialog, state.document)}" ${dialog.getAttribute("data-open") === null ? "closing" : "open"}`,
    );
    issues.push(
      `expected at most one dialog, found ${dialogs.length}: ${named.join("; ")}`,
    );
  }
  for (const dialog of dialogs) {
    if (!accessibleName(dialog, state.document)) {
      issues.push("dialog is missing an accessible name");
    }
    const slot = dialog.getAttribute("data-slot");
    if (
      (slot === "dialog-content" || slot === "alert-dialog-content") &&
      dialog.getAttribute("aria-modal") !== "true"
    ) {
      issues.push("dialog is missing aria-modal=true");
    }
  }
  return issues;
});

const emptyPrimarySurfaceProblems = extract((state) => {
  const surfaces = [
    '[data-testid="app-shell"]',
    '[data-testid="setup-screen"]',
    '[data-testid="startup-screen"]',
    '[data-testid="sessions-screen"]',
    '[data-testid="session-screen"]',
  ];
  return surfaces
    .map((selector) => {
      const surface = state.document.querySelector(selector);
      return {
        selector,
        mounted: Boolean(surface),
        textLength: normalizeText(surface?.textContent ?? "").length,
        declaresLoading: Boolean(
          surface?.querySelector('[role="status"], [aria-busy="true"]'),
        ),
      };
    })
    .filter((surface) => surface.mounted && surface.textLength === 0);
});

export const desktop_shell_stays_mounted = always(
  eventually(() => shellState.current.shellMounted).within(5, "seconds"),
);

export const desktop_shell_has_one_primary_surface = always(
  eventually(() => shellState.current.primarySurfaceCount === 1).within(5, "seconds"),
);

export const desktop_global_errors_are_actionable = always(() => {
  const banner = shellState.current.errorBanner;
  return (
    !banner.visible ||
    (banner.message.length > 0 &&
      banner.isAlert &&
      banner.copyActionCount === 1 &&
      banner.dismissActionCount === 1)
  );
});

export const desktop_shell_does_not_horizontally_overflow = always(
  () => shellState.current.documentWidth <= shellState.current.viewportWidth + 2,
);

export const visible_tablists_have_one_selected_tab = always(
  () => tablistSelectionProblems.current.length === 0,
);

export const selected_tabs_control_visible_panels = always(
  () => tabPanelRelationshipProblems.current.length === 0,
);

export const desktop_shell_has_no_duplicate_dom_ids = always(
  () => duplicateDomIds.current.length === 0,
);

export const desktop_shell_does_not_stack_dialogs = always(
  () => dialogProblems.current.length === 0,
);

export const desktop_primary_surfaces_are_never_blank = always(
  () =>
    emptyPrimarySurfaceProblems.current.filter((surface) => !surface.declaresLoading)
      .length === 0,
);

export const desktop_primary_surfaces_settle = always(
  eventually(() => emptyPrimarySurfaceProblems.current.length === 0).within(
    5,
    "seconds",
  ),
);

export const transcript_does_not_render_adjacent_duplicate_messages = always(() => {
  const rows = transcriptCards.current;
  for (let index = 1; index < rows.length; index += 1) {
    const previous = rows[index - 1];
    const current = rows[index];
    if (
      previous.role &&
      current.role &&
      previous.content &&
      current.content &&
      previous.role === current.role &&
      previous.content === current.content
    ) {
      return false;
    }
  }
  return true;
});

export const enabled_buttons_have_accessible_names = always(
  () => unnamedButtons.current.length === 0,
);

function normalizeText(value: string) {
  return value.replace(/\s+/g, " ").trim();
}

function accessibleName(element: Element, document: Document) {
  const ariaLabel = normalizeText(element.getAttribute("aria-label") ?? "");
  if (ariaLabel) {
    return ariaLabel;
  }
  const labelledBy = element.getAttribute("aria-labelledby") ?? "";
  return normalizeText(
    labelledBy
      .split(/\s+/)
      .map((id) => document.getElementById(id)?.textContent ?? "")
      .join(" "),
  );
}
