import Proofs.Shared.Decimal

namespace Triggers.Durable

open Decimal

structure Identity where
  owner : String
  trigger : String
  collection : String
  document : String
  deriving DecidableEq, Repr

def component (value : String) : String := s!"{value.length}:{value}"

def Identity.key (id : Identity) : String :=
  component id.owner ++ component id.trigger ++ component id.collection ++ component id.document

def Identity.requestId (id : Identity) : String := "trigger-request:" ++ id.key

def Identity.sessionId (id : Identity) : String := "trigger-session:" ++ id.key

def Identity.outcomeId (id : Identity) : String := "outcome:" ++ id.key

theorem component_append_injective (a b x y : String)
    (h : component a ++ x = component b ++ y) : a = b ∧ x = y := by
  have hl := congrArg String.data h
  simp only [component, String.data_append] at hl
  simp only [toString, List.nil_append, List.append_nil] at hl
  change (Nat.toDigits 10 a.length ++ [':'] ++ a.data) ++ x.data =
    (Nat.toDigits 10 b.length ++ [':'] ++ b.data) ++ y.data at hl
  simp only [List.append_assoc, List.singleton_append, List.cons_append] at hl
  have hp := congrArg (List.takeWhile (· != ':')) hl
  rw [before_colon _ _ (repr_no_colon _), before_colon _ _ (repr_no_colon _)] at hp
  have hn := congrArg decimalValue hp
  rw [repr_value, repr_value] at hn
  have ht := List.append_cancel_left (hp ▸ hl)
  have hv := List.cons.inj ht
  have he := List.append_inj (s₁ := a.data) (s₂ := b.data) (t₁ := x.data) (t₂ := y.data) hv.2 hn
  exact ⟨String.ext he.1, String.ext he.2⟩

theorem Identity.key_injective : Function.Injective Identity.key := by
  intro a b h
  unfold Identity.key at h
  simp only [String.append_assoc] at h
  obtain ⟨ho, h⟩ := component_append_injective _ _ _ _ h
  obtain ⟨ht, h⟩ := component_append_injective _ _ _ _ h
  obtain ⟨hc, h⟩ := component_append_injective _ _ _ _ h
  have hd : a.document = b.document :=
    (component_append_injective a.document b.document "" "" (by simpa using h)).1
  cases a
  cases b
  simp_all

theorem Identity.requestId_injective : Function.Injective Identity.requestId := by
  intro a b h
  apply Identity.key_injective
  apply String.ext
  have hh := congrArg String.data h
  simp only [Identity.requestId, String.data_append] at hh
  exact List.append_cancel_left hh

theorem Identity.sessionId_injective : Function.Injective Identity.sessionId := by
  intro a b h
  apply Identity.key_injective
  apply String.ext
  have hh := congrArg String.data h
  simp only [Identity.sessionId, String.data_append] at hh
  exact List.append_cancel_left hh

theorem Identity.outcomeId_injective : Function.Injective Identity.outcomeId := by
  intro a b h
  apply Identity.key_injective
  apply String.ext
  have hh := congrArg String.data h
  simp only [Identity.outcomeId, String.data_append] at hh
  exact List.append_cancel_left hh

end Triggers.Durable
