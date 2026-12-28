import { preferences, usePreferences, type TipsSeen } from "@/ui/preferences";
import { getCommand, keysHint } from "./commands";

/** What a key does for someone who hasn't met it, by command. */
const TIPS: Readonly<Record<string, string>> = {
  search: "finds sessions, agents and nodes",
  "page.new-session": "starts a new session from anywhere",
  "session.previous": "goes back to the session you had open before",
  "panel.toggle": "opens the panel beside a session",
  "node.switch": "switches to another node",
  "help.shortcuts": "lists every key",
};
/** how often a tip is shown to someone who doesn't take it up */
const SHOWN_AT_MOST = 3;

export const tipFor = (id: string) => {
  const keys = getCommand(id) && keysHint(id);
  return keys ? { id, keys, does: TIPS[id]! } : null;
};

/** The tip to show next: the one shown least, of those whose key works in this
    window, hasn't been used and hasn't been shown often enough. */
export function nextTip(seen: TipsSeen) {
  const times = (id: string) => seen[id] ?? 0;
  const [id] = Object.keys(TIPS)
    .filter(
      (tip) => tipFor(tip) && times(tip) !== "used" && +times(tip) < SHOWN_AT_MOST,
    )
    .sort((a, b) => +times(a) - +times(b));
  return id ? tipFor(id) : null;
}

export const useTipsSeen = () => usePreferences((p) => p.keyTipsSeen);

export function tipShown(id: string) {
  const { [id]: times = 0, ...rest } = preferences.keyTipsSeen();
  if (times !== "used") preferences.setKeyTipsSeen({ ...rest, [id]: times + 1 });
}

/** Someone who has pressed a key needn't be told about it. */
export function tipTakenUp(id: string) {
  const seen = preferences.keyTipsSeen();
  if (id in TIPS && seen[id] !== "used")
    preferences.setKeyTipsSeen({ ...seen, [id]: "used" });
}
