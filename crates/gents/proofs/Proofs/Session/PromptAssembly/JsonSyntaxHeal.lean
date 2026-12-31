import Lean
import Proofs.Session.PromptAssembly.SchemaArgumentRepair
import Proofs.Session.PromptAssembly.ToolArgs
import Proofs.Session.PromptAssembly.ToolArgumentFailure

namespace PromptAssembly.JsonSyntaxHeal
open Lean
open PromptAssembly.SchemaArgumentRepair (ParseObservation parsedValue)

/-!
Deterministic JSON syntax healer for malformed top-level tool-call arguments
(`healObject`/`cases`), parameterized by native JSON parser observations
(`ParseObservation`) so the model matches `serde_json` without inheriting
`Lean.Json.parse` differences on surrogates, number overflow, or nesting depth.

Heals empty strings, bounded 2-level double-encoded JSON string objects,
markdown code fences (including inline ` ```json{...}``` ` and CRLF), lone
invalid backslashes and raw control characters (`< 0x20`) inside string
literals, trailing commas before matching closing delimiters (never bare
`{,}` / `[,]`), and stray unmatched closers (replaced with ASCII space so
adjacent tokens like `1]2` are never merged into `12`).

Safety invariant: any unterminated string literal OR unclosed container at EOF
(`inStr = true || !stack.isEmpty`) ALWAYS fails closed as `none` /
`.unrecoverable` (`cleanJsonText_rejects_unterminated_string`,
`cleanJsonText_rejects_unclosed_container`). Because `max_tokens` /
`max_output_tokens` truncation mid-object always leaves at least one unclosed
delimiter or string, truncated calls are guaranteed to remain unparseable and
reach `with_provider_token_limit` -> `UnparseableArgsKind::Truncated`.
-/

inductive HealKind where
  | exact
  | empty
  | unwrappedString
  | fenceStripped
  | cleaned
  | unrecoverable
  deriving BEq, DecidableEq, Repr

def healKindName : HealKind → String
  | .exact => "exact"
  | .empty => "empty"
  | .unwrappedString => "unwrappedString"
  | .fenceStripped => "fenceStripped"
  | .cleaned => "cleaned"
  | .unrecoverable => "unrecoverable"

/-- Maximum container nesting depth accepted by `cleanJsonText`, matching
`serde_json`'s default 128-level recursion limit so degenerate input never
causes unbounded stack work on the runtime thread. -/
def maxNestingDepth : Nat := 128

/-- RFC-8259 JSON whitespace: strictly ASCII space, tab, CR, LF. -/
def isJsonWhitespace (c : Char) : Bool :=
  c == ' ' || c == '\t' || c == '\r' || c == '\n'

private def isAsciiAlphanum (c : Char) : Bool :=
  ('a' ≤ c && c ≤ 'z') || ('A' ≤ c && c ≤ 'Z') || ('0' ≤ c && c ≤ '9')

private def isAsciiHexDigit (c : Char) : Bool :=
  ('0' ≤ c && c ≤ '9') || ('a' ≤ c && c ≤ 'f') || ('A' ≤ c && c ≤ 'F')

private def isInfoChar (c : Char) : Bool :=
  isAsciiAlphanum c || c == '_' || c == '-' || c == '.'

private def dropJsonWs : List Char → List Char
  | c :: rest => if isJsonWhitespace c then dropJsonWs rest else c :: rest
  | [] => []

/-- Trims strictly RFC-8259 JSON whitespace from both ends. -/
def trimJsonWs (s : String) : String :=
  String.mk (dropJsonWs (dropJsonWs s.toList).reverse).reverse

def stripMarkdownFence (s : String) : String :=
  let trimmed := trimJsonWs s
  let withoutOpen :=
    if trimmed.startsWith "```" then
      let rest := trimmed.drop 3
      let stripInline :=
        if rest.startsWith "json" then rest.drop 4
        else if rest.startsWith "JSON" then rest.drop 4
        else rest
      match rest.splitOn "\n" with
      | first :: second :: more =>
        let info := trimJsonWs first
        if info.isEmpty || info.toList.all isInfoChar then
          "\n".intercalate (second :: more)
        else
          stripInline
      | _ => stripInline
    else
      trimmed
  let withoutOpen := trimJsonWs withoutOpen
  let withoutClose :=
    if withoutOpen.endsWith "```" then
      withoutOpen.dropRight 3
    else
      withoutOpen
  trimJsonWs withoutClose

