---- MODULE SourceWorkspaceInstall ----
\* lean: SourceInstall.admission, SourceInstall.selectStep, PackPinMigration.pinHandoff, Pack.SourceBuild.verdict, Pack.SourceBuild.casesRequired, Identity.SourceWorkspaceAccess.passesReceiptGate, PackPinMigration.stage
\* crates: gents-documents, gents-pack, gents-store, gents-tools
\* models: SourceInstall.selectReceipt, SourceInstall.artifactRead, SourceInstall.attemptPublished, Identity.SourceWorkspaceAccess.ownerRead, Identity.SourceWorkspaceAccess.nodePassesReceiptGate
EXTENDS Naturals, FiniteSets, Sequences, LeanDecision_SourceInstall, LeanDecision_Pack_SourceBuild,
        LeanDecision_Identity_SourceWorkspaceAccess, LeanDecision_PackPinMigration

\* One plugin workspace of two files that its owner rewrites together, two
\* builders, two installers, the Node's owner, who passes the receipt gate
\* and writes rows of their own, and a Tools document that pins the installed
\* plugin.
\*
\* Three identities are kept apart. A source is the pair of file versions a
\* builder read. An archive is the bytes one compile left: its source, the
\* builder that stamped it (two builds of one source differ) and whether a
\* writer changed it after the compile returned. An artifact is what the
\* target's owner derives from an archive (ArtOf), and two archives can share
\* one. The Node's store holds archives by their hash and can lose one.
\*
\* Receipts are a log in the creation order each row claims: the Node appends,
\* and a forged row claims any position. An install folds the Lean selection
\* over the log with a read of each row's owner, then decides admission from
\* the workspace, the selected receipt, the bytes held under its archive name
\* and the preview. The publication moves the Tools pin through the Lean pin
\* handoff or aborts whole. An installer does not learn whether its
\* publication committed: the Node writes the install receipt from the
\* target's durable record of the attempts that published.
\*
\* Each constant is one safeguard:
\*   PerAttemptDir            each build materializes and compiles in a
\*                            directory of its own.
\*   AtomicSnapshot           a build reads the header and every file in one
\*                            transaction.
\*   SealBeforeTest           the output is hashed into the store before the
\*                            cases run, and they run on the stored bytes;
\*                            FALSE tests the working directory and seals it
\*                            afterwards.
\*   TrustedVerify            the runtime computes the verdict from what ran;
\*                            FALSE takes the compiler child's word.
\*   BindPreviewDigest        an install publishes only the archive and
\*                            artifact its preview showed.
\*   AdmissionChecksAttestor  a row's owner is read; FALSE takes every row for
\*                            the Node's.
\*   SelectByOwner            the Node's newest own row is selected; FALSE
\*                            takes the newest row and then asks who wrote it.
\*   ReceiptsUnkeyed          receipts carry no unique key; FALSE keys them by
\*                            a content name another writer can occupy first.
\*   AdmissionNeedsVerified   admission requires the verified verdict.
\*   AdmissionChecksBytes     admission hashes the held bytes and derives
\*                            their artifact.
\*   InstallRereadsCurrent    the publishing transaction reads the workspace
\*                            again; FALSE keeps what the preview read.
\*   AtomicPinHandoff         the publication moves the pin it staged; FALSE
\*                            writes the pin afterwards from what it read.
\*   AbortOnPinMismatch       a staged pin that cannot move aborts the whole
\*                            publication; FALSE publishes beside it.
\*   RefuseSurvivingPin       a pin the install does not move and that names a
\*                            digest refuses the publication; FALSE publishes
\*                            beside it, leaving it naming what is no longer
\*                            installed.
\*   ReceiptParentSurvives    a receipt's create gate is its Node; FALSE gates
\*                            it on the workspace, whose owner can withdraw
\*                            the Node's grant.
\*   RecoveryReadsHistory     the install receipt is decided from the attempts
\*                            the target records; FALSE from the target's
\*                            current attempt.
\*
\* A local delete keeps the workspace's ACP object (Registered). The
\* workspace's kind and a receipt's binding to its workspace are inputs of one
\* call, not interleavings; the Lean admission owns them.

