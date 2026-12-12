---- MODULE McpCatalog ----
\* lean: Proofs.MCPHealth.McpCatalog.reusable, Proofs.MCPHealth.McpCatalog.publish
\* crates: gents-tools
\* A listing can start in the gap between two SSE streams. The server
\* may change its schema during that gap without delivering a notification.
EXTENDS Naturals, LeanDecision_Proofs_MCPHealth_McpCatalog
CONSTANT TagAtSend, CheckRevision, RefreshOnConnect, ProtectNewer
VARIABLES revision, started, cached, reply, version, stream, winner, finished
vars == <<revision, started, cached, reply, version, stream, winner, finished>>
Empty == 4
Init == /\ revision = 0 /\ started = Empty /\ cached = Empty /\ reply = Empty
        /\ version = 0 /\ stream = "open" /\ winner = 0 /\ finished = FALSE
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
Overtake == /\ started # Empty /\ ~finished /\ winner = 0
            /\ winner' = 2 /\ cached' = revision
            /\ UNCHANGED <<revision, started, reply, version, stream, finished>>
Publish == /\ started # Empty /\ ~finished
           /\ LET tag == IF TagAtSend THEN started ELSE revision
                  accept == publish(tag = revision, ProtectNewer /\ winner = 2)
              IN /\ cached' = IF accept THEN tag ELSE cached
                 /\ winner' = IF accept THEN 1 ELSE winner
           /\ finished' = TRUE
           /\ UNCHANGED <<revision, started, reply, version, stream>>
Next == ((Send \/ Change \/ Disconnect \/ Reconnect) /\ UNCHANGED <<winner, finished>>)
        \/ Overtake \/ Publish \/ (finished /\ UNCHANGED vars)
Fresh == stream # "gap" /\ winner = 1 /\ reusable(~CheckRevision \/ cached = revision, TRUE)
         => reply = version
Newest == [][winner = 2 => winner' = 2]_vars
Spec == Init /\ [][Next]_vars
====
