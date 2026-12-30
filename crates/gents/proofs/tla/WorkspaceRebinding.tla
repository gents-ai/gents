---- MODULE WorkspaceRebinding ----
\* lean: WorkspaceFire.admission
\* crates: gents-session, gents-automation
\* A trigger's delivery repeated while the request it made finishes.
\*
\* The request runs and holds its workspace. Its execution integrates the
\* workspace and releases the binding, then ends the request; the owner's
\* terminal write releases no binding, since the execution has. The repeated
\* delivery finds the request already made and asks for its workspace again in
\* one transaction (`workspace.admit_binding`), at any step between: it reads
\* the request by id and the binding by a scan, and a binding it makes active
\* also changes the request's `workspace_binding_revision`
\* (`WorkspaceStaging`).
\*
\* External premise: a DefraDB transaction reads one snapshot, scans included. At
\* commit, one that writes aborts when a document it read by id was written after
\* it began, and is rebuilt from fresh reads; a scan is not validated, and one
\* that writes nothing is not either. The release does not write the request, so
\* only the snapshot orders it against the delivery.
\*
\* RED: `Reactivated` decides without asking whether the binding was released,
\* as one that looks only for active bindings does.
EXTENDS Naturals, LeanDecision_WorkspaceFire

CONSTANT
  AsksReleased \* the delivery tells the decision that the binding was released

ASSUME AsksReleased \in BOOLEAN

VARIABLES
  request,  \* the request's lifecycle state
  ver,      \* committed writes of the request document
  binding,  \* "active" | "released"
  owner,    \* "working" | "released" | "done"
  delivery, \* "idle" | "open" | "done"
  snap      \* the version, state and binding the delivery read

vars == <<request, ver, binding, owner, delivery, snap>>

Init ==
  /\ request = "processing"
  /\ ver = 0
  /\ binding = "active"
  /\ owner = "working"
  /\ delivery = "idle"
  /\ snap = [ver |-> 0, request |-> request, binding |-> binding]

Release ==
  /\ owner = "working"
  /\ owner' = "released"
  /\ binding' = "released"
  /\ UNCHANGED <<request, ver, delivery, snap>>

End ==
  /\ owner = "released"
  /\ owner' = "done"
  /\ request' = "completed"
  /\ ver' = ver + 1
  /\ UNCHANGED <<binding, delivery, snap>>

Answer == admission(snap.request, AsksReleased /\ snap.binding = "released")

\* An active binding is reused with no write.
Writes == Answer = "admitted" /\ snap.binding # "active"

OpenDelivery ==
  /\ \/ delivery = "idle"
     \/ delivery = "open" /\ Writes /\ snap.ver # ver
  /\ delivery' = "open"
  /\ snap' = [ver |-> ver, request |-> request, binding |-> binding]
  /\ UNCHANGED <<request, ver, binding, owner>>

CommitDelivery ==
  /\ delivery = "open"
  /\ delivery' = "done"
  /\ IF Writes
       THEN /\ snap.ver = ver
            /\ binding' = "active"
            /\ ver' = ver + 1
       ELSE UNCHANGED <<binding, ver>>
  /\ UNCHANGED <<request, owner, snap>>

Next == Release \/ End \/ OpenDelivery \/ CommitDelivery

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

TypeOK ==
  /\ request \in {"processing", "completed"}
  /\ ver \in 0..2
  /\ binding \in {"active", "released"}
  /\ owner \in {"working", "released", "done"}
  /\ delivery \in {"idle", "open", "done"}

\* An ended request holds no workspace.
EndedHoldsNoWorkspace == request = "completed" => binding # "active"

Settles == <>(owner = "done" /\ delivery = "done")

====
