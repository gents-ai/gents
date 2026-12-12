---- MODULE McpCatalog ----
\* lean: Proofs.MCPHealth.McpCatalog.reusable
\* crates: gents-tools
\* A listing can start in the gap between two SSE streams. The server
\* may change its schema during that gap without delivering a notification.
EXTENDS Naturals, LeanDecision_Proofs_MCPHealth_McpCatalog
CONSTANT TagAtSend, CheckRevision, RefreshOnConnect
VARIABLES revision, started, cached, reply, version, stream
vars == <<revision, started, cached, reply, version, stream>>
Empty == 4
Init == /\ revision = 0 /\ started = Empty /\ cached = Empty /\ reply = Empty
        /\ version = 0 /\ stream = "open"
Send == /\ started = Empty /\ started' = revision /\ reply' = version
        /\ UNCHANGED <<revision, cached, version, stream>>
Change == /\ version = 0 /\ version' = 1
          /\ revision' = IF stream = "gap" THEN revision ELSE revision + 1
          /\ UNCHANGED <<started, cached, reply, stream>>
Disconnect == /\ stream = "open" /\ stream' = "gap" /\ revision' = revision + 1
              /\ UNCHANGED <<started, cached, reply, version>>
Reconnect == /\ stream = "gap" /\ stream' = "resumed"
             /\ revision' = IF RefreshOnConnect THEN revision + 1 ELSE revision
             /\ UNCHANGED <<started, cached, reply, version>>
Publish == /\ started # Empty /\ cached = Empty
           /\ cached' = IF TagAtSend THEN started ELSE revision
           /\ UNCHANGED <<revision, started, reply, version, stream>>
Next == Send \/ Change \/ Disconnect \/ Reconnect \/ Publish \/ (cached # Empty /\ UNCHANGED vars)
Fresh == stream # "gap" /\ cached # Empty /\ reusable(~CheckRevision \/ cached = revision, TRUE)
         => reply = version
Spec == Init /\ [][Next]_vars
====
