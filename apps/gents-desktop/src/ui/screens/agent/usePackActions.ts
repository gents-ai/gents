import { useState } from "react";
import { toast } from "sonner";
import {
  packInstallRefusal,
  type PackEditedChoice,
} from "@source-inc/gents-desktop-client";
import { useApp } from "@/ui/app/AppContext";
import { refreshRuntimePackUxPlugins } from "@/ui/contrib/runtime-door";
import { errorText } from "@/lib/errorText";
import type { PackReviewRequest } from "@/ui/lib/packReview";
import type { NodeView } from "@/hooks/fleetStore";
import { forgetSetAsideReview } from "@/ui/screens/packs/preview";
import { shortName } from "@/ui/screens/packs/model";
import {
  editedQuestion,
  failedWithDetails,
  packUses,
  refusedRemoval,
  removalQuestion,
  stillSelected,
  takenOut,
  type PackUse,
} from "@/ui/screens/packs/removal";
import { toastFailure } from "@/ui/lib/failure";
import { useQuestion } from "@/ui/components/useQuestion";

/** The refusal of an update or a removal because documents the pack installed
    were edited since; null for any other failure. */
function editedRefusal(error: unknown) {
  const refusal = packInstallRefusal(error);
  return refusal?.class === "documents_edited" ? refusal : null;
}

/** What the person chose in an install's review. */
export type PackInstallChoice = {
  /** the digest the review showed: a pack that differs is refused */
  digest: string;
  /** the pack's coordinate, for the pages it brings */
  pack: string;
  edited: PackEditedChoice;
  grantAuthority: boolean;
  /** the folder access the review showed, as `PACK=AGENT` rows: only these
      agents are let into the folder */
  rootAgents: string[];
  /** the `NAME=PROFILE` model bindings the review previewed */
  inferenceSlots: string[];
};

/** Install, update and remove a pack on the desktop's own node. An install
    opens a review first (`review`), and only the review's Install writes;
    an update asks where it would replace someone's edits, and a removal
    before it takes what the pack installed with it. `busy` names the pack
    (or other work) under way; the pack's pages reload in every window once
    one finishes. */