CONSTANTS Builders, Installers, MaxEdits, MaxInstalls, PerAttemptDir, AtomicSnapshot,
          SealBeforeTest, TrustedVerify, BindPreviewDigest, AdmissionChecksAttestor, SelectByOwner,
          ReceiptsUnkeyed, AdmissionNeedsVerified, AdmissionChecksBytes, InstallRereadsCurrent,
          AtomicPinHandoff, AbortOnPinMismatch, RefuseSurvivingPin, ReceiptParentSurvives,
          RecoveryReadsHistory

VARIABLES ver, alive, granted, bpc, snap, dirSrc, dirOut, sealed, tested, store, swept, log,
          occupied, ipc, tries, preview, seen, prep, owed, did, installed, history, pin, edited,
          refused, misreported, shadowed, stranded

workspace == <<ver, alive, granted>>
building == <<bpc, snap, dirSrc, dirOut, sealed, tested>>
stored == <<store, swept, log, occupied>>
installing == <<ipc, tries, preview, seen, prep, owed, did>>
target == <<installed, history, pin, edited>>
ghosts == <<refused, misreported, shadowed, stranded>>
vars == <<workspace, building, stored, installing, target, ghosts>>

Hole == MaxEdits + 2
Empty == <<Hole, Hole>>
Base == <<MaxEdits + 1, MaxEdits + 1>>
Value == (0..Hole) \X (0..Hole)
Archive == [src : Value, late : BOOLEAN, by : Builders \cup {"base"}]
Art == [src : Value, late : BOOLEAN]
ArtOf(a) == [src |-> a.src, late |-> a.late]
NoArchive == [src |-> Empty, late |-> FALSE, by |-> "base"]
BaseArchive == [src |-> Base, late |-> FALSE, by |-> "base"]
NoArt == ArtOf(NoArchive)
Summaries == {"none", "all_passed", "some_failed", "restricted"}
Dirs == Builders \cup {"shared"}
DirOf(b) == IF PerAttemptDir THEN b ELSE "shared"

Receipt == [by : {"node", "user"}, src : Value, archive : Archive, artifact : Art,
            tested : Archive, verified : BOOLEAN, earned : BOOLEAN]
NoReceipt == [by |-> "user", src |-> Empty, archive |-> NoArchive, artifact |-> NoArt,
              tested |-> NoArchive, verified |-> FALSE, earned |-> FALSE]
Pin == [kind : {"custom", "digest"}, art : Art]
Shown == [archive : Archive, art : Art]
NoShown == [archive |-> NoArchive, art |-> NoArt]
Prepared == [pin : Pin, art : Art]
NoPrepared == [pin |-> [kind |-> "digest", art |-> NoArt], art |-> NoArt]
Attempt == (Installers \cup {"base"}) \X (0..MaxInstalls)

Registered == TRUE

\* Whether the Node writes a receipt (Lean `nodePassesReceiptGate`). Under the
\* Node the gate is the Node's `attest`, which the Node holds as its attestor.
\* Under the workspace it is open while ACP holds the workspace and its owner
\* leaves the Node its grant (`a_workspace_parented_gate_can_be_withdrawn`).
ReceiptGate == IF ReceiptParentSurvives THEN passesReceiptGate(TRUE, Registered)
               ELSE Registered /\ granted

