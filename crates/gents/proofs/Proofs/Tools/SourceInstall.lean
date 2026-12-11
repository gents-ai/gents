import Proofs.Pack.SourceBuild
import Proofs.Pack.Operations
import Proofs.Pack.PinMigration
import Proofs.Store.Identity.SourceWorkspaceAccess

/-!
# Installing a source workspace's build

An install publishes the artifact one build receipt records. This module owns
whether it may, in which order the publishing transaction reads what decides
it, which receipt it reads, which call repairs a refusal, which grants the
caller needs, and how the install composes with the owners it hands off to.

The publishing transaction learns what it needs in stages: the caller's
grant, the workspace, this Node's build receipt, the sealed archive, the
preview. `admission` takes what has been read so far and answers the next
read or the decision, so the order is decided here and a caller never orders
the reads or invents the answer of a read it did not make. Every stage is read
in the transaction that publishes; the interleaving with editors, builders, a
forger, a late writer and a second installer is `tla/SourceWorkspaceInstall.tla`.
-/

namespace SourceInstall

open SourceWorkspace (Kind)
open Identity.SourceWorkspaceAccess (OwnerRead attestedByNode)

/-- What reading the workspace's header and every file answered: it is gone,
it is of another kind than the caller needs (a migration names a workspace
that must be a lens), or it is there. -/
inductive WorkspaceRead where
  | notRead
  | deleted
  | otherKind
  | present
  deriving DecidableEq, Repr

/-- What selecting this Node's build receipt of the workspace answered
(`selectReceipt`). -/
inductive ReceiptRead where
  | notRead
  | absent
  | attestorUnknown
  | attestorForeign
  | unverified
  | stale
  | current
  deriving DecidableEq, Repr

/-- What reading the sealed archive answered. `archiveMissing`: the Node holds
no bytes whose hash is the receipt's archive digest. `artifactDiffers`: it
holds them, and the artifact the target's owner derives from them is not the
one the receipt names. -/
inductive ArtifactRead where
  | notRead
  | archiveMissing
  | artifactDiffers
  | matches
  deriving DecidableEq, Repr

/-- Whether the plan this install computed (the receipt, its archive and
artifact digests, and for a schema kind the schema effect and each bound
lens) is the one whose digest the caller's preview returned. -/
inductive PreviewRead where
  | notCompared
  | differs
  | matches
  deriving DecidableEq, Repr

/-- The next read the publishing transaction makes, or its decision. -/
inductive Step where
  | readWorkspace
  | readReceipt
  | readArtifact
  | comparePreview
  | admit
  | refuseGrant
  | refuseDeleted
  | refuseKindMismatch
  | refuseNoReceipt
  | refuseUnknownAttestor
  | refuseForeignAttestor
  | refuseUnverified
  | refuseStale
  | refuseArchiveMissing
  | refuseArtifactMismatch
  | refusePreviewMismatch
  deriving DecidableEq, Repr

/-- Whether the build a receipt records may be published, given what the
publishing transaction has read so far.

Decision: the stages are ordered so that a caller without the grant causes no
read and learns nothing about the workspace; a workspace of the wrong kind is
reported before its receipts are looked for; a build the caller can repair by
building again is reported before a preview it must repeat; and a stage is
read only when every stage before it passed, so a later stage's answer never
has to be invented. -/
def admission (grantHeld : Bool) (workspace : WorkspaceRead) (receipt : ReceiptRead)
    (artifact : ArtifactRead) (preview : PreviewRead) : Step :=
  if !grantHeld then .refuseGrant
  else match workspace with
    | .notRead => .readWorkspace
    | .deleted => .refuseDeleted
    | .otherKind => .refuseKindMismatch
    | .present =>
      match receipt with
      | .notRead => .readReceipt
      | .absent => .refuseNoReceipt
      | .attestorUnknown => .refuseUnknownAttestor
      | .attestorForeign => .refuseForeignAttestor
      | .unverified => .refuseUnverified
      | .stale => .refuseStale
      | .current =>
        match artifact with
        | .notRead => .readArtifact
        | .archiveMissing => .refuseArchiveMissing
        | .artifactDiffers => .refuseArtifactMismatch
        | .matches =>
          match preview with
          | .notCompared => .comparePreview
          | .differs => .refusePreviewMismatch
          | .matches => .admit

theorem admit_iff_every_stage_passed (grantHeld : Bool) (workspace : WorkspaceRead)
    (receipt : ReceiptRead) (artifact : ArtifactRead) (preview : PreviewRead) :
    admission grantHeld workspace receipt artifact preview = .admit ↔
      grantHeld = true ∧ workspace = .present ∧ receipt = .current ∧ artifact = .matches ∧
        preview = .matches := by
  cases grantHeld <;> cases workspace <;> cases receipt <;> cases artifact <;> cases preview <;>
    decide

