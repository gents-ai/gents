import Proofs.Pack.SourceBuild
import Proofs.Tools.SourceInstall
import Proofs.Conformance.PackPinMigration
import Proofs.Conformance.Functions.Store
import Proofs.Conformance.Functions.Pack
import Proofs.Conformance.Functions.Tools

/-! The hand-chosen families of the plugin slice: what a run's cases and
checks add up to, which receipt an install reads, which bytes it publishes,
and what the publication does with the pins. -/

namespace Conformance.SourceBuild

open Lean Pack.SourceBuild

deriving instance ToJson for Check

structure CasesInput where
  outcomes : List CaseOutcome
  singleCaseOnly : Bool
  deriving ToJson

def summaryCases : List CasesInput :=
  [ ⟨[], false⟩, ⟨[], true⟩, ⟨[.passed], false⟩, ⟨[.passed], true⟩
  , ⟨[.passed, .passed, .passed], false⟩, ⟨[.passed, .passed, .passed], true⟩
  , ⟨[.failed], false⟩, ⟨[.errored], false⟩, ⟨[.timedOut], false⟩
  , ⟨[.passed, .failed, .passed], false⟩, ⟨[.passed, .errored], false⟩
  , ⟨[.passed, .timedOut], false⟩, ⟨[.failed], true⟩, ⟨[.passed, .timedOut], true⟩ ]

/-- `Pack.SourceBuild.caseSummary`: the outcomes of the cases that ran, as the
runner reports them, and whether the run was restricted to one case. -/
@[conformance_family]
def caseSummary : Family CasesInput CaseSummary where
  inputs := summaryCases
  model := fun input => Pack.SourceBuild.caseSummary input.outcomes input.singleCaseOnly

theorem summary_cases :
    summaryCases.map caseSummary.model =
    [.none, .restricted, .allPassed, .restricted, .allPassed, .restricted,
     .someFailed, .someFailed, .someFailed, .someFailed, .someFailed, .someFailed,
     .someFailed, .someFailed] := by decide

structure ChecksInput where
  checks : List Check
  deriving ToJson

def checksCases : List ChecksInput :=
  [ ⟨[]⟩, ⟨[⟨false, true⟩]⟩, ⟨[⟨false, false⟩]⟩, ⟨[⟨true, false⟩]⟩, ⟨[⟨true, true⟩]⟩
  , ⟨[⟨false, true⟩, ⟨true, false⟩]⟩, ⟨[⟨false, true⟩, ⟨false, false⟩]⟩
  , ⟨[⟨true, false⟩, ⟨false, false⟩, ⟨false, true⟩]⟩ ]

/-- `Pack.SourceBuild.checksOk` over a receipt's check rows: an advisory row
decides nothing and one failed required row fails the build. -/
@[conformance_family]
def checksOk : Family ChecksInput Bool where
  inputs := checksCases
  model := fun input => Pack.SourceBuild.checksOk input.checks

theorem checks_cases :
    checksCases.map checksOk.model = [true, true, false, true, true, true, false, false] := by
  decide

end Conformance.SourceBuild

namespace Conformance.SourceInstall

open Lean _root_.SourceInstall Identity.SourceWorkspaceAccess

deriving instance ToJson for Candidate, Sealed, PinObservation, Publication

structure SelectInput where
  name : String
  candidates : List Candidate
  deriving ToJson

def selectCases : List SelectInput :=
  [ ⟨"no_receipt", []⟩
  , ⟨"own_current", [⟨.thisNode, true, true⟩]⟩
  , ⟨"own_stale", [⟨.thisNode, true, false⟩]⟩
  , ⟨"own_unverified", [⟨.thisNode, false, true⟩]⟩
  , ⟨"only_another_attestor", [⟨.other, true, true⟩]⟩
  , ⟨"only_an_unread_owner", [⟨.unknown, true, true⟩]⟩
  , ⟨"another_attestor_claims_newer", [⟨.thisNode, true, true⟩, ⟨.other, true, true⟩]⟩
  , ⟨"another_attestor_then_own", [⟨.other, true, true⟩, ⟨.thisNode, true, true⟩]⟩
  , ⟨"unread_owner_claims_newer", [⟨.thisNode, true, true⟩, ⟨.unknown, true, true⟩]⟩
  , ⟨"unread_then_another", [⟨.unknown, true, true⟩, ⟨.other, true, true⟩]⟩
  , ⟨"another_then_unread", [⟨.other, true, true⟩, ⟨.unknown, true, true⟩]⟩
  , ⟨"own_newest_is_unverified", [⟨.thisNode, true, true⟩, ⟨.thisNode, false, true⟩]⟩
  , ⟨"own_newest_is_current", [⟨.thisNode, false, true⟩, ⟨.thisNode, true, true⟩]⟩
  , ⟨"own_stale_between_forgeries",
      [⟨.other, true, true⟩, ⟨.thisNode, true, false⟩, ⟨.other, true, true⟩]⟩ ]

