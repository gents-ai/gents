/-! The account's devices are the list the deployment's finalized state holds:
only the account key changes it, through an administrative request. The list
a shared home stores is the address book and the devices its node admits
before the state lists them. A pairing stores the new device first, has the
running node admit it, and then has the state list it. Every start configures
the node with the stored list. The interleaving with a stop of the process is
`tla/DeviceListSync.tla`. -/

namespace DeviceList

/-- How the running node answered a new device list. -/
inductive SetOutcome where
  | taken
  /-- The node did not answer in time, or the call was dropped: it may hold
  the list or not. -/
  | elapsed
  /-- The node will not take this list. -/
  | refused
  /-- The node is not running. -/
  | stopped
  deriving DecidableEq, Repr

inductive Next where
  | settled
  /-- Hand the node the stored list again, after a delay. -/
  | again
  /-- Take the change back out of the stored list. -/
  | withdraw
  deriving DecidableEq, Repr

/-- Decision: what follows an answer. A change the running node did not take
is taken back while the process that made it still runs; a process that ends
first leaves it stored, and the next start configures the node with it.
External premise: a node that refuses a list keeps the one it held, and a node
handed the list it already holds takes it again, so asking twice is harmless. -/
def afterSet : SetOutcome → Next
  | .taken => .settled
  | .elapsed => .again
  | .refused => .withdraw
  | .stopped => .withdraw

theorem only_an_unanswered_set_is_asked_again (outcome : SetOutcome) :
    afterSet outcome = .again ↔ outcome = .elapsed := by
  cases outcome <;> simp [afterSet]

theorem a_list_the_node_took_is_never_withdrawn (outcome : SetOutcome) :
    afterSet outcome = .settled ↔ outcome = .taken := by
  cases outcome <;> simp [afterSet]

def retryBaseMs : Nat := 250
def retryCeilingMs : Nat := 30000

/-- Decision: the delay before the `attempt`-th repeat doubles from a quarter
of a second and stops growing at thirty seconds. -/
def retryDelayMs (attempt : Nat) : Nat :=
  min (retryBaseMs * 2 ^ attempt) retryCeilingMs

theorem the_delay_never_exceeds_its_ceiling (attempt : Nat) :
    retryDelayMs attempt ≤ retryCeilingMs := Nat.min_le_right _ _

theorem the_first_repeat_waits_the_base : retryDelayMs 0 = retryBaseMs := by decide

/-- What the deployment's state holds of a device's transport key. -/
inductive StateRecord where
  | listed
  | removed
  /-- No record: the account key never listed the key, or the home's node
  has not read the state yet. -/
  | none
  deriving DecidableEq, Repr

/-- Decision: whether a device the home stores counts as one of its devices.
The state decides for every key it holds a record of; a stored device the
state has no record of is admitted ahead of its listing and counts.
External premise: vera.rs admits a device its state lists whatever its host
names, and refuses a removed one although its host names it. -/
def counts : StateRecord → Bool
  | .listed => true
  | .removed => false
  | .none => true

theorem a_removed_device_never_counts : counts .removed = false := rfl

/-- How the account-approved request that lists or removes a device ended. -/
inductive AdministerOutcome where
  /-- Its receipt shows it applied, or it was refused after an earlier send
  of the same request applied. -/
  | applied
  /-- No verified receipt came: it may have applied or not. -/
  | unanswered
  /-- The deployment refused it and the state does not show its change. -/
  | refused
  /-- The node is not running: it may have applied or not. -/
  | stopped
  deriving DecidableEq, Repr

inductive AdministerNext where
  | settled
  /-- Send the same signed request again, after a delay. -/
  | resend
  /-- Take the device back out of the stored list. -/
  | withdraw
  /-- Keep the stored list as it is and report the failure: the next start
  admits the device, and the state may list it. -/
  | leave
  deriving DecidableEq, Repr

/-- Decision: what follows an administrative request's outcome. A request
that may have applied is sent again until it expires, never replaced by a
new one, so it applies at most once. The pairing stores its signed Add
before sending, and reconciliation resends that exact request to obtain a
finalized answer before treating an absent key as safe to withdraw; a receipt
that remains unconfirmed leaves the address and the request stored.
External premise: vera.rs applies a signed request once, refuses it after
it expires, and answers a resend of an applied device change as applied. -/
def afterAdminister : AdministerOutcome → (expired : Bool) → AdministerNext
  | .applied, _ => .settled
  | .unanswered, false => .resend
  | .unanswered, true => .leave
  | .refused, _ => .withdraw
  | .stopped, _ => .leave