/-- The reads a transaction makes. -/
inductive Read where
  | workspace
  | receipt
  | artifact
  | preview
  deriving DecidableEq, Repr

/-- What each read would answer if it were made. A read always answers: no
stage of a world is `notRead` or `notCompared`. -/
structure World where
  workspace : WorkspaceRead
  receipt : ReceiptRead
  artifact : ArtifactRead
  preview : PreviewRead
  deriving DecidableEq, Repr

def World.answers (world : World) : Bool :=
  world.workspace != .notRead && world.receipt != .notRead && world.artifact != .notRead &&
    world.preview != .notCompared

/-- What a transaction has read so far. -/
structure Observed where
  workspace : WorkspaceRead := .notRead
  receipt : ReceiptRead := .notRead
  artifact : ArtifactRead := .notRead
  preview : PreviewRead := .notCompared
  deriving DecidableEq, Repr

def Observed.step (grantHeld : Bool) (observed : Observed) : Step :=
  admission grantHeld observed.workspace observed.receipt observed.artifact observed.preview

/-- The transaction: it asks `admission`, makes the read it names and asks
again. It returns the reads it made, in order, and the decision. Four reads
exist, so four rounds reach a decision. -/
def driveFrom (grantHeld : Bool) (world : World) : Nat → Observed → List Read × Step
  | 0, observed => ([], observed.step grantHeld)
  | rounds + 1, observed =>
    match observed.step grantHeld with
    | .readWorkspace =>
      let (reads, decision) :=
        driveFrom grantHeld world rounds { observed with workspace := world.workspace }
      (.workspace :: reads, decision)
    | .readReceipt =>
      let (reads, decision) :=
        driveFrom grantHeld world rounds { observed with receipt := world.receipt }
      (.receipt :: reads, decision)
    | .readArtifact =>
      let (reads, decision) :=
        driveFrom grantHeld world rounds { observed with artifact := world.artifact }
      (.artifact :: reads, decision)
    | .comparePreview =>
      let (reads, decision) :=
        driveFrom grantHeld world rounds { observed with preview := world.preview }
      (.preview :: reads, decision)
    | decision => ([], decision)

def drive (grantHeld : Bool) (world : World) : List Read × Step :=
  driveFrom grantHeld world 4 {}

def Step.decided : Step → Bool
  | .readWorkspace => false
  | .readReceipt => false
  | .readArtifact => false
  | .comparePreview => false
  | _ => true

/-- A caller without the grant causes no read: nothing about the workspace,
its receipts or the Node's sealed bytes is touched on its behalf. -/
theorem a_caller_without_the_grant_reads_nothing (world : World) :
    drive false world = ([], .refuseGrant) := rfl

/-- The staged transaction decides what one that read everything would, so
stopping at the first refusal changes no decision. -/
theorem staged_reads_decide_as_the_whole_world (grantHeld : Bool) (world : World)
    (answers : world.answers = true) :
    (drive grantHeld world).2 =
      admission grantHeld world.workspace world.receipt world.artifact world.preview ∧
    (drive grantHeld world).2.decided = true := by
  obtain ⟨workspace, receipt, artifact, preview⟩ := world
  cases grantHeld <;> cases workspace <;> cases receipt <;> cases artifact <;> cases preview <;>
    first | exact absurd answers (by decide) | exact ⟨rfl, rfl⟩

/-- The reads are a prefix of workspace, receipt, artifact, preview. -/
theorem reads_follow_the_stages (grantHeld : Bool) (world : World)
    (answers : world.answers = true) :
    (drive grantHeld world).1 <+: [.workspace, .receipt, .artifact, .preview] := by
  obtain ⟨workspace, receipt, artifact, preview⟩ := world
  cases grantHeld <;> cases workspace <;> cases receipt <;> cases artifact <;> cases preview <;>
    first | exact absurd answers (by decide) | decide

/-- A stage is read only when every stage before it passed: no receipt is
looked for under a missing or wrongly-kinded workspace, no sealed bytes are
hashed for a receipt that is not this Node's verified, current one, and no
preview is compared for other bytes. -/
theorem a_stage_is_read_only_past_the_ones_before (grantHeld : Bool) (world : World)
    (answers : world.answers = true) :
    (.workspace ∈ (drive grantHeld world).1 → grantHeld = true) ∧
    (.receipt ∈ (drive grantHeld world).1 → world.workspace = .present) ∧
    (.artifact ∈ (drive grantHeld world).1 → world.receipt = .current) ∧
    (.preview ∈ (drive grantHeld world).1 → world.artifact = .matches) := by
  obtain ⟨workspace, receipt, artifact, preview⟩ := world
  cases grantHeld <;> cases workspace <;> cases receipt <;> cases artifact <;> cases preview <;>
    first | exact absurd answers (by decide) | decide