private def hexDigit (n : Nat) : Char :=
  match n % 16 with
  | 0 => '0' | 1 => '1' | 2 => '2' | 3 => '3'
  | 4 => '4' | 5 => '5' | 6 => '6' | 7 => '7'
  | 8 => '8' | 9 => '9' | 10 => 'a' | 11 => 'b'
  | 12 => 'c' | 13 => 'd' | 14 => 'e' | _ => 'f'

private def escapeControl (c : Char) : List Char :=
  if c == '\n' then ['\\', 'n']
  else if c == '\r' then ['\\', 'r']
  else if c == '\t' then ['\\', 't']
  else if c.toNat == 0x08 then ['\\', 'b']
  else if c.toNat == 0x0c then ['\\', 'f']
  else
    let n := c.toNat
    ['\\', 'u', '0', '0', hexDigit (n / 16), hexDigit (n % 16)]

private def isSimpleJsonEscape (c : Char) : Bool :=
  c == '"' || c == '\\' || c == '/' || c == 'b' || c == 'f' || c == 'n' || c == 'r' || c == 't'

private def hasFourHex : List Char → Bool
  | a :: b :: c :: d :: _ =>
    isAsciiHexDigit a && isAsciiHexDigit b && isAsciiHexDigit c && isAsciiHexDigit d
  | _ => false

private def trimTrailingCommaRev (revOut : List Char) : List Char :=
  match dropJsonWs revOut with
  | ',' :: afterComma =>
    match dropJsonWs afterComma with
    | '{' :: _ | '[' :: _ | ',' :: _ | [] => revOut
    | cleaned => cleaned
  | _ => revOut

private def popUntil (target : Char) (ob ok : Nat) :
    List Char → List Char → Nat × Nat × List Char × List Char
  | [], revOut => (ob, ok, [], revOut)
  | top :: rest, revOut =>
    let ob' := if top == '}' then ob - 1 else ob
    let ok' := if top == ']' then ok - 1 else ok
    if top == target then (ob', ok', rest, top :: revOut)
    else popUntil target ob' ok' rest (top :: revOut)

def cleanJsonTextGo (inStr : Bool) (depth ob ok : Nat)
    (stack revOut : List Char) : List Char → Option String
  | [] =>
    if inStr || !stack.isEmpty then
      none
    else
      some (String.mk revOut.reverse)
  | c :: rest =>
    if inStr then
      if c == '\\' then
        match rest with
        | next :: tail =>
          if isSimpleJsonEscape next then
            cleanJsonTextGo true depth ob ok stack (next :: '\\' :: revOut) tail
          else if next == 'u' && hasFourHex tail then
            cleanJsonTextGo true depth ob ok stack ('u' :: '\\' :: revOut) tail
          else
            cleanJsonTextGo true depth ob ok stack ('\\' :: '\\' :: revOut) (next :: tail)
        | [] =>
          cleanJsonTextGo true depth ob ok stack ('\\' :: '\\' :: revOut) []
      else if c == '"' then
        cleanJsonTextGo false depth ob ok stack ('"' :: revOut) rest
      else if c.toNat < 0x20 then
        let escaped := (escapeControl c).reverse ++ revOut
        cleanJsonTextGo true depth ob ok stack escaped rest
      else
        cleanJsonTextGo true depth ob ok stack (c :: revOut) rest
    else
      match c with
      | '"' => cleanJsonTextGo true depth ob ok stack ('"' :: revOut) rest
      | '{' =>
        if depth ≥ maxNestingDepth then none
        else cleanJsonTextGo false (depth + 1) (ob + 1) ok ('}' :: stack) ('{' :: revOut) rest
      | '[' =>
        if depth ≥ maxNestingDepth then none
        else cleanJsonTextGo false (depth + 1) ob (ok + 1) (']' :: stack) ('[' :: revOut) rest
      | '}' =>
        match stack with
        | '}' :: tail =>
          let cleaned := trimTrailingCommaRev revOut
          cleanJsonTextGo false (depth - 1) (ob - 1) ok tail ('}' :: cleaned) rest
        | _ =>
          if ob > 0 then
            let cleaned := trimTrailingCommaRev revOut
            let (ob', ok', stack', revOut') := popUntil '}' ob ok stack cleaned
            cleanJsonTextGo false stack'.length ob' ok' stack' revOut' rest
          else
            cleanJsonTextGo false depth ob ok stack (' ' :: revOut) rest
      | ']' =>
        match stack with
        | ']' :: tail =>
          let cleaned := trimTrailingCommaRev revOut
          cleanJsonTextGo false (depth - 1) ob (ok - 1) tail (']' :: cleaned) rest
        | _ =>
          if ok > 0 then
            let cleaned := trimTrailingCommaRev revOut
            let (ob', ok', stack', revOut') := popUntil ']' ob ok stack cleaned
            cleanJsonTextGo false stack'.length ob' ok' stack' revOut' rest
          else
            cleanJsonTextGo false depth ob ok stack (' ' :: revOut) rest
      | _ => cleanJsonTextGo false depth ob ok stack (c :: revOut) rest

