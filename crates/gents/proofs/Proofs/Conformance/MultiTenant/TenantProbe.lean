import Proofs.Automation.EventDelivery.TenantProbe
import Proofs.Conformance.Family

namespace Conformance.MultiTenantProbe

open Lean EventDelivery.TenantProbe

deriving instance Lean.ToJson for ProbeMode, ActorProbeAction

/-- Zero-argument enum projection of `ProbeOutcome` so `@[conformance_function]`
exhaustively enumerates the full 128-case domain of `decideActorProbe`. -/
inductive ProbeOutcomeKind where
  | visibleMatch
  | visibleMiss
  | notVisibleToActor
  | transientError
  deriving DecidableEq, Repr, ToJson

def ProbeOutcomeKind.toOutcome : ProbeOutcomeKind → ProbeOutcome
  | .visibleMatch => .visible true
  | .visibleMiss => .visible false
  | .notVisibleToActor => .notVisibleToActor
  | .transientError => .transientError

/-- Exhaustive 128-case full-domain conformance wrapper for
`EventDelivery.TenantProbe.decideActorProbe`. -/
def decideActorProbe (mode : ProbeMode) (actorTenantActive sourceTenantActive : Bool)
    (alreadySeen suppressedAtCurrentRev : Bool) (outcome : ProbeOutcomeKind) : ActorProbeAction :=
  EventDelivery.TenantProbe.decideActorProbe mode actorTenantActive sourceTenantActive
    alreadySeen suppressedAtCurrentRev outcome.toOutcome

attribute [conformance_function] decideActorProbe

structure CursorPrefixInput where
  name : String
  doc1Outcome : String
  doc1RevBump : Bool
  doc2Delivered : Bool
  partialSlice : Bool
  actorTenantActive : Bool
  deriving ToJson

structure CursorPrefixOutcome where
  suppressedAtRev0 : Bool
  deferCount : Nat
  probeCountAfterRepeat : Nat
  deliveredAfterBump : Bool
  cursorBeforeBump : Nat
  cursorAfterBump : Nat
  deriving DecidableEq, Repr, ToJson

/-- `EventDelivery.TenantProbe.stepDoc` + `advanceCursorPrefix`: verifies terminal
`notVisibleToActor` suppression (0 defers, 1 probe across rescans), pre-snapshot
`auth_rev` bump wakeup, contiguous cursor prefix safety, partial slice rejection,
and suspended tenant freeze. -/
@[conformance_family]
def cursorPrefix : Family CursorPrefixInput CursorPrefixOutcome where
  inputs :=
    [ { name := "unreadable_suppresses_then_wakes_on_rev_bump"
      , doc1Outcome := "not_visible", doc1RevBump := true, doc2Delivered := true
      , partialSlice := false, actorTenantActive := true }
    , { name := "unreadable_stays_terminal_without_rev_bump"
      , doc1Outcome := "not_visible", doc1RevBump := false, doc2Delivered := true
      , partialSlice := false, actorTenantActive := true }
    , { name := "partial_slice_cannot_advance_cursor"
      , doc1Outcome := "not_visible", doc1RevBump := false, doc2Delivered := true
      , partialSlice := true, actorTenantActive := true }
    , { name := "suspended_tenant_freezes_probe_and_cursor"
      , doc1Outcome := "visible_match", doc1RevBump := false, doc2Delivered := false
      , partialSlice := false, actorTenantActive := false }
    , { name := "filter_miss_settles_and_advances_cursor"
      , doc1Outcome := "visible_miss", doc1RevBump := false, doc2Delivered := true
      , partialSlice := false, actorTenantActive := true } ]
  model := fun i =>
    let outcome1 : ProbeOutcome :=
      match i.doc1Outcome with
      | "visible_match" => .visible true
      | "visible_miss" => .visible false
      | "transient" => .transientError
      | _ => .notVisibleToActor
    let obs1 := stepDoc .boundedAtAuthRev i.actorTenantActive true {} 0 outcome1 (outcome1 == .visible true)
    let obsRepeat := repeatScans .boundedAtAuthRev i.actorTenantActive true 3 obs1 0 outcome1 false
    let obs2 : DocObservation :=
      if i.doc2Delivered then stepDoc .boundedAtAuthRev i.actorTenantActive true {} 0 (.visible true) true
      else {}
    let journal : List ArrivalSlot :=
      if i.partialSlice then [⟨2, "d2"⟩] else [⟨1, "d1"⟩, ⟨2, "d2"⟩]
    let docsBefore : String → DocObservation := fun d => if d == "d1" then obsRepeat else if d == "d2" then obs2 else {}
    let cursorBefore := advanceCursorPrefix docsBefore 0 journal
    let obsAfterBump :=
      if i.doc1RevBump then
        stepDoc .boundedAtAuthRev i.actorTenantActive true obsRepeat 1 (.visible true) true
      else obsRepeat
    let docsAfter : String → DocObservation := fun d => if d == "d1" then obsAfterBump else if d == "d2" then obs2 else {}
    let cursorAfter := advanceCursorPrefix docsAfter cursorBefore journal
    { suppressedAtRev0 := obsRepeat.isSuppressedAt 0
    , deferCount := obsRepeat.deferCount
    , probeCountAfterRepeat := obsRepeat.probeCount
    , deliveredAfterBump := obsAfterBump.admitted
    , cursorBeforeBump := cursorBefore
    , cursorAfterBump := cursorAfter }

end Conformance.MultiTenantProbe