/-- A stage that was not read admits nothing. -/
theorem an_unread_stage_never_admits (grantHeld : Bool) (workspace : WorkspaceRead)
    (receipt : ReceiptRead) (artifact : ArtifactRead) (preview : PreviewRead)
    (unread : workspace = .notRead ∨ receipt = .notRead ∨ artifact = .notRead ∨
      preview = .notCompared) :
    admission grantHeld workspace receipt artifact preview ≠ .admit := by
  intro admitted
  obtain ⟨_, present, current, matched, previewed⟩ := (admit_iff_every_stage_passed ..).mp admitted
  rcases unread with unread | unread | unread | unread <;> simp_all

/-! ## Which receipt -/

/-- What a build receipt this Node wrote answers: its outcome, then whether
its source digest is the digest of the header and files this transaction
read. -/
def receiptRead (verified digestCurrent : Bool) : ReceiptRead :=
  if !verified then .unverified
  else if !digestCurrent then .stale
  else .current

def ReceiptRead.own : ReceiptRead → Bool
  | .unverified => true
  | .stale => true
  | .current => true
  | _ => false

/-- One step of the selection: the receipt selected so far, and the next
candidate in creation order.

Decision: only a receipt whose owner reads as this Node is ever selected, and
the newest such receipt is the one. A candidate this Node did not write, or
whose owner could not be read, never replaces one it did write, whatever
creation time it claims. With no receipt of its own the Node reports an owner
it could not read before one it read as another's, because reading again may
find its own. -/
def selectStep (selected : ReceiptRead) (owner : OwnerRead) (verified digestCurrent : Bool) :
    ReceiptRead :=
  if attestedByNode owner then receiptRead verified digestCurrent
  else if selected.own then selected
  else if owner = .unknown || selected = .attestorUnknown then .attestorUnknown
  else .attestorForeign

/-- One build receipt found for the workspace: the read of its owner, its
outcome, and whether its source digest is current. -/
structure Candidate where
  owner : OwnerRead
  verified : Bool
  digestCurrent : Bool
  deriving DecidableEq, Repr

/-- The receipt an install reads. `candidates` are the build receipts whose
`_workspaceID` is the workspace's document id, oldest first by the creation
time each records and then by document id.

External premise: a receipt's fields are whatever its creator wrote, its
creation time included, and no index over fields can be kept free of another
creator's rows; only the owner DefraDB registered at creation tells this
Node's receipts from the rest. So receipts carry no unique key, and the
selection is by owner. -/
def selectReceipt (candidates : List Candidate) : ReceiptRead :=
  candidates.foldl
    (fun selected candidate =>
      selectStep selected candidate.owner candidate.verified candidate.digestCurrent)
    .absent

private theorem own_selection_is_kept (later : List Candidate)
    (foreign : ∀ candidate ∈ later, candidate.owner ≠ .thisNode) :
    ∀ selected : ReceiptRead, selected.own = true →
      later.foldl
        (fun selected candidate =>
          selectStep selected candidate.owner candidate.verified candidate.digestCurrent)
        selected = selected := by
  induction later with
  | nil => intro _ _; rfl
  | cons candidate rest ih =>
    intro selected own
    have other : candidate.owner ≠ .thisNode := foreign candidate (by simp)
    have kept : selectStep selected candidate.owner candidate.verified candidate.digestCurrent =
        selected := by
      cases owner : candidate.owner <;> simp_all [selectStep, attestedByNode]
    rw [List.foldl_cons, kept]
    exact ih (fun next member => foreign next (by simp [member])) selected own

/-- The newest receipt this Node wrote is the one selected, whatever was
written before it and whatever other creators wrote after it: a forged or
replicated row never shadows the Node's own. -/
theorem the_nodes_newest_receipt_is_selected (earlier later : List Candidate) (own : Candidate)
    (attested : own.owner = .thisNode)
    (foreign : ∀ candidate ∈ later, candidate.owner ≠ .thisNode) :
    selectReceipt (earlier ++ own :: later) = receiptRead own.verified own.digestCurrent := by
  unfold selectReceipt
  rw [List.foldl_append, List.foldl_cons]
  have selected : ∀ before : ReceiptRead,
      selectStep before own.owner own.verified own.digestCurrent =
        receiptRead own.verified own.digestCurrent := by
    intro before
    simp [selectStep, attested, attestedByNode]
  rw [selected]
  apply own_selection_is_kept later foreign
  cases own.verified <;> cases own.digestCurrent <;> rfl

