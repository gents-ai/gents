---- MODULE PairingCandidateRestart ----
\* lean: none
\* crates: gents-store, gents-p2p, gents-host, gents-cli
\* Only the exact signed response can change the decision. A timeout, like a
\* process exit, leaves the protected request and opening key available on restart.

CONSTANTS CheckpointBeforeSend, KeepUntilFinished
VARIABLES running, checkpoint, sent, decision, installed
vars == <<running, checkpoint, sent, decision, installed>>

Init ==
    /\ running = TRUE
    /\ checkpoint = FALSE
    /\ sent = FALSE
    /\ decision = "pending"
    /\ installed = FALSE

Stage ==
    /\ running /\ ~sent /\ ~checkpoint
    /\ checkpoint' = TRUE
    /\ UNCHANGED <<running, sent, decision, installed>>

Send ==
    /\ running /\ ~sent /\ (checkpoint \/ ~CheckpointBeforeSend)
    /\ sent' = TRUE
    /\ UNCHANGED <<running, checkpoint, decision, installed>>

Receive ==
    /\ sent /\ decision = "pending"
    /\ decision' \in {"approved", "denied"}
    /\ UNCHANGED <<running, checkpoint, sent, installed>>

Install ==
    /\ running /\ checkpoint /\ decision = "approved" /\ ~installed
    /\ installed' = TRUE
    /\ UNCHANGED <<running, checkpoint, sent, decision>>

Forget ==
    /\ running /\ checkpoint
    /\ (installed \/ decision = "denied" \/ ~KeepUntilFinished)
    /\ checkpoint' = FALSE
    /\ UNCHANGED <<running, sent, decision, installed>>

Stop ==
    /\ running
    /\ running' = FALSE
    /\ UNCHANGED <<checkpoint, sent, decision, installed>>

Restart ==
    /\ ~running
    /\ running' = TRUE
    /\ UNCHANGED <<checkpoint, sent, decision, installed>>

Next == Stage \/ Send \/ Receive \/ Install \/ Forget \/ Stop \/ Restart
Spec == Init /\ [][Next]_vars

SentRequestHasOpeningKey == (sent /\ ~installed /\ decision # "denied") => checkpoint
RestartedCandidateCanInstall ==
    (running /\ decision = "approved" /\ ~installed) => ENABLED Install
====
