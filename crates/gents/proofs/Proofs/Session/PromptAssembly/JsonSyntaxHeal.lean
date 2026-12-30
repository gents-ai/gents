import Lean

namespace PromptAssembly.JsonSyntaxHeal
open Lean

/-!
Deterministic JSON syntax healer for malformed top-level tool-call arguments
(`healObject`/`cases`).

Models (especially local open-weight models) occasionally emit tool-call
arguments wrapped in markdown fences, double-encoded as a JSON string, with
unescaped control characters inside string literals, trailing commas, stray
closing delimiters, or a missing closing brace/bracket.

Safety invariant: unterminated string literals (`inStr = true` at EOF, typical
of `max_tokens` truncation mid-file-write) are NEVER closed and always fail
closed as `.unrecoverable`, so downstream reports `ArgumentInvalid` instead of
executing a truncated mutation. Only JSON objects are accepted at top level.
-/

inductive HealKind where
  | exact
  | empty
  | unwrappedString
  | fenceStripped
  | balanced
  | unrecoverable
  deriving BEq, DecidableEq, Repr

def healKindName : HealKind → String
  | .exact => "exact"
  | .empty => "empty"
  | .unwrappedString => "unwrappedString"
  | .fenceStripped => "fenceStripped"
  | .balanced => "balanced"
  | .unrecoverable => "unrecoverable"

private def isInfoChar (c : Char) : Bool :=
  c.isAlphanum || c == '_' || c == '-' || c == '.'

def stripMarkdownFence (s : String) : String :=
  let trimmed := s.trim
  let withoutOpen :=
    if trimmed.startsWith "```" then
      let rest := trimmed.drop 3
      match rest.splitOn "\n" with
      | first :: second :: more =>
        let info := first.trim
        if info.isEmpty || info.toList.all isInfoChar then
          "\n".intercalate (second :: more)
        else
          rest
      | _ =>
        if rest.startsWith "json" then rest.drop 4
        else if rest.startsWith "JSON" then rest.drop 4
        else rest
    else
      trimmed
  let withoutOpen := withoutOpen.trim
  let withoutClose :=
    if withoutOpen.endsWith "```" then
      withoutOpen.dropRight 3
    else
      withoutOpen
  withoutClose.trim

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
  else
    let n := c.toNat
    ['\\', 'u', '0', '0', hexDigit (n / 16), hexDigit (n % 16)]

private def dropLeadingWhitespaceRev : List Char → List Char
  | c :: rest => if c.isWhitespace then dropLeadingWhitespaceRev rest else c :: rest
  | [] => []

private def trimTrailingCommaRev (revOut : List Char) : List Char :=
  match dropLeadingWhitespaceRev revOut with
  | ',' :: rest => dropLeadingWhitespaceRev rest
  | other => other

private def popUntil (target : Char) : List Char → List Char → List Char × List Char
  | [], revOut => ([], revOut)
  | top :: rest, revOut =>
    if top == target then (rest, top :: revOut)
    else popUntil target rest (top :: revOut)

private def closeAndCleanGo (inStr esc : Bool) (stack revOut : List Char) :
    List Char → Option String
  | [] =>
    if inStr then
      none
    else
      let cleaned := trimTrailingCommaRev revOut
      let closed := stack.foldl (fun acc c => c :: acc) cleaned
      some (String.mk closed.reverse)
  | c :: rest =>
    if inStr then
      if esc then
        closeAndCleanGo true false stack (c :: revOut) rest
      else if c == '\\' then
        closeAndCleanGo true true stack (c :: revOut) rest
      else if c == '"' then
        closeAndCleanGo false false stack (c :: revOut) rest
      else if c.toNat < 0x20 then
        let escaped := (escapeControl c).reverse ++ revOut
        closeAndCleanGo true false stack escaped rest
      else
        closeAndCleanGo true false stack (c :: revOut) rest
    else
      match c with
      | '"' => closeAndCleanGo true false stack ('"' :: revOut) rest
      | '{' => closeAndCleanGo false false ('}' :: stack) ('{' :: revOut) rest
      | '[' => closeAndCleanGo false false (']' :: stack) ('[' :: revOut) rest
      | '}' | ']' =>
        let cleaned := trimTrailingCommaRev revOut
        match stack with
        | top :: tail =>
          if top == c then
            closeAndCleanGo false false tail (c :: cleaned) rest
          else if stack.contains c then
            let (stack', revOut') := popUntil c stack cleaned
            closeAndCleanGo false false stack' revOut' rest
          else
            closeAndCleanGo false false stack cleaned rest
        | [] =>
          closeAndCleanGo false false [] cleaned rest
      | _ => closeAndCleanGo false false stack (c :: revOut) rest

