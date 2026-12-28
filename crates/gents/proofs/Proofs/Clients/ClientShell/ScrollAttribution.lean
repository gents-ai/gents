namespace ClientShell.ScrollAttribution

/-- Whether an observed scroll change belongs to the reader rather than to a
browser clamp, a session landing, or an unprompted layout/focus adjustment.

External premises:
- WebKit consumes a touch that catches an in-flight momentum scroll without
  dispatching `touchstart`/`touchmove`/`touchend`, emitting only chained
  `scroll` events after the prior touch gesture. `touchMomentum` holds while a
  chained scroll arrives within the touch momentum window on WebKit, and is
  cleared on `takeOver()` or any non-touch input (`pointerType !== "touch"`,
  `wheel`, or scroll key).
- When content shrinks below the previously accounted `scrollTop`, the browser
  clamps `scrollTop` down to the new maximum (`browserClamp`); a browser clamp
  is never reader movement, even while touching or during touch momentum.
- A scroll observed during a session landing (`landing`) or inside a layout
  reconcile pass (`fromReconcile`) must never attribute stale touch momentum to
  the reader. -/
def isReaderScroll
    (landing : Bool)
    (browserClamp : Bool)
    (readerScrolling : Bool)
    (touching : Bool)
    (dragging : Bool)
    (wheelMoved : Bool)
    (recentInput : Bool)
    (touchMomentum : Bool)
    (fromReconcile : Bool) : Bool :=
  !landing && !browserClamp &&
    (readerScrolling || touching || dragging || wheelMoved || recentInput ||
      (!fromReconcile && touchMomentum))

/-- Whether a carried content offset (`hidden`) may be landed immediately when
a scroll reaches the top (`scrollTop <= 0`). Landing while a finger or
scrollbar drag still holds the view would thrash `marginTop` because `reconcile`
cannot write `scrollTop` while held. -/
def shouldLandAtTop (hasHidden atTop touching dragging : Bool) : Bool :=
  hasHidden && atTop && !touching && !dragging

theorem landing_never_reader_scroll
    (browserClamp readerScrolling touching dragging wheelMoved recentInput touchMomentum fromReconcile : Bool) :
    isReaderScroll true browserClamp readerScrolling touching dragging wheelMoved recentInput touchMomentum fromReconcile = false := by
  simp [isReaderScroll]

theorem browser_clamp_never_reader_scroll
    (landing readerScrolling touching dragging wheelMoved recentInput touchMomentum fromReconcile : Bool) :
    isReaderScroll landing true readerScrolling touching dragging wheelMoved recentInput touchMomentum fromReconcile = false := by
  simp [isReaderScroll]

theorem reconcile_never_uses_touch_momentum
    (landing browserClamp touchMomentum : Bool) :
    isReaderScroll landing browserClamp false false false false false touchMomentum true = false := by
  simp [isReaderScroll]

theorem touch_momentum_attributes_event_scroll
    (readerScrolling touching dragging wheelMoved recentInput : Bool) :
    isReaderScroll false false readerScrolling touching dragging wheelMoved recentInput true false = true := by
  simp [isReaderScroll]

theorem held_view_never_lands_at_top (hasHidden atTop touching dragging : Bool)
    (h : touching = true ∨ dragging = true) :
    shouldLandAtTop hasHidden atTop touching dragging = false := by
  rcases h with h | h <;> simp [shouldLandAtTop, h]

theorem unheld_top_with_hidden_lands :
    shouldLandAtTop true true false false = true := by
  simp [shouldLandAtTop]

end ClientShell.ScrollAttribution
