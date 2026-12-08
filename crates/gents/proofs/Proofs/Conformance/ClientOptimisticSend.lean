import Proofs.Clients.ClientShell.OptimisticSend

/-- The optimistic send's views, kept transcript rows and generated traces,
executed from the Lean owner for the desktop's `chatDeliveryView` binding and
the native idempotent-send replay, and with the own lines, working cases,
landings and reopens for the terminal shell's replay (`gents-shell`
`app::sent::conformance`). -/
def main : IO Unit := IO.println ClientOptimisticSend.casesJson
