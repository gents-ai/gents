---- MODULE TranscriptTouchMomentum ----
\* lean: ClientShell.ScrollAttribution.isReaderScroll, ClientShell.ScrollAttribution.shouldLandAtTop
\* crates: none
\* models: ClientShell.ViewRest.rests
\* paths: apps/gents-desktop/src/ui/lib/transcriptList.ts, apps/gents-desktop/src/ui/lib/scrollAttribution.ts, apps/gents-desktop/src/ui/lib/viewRest.ts, apps/gents-desktop/tests/playwright/transcript-touch.spec.ts
(***************************************************************************)
(* A touch reader holds, drags, multi-touches, and flings a transcript on  *)
(* WebKit while carried layout offsets (`hidden`) and content-shrink       *)
(* browser clamps interleave with the scroll owner (transcriptList.ts).    *)
(*                                                                         *)
(* Safeguards (each red config disables one):                              *)
(*   TrackMultiTouch     `touching` stays TRUE while any transcript finger *)
(*                       remains down (`activeTouches.size > 0`).          *)
(*   LiftCountsAsMotion  lifting the final finger resets rest timers and   *)
(*                       still-frame counters so immediate post-lift       *)
(*                       reconciles do not kill iOS momentum.              *)
(*   GuardBrowserClamp   content-shrink clamps pass `browserClamp = TRUE`  *)
(*                       to Lean `isReaderScroll`, preserving held mode.   *)
(*   GuardTopLand        reaching `scrollTop <= 0` with `hidden` consults  *)
(*                       Lean `shouldLandAtTop`, refusing to thrash        *)
(*                       `marginTop` while a finger holds the view.        *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_ClientShell_ScrollAttribution

CONSTANTS
  RestTicks,
  StillFramesNeeded,
  TrackMultiTouch,
  LiftCountsAsMotion,
  GuardBrowserClamp,
  GuardTopLand

Min(a, b) == IF a < b THEN a ELSE b

\* Lean `ClientShell.ViewRest.rests`, with scrollbar not dragged.
Rests(t, s, f) == ~t /\ s >= RestTicks /\ f >= StillFramesNeeded

VARIABLES
  fingers,
  touching,
  since,
  still,
  momentum,
  hidden,
  atTop,
  mode,
  wroteWhileHeld,
  killedMomentum,
  thrashedLand

vars ==
  <<fingers, touching, since, still, momentum, hidden, atTop, mode,
    wroteWhileHeld, killedMomentum, thrashedLand>>

Init ==
  /\ fingers = 0
  /\ touching = FALSE
  /\ since = RestTicks
  /\ still = StillFramesNeeded
  /\ momentum = FALSE
  /\ hidden = FALSE
  /\ atTop = FALSE
  /\ mode = "turn"
  /\ wroteWhileHeld = FALSE
  /\ killedMomentum = FALSE
  /\ thrashedLand = FALSE

TouchDown ==
  /\ fingers < 2
  /\ fingers' = fingers + 1
  /\ touching' = TRUE
  /\ since' = 0
  /\ still' = 0
  /\ momentum' = FALSE
  /\ UNCHANGED <<hidden, atTop, mode, wroteWhileHeld, killedMomentum, thrashedLand>>

OlderPageLands ==
  /\ ~hidden
  /\ (fingers > 0 \/ momentum)
  /\ hidden' = TRUE
  /\ UNCHANGED <<fingers, touching, since, still, momentum, atTop, mode,
                 wroteWhileHeld, killedMomentum, thrashedLand>>

ReachTop ==
  /\ ~atTop
  /\ fingers > 0
  /\ atTop' = TRUE
  /\ UNCHANGED <<fingers, touching, since, still, momentum, hidden, mode,
                 wroteWhileHeld, killedMomentum, thrashedLand>>

TouchLift ==
  /\ fingers > 0
  /\ fingers' = fingers - 1
  /\ touching' = IF TrackMultiTouch THEN (fingers - 1 > 0) ELSE FALSE
  /\ IF fingers - 1 = 0
       THEN /\ momentum' = TRUE
            /\ since' = IF LiftCountsAsMotion THEN 0 ELSE since
            /\ still' = IF LiftCountsAsMotion THEN 0 ELSE still
       ELSE UNCHANGED <<momentum, since, still>>
  /\ UNCHANGED <<hidden, atTop, mode, wroteWhileHeld, killedMomentum, thrashedLand>>

HoldQuietTick ==
  /\ ~momentum
  /\ (since < RestTicks \/ still < StillFramesNeeded)
  /\ since' = Min(since + 1, RestTicks)
  /\ still' = Min(still + 1, StillFramesNeeded)
  /\ UNCHANGED <<fingers, touching, momentum, hidden, atTop, mode,
                 wroteWhileHeld, killedMomentum, thrashedLand>>

MomentumEnds ==
  /\ momentum
  /\ momentum' = FALSE
  /\ since' = 0
  /\ still' = 0
  /\ UNCHANGED <<fingers, touching, hidden, atTop, mode,
                 wroteWhileHeld, killedMomentum, thrashedLand>>

ContentShrinkClamp ==
  /\ mode = "turn"
  /\ LET attributed ==
       isReaderScroll(FALSE, GuardBrowserClamp, TRUE, touching, FALSE, FALSE, TRUE, TRUE, FALSE)
     IN mode' = IF attributed THEN "corrupted" ELSE mode
  /\ UNCHANGED <<fingers, touching, since, still, momentum, hidden, atTop,
                 wroteWhileHeld, killedMomentum, thrashedLand>>

ScrollAtTop ==
  /\ hidden
  /\ atTop
  /\ LET land == IF GuardTopLand
                   THEN shouldLandAtTop(hidden, atTop, touching, FALSE)
                   ELSE TRUE
     IN /\ land
        /\ IF fingers > 0
             THEN /\ thrashedLand' = TRUE
                  /\ UNCHANGED hidden
             ELSE /\ hidden' = FALSE
                  /\ UNCHANGED thrashedLand
  /\ UNCHANGED <<fingers, touching, since, still, momentum, atTop, mode,
                 wroteWhileHeld, killedMomentum>>

OwnerReconcileWrite ==
  /\ hidden
  /\ Rests(touching, since, still)
  /\ IF fingers > 0
       THEN /\ wroteWhileHeld' = TRUE
            /\ UNCHANGED <<killedMomentum, hidden>>
       ELSE IF momentum
         THEN /\ killedMomentum' = TRUE
              /\ UNCHANGED <<wroteWhileHeld, hidden>>
         ELSE /\ hidden' = FALSE
              /\ UNCHANGED <<wroteWhileHeld, killedMomentum>>
  /\ UNCHANGED <<fingers, touching, since, still, momentum, atTop, mode, thrashedLand>>

Next ==
  \/ TouchDown
  \/ OlderPageLands
  \/ ReachTop
  \/ TouchLift
  \/ HoldQuietTick
  \/ MomentumEnds
  \/ ContentShrinkClamp
  \/ ScrollAtTop
  \/ OwnerReconcileWrite

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ fingers \in 0..2
  /\ touching \in BOOLEAN
  /\ since \in 0..RestTicks
  /\ still \in 0..StillFramesNeeded
  /\ momentum \in BOOLEAN
  /\ hidden \in BOOLEAN
  /\ atTop \in BOOLEAN
  /\ mode \in {"turn", "corrupted"}
  /\ wroteWhileHeld \in BOOLEAN
  /\ killedMomentum \in BOOLEAN
  /\ thrashedLand \in BOOLEAN

NoWriteWhileHeld == ~wroteWhileHeld
MomentumPreserved == ~killedMomentum
ClampPreservesMode == mode = "turn"
NoLandThrashWhileHeld == ~thrashedLand
====
