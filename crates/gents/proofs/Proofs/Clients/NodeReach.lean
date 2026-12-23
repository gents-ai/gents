/-! Which devices may reach a desktop-managed node's HTTP listener. A home
listens on loopback unless its `network.json` names one of the computer's own
addresses; the desktop offers only addresses a private network routes, so
letting phones in never puts the node on the public internet. -/

namespace NodeReach

/-- An address of one of the computer's interfaces: an IPv4 address by its
four octets, or an IPv6 address by its eight 16-bit segments. -/
inductive Address where
  | v4 (a b c d : Nat)
  | v6 (segments : List Nat)
  deriving DecidableEq, Repr

/-- Whether the desktop offers an interface address for other devices to
reach the node at: the IPv4 private ranges (`10/8`, `172.16/12`,
`192.168/16`), the shared range tailnets such as Tailscale use (`100.64/10`)
and IPv6 unique local addresses (`fc00::/7`).

External premise: routers do not forward these ranges to or from the public
internet, so a node listening on one is reachable only from the networks the
computer is on. Loopback, unspecified, link-local and public addresses are
never offered: loopback is what "this computer only" already means, the node
refuses to bind every interface, a link-local address changes with the link,
and a public address would expose the node beyond the person's network. A
person who wants that still sets it with `gents runtime service install
--http-addr`. -/
def offered : Address → Bool
  | .v4 a b _ _ =>
    a == 10 || (a == 172 && 16 ≤ b && b ≤ 31) || (a == 192 && b == 168)
      || (a == 100 && 64 ≤ b && b ≤ 127)
  | .v6 (first :: _) => first / 512 == 0xfc00 / 512
  | .v6 [] => false

/-- What allowing devices on a network records as the home's listen address:
the chosen address when it is offered, and nothing otherwise. Recording
nothing returns the home to loopback, which is also how a person who left the
network the address belonged to gets the node listening again. -/
def listenAddress : Option Address → Option Address
  | some address => if offered address then some address else none
  | none => none

theorem loopback_is_never_offered (b c d : Nat) : offered (.v4 127 b c d) = false := by
  simp [offered]

theorem the_unspecified_address_is_never_offered :
    offered (.v4 0 0 0 0) = false ∧ offered (.v6 [0, 0, 0, 0, 0, 0, 0, 0]) = false := by
  decide

theorem ipv4_link_local_is_never_offered (c d : Nat) : offered (.v4 169 254 c d) = false := by
  simp [offered]

theorem ipv6_loopback_and_link_local_are_never_offered (rest : List Nat) :
    offered (.v6 [0, 0, 0, 0, 0, 0, 0, 1]) = false ∧ offered (.v6 (0xfe80 :: rest)) = false := by
  simp [offered]

theorem a_recorded_address_is_offered (choice : Option Address) (address : Address)
    (h : listenAddress choice = some address) : offered address = true := by
  cases choice with
  | none => simp [listenAddress] at h
  | some chosen =>
    simp only [listenAddress] at h
    split at h
    · cases h; assumption
    · cases h

theorem this_computer_only_records_nothing : listenAddress none = none := rfl

end NodeReach
