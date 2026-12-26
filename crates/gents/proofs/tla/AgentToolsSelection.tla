---- MODULE AgentToolsSelection ----
\* lean: none
\* crates: gents-observe, gents-protocol
\* models: Identity.GrantSets.exclusiveToolContext
\* select_agent_tools_on reads the binding and its other users. Another
\* writer can reassign the agent or start sharing before the commit.
CONSTANTS Validate, Exclusive
VARIABLES live, snapshot, written
vars == <<live, snapshot, written>>
Init == /\ live = "alone" /\ snapshot = "none" /\ written = "none"
Read == /\ snapshot = "none" /\ snapshot' = live /\ UNCHANGED <<live, written>>
Race == /\ live = "alone" /\ live' \in {"shared", "moved"}
        /\ UNCHANGED <<snapshot, written>>
Commit == /\ snapshot \in {"alone", "shared"}
          /\ ~Validate \/ live = snapshot
          /\ ~Exclusive \/ snapshot = "alone"
          /\ written' = live /\ UNCHANGED <<snapshot, live>>
Rebuild == /\ snapshot # live /\ snapshot' = "none" /\ UNCHANGED <<live, written>>
Next == /\ written = "none" /\ (Read \/ Race \/ Commit \/ Rebuild)
Spec == Init /\ [][Next]_vars
Current == written # "moved"
Private == written # "shared"
====
