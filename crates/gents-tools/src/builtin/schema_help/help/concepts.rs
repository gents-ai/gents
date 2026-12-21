pub(super) fn page(path: &[&str]) -> Option<&'static str> {
    Some(match path {
        ["fields"] => "Fields declare document values in GraphQL SDL. Read db help schema fields TOPIC: types, nullability, arrays, defaults, crdt, immutable, constraints. Collection-valued fields are relationships; see db help schema relationships. To publish SDL, read db [\"schema\",\"collection\",\"create\",\"--help\"].",
        ["fields", "types"] => r#"Scalar types: String, Boolean, Int, Float (Float64), Float32, Float64, DateTime, JSON, Blob and ID. Use Boolean in SDL, not Bool. DefraDB supplies a content-addressed _docID (re-creating identical field values hits DOCUMENT_ALREADY_EXISTS or DOCUMENT_DELETED; update in place or include a distinguishing field such as an ID or timestamp); a business identifier can be a String.
```graphql
type Reading {
  label: String
  active: Boolean
  count: Int
  measuredAt: DateTime
}
```
A collection name used as a field type declares a relationship, not embedded JSON. Next: db help schema relationships or db ["schema","collection","create","--help"]."#,
        ["fields", "nullability"] => r#"Nullable scalars (String, Int, Boolean, Float, DateTime without !) are the DefraDB default and should be used unless non-null is specifically required, because ! changes the collection's wire schema contract. ID! is unsupported; use String! only when a non-null business identifier is explicitly required.
```graphql
type Note {
  title: String
  summary: String
}
```
For arrays, [String!] forbids null elements; [String] permits them. A required list ([String!]!) is refused: the array representation does not encode outer-list requiredness. Adding a required field to existing data needs an explicit value strategy. Next: db help schema fields arrays or db help schema evolution additive."#,
        ["fields", "arrays"] => r#"Brackets declare an array. Scalar arrays support Boolean, Int, Float, Float32, Float64, String and DateTime; JSON, Blob and ID arrays are unsupported.
```graphql
type Reading {
  tags: [String!]
  samples: [Float32!]
  optionalCounts: [Int]
}
```
! inside brackets controls null elements. Arrays of collection types are relationships. A float array alone is not a vector index. Next: db help schema relationships or db help schema indexes vector."#,
        ["fields", "defaults"] => r#"@default supplies a value when a GraphQL create omits the field. Its value must match the field type; an explicit supplied value takes precedence.
```graphql
type Membership {
  role: String @default(value: "member")
  enabled: Boolean @default(value: true)
}
```
A schema default does not backfill historical documents and cannot invent a business identifier. Next: db help schema evolution additive or db ["schema","collection","create","--help"]."#,
        ["fields", "crdt"] => r#"Ordinary fields use a last-write-wins register. Numeric counters merge accumulated changes: pcounter increases only; pncounter permits increases and decreases.
```graphql
type Inventory {
  quantity: Int @crdt(type: "pncounter")
}
```
Use counters for accumulated values, not identifiers or ordinary replaceable numbers. Counter types require numeric fields and cannot be indexed. Changing merge semantics affects existing data; inspect the deployed definition first. Next: db ["schema","collection","get","--help"] or db help schema evolution migrations."#,
        ["fields", "immutable"] => r#"@immutable makes a field write-once at document creation. Later document updates must retain its value.
```graphql
type Submission {
  externalId: String! @immutable
  description: String
}
```
Immutability does not imply uniqueness or grant document access. A mistakenly assigned immutable value cannot be repaired by an ordinary update. Choose this only for values that must remain fixed. Next: db help schema indexes unique or db ["schema","collection","create","--help"]."#,
        ["fields", "constraints"] => r#"@constraints(size: N) records array-size metadata; 0 means unspecified. It has no effect on scalar fields.
```graphql
type Article {
  tags: [String!] @constraints(size: 10)
}
```
The pinned runtime stores this metadata without enforcing array length on document writes. Do not use it as a business validation guarantee. Vector dimensions belong to the vector index definition. Next: db help schema indexes vector or db help schema fields nullability."#,
        ["relationships"] => "A collection-valued field links documents; an array gives the many side. @primary selects the side holding the foreign key, not a business primary key. Read db help schema relationships TOPIC: one-to-many, one-to-one, named, self. Publish related new types together; inspect the resulting definition with db [\"schema\",\"collection\",\"get\",NAME].",
        ["relationships", "one-to-many"] => r#"Use a scalar collection field on the owning document and an array on the reverse side.
```graphql
type Author { books: [Book] }
type Book { author: Author }
```
DefraDB makes Book.author primary and supplies _authorID for its document reference. A String containing an author name is not this relationship. One-to-many foreign keys are not automatically indexed; declare an index if needed. Next: db help schema indexes ordered or db ["schema","collection","create","--help"]."#,
        ["relationships", "one-to-one"] => r#"For two scalar relationship fields, mark exactly one side @primary. That side holds the foreign key and receives a uniqueness index.
```graphql
type Person { profile: Profile @primary }
type Profile { person: Person }
```
Do not put @primary on both sides or on a business identifier to request uniqueness. A missing or conflicting primary side is a schema error; correct the relationship definition. Next: db help schema relationships named or db ["schema","collection","create","--help"]."#,
        ["relationships", "named"] => r#"Use the same @relation name on both ends to identify a relationship, especially when the same collections have several links.
```graphql
type Author {
  books: [Book] @relation(name: "authorship")
}
type Book {
  author: Author @relation(name: "authorship")
}
```
Give distinct relationships distinct names. Names pair fields; they do not identify document instances. If pairing fails, inspect both endpoint types and their relation names. Next: db help schema relationships one-to-one or db ["schema","collection","create","--help"]."#,
        ["relationships", "self"] => r#"A collection may reference itself, for example a hierarchy.
```graphql
type Category {
  name: String
  parent: Category @relation(name: "tree")
  children: [Category] @relation(name: "tree")
}
```
The scalar parent field holds the reference; children is the reverse relationship. This defines links, not a business rule forbidding cycles. Use named pairs when several self-relationships exist. Next: db help schema relationships named or db ["schema","collection","create","--help"]."#,
        ["evolution"] => "Evolve a deployed collection with schema collection update; schema collection create installs new definitions or verifies matching ones. Read db help schema evolution TOPIC: additive, versions, migrations. Inspect current fields and version IDs before changing them. DefraDB cannot remove a field from the middle of an existing collection (removing an earlier field shifts later field indexes, which is unsupported); keep legacy fields unused or create a new collection / replace when removing fields. Schema changes and config updates to writers are separate operations.",
        ["evolution", "additive"] => "Adding a nullable field usually needs no transformation: existing documents have no supplied value for it. Read db [\"schema\",\"collection\",\"get\",NAME], then db [\"schema\",\"collection\",\"update\",\"--help\"] for the JSON Patch shape. Defaults affect new creates; they do not fill historical rows. Update configured writers and readers separately. Replacing a collection through create is not an update. Removing a field from the middle of a collection is unsupported (it shifts later field indexes); leave legacy fields unused or create a new collection. Required fields, renamed fields or changed value representations need an explicit data strategy; read db help schema evolution migrations.",
        ["evolution", "versions"] => "A collection keeps its identity across versioned definitions. schema version list reveals exact VersionIDs and active state; schema version get inspects one. Activation selects a definition and may reindex through registered migrations; it does not roll documents back. For a transforming change, create the destination inactive, register its migration, then activate and materialize. Read db [\"schema\",\"version\",\"activate\",\"--help\"] for that sequence. Not every property can be changed by JSON Patch: indexes use their own management operations, and this tool preserves collection names.",
        ["evolution", "migrations"] => "A lens transforms document values between collection versions. Nullable additions usually need none. Author and test a migration lens in a config source workspace (kind: \"lens\", use: \"migration\" — presets or WAT/WASM modules), then pass options.migration {\"lenses\":[{\"source\":LENS}]} to schema collection update to create, link and commit the new version atomically. See config [\"help\",\"source\",\"lens\"] and db help schema migration workflow. External fallback: register precompiled inline WASM with schema migration set using exact source and destination VersionIDs (matching PreviousVersion), then version activate and collection materialize. Materialization caches transformed documents without new document commits; it cannot invent missing business facts.",
        _ => return None,
    })
}
