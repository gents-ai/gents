---- MODULE PackPinMigration ----
\* lean: PackPinMigration.stage, PackPinMigration.publish
\* crates: gents-pack, gents-documents
EXTENDS LeanDecision_PackPinMigration

\* The installer reads a Tools document and the current pack receipt. An
\* editor can replace the Tools value, the permission owner can revoke write,
\* and a concurrent installer can publish a different pack receipt. The native
\* transaction publishes the replacement and qualifying pins together.

CONSTANTS IgnoreOptIn, IgnoreReplacement, IgnoreOldDigest, IgnoreToolsComparison, IgnorePackComparison, IgnoreAcp

VARIABLES named, replacing, pin, authorized, revision, pack, observedPin, observedRevision, observedPack, result
vars == <<named, replacing, pin, authorized, revision, pack, observedPin, observedRevision, observedPack, result>>

Init ==
  /\ named \in BOOLEAN /\ replacing \in BOOLEAN
  /\ pin \in {"unpinned", "previous", "different"}
  /\ authorized = TRUE /\ revision = "old" /\ pack = "old"
  /\ observedPin = "unread" /\ observedRevision = "unread"
  /\ observedPack = "unread" /\ result = "uncommitted"

Prepare ==
  /\ observedPin = "unread"
  /\ observedPin' = pin /\ observedRevision' = revision /\ observedPack' = pack
  /\ UNCHANGED <<named, replacing, pin, authorized, revision, pack, result>>

Edit ==
  /\ revision = "old" /\ result = "uncommitted"
  /\ pin' = "different" /\ revision' = "new"
  /\ UNCHANGED <<named, replacing, authorized, pack, observedPin, observedRevision, observedPack, result>>

Replace ==
  /\ pack = "old" /\ result = "uncommitted"
  /\ pack' = "competing"
  /\ UNCHANGED <<named, replacing, pin, authorized, revision, observedPin, observedRevision, observedPack, result>>

Revoke ==
  /\ authorized /\ result = "uncommitted"
  /\ authorized' = FALSE
  /\ UNCHANGED <<named, replacing, pin, revision, pack, observedPin, observedRevision, observedPack, result>>

Commit ==
  /\ observedPin # "unread" /\ result = "uncommitted"
  /\ publish(stage(IgnoreOptIn \/ named, IgnoreReplacement \/ replacing,
                    IF IgnoreOldDigest THEN "previous" ELSE observedPin),
             (IgnoreToolsComparison \/ observedRevision = revision) /\
             (IgnorePackComparison \/ observedPack = pack),
             IgnoreAcp \/ authorized)
  /\ result' = "moved"
  /\ UNCHANGED <<named, replacing, pin, authorized, revision, pack, observedPin, observedRevision, observedPack>>

Spec == Init /\ [][Prepare \/ Edit \/ Replace \/ Revoke \/ Commit]_vars

NamedOnly == result = "moved" => named
ReplacementOnly == result = "moved" => replacing
OldPinOnly == result = "moved" => observedPin = "previous"
ToolsCompared == result = "moved" => observedRevision = revision
PackCompared == result = "moved" => observedPack = pack
Authorized == result = "moved" => authorized
====
