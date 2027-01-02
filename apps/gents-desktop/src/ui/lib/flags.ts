/**
 * Experimental features: presentation that is switched per device, from the
 * app's settings, before it ships to everyone.
 *
 * A flag gates presentation only. It never relaxes a permission, an access
 * check or a security boundary, and never changes what is written to a node:
 * an off flag and an on flag must both be safe for every person on every
 * device. Flags stay on this device and never sync to other devices or nodes.
 *
 * Each flag carries an owner and a date by which it is removed, either by
 * shipping what it gates or by deleting it; a test fails once the date
 * passes, so a stale flag forces that decision.
 */
export type Flag = {
  /** kebab-case, and stable: it is the key saved on the device */
  id: string;
  name: string;
  /** one plain sentence saying what turning it on does */
  description: string;
  default: boolean;
  owner: string;
  /** ISO date (YYYY-MM-DD) */
  removeBy: string;
  removeWhen: string;
  /** the gated code reads the flag once, at launch, so a change applies
      only after the app relaunches */
  restart: boolean;
};

export const FLAGS = [
  {
    id: "automations",
    name: "Automations",
    description:
      "An Automations page for the active node: what runs on its own, when it runs next, and how its runs went.",
    default: false,
    owner: "david-on-github",
    removeBy: "2027-03-01",
    removeWhen: "The Automations page ships to everyone.",
    restart: false,
  },
  {
    id: "pack-notifications",
    name: "Notifications from packs",
    description:
      "Lets a pack's page tell you through the system's notifications, for each kind you turn on in Settings, under Notifications.",
    default: false,
    owner: "david-on-github",
    removeBy: "2027-02-01",
    removeWhen:
      "What a pack's notification may carry outside the app is decided, and they ship to everyone or are dropped.",
    restart: false,
  },
  {
    id: "workflow-panel",
    name: "Workflows in the session panel",
    description:
      "Gives a session's workflow runs their own panel tab with each run's stages, and a line above the composer while one is going.",
    default: false,
    owner: "david-on-github",
    removeBy: "2027-02-01",
    removeWhen: "The Workflows tab and the strip ship to everyone, or are dropped.",
    restart: true,
  },
  {
    id: "browser",
    name: "Browser",
    description:
      "A Browser panel that shows web pages beside a session, with the app's menus and dialogs drawn over them. macOS only.",
    default: false,
    owner: "david-on-github",
    removeBy: "2027-03-01",
    removeWhen: "The browser panel ships to everyone, or is removed.",
    restart: true,
  },
  {
    id: "sharing",
    name: "Invitations",
    description:
      "Requests to join this node through an invitation: approve or deny them, and see and remove who joined that way.",
    default: false,
    owner: "david-on-github",
    removeBy: "2027-04-01",
    removeWhen:
      "Joining through an invitation grants less than Node administrator (#3628), and invitations ship to everyone.",
    restart: false,
  },
  {
    id: "get-started",
    name: "Get started",
    description:
      "Shows a short list of things to try in a new chat with the Engineer, each with example messages.",
    default: false,
    owner: "david-on-github",
    removeBy: "2027-03-01",
    removeWhen: "The list ships to everyone or is removed.",
    restart: false,
  },
  {
    id: "review-changes",
    name: "Review agent changes",
    description:
      "Lists the files a chat's agents changed that you haven't reviewed, to keep or undo each one.",
    default: false,
    owner: "ChrisBQu",
    removeBy: "2027-03-01",
    removeWhen: "Reviewing agent changes ships to everyone or is removed.",
    restart: false,
  },
  {
    id: "languages",
    name: "Languages",
    description:
      "Adds a Language choice to General settings, with a sample of French and test languages that show text not yet translated and layouts that don't read right to left.",
    default: false,
    owner: "david-on-github",
    removeBy: "2027-03-01",
    removeWhen:
      "A first real translation ships, or the test languages move to a developer setting.",
    restart: false,
  },
] as const satisfies readonly Flag[];

export type FlagId = (typeof FLAGS)[number]["id"];

/** what the person chose for a flag on this device; absent is its default */
export type FlagSetting = "on" | "off";