theorem only_a_refused_request_withdraws (outcome : AdministerOutcome) (expired : Bool) :
    afterAdminister outcome expired = .withdraw ↔ outcome = .refused := by
  cases outcome <;> cases expired <;> simp [afterAdminister]

theorem an_expired_request_is_never_sent_again (outcome : AdministerOutcome) :
    afterAdminister outcome true ≠ .resend := by
  cases outcome <;> simp [afterAdminister]

/-- What the home stores, under its Node, of a device it pairs again. -/
inductive Earlier where
  /-- No entry of the device's Node. -/
  | none
  /-- An entry under the key the device is paired with now. -/
  | sameKey
  /-- An entry under another key, which an earlier pairing gave it. -/
  | otherKey
  deriving DecidableEq, Repr

/-- Decision: once the state lists a device paired again under a new key,
the account removes the key the device was listed under before, and the
home keeps that key with the device's entry. The earlier key is removed only
after the new one is listed, so a pairing that fails midway never leaves the
device without a listed key; a key nobody holds any longer would otherwise
count among the devices that approve a switch. -/
def removesEarlier : Earlier → (listed : Bool) → Bool
  | .otherKey, true => true
  | _, _ => false

theorem an_earlier_key_goes_only_once_the_new_one_is_listed (earlier : Earlier) :
    removesEarlier earlier false = false := by
  cases earlier <;> rfl

/-- Decision: a device-channel refresh can replace only the sender's own
enrolled peer's ticket, while the state still lists its signing key, and
only at a strictly newer signed time. The time is kept with the ticket in
the same durable write.
External premise: the channel verifies the letter's signature, freshness,
home and recipient, and identifies the peer that opened its connection. -/
def acceptsPeerAddress (listed bound : Bool) (written : Nat) (previous : Option Nat) : Bool :=
  listed && bound && (previous.map (fun old => decide (old < written)) |>.getD true)

theorem an_unlisted_device_cannot_refresh (bound : Bool) (written : Nat)
    (previous : Option Nat) : acceptsPeerAddress false bound written previous = false := rfl

theorem a_refresh_cannot_change_the_enrolled_peer (listed : Bool) (written : Nat)
    (previous : Option Nat) : acceptsPeerAddress listed false written previous = false := by
  cases listed <;> rfl

theorem an_old_refresh_cannot_replace_a_new_one (listed bound : Bool) (written previous : Nat)
    (old : written ≤ previous) : acceptsPeerAddress listed bound written (some previous) = false := by
  simp [acceptsPeerAddress, Nat.not_lt.mpr old]

/-- Decision: a device answers another's address refresh with the addresses
it holds of the home's other devices, each with the time its device wrote
it, and the asking device keeps such a relayed address only for a device the
home's state lists, of the same transport peer it holds the device at, and
written later than the address it holds. So two devices that both moved find
each other through a device both reach, a stale address relayed late never
replaces a newer one, and a key the state does not list is never stored.
External premise: a relayed address keeps the time its own device signed into
its refresh, and a device the state lists relays only what it holds. -/
def acceptsRelayedAddress (listed samePeer newer : Bool) : Bool :=
  listed && samePeer && newer

theorem an_unlisted_key_is_never_stored (samePeer newer : Bool) :
    acceptsRelayedAddress false samePeer newer = false := rfl

theorem a_stale_relayed_address_never_replaces_a_newer_one (listed samePeer : Bool) :
    acceptsRelayedAddress listed samePeer false = false := by
  cases listed <;> cases samePeer <;> rfl

theorem a_relay_cannot_change_the_peer (listed newer : Bool) :
    acceptsRelayedAddress listed false newer = false := by
  cases listed <;> rfl

