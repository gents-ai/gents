/-! # Network grants a pack may declare

A pack declares its plugin's network grant and HTTP timeout, and the host
checks the declaration when the pack is validated. The host serves only
allow-list entries for hostnames and IP literals, never raw TCP. A wildcard
names a domain, so it cannot name an IP literal or carry an install-time port
variable. A timeout of zero is refused.

Entry text is abstracted to what decides servability: whether the entry is a
wildcard, whether it names an IP literal, and whether its port is an
install-time variable. A servable `portVariable` entry is accepted at
declaration validation time and is enforceable by the runtime HTTP allow-list
only after install-time resolution into a concrete port. Malformed entry text
and invalid port templates are refused by the parser and are covered by the
parser's own tests. -/

namespace Pack.PluginGrantDeclaration

inductive NetKind
  | noNet
  | anyHost
  | hosts
  | rawTcp

structure Entry where
  wildcard : Bool
  literal : Bool
  portVariable : Bool := false

structure Grant where
  net : NetKind
  entries : List Entry
  httpTimeoutMs : Option Nat

def entryServable (e : Entry) : Bool :=
  !(e.wildcard && e.literal) && !(e.wildcard && e.portVariable)

def netServable : NetKind → List Entry → Bool
  | .noNet, _ => true
  | .anyHost, _ => true
  | .hosts, es => es.all entryServable
  | .rawTcp, _ => false

def timeoutServable : Option Nat → Bool
  | some 0 => false
  | _ => true

def servable (g : Grant) : Bool :=
  netServable g.net g.entries && timeoutServable g.httpTimeoutMs

theorem raw_tcp_is_never_servable (es : List Entry) (t : Option Nat) :
    servable { net := .rawTcp, entries := es, httpTimeoutMs := t } = false := by
  simp [servable, netServable]

theorem zero_timeout_is_never_servable (n : NetKind) (es : List Entry) :
    servable { net := n, entries := es, httpTimeoutMs := some 0 } = false := by
  cases n <;> simp [servable, netServable, timeoutServable]

theorem wildcard_over_ip_is_never_servable (es : List Entry) (t : Option Nat) (pv : Bool)
    (h : ({ wildcard := true, literal := true, portVariable := pv } : Entry) ∈ es) :
    servable { net := .hosts, entries := es, httpTimeoutMs := t } = false := by
  have hall : es.all entryServable = false := by
    rw [List.all_eq_false]
    exact ⟨{ wildcard := true, literal := true, portVariable := pv }, h, by cases pv <;> decide⟩
  simp [servable, netServable, hall]

theorem wildcard_with_port_variable_is_never_servable (es : List Entry) (t : Option Nat) (lit : Bool)
    (h : ({ wildcard := true, literal := lit, portVariable := true } : Entry) ∈ es) :
    servable { net := .hosts, entries := es, httpTimeoutMs := t } = false := by
  have hall : es.all entryServable = false := by
    rw [List.all_eq_false]
    exact ⟨{ wildcard := true, literal := lit, portVariable := true }, h, by cases lit <;> decide⟩
  simp [servable, netServable, hall]

theorem plain_hostname_is_servable :
    servable { net := .hosts, entries := [{ wildcard := false, literal := false }], httpTimeoutMs := none } = true := by
  decide

theorem literal_address_is_servable :
    servable { net := .hosts, entries := [{ wildcard := false, literal := true }], httpTimeoutMs := none } = true := by
  decide

theorem literal_address_with_port_variable_is_servable :
    servable { net := .hosts, entries := [{ wildcard := false, literal := true, portVariable := true }], httpTimeoutMs := none } = true := by
  decide

theorem plain_hostname_with_port_variable_is_servable :
    servable { net := .hosts, entries := [{ wildcard := false, literal := false, portVariable := true }], httpTimeoutMs := none } = true := by
  decide

end Pack.PluginGrantDeclaration
