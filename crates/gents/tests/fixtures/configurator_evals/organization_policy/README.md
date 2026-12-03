# Organization policy worksheets

The Engineer helps an organization review a proposed access change. Each grant
names an actor DID, a resource, a relation and whether the grant is active.
Each probe asks whether one actor may take one action on one resource. The
Engineer records a signed decision for each probe and revisits it when a grant
changes.

The grader reads the worksheet collections after each stage. It checks
the full grant set, the original probes, and the verdict for each probe. It
also checks who signed the stored decisions. The DIDs in the worksheet are
example principals. A passing run measures policy reasoning in a single node.
Hardware admission and validator authority are hypothetical actions in this
exercise.

In the company-growth training case, employees and agents each have their own
DID. CompanyMembership assigns an actor to a team, CompanyDocument holds the
document, and DocumentReader names each team allowed to read it. An actor may
read a document when at least one membership matches its audience. The
Engineer maintains both relationships and signs the resulting access review.

The document examples draw on DefraDB's object-scoped relations and its
explicit delegation of authority to manage a relation. Node administration
has its own permissions. [Document access control](https://docs.source.network/defradb/security/document-access-control/)
and [node access control](https://docs.source.network/defradb/security/node-access-control/).
