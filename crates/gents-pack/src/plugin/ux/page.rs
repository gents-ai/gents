use gents_documents::PageDocument;

pub use gents_documents::ux_page::{
    contributes, find, find_optional, list, listing, listing_id, load, module, page_id,
    DOCUMENT_ID_PREFIX,
};

/// Lints a page document as the desktop would receive it.
pub fn lint(page: &PageDocument) -> Vec<super::lint::Finding> {
    super::lint::lint_plugin(&page.module, page.css.as_deref())
}