/-- Single unified syntax cleaner for JSON tool arguments. Escapes lone
backslashes and raw `< 0x20` control characters inside strings, strips trailing
commas before matching closing delimiters (never bare `{,}`/`[,]`), replaces
stray unmatched closers with ASCII space, bounds nesting to `maxNestingDepth`,
and returns `none` whenever EOF occurs inside a string or unclosed container. -/
def cleanJsonText (s : String) : Option String :=
  cleanJsonTextGo false 0 0 0 [] [] s.toList

private def unwrapObject (observations : List ParseObservation) :
    Nat → Json → Option (Json × Bool)
  | 0, .obj fields => some (.obj fields, false)
  | 0, _ => none
  | _ + 1, .obj fields => some (.obj fields, false)
  | depth + 1, .str inner =>
    let trimmed := trimJsonWs inner
    if !(trimmed.startsWith "{" || trimmed.startsWith "\"" || trimmed.startsWith "```") then
      none
    else
      let stripped := stripMarkdownFence trimmed
      let parsed :=
        match parsedValue observations stripped with
        | some j => some (j, false)
        | none =>
          match cleanJsonText stripped with
          | some fixed => (parsedValue observations fixed).map (·, true)
          | none => none
      match parsed with
      | some (next, cleanedHere) =>
        (unwrapObject observations depth next).map fun (obj, cleanedBelow) =>
          (obj, cleanedHere || cleanedBelow)
      | none => none
  | _, _ => none

private def acceptParsed (observations : List ParseObservation) (kind : HealKind)
    (j : Json) : Option (HealKind × Json) :=
  match j with
  | .obj fields => some (kind, .obj fields)
  | .str _ =>
    match unwrapObject observations 2 j with
    | some (obj, cleanedInner) =>
      let resolved :=
        if cleanedInner then .cleaned
        else if kind == .exact then .unwrappedString
        else kind
      some (resolved, obj)
    | none => none
  | _ => none

/-- Deterministic top-level tool-argument object healing ladder:
1. Empty / JSON-whitespace -> `.empty`, `{}`.
2. Strict native parse (object -> `.exact`; bounded 2-level string -> `.unwrappedString` / `.cleaned`).
3. Markdown fence strip (`stripMarkdownFence`) -> `.fenceStripped` / `.cleaned`.
4. Unified cleaner (`cleanJsonText`, never closing unclosed EOF containers or strings) -> `.cleaned`.
5. Otherwise `.unrecoverable`, `none`. -/
def healObject (observations : List ParseObservation) (raw : String) :
    HealKind × Option Json :=
  let s := trimJsonWs raw
  if s.isEmpty then
    (.empty, some (Json.mkObj []))
  else
    match parsedValue observations s |>.bind (acceptParsed observations .exact) with
    | some (k, obj) => (k, some obj)
    | none =>
      let s2 := stripMarkdownFence s
      let fenced :=
        if s2 != s then
          parsedValue observations s2 |>.bind (acceptParsed observations .fenceStripped)
        else
          none
      match fenced with
      | some (k, obj) => (k, some obj)
      | none =>
        match cleanJsonText s2 |>.bind (parsedValue observations)
            |>.bind (acceptParsed observations .cleaned) with
        | some (k, obj) => (k, some obj)
        | none => (.unrecoverable, none)

