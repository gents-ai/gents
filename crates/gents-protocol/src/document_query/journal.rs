use serde_json::json;

use super::Rendered;

pub fn arrivals(collection: &str, after: u64, limit: u16) -> Rendered {
    page(
        "query($collection: String!, $after: String!, $limit: Int!) {
            journal: _documentArrivals(collection: $collection, after: $after, limit: $limit) {
                head next entries { cursor docID }
            }
        }",
        collection,
        after,
        limit,
    )
}

pub fn updates(collection: &str, after: u64, limit: u16) -> Rendered {
    page(
        "query($collection: String!, $after: String!, $limit: Int!) {
            journal: _documentUpdates(collection: $collection, after: $after, limit: $limit) {
                head next entries { cursor docID cid }
            }
        }",
        collection,
        after,
        limit,
    )
}

pub fn update_version(
    collection: &str,
    doc_id: &str,
    cid: &str,
    fields: &[&str],
    filter: &str,
) -> Result<Rendered, crate::graphql::GraphqlError> {
    crate::graphql::validate_collection_identifier(collection)?;
    for field in fields {
        crate::graphql::validate_graphql_name(field)?;
    }
    crate::graphql::validate_graphql_filter_fragment(filter)?;
    let projection = fields.join(" ");
    Ok(Rendered {
        document: format!(
            "query($document: [ID!]!, $version: [ID!]!) {{
                historical: {collection}(docID: $document, cid: $version, filter: {filter}, limit: 1) {{
                    _docID {projection}
                }}
                change: _commits(docID: $document, cid: $version, depth: 0) {{
                    cid links {{ fieldName }}
                }}
            }}"
        ),
        variables: json!({"document": [doc_id], "version": [cid]}),
    })
}

fn page(document: &str, collection: &str, after: u64, limit: u16) -> Rendered {
    Rendered {
        document: document.into(),
        variables: json!({"collection": collection, "after": after.to_string(), "limit": limit}),
    }
}
