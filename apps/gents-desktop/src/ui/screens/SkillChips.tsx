import { useMemo } from "react";
import {
  Chip,
  ChipCard,
  parseParts,
  type ChipKind,
  type ComposerChip,
} from "@gents/ui/conversation";
import type { SkillView } from "@source-inc/gents-desktop-client";
import { useSelectedNode } from "@/ui/hooks/useClient";
import { navigate } from "@/ui/lib/router";
import { SKILL_ID_PATTERN } from "@/ui/lib/skillLines";
import { useSessionChipKind } from "./useMentionMenu";

const folderName = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;

/** The card over a skill or command chip: what it is and what it does. */
export function skillCard(
  chip: ComposerChip,
  skills: readonly SkillView[],
  commands: readonly { id: string; description: string }[] = [],
) {
  const skill = skills.find((s) => s.skillId === chip.id);
  if (skill)
    return (
      <ChipCard
        title={skill.displayName ?? skill.name ?? chip.label}
        subtitle={
          skill.sourceDirectory
            ? `Skill · from ${folderName(skill.sourceDirectory)}`
            : "Skill"
        }
      >
        {skill.description}
      </ChipCard>
    );
  const command = commands.find((c) => c.id === chip.id);
  return command ? (
    <ChipCard title={chip.label} subtitle="Command">
      {command.description}
    </ChipCard>
  ) : null;
}

const skillChip = (id: string): ComposerChip => ({
  kind: "command",
  id,
  label: `/${id}`,
});

/** A sent message's text with the skills its request selected drawn as
    chips: where the text names one, and before the text for the ones gents
    took from the opening lines, which it strips. Its session references are
    chips too, each opening its session; other text, links included, stays
    as written. */
const INLINE_SKILL_RE = new RegExp(
  `(^|\\s)\\/(${SKILL_ID_PATTERN})(?=[\\s.,;!?\\)\\]]|:(?![A-Za-z0-9_.-])|$)`,
  "g",
);

export function SentText({
  content,
  skills,
}: {
  content: string;
  skills: readonly string[] | null | undefined;
}) {
  const node = useSelectedNode();
  const known = node?.skills;
  const nodeDid = node?.nodeDid ?? null;
  const session = useSessionChipKind(nodeDid);
  const selected = useMemo(() => [...new Set(skills ?? [])], [skills]);
  const kind = useMemo<ChipKind>(
    () => ({
      preview: (chip) => skillCard(chip, known ?? []),
      fromText: (text) =>
        [...text.matchAll(INLINE_SKILL_RE)]
          .filter((match) => selected.includes(match[2]!))
          .map((match) => ({
            index: match.index + match[1]!.length,
            length: match[2]!.length + 1,
            chip: skillChip(match[2]!),
          })),
    }),
    [known, selected],
  );
  const parts = useMemo(
    () => parseParts(content, { command: kind, session }),
    [content, kind, session],
  );
  const named = new Set(
    parts.flatMap((part) =>
      part.type === "chip" && part.chip.kind === "command" ? [part.chip.id] : [],
    ),
  );
  const leading = selected.filter((id) => !named.has(id));
  if (!leading.length && !parts.some((part) => part.type === "chip")) return content;
  return (
    <>
      {leading.map((id) => (
        <Chip key={`lead-${id}`} chip={skillChip(id)} kind={kind} />
      ))}
      {leading.length > 0 && content && " "}
      {parts.map((part, i) =>
        part.type === "text" ? (
          part.text
        ) : part.chip.kind === "session" ? (
          <Chip
            key={i}
            chip={part.chip}
            kind={session}
            title={`Open ${part.chip.label}`}
            onClick={() =>
              navigate({
                name: "session",
                sessionId: part.chip.id,
                nodeDid: nodeDid ?? undefined,
              })
            }
          />
        ) : (
          <Chip key={i} chip={part.chip} kind={kind} />
        ),
      )}
    </>
  );
}