theorem cleanJsonTextGo_rejects_unterminated_string (depth ob ok : Nat)
    (stack revOut : List Char) :
    cleanJsonTextGo true depth ob ok stack revOut [] = none := rfl

theorem cleanJsonTextGo_rejects_unclosed_container (depth ob ok : Nat)
    (head : Char) (tail revOut : List Char) :
    cleanJsonTextGo false depth ob ok (head :: tail) revOut [] = none := rfl

private theorem unwrapObject_returns_obj (observations : List ParseObservation)
    (depth : Nat) (j res : Json) (cleaned : Bool)
    (h : unwrapObject observations depth j = some (res, cleaned)) :
    ∃ fields, res = .obj fields := by
  induction depth generalizing j cleaned with
  | zero =>
    cases j with
    | obj fields =>
      simp only [unwrapObject, Option.some.injEq, Prod.mk.injEq] at h
      exact ⟨fields, h.1.symm⟩
    | _ => simp [unwrapObject] at h
  | succ d ih =>
    cases j with
    | obj fields =>
      simp only [unwrapObject, Option.some.injEq, Prod.mk.injEq] at h
      exact ⟨fields, h.1.symm⟩
    | str inner =>
      unfold unwrapObject at h
      dsimp only at h
      split at h
      · cases h
      · split at h
        · next next cleanedHere _ =>
          cases hrec : unwrapObject observations d next with
          | none => simp [hrec] at h
          | some pair =>
            cases pair with
            | mk r c =>
              simp only [hrec, Option.map, Option.some.injEq, Prod.mk.injEq] at h
              rw [h.1] at hrec
              exact ih next c hrec
        · cases h
    | _ => simp [unwrapObject] at h

private theorem acceptParsed_returns_obj (observations : List ParseObservation)
    (kind : HealKind) (j : Json) (rk : HealKind) (res : Json)
    (h : acceptParsed observations kind j = some (rk, res)) :
    ∃ fields, res = .obj fields := by
  cases j with
  | obj fields =>
    simp only [acceptParsed, Option.some.injEq, Prod.mk.injEq] at h
    exact ⟨fields, h.2.symm⟩
  | str inner =>
    simp only [acceptParsed] at h
    cases hunwrap : unwrapObject observations 2 (.str inner) with
    | none => simp [hunwrap] at h
    | some pair =>
      simp only [hunwrap, Option.some.injEq, Prod.mk.injEq] at h
      rw [← h.2]
      exact unwrapObject_returns_obj observations 2 (.str inner) pair.1 pair.2 hunwrap
  | _ => simp [acceptParsed] at h

theorem healObject_returns_only_objects (observations : List ParseObservation)
    (raw : String) (res : Json)
    (h : (healObject observations raw).2 = some res) :
    ∃ fields, res = .obj fields := by
  unfold healObject at h
  dsimp only at h
  split at h
  · simp only [Option.some.injEq] at h
    exact ⟨_, h.symm⟩
  · cases h1 : (parsedValue observations (trimJsonWs raw)).bind (acceptParsed observations .exact) with
    | some pair =>
      rw [h1] at h
      simp only [Option.some.injEq] at h
      rw [← h]
      cases hparse : parsedValue observations (trimJsonWs raw) with
      | none => simp [hparse] at h1
      | some j =>
        simp only [hparse, Option.bind_some] at h1
        exact acceptParsed_returns_obj observations .exact j pair.1 pair.2 h1
    | none =>
      rw [h1] at h
      dsimp only at h
      cases h2 : (if stripMarkdownFence (trimJsonWs raw) != trimJsonWs raw then
          (parsedValue observations (stripMarkdownFence (trimJsonWs raw))).bind
            (acceptParsed observations .fenceStripped)
        else none) with
      | some pair =>
        rw [h2] at h
        simp only [Option.some.injEq] at h
        rw [← h]
        split at h2
        · cases hparse : parsedValue observations (stripMarkdownFence (trimJsonWs raw)) with
          | none => simp [hparse] at h2
          | some j =>
            simp only [hparse, Option.bind_some] at h2
            exact acceptParsed_returns_obj observations .fenceStripped j pair.1 pair.2 h2
        · cases h2
      | none =>
        rw [h2] at h
        dsimp only at h
        cases h3 : ((cleanJsonText (stripMarkdownFence (trimJsonWs raw))).bind
            (parsedValue observations)).bind (acceptParsed observations .cleaned) with
        | some pair =>
          rw [h3] at h
          simp only [Option.some.injEq] at h
          rw [← h]
          cases hparse : (cleanJsonText (stripMarkdownFence (trimJsonWs raw))).bind
              (parsedValue observations) with
          | none => simp [hparse] at h3
          | some j =>
            simp only [hparse, Option.bind_some] at h3
            exact acceptParsed_returns_obj observations .cleaned j pair.1 pair.2 h3
        | none =>
          rw [h3] at h
          cases h

