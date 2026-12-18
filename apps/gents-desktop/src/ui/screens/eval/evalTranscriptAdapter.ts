/* Pure projection from eval trial data (completed `export_retained_transcript`
   or live `Progress` / `RunView` snapshots + case stages) into Desktop's native
   `RenderedTimelineItem[]` so Eval Trial tabs reuse Desktop's existing
   `TranscriptPanel` directly with zero duplicate chat/tool-call renderers. */
import type {
  EvalCaseDetailResponse,
  EvalRunDetailResponse,
  EvalTrialDetailResponse,
  EvalTrialVerdictWire,
  RenderedTimelineItem,
  RenderedToolCallView,
} from "@source-inc/gents-desktop-client";

const READY = { state: "ready" as const };

export interface LiveTrialSlot {
  cell_id: string;
  case_id: string;
  trial_index: number;
  attempt: number;
  stage_id?: string | null;
  started_at?: string;
  written_at?: string;
  live?: {
    elapsed_secs?: number;
    requests?: number;
    model_turns?: number;
    input_tokens?: number | null;
    output_tokens?: number | null;
    tool_calls?: number;
    failed_tool_calls?: number;
    tools?: Record<string, { calls: number; failed: number }>;
    last_tool?: {
      tool_name: string;
      state?: string | null;
      result?: string | null;
    } | null;
  } | null;
  goal?: Array<{
    stage_id?: string;
    goal_id?: string;
    state?: string;
    summary?: string;
  }>;
}

export interface EvalStageStep {
  stageId: string;
  status: "pending" | "running" | "passed" | "failed";
  passedChecks: number;
  failedChecks: number;
  totalChecks: number;
}

