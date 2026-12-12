---- MODULE McpCatalog ----
\* lean: Proofs.MCPHealth.McpCatalog.reusable
\* crates: gents-tools
\* One connection serializes listings. Its SSE reader can invalidate
\* a snapshot between sending tools/list and publishing its reply.
EXTENDS Naturals, LeanDecision_Proofs_MCPHealth_McpCatalog
CONSTANT TagAtSend, CheckRevision
VARIABLES revision, started, cached, reply
vars == <<revision, started, cached, reply>>
Init == /\ revision = 0 /\ started = 2 /\ cached = 2 /\ reply = 2
Send == /\ started = 2 /\ started' = revision /\ UNCHANGED <<revision, cached, reply>>
Notify == /\ revision = 0 /\ revision' = 1 /\ UNCHANGED <<started, cached, reply>>
Publish == /\ started # 2 /\ cached = 2
           /\ cached' = IF TagAtSend THEN started ELSE revision
           /\ reply' = started
           /\ UNCHANGED <<revision, started>>
Next == Send \/ Notify \/ Publish \/ (cached # 2 /\ UNCHANGED vars)
Fresh == cached # 2 /\ reusable(~CheckRevision \/ cached = revision, TRUE) => reply = revision
Spec == Init /\ [][Next]_vars
====
