namespace PluginJob

/-- A page document may run a datastore tool only when its own declaration
names that `(surface, tool)` pair and the page is enabled. Disabling it
withdraws its data access at once; the node's surface checks and document ACP
apply after this and are not widened by it. -/
def pageDataCallAllowed (declared enabled : Bool) : Bool :=
  declared && enabled

theorem undeclared_page_tool_is_refused (enabled : Bool) :
    pageDataCallAllowed false enabled = false := by
  simp [pageDataCallAllowed]

theorem disabled_page_document_has_no_data (declared : Bool) :
    pageDataCallAllowed declared false = false := by
  simp [pageDataCallAllowed]

end PluginJob

namespace Pack.Data

/-- ACP supplies only readable installation documents. Missing documents
and local edits cannot establish provenance for a signed data operation. -/
def bound (present sameOrigin sameDigest : Bool) : Bool :=
  present && sameOrigin && sameDigest

def allowed (pluginStore digestPresent digestMatches pageBound surfaceBound
    declared enabled create queryEntry plainCreate : Bool) : Bool :=
  !pluginStore && digestPresent && digestMatches && pageBound && surfaceBound &&
    PluginJob.pageDataCallAllowed declared enabled &&
    (if create then plainCreate && !queryEntry else queryEntry && !plainCreate)

theorem requiresBindings (p d m a b x y c q w : Bool)
    (h : allowed p d m a b x y c q w = true) :
    p = false ∧ d = true ∧ m = true ∧ a = true ∧ b = true ∧ x = true ∧ y = true := by
  simp [allowed, PluginJob.pageDataCallAllowed] at h
  exact ⟨h.1.1.1.1.1.1, h.1.1.1.1.1.2, h.1.1.1.1.2, h.1.1.1.2, h.1.1.2, h.1.2⟩

end Pack.Data
