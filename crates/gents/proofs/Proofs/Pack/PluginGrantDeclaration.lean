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

/-- Filesystem access grant over normalized root identifiers. Empty root lists on
`readOnly` and `readWrite` are invalid declarations (never wildcards) and narrow
to `none`. -/
inductive FsAccess
  | none
  | readOnly (roots : List Nat)
  | readWrite (roots : List Nat)
  deriving DecidableEq, Repr

/-- An `FsAccess` declaration is valid only when `readOnly` and `readWrite` carry
at least one explicit root. Empty vectors are refused so they can never act as
wildcards. -/
def fsServable : FsAccess → Bool
  | .none => true
  | .readOnly roots => !roots.isEmpty
  | .readWrite roots => !roots.isEmpty

/-- Remove duplicate root identifiers while preserving first-occurrence order. -/
def dedupRootsAux (seen : List Nat) : List Nat → List Nat
  | [] => []
  | r :: rs =>
      if seen.contains r then dedupRootsAux seen rs
      else r :: dedupRootsAux (r :: seen) rs

def dedupRoots (xs : List Nat) : List Nat :=
  dedupRootsAux [] xs

/-- Intersect two root lists, preserving every root present in both without
duplication. Empty inputs intersect to `[]` (never a wildcard). -/
def intersectRoots (a b : List Nat) : List Nat :=
  dedupRoots (a.filter (fun r => b.contains r))

/-- Narrow a declared filesystem grant against a ceiling. Empty or disjoint root
sets narrow to `none`, never to an empty `readOnly []` / `readWrite []`. -/
def narrowFs : FsAccess → FsAccess → FsAccess
  | .none, _ => .none
  | _, .none => .none
  | .readOnly a, .readOnly b
  | .readOnly a, .readWrite b
  | .readWrite a, .readOnly b =>
      let merged := intersectRoots a b
      if merged.isEmpty then .none else .readOnly merged
  | .readWrite a, .readWrite b =>
      let merged := intersectRoots a b
      if merged.isEmpty then .none else .readWrite merged

/-- Canonicalize an `FsAccess` (deduplicating roots and collapsing empty lists
to `none`) for containment comparison. -/
def canonicalFs : FsAccess → FsAccess
  | .none => .none
  | .readOnly roots =>
      let deduped := dedupRoots roots
      if deduped.isEmpty then .none else .readOnly deduped
  | .readWrite roots =>
      let deduped := dedupRoots roots
      if deduped.isEmpty then .none else .readWrite deduped

/-- A requested `FsAccess` fits within a previously granted `FsAccess` only when
both are servable (non-empty when not `none`) and narrowing `requested` against
`granted` leaves `requested` intact. -/
def fsWithin (requested granted : FsAccess) : Bool :=
  fsServable requested && fsServable granted && (narrowFs requested granted == canonicalFs requested)

def fsAllowsRead : FsAccess → Nat → Bool
  | .none, _ => false
  | .readOnly roots, r => roots.contains r
  | .readWrite roots, r => roots.contains r

def fsAllowsWrite : FsAccess → Nat → Bool
  | .none, _ => false
  | .readOnly _, _ => false
  | .readWrite roots, r => roots.contains r

private theorem mem_dedupRootsAux : ∀ (seen xs : List Nat) (r : Nat),
    r ∈ dedupRootsAux seen xs → r ∈ xs
  | _, [], _, h => h
  | seen, x :: xs, r, h => by
    simp only [dedupRootsAux] at h
    split at h
    · exact List.mem_cons_of_mem x (mem_dedupRootsAux seen xs r h)
    · simp only [List.mem_cons] at h
      rcases h with rfl | htail
      · exact List.mem_cons_self r xs
      · exact List.mem_cons_of_mem x (mem_dedupRootsAux (x :: seen) xs r htail)

private theorem mem_intersectRoots {a b : List Nat} {r : Nat}
    (h : r ∈ intersectRoots a b) : r ∈ a ∧ r ∈ b := by
  unfold intersectRoots dedupRoots at h
  have hf := mem_dedupRootsAux [] _ r h
  rw [List.mem_filter] at hf
  exact ⟨hf.1, List.contains_iff_mem.mp hf.2⟩

theorem fs_empty_readonly_never_servable :
    fsServable (.readOnly []) = false := rfl

theorem fs_empty_readwrite_never_servable :
    fsServable (.readWrite []) = false := rfl

theorem narrow_fs_is_always_servable (a b : FsAccess) :
    fsServable (narrowFs a b) = true := by
  cases a <;> cases b <;> simp only [narrowFs]
  all_goals first | rfl | (split <;> simp_all [fsServable])

theorem narrow_fs_never_expands_read (a b : FsAccess) (r : Nat)
    (h : fsAllowsRead (narrowFs a b) r = true) :
    fsAllowsRead a r = true ∧ fsAllowsRead b r = true := by
  cases a with
  | none => simp [narrowFs, fsAllowsRead] at h
  | readOnly ra =>
    cases b with
    | none => simp [narrowFs, fsAllowsRead] at h
    | readOnly rb | readWrite rb =>
      simp only [narrowFs] at h
      split at h
      · simp [fsAllowsRead] at h
      · simp only [fsAllowsRead] at h ⊢
        have hm := mem_intersectRoots (List.contains_iff_mem.mp h)
        exact ⟨List.contains_iff_mem.mpr hm.1, List.contains_iff_mem.mpr hm.2⟩
  | readWrite ra =>
    cases b with
    | none => simp [narrowFs, fsAllowsRead] at h
    | readOnly rb | readWrite rb =>
      simp only [narrowFs] at h
      split at h
      · simp [fsAllowsRead] at h
      · simp only [fsAllowsRead] at h ⊢
        have hm := mem_intersectRoots (List.contains_iff_mem.mp h)
        exact ⟨List.contains_iff_mem.mpr hm.1, List.contains_iff_mem.mpr hm.2⟩

theorem narrow_fs_never_expands_write (a b : FsAccess) (r : Nat)
    (h : fsAllowsWrite (narrowFs a b) r = true) :
    fsAllowsWrite a r = true ∧ fsAllowsWrite b r = true := by
  cases a with
  | none => simp [narrowFs, fsAllowsWrite] at h
  | readOnly ra =>
    cases b with
    | none => simp [narrowFs, fsAllowsWrite] at h
    | readOnly rb | readWrite rb =>
      simp only [narrowFs] at h
      split at h <;> simp [fsAllowsWrite] at h
  | readWrite ra =>
    cases b with
    | none => simp [narrowFs, fsAllowsWrite] at h
    | readOnly rb =>
      simp only [narrowFs] at h
      split at h <;> simp [fsAllowsWrite] at h
    | readWrite rb =>
      simp only [narrowFs] at h
      split at h
      · simp [fsAllowsWrite] at h
      · simp only [fsAllowsWrite] at h ⊢
        have hm := mem_intersectRoots (List.contains_iff_mem.mp h)
        exact ⟨List.contains_iff_mem.mpr hm.1, List.contains_iff_mem.mpr hm.2⟩

theorem empty_granted_never_authorizes_nonempty_request (r : Nat) :
    fsWithin (.readWrite [r]) (.readWrite []) = false := by
  simp [fsWithin, fsServable]

theorem disjoint_ceilings_narrow_to_none :
    narrowFs (.readWrite [0]) (.readWrite [1]) = .none := by
  decide

end Pack.PluginGrantDeclaration
