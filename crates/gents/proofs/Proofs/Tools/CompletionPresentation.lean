import Init

namespace Tools.CompletionPresentation

private def escape (ch : Char) : String :=
  match ch with
  | '&' => "&amp;"
  | '<' => "&lt;"
  | '>' => "&gt;"
  | _ => String.singleton ch

private def white (ch : Char) : Bool :=
  let n := ch.toNat
  (9 ≤ n && n ≤ 13) || n == 32 || n == 133 || n == 160 || n == 5760 ||
    (8192 ≤ n && n ≤ 8202) || n == 8232 || n == 8233 ||
    n == 8239 || n == 8287 || n == 12288

private def pieces : List Char → Bool → Bool → List String
  | [], _, _ => []
  | ch :: rest, started, gap =>
    if white ch then pieces rest started started
    else ((if gap then " " else "") ++ escape ch) :: pieces rest true false

private def takeWithin : Nat → List String → List String
  | _, [] => []
  | bytes, piece :: rest =>
    if piece.utf8ByteSize ≤ bytes then
      piece :: takeWithin (bytes - piece.utf8ByteSize) rest
    else []

private def usedBytes (pieces : List String) : Nat :=
  (pieces.map String.utf8ByteSize).sum

private theorem takeWithin_bounded (bytes : Nat) (pieces : List String) :
    usedBytes (takeWithin bytes pieces) ≤ bytes := by
  induction pieces generalizing bytes with
  | nil => simp [takeWithin, usedBytes]
  | cons piece rest ih =>
    simp only [takeWithin]
    split
    next fits =>
      have restFits := ih (bytes - piece.utf8ByteSize)
      simp only [usedBytes, List.map_cons, List.sum_cons] at *
      omega
    next => simp [usedBytes]

/-- The result budget counts sent UTF-8 bytes, including escape spellings and a
truncation marker. Whole escaped characters and their separating spaces stay
together. Reserve marker space only if the full normalized result overflows. -/
def result (raw : String) (bytes : Nat) : String :=
  let fragments := pieces raw.toList false false
  if usedBytes fragments ≤ bytes then String.join fragments
  else
    let mark := min bytes 3
    String.join (takeWithin (bytes - mark) fragments) ++
      String.mk (List.replicate mark '.')

private def providerFragment (ch : Char) : String :=
  match ch with
  | '"' => "\\\""
  | '\\' => "\\\\"
  | '\t' => "\\t"
  | '\n' => "\\n"
  | '\r' => "\\r"
  | _ =>
    if ch.toNat == 8 then "\\b"
    else if ch.toNat == 12 then "\\f"
    else if ch.toNat < 32 then "\\u0000"
    else escape ch

structure ProviderAnswer where
  answer : String
  truncated : Bool

/-- The provider sees JSON inside XML. Count the encoded answer value without
its surrounding quotes, preserving whole source characters and reporting
truncation separately from the answer. -/
def providerAnswer (raw : String) (bytes : Nat) : ProviderAnswer :=
  let chars := raw.toList
  let count := (takeWithin bytes (chars.map providerFragment)).length
  ⟨String.mk (chars.take count), count < chars.length⟩

end Tools.CompletionPresentation