/-- `SourceInstall.selectReceipt` over the build receipts found for one
workspace, oldest first, each with the read of its owner: the Node's newest
own receipt is read, and a row another creator wrote never stands in its
place, whatever time it claims. -/
@[conformance_family]
def selectReceipt : Family SelectInput ReceiptRead where
  inputs := selectCases
  model := fun input => _root_.SourceInstall.selectReceipt input.candidates

theorem select_cases :
    selectCases.map selectReceipt.model =
    [.absent, .current, .stale, .unverified, .attestorForeign, .attestorUnknown, .current,
     .current, .current, .attestorUnknown, .attestorUnknown, .unverified, .current, .stale] := by
  decide

structure ArtifactInput where
  name : String
  namedArchive : String
  namedArtifact : String
  sealed : Option Sealed
  deriving ToJson

def archiveA : String := "sha256:8f8cac92726d3995070e1b30735305e64cfa914631534d3f9c902efbc88252d7"
def archiveB : String := "sha256:d0cc99daa50e475e94d10d23669481467a40642292445ab51c94cfc920105f22"
def artifactA : String := "sha256:13051e349c6f87a0f83427b2d742806fc8e01699c7429ce5b94acd0cece66dbc"
def artifactB : String := "sha256:6462d191923d0d849234de241cf341d949f88488593f29e3601b94bd645b7dee"

def artifactCases : List ArtifactInput :=
  [ ⟨"nothing_sealed", archiveA, artifactA, none⟩
  , ⟨"the_named_bytes", archiveA, artifactA, some ⟨archiveA, artifactA⟩⟩
  , ⟨"another_archive_of_the_same_artifact", archiveA, artifactA, some ⟨archiveB, artifactA⟩⟩
  , ⟨"the_archive_with_another_artifact", archiveA, artifactA, some ⟨archiveA, artifactB⟩⟩
  , ⟨"both_differ", archiveA, artifactA, some ⟨archiveB, artifactB⟩⟩
  , ⟨"the_two_digests_swapped", archiveA, artifactA, some ⟨artifactA, archiveA⟩⟩ ]

/-- `SourceInstall.artifactRead`: the hash of the bytes the Node holds and
the artifact digest derived from them, against the two the receipt names. -/
@[conformance_family]
def artifactRead : Family ArtifactInput ArtifactRead where
  inputs := artifactCases
  model := fun input =>
    _root_.SourceInstall.artifactRead input.namedArchive input.namedArtifact input.sealed

theorem artifact_cases :
    artifactCases.map artifactRead.model =
    [.archiveMissing, .matches, .archiveMissing, .artifactDiffers, .archiveMissing,
     .archiveMissing] := by decide

structure PublicationInput where
  name : String
  decision : Step
  pins : List PinObservation
  deriving ToJson

def publicationCases : List PublicationInput :=
  [ ⟨"admitted_without_tools", .admit, []⟩
  , ⟨"refused", .refuseStale, [⟨true, true, .previous, true, true⟩]⟩
  , ⟨"moves_its_pin", .admit, [⟨true, true, .previous, true, true⟩]⟩
  , ⟨"leaves_a_custom_pin", .admit, [⟨true, true, .different, true, true⟩]⟩
  , ⟨"leaves_an_unpinned_tool", .admit, [⟨true, true, .unpinned, true, true⟩]⟩
  , ⟨"leaves_an_unnamed_tool", .admit, [⟨false, true, .previous, true, true⟩]⟩
  , ⟨"pin_changed_since_it_was_prepared", .admit, [⟨true, true, .previous, false, true⟩]⟩
  , ⟨"signer_may_not_write_the_tools", .admit, [⟨true, true, .previous, true, false⟩]⟩
  , ⟨"one_of_two_cannot_move", .admit,
      [⟨true, true, .previous, true, true⟩, ⟨true, true, .previous, false, true⟩]⟩
  , ⟨"a_custom_pin_beside_a_moved_one", .admit,
      [⟨true, true, .previous, true, true⟩, ⟨true, true, .different, false, false⟩]⟩ ]

/-- `SourceInstall.publication`: the one transaction of a plugin install
publishes the artifact and moves every pin it staged, or publishes nothing. -/
@[conformance_family]
def publication : Family PublicationInput Publication where
  inputs := publicationCases
  model := fun input => _root_.SourceInstall.publication input.decision input.pins

theorem publication_cases :
    publicationCases.map publication.model =
    [.published, .refused, .published, .published, .published, .published, .aborted, .aborted,
     .aborted, .published] := by decide

end Conformance.SourceInstall