/-- The maximum number of distinct devices a shared home admits.
External premise: vera.rs certifies a device-approved term change from any two
distinct listed devices (`TERM_DEVICE_APPROVALS = 2`). With at most three
listed devices, any two 2-device quorums share at least one device, so the
one-change-per-term rule prevents two disjoint pairs from certifying competing
holders for the same term (`tla/DeviceTakeoverRace.tla`). -/
def maxSharedDevices : Nat := 3

/-- Decision (owner): whether pairing may admit a device when the shared home
currently lists `currentCount` distinct devices and `alreadyListed` indicates
whether this device's Node is already listed (re-pairing replaces its entry
without growing membership). -/
def canAdmitDevice (currentCount : Nat) (alreadyListed : Bool) : Bool :=
  alreadyListed || decide (currentCount < maxSharedDevices)

theorem re_pairing_a_listed_device_is_always_admitted (currentCount : Nat) :
    canAdmitDevice currentCount true = true := rfl

theorem a_fourth_distinct_device_is_refused :
    canAdmitDevice maxSharedDevices false = false := rfl

theorem any_new_device_keeps_membership_within_intersecting_quorum (currentCount : Nat)
    (h : canAdmitDevice currentCount false = true) :
    currentCount + 1 ≤ maxSharedDevices := by
  simp [canAdmitDevice, maxSharedDevices] at h ⊢
  omega

/-- Decision: an interrupted pairing of a previously unlisted candidate is
withdrawn only until its voter enrollment is certified. Certification requires
its initialized backup to have answered the device channel, so an unseen
confirmation does not withdraw a completed enrollment. The finalized roster
supplies voter certification and the removal sequence together. Even if that
roster lags, enrollment consumes its sequence before a stale removal can apply.
The decision is applied only to keys owned by the interrupted pairing. -/
def withdrawInterruptedPairing (voterCertified : Bool) : Bool :=
  !voterCertified

theorem a_certified_pairing_survives_a_lost_confirmation :
    withdrawInterruptedPairing true = false := rfl

/-- Once enrollment finalizes, every snapshot either shows the voter or
names a sequence that the deployment no longer accepts. -/
theorem a_lagging_roster_cannot_withdraw_an_enrolled_device
    (observed current : Nat) (voter : Bool)
    (snapshot : voter = true ∨ observed < current) :
    ¬ (withdrawInterruptedPairing voter = true ∧ observed = current) := by
  rintro ⟨withdraw, rfl⟩
  rcases snapshot with rfl | stale
  · simp [withdrawInterruptedPairing] at withdraw
  · exact Nat.lt_irrefl _ stale

/-- What the pairing's journal says of its ACP grant. -/
inductive PairingGrant where
  /-- The pairing never reached its grant. -/
  | absent
  /-- The grant was journaled, and nothing says whether it was written or
  whose relations the candidate holds. -/
  | attempted
  /-- The candidate held every relation before the pairing granted any. -/
  | held
  /-- The candidate held no relation before the pairing, and the pairing's
  grant was written. -/
  | granted
  deriving DecidableEq, Repr

inductive GrantCleanup where
  | finish
  | revoke
  /-- Keep the journal until the account removes the device. -/
  | retain
  deriving DecidableEq, Repr

/-- Decision: once its Vera key is gone, an interrupted pairing revokes only
the grant its journal shows it wrote, leaves relations that predate it, and
keeps the journal of a grant of unknown ownership. The pairing journals the
attempt before it grants and the ownership once the grant returned.
External premises: DefraDB answers whether a relation is held only once the
relation has no unsettled write. Relations are keyed by document, relation and
actor, so an account that grants a relation the pairing already granted adds
nothing the store can tell apart; only an operation recorded with the relation
could attribute it, which the pinned provider does not offer. -/
def settleInterruptedGrant : PairingGrant → GrantCleanup
  | .absent => .finish
  | .held => .finish
  | .granted => .revoke
  | .attempted => .retain

theorem only_a_grant_the_pairing_wrote_is_revoked (grant : PairingGrant) :
    settleInterruptedGrant grant = .revoke ↔ grant = .granted := by
  cases grant <;> simp [settleInterruptedGrant]

theorem only_an_ambiguous_grant_blocks_the_next_pairing (grant : PairingGrant) :
    settleInterruptedGrant grant = .retain ↔ grant = .attempted := by
  cases grant <;> simp [settleInterruptedGrant]

end DeviceList