private theorem foreign_selection (candidates : List Candidate)
    (foreign : ∀ candidate ∈ candidates, candidate.owner ≠ .thisNode) :
    ∀ selected : ReceiptRead,
      selected = .absent ∨ selected = .attestorForeign ∨ selected = .attestorUnknown →
      candidates.foldl
        (fun selected candidate =>
          selectStep selected candidate.owner candidate.verified candidate.digestCurrent)
        selected =
      if selected = .attestorUnknown ∨ candidates.any (·.owner == .unknown) then .attestorUnknown
      else if candidates.isEmpty then selected
      else .attestorForeign := by
  induction candidates with
  | nil => intro selected _; by_cases unknown : selected = .attestorUnknown <;> simp [unknown]
  | cons candidate rest ih =>
    intro selected shape
    have other : candidate.owner ≠ .thisNode := foreign candidate (by simp)
    have rest_foreign : ∀ next ∈ rest, next.owner ≠ .thisNode :=
      fun next member => foreign next (by simp [member])
    rw [List.foldl_cons]
    cases owner : candidate.owner with
    | thisNode => exact absurd owner other
    | other =>
      rcases shape with shape | shape | shape <;> subst shape
      · rw [show selectStep .absent .other candidate.verified candidate.digestCurrent =
          .attestorForeign from rfl, ih rest_foreign _ (Or.inr (Or.inl rfl))]
        by_cases unknown : rest.any (·.owner == .unknown) = true <;>
          cases rest <;> simp_all
      · rw [show selectStep .attestorForeign .other candidate.verified candidate.digestCurrent =
          .attestorForeign from rfl, ih rest_foreign _ (Or.inr (Or.inl rfl))]
        by_cases unknown : rest.any (·.owner == .unknown) = true <;>
          cases rest <;> simp_all
      · rw [show selectStep .attestorUnknown .other candidate.verified candidate.digestCurrent =
          .attestorUnknown from rfl, ih rest_foreign _ (Or.inr (Or.inr rfl))]
        simp
    | unknown =>
      have step : selectStep selected .unknown candidate.verified candidate.digestCurrent =
          .attestorUnknown := by
        rcases shape with shape | shape | shape <;> subst shape <;> rfl
      rw [step, ih rest_foreign _ (Or.inr (Or.inr rfl))]
      simp [owner]

/-- With no receipt of its own the Node selects nothing: it reports no
receipt when there is none, an unread owner when some owner could not be
read, and another attestor otherwise. -/
theorem without_its_own_receipt_the_node_selects_none (candidates : List Candidate)
    (foreign : ∀ candidate ∈ candidates, candidate.owner ≠ .thisNode) :
    selectReceipt candidates =
      if candidates.any (·.owner == .unknown) then .attestorUnknown
      else if candidates.isEmpty then .absent
      else .attestorForeign := by
  simpa using foreign_selection candidates foreign .absent (Or.inl rfl)

/-- A receipt this Node did not write is never installed: with no receipt of
the Node's own, every selection refuses. -/
theorem a_receipt_the_node_did_not_write_never_admits (candidates : List Candidate)
    (foreign : ∀ candidate ∈ candidates, candidate.owner ≠ .thisNode) (grantHeld : Bool)
    (workspace : WorkspaceRead) (artifact : ArtifactRead) (preview : PreviewRead) :
    admission grantHeld workspace (selectReceipt candidates) artifact preview ≠ .admit := by
  intro admitted
  have current := ((admit_iff_every_stage_passed ..).mp admitted).2.2.1
  rw [without_its_own_receipt_the_node_selects_none candidates foreign] at current
  split_ifs at current

/-- An unverified or a stale build is never installed. -/
theorem only_a_verified_current_build_is_installed (earlier later : List Candidate)
    (own : Candidate) (attested : own.owner = .thisNode)
    (foreign : ∀ candidate ∈ later, candidate.owner ≠ .thisNode) (grantHeld : Bool)
    (workspace : WorkspaceRead) (artifact : ArtifactRead) (preview : PreviewRead)
    (admitted : admission grantHeld workspace (selectReceipt (earlier ++ own :: later)) artifact
      preview = .admit) :
    own.verified = true ∧ own.digestCurrent = true := by
  have current := ((admit_iff_every_stage_passed ..).mp admitted).2.2.1
  rw [the_nodes_newest_receipt_is_selected earlier later own attested foreign] at current
  cases verified : own.verified <;> cases isCurrent : own.digestCurrent <;>
    simp_all [receiptRead]

/-! ## Which bytes -/

/-- What the Node holds under the receipt's archive name: the hash of those
bytes, and the artifact digest the target's owner derives from them (the
plugin inside a pack archive, the lens id of a module with its arguments and
direction). They are different digests of different things. -/
structure Sealed where
  archive : String
  artifact : String
  deriving DecidableEq, Repr

/-- The artifact stage. Decision: the install hashes the bytes it is about to
hand over and compares the hash with the receipt's `archive_digest`, and only
then compares the artifact the target's owner derives with the receipt's
`artifact_digest`; a sealed object is trusted by its hash, never by its name
or its presence. -/
def artifactRead (namedArchive namedArtifact : String) (sealed : Option Sealed) : ArtifactRead :=
  match sealed with
  | none => .archiveMissing
  | some held =>
    if held.archive != namedArchive then .archiveMissing
    else if held.artifact != namedArtifact then .artifactDiffers
    else .matches

