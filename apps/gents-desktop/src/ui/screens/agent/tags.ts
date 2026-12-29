import type { NodeView } from "../../../hooks/fleetStore";

/** Tags the node's own documents carry, most used first, to offer while one is
    typed. Tags gents writes itself (`gents:…`) aren't for a person to pick. */
export function tagsInUse(node: NodeView): string[] {
  const documents: readonly { tags?: string[] | null }[] = [
    ...node.agentConfigs,
    ...node.inferenceBackends,
    ...node.inferenceProfiles,
    ...node.contexts,
    ...node.compactions,
    ...node.tools,
    ...node.toolServiceRegistries,
    ...node.skills,
    ...node.tasks,
    ...node.schedules,
    ...node.eventSources,
    ...node.triggers.map((view) => view.config),
  ];
  const uses = new Map<string, number>();
  for (const { tags } of documents)
    for (const tag of tags ?? [])
      if (!tag.startsWith("gents:")) uses.set(tag, (uses.get(tag) ?? 0) + 1);
  return [...uses]
    .sort(([a, m], [b, n]) => n - m || a.localeCompare(b))
    .map(([tag]) => tag);
}
