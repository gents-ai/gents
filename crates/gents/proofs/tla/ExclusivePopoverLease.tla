---- MODULE ExclusivePopoverLease ----
\* lean: none
\* crates: none
\* paths: apps/gents-desktop/src/ui/hooks/useExclusivePopover.ts, apps/gents-desktop/tests/bombadil/spec.ts
(***************************************************************************)
(* The desktop shell's one-popup lease (`useExclusivePopover`) for two     *)
(* owners, A and B, each a Base UI popover, combobox or dialog.            *)
(*                                                                          *)
(* Actors and their atomic steps, from the hook, React 19 and Base UI 1.8: *)
(*  - Request(o): the owner's `onOpenChange(true)`. With no lease holder   *)
(*    the owner takes the lease and its open state is set; with a holder   *)
(*    the owner is queued and the holder is asked to close                 *)
(*    (`closeForPeer`): the holder's requested-open flag is cleared, its   *)
(*    open state is cleared (or deferred until attach when                 *)
(*    `DeferCloseUntilAttach` holds and the popup has not yet attached),   *)
(*    and the lease is released at once unless the holder awaits unmount.  *)
(*  - Commit(o): React commits the owner's open state. Base UI marks the   *)
(*    popup mounted on an open commit. On a close commit, Base UI's        *)
(*    `useOpenChangeComplete` / `useAnimationsFinished` arms its exit      *)
(*    unmount only when `popupRef.current` is already attached; if `open`  *)
(*    commits false before attach, `useAnimationsFinished` returns early   *)
(*    and the popup never unmounts once it attaches.                       *)
(*  - Attach(o): the popup element attaches (`popupRef(el)`). Base UI      *)
(*    portals it through `FloatingPortal` (`containerElement`, then        *)
(*    `portalNode` in a ref callback), so passive effects (such as         *)
(*    `SearchPalette`'s `useEffect`) can interleave between the open       *)
(*    commit and the attach (`MountLag = TRUE`). With                      *)
(*    `DeferCloseUntilAttach = TRUE`, an attach whose owner was already    *)
(*    asked to close (`~requested[o]`) now sets `open` to false while the  *)
(*    element is attached so Base UI arms its exit cleanly.                *)
(*  - RefBounce(o): React `<StrictMode>` (`disappearLayoutEffects` ->      *)
(*    `reappearLayoutEffects`) or Base UI's `useMergedRefs` transiently    *)
(*    invokes `popupRef(null)` then `popupRef(el)` while the popup DOM     *)
(*    element remains connected. Without `IgnoreConnectedDetach`, a        *)
(*    closed-but-still-mounted holder releases the lease during the bounce *)
(*    and opens the queued peer on top of it.                              *)
(*  - Detach(o): an exiting popup finishes its exit and unmounts; the      *)
(*    lease is released and a queued owner takes it.                       *)
(*                                                                          *)
(* `AtMostOneMounted`: at most one popup element is in the document, the   *)
(* Bombadil property `desktop_shell_does_not_stack_dialogs`.               *)
(* `RequestServed`: a queued request is eventually served.                 *)
(*                                                                          *)
(* GREEN `MCExclusivePopoverLease` (the hook, with lagging attach and ref  *)
(* bounce) and `MCExclusivePopoverLeaseSynchronous` (synchronous attach).  *)
(* RED: `MountLag` (lease held only while attached), `ReleaseOnClose`      *)
(* (lease released on close), `CloseBeforeAttach` (clearing `open` before  *)
(* attach leaves a zombie popup that starves the queued peer), and         *)
(* `RefBounce` (releasing on a connected ref bounce stacks both popups).   *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
  MountLag,               \* other steps may run between a commit and its attach
  Holds,                  \* "attached" | "committed"
  ReleaseOnClose,         \* the lease is released when its holder is asked to close
  DeferCloseUntilAttach,  \* defer `setOpen(false)` until `popupRef` attaches
  IgnoreConnectedDetach   \* ignore transient `popupRef(null)` while DOM node stays connected

Owners == {"A", "B"}

VARIABLES
  requested,  \* the owner's `requestedOpenRef`
  want,       \* the owner's React `open` state as last set
  shown,      \* the owner's React `open` state as last committed
  mounted,    \* Base UI keeps the owner's popup mounted (open committed, exit not done)
  attached,   \* the owner's popup element is in the document
  exiting,    \* Base UI armed its exit unmount (`open` committed false while attached)
  bounced,    \* whether a transient ref bounce already ran for the current attach
  holder,     \* the lease holder, or "none"
  queued,     \* the owner waiting for the lease, or "none"
  requests    \* requests still to make, per owner

vars == <<requested, want, shown, mounted, attached, exiting, bounced, holder, queued, requests>>

Init ==
  /\ requested = [o \in Owners |-> FALSE]
  /\ want = [o \in Owners |-> FALSE]
  /\ shown = [o \in Owners |-> FALSE]
  /\ mounted = [o \in Owners |-> FALSE]
  /\ attached = [o \in Owners |-> FALSE]
  /\ exiting = [o \in Owners |-> FALSE]
  /\ bounced = [o \in Owners |-> FALSE]
  /\ holder = "none"
  /\ queued = "none"
  /\ requests = [o \in Owners |-> 1]

\* A commit whose attach has not run yet.
Lagging(o) == mounted[o] /\ ~attached[o]

\* With `MountLag = FALSE` an attach follows its commit before any other step.
Quiet == MountLag \/ \A o \in Owners : ~Lagging(o)

Awaits(o) ==
  attached[o] \/ (Holds = "committed" /\ mounted[o])

Request(o) ==
  /\ Quiet
  /\ requests[o] > 0 /\ holder # o
  /\ requests' = [requests EXCEPT ![o] = @ - 1]
  /\ IF holder = "none"
       THEN /\ holder' = o
            /\ requested' = [requested EXCEPT ![o] = TRUE]
            /\ want' = [want EXCEPT ![o] = TRUE]
            /\ UNCHANGED queued
       ELSE IF ~ReleaseOnClose /\ Awaits(holder)
         THEN /\ requested' = [requested EXCEPT ![holder] = FALSE, ![o] = TRUE]
              /\ want' =
                   IF DeferCloseUntilAttach /\ mounted[holder] /\ ~attached[holder]
                     THEN want
                     ELSE [want EXCEPT ![holder] = FALSE]
              /\ queued' = o /\ UNCHANGED holder
         ELSE /\ requested' = [requested EXCEPT ![holder] = FALSE, ![o] = TRUE]
              /\ want' = [want EXCEPT ![holder] = FALSE, ![o] = TRUE]
              /\ holder' = o /\ queued' = "none"
  /\ UNCHANGED <<shown, mounted, attached, exiting, bounced>>

Commit(o) ==
  /\ Quiet
  /\ shown[o] # want[o]
  /\ shown' = [shown EXCEPT ![o] = want[o]]
  /\ mounted' = [mounted EXCEPT ![o] = @ \/ want[o]]
  /\ exiting' =
       [exiting EXCEPT ![o] =
         IF ~want[o] /\ mounted[o] /\ attached[o] THEN TRUE
         ELSE IF want[o] THEN FALSE
         ELSE @]
  /\ UNCHANGED <<requested, want, attached, bounced, holder, queued, requests>>

\* Base UI keeps a popup mounted from its open commit through its exit, so
\* a popup whose open committed attaches even if a peer already requested close.
Attach(o) ==
  /\ mounted[o] /\ ~attached[o]
  /\ attached' = [attached EXCEPT ![o] = TRUE]
  /\ bounced' = [bounced EXCEPT ![o] = FALSE]
  /\ want' =
       IF DeferCloseUntilAttach /\ ~requested[o]
         THEN [want EXCEPT ![o] = FALSE]
         ELSE want
  /\ UNCHANGED <<requested, shown, mounted, exiting, holder, queued, requests>>

\* Transient `popupRef(null)` -> `popupRef(el)` while the element stays connected
\* in the document (React StrictMode `disappearLayoutEffects` or `useMergedRefs`).
RefBounce(o) ==
  /\ Quiet
  /\ attached[o] /\ ~bounced[o]
  /\ bounced' = [bounced EXCEPT ![o] = TRUE]
  /\ IF ~IgnoreConnectedDetach /\ ~requested[o] /\ holder = o
       THEN IF queued # "none"
              THEN /\ holder' = queued /\ queued' = "none"
                   /\ want' = [want EXCEPT ![queued] = TRUE]
              ELSE /\ holder' = "none" /\ UNCHANGED <<queued, want>>
       ELSE UNCHANGED <<holder, queued, want>>
  /\ UNCHANGED <<requested, shown, mounted, attached, exiting, requests>>

Detach(o) ==
  /\ Quiet
  /\ attached[o] /\ exiting[o] /\ ~want[o] /\ ~shown[o]
  /\ attached' = [attached EXCEPT ![o] = FALSE]
  /\ mounted' = [mounted EXCEPT ![o] = FALSE]
  /\ exiting' = [exiting EXCEPT ![o] = FALSE]
  /\ bounced' = [bounced EXCEPT ![o] = FALSE]
  /\ IF holder = o
       THEN IF queued # "none"
              THEN /\ holder' = queued /\ queued' = "none"
                   /\ want' = [want EXCEPT ![queued] = TRUE]
              ELSE /\ holder' = "none" /\ UNCHANGED <<queued, want>>
       ELSE UNCHANGED <<holder, queued, want>>
  /\ UNCHANGED <<requested, shown, requests>>

Next == \E o \in Owners :
  Request(o) \/ Commit(o) \/ Attach(o) \/ RefBounce(o) \/ Detach(o)

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

TypeOK ==
  /\ requested \in [Owners -> BOOLEAN]
  /\ want \in [Owners -> BOOLEAN]
  /\ shown \in [Owners -> BOOLEAN]
  /\ mounted \in [Owners -> BOOLEAN]
  /\ attached \in [Owners -> BOOLEAN]
  /\ exiting \in [Owners -> BOOLEAN]
  /\ bounced \in [Owners -> BOOLEAN]
  /\ holder \in Owners \cup {"none"}
  /\ queued \in Owners \cup {"none"}
  /\ requests \in [Owners -> 0..1]

AtMostOneMounted == Cardinality({o \in Owners : attached[o]}) <= 1

RequestServed == queued # "none" ~> queued = "none"
====
