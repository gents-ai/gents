use gents_documents::PageDocument;

/// Lints a page document as the desktop would receive it.
pub fn lint(page: &PageDocument) -> Vec<super::lint::Finding> {
    super::lint::lint_plugin(&page.module, page.css.as_deref())
}
