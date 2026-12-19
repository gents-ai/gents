import Proofs.Shared.TextNormalization

/-! A hands-free voice conversation (gents#4655), owned by `gents-voice`. The
microphone stays open while the agent speaks. A voiced run becomes the user's
speech only when it passes the echo gate; a pause ends the user's turn; the
user talking over the agent pauses the reply, and hushes it and stops the
agent's turn only once their words are heard, so after a cough the reply plays
on where it paused; a tool approval is asked aloud and the user's next words
answer it. Audio
capture, echo cancellation, voice activity detection, transcription and
speech synthesis are premises: the model sees only their outcomes. -/

namespace Voice

/-- Whether the user's own speech can be told from the agent's. -/
inductive Playback where
  /-- Nothing has played within the echo guard: a voiced run is the user. -/
  | silent
  /-- Speech is playing, or stopped within the echo guard: a voiced run may be
  the speaker heard through the microphone. -/
  | playing
  deriving DecidableEq, Repr

/-- How long the current voiced run has lasted. -/
inductive Run where
  /-- Shorter than the confirmation span. -/
  | brief
  /-- At least the confirmation span. -/
  | confirmed
  deriving DecidableEq, Repr

/-- Echo gate. External premise: the media host cancels most of the speaker's
echo, and what remains arrives as short voiced runs. Decision: over silence any
voiced run is the user; while speech plays only a confirmed run is. -/
def userSpeaks : Playback → Run → Bool
  | .silent, _ => true
  | .playing, .brief => false
  | .playing, .confirmed => true

/-- How long the user has been silent since their last voiced run. -/
inductive Pause where
  /-- Shorter than the quick pause. -/
  | short
  /-- At least the quick pause, shorter than the full pause. -/
  | quick
  /-- At least the full pause. -/
  | full
  deriving DecidableEq, Repr

/-- What the speculative transcript of the turn so far says about its end. -/
inductive Ending where
  /-- No transcript yet for the current speech run. -/
  | unknown
  /-- The transcript trails off or does not end a sentence. -/
  | open
  /-- The transcript is empty (noise) or ends a sentence with `.`, `?` or `!`
  without trailing off. -/
  | closed
  deriving DecidableEq, Repr

/-- Non-ASCII whitespace and Unicode/CJK punctuation that split words without
becoming part of them (such as `はい。` or `いいえ！`). -/
def nonAsciiSeparator (c : Char) : Bool :=
  TextNormalization.objectiveWhitespace c ||
    ['。', '、', '！', '？', '．', '，', '；', '：', '・',
     '「', '」', '『', '』', '（', '）',
     '…', '—', '–', '“', '”', '‘',
     '¡', '¿', '«', '»'].contains c

/-- The words of a transcript: ASCII letters lowered, `’` read as `'`, and
anything but letters, digits, `'` and non-ASCII word characters splitting words. -/
def words (text : String) : List String :=
  let kept := text.toList.map fun c =>
    let c := if c == '’' then '\'' else c.toLower
    if c.isAlphanum || c == '\'' || (c.val > 127 && !nonAsciiSeparator c) then c else ' '
  (String.mk kept).splitOn " " |>.filter (!·.isEmpty)

/-- A transcript ending in one of these trails off, however it is punctuated:
transcription closes nearly every pause with a period. -/
def trailingWords : List String :=
  [ "and", "or", "but", "because", "um", "uh", "like", "the", "a", "an", "to", "of", "with", "if"
  , "then", "maybe", "that", "which", "i", "i'm", "we", "my", "your", "is", "are", "was", "for"
  , "just" ]

private def trimRightChars (cs : List Char) : List Char :=
  (cs.reverse.dropWhile TextNormalization.objectiveWhitespace).reverse

private def trimChars (cs : List Char) : List Char :=
  trimRightChars (cs.dropWhile TextNormalization.objectiveWhitespace)

/-- Whether `text` stops mid-thought: on a trailing word, an ellipsis, a comma
or a dash. -/
def trailsOff (text : String) : Bool :=
  let trimmedChars := trimRightChars text.toList
  let trimmed := String.mk trimmedChars
  if trimmed.endsWith "..." ||
      match trimmedChars.getLast? with
      | some '…' | some ',' | some '-' | some '—' => true
      | _ => false then
    true
  else
    match (words trimmed).getLast? with
    | some word => trailingWords.contains word
    | none => false

/-- How a returned transcript ends for `turnEnds`. An empty or blank transcript
is `closed` so a quick pause ends a noise turn at once rather than waiting for
the full pause (unlike `unknown`, which means no transcript has returned yet).
A transcript that trails off is `open` even when transcription added a period;
otherwise `.`, `?` or `!` closes it and anything else leaves it `open`. -/
def endingOf (text : String) : Ending :=
  let trimmedChars := trimChars text.toList
  if trimmedChars.isEmpty then
    .closed
  else if trailsOff (String.mk trimmedChars) then
    .open
  else
    match trimmedChars.getLast? with
    | some '.' | some '?' | some '!' => .closed
    | _ => .open

theorem blank_transcript_is_closed : endingOf "" = .closed := rfl

theorem ending_of_is_never_unknown (text : String) : endingOf text ≠ .unknown := by
  dsimp only [endingOf]
  split
  · decide
  · split
    · decide
    · split <;> decide

/-- End of turn. The turn so far is transcribed once a quick pause passes; a
turn whose transcript ends a sentence ends then, any other at the full
pause. -/
def turnEnds : Pause → Ending → Bool
  | .short, _ => false
  | .quick, .closed => true
  | .quick, _ => false
  | .full, _ => true

/-- Where the conversation is. -/
inductive Phase where
  /-- Waiting for the user. -/
  | listening
  /-- The user is speaking a turn. -/
  | hearing
  /-- The agent's turn runs and has nothing to say yet. -/
  | thinking
  /-- The agent's reply is playing. -/
  | speaking
  /-- An approval question was asked. -/
  | asking
  /-- The user is speaking the answer to the approval question. -/
  | answering
  /-- The user speaks over the agent's turn, which runs on until their words
  are heard. -/
  | interjecting
  deriving DecidableEq, Repr

/-- What the engine observed. -/
inductive Event where
  /-- A voiced run passed the echo gate. -/
  | speech
  /-- The pause ended the user's turn and the turn has words. -/
  | words
  /-- The pause ended the user's turn and transcription found no words. -/
  | noise
  /-- The agent's reply has a sentence ready to say. -/
  | sentence
  /-- The agent's turn ended and everything it said has played. -/
  | done
  /-- The agent's turn waits on a tool approval. -/
  | approval
  /-- The approval question's audio has reached the speaker. -/
  | question
  /-- The answer was understood and submitted. -/
  | understood
  /-- The answer was neither yes nor no, or submitting it failed. -/
  | misheard
  /-- The approval was answered elsewhere or expired. -/
  | settled
  /-- The reply's chunk reached its bound and more of it is still coming. -/
  | rest
  /-- The user asked for the kept rest of the reply. -/
  | resume
  /-- The answer was not about the offer: it is a new user turn. -/
  | newTurn
  /-- A typed turn was already submitted for this conversation. -/
  | typedTurn
  deriving DecidableEq, Repr

/-- What the engine does. -/
inductive Action where
  /-- Fade playback out and keep the rest of the reply queued. -/
  | pause
  /-- Stop playback now, paused or not. What the user heard of a hushed reply goes into the
  next turn's cut-off note. -/
  | hush
  /-- Stop the agent's turn. -/
  | interrupt
  /-- Send the user's words as a turn. -/
  | send
  /-- Read the user's words as the answer to the approval. -/
  | answer
  /-- Queue the sentence behind what is already playing. -/
  | say
  /-- Ask the approval question aloud once prior reply speech has finished. -/
  | ask
  /-- Keep the sentence until the user's interjection ends. -/
  | hold
  /-- The interjection was noise: play on what was paused, say what was held,
  ask the approval the turn waits on, or end a turn that finished meanwhile. -/
  | release
  /-- Say the chunk was long and ask whether to hear the rest; the rest is kept. -/
  | offer
  deriving DecidableEq, Repr

structure Transition where
  phase : Phase
  actions : List Action
  deriving DecidableEq, Repr

/-- One step of the conversation. Speech over the agent's reply pauses it; the
words of that speech hush the reply, stop the turn and are sent, and noise
lets the reply play on.
Speech over an approval question answers it and leaves the waiting turn
running. A chunk that reaches its bound is offered and its rest kept, so a long
reply never traps the user in it; the answer is read by `answered`, a yes
resuming the kept sentences without a new turn and anything else sending a new
one. A typed turn was already sent when it arrives, so it is never sent again;
it hushes and stops whatever the conversation was doing and follows its reply.
An event a phase does not expect leaves it unchanged. -/
def step : Phase → Event → Transition
  | .listening, .speech => ⟨.hearing, []⟩
  | .hearing, .words => ⟨.thinking, [.send]⟩
  | .hearing, .noise => ⟨.listening, []⟩
  | .thinking, .speech => ⟨.interjecting, []⟩
  | .thinking, .sentence => ⟨.speaking, [.say]⟩
  | .thinking, .done => ⟨.listening, []⟩
  | .thinking, .approval => ⟨.thinking, [.ask]⟩
  | .thinking, .rest => ⟨.thinking, [.offer]⟩
  | .thinking, .question => ⟨.asking, []⟩
  | .speaking, .speech => ⟨.interjecting, [.pause]⟩
  | .speaking, .sentence => ⟨.speaking, [.say]⟩
  | .speaking, .done => ⟨.listening, []⟩
  | .speaking, .approval => ⟨.speaking, [.ask]⟩
  | .speaking, .rest => ⟨.speaking, [.offer]⟩
  | .speaking, .question => ⟨.asking, []⟩
  | .asking, .approval => ⟨.thinking, [.hush, .ask]⟩
  | .asking, .speech => ⟨.answering, [.hush]⟩
  | .asking, .settled => ⟨.thinking, [.hush]⟩
  | .asking, .done => ⟨.thinking, []⟩
  | .answering, .words => ⟨.answering, [.answer]⟩
  | .answering, .noise => ⟨.asking, [.ask]⟩
  | .answering, .understood => ⟨.thinking, []⟩
  | .answering, .resume => ⟨.speaking, [.say]⟩
  | .answering, .newTurn => ⟨.thinking, [.interrupt, .send]⟩
  | .answering, .misheard => ⟨.asking, [.ask]⟩
  | .answering, .settled => ⟨.thinking, []⟩
  | .answering, .approval => ⟨.thinking, [.hush, .ask]⟩
  | .answering, .rest => ⟨.thinking, [.offer]⟩
  | .interjecting, .words => ⟨.thinking, [.hush, .interrupt, .send]⟩
  | .interjecting, .noise => ⟨.thinking, [.release]⟩
  | .interjecting, .sentence => ⟨.interjecting, [.hold]⟩
  | .listening, .typedTurn => ⟨.thinking, []⟩
  | .hearing, .typedTurn => ⟨.thinking, []⟩
  | .thinking, .typedTurn => ⟨.thinking, [.hush, .interrupt]⟩
  | .speaking, .typedTurn => ⟨.thinking, [.hush, .interrupt]⟩
  | .asking, .typedTurn => ⟨.thinking, [.hush, .interrupt]⟩
  | .answering, .typedTurn => ⟨.thinking, [.hush, .interrupt]⟩
  | .interjecting, .typedTurn => ⟨.thinking, [.hush, .interrupt]⟩
  | phase, _ => ⟨phase, []⟩

theorem speech_over_a_reply_pauses_it :
    step .speaking .speech = ⟨.interjecting, [.pause]⟩ := rfl

/-- Over an interjection only the user's heard words or a typed turn drop the
reply; a sound that turns out to be noise never does. -/
theorem only_words_or_a_typed_turn_hush_an_interjection (event : Event)
    (h : .hush ∈ (step .interjecting event).actions) :
    event = .words ∨ event = .typedTurn := by
  cases event <;> simp_all [step]

theorem noise_resumes_the_reply : step .interjecting .noise = ⟨.thinking, [.release]⟩ := rfl

theorem only_words_or_a_typed_turn_stop_the_turn (phase : Phase) (event : Event)
    (h : .interrupt ∈ (step phase event).actions) :
    (phase = .interjecting ∧ event = .words)
      ∨ (phase = .answering ∧ event = .newTurn)
      ∨ event = .typedTurn := by
  cases phase <;> cases event <;> simp_all [step]

/-- A yes or a no answers the approval without stopping the turn that waits on
it; only words that are no answer at all are a new turn, and that one stops it. -/
theorem an_answer_never_stops_the_waiting_turn (phase : Phase) (event : Event)
    (h : .answer ∈ (step phase event).actions) :
    .interrupt ∉ (step phase event).actions := by
  cases phase <;> cases event <;> simp_all [step]

/-- Waiting on a tool approval never enters `asking` until the question's audio
reaches the speaker, so speech over an earlier reply cannot approve an unheard
action. -/
theorem approval_alone_never_enters_asking (phase : Phase) :
    (step phase .approval).phase ≠ .asking := by
  cases phase <;> simp [step]

/-- Offering the rest never enters `asking` until the offer prompt's audio
reaches the speaker, so speech over an earlier reply cannot resume an unheard
rest offer. -/
theorem rest_alone_never_enters_asking (phase : Phase) (h : phase ≠ .asking) :
    (step phase .rest).phase ≠ .asking := by
  cases phase <;> simp_all [step]

theorem only_a_playing_question_enters_asking (phase : Phase) (event : Event)
    (h : phase ≠ .asking ∧ phase ≠ .answering)
    (h_ask : (step phase event).phase = .asking) : event = .question := by
  cases phase <;> cases event <;> simp_all [step]

/-- An approval that replaces one being asked, or one the user is answering, is
hushed in before it is asked and stays out of `asking` until its audio reaches
the speaker. -/
theorem a_replacing_approval_is_hushed_in :
    step .answering .approval = ⟨.thinking, [.hush, .ask]⟩ := rfl

theorem a_replacing_approval_is_hushed_in_while_asking :
    step .asking .approval = ⟨.thinking, [.hush, .ask]⟩ := rfl

/-- The kept rest is offered again once the approval that superseded its offer
is answered or settled, and never played without the user asking for it. -/
theorem the_kept_rest_is_offered_again : step .answering .rest = ⟨.thinking, [.offer]⟩ := rfl

theorem the_kept_rest_is_offered_again_after_a_settled_approval :
    step .thinking .rest = ⟨.thinking, [.offer]⟩ := rfl

/-- A turn is sent only for the user's own words: the words that ended their
hearing, or an answer that was not about the rest offer. -/
theorem only_the_users_words_are_sent (phase : Phase) (event : Event)
    (h : .send ∈ (step phase event).actions) :
    ((phase = .hearing ∨ phase = .interjecting) ∧ event = .words)
      ∨ (phase = .answering ∧ event = .newTurn) := by
  cases phase <;> cases event <;> simp_all [step]

theorem nothing_is_said_while_the_user_speaks (event : Event) (phase : Phase)
    (h : phase = .hearing ∨ phase = .interjecting) :
    .say ∉ (step phase event).actions := by
  rcases h with rfl | rfl <;> cases event <;> simp [step]

/-- A typed turn was submitted before the conversation followed it, so its
arrival never sends it again. -/
theorem a_typed_turn_is_already_sent (phase : Phase) :
    .send ∉ (step phase .typedTurn).actions := by
  cases phase <;> simp [step]

/-- A typed turn while a reply plays drops the spoken reply and stops the
turn that produced it. -/
theorem a_typed_turn_supersedes_the_reply :
    step .speaking .typedTurn = ⟨.thinking, [.hush, .interrupt]⟩ := rfl

/-- The kept rest is said once the user asks for it, and never before. -/
theorem the_kept_rest_is_said_only_when_asked :
    step .answering .resume = ⟨.speaking, [.say]⟩ := rfl

theorem echo_alone_never_takes_the_turn : userSpeaks .playing .brief = false := rfl

theorem a_full_pause_always_ends_the_turn (ending : Ending) : turnEnds .full ending = true := by
  cases ending <;> rfl

/-- How a spoken reply to an approval question is read. -/
inductive Answer where
  | yes
  | no
  | other
  deriving DecidableEq, Repr

/-- Whether `phrase` occurs in `words` as consecutive words. -/
def mentions (words phrase : List String) : Bool :=
  !phrase.isEmpty && (List.range (words.length + 1)).any fun start =>
    (words.drop start).take phrase.length == phrase

/-- The longest phrase that starts `words`; the first such phrase on a tie. -/
def longest (phrases : List (List String × Bool)) (words : List String) : Option (List String × Bool) :=
  phrases.foldl (fun best (phrase, strong) =>
    if phrase.isEmpty || words.take phrase.length != phrase then best
    else match best with
      | some (chosen, _) => if phrase.length > chosen.length then some (phrase, strong) else best
      | none => some (phrase, strong)) none

/-- Covers `words` with phrases, the longest first at each position: whether a
`yes` phrase was used, or `none` when a word is left uncovered. Every phrase
used is non-empty, so `words.length` steps suffice. -/
def cover (phrases : List (List String × Bool)) : Nat → List String → Option Bool
  | _, [] => some false
  | 0, _ :: _ => none
  | fuel + 1, words => match longest phrases words with
    | none => none
    | some (phrase, strong) => (cover phrases fuel (words.drop phrase.length)).map (strong || ·)

/-- Reads an answer from its words. Any `no` phrase anywhere makes
it a no. It is a yes only when the words are covered by `yes` and `filler`
phrases, longest first, with at least one `yes` phrase. Anything else is asked
again. -/
def answer (words : List String) (yes no fillers : List (List String)) : Answer :=
  if words.isEmpty then .other
  else if no.any (mentions words) then .no
  else match cover (yes.map (·, true) ++ fillers.map (·, false)) words.length words with
    | some true => .yes
    | _ => .other

theorem silence_is_never_consent (yes no fillers : List (List String)) :
    answer [] yes no fillers = .other := rfl

/-- What a spoken reply to an approval question answers, with the profile's
phrases written as text. -/
def understand (text : String) (yes no fillers : List String) : Answer :=
  answer (words text) (yes.map words) (no.map words) (fillers.map words)

theorem japanese_period_is_a_separator : nonAsciiSeparator '。' = true := rfl

theorem japanese_hiragana_is_not_a_separator : nonAsciiSeparator 'は' = false := rfl

/-- What the conversation last asked the user, which its next words answer. -/
inductive Ask where
  /-- A tool approval: yes allows it once, no denies it. -/
  | approval
  /-- Whether to hear the rest of a chunk that reached its bound. -/
  | rest
  deriving DecidableEq, Repr

/-- What an understood answer does. -/
inductive Outcome where
  /-- The verdict answers the tool approval; the reply carries on. -/
  | answered
  /-- The answer was neither yes nor no: ask the approval again. -/
  | reask
  /-- The user asked for the rest: say what was kept. -/
  | rest
  /-- Anything else is a new user turn; the kept rest is dropped. -/
  | send
  deriving DecidableEq, Repr

/-- What an answer does, by what was asked. A yes to the rest offer says the
kept sentences without a new agent turn; a no, or any other answer, is a new
turn. -/
def answered : Ask → Answer → Outcome
  | .approval, .yes => .answered
  | .approval, .no => .answered
  | .approval, .other => .reask
  | .rest, .yes => .rest
  | .rest, .no => .send
  | .rest, .other => .send

/-- What a spoken reply answers, by what was asked. A `no` phrase always takes
precedence so `"stop the rest"` cancels rather than resuming the deferred reply.
Otherwise a rest phrase asks for the kept sentences, and only at the rest offer;
at an approval the same words are not an answer the grammar knows, so they are
asked again rather than approving the call. -/
def asked (ask : Ask) (text : String) (yes no fillers rest : List String) : Answer :=
  match ask with
  | .approval => understand text yes no fillers
  | .rest =>
      let heard := words text
      if (no.map words).any (mentions heard) then .no
      else if (rest.map words).any (mentions heard) then .yes
      else understand text yes no fillers

/-- A `no` phrase always refuses even at a rest offer, so phrases like
`"stop the rest"` never resume the deferred reply. -/
theorem no_phrase_overrides_rest_offer (text : String) (yes no fillers rest : List String)
    (n : String) (hn : n ∈ no) (h : mentions (words text) (words n) = true) :
    asked .rest text yes no fillers rest = .no := by
  have hAny : (no.map words).any (mentions (words text)) = true := by
    rw [List.any_eq_true]
    exact ⟨words n, List.mem_map_of_mem words hn, h⟩
  simp [asked, hAny]

/-- Whether a chunk long enough to offer the rest keeps more of the reply. A
bound of zero never offers, so it keeps nothing. -/
def restPending (spoken : Nat) (bound : Nat) (more : Bool) : Bool :=
  more && bound > 0 && spoken >= bound

/-- A phrase as the grammar compares it: its words joined by single spaces, so
`"Go  on!"` and `"go on"` are one phrase. -/
def phraseKey (phrase : String) : String := " ".intercalate (words phrase)

/-- Whether any phrase of `right` reads inside a phrase of `left`, or the same
as one. An answer is read by `mentions` for a no and by covering the words for
a yes, so containment, not only equality, is what makes lists clash. -/
def shares (left right : List String) : Bool :=
  left.any fun l => right.any fun r =>
    let key := words l
    decide (key ≠ []) && mentions key (words r)

/-- Whether a layered script's phrase lists cannot be used: a yes word that is
also a no or a rest word would answer the wrong question, because any no word
reads as a no and only a yes word approves. -/
def overlaps (yes no rest : List String) : Bool :=
  shares yes no || shares no yes || shares yes rest || shares rest yes
    || shares no rest || shares rest no

/-- A non-empty phrase reads inside itself. -/
theorem mentions_self {phrase : List String} (read : phrase ≠ []) : mentions phrase phrase = true := by
  unfold mentions
  rw [Bool.and_eq_true]
  refine ⟨by simpa using read, ?_⟩
  rw [List.any_eq_true]
  refine ⟨0, List.mem_range.mpr (Nat.lt_succ_of_le (Nat.zero_le _)), ?_⟩
  simp

theorem shares_of_mem {left right : List String} {phrase : String}
    (h : phrase ∈ left) (shared : phrase ∈ right) (read : words phrase ≠ []) :
    shares left right = true := by
  unfold shares
  rw [List.any_eq_true]
  refine ⟨phrase, h, ?_⟩
  rw [List.any_eq_true]
  refine ⟨phrase, shared, ?_⟩
  rw [Bool.and_eq_true]
  refine ⟨?_, ?_⟩
  · exact decide_eq_true read
  · exact mentions_self read

/-- A non-empty phrase in two of the lists is refused. -/
theorem a_shared_phrase_is_refused {yes no rest : List String} {phrase : String}
    (h : phrase ∈ yes) (shared : phrase ∈ no) (read : words phrase ≠ []) :
    overlaps yes no rest = true := by
  unfold overlaps
  simp only [Bool.or_eq_true]
  exact Or.inl (Or.inl (Or.inl (Or.inl (Or.inl (shares_of_mem h shared read)))))

end Voice