private def acceptParsed_never_unrecoverable (observations : List ParseObservation)
    (kind : HealKind) (hk : kind ≠ .unrecoverable) (j : Json) (rk : HealKind) (res : Json)
    (h : acceptParsed observations kind j = some (rk, res)) : rk ≠ .unrecoverable := by
  cases j with
  | obj fields =>
    simp only [acceptParsed, Option.some.injEq, Prod.mk.injEq] at h
    rw [← h.1]
    exact hk
  | str inner =>
    simp only [acceptParsed] at h
    cases hunwrap : unwrapObject observations 2 (.str inner) with
    | none => simp [hunwrap] at h
    | some pair =>
      simp only [hunwrap, Option.some.injEq, Prod.mk.injEq] at h
      rw [← h.1]
      split
      · decide
      · split
        · decide
        · exact hk
  | _ => simp [acceptParsed] at h

theorem healObject_unrecoverable_iff_none (observations : List ParseObservation) (raw : String) :
    (healObject observations raw).1 = .unrecoverable ↔ (healObject observations raw).2 = none := by
  unfold healObject
  dsimp only
  split
  · simp
  · cases h1 : (parsedValue observations (trimJsonWs raw)).bind (acceptParsed observations .exact) with
    | some pair =>
      simp only [Option.some_ne_none, iff_false]
      cases hparse : parsedValue observations (trimJsonWs raw) with
      | none => simp [hparse] at h1
      | some j =>
        simp only [hparse, Option.bind_some] at h1
        exact acceptParsed_never_unrecoverable observations .exact (by decide) j pair.1 pair.2 h1
    | none =>
      dsimp only
      cases h2 : (if stripMarkdownFence (trimJsonWs raw) != trimJsonWs raw then
          (parsedValue observations (stripMarkdownFence (trimJsonWs raw))).bind
            (acceptParsed observations .fenceStripped)
        else none) with
      | some pair =>
        simp only [Option.some_ne_none, iff_false]
        split at h2
        · cases hparse : parsedValue observations (stripMarkdownFence (trimJsonWs raw)) with
          | none => simp [hparse] at h2
          | some j =>
            simp only [hparse, Option.bind_some] at h2
            exact acceptParsed_never_unrecoverable observations .fenceStripped (by decide) j pair.1 pair.2 h2
        · cases h2
      | none =>
        dsimp only
        cases h3 : ((cleanJsonText (stripMarkdownFence (trimJsonWs raw))).bind
            (parsedValue observations)).bind (acceptParsed observations .cleaned) with
        | some pair =>
          simp only [Option.some_ne_none, iff_false]
          cases hparse : (cleanJsonText (stripMarkdownFence (trimJsonWs raw))).bind
              (parsedValue observations) with
          | none => simp [hparse] at h3
          | some j =>
            simp only [hparse, Option.bind_some] at h3
            exact acceptParsed_never_unrecoverable observations .cleaned (by decide) j pair.1 pair.2 h3
        | none =>
          simp