TypeOK ==
  /\ ver \in 0..MaxEdits /\ alive \in BOOLEAN /\ granted \in BOOLEAN
  /\ bpc \in [Builders -> {"idle", "reading", "snapped", "materialized", "compiled", "sealed",
                           "tested", "done"}]
  /\ snap \in [Builders -> Value] /\ dirSrc \in [Dirs -> Value] /\ dirOut \in [Dirs -> Archive]
  /\ sealed \in [Builders -> Archive] /\ tested \in [Builders -> Archive]
  /\ store \subseteq Archive /\ swept \in BOOLEAN
  /\ log \in Seq(Receipt) /\ Len(log) <= Cardinality(Builders) + 1
  /\ occupied \subseteq Builders
  /\ ipc \in [Installers -> {"idle", "previewed", "ended"}]
  /\ tries \in [Installers -> 0..MaxInstalls]
  /\ preview \in [Installers -> Shown] /\ seen \in [Installers -> 0..MaxEdits]
  /\ prep \in [Installers -> Prepared] /\ owed \in [Installers -> Art]
  /\ did \in [Installers -> BOOLEAN]
  /\ installed \in [art : Art, attempt : Attempt, node : BOOLEAN, verified : BOOLEAN,
                    current : BOOLEAN, shown : BOOLEAN, held : BOOLEAN, faithful : BOOLEAN]
  /\ history \subseteq Attempt /\ pin \in Pin /\ edited \in BOOLEAN
  /\ refused \subseteq {"build", "install"} /\ misreported \in BOOLEAN /\ shadowed \in BOOLEAN
  /\ stranded \in BOOLEAN

Init ==
  /\ ver = 0 /\ alive = TRUE /\ granted = TRUE
  /\ bpc = [b \in Builders |-> "idle"] /\ snap = [b \in Builders |-> Empty]
  /\ dirSrc = [d \in Dirs |-> Empty] /\ dirOut = [d \in Dirs |-> NoArchive]
  /\ sealed = [b \in Builders |-> NoArchive] /\ tested = [b \in Builders |-> NoArchive]
  /\ store = {} /\ swept = FALSE /\ log = <<>> /\ occupied = {}
  /\ ipc = [i \in Installers |-> "idle"] /\ tries = [i \in Installers |-> 0]
  /\ preview = [i \in Installers |-> NoShown] /\ seen = [i \in Installers |-> 0]
  /\ prep = [i \in Installers |-> NoPrepared] /\ owed = [i \in Installers |-> NoArt]
  /\ did = [i \in Installers |-> FALSE]
  /\ installed = [art |-> ArtOf(BaseArchive), attempt |-> <<"base", 0>>, node |-> TRUE,
                  verified |-> TRUE, current |-> TRUE, shown |-> TRUE, held |-> TRUE,
                  faithful |-> TRUE]
  /\ history = {} /\ pin = [kind |-> "digest", art |-> ArtOf(BaseArchive)] /\ edited = FALSE
  /\ refused = {} /\ misreported = FALSE /\ shadowed = FALSE /\ stranded = FALSE

Edit ==
  /\ alive /\ ver < MaxEdits
  /\ ver' = ver + 1
  /\ UNCHANGED <<alive, granted, building, stored, installing, target, ghosts>>

Delete ==
  /\ alive
  /\ alive' = FALSE
  /\ UNCHANGED <<ver, granted, building, stored, installing, target, ghosts>>

\* Only the workspace-parented design has the grant the owner withdraws here.
RevokeWriter ==
  /\ ~ReceiptParentSurvives /\ granted
  /\ granted' = FALSE
  /\ UNCHANGED <<ver, alive, building, stored, installing, target, ghosts>>

Step(b, from, to) == bpc[b] = from /\ bpc' = [bpc EXCEPT ![b] = to]

Snapshot(b) ==
  /\ AtomicSnapshot /\ alive /\ Step(b, "idle", "snapped")
  /\ snap' = [snap EXCEPT ![b] = <<ver, ver>>]
  /\ UNCHANGED <<workspace, dirSrc, dirOut, sealed, tested, stored, installing, target, ghosts>>

ReadFirst(b) ==
  /\ ~AtomicSnapshot /\ alive /\ Step(b, "idle", "reading")
  /\ snap' = [snap EXCEPT ![b] = <<ver, Hole>>]
  /\ UNCHANGED <<workspace, dirSrc, dirOut, sealed, tested, stored, installing, target, ghosts>>

