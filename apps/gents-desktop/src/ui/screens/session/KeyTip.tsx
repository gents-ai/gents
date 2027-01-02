import { useEffect, useState } from "react";
import { X } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { Kbd } from "@gents/ui/components/kbd";

import { useApp } from "@/ui/app/AppContext";
import { useCommands } from "@/ui/commands/commands";
import { useChosenKeys } from "@/ui/commands/keys";
import { nextTip, tipFor, tipShown, useTipsSeen } from "@/ui/commands/keyTips";
import { useMediaQuery } from "@/ui/lib/media";
import { matchesSource } from "@/ui/lib/session-filter";
import { preferences, usePreferences } from "@/ui/preferences";

/** `KeyTip` for someone who has started a session before: the first screen
    after setup has enough to read. Settled as the screen opens, so a tip
    never turns up later under someone typing. */
export function KeyTipOnReturn() {
  const { fleet } = useApp().stores;
  const [returning] = useState(() =>
    Object.values(fleet.getState().sessions).some((session) =>
      matchesSource(session, "person"),
    ),
  );
  return returning ? <KeyTip /> : null;
}

/** One key worth knowing, on New session, the same for the whole visit. Each is
    shown a few times at most, and never again once its key is used. A phone's
    width has no room for one, so none is counted as shown there. */
export function KeyTip() {
  const wide = useMediaQuery("(min-width: 768px)");
  const on = usePreferences((p) => p.keyTips) && wide;
  const seen = useTipsSeen();
  useCommands();
  useChosenKeys();
  const [picked, setPicked] = useState<string | null>(null);
  const tip = picked ? tipFor(picked) : nextTip(seen);
  const showing = on ? tip?.id : undefined;
  useEffect(() => {
    if (showing) setPicked(showing);
  }, [showing]);
  useEffect(() => {
    if (picked) tipShown(picked);
  }, [picked]);
  if (!on || !tip) return null;
  return (
    <p className="flex items-center gap-1.5 text-xs text-muted-foreground">
      <span>
        Tip: <Kbd>{tip.keys}</Kbd> {tip.does}
      </span>
      <Button
        variant="ghost"
        size="icon-xs"
        aria-label="Stop showing tips"
        title="Stop showing tips. Settings turns them on again."
        className="opacity-50 hover:opacity-100"
        onClick={() => preferences.setKeyTips(false)}
      >
        <X />
      </Button>
    </p>
  );
}