/-- Knitting theorem with `PromptAssembly.ToolArgs`: feeding `healObject` into
`normalizeArgs` always yields an object, preserving every healed object verbatim
and coercing only `.unrecoverable` inputs to `{}`. -/
theorem heal_into_tool_args_normalize_is_object (observations : List ParseObservation)
    (raw : String) :
    (PromptAssembly.normalizeArgs (Json.mkObj []) (.str (healObject observations raw).2)).IsObject :=
  PromptAssembly.normalize_isObject (Json.mkObj []) (.str (healObject observations raw).2)

theorem heal_salvages_into_tool_args (observations : List ParseObservation)
    (raw : String) (obj : Json) (h : (healObject observations raw).2 = some obj) :
    PromptAssembly.normalizeArgs (Json.mkObj []) (.str (healObject observations raw).2) =
      .object obj := by
  rw [h]
  exact PromptAssembly.normalize_salvages_str (Json.mkObj []) obj

/-- Knitting theorem with `PromptAssembly.ToolArgumentFailure`: an unhealed
syntax failure under a provider token-limit stop always classifies as
`.truncated`. -/
theorem unrecoverable_syntax_under_token_limit_is_truncated :
    PromptAssembly.ToolArgumentFailure.classify .tokenLimit .syntax = .truncated := rfl

structure HealCase where
  name : String
  raw : String
  parses : List ParseObservation

private def okParse (raw : String) (parsed : Json) : ParseObservation :=
  { raw, parsed := some parsed }

private def errParse (raw : String) : ParseObservation :=
  { raw, parsed := none }

private def pathObj (path : String) : Json :=
  Json.mkObj [("path", .str path)]

