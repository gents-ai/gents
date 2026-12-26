use serde_json::Value;

use super::{ConfigApplyTxn, ConfigClientError, Result};

/// Smallest page read after a first one that did not hold enough own rows.
const NEXT_PAGE: usize = 64;

/// One read of rows that count only when the transaction's actor created them.
#[derive(Clone, Copy)]
pub struct OwnedRowsQuery<'a> {
    pub collection: &'a str,
    /// The members of the filter object.
    pub filter: &'a str,
    /// The members of one order object.
    pub order: &'a str,
    pub fields: &'a str,
}

/// The rows an [`OwnedRowsQuery`] found, each with its `_docID`, in its order.
#[derive(Debug, Default)]
pub struct OwnedRows {
    /// Those the actor created.
    pub own: Vec<Value>,
    /// Those of other creators ordered before the last of `own`.
    pub passed: Vec<Value>,
}

impl ConfigApplyTxn<'_> {
    /// The first `limit` rows of `query` this transaction's actor created. A
    /// page holds other creators' rows too, so reading goes on past them, one
    /// page at a time, until enough own rows or the end of the rows is reached.
    pub async fn first_owned_rows(
        &self,
        query: OwnedRowsQuery<'_>,
        limit: usize,
    ) -> Result<OwnedRows> {
        let OwnedRowsQuery {
            collection,
            filter,
            order,
            fields,
        } = query;
        let mut found = OwnedRows::default();
        let mut seen: Vec<String> = Vec::new();
        let mut page_size = limit;
        while found.own.len() < limit {
            let seek = if seen.is_empty() {
                String::new()
            } else {
                let excluded =
                    crate::graphql::graphql_string_list_literal(seen.iter().map(String::as_str));
                format!(", _docID: {{ _nin: {excluded} }}")
            };
            let mut response = self
                .execute(&format!(
                    "{{ {collection}(filter: {{ {filter}{seek} }}, order: [{{ {order} }}], limit: {page_size}) {{ _docID {fields} }} }}"
                ))
                .await?;
            let page = match response["data"][collection].take() {
                Value::Array(page) => page,
                _ => return Err(ConfigClientError::InvalidOwnerObservation),
            };
            let ids = page
                .iter()
                .map(|row| row["_docID"].as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or(ConfigClientError::InvalidOwnerObservation)?;
            let owned = self.documents_owned_by_actor(collection, &ids).await?;
            let last = page.len() < page_size;
            for (row, id) in page.into_iter().zip(&ids) {
                if found.own.len() == limit {
                    break;
                }
                if owned.contains(id) {
                    found.own.push(row);
                } else {
                    found.passed.push(row);
                }
            }
            if last {
                break;
            }
            seen.extend(ids);
            page_size = limit.max(NEXT_PAGE);
        }
        Ok(found)
    }
}
