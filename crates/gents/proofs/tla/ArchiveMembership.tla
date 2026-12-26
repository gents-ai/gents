---- MODULE ArchiveMembership ----
\* lean: Tools.ExternalImport.linkArchive
\* crates: gents-tools, gents-store
\* models: Identity.Household.allowed, Identity.Household.mayManage
EXTENDS LeanDecision_Tools_ExternalImport

\* A manager grants and revokes membership independently of a signed
\* import. Detached completion can arrive after revocation. A force
\* replay with sharing enabled cannot enroll a previously private row.
\* An entity-set link is resolved at read time under the Household policy.
CONSTANTS RespectChoice, RespectCreation, LiveSet
VARIABLES granted, revoked, phase, shared, linked, snapshot, replayed
vars == <<granted, revoked, phase, shared, linked, snapshot, replayed>>

Init == /\ granted = FALSE /\ revoked = FALSE /\ phase = "new" /\ shared \in BOOLEAN
        /\ linked = FALSE /\ snapshot = FALSE /\ replayed = FALSE

Grant == /\ ~granted /\ granted' = TRUE
         /\ UNCHANGED <<revoked, phase, shared, linked, snapshot, replayed>>
Revoke == /\ granted /\ ~revoked /\ revoked' = TRUE
          /\ UNCHANGED <<granted, phase, shared, linked, snapshot, replayed>>
Create == /\ phase = "new" /\ phase' = "queued"
          /\ snapshot' = (granted /\ ~revoked)
          /\ UNCHANGED <<granted, revoked, shared, linked, replayed>>
Complete == /\ phase = "queued" /\ phase' = "done"
            /\ linked' = linkArchive(TRUE, TRUE, shared \/ ~RespectChoice)
            /\ UNCHANGED <<granted, revoked, shared, snapshot, replayed>>
Replay == /\ phase = "done" /\ ~replayed /\ replayed' = TRUE
          /\ linked' = (linked \/ linkArchive(~RespectCreation, TRUE, TRUE))
          /\ UNCHANGED <<granted, revoked, phase, shared, snapshot>>
Spec == Init /\ [][Grant \/ Revoke \/ Create \/ Complete \/ Replay]_vars

Visible == linked /\ (IF LiveSet THEN granted /\ ~revoked ELSE snapshot)
PrivateStaysPrivate == ~shared => ~linked
RevokeHolds == revoked => ~Visible
MemberSeesArchive == (granted /\ ~revoked /\ shared /\ phase = "done") => Visible
====
