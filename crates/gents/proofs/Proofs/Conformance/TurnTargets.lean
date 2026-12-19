import Proofs.Conformance.Family
import Proofs.Inference.InferenceCall.ControllerBookkeeping

namespace TurnTargets

open InferenceCall.ControllerBookkeeping

def primary : ServedTarget :=
  { backendId := "backend-a", modelName := "model-a" }

def fallback : ServedTarget :=
  { backendId := "backend-b", modelName := "model-b" }

def attempt
    (target : Option ServedTarget)
    (reachedProvider : Bool := true)
    (usageLimited : Bool := false)
    (resetsAt : Option String := none) : TurnAttempt :=
  { target, reachedProvider, usageLimited, resetsAt }

def completed (target : ServedTarget) : TurnAttempt :=
  attempt (some target)

def limited (target : ServedTarget) : TurnAttempt :=
  attempt (some target) (usageLimited := true) (resetsAt := some "2026-12-18T18:00:00Z")

def queued (target : ServedTarget) : TurnAttempt :=
  attempt (some target) (reachedProvider := false)

def refusedBeforeProvider (target : ServedTarget) : TurnAttempt :=
  attempt (some target) (reachedProvider := false) (usageLimited := true)

def fixture (a b : ServedTarget) (notify : Bool := true) : TurnTargetInput :=
  let turn := fun attempts => { attempts, notifyOnSwitch := notify }
  { turns := [ turn [completed a]
             , turn [limited a, completed b]
             , turn [completed b]
             , turn [limited a, completed a]
             , turn [queued b, refusedBeforeProvider b]
             , turn [completed b] ] }

/-- One family covering served-target selection, consecutive switches,
unserved turns, usage-limit reasons and notice suppression. -/
@[conformance_family]
def projection : Conformance.Family TurnTargetInput (List TurnTargetProjection) :=
  { inputs :=
      [ fixture primary fallback true
      , fixture primary fallback false
      , { turns :=
            [ { attempts := [limited primary], notifyOnSwitch := true }
            , { attempts := [completed fallback], notifyOnSwitch := true } ] }
      , { turns :=
            [ { attempts := [completed primary], notifyOnSwitch := true }
            , { attempts := [completed fallback], notifyOnSwitch := true } ] }
      , { turns :=
            [ { attempts := [completed primary], notifyOnSwitch := true }
            , { attempts := [queued fallback], notifyOnSwitch := true }
            , { attempts := [completed primary], notifyOnSwitch := true } ] }
      , { turns :=
            [ { attempts := [completed primary], notifyOnSwitch := true }
            , { attempts := [limited primary, completed primary], notifyOnSwitch := true }
            , { attempts := [completed fallback], notifyOnSwitch := true } ] }
      , { turns := [] }
      , { turns := [{ attempts := [attempt none], notifyOnSwitch := true }] }
      ]
    model := projectTurnTargets }

end TurnTargets
