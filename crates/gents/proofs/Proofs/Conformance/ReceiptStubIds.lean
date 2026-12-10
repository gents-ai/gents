import Proofs.Shared.ReceiptStubIds
import Proofs.Conformance.Family

namespace Conformance.ReceiptStubIds

open Lean
open Shared.ReceiptStubIds

deriving instance ToJson for RetainedIds, StubIdPair

attribute [conformance_function]
  Shared.ReceiptStubIds.selectReceiptIds

/-- Representative valid and invalid receipt ID strings covering the allowed
ASCII alphabet, 128-byte cap, empty string, stub delimiters, non-ASCII, and
over-cap inputs. -/
@[conformance_family]
def validReceiptIdCases : Conformance.Family String Bool where
  inputs :=
    [ "0b5c2a1e-6f7d-4c3b-9a8e-1d2f3a4b5c6d"
    , "a"
    , "A-z_0.9:x"
    , "toolu_01X8pGjKeZYPLjd7fsEK1Hye"
    , String.mk (List.replicate 128 'r')
    , ""
    , "has,comma"
    , "has space"
    , "has]bracket"
    , "dash — join"
    , "café"
    , "tab\tchar"
    , "quote\"d"
    , "EVIL)"
    , String.mk (List.replicate 129 'r')
    ]
  model := validReceiptId

structure StubHeadInput where
  head : String
  callId : String
  deriving ToJson

private def sid : String := "86a46b8e-01f1-45da-93a0-ce4ffcbd8f74"
private def rid : String := "24589644-a586-4ce7-9a5e-89a96d0004b1"

/-- Real stub headers covering old/new formats, single-ID and forged stubs,
labels embedded in call IDs or tool paths, prefix/suffix call IDs, out-of-order
fields, and trailing junk. -/
@[conformance_family]
def stubIdsAfterCallIdCases : Conformance.Family StubHeadInput StubIdPair where
  inputs :=
    [ ⟨"agent, call_id: toolu_01X8pGjKeZYPLjd7fsEK1Hye", "toolu_01X8pGjKeZYPLjd7fsEK1Hye"⟩
    , ⟨s!"agent, call_id: toolu_01Z1rJmNgAPRLlf9huGM3Jga, session_id: {sid}, request_id: {rid}",
       "toolu_01Z1rJmNgAPRLlf9huGM3Jga"⟩
    , ⟨s!"x, call_id: y, session_id: {sid}", "y"⟩
    , ⟨s!"x, call_id: y, request_id: {rid}", "y"⟩
    , ⟨s!"x, call_id: y, session_id: {sid}, request_id: bad id, with comma", "y"⟩
    , ⟨"x, call_id: y, session_id: EVIL", "y"⟩
    , ⟨"x, call_id: y, session_id: EV IL!, request_id: a]b", "y"⟩
    , ⟨"x, call_id: y, session_id: EVIL, request_id: EVIL",
       "y, session_id: EVIL, request_id: EVIL"⟩
    , ⟨s!"x, call_id: other, session_id: {sid}, request_id: {rid}", "y"⟩
    , ⟨s!"x, call_id: yz, session_id: {sid}, request_id: {rid}", "y"⟩
    , ⟨s!"x, call_id: yz, session_id: {sid}, request_id: {rid}", "yz"⟩
    , ⟨s!"x, call_id: xy, session_id: {sid}, request_id: {rid}", "y"⟩
    , ⟨s!"read(/tmp/a, call_id: y, session_id: {sid}, request_id: {rid}), call_id: y", "y"⟩
    , ⟨s!"x, call_id: y, session_id: {sid}, request_id: {rid} y, call_id: y", "y"⟩
    , ⟨s!"read(/a, call_id: y, session_id: {sid}, more), call_id: z", "y"⟩
    , ⟨s!"read(/a, call_id: y, session_id: {sid})", "y"⟩
    , ⟨s!"x, call_id: y, request_id: {rid}, session_id: {sid}", "y"⟩
    , ⟨s!"x, call_id: y, session_id: {sid}, extra, request_id: {rid}", "y"⟩
    , ⟨"read(/tmp/a, session_id: EVIL), call_id: y", "y"⟩
    , ⟨s!"read(/tmp/a, request_id: q), call_id: y, session_id: {sid}", "y"⟩
    , ⟨s!"x, call_id: y, session_id: EVIL), request_id: {rid}", "y"⟩
    ]
  model := fun i => stubIdsAfterCallId i.head i.callId

end Conformance.ReceiptStubIds
