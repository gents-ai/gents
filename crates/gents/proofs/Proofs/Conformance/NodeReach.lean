import Proofs.Clients.NodeReach
import Proofs.Conformance.Family

namespace Conformance.NodeReach

open Lean

structure V4Input where
  octets : List Nat
  deriving ToJson

structure V6Input where
  segments : List Nat
  deriving ToJson

def v4 : List Nat → _root_.NodeReach.Address
  | [a, b, c, d] => .v4 a b c d
  | _ => .v4 0 0 0 0

/-- Each range's edges and a neighbour just outside it, loopback, the
unspecified address, link-local and public addresses. -/
@[conformance_family]
def offeredV4 : Family V4Input Bool where
  inputs := [
    ⟨[10, 0, 0, 1]⟩, ⟨[10, 255, 255, 254]⟩, ⟨[11, 0, 0, 1]⟩, ⟨[9, 255, 255, 255]⟩,
    ⟨[172, 16, 0, 1]⟩, ⟨[172, 31, 255, 254]⟩, ⟨[172, 15, 0, 1]⟩, ⟨[172, 32, 0, 1]⟩,
    ⟨[192, 168, 99, 26]⟩, ⟨[192, 169, 0, 1]⟩, ⟨[192, 167, 0, 1]⟩,
    ⟨[100, 64, 0, 7]⟩, ⟨[100, 127, 255, 254]⟩, ⟨[100, 63, 0, 1]⟩, ⟨[100, 128, 0, 1]⟩,
    ⟨[127, 0, 0, 1]⟩, ⟨[0, 0, 0, 0]⟩, ⟨[169, 254, 3, 4]⟩, ⟨[8, 8, 8, 8]⟩,
    ⟨[255, 255, 255, 255]⟩, ⟨[224, 0, 0, 251]⟩]
  model := fun i => _root_.NodeReach.offered (v4 i.octets)

/-- Unique local addresses at both ends of `fc00::/7`, the neighbours outside
it, loopback, unspecified, link-local, multicast and a global address. -/
@[conformance_family]
def offeredV6 : Family V6Input Bool where
  inputs := [
    ⟨[0xfc00, 0, 0, 0, 0, 0, 0, 1]⟩, ⟨[0xfdff, 0xffff, 0, 0, 0, 0, 0, 1]⟩,
    ⟨[0xfbff, 0, 0, 0, 0, 0, 0, 1]⟩, ⟨[0xfe00, 0, 0, 0, 0, 0, 0, 1]⟩,
    ⟨[0, 0, 0, 0, 0, 0, 0, 1]⟩, ⟨[0, 0, 0, 0, 0, 0, 0, 0]⟩,
    ⟨[0xfe80, 0, 0, 0, 0x1, 0x2, 0x3, 0x4]⟩, ⟨[0xff02, 0, 0, 0, 0, 0, 0, 0xfb]⟩,
    ⟨[0x2001, 0xdb8, 0, 0, 0, 0, 0, 1]⟩]
  model := fun i => _root_.NodeReach.offered (.v6 i.segments)

structure NameInput where
  name : String
  deriving ToJson

/-- Loopback, unspecified and link-local hosts beside the private and public
addresses next to them. -/
@[conformance_family]
def otherDevicesV4 : Family V4Input Bool where
  inputs := [
    ⟨[127, 0, 0, 1]⟩, ⟨[127, 255, 255, 254]⟩, ⟨[126, 255, 255, 255]⟩, ⟨[128, 0, 0, 1]⟩,
    ⟨[0, 0, 0, 0]⟩, ⟨[0, 1, 2, 3]⟩, ⟨[1, 0, 0, 1]⟩,
    ⟨[169, 254, 3, 4]⟩, ⟨[169, 253, 0, 1]⟩, ⟨[169, 255, 0, 1]⟩,
    ⟨[192, 168, 99, 26]⟩, ⟨[100, 64, 0, 7]⟩, ⟨[8, 8, 8, 8]⟩]
  model := fun i => _root_.NodeReach.otherDevicesReach (.address (v4 i.octets))

/-- IPv6 loopback, unspecified and link-local at both ends of `fe80::/10`,
the neighbours outside it, a unique local and a global address. -/
@[conformance_family]
def otherDevicesV6 : Family V6Input Bool where
  inputs := [
    ⟨[0, 0, 0, 0, 0, 0, 0, 1]⟩, ⟨[0, 0, 0, 0, 0, 0, 0, 0]⟩, ⟨[0, 0, 0, 0, 0, 0, 0, 2]⟩,
    ⟨[0xfe80, 0, 0, 0, 1, 2, 3, 4]⟩, ⟨[0xfebf, 0xffff, 0, 0, 0, 0, 0, 1]⟩,
    ⟨[0xfe7f, 0, 0, 0, 0, 0, 0, 1]⟩, ⟨[0xfec0, 0, 0, 0, 0, 0, 0, 1]⟩,
    ⟨[0xfd12, 0x3456, 0, 0, 0, 0, 0, 1]⟩, ⟨[0x2001, 0xdb8, 0, 0, 0, 0, 0, 1]⟩]
  model := fun i => _root_.NodeReach.otherDevicesReach (.address (.v6 i.segments))

/-- `localhost` in any case and names under it, beside names that only
contain it. -/
@[conformance_family]
def otherDevicesName : Family NameInput Bool where
  inputs := [
    ⟨"localhost"⟩, ⟨"LocalHost"⟩, ⟨"node.localhost"⟩, ⟨"localhost.example"⟩,
    ⟨"mylocalhost"⟩, ⟨"amy.example"⟩, ⟨"workshop.tail1234.ts.net"⟩]
  model := fun i => _root_.NodeReach.otherDevicesReach (.name i.name)

end Conformance.NodeReach