/-- Structural JSON cleaner: escapes raw control characters inside strings,
strips trailing commas before `}`/`]` and at EOF, closes missing `}`/`]` when
all strings are terminated, and drops stray unmatched closers. Returns `none`
if EOF occurs inside an unterminated string literal. -/
def closeAndClean (s : String) : Option String :=
  closeAndCleanGo false false [] [] s.toList

private def parseObjectOrStr (s : String) : Option Json :=
  match Json.parse s with
  | .ok j => some j
  | .error _ => none

private def unwrapObject : Nat → Json → Option Json
  | 0, .obj fields => some (.obj fields)
  | 0, _ => none
  | _ + 1, .obj fields => some (.obj fields)
  | depth + 1, .str inner =>
    let trimmed := inner.trim
    if !(trimmed.startsWith "{" || trimmed.startsWith "```") then
      none
    else
      let stripped := stripMarkdownFence trimmed
      let parsed :=
        match parseObjectOrStr stripped with
        | some j => some j
        | none =>
          match closeAndClean stripped with
          | some fixed => parseObjectOrStr fixed
          | none => none
      match parsed with
      | some next => unwrapObject depth next
      | none => none
  | _, _ => none

private def acceptParsed (kind : HealKind) (j : Json) : Option (HealKind × Json) :=
  match j with
  | .obj fields => some (kind, .obj fields)
  | .str _ =>
    match unwrapObject 2 j with
    | some obj => some (if kind == .exact then .unwrappedString else kind, obj)
    | none => none
  | _ => none

/-- Deterministic top-level tool-argument object healing ladder:
1. Empty/whitespace -> `.empty`, `{}`.
2. Strict JSON object (or bounded 2-level encoded JSON string -> `.unwrappedString`).
3. Markdown fence strip (`stripMarkdownFence`) -> `.fenceStripped`.
4. Structural cleanup (`closeAndClean`, refusing unterminated strings) -> `.balanced`.
5. Otherwise `.unrecoverable`, `none`. -/
def healObject (raw : String) : HealKind × Option Json :=
  let s := raw.trim
  if s.isEmpty then
    (.empty, some (Json.mkObj []))
  else
    match parseObjectOrStr s |>.bind (acceptParsed .exact) with
    | some (k, obj) => (k, some obj)
    | none =>
      let s2 := stripMarkdownFence s
      let fenced :=
        if s2 != s then
          parseObjectOrStr s2 |>.bind (acceptParsed .fenceStripped)
        else
          none
      match fenced with
      | some (k, obj) => (k, some obj)
      | none =>
        match closeAndClean s2 |>.bind parseObjectOrStr |>.bind (acceptParsed .balanced) with
        | some (k, obj) => (k, some obj)
        | none => (.unrecoverable, none)

private theorem unwrapObject_returns_obj (depth : Nat) (j res : Json)
    (h : unwrapObject depth j = some res) :
    ∃ fields, res = .obj fields := by
  induction depth generalizing j with
  | zero =>
    cases j with
    | obj fields =>
      simp only [unwrapObject, Option.some.injEq] at h
      exact ⟨fields, h.symm⟩
    | _ => simp [unwrapObject] at h
  | succ d ih =>
    cases j with
    | obj fields =>
      simp only [unwrapObject, Option.some.injEq] at h
      exact ⟨fields, h.symm⟩
    | str inner =>
      unfold unwrapObject at h
      dsimp only at h
      split at h
      · cases h
      · split at h
        · exact ih _ h
        · cases h
    | _ => simp [unwrapObject] at h

private theorem acceptParsed_returns_obj (kind : HealKind) (j : Json) (rk : HealKind) (res : Json)
    (h : acceptParsed kind j = some (rk, res)) :
    ∃ fields, res = .obj fields := by
  cases j with
  | obj fields =>
    simp only [acceptParsed, Option.some.injEq, Prod.mk.injEq] at h
    exact ⟨fields, h.2.symm⟩
  | str inner =>
    simp only [acceptParsed] at h
    cases hunwrap : unwrapObject 2 (.str inner) with
    | none => simp [hunwrap] at h
    | some obj =>
      simp only [hunwrap, Option.some.injEq, Prod.mk.injEq] at h
      rw [← h.2]
      exact unwrapObject_returns_obj 2 (.str inner) obj hunwrap
  | _ => simp [acceptParsed] at h