ReadSecond(b) ==
  /\ Step(b, "reading", "snapped")
  /\ snap' = [snap EXCEPT ![b] = <<snap[b][1], ver>>]
  /\ UNCHANGED <<workspace, dirSrc, dirOut, sealed, tested, stored, installing, target, ghosts>>

Materialize(b) ==
  /\ Step(b, "snapped", "materialized")
  /\ dirSrc' = [dirSrc EXCEPT ![DirOf(b)] = snap[b]]
  /\ UNCHANGED <<workspace, snap, dirOut, sealed, tested, stored, installing, target, ghosts>>

\* A private attempt directory is dropped by its last reader; a shared one
\* stays for the other builder.
Dropped(dirs, b, nothing) == IF PerAttemptDir THEN [dirs EXCEPT ![b] = nothing] ELSE dirs

\* The compiler child: the output is whatever source its directory holds.
Compile(b) ==
  /\ Step(b, "materialized", "compiled")
  /\ dirOut' = [dirOut EXCEPT ![DirOf(b)] =
                  [src |-> dirSrc[DirOf(b)], late |-> FALSE, by |-> b]]
  /\ dirSrc' = Dropped(dirSrc, b, Empty)
  /\ UNCHANGED <<workspace, snap, sealed, tested, stored, installing, target, ghosts>>

\* A writer the compile left behind changes the output after it returned and
\* before its last reader reads it.
LateWrite(b) ==
  /\ bpc[b] \in {"compiled", "tested"}
  /\ dirOut[DirOf(b)] # NoArchive /\ ~dirOut[DirOf(b)].late
  /\ dirOut' = [dirOut EXCEPT ![DirOf(b)].late = TRUE]
  /\ UNCHANGED <<workspace, bpc, snap, dirSrc, sealed, tested, stored, installing, target, ghosts>>

\* The runtime hashes the output into the Node's store; nothing reads the
\* working directory again.
Seal(b) ==
  /\ SealBeforeTest /\ Step(b, "compiled", "sealed")
  /\ sealed' = [sealed EXCEPT ![b] = dirOut[DirOf(b)]]
  /\ store' = store \cup {dirOut[DirOf(b)]}
  /\ dirOut' = Dropped(dirOut, b, NoArchive)
  /\ UNCHANGED <<workspace, snap, dirSrc, tested, swept, log, occupied, installing, target,
                 ghosts>>

\* Without the seal first: the cases run on the working directory.
Test(b) ==
  /\ ~SealBeforeTest /\ Step(b, "compiled", "tested")
  /\ tested' = [tested EXCEPT ![b] = dirOut[DirOf(b)]]
  /\ UNCHANGED <<workspace, snap, dirSrc, dirOut, sealed, stored, installing, target, ghosts>>

\* The cases have run and the Node writes the build receipt: the archive it
\* holds, the artifact of the bytes the cases ran on, and the verdict.
Attest(b) ==
  /\ bpc[b] = (IF SealBeforeTest THEN "sealed" ELSE "tested")
  /\ bpc' = [bpc EXCEPT ![b] = "done"]
  /\ LET bytes == IF SealBeforeTest THEN sealed[b] ELSE dirOut[DirOf(b)]
         ranOn == IF SealBeforeTest THEN sealed[b] ELSE tested[b]
         written == ReceiptGate
                      /\ (ReceiptsUnkeyed \/ b \notin occupied)
     IN /\ store' = IF SealBeforeTest THEN store ELSE store \cup {bytes}
        /\ refused' = IF written THEN refused ELSE refused \cup {"build"}
        /\ \E checks \in BOOLEAN : \E ran \in Summaries :
             \E claimed \in (IF TrustedVerify THEN {ran} ELSE Summaries) :
               log' = IF written
                      THEN Append(log,
                             [by |-> "node", src |-> snap[b], archive |-> bytes,
                              artifact |-> ArtOf(ranOn), tested |-> ranOn,
                              verified |-> verdict(TRUE, checks, casesRequired("plugin"),
                                                   claimed) = "verified",
                              earned |-> checks /\ ran = "all_passed"])
                      ELSE log
  /\ snap' = [snap EXCEPT ![b] = Empty]
  /\ sealed' = [sealed EXCEPT ![b] = NoArchive] /\ tested' = [tested EXCEPT ![b] = NoArchive]
  /\ dirOut' = Dropped(dirOut, b, NoArchive)
  /\ UNCHANGED <<workspace, dirSrc, swept, occupied, installing, target, misreported, shadowed,
                 stranded>>