theorem the_artifact_matches_iff (namedArchive namedArtifact : String) (sealed : Option Sealed) :
    artifactRead namedArchive namedArtifact sealed = .matches ↔
      sealed = some ⟨namedArchive, namedArtifact⟩ := by
  cases sealed with
  | none => simp [artifactRead]
  | some held =>
    obtain ⟨archive, artifact⟩ := held
    by_cases sameArchive : archive = namedArchive <;>
      by_cases sameArtifact : artifact = namedArtifact <;>
      simp [artifactRead, sameArchive, sameArtifact]

/-- Comparing one digest is not enough: bytes with the receipt's artifact
digest inside another archive, and the receipt's archive with another
artifact digest, are both refused. -/
theorem neither_digest_stands_for_the_other (archive artifact other : String)
    (differs : other ≠ archive) (alsoDiffers : other ≠ artifact) :
    artifactRead archive artifact (some ⟨other, artifact⟩) = .archiveMissing ∧
      artifactRead archive artifact (some ⟨archive, other⟩) = .artifactDiffers := by
  simp [artifactRead, differs, alsoDiffers]

/-- What a plugin install presents to the pack owner: the receipt's archive
digest as the digest it expects, against the bytes it hands over. The install
always names a digest. -/
def presentedDigest (namedArchive handedArchive : String) : Pack.Operations.Digest :=
  if handedArchive == namedArchive then .matching else .differing

/-- The pack owner and this admission agree on the bytes, each by its own
rule: whatever this admission admits the pack owner admits for any actor, and
bytes this admission would refuse as not the receipt's archive the pack owner
refuses too, even for a User, who may otherwise commit without naming a
digest. -/
theorem the_pack_owner_admits_exactly_the_named_archive (actor : Pack.Operations.Actor)
    (commit : Bool) (namedArchive namedArtifact : String) (held : Sealed) :
    (artifactRead namedArchive namedArtifact (some held) = .matches →
      Pack.Operations.digestAdmission actor commit (presentedDigest namedArchive held.archive) =
        .admitted) ∧
    (Pack.Operations.digestAdmission actor commit (presentedDigest namedArchive held.archive) =
        .admitted → artifactRead namedArchive namedArtifact (some held) ≠ .archiveMissing) := by
  obtain ⟨archive, artifact⟩ := held
  by_cases same : archive = namedArchive <;>
    by_cases sameArtifact : artifact = namedArtifact <;>
    simp [artifactRead, presentedDigest, Pack.Operations.digestAdmission, same, sameArtifact]

/-! ## Pins -/

/-- What the publication does with one Tools document that names the plugin. -/
inductive PinOutcome where
  | untouched
  | moved
  | abort
  deriving DecidableEq, Repr

/-- The pin handoff of one Tools document, composed from the pack owner's
`PackPinMigration.publish`. `staged` is `PackPinMigration.stage` of what the
install prepared; `beforeMatches` is whether the Tools document and the
previous installation are, in the publishing transaction, what was prepared;
`acpPermits` is whether the signer may write the Tools document.

Decision: a pin that was not staged (unpinned, or pinned to another digest by
its owner) is left as it is. A staged pin moves with the publication or the
whole publication aborts: an install never publishes beside a pin it meant to
move and could not. -/
def pinHandoff (staged beforeMatches acpPermits : Bool) : PinOutcome :=
  if !staged then .untouched
  else if PackPinMigration.publish staged beforeMatches acpPermits then .moved
  else .abort

inductive Publication where
  | refused
  | aborted
  | published
  deriving DecidableEq, Repr

/-- What the install observed of one Tools document. `pin` is its pin when the
install prepared. -/
structure PinObservation where
  named : Bool
  replacing : Bool
  pin : PackPinMigration.Pin
  beforeMatches : Bool
  acpPermits : Bool
  deriving DecidableEq, Repr

def PinObservation.outcome (observation : PinObservation) : PinOutcome :=
  pinHandoff (PackPinMigration.stage observation.named observation.replacing observation.pin)
    observation.beforeMatches observation.acpPermits

/-- The one publishing transaction of a plugin install: the artifact and
every staged pin, or nothing. -/
def publication (decision : Step) (pins : List PinObservation) : Publication :=
  if decision != .admit then .refused
  else if pins.any (·.outcome == .abort) then .aborted
  else .published

theorem nothing_is_published_without_admission (decision : Step) (pins : List PinObservation)
    (published : publication decision pins = .published) : decision = .admit := by
  unfold publication at published
  split_ifs at published with refused
  simpa using refused

