---- MODULE WorkspaceStaging ----
\* lean: WorkspaceFire.bindable
\* crates: gents-session, gents-automation
\* models: RequestContext.step?
\* An interrupt of a trigger's request while the trigger still prepares its
\* workspace.
\*
\* The materializer stages the request in `workspaceBindingPending`, then one
\* transaction (`workspace.admit_binding`) reads the request by id, writes the
\* active binding and moves the request to `pending`. The interrupt
\* (`interrupt.request`) reads the request by id, writes it `interrupted` and
\* releases the active binding it finds by a scan; the session stop's drain and
\* a supersession end a staged request the same way.
\*
\* External premise: DefraDB aborts a transaction when a document it read by id
\* was written after it began, and does not validate a scan: a binding created
\* after the interrupt's scan does not abort it. Only a write of the request
\* row makes the two transactions conflict. An aborted one is rebuilt from
\* fresh reads.
\*
\* REDs: `SplitActivation` commits the binding and the activation apart, so an
\* interrupt between them, or one that scanned first, leaves the binding;
\* `UnguardedBinding` binds without asking whether the request ended;
\* `StagedSkipped` leaves a staged request to the session's marker, and the
\* request starts.
EXTENDS Naturals, LeanDecision_WorkspaceFire

CONSTANTS
  Atomic,      \* the binding and the activation commit together
  Guarded,     \* the binding asks `bindable`
  EndsStaged   \* the interrupt ends a staged request

ASSUME /\ Atomic \in BOOLEAN
       /\ Guarded \in BOOLEAN
       /\ EndsStaged \in BOOLEAN

VARIABLES
  request,   \* the request's lifecycle state
  ver,       \* committed writes of the request document
  binding,   \* "none" | "active" | "released"
  trigger,   \* "staged" | "binding" | "bound" | "done"
  tSnap,     \* the version and state the binding transaction read
  interrupt, \* "idle" | "open" | "done"
  iSnap      \* the version, state and binding the interrupt read

vars == <<request, ver, binding, trigger, tSnap, interrupt, iSnap>>

Init ==
  /\ request = "workspaceBindingPending"
  /\ ver = 0
  /\ binding = "none"
  /\ trigger = "staged"
  /\ tSnap = [ver |-> 0, request |-> "workspaceBindingPending"]
  /\ interrupt = "idle"
  /\ iSnap = [ver |-> 0, request |-> "workspaceBindingPending", binding |-> "none"]

OpenBinding ==
  /\ \/ trigger = "staged"
     \/ trigger = "binding" /\ tSnap.ver # ver
  /\ trigger' = "binding"
  /\ tSnap' = [ver |-> ver, request |-> request]
  /\ UNCHANGED <<request, ver, binding, interrupt, iSnap>>

CommitBinding ==
  /\ trigger = "binding"
  /\ tSnap.ver = ver
  /\ IF Guarded /\ ~bindable(tSnap.request)
       THEN /\ trigger' = "done"
            /\ UNCHANGED <<request, ver, binding>>
       ELSE /\ binding' = "active"
            /\ IF Atomic /\ tSnap.request = "workspaceBindingPending"
                 THEN /\ request' = "pending"
                      /\ ver' = ver + 1
                      /\ trigger' = "done"
                 ELSE /\ trigger' = IF Atomic THEN "done" ELSE "bound"
                      /\ UNCHANGED <<request, ver>>
  /\ UNCHANGED <<tSnap, interrupt, iSnap>>

\* The former second transaction: a compare-and-set on the staged state.
Activate ==
  /\ trigger = "bound"
  /\ trigger' = "done"
  /\ IF request = "workspaceBindingPending"
       THEN /\ request' = "pending"
            /\ ver' = ver + 1
       ELSE UNCHANGED <<request, ver>>
  /\ UNCHANGED <<binding, tSnap, interrupt, iSnap>>

OpenInterrupt ==
  /\ \/ interrupt = "idle"
     \/ interrupt = "open" /\ iSnap.ver # ver
  /\ interrupt' = "open"
  /\ iSnap' = [ver |-> ver, request |-> request, binding |-> binding]
  /\ UNCHANGED <<request, ver, binding, trigger, tSnap>>

CommitInterrupt ==
  /\ interrupt = "open"
  /\ iSnap.ver = ver
  /\ interrupt' = "done"
  /\ IF iSnap.request = "pending" \/ EndsStaged
       THEN /\ request' = "interrupted"
            /\ ver' = ver + 1
            /\ binding' = IF iSnap.binding = "active" THEN "released" ELSE binding
       ELSE UNCHANGED <<request, ver, binding>>
  /\ UNCHANGED <<trigger, tSnap, iSnap>>

Next == OpenBinding \/ CommitBinding \/ Activate \/ OpenInterrupt \/ CommitInterrupt

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

TypeOK ==
  /\ request \in {"workspaceBindingPending", "pending", "interrupted"}
  /\ ver \in 0..2
  /\ binding \in {"none", "active", "released"}
  /\ trigger \in {"staged", "binding", "bound", "done"}
  /\ interrupt \in {"idle", "open", "done"}

\* An accepted interrupt ends the request, and nothing starts it again.
InterruptedNeverStarts == interrupt = "done" => request = "interrupted"

\* An ended request holds no workspace.
EndedHoldsNoWorkspace == request = "interrupted" => binding # "active"

Settles == <>(trigger = "done" /\ interrupt = "done")

====