\* The store loses an archive: the scratch sweep, or a lost volume.
SweepSealed ==
  /\ ~swept
  /\ \E a \in store : store' = store \ {a}
  /\ swept' = TRUE
  /\ UNCHANGED <<workspace, building, log, occupied, installing, target, ghosts>>

\* The Node's owner passes the receipt gate and writes one row of their own
\* (a row replicated from another Node is the same case): it names a held
\* archive, claims the current source and a verdict, and claims any creation
\* time.
Forge ==
  /\ \A k \in 1..Len(log) : log[k].by = "node"
  /\ \E a \in store : \E at \in 0..Len(log) :
       log' = SubSeq(log, 1, at)
                \o <<[by |-> "user", src |-> <<ver, ver>>, archive |-> a, artifact |-> ArtOf(a),
                      tested |-> a, verified |-> TRUE, earned |-> FALSE]>>
                \o SubSeq(log, at + 1, Len(log))
  /\ UNCHANGED <<workspace, building, store, swept, occupied, installing, target, ghosts>>

\* With a unique key that is a content name, the same writer creates the row
\* the Node is about to write.
Occupy(b) ==
  /\ ~ReceiptsUnkeyed /\ b \notin occupied /\ bpc[b] # "done"
  /\ occupied' = occupied \cup {b}
  /\ UNCHANGED <<workspace, building, store, swept, log, installing, target, ghosts>>

ToolsEdit ==
  /\ ~edited
  /\ pin' = [kind |-> "custom", art |-> ArtOf(BaseArchive)]
  /\ edited' = TRUE
  /\ UNCHANGED <<workspace, building, stored, installing, installed, history, ghosts>>

\* The read of each row's owner, made as the Node: its own rows read as its
\* own or not at all, any other row as another's or not at all.
OwnerReads(r) ==
  IF ~AdmissionChecksAttestor THEN {"this_node"}
  ELSE IF r.by = "node" THEN {"this_node", "unknown"} ELSE {"other", "unknown"}
Reads ==
  {f \in [1..Len(log) -> {"this_node", "other", "unknown"}] :
     \A k \in 1..Len(log) : f[k] \in OwnerReads(log[k])}

First == IF SelectByOwner \/ Len(log) = 0 THEN 1 ELSE Len(log)

RECURSIVE Selected(_, _, _, _)
Selected(reads, current, k, sofar) ==
  IF k > Len(log) THEN sofar
  ELSE Selected(reads, current, k + 1,
                selectStep(sofar, reads[k], AdmissionNeedsVerified => log[k].verified,
                           log[k].src = <<current, current>>))

Own(reads) == {k \in First..Len(log) : reads[k] = "this_node"}
Row(reads) ==
  IF Own(reads) = {} THEN NoReceipt
  ELSE log[CHOOSE k \in Own(reads) : \A j \in Own(reads) : j <= k]

PinClass(p) == IF p.pin.kind = "digest" /\ p.pin.art = p.art THEN "previous" ELSE "different"