/-- A pin moves only inside an admitted publication, and only when it is the
exact digest being replaced, its Tools document is named and unchanged since
it was prepared, and the signer may write it. -/
theorem a_pin_moves_only_inside_an_admitted_publication (decision : Step)
    (pins : List PinObservation) (pin : PinObservation) (member : pin ∈ pins)
    (published : publication decision pins = .published) (moved : pin.outcome = .moved) :
    decision = .admit ∧ pin.named = true ∧ pin.replacing = true ∧ pin.pin = .previous ∧
      pin.beforeMatches = true ∧ pin.acpPermits = true := by
  refine ⟨nothing_is_published_without_admission decision pins published, ?_⟩
  obtain ⟨named, replacing, kind, beforeMatches, acpPermits⟩ := pin
  cases named <;> cases replacing <;> cases kind <;> cases beforeMatches <;> cases acpPermits <;>
    simp_all [PinObservation.outcome, pinHandoff, PackPinMigration.stage, PackPinMigration.publish]

/-- A pin its owner set to another digest is never moved, by any install. -/
theorem a_custom_pin_is_never_moved (named replacing beforeMatches acpPermits : Bool) :
    (PinObservation.mk named replacing .different beforeMatches acpPermits).outcome =
      .untouched := by
  cases named <;> cases replacing <;> rfl

/-- A Tools document edited between prepare and publication, or one the
signer may no longer write, aborts the whole publication: the artifact is not
published either. -/
theorem a_staged_pin_that_cannot_move_aborts_the_publication (pins : List PinObservation)
    (pin : PinObservation) (member : pin ∈ pins)
    (staged : PackPinMigration.stage pin.named pin.replacing pin.pin = true)
    (blocked : pin.beforeMatches = false ∨ pin.acpPermits = false) :
    publication .admit pins = .aborted := by
  have aborts : pin.outcome = .abort := by
    rcases blocked with blocked | blocked <;>
      simp [PinObservation.outcome, pinHandoff, staged, blocked, PackPinMigration.publish]
  have found : pins.any (·.outcome == .abort) = true :=
    List.any_eq_true.mpr ⟨pin, member, by simp [aborts]⟩
  simp [publication, found]

/-- A published install moved every pin it staged. -/
theorem a_published_install_moved_every_staged_pin (decision : Step)
    (pins : List PinObservation) (pin : PinObservation) (member : pin ∈ pins)
    (published : publication decision pins = .published)
    (staged : PackPinMigration.stage pin.named pin.replacing pin.pin = true) :
    pin.outcome = .moved := by
  unfold publication at published
  split_ifs at published with refused aborted
  have kept : pin.outcome ≠ .abort := fun aborts =>
    aborted (List.any_eq_true.mpr ⟨pin, member, by simp [aborts]⟩)
  unfold PinObservation.outcome pinHandoff at kept ⊢
  rw [staged] at kept ⊢
  split_ifs at kept ⊢ <;> simp_all

/-! ## What an attempt did -/

/-- The target's durable record of its installs: the attempt of every
publication, oldest first, appended by the publishing transaction itself. The
last is the attempt whose artifact is installed now. -/
structure Target where
  history : List String
  deriving DecidableEq, Repr

def Target.current (target : Target) : Option String := target.history.getLast?

def Target.publish (target : Target) (attempt : String) : Target :=
  ⟨target.history ++ [attempt]⟩

/-- Whether an attempt published, which the Node asks when it writes the
attempt's install receipt and when it completes an attempt found without one
after a crash or a lost acknowledgement.

Decision: the answer is read from the attempts the target records, never
from the attempt that is current. A later install replaces the current
attempt and leaves the earlier one published
(`the_current_attempt_forgets_a_replaced_one`). -/
def attemptPublished (target : Target) (attempt : String) : Bool :=
  target.history.contains attempt

theorem a_published_attempt_stays_published (target : Target) (attempt : String)
    (later : List String) :
    attemptPublished (later.foldl Target.publish (target.publish attempt)) attempt = true := by
  have grows : ∀ (later : List String) (target : Target), attempt ∈ target.history →
      attempt ∈ (later.foldl Target.publish target).history := by
    intro later
    induction later with
    | nil => exact fun _ member => member
    | cons next rest step =>
      exact fun target member => step (target.publish next) (List.mem_append_left _ member)
  simpa [attemptPublished] using grows later (target.publish attempt) (by simp [Target.publish])

theorem an_attempt_that_never_published_is_not_reported (target : Target) (attempt : String)
    (later : List String) (fresh : attempt ∉ target.history) (others : attempt ∉ later) :
    attemptPublished (later.foldl Target.publish target) attempt = false := by
  induction later generalizing target with
  | nil => simpa [attemptPublished] using fresh
  | cons next rest step =>
    have distinct : attempt ≠ next := fun same => others (same ▸ List.mem_cons_self _ _)
    exact step (target.publish next) (by simp [Target.publish, fresh, distinct])
      (fun member => others (List.mem_cons_of_mem _ member))

