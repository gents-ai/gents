import { useEffect, useState } from "react";
import type { NodeView } from "../../../hooks/fleetStore";
import type { Route } from "@/lib/router";
import { ProfileSheet } from "./ProfileSheet";
import { toolsInWords, toolsLabel } from "./automation";
import { ToolsSheet } from "./ToolsSheet";
import { CompactionSheet } from "./CompactionEditor";
import { NewSkillSheet } from "./NewSkillSheet";
import { EditorSheet } from "./EditorSheet";
import { ToolsEditor } from "./ToolsPanel";
import { ProfileEditor, modelSentence } from "./ProfileEditor";

export function useAgentRefSheets() {
  const [newProfile, setNewProfile] = useState<((id: string | null) => void) | null>(
    null,
  );
  const [newTools, setNewTools] = useState<((id: string | null) => void) | null>(null);
  const [newCompaction, setNewCompaction] = useState<
    ((id: string | null) => void) | null
  >(null);
  const [openCompaction, setOpenCompaction] = useState<string | null>(null);
  const [newSkill, setNewSkill] = useState<((id: string | null) => void) | null>(null);
  const [configure, setConfigure] = useState<{
    kind: "tools" | "profile";
    id: string;
    /** the control to bring into view once the sheet shows it */
    focus?: string;
  } | null>(null);
  /* the sheet slides in, so its control may not exist yet on the first frame */
  useEffect(() => {
    const target = configure?.focus;
    if (!target) return;
    let frame = 0;
    let tries = 0;
    const find = () => {
      const el = document.getElementById(target);
      if (!el && tries++ < 30) {
        frame = requestAnimationFrame(find);
        return;
      }
      el?.scrollIntoView({ block: "center" });
      const control = el?.matches("button, input, select, [tabindex]")
        ? el
        : el?.querySelector<HTMLElement>("button, input, select, [tabindex]");
      control?.focus({ preventScroll: true });
    };
    frame = requestAnimationFrame(find);
    return () => cancelAnimationFrame(frame);
  }, [configure]);
  return {
    newProfile,
    setNewProfile,
    newTools,
    setNewTools,
    newCompaction,
    setNewCompaction,
    openCompaction,
    setOpenCompaction,
    newSkill,
    setNewSkill,
    configure,
    setConfigure,
  };
}

export type AgentRefSheetState = ReturnType<typeof useAgentRefSheets>;

export function AgentRefSheets({
  deployment,
  base,
  sheets,
}: {
  deployment: NodeView;
  base: Extract<Route, { name: "agent" }>;
  sheets: AgentRefSheetState;
}) {
  const {
    newProfile,
    setNewProfile,
    newTools,
    setNewTools,
    newCompaction,
    setNewCompaction,
    openCompaction,
    setOpenCompaction,
    newSkill,
    setNewSkill,
    configure,
    setConfigure,
  } = sheets;
  const configuredTools =
    configure?.kind === "tools"
      ? (deployment.tools.find((tools) => tools.tools_id === configure.id) ?? null)
      : null;
  const configuredProfile =
    configure?.kind === "profile"
      ? (deployment.inferenceProfiles.find(
          (profile) => profile.profile_id === configure.id,
        ) ?? null)
      : null;
  return (
    <>
      <ProfileSheet
        deployment={deployment}
        open={newProfile !== null}
        onClose={(profileId) => {
          newProfile?.(profileId);
          setNewProfile(null);
        }}
      />
      <CompactionSheet
        deployment={deployment}
        creating={newCompaction !== null}
        editing={openCompaction}
        onClose={(created) => {
          newCompaction?.(created);
          setNewCompaction(null);
          setOpenCompaction(null);
        }}
      />
      <ToolsSheet
        deployment={deployment}
        open={newTools !== null}
        onClose={(toolsId) => {
          newTools?.(toolsId);
          setNewTools(null);
        }}
      />
      <EditorSheet
        open={configure !== null}
        onClose={() => setConfigure(null)}
        title={
          configure?.kind === "tools"
            ? configuredTools
              ? toolsLabel(deployment, configuredTools)
              : "Tools"
            : (configuredProfile?.display_name ?? "Model")
        }
        description={
          configure?.kind === "profile"
            ? configuredProfile
              ? modelSentence(deployment, configuredProfile)
              : undefined
            : configuredTools
              ? toolsInWords(configuredTools)
              : undefined
        }
        page={
          configure
            ? {
                ...base,
                section: configure.kind === "tools" ? "tools" : "profiles",
                item: configure.id,
              }
            : undefined
        }
      >
        {configure?.kind === "tools" && configuredTools && (
          <ToolsEditor deployment={deployment} tools={configuredTools} embedded />
        )}
        {configure?.kind === "profile" && configuredProfile && (
          <ProfileEditor deployment={deployment} profile={configuredProfile} embedded />
        )}
      </EditorSheet>
      <NewSkillSheet
        deployment={deployment}
        open={newSkill !== null}
        onClose={(skillId) => {
          newSkill?.(skillId);
          setNewSkill(null);
        }}
      />
    </>
  );
}