theorem healObject_returns_only_objects (raw : String) (res : Json)
    (h : (healObject raw).2 = some res) :
    ∃ fields, res = .obj fields := by
  unfold healObject at h
  dsimp only at h
  split at h
  · simp only [Option.some.injEq] at h
    exact ⟨_, h.symm⟩
  · cases h1 : (parseObjectOrStr raw.trim).bind (acceptParsed .exact) with
    | some pair =>
      rw [h1] at h
      simp only [Option.some.injEq] at h
      rw [← h]
      cases hparse : parseObjectOrStr raw.trim with
      | none => simp [hparse] at h1
      | some j =>
        simp only [hparse, Option.bind_some] at h1
        exact acceptParsed_returns_obj .exact j pair.1 pair.2 h1
    | none =>
      rw [h1] at h
      dsimp only at h
      cases h2 : (if stripMarkdownFence raw.trim != raw.trim then
          (parseObjectOrStr (stripMarkdownFence raw.trim)).bind (acceptParsed .fenceStripped)
        else none) with
      | some pair =>
        rw [h2] at h
        simp only [Option.some.injEq] at h
        rw [← h]
        split at h2
        · cases hparse : parseObjectOrStr (stripMarkdownFence raw.trim) with
          | none => simp [hparse] at h2
          | some j =>
            simp only [hparse, Option.bind_some] at h2
            exact acceptParsed_returns_obj .fenceStripped j pair.1 pair.2 h2
        · cases h2
      | none =>
        rw [h2] at h
        dsimp only at h
        cases h3 : ((closeAndClean (stripMarkdownFence raw.trim)).bind parseObjectOrStr).bind
            (acceptParsed .balanced) with
        | some pair =>
          rw [h3] at h
          simp only [Option.some.injEq] at h
          rw [← h]
          cases hparse : (closeAndClean (stripMarkdownFence raw.trim)).bind parseObjectOrStr with
          | none => simp [hparse] at h3
          | some j =>
            simp only [hparse, Option.bind_some] at h3
            exact acceptParsed_returns_obj .balanced j pair.1 pair.2 h3
        | none =>
          rw [h3] at h
          cases h

theorem closeAndClean_rejects_unterminated_string_example :
    closeAndClean "{\"path\":\"a.rs\",\"content\":\"fn main() {" = none := by
  native_decide

structure HealCase where
  name : String
  raw : String
  deriving Repr

def cases : List HealCase :=
  [ { name := "empty_string", raw := "" }
  , { name := "whitespace_only", raw := "   \n\t  " }
  , { name := "exact_object", raw := "{\"path\":\"src/lib.rs\",\"line\":42}" }
  , { name := "double_encoded_object", raw := "\"{\\\"path\\\":\\\"src/lib.rs\\\"}\"" }
  , { name := "triple_encoded_object", raw := "\"\\\"{\\\\\\\"path\\\\\\\":\\\\\\\"a.rs\\\\\\\"}\\\"\"" }
  , { name := "markdown_json_fence", raw := "```json\n{\"path\":\"a.rs\"}\n```" }
  , { name := "markdown_plain_fence", raw := "```\n{\"path\":\"a.rs\"}\n```" }
  , { name := "markdown_inline_json_fence", raw := "```json{\"path\":\"a.rs\"}```" }
  , { name := "trailing_comma_in_object", raw := "{\"path\":\"a.rs\",}" }
  , { name := "trailing_comma_in_nested_array", raw := "{\"items\":[1,2,],}" }
  , { name := "raw_newline_and_tab_in_string", raw := "{\"text\":\"line1\n\tline2\"}" }
  , { name := "missing_closing_brace", raw := "{\"path\":\"a.rs\",\"flags\":[\"x\"" }
  , { name := "stray_extra_closing_brace", raw := "{\"path\":\"a.rs\"}}" }
  , { name := "fenced_with_trailing_comma_and_missing_brace",
      raw := "```json\n{\"path\":\"a.rs\", \"nested\":{\"k\":1,\n```" }
  , { name := "unterminated_string_rejected",
      raw := "{\"path\":\"a.rs\",\"content\":\"half written file" }
  , { name := "unterminated_escape_in_string_rejected",
      raw := "{\"path\":\"a.rs\",\"content\":\"abc\\" }
  , { name := "top_level_array_rejected", raw := "[1, 2, 3]" }
  , { name := "top_level_scalar_rejected", raw := "42" }
  , { name := "non_json_prose_rejected", raw := "I will read src/lib.rs now." }
  , { name := "single_quoted_keys_rejected", raw := "{'path': 'a.rs'}" } ]

end PromptAssembly.JsonSyntaxHeal
