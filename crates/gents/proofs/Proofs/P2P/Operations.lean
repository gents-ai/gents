/-! The enrolled-peer listings every client shows. The enrollment authority's
projection names the peers and the transport's live state says what each is
doing now; one handler derives the answers for the CLI and an Agent's `p2p`
tool alike. -/

namespace PeerOperations

/-- A pairing replicates when its member was admitted and reached (its route
receipt is recorded, `PeerAdmission.recordsReceipt`) and the transport holds a
replicator toward it that carries a collection. -/
def pairingReplicating (admitted carriesCollections : Bool) : Bool :=
  admitted && carriesCollections

theorem an_unadmitted_pairing_never_replicates (carriesCollections : Bool) :
    pairingReplicating false carriesCollections = false := rfl

theorem an_admitted_pairing_replicates_what_it_carries (carriesCollections : Bool) :
    pairingReplicating true carriesCollections = carriesCollections := rfl

end PeerOperations