export interface EvalRunMeta {
  definitionId: string | null;
  cellLabel: string | null;
  slotClass: string | null;
  scoreBp: number | null;
  liveSlot: LiveTrialSlot | null;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function asString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function stringifyCompact(value: unknown): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

/** Extracts definition id, cell label, settled slot status, and live in-flight
    slot from an `EvalRunDetailResponse` for a specific trial. */
export function extractRunMetaForTrial(
  runDetail: EvalRunDetailResponse | null,
  trial: {
    trialId: string;
    caseId?: string | null;
    cellId?: string | null;
  },
): EvalRunMeta {
  let definitionId: string | null = null;
  let cellLabel: string | null = null;
  let slotClass: string | null = null;
  let scoreBp: number | null = null;
  let liveSlot: LiveTrialSlot | null = null;

  const view = asRecord(runDetail?.view);
  const report = asRecord(view?.report) ?? view;
  const origin = asRecord(report?.origin);
  const def = asRecord(origin?.definition);
  definitionId =
    asString(def?.definition_id) ??
    asString(report?.definition_id) ??
    asString(view?.definition_id);

  const cells = Array.isArray(report?.cells) ? report.cells : [];
  for (const rawCell of cells) {
    const cell = asRecord(rawCell);
    if (!cell) continue;
    const cellId = asString(cell.cell_id);
    const label = asString(cell.label) ?? cellId;
    const slots = Array.isArray(cell.slots) ? cell.slots : [];
    for (const rawSlot of slots) {
      const slot = asRecord(rawSlot);
      if (!slot) continue;
      const latest = asRecord(slot.latest);
      const latestTrialId = asString(latest?.trial_id);
      const slotCaseId = asString(slot.case_id);
      const matchesByTrial = latestTrialId === trial.trialId;
      const matchesByCellCase =
        !latestTrialId &&
        trial.caseId != null &&
        slotCaseId === trial.caseId &&
        (trial.cellId == null || cellId === trial.cellId);
      if (matchesByTrial || matchesByCellCase) {
        cellLabel = label;
        slotClass = asString(slot.class);
        scoreBp = typeof slot.score_bp === "number" ? slot.score_bp : null;
        break;
      }
    }
    if (cellLabel) break;
    if (trial.cellId && cellId === trial.cellId) {
      cellLabel = label;
    }
  }

  const progress = asRecord(runDetail?.progress);
  const progressSlots = asRecord(progress?.slots);
  if (
    progressSlots &&
    Object.prototype.hasOwnProperty.call(progressSlots, trial.trialId)
  ) {
    const slot = asRecord(progressSlots[trial.trialId]) as LiveTrialSlot | null;
    if (slot) liveSlot = slot;
  }

  return { definitionId, cellLabel, slotClass, scoreBp, liveSlot };
}

/** Builds ordered stage stepper pills from the case definition, live progress,
    and settled verdicts. */
export function buildStageSteps(
  caseDetail: EvalCaseDetailResponse | null,
  verdicts: readonly EvalTrialVerdictWire[],
  activeStageId: string | null,
  isRunning: boolean,
): EvalStageStep[] {
  const orderedIds: string[] = [];
  const seen = new Set<string>();
  for (const stage of caseDetail?.stages ?? []) {
    if (!seen.has(stage.stage_id)) {
      seen.add(stage.stage_id);
      orderedIds.push(stage.stage_id);
    }
  }
  for (const verdict of verdicts) {
    if (!seen.has(verdict.stage_id)) {
      seen.add(verdict.stage_id);
      orderedIds.push(verdict.stage_id);
    }
  }
  if (activeStageId && !seen.has(activeStageId)) {
    orderedIds.push(activeStageId);
  }
  const activeIdx = activeStageId ? orderedIds.indexOf(activeStageId) : -1;

  return orderedIds.map((stageId, index) => {
    const stageVerdicts = verdicts.filter((v) => v.stage_id === stageId);
    const passedChecks = stageVerdicts.filter((v) => v.kind === "pass").length;
    const failedChecks = stageVerdicts.filter(
      (v) => v.kind === "fail" || v.kind === "error" || v.kind === "not_evidence",
    ).length;
    const caseStage = caseDetail?.stages.find((s) => s.stage_id === stageId);
    const totalChecks = Math.max(stageVerdicts.length, caseStage?.checks.length ?? 0);

    let status: EvalStageStep["status"] = "pending";
    if (isRunning && activeStageId === stageId) {
      status = "running";
    } else if (failedChecks > 0) {
      status = "failed";
    } else if (passedChecks > 0 && passedChecks >= totalChecks) {
      status = "passed";
    } else if (isRunning && activeIdx > index) {
      status = "passed";
    } else if (!isRunning && stageVerdicts.length > 0) {
      status = failedChecks > 0 ? "failed" : "passed";
    }

    return {
      stageId,
      status,
      passedChecks,
      failedChecks,
      totalChecks,
    };
  });
}

function extractTextFromContent(content: unknown): {
  text: string;
  reasoning: string | null;
  toolUses: Array<{ id: string; name: string; input: string | null }>;
  toolResults: Array<{ callId: string; output: string | null; failed: boolean }>;
} {
  let text = "";
  let reasoning: string | null = null;
  const toolUses: Array<{ id: string; name: string; input: string | null }> = [];
  const toolResults: Array<{ callId: string; output: string | null; failed: boolean }> =
    [];

  if (typeof content === "string") {
    return { text: content, reasoning, toolUses, toolResults };
  }
  if (!Array.isArray(content)) {
    return { text: stringifyCompact(content) ?? "", reasoning, toolUses, toolResults };
  }

  const textParts: string[] = [];
  const reasoningParts: string[] = [];
  for (const part of content) {
    if (typeof part === "string") {
      textParts.push(part);
      continue;
    }
    const block = asRecord(part);
    if (!block) continue;
    const type = asString(block.type);
    if (
      type === "text" ||
      type === "input_text" ||
      type === "output_text" ||
      (!type && typeof block.text === "string")
    ) {
      const value = asString(block.text);
      if (value) textParts.push(value);
    } else if (type === "thinking" || type === "reasoning") {
      const value =
        asString(block.thinking) ?? asString(block.text) ?? asString(block.summary);
      if (value) reasoningParts.push(value);
    } else if (type === "tool_use" || type === "function_call") {
      const name = asString(block.name) ?? "tool";
      const id =
        asString(block.id) ?? asString(block.call_id) ?? `${name}:${toolUses.length}`;
      const input = stringifyCompact(block.input ?? block.arguments);
      toolUses.push({ id, name, input });
    } else if (type === "tool_result" || type === "function_call_output") {
      const callId = asString(block.tool_use_id) ?? asString(block.call_id) ?? "";
      const output =
        typeof block.content === "string"
          ? block.content
          : Array.isArray(block.content)
            ? block.content
                .map((c) => asString(asRecord(c)?.text) ?? stringifyCompact(c) ?? "")
                .filter(Boolean)
                .join("\n")
            : stringifyCompact(block.output ?? block.content);
      toolResults.push({
        callId,
        output,
        failed: block.is_error === true,
      });
    }
  }
  text = textParts.join("\n").trim();
  if (reasoningParts.length > 0) reasoning = reasoningParts.join("\n\n").trim();
  return { text, reasoning, toolUses, toolResults };
}

function toolCallView(
  key: string,
  name: string,
  input: string | null,
  output: string | null,
  statusKind: string,
  callId: string | null,
): RenderedToolCallView {
  return {
    itemKey: key,
    toolName: name,
    statusKind,
    toolCallId: callId,
    presentation: {
      kind: "generic",
      summary: null,
      input,
      output,
    },
    reconstruction: READY,
  };
}

function appendConversationMessages(
  items: RenderedTimelineItem[],
  messages: unknown[],
  prefix: string,
  seqStart: number,
  timestamp: string | null,
): number {
  let seq = seqStart;
  const pendingTools = new Map<string, RenderedToolCallView>();

  const attachResult = (callId: string, output: string | null, failed: boolean) => {
    const existing = pendingTools.get(callId);
    if (existing && existing.presentation.kind === "generic") {
      existing.presentation.output = output;
      existing.statusKind = failed ? "failed" : "completed";
      return true;
    }
    return false;
  };

  for (let i = 0; i < messages.length; i += 1) {
    const msg = asRecord(messages[i]);
    if (!msg) continue;

    // OpenAI Responses API item shape (`type: "message" | "function_call" | "function_call_output" | "reasoning"`)
    const itemType = asString(msg.type);
    if (itemType === "function_call") {
      const name = asString(msg.name) ?? "tool";
      const callId = asString(msg.call_id) ?? asString(msg.id) ?? `${prefix}:fc:${i}`;
      const view = toolCallView(
        `${prefix}:tool:${i}`,
        name,
        stringifyCompact(msg.arguments),
        null,
        "completed",
        callId,
      );
      pendingTools.set(callId, view);
      items.push({
        kind: "toolGroup",
        itemKey: `${prefix}:tg:${i}`,
        messageSequence: seq++,
        tools: [view],
      });
      continue;
    }
    if (itemType === "function_call_output") {
      const callId = asString(msg.call_id) ?? "";
      const output = stringifyCompact(msg.output);
      if (!attachResult(callId, output, false) && output) {
        items.push({
          kind: "toolGroup",
          itemKey: `${prefix}:tgo:${i}`,
          messageSequence: seq++,
          tools: [
            toolCallView(
              `${prefix}:toolout:${i}`,
              "tool_output",
              null,
              output,
              "completed",
              callId || null,
            ),
          ],
        });
      }
      continue;
    }

    const role = asString(msg.role);
    if (!role || role === "system" || role === "developer") continue;

    if (role === "tool") {
      const callId = asString(msg.tool_call_id) ?? "";
      const extracted = extractTextFromContent(msg.content);
      const output = extracted.text || stringifyCompact(msg.content);
      if (!attachResult(callId, output, false) && output) {
        items.push({
          kind: "toolGroup",
          itemKey: `${prefix}:toolrole:${i}`,
          messageSequence: seq++,
          tools: [
            toolCallView(
              `${prefix}:toolrole:${i}:call`,
              asString(msg.name) ?? "tool",
              null,
              output,
              "completed",
              callId || null,
            ),
          ],
        });
      }
      continue;
    }

    const extracted = extractTextFromContent(msg.content);

    if (role === "user") {
      // Claude encodes tool_result blocks inside user messages; attach to prior toolGroup first.
      for (const res of extracted.toolResults) {
        attachResult(res.callId, res.output, res.failed);
      }
      if (extracted.text) {
        items.push({
          kind: "userMessage",
          itemKey: `${prefix}:u:${i}`,
          requestId: null,
          ownsTurn: true,
          sequence: seq++,
          content: extracted.text,
          timestamp,
          reconstruction: READY,
        });
      }
      continue;
    }

    if (role === "assistant") {
      const rawToolCalls = Array.isArray(msg.tool_calls) ? msg.tool_calls : [];
      const groupTools: RenderedToolCallView[] = [];
      for (let t = 0; t < rawToolCalls.length; t += 1) {
        const call = asRecord(rawToolCalls[t]);
        if (!call) continue;
        const fn = asRecord(call.function);
        const name = asString(fn?.name) ?? asString(call.name) ?? "tool";
        const callId = asString(call.id) ?? `${prefix}:tc:${i}:${t}`;
        const args = stringifyCompact(fn?.arguments ?? call.arguments);
        const view = toolCallView(
          `${prefix}:tc:${i}:${t}`,
          name,
          args,
          null,
          "completed",
          callId,
        );
        pendingTools.set(callId, view);
        groupTools.push(view);
      }
      for (let t = 0; t < extracted.toolUses.length; t += 1) {
        const use = extracted.toolUses[t]!;
        const view = toolCallView(
          `${prefix}:tu:${i}:${t}`,
          use.name,
          use.input,
          null,
          "completed",
          use.id,
        );
        pendingTools.set(use.id, view);
        groupTools.push(view);
      }

      const reasoning =
        extracted.reasoning ??
        asString(msg.reasoning_content) ??
        asString(msg.reasoning);

      if (extracted.text || reasoning) {
        items.push({
          kind: "assistantMessage",
          itemKey: `${prefix}:a:${i}`,
          requestId: null,
          sequence: seq++,
          content: extracted.text || null,
          reasoning,
          timestamp,
          reconstruction: READY,
        });
      }
      if (groupTools.length > 0) {
        items.push({
          kind: "toolGroup",
          itemKey: `${prefix}:tg:${i}`,
          messageSequence: seq++,
          tools: groupTools,
        });
      }
    }
  }

  return seq;
}

/** Converts an eval trial's completed retained transcript (or live SSE progress
    while running) into `RenderedTimelineItem[]` for Desktop's existing
    `TranscriptPanel`. */
export function projectEvalTrialTimeline(params: {
  trialDetail: EvalTrialDetailResponse | null;
  caseDetail: EvalCaseDetailResponse | null;
  liveSlot: LiveTrialSlot | null;
  isRunning: boolean;
}): RenderedTimelineItem[] {
  const { trialDetail, caseDetail, liveSlot, isRunning } = params;
  const items: RenderedTimelineItem[] = [];
  let seq = 0;

  const transcript = asRecord(trialDetail?.transcript);
  const stages = Array.isArray(transcript?.stages) ? transcript.stages : [];

  if (stages.length > 0) {
    let prevSessionId: string | null = null;
    let prevSessionMessageCount = 0;

    for (let s = 0; s < stages.length; s += 1) {
      const stage = asRecord(stages[s]);
      if (!stage) continue;
      const prefix = `stage:${s}`;
      const sessionId = asString(stage.session_id);
      const calls = Array.isArray(stage.calls) ? stage.calls : [];
      const lastCall = calls.length > 0 ? asRecord(calls[calls.length - 1]) : null;
      const callTime = asString(lastCall?.created_at);
      const req = asRecord(lastCall?.request);
      const fullConversation = Array.isArray(req?.messages)
        ? req.messages
        : Array.isArray(req?.input)
          ? req.input
          : [];
      const sameSession =
        sessionId !== null && prevSessionId !== null && sessionId === prevSessionId;
      const conversation =
        sameSession &&
        prevSessionMessageCount > 0 &&
        fullConversation.length > prevSessionMessageCount
          ? fullConversation.slice(prevSessionMessageCount)
          : fullConversation;

      const beforeCount = items.length;
      if (conversation.length > 0) {
        seq = appendConversationMessages(
          items,
          conversation,
          `${prefix}:req`,
          seq,
          callTime,
        );
      } else if (!sameSession) {
        const caseStage = caseDetail?.stages[s];
        if (caseStage?.prompt) {
          items.push({
            kind: "userMessage",
            itemKey: `${prefix}:prompt`,
            requestId: asString(stage.request_id),
            ownsTurn: true,
            sequence: seq++,
            content: caseStage.prompt,
            timestamp: callTime,
            reconstruction: READY,
          });
        }
      }

      const finalOutput = asRecord(stage.final_output) ?? asRecord(lastCall?.output);
      let finalWireCount = 0;
      if (finalOutput) {
        const wire = Array.isArray(finalOutput.wire) ? finalOutput.wire : [];
        finalWireCount = wire.length;
        const beforeFinal = items.length;
        if (wire.length > 0) {
          seq = appendConversationMessages(
            items,
            wire,
            `${prefix}:final`,
            seq,
            callTime,
          );
        }
        const reasoning = asString(finalOutput.reasoning);
        if (reasoning && items.length > beforeFinal) {
          const last = items[items.length - 1];
          if (last && last.kind === "assistantMessage" && !last.reasoning) {
            last.reasoning = reasoning;
          }
        } else if (items.length === beforeFinal && reasoning) {
          items.push({
            kind: "assistantMessage",
            itemKey: `${prefix}:final-reasoning`,
            requestId: asString(stage.request_id),
            sequence: seq++,
            content: null,
            reasoning,
            timestamp: callTime,
            reconstruction: READY,
          });
        }
      }

      if (sessionId !== null) {
        prevSessionId = sessionId;
        prevSessionMessageCount = fullConversation.length + finalWireCount;
      } else {
        prevSessionId = null;
        prevSessionMessageCount = 0;
      }

      // Surface any recorded context compactions in the stage.
      const context = asRecord(stage.context);
      const compactions = Array.isArray(context?.compactions)
        ? context.compactions
        : [];
      for (let c = 0; c < compactions.length; c += 1) {
        const comp = asRecord(compactions[c]);
        if (!comp) continue;
        items.push({
          kind: "sessionCompaction",
          itemKey: `${prefix}:compact:${c}`,
          sequence: seq++,
          messagesCompacted:
            typeof comp.messages_compacted === "number"
              ? comp.messages_compacted
              : null,
          originalTokens:
            typeof comp.original_tokens === "number" ? comp.original_tokens : null,
          compactedTokens:
            typeof comp.compacted_tokens === "number" ? comp.compacted_tokens : null,
          timestamp: asString(comp.created_at),
          summary: null,
          filesRead: null,
          filesModified: null,
        });
      }

      if (items.length === beforeCount) {
        const outputs = Array.isArray(stage.outputs) ? stage.outputs : [];
        for (let o = 0; o < outputs.length; o += 1) {
          const out = asRecord(outputs[o]);
          const wire = Array.isArray(out?.wire) ? out.wire : [];
          if (wire.length > 0) {
            seq = appendConversationMessages(
              items,
              wire,
              `${prefix}:out:${o}`,
              seq,
              callTime,
            );
          }
        }
      }
    }
    return items;
  }

  // Live / pre-completion projection from case prompts + SSE `Progress` slot.
  const caseStages = caseDetail?.stages ?? [];
  const activeStageId = liveSlot?.stage_id ?? null;
  const activeIdx = activeStageId
    ? caseStages.findIndex((s) => s.stage_id === activeStageId)
    : -1;
  const stagesToShow =
    activeIdx >= 0 ? caseStages.slice(0, activeIdx + 1) : caseStages.slice(0, 1);

  for (let i = 0; i < stagesToShow.length; i += 1) {
    const stage = stagesToShow[i]!;
    if (stage.prompt) {
      items.push({
        kind: "userMessage",
        itemKey: `live:prompt:${stage.stage_id}`,
        requestId: null,
        ownsTurn: true,
        sequence: seq++,
        content: stage.prompt,
        timestamp: liveSlot?.started_at ?? null,
        reconstruction: READY,
      });
    }
  }

  const live = liveSlot?.live;
  if (live) {
    const tools: RenderedToolCallView[] = [];
    for (const [toolName, tally] of Object.entries(live.tools ?? {})) {
      const isLast = live.last_tool?.tool_name === toolName;
      const statusKind =
        isLast && live.last_tool?.state
          ? live.last_tool.state
          : tally.failed > 0
            ? "failed"
            : "completed";
      tools.push(
        toolCallView(
          `live:tool:${toolName}`,
          toolName,
          `${tally.calls} call${tally.calls === 1 ? "" : "s"}${tally.failed > 0 ? ` (${tally.failed} failed)` : ""}`,
          isLast ? (live.last_tool?.result ?? null) : null,
          statusKind,
          null,
        ),
      );
    }
    if (tools.length > 0) {
      items.push({
        kind: "toolGroup",
        itemKey: `live:tools:${liveSlot?.stage_id ?? "run"}`,
        messageSequence: seq++,
        tools,
      });
    }
    if (isRunning) {
      const stats: string[] = [];
      if (liveSlot?.stage_id) stats.push(`Stage \`${liveSlot.stage_id}\``);
      if (typeof live.model_turns === "number") stats.push(`${live.model_turns} turns`);
      if (typeof live.tool_calls === "number")
        stats.push(`${live.tool_calls} tool calls`);
      if (
        typeof live.input_tokens === "number" ||
        typeof live.output_tokens === "number"
      ) {
        stats.push(
          `${(live.input_tokens ?? 0).toLocaleString()} in / ${(live.output_tokens ?? 0).toLocaleString()} out tokens`,
        );
      }
      if (typeof live.elapsed_secs === "number")
        stats.push(`${live.elapsed_secs}s elapsed`);
      const goalLines = (liveSlot?.goal ?? [])
        .map(
          (g) =>
            `- ${g.stage_id ?? g.goal_id ?? "goal"}: ${g.state ?? "active"}${g.summary ? ` — ${g.summary}` : ""}`,
        )
        .join("\n");
      const summary = [stats.join(" · "), goalLines].filter(Boolean).join("\n\n");
      items.push({
        kind: "liveAssistant",
        itemKey: `live:status:${liveSlot?.stage_id ?? "active"}`,
        content: summary || "Running trial on connected node…",
        reasoning: null,
      });
    }
  } else if (isRunning) {
    items.push({
      kind: "liveAssistant",
      itemKey: "live:waiting",
      content: "Waiting for trial execution updates from the connected node…",
      reasoning: null,
    });
  }

  return items;
}
