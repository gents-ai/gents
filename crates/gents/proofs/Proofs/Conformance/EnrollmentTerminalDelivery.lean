import Proofs.P2P.Enrollment.TerminalDelivery
import Proofs.Conformance.Family

namespace Conformance.EnrollmentTerminalDelivery

open Lean Enrollment.TerminalDelivery

deriving instance ToJson for DeliveryDecision, DeliveryInput

structure DeliveryOutput where
  decision : DeliveryDecision
  backoffSeconds : Nat
  deriving ToJson

def cases : List DeliveryInput :=
  [ { delivered := true, terminalAgeSeconds := 0, failedAttempts := 0, elapsedSinceLastAttempt := 0 }
  , { delivered := true, terminalAgeSeconds := 100000, failedAttempts := 15, elapsedSinceLastAttempt := 0 }
  , { delivered := false, terminalAgeSeconds := 0, failedAttempts := 0, elapsedSinceLastAttempt := 0 }
  , { delivered := false, terminalAgeSeconds := 86399, failedAttempts := 0, elapsedSinceLastAttempt := 0 }
  , { delivered := false, terminalAgeSeconds := 86400, failedAttempts := 0, elapsedSinceLastAttempt := 0 }
  , { delivered := false, terminalAgeSeconds := 100000, failedAttempts := 3, elapsedSinceLastAttempt := 10000 }
  , { delivered := false, terminalAgeSeconds := 30, failedAttempts := 1, elapsedSinceLastAttempt := 29 }
  , { delivered := false, terminalAgeSeconds := 30, failedAttempts := 1, elapsedSinceLastAttempt := 30 }
  , { delivered := false, terminalAgeSeconds := 100, failedAttempts := 2, elapsedSinceLastAttempt := 59 }
  , { delivered := false, terminalAgeSeconds := 100, failedAttempts := 2, elapsedSinceLastAttempt := 60 }
  , { delivered := false, terminalAgeSeconds := 500, failedAttempts := 3, elapsedSinceLastAttempt := 119 }
  , { delivered := false, terminalAgeSeconds := 500, failedAttempts := 3, elapsedSinceLastAttempt := 120 }
  , { delivered := false, terminalAgeSeconds := 1000, failedAttempts := 4, elapsedSinceLastAttempt := 239 }
  , { delivered := false, terminalAgeSeconds := 1000, failedAttempts := 4, elapsedSinceLastAttempt := 240 }
  , { delivered := false, terminalAgeSeconds := 5000, failedAttempts := 7, elapsedSinceLastAttempt := 1919 }
  , { delivered := false, terminalAgeSeconds := 5000, failedAttempts := 7, elapsedSinceLastAttempt := 1920 }
  , { delivered := false, terminalAgeSeconds := 10000, failedAttempts := 8, elapsedSinceLastAttempt := 3599 }
  , { delivered := false, terminalAgeSeconds := 10000, failedAttempts := 8, elapsedSinceLastAttempt := 3600 }
  , { delivered := false, terminalAgeSeconds := 20000, failedAttempts := 9, elapsedSinceLastAttempt := 3599 }
  , { delivered := false, terminalAgeSeconds := 20000, failedAttempts := 9, elapsedSinceLastAttempt := 3600 }
  , { delivered := false, terminalAgeSeconds := 25000, failedAttempts := 10, elapsedSinceLastAttempt := 0 }
  , { delivered := false, terminalAgeSeconds := 25000, failedAttempts := 10, elapsedSinceLastAttempt := 10000 }
  , { delivered := false, terminalAgeSeconds := 25000, failedAttempts := 15, elapsedSinceLastAttempt := 10000 }
  ]

@[conformance_family]
def decision : Family DeliveryInput DeliveryOutput where
  inputs := cases
  model := fun i =>
    { decision := deliveryDecision i
      backoffSeconds := retryBackoffSeconds i.failedAttempts }

end Conformance.EnrollmentTerminalDelivery