/-- Read from the current attempt, an install that a second install replaced
is reported as never having happened. -/
theorem the_current_attempt_forgets_a_replaced_one (target : Target) (first second : String)
    (differs : first ≠ second) :
    ((target.publish first).publish second).current ≠ some first ∧
    attemptPublished ((target.publish first).publish second) first = true := by
  simp [Target.publish, Target.current, attemptPublished, Ne.symm differs]

/-! ## Lenses a plan binds -/

/-- One lens a plan binds: the lens workspace and the lens id (`cid`) the
plan pins, which a view takes from its `spec` and a migration from its
preview. -/
structure LensRef where
  source : String
  cid : String
  deriving DecidableEq, Repr

/-- What an install publishes. -/
inductive Plan where
  | plugin
  | page
  | view (lens : Option LensRef)
  | migration (lenses : List LensRef)
  deriving DecidableEq, Repr

/-- The lenses a plan needs and the use each must have been built for.
Decision: the requirement is read from the frozen plan, never supplied beside
it, so a plan that names a lens cannot be installed with that lens left out. -/
def Plan.required : Plan → List (LensRef × Pack.LensBuild.Use)
  | .plugin => []
  | .page => []
  | .view lens => lens.toList.map (·, .view)
  | .migration lenses => lenses.map (·, .migration)

/-- What the publishing transaction observed of one lens workspace: its own
staged admission (as a workspace that must be a lens), the lens id of the
receipt it admitted, and the use its `spec` names, which its build verified. -/
structure LensObserved where
  source : String
  admission : Step
  cid : String
  use : Pack.LensBuild.Use
  deriving DecidableEq, Repr

def lensAdmitted (observed : List LensObserved) (required : LensRef × Pack.LensBuild.Use) : Bool :=
  observed.any fun lens =>
    lens.source == required.1.source && lens.admission == .admit && lens.cid == required.1.cid &&
      lens.use == required.2

/-- Every lens the plan binds is admitted, is the build the plan pins, and
was built for the plan's use. -/
def lensesAdmitted (plan : Plan) (observed : List LensObserved) : Bool :=
  plan.required.all (lensAdmitted observed)

/-- A workspace install that binds lenses: its own admission and every lens
of its plan. -/
def admittedWith (own : Step) (plan : Plan) (observed : List LensObserved) : Bool :=
  own == .admit && lensesAdmitted plan observed

theorem a_dependant_installs_only_over_its_admitted_lenses (own : Step) (plan : Plan)
    (observed : List LensObserved) (admitted : admittedWith own plan observed = true) :
    own = .admit ∧ ∀ required ∈ plan.required, ∃ lens ∈ observed,
      lens.source = required.1.source ∧ lens.admission = .admit ∧ lens.cid = required.1.cid ∧
        lens.use = required.2 := by
  simp only [admittedWith, lensesAdmitted, Bool.and_eq_true, beq_iff_eq, List.all_eq_true] at admitted
  refine ⟨admitted.1, fun required member => ?_⟩
  have found := admitted.2 required member
  simp only [lensAdmitted, List.any_eq_true, Bool.and_eq_true, beq_iff_eq] at found
  obtain ⟨lens, isObserved, ⟨⟨sameSource, isAdmitted⟩, sameCid⟩, sameUse⟩ := found
  exact ⟨lens, isObserved, sameSource, isAdmitted, sameCid, sameUse⟩

/-- A plan that binds a lens is never admitted over no observed lens. -/
theorem a_bound_lens_cannot_be_left_out (plan : Plan) (bound : plan.required ≠ []) :
    lensesAdmitted plan [] = false := by
  cases required : plan.required with
  | nil => exact absurd required bound
  | cons first rest => simp [lensesAdmitted, required, lensAdmitted]

theorem only_a_schema_plan_binds_a_lens :
    Plan.plugin.required = [] ∧ Plan.page.required = [] ∧ (Plan.view none).required = [] := by
  decide

/-- A lens verified for a view is never bound by a migration, and another
build of the lens than the one pinned is never bound, though both are
admitted lens builds of the named workspace. -/
theorem the_pinned_build_and_use_are_bound (source cid other : String) (differs : other ≠ cid) :
    lensesAdmitted (.migration [⟨source, cid⟩]) [⟨source, .admit, cid, .view⟩] = false ∧
    lensesAdmitted (.view (some ⟨source, cid⟩)) [⟨source, .admit, other, .view⟩] = false ∧
    lensesAdmitted (.view (some ⟨source, cid⟩)) [⟨source, .admit, cid, .view⟩] = true := by
  simp [lensesAdmitted, Plan.required, lensAdmitted, differs]