\* A preview shows the build an install would admit now, and prepares the
\* pin handoff from the Tools document and the installation it reads.
Preview(i) ==
  /\ ipc[i] = "idle" /\ tries[i] < MaxInstalls
  /\ \E reads \in Reads :
       /\ Selected(reads, ver, First, "absent") = "current"
       /\ preview' = [preview EXCEPT ![i] =
                        [archive |-> Row(reads).archive, art |-> Row(reads).artifact]]
  /\ prep' = [prep EXCEPT ![i] = [pin |-> pin, art |-> installed.art]]
  /\ seen' = [seen EXCEPT ![i] = IF InstallRereadsCurrent THEN 0 ELSE ver]
  /\ ipc' = [ipc EXCEPT ![i] = "previewed"]
  /\ tries' = [tries EXCEPT ![i] = tries[i] + 1]
  /\ UNCHANGED <<workspace, building, stored, owed, did, target, ghosts>>

\* One transaction of the target's owner. It reads the workspace, selects the
\* receipt, hashes the held bytes, compares the preview, decides admission,
\* and on `admit` publishes the artifact with its attempt and hands the pin
\* over, or publishes nothing. Both kinds of pin name a digest; only a
\* `digest` pin the preview prepared as the replaced one is staged.
Install(i) ==
  /\ ipc[i] = "previewed"
  /\ \E reads \in Reads : \E grant \in BOOLEAN : \E acp \in BOOLEAN :
       LET current == IF InstallRereadsCurrent THEN ver ELSE seen[i]
           read == Selected(reads, current, First, "absent")
           r == Row(reads)
           isRow == read \in {"unverified", "stale", "current"}
           bytes == IF ~isRow THEN "not_read"
                    ELSE IF ~AdmissionChecksBytes THEN "matches"
                    ELSE IF r.archive \notin store THEN "archive_missing"
                    ELSE IF ArtOf(r.archive) # r.artifact THEN "artifact_differs"
                    ELSE "matches"
           shown == r.archive = preview[i].archive /\ r.artifact = preview[i].art
           compared == IF ~isRow THEN "not_compared"
                       ELSE IF ~BindPreviewDigest \/ shown THEN "matches" ELSE "differs"
           decision == admission(grant, IF alive THEN "present" ELSE "deleted", read, bytes,
                                 compared)
           staged == stage(TRUE, TRUE, PinClass(prep[i]))
           before == pin = prep[i].pin /\ installed.art = prep[i].art
           handoff == IF AtomicPinHandoff THEN pinHandoff(staged, TRUE, before, acp) ELSE "untouched"
           publishes == /\ decision = "admit"
                        /\ handoff # "abort" \/ ~AbortOnPinMismatch
                        /\ handoff # "conflict" \/ ~RefuseSurvivingPin
           moved == IF handoff = "moved" THEN [kind |-> "digest", art |-> r.artifact] ELSE pin
           attempt == <<i, tries[i]>>
       IN /\ shadowed' = (shadowed \/
               (decision \in {"refuse_no_receipt", "refuse_unknown_attestor",
                              "refuse_foreign_attestor"}
                  /\ \E k \in 1..Len(log) : reads[k] = "this_node"))
          /\ IF publishes
             THEN /\ installed' =
                       [art |-> r.artifact, attempt |-> attempt, node |-> r.by = "node",
                        verified |-> r.verified, current |-> r.src = <<ver, ver>>,
                        shown |-> shown,
                        held |-> r.archive \in store /\ ArtOf(r.archive) = r.artifact,
                        faithful |-> r.earned /\ r.archive.src = r.src /\ r.tested = r.archive]
                  /\ history' = history \cup {attempt}
                  /\ pin' = moved
                  /\ stranded' = (stranded \/ moved.art # r.artifact)
                  /\ owed' = [owed EXCEPT ![i] =
                                IF ~AtomicPinHandoff /\ staged THEN r.artifact ELSE NoArt]
                  /\ did' = [did EXCEPT ![i] = TRUE]
             ELSE UNCHANGED <<installed, history, pin, owed, did, stranded>>
  /\ ipc' = [ipc EXCEPT ![i] = "ended"]
  /\ UNCHANGED <<workspace, building, stored, tries, preview, seen, prep, edited, refused,
                 misreported>>

