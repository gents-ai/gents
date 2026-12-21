/-! Precedence for selecting a runtime's P2P transport across the CLI flag,
environment variable, persisted `network.json`, recorded `runtime.json`
(used by `prepare-runtime` when no explicit or persisted setting overrides it),
and the built-in default (`pinc`).

Native service definitions keep a fixed `ProgramArguments` list
(`gents server --home <HOME> --system-log`), so a persisted transport choice
lives in `<HOME>/network.json` alongside the other network settings rather than
as an extra service argument. -/

namespace P2pTransportConfig

inductive Transport where
  /-- Local-only mode: no P2P endpoint is started. -/
  | none
  /-- PINC peer-to-peer transport. -/
  | pinc
  deriving DecidableEq, Repr

/-- An optional transport setting from one configuration source. -/
inductive TransportChoice where
  | unset
  | none
  | pinc
  deriving DecidableEq, Repr

def firstSet (higher lower : TransportChoice) : TransportChoice :=
  match higher with
  | .unset => lower
  | choice => choice

/-- Effective P2P transport resolved in strict precedence order:
1. explicit CLI flag (`--p2p-transport`)
2. environment variable (`GENTS_P2P_TRANSPORT`)
3. home network settings (`network.json`'s `p2p_transport`)
4. previously recorded runtime state (`runtime.json`, consulted by
   `prepare-runtime` when no higher source is set)
5. default (`pinc`). -/
def resolve
    (cli : TransportChoice)
    (env : TransportChoice)
    (networkSettings : TransportChoice)
    (recordedRuntime : TransportChoice) : Transport :=
  match firstSet (firstSet cli env) (firstSet networkSettings recordedRuntime) with
  | .none => .none
  | .pinc | .unset => .pinc

theorem cli_none_overrides_all (env net rec : TransportChoice) :
    resolve .none env net rec = .none := rfl

theorem cli_pinc_overrides_all (env net rec : TransportChoice) :
    resolve .pinc env net rec = .pinc := rfl

theorem env_overrides_persisted_when_cli_unset (net rec : TransportChoice) :
    resolve .unset .none net rec = .none ∧ resolve .unset .pinc net rec = .pinc :=
  ⟨rfl, rfl⟩

theorem network_settings_overrides_recorded_runtime (rec : TransportChoice) :
    resolve .unset .unset .none rec = .none ∧ resolve .unset .unset .pinc rec = .pinc :=
  ⟨rfl, rfl⟩

theorem recorded_runtime_applies_when_higher_sources_unset :
    resolve .unset .unset .unset .none = .none ∧ resolve .unset .unset .unset .pinc = .pinc :=
  ⟨rfl, rfl⟩

theorem default_is_pinc :
    resolve .unset .unset .unset .unset = .pinc := rfl

/-- Folding CLI over env before resolving agrees with resolving all four
sources separately.
External premise: clap's `#[arg(long, env = "GENTS_P2P_TRANSPORT")]` on
`ServeArgs::p2p_transport` applies the CLI flag over `GENTS_P2P_TRANSPORT`
before `resolve_p2p_transport` runs for `gents server` and `prepare-runtime`;
managed service updates supply the service definition's `GENTS_P2P_TRANSPORT`
variable directly as `env`. -/
theorem coalesce_cli_env (cli env net rec : TransportChoice) :
    resolve (firstSet cli env) .unset net rec = resolve cli env net rec := by
  cases cli <;> cases env <;> cases net <;> cases rec <;> rfl

end P2pTransportConfig