/-! ## Refusals, grants and chaining -/

/-- The call a refusal names. -/
inductive Fix where
  | none
  | grant
  | build
  | preview
  | nameAnotherWorkspace
  | retry
  deriving DecidableEq, Repr

/-- Decision: a receipt that is missing, another attestor's, unverified or
stale, and sealed bytes that are gone or are not what the receipt names, are
repaired by building here, because a build is attested where it ran. An owner
that could not be read is repaired by installing again: building would add a
receipt and leave the read as it is. A preview that no longer matches is
repaired by previewing again; a missing grant by the Agent's Tools; a wrong
kind by naming a workspace of the right kind. Nothing repairs a deleted
workspace, and a step that is a read names no call. -/
def refusalFix : Step → Fix
  | .refuseGrant => .grant
  | .refuseKindMismatch => .nameAnotherWorkspace
  | .refuseNoReceipt => .build
  | .refuseUnknownAttestor => .retry
  | .refuseForeignAttestor => .build
  | .refuseUnverified => .build
  | .refuseStale => .build
  | .refuseArchiveMissing => .build
  | .refuseArtifactMismatch => .build
  | .refusePreviewMismatch => .preview
  | _ => .none

theorem only_a_deleted_workspace_has_no_fix (step : Step) (decided : step.decided = true) :
    refusalFix step = .none ↔ step = .admit ∨ step = .refuseDeleted := by
  cases step <;> simp_all [Step.decided, refusalFix]

/-- An owner that could not be read is the one refusal a second attempt may
clear without any other call. -/
theorem only_an_unread_owner_is_retried (step : Step) :
    refusalFix step = .retry ↔ step = .refuseUnknownAttestor := by
  cases step <;> decide

inductive Grant where
  | toolsCategory
  | packAuthority
  | packInstall
  | schemaTool
  deriving DecidableEq, Repr

/-- The grants a build needs: the `tools` category for any `source` call, and
pack authority only when a host program runs. -/
def buildGrants (target : Pack.SourceBuild.Target) : List Grant :=
  if Pack.SourceBuild.packAuthorityRequired target then [.toolsCategory, .packAuthority]
  else [.toolsCategory]

/-- The grants publishing a kind needs. A lens is published only by the
migration or view that names it, through the schema tool. -/
def installGrants : Kind → List Grant
  | .plugin => [.toolsCategory, .packInstall]
  | .page => [.toolsCategory]
  | .lens => [.toolsCategory, .schemaTool]
  | .view => [.toolsCategory, .schemaTool]

def holdsAll (grants : List Grant) (toolsCategory packAuthority packInstall schemaTool : Bool) :
    Bool :=
  grants.all fun grant =>
    match grant with
    | .toolsCategory => toolsCategory
    | .packAuthority => packAuthority
    | .packInstall => packInstall
    | .schemaTool => schemaTool

theorem no_host_compiler_runs_without_pack_authority (target : Pack.SourceBuild.Target)
    (toolsCategory packInstall schemaTool : Bool)
    (host : Pack.SourceBuild.hostCompiler target = true) :
    holdsAll (buildGrants target) toolsCategory false packInstall schemaTool = false := by
  cases target <;> cases toolsCategory <;> simp_all [Pack.SourceBuild.hostCompiler] <;> rfl

theorem a_build_without_a_host_compiler_needs_only_the_tools_category
    (target : Pack.SourceBuild.Target) (packAuthority packInstall schemaTool : Bool)
    (noHost : Pack.SourceBuild.hostCompiler target = false) :
    holdsAll (buildGrants target) true packAuthority packInstall schemaTool = true := by
  cases target <;> simp_all [Pack.SourceBuild.hostCompiler] <;> rfl

theorem a_schema_kind_needs_the_schema_tool (toolsCategory packAuthority packInstall : Bool) :
    holdsAll (installGrants .lens) toolsCategory packAuthority packInstall false = false ∧
      holdsAll (installGrants .view) toolsCategory packAuthority packInstall false = false := by
  cases toolsCategory <;> exact ⟨rfl, rfl⟩

/-- What `source build` with `install: true` does once the build is verified. -/
inductive Chain where
  | installNow
  | returnPreview
  | nothing
  deriving DecidableEq, Repr

/-- Decision: a plugin or a page installs in the building call, whose result
is its own preview. A view changes the schema, which applies only against a
preview the caller has seen, so the call returns that preview's next call. A
lens is never installed alone. -/
def chain : Kind → Chain
  | .plugin => .installNow
  | .page => .installNow
  | .view => .returnPreview
  | .lens => .nothing

theorem a_chained_build_never_changes_the_schema_unseen (kind : Kind)
    (schema : Grant.schemaTool ∈ installGrants kind) : chain kind ≠ .installNow := by
  cases kind <;> simp_all [installGrants, chain]

end SourceInstall