\* Without the handoff: a later write of the pin from what the install read.
MovePin(i) ==
  /\ owed[i] # NoArt
  /\ pin' = [kind |-> "digest", art |-> owed[i]]
  /\ owed' = [owed EXCEPT ![i] = NoArt]
  /\ UNCHANGED <<workspace, building, stored, ipc, tries, preview, seen, prep, did, installed,
                 history, edited, ghosts>>

\* The Node, in a transaction of its own and without the installer's word,
\* decides what the attempt did and writes the install receipt through the
\* receipt gate.
InstallReceipt(i) ==
  /\ ipc[i] = "ended"
  /\ LET attempt == <<i, tries[i]>>
         said == IF RecoveryReadsHistory THEN attempt \in history
                 ELSE installed.attempt = attempt
         written == ReceiptGate
     IN /\ refused' = IF written THEN refused ELSE refused \cup {"install"}
        /\ misreported' = (misreported \/ (written /\ said # did[i]))
  /\ ipc' = [ipc EXCEPT ![i] = "idle"]
  /\ preview' = [preview EXCEPT ![i] = NoShown] /\ seen' = [seen EXCEPT ![i] = 0]
  /\ prep' = [prep EXCEPT ![i] = NoPrepared] /\ did' = [did EXCEPT ![i] = FALSE]
  /\ UNCHANGED <<workspace, building, stored, tries, owed, target, shadowed, stranded>>

SnapshotAny == \E b \in Builders : Snapshot(b)
ReadFirstAny == \E b \in Builders : ReadFirst(b)
ReadSecondAny == \E b \in Builders : ReadSecond(b)
MaterializeAny == \E b \in Builders : Materialize(b)
CompileAny == \E b \in Builders : Compile(b)
LateWriteAny == \E b \in Builders : LateWrite(b)
SealAny == \E b \in Builders : Seal(b)
TestAny == \E b \in Builders : Test(b)
AttestAny == \E b \in Builders : Attest(b)
OccupyAny == \E b \in Builders : Occupy(b)
PreviewAny == \E i \in Installers : Preview(i)
InstallAny == \E i \in Installers : Install(i)
MovePinAny == \E i \in Installers : MovePin(i)
InstallReceiptAny == \E i \in Installers : InstallReceipt(i)

Next ==
  \/ Edit \/ Delete \/ RevokeWriter \/ SnapshotAny \/ ReadFirstAny \/ ReadSecondAny
  \/ MaterializeAny \/ CompileAny \/ LateWriteAny \/ SealAny \/ TestAny \/ AttestAny
  \/ SweepSealed \/ Forge \/ OccupyAny \/ ToolsEdit \/ PreviewAny \/ InstallAny \/ MovePinAny
  \/ InstallReceiptAny

Spec == Init /\ [][Next]_vars

NodeReceipts == {log[k] : k \in {j \in 1..Len(log) : log[j].by = "node"}}

ArtifactBuiltFromAttestedSource == \A r \in NodeReceipts : r.archive.src = r.src
ReceiptNamesCommittedState == \A r \in NodeReceipts : r.src[1] = r.src[2]
AttestedBytesWereTested == \A r \in NodeReceipts : r.tested = r.archive
VerifiedReceiptPassedCases == \A r \in NodeReceipts : r.verified => r.earned
InstalledMatchesPreview == installed.shown
InstalledIsNodeAttested == installed.node
InstalledIsVerified == installed.verified
InstalledWasCurrent == installed.current
InstalledBytesWereHeld == installed.held
InstalledPassedTheCasesOfItsSource == installed.faithful
ForgedRowNeverShadows == ~shadowed
PinsNameInstalled == pin.kind = "digest" => pin.art = installed.art
CustomPinNotClobbered == edited => pin.kind = "custom"
NoPublicationStrandsAPin == ~stranded
NodeReceiptIsNeverRefused == refused = {}
InstallReceiptIsTrue == ~misreported
====