def cases : List HealCase :=
  let aObj := pathObj "a.rs"
  let aStr := "{\"path\":\"a.rs\"}"
  let doubleStr := "\"{\\\"path\\\":\\\"a.rs\\\"}\""
  let tripleStr := "\"\\\"{\\\\\\\"path\\\\\\\":\\\\\\\"a.rs\\\\\\\"}\\\"\""
  let quadStr := "\"\\\"\\\\\\\"{\\\\\\\\\\\\\\\"path\\\\\\\\\\\\\\\":\\\\\\\\\\\\\\\"a.rs\\\\\\\\\\\\\\\"}\\\\\\\"\\\"\""
  [ { name := "empty_string", raw := "", parses := [] }
  , { name := "ascii_whitespace_only", raw := "   \n\t\r  ", parses := [] }
  , { name := "unicode_nbsp_not_empty_rejected", raw := "\u00a0", parses := [errParse "\u00a0"] }
  , { name := "exact_object", raw := aStr, parses := [okParse aStr aObj] }
  , { name := "double_encoded_object", raw := doubleStr
      parses := [okParse doubleStr (.str aStr), okParse aStr aObj] }
  , { name := "triple_encoded_object_unwrapped_at_depth_2", raw := tripleStr
      parses := [okParse tripleStr (.str doubleStr), okParse doubleStr (.str aStr), okParse aStr aObj] }
  , { name := "quad_encoded_object_exceeds_depth_2_rejected", raw := quadStr
      parses := [okParse quadStr (.str tripleStr), okParse tripleStr (.str doubleStr), okParse doubleStr (.str aStr), okParse aStr aObj] }
  , { name := "markdown_json_fence", raw := "```json\n{\"path\":\"a.rs\"}\n```"
      parses := [errParse "```json\n{\"path\":\"a.rs\"}\n```", okParse aStr aObj] }
  , { name := "markdown_crlf_fence", raw := "```json\r\n{\"path\":\"a.rs\"}\r\n```"
      parses := [errParse "```json\r\n{\"path\":\"a.rs\"}\r\n```", okParse aStr aObj] }
  , { name := "markdown_inline_multiline_json_fence", raw := "```json{\"path\":\"a.rs\",\n\"n\":1}```"
      parses :=
        [ errParse "```json{\"path\":\"a.rs\",\n\"n\":1}```"
        , okParse "{\"path\":\"a.rs\",\n\"n\":1}" (Json.mkObj [("path", .str "a.rs"), ("n", .num 1)]) ] }
  , { name := "markdown_unicode_info_tag_rejected", raw := "```é\n{\"path\":\"a.rs\"}\n```"
      parses := [errParse "```é\n{\"path\":\"a.rs\"}\n```", errParse "é\n{\"path\":\"a.rs\"}"] }
  , { name := "trailing_comma_in_object", raw := "{\"path\":\"a.rs\",}"
      parses := [errParse "{\"path\":\"a.rs\",}", okParse aStr aObj] }
  , { name := "trailing_comma_with_unicode_nbsp_rejected", raw := "{\"path\":\"a.rs\",\u00a0}"
      parses := [errParse "{\"path\":\"a.rs\",\u00a0}"] }
  , { name := "bare_comma_object_rejected", raw := "{,}"
      parses := [errParse "{,}"] }
  , { name := "double_trailing_comma_rejected", raw := "{\"path\":\"a.rs\",,}"
      parses := [errParse "{\"path\":\"a.rs\",,}", errParse "{\"path\":\"a.rs\",}"] }
  , { name := "raw_control_chars_and_lone_backslash_in_string",
      raw := "{\"text\":\"line1\n\t\\d\"}"
      parses :=
        [ errParse "{\"text\":\"line1\n\t\\d\"}"
        , okParse "{\"text\":\"line1\\n\\t\\\\d\"}" (Json.mkObj [("text", .str "line1\n\t\\d")]) ] }
  , { name := "fenced_lone_backslash_and_trailing_comma",
      raw := "```json\n{\"path\":\"C:\\data\",}\n```"
      parses :=
        [ errParse "```json\n{\"path\":\"C:\\data\",}\n```"
        , errParse "{\"path\":\"C:\\data\",}"
        , okParse "{\"path\":\"C:\\\\data\"}" (Json.mkObj [("path", .str "C:\\data")]) ] }
  , { name := "stray_trailing_closer_cleaned_with_space", raw := "{\"path\":\"a.rs\"}}"
      parses := [errParse "{\"path\":\"a.rs\"}}", okParse "{\"path\":\"a.rs\"} " aObj] }
  , { name := "stray_mid_closer_never_merges_tokens", raw := "{\"n\":1]2}"
      parses := [errParse "{\"n\":1]2}", errParse "{\"n\":1 2}"] }
  , { name := "nested_mismatched_closer_closes_inner_array", raw := "{\"items\":[1,2,}"
      parses :=
        [ errParse "{\"items\":[1,2,}"
        , okParse "{\"items\":[1,2]}" (Json.mkObj [("items", .arr #[.num 1, .num 2])]) ] }
  , { name := "truncated_unclosed_brace_rejected", raw := "{\"path\":\"a.rs\""
      parses := [errParse "{\"path\":\"a.rs\""] }
  , { name := "truncated_after_comma_rejected", raw := "{\"path\":\"a.rs\","
      parses := [errParse "{\"path\":\"a.rs\","] }
  , { name := "truncated_mid_number_rejected", raw := "{\"line\":12"
      parses := [errParse "{\"line\":12"] }
  , { name := "truncated_unterminated_string_rejected", raw := "{\"path\":\"a.rs\",\"content\":\"half"
      parses := [errParse "{\"path\":\"a.rs\",\"content\":\"half"] }
  , { name := "surrogate_pair_follows_native_parser", raw := "{\"s\":\"\\uD83D\\uDE00\",}"
      parses :=
        [ errParse "{\"s\":\"\\uD83D\\uDE00\",}"
        , okParse "{\"s\":\"\\uD83D\\uDE00\"}" (Json.mkObj [("s", .str "😀")]) ] }
  , { name := "number_overflow_follows_native_parser_rejected", raw := "{\"n\":1e400}"
      parses := [errParse "{\"n\":1e400}"] }
  , { name := "top_level_array_rejected", raw := "[1, 2, 3]"
      parses := [okParse "[1, 2, 3]" (.arr #[.num 1, .num 2, .num 3])] }
  , { name := "non_json_prose_rejected", raw := "I will read src/lib.rs now."
      parses := [errParse "I will read src/lib.rs now."] } ]

end PromptAssembly.JsonSyntaxHeal