export function usePackActions(refresh: () => Promise<void>) {
  const { actions } = useApp();
  const [ask, question] = useQuestion();
  const [busy, setBusy] = useState<string | null>(null);
  const [review, setReview] = useState<PackReviewRequest | null>(null);
  /* each review opened anew, so its choices start from nothing or from
     where it was set aside */
  const [opened, setOpened] = useState(0);
  const open = (request: PackReviewRequest) => {
    setOpened((n) => n + 1);
    setReview(request);
  };

  /* after the list: a reload waits behind any scan still running, and the
     list must not wait with it */
  async function refreshPages(pack: string) {
    try {
      await refreshRuntimePackUxPlugins(pack);
    } catch (error) {
      toastFailure("refresh pack pages", error);
    }
  }

  /** opens the review for a registry pack */
  function install(pack: string) {
    open({ package: pack, source: "registry" });
  }

  /** Installs what the review showed, pinned to its digest. A refusal is
      thrown for the review to show; nothing else closes it. */
  async function installReviewed(
    request: PackReviewRequest,
    choice: PackInstallChoice,
  ): Promise<void> {
    setBusy(choice.pack);
    try {
      await actions.installPack({
        package: request.package,
        edited: choice.edited,
        grantAuthority: choice.grantAuthority,
        rootAgents: choice.rootAgents,
        expectDigest: choice.digest,
        inferenceSlots: choice.inferenceSlots,
      });
      toast.success(`Installed ${choice.pack}`);
      forgetSetAsideReview(request);
      setReview(null);
      await refresh();
      void refreshPages(choice.pack);
    } finally {
      setBusy(null);
    }
  }

  async function updatePacks(packs: readonly string[]): Promise<void> {
    const first = packs[0];
    if (!first) return;
    setBusy(first);
    const updated: string[] = [];
    try {
      for (const pack of packs) {
        try {
          await actions.updatePack(pack, "refuse").catch(async (error) => {
            const refusal = editedRefusal(error);
            if (!refusal) throw error;
            const overwrite = await ask(editedQuestion(pack, refusal, "update"));
            return actions.updatePack(pack, overwrite ? "overwrite" : "keep");
          });
          updated.push(pack);
          toast.success(`Updated ${pack}`);
        } catch (error) {
          toastFailure(`update ${pack}`, error);
        }
      }
      if (updated.length === 0) return;
      await refresh();
      for (const pack of updated) void refreshPages(pack);
    } catch (error) {
      toastFailure("update the packs", error);
    } finally {
      setBusy(null);
    }
  }

  const update = (pack: string) => updatePacks([pack]);

  /** The agents on `node` whose tools select the pack's plugins. Unknown
      when the plugins can't be listed: the removal then goes ahead as it
      did, and a refusal names who uses them. */
  async function usesOf(pack: string, node: NodeView | null): Promise<PackUse[]> {
    if (!node) return [];
    try {
      return packUses(node, await actions.listPackWireSources(), pack);
    } catch {
      return [];
    }
  }

  /** Takes each of `uses`' plugins out of its agent's tools, recording in
      `out` each one taken out; the one that couldn't be, or null. */
  async function takeOut(uses: readonly PackUse[], out: PackUse[]) {
    for (const use of uses) {
      for (const plugin of use.plugins) {
        try {
          await actions.wirePack({
            plugin,
            agent: use.agentDid,
            targetsFrom: [],
            remove: true,
            preview: false,
          });
        } catch (error) {
          return { use, plugin, error: errorText(error) };
        }
        const taken = out.find((u) => u.agentDid === use.agentDid);
        if (taken) taken.plugins.push(plugin);
        else out.push({ ...use, plugins: [plugin] });
      }
    }
    return null;
  }

  /** Whether the pack was removed. Agents whose tools select its plugins
      are named before it's removed. The runtime is asked first, so a pack
      another requires, or whose own edited documents the person keeps,
      stops before any agent's tools change; only its refusal to retire a
      plugin those tools select takes the plugins out, then asks again. A
      stop after that says what was taken out. */
  async function remove(pack: string, node: NodeView | null): Promise<boolean> {
    setBusy(pack);
    const out: PackUse[] = [];
    const saying = (message: string) =>
      [message, takenOut(out)].filter(Boolean).join(" ");
    const name = shortName(pack);
    try {
      const uses = await usesOf(pack, node);
      if (!(await ask(removalQuestion(pack, uses)))) return false;
      let edited: PackEditedChoice = "refuse";
      let unwired = false;
      for (;;) {
        try {
          await actions.removePack(pack, edited);
          break;
        } catch (error) {
          const text = errorText(error);
          const refusal = edited === "refuse" ? editedRefusal(error) : null;
          if (refusal) {
            if (!(await ask(editedQuestion(pack, refusal, "remove")))) {
              if (out.length > 0) toast.error(saying(`${name} wasn't removed.`));
              return false;
            }
            edited = "overwrite";
          } else if (!unwired && uses.length > 0 && stillSelected(text)) {
            unwired = true;
            const failed = await takeOut(uses, out);
            if (failed) {
              failedWithDetails(
                saying(
                  `Couldn't take ${shortName(failed.plugin)} out of ${failed.use.name}'s tools, so ${name} wasn't removed.`,
                ),
                failed.error,
              );
              return false;
            }
          } else throw error;
        }
      }
      toast.success(`Removed ${pack}`);
      await refresh();
      void refreshPages(pack);
      return true;
    } catch (error) {
      const text = errorText(error);
      const refused = refusedRemoval(pack, text, node);
      if (refused || out.length > 0)
        failedWithDetails(saying(refused ?? `Couldn't remove ${name}.`), text);
      else toastFailure(`remove ${name}`, error);
      return false;
    } finally {
      setBusy(null);
    }
  }

  return {
    /** the dialog an update or a removal asks in, for the page to show */
    question,
    busy,
    setBusy,
    install,
    update,
    updatePacks,
    remove,
    review,
    /** which opening of a review this is */
    opened,
    /** opens the review for a file, a link or a registry pack */
    reviewInstall: open,
    /** closes the review and forgets it */
    closeReview: () => {
      if (review) forgetSetAsideReview(review);
      setReview(null);
    },
    /** closes the review, which stays set aside to take back to */
    setReviewAside: () => setReview(null),
    installReviewed,
  };
}
