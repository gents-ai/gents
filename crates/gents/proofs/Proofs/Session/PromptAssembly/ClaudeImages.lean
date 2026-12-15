import Proofs.Shared.Basic

/-!
# Claude's image limits

Anthropic's Messages API refuses a whole request over its image limits: 8000 px
per side, 2000 px per side once a request carries more than 20 images, and 100
images. History is replayed every turn, so a refused request would fail every
later turn too. The body omits images instead and tells the model which and
why. User attachments and tool-result images count alike, newest first, so the
current turn's images are the last omitted.
-/

namespace PromptAssembly.ClaudeImages

inductive Origin where
  | tool
  | user
  deriving DecidableEq, Repr

/-- An image in request order. An image whose header cannot be read (a URL
source) is sized 0×0 and still counts. -/
structure RequestImage where
  origin : Origin
  width : Nat
  height : Nat
  deriving DecidableEq, Repr

def RequestImage.side (image : RequestImage) : Nat := max image.width image.height

def maxSide : Nat := 8000
def manyImages : Nat := 20
def manyMaxSide : Nat := 2000
def maxImages : Nat := 100

inductive Omission where
  | tooLarge (width height : Nat)
  | tooLargeForMany (width height : Nat)
  | manyWithLarge
  | tooMany
  deriving DecidableEq, Repr

structure Kept where
  count : Nat
  large : Bool
  deriving DecidableEq, Repr

def omission (kept : Kept) (image : RequestImage) : Option Omission :=
  if kept.count = maxImages then some .tooMany
  else if image.side > maxSide then some (.tooLarge image.width image.height)
  else if kept.count ≥ manyImages ∧ image.side > manyMaxSide then
    some (.tooLargeForMany image.width image.height)
  else if kept.count ≥ manyImages ∧ kept.large then some .manyWithLarge
  else none

def keep (kept : Kept) (image : RequestImage) : Kept :=
  ⟨kept.count + 1, kept.large || decide (image.side > manyMaxSide)⟩

def omitNewestFirst : Kept → List RequestImage → List (Option Omission)
  | _, [] => []
  | kept, image :: older =>
      match omission kept image with
      | some reason => some reason :: omitNewestFirst kept older
      | none => none :: omitNewestFirst (keep kept image) older

def omissions (images : List RequestImage) : List (Option Omission) :=
  (omitNewestFirst ⟨0, false⟩ images.reverse).reverse

/-- The model's next step: a tool can be called again, a user can attach again. -/
def Origin.smaller : Origin → String
  | .tool => "ask the tool for a smaller view"
  | .user => "ask the user for a smaller image"

def Origin.again : Origin → String
  | .tool => "ask the tool again to see it"
  | .user => "ask the user to attach it again"

def note (origin : Origin) : Omission → String
  | .tooLarge w h =>
      s!"[image omitted: {w}×{h} px exceeds Claude's {maxSide} px limit; {origin.smaller}]"
  | .tooLargeForMany w h =>
      s!"[image omitted: {w}×{h} px exceeds Claude's {manyMaxSide} px limit for requests with more than {manyImages} images; {origin.smaller}]"
  | .manyWithLarge =>
      s!"[image omitted: a Claude request with an image over {manyMaxSide} px carries at most {manyImages} images and later ones were kept; {origin.again}]"
  | .tooMany =>
      s!"[image omitted: a Claude request carries at most {maxImages} images and later ones were kept; {origin.again}]"

/-- Each image's note in request order; `none` sends the image. -/
def notes (images : List RequestImage) : List (Option String) :=
  (images.zip (omissions images)).map fun (image, reason) => reason.map (note image.origin)

private theorem omitNewestFirst_keeps_at_most (kept : Kept) (images : List RequestImage)
    (h : kept.count ≤ maxImages) :
    kept.count + ((omitNewestFirst kept images).filter Option.isNone).length ≤ maxImages := by
  induction images generalizing kept with
  | nil => simpa [omitNewestFirst]
  | cons image older ih =>
    cases hd : omission kept image with
    | some reason => simpa [omitNewestFirst, hd] using ih kept h
    | none =>
      have hne : kept.count ≠ maxImages := by
        intro heq
        simp [omission, heq] at hd
      have hk := ih (keep kept image) (by simp only [keep]; omega)
      simp only [omitNewestFirst, hd, List.filter_cons, Option.isNone_none, if_true,
        List.length_cons, keep] at hk ⊢
      omega

theorem at_most_max_images_sent (images : List RequestImage) :
    ((omissions images).filter Option.isNone).length ≤ maxImages := by
  have := omitNewestFirst_keeps_at_most ⟨0, false⟩ images.reverse (by decide)
  simpa [omissions, List.filter_reverse] using this

/-- The newest image, the current turn's last attachment or tool result, is
sent unless it alone exceeds Claude's per-side limit. -/
theorem newest_image_sent (older : List RequestImage) (newest : RequestImage)
    (h : newest.side ≤ maxSide) :
    (omissions (older ++ [newest])).getLast? = some none := by
  have hnone : omission ⟨0, false⟩ newest = none := by
    simp [omission, maxImages, manyImages]
    omega
  simp [omissions, omitNewestFirst, hnone]

end PromptAssembly.ClaudeImages
