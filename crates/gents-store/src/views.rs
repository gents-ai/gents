pub mod journals;
pub mod runtime;

use gents_protocol::document_query::{QuerySet, Rendered};
use gents_protocol::views::View;
use gents_schemas::Collection;
use serde_json::Value;

use crate::config_client::{ConfigAccess, ConfigApplyTxn, ConfigClientError};

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error("reading a view requires an explicit actor")]
    ActorRequired,
    #[error("{0}")]
    Execute(#[from] ConfigClientError),
    #[error("view response has no data object")]
    InvalidResponse,
    #[error("decoding {collection} view rows")]
    Decode {
        collection: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

impl crate::config_client::TransactionFailure for ViewError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Execute(error) => Some(error),
            Self::ActorRequired | Self::InvalidResponse | Self::Decode { .. } => None,
        }
    }
}

/// DefraDB may omit unreadable roots after ACP revocation without returning
/// an error. Missing and null roots therefore represent empty reader-visible
/// results; malformed present rows remain decoding failures.
fn decode<V>(
    view: &V,
    response: &Value,
    root: &str,
    is_count: bool,
) -> Result<Vec<V::Row>, ViewError>
where
    V: View,
{
    let collection = V::Collection::NAME;
    let data = response.get("data").unwrap_or(response);
    if !data.is_object() {
        return Err(ViewError::InvalidResponse);
    }
    let value = match data.get(root) {
        None | Some(Value::Null) => return Ok(view.finish(Vec::new())),
        Some(value @ Value::Number(_)) if is_count => Value::Array(vec![value.clone()]),
        Some(value @ Value::Array(_)) if !is_count => value.clone(),
        Some(_) => {
            return Err(ViewError::Decode {
                collection,
                source: <serde_json::Error as serde::de::Error>::custom(if is_count {
                    "expected a count"
                } else {
                    "expected view rows"
                }),
            });
        }
    };
    let rows = view
        .decode_rows(value)
        .map_err(|source| ViewError::Decode { collection, source })?;
    Ok(view.finish(rows))
}

pub trait ViewSet {
    type Rows;

    fn render(&self, reader_did: &str) -> Rendered;
    fn decode(&self, response: &Value, reader_did: &str) -> Result<Self::Rows, ViewError>;

    fn is_empty(&self) -> bool {
        false
    }
}

impl<V> ViewSet for [V]
where
    V: View,
{
    type Rows = Vec<Vec<V::Row>>;

    fn render(&self, reader_did: &str) -> Rendered {
        self.iter()
            .enumerate()
            .fold(QuerySet::new(), |queries, (index, view)| {
                queries.indexed(index, &view.query(reader_did))
            })
            .render()
    }

    fn decode(&self, response: &Value, reader_did: &str) -> Result<Self::Rows, ViewError> {
        self.iter()
            .enumerate()
            .map(|(index, view)| {
                decode(
                    view,
                    response,
                    &format!("view_{index}"),
                    view.query(reader_did).is_count(),
                )
            })
            .collect()
    }

    fn is_empty(&self) -> bool {
        self.is_empty()
    }
}

impl<V> ViewSet for Vec<V>
where
    V: View,
{
    type Rows = Vec<Vec<V::Row>>;

    fn render(&self, reader_did: &str) -> Rendered {
        self.as_slice().render(reader_did)
    }

    fn decode(&self, response: &Value, reader_did: &str) -> Result<Self::Rows, ViewError> {
        self.as_slice().decode(response, reader_did)
    }

    fn is_empty(&self) -> bool {
        self.is_empty()
    }
}

macro_rules! view_sets {
    (@impl $(($view:ident, $index:tt, $root:literal)),+) => {
        impl<$($view),+> ViewSet for ($($view,)+)
        where
            $($view: View,)+
        {
            type Rows = ($(Vec<$view::Row>,)+);

            fn render(&self, reader_did: &str) -> Rendered {
                QuerySet::new()
                    $(.root($root, &self.$index.query(reader_did)))+
                    .render()
            }

            fn decode(&self, response: &Value, reader_did: &str) -> Result<Self::Rows, ViewError> {
                Ok(($(decode(&self.$index, response, $root, self.$index.query(reader_did).is_count())?,)+))
            }
        }
    };
    (@expand [$($prefix:tt)*]) => {};
    (@expand [$($prefix:tt)*] $next:tt $(, $rest:tt)*) => {
        view_sets!(@impl $($prefix)* $next);
        view_sets!(@expand [$($prefix)* $next,] $($rest),*);
    };
    ($($entry:tt),+) => {
        view_sets!(@expand [] $($entry),+);
    };
}

view_sets!(
    (V0, 0, "view_0"),
    (V1, 1, "view_1"),
    (V2, 2, "view_2"),
    (V3, 3, "view_3"),
    (V4, 4, "view_4"),
    (V5, 5, "view_5"),
    (V6, 6, "view_6"),
    (V7, 7, "view_7"),
    (V8, 8, "view_8"),
    (V9, 9, "view_9"),
    (V10, 10, "view_10"),
    (V11, 11, "view_11"),
    (V12, 12, "view_12"),
    (V13, 13, "view_13"),
    (V14, 14, "view_14"),
    (V15, 15, "view_15"),
    (V16, 16, "view_16"),
    (V17, 17, "view_17"),
    (V18, 18, "view_18"),
    (V19, 19, "view_19"),
    (V20, 20, "view_20"),
    (V21, 21, "view_21"),
    (V22, 22, "view_22"),
    (V23, 23, "view_23"),
    (V24, 24, "view_24"),
    (V25, 25, "view_25"),
    (V26, 26, "view_26"),
    (V27, 27, "view_27"),
    (V28, 28, "view_28"),
    (V29, 29, "view_29"),
    (V30, 30, "view_30"),
    (V31, 31, "view_31")
);

pub async fn read_view<R, V>(reader: &R, view: &V) -> Result<Vec<V::Row>, ViewError>
where
    R: crate::config_client::ConfigRead + ?Sized,
    V: View,
{
    read_views(reader, &(view,)).await.map(|(rows,)| rows)
}

/// One page of `view` read through DefraDB's `_cursor`: up to `first` rows
/// after the `after` token, and the token to resume from while more remain.
/// A missing or null root is an empty last page, as for [`read_view`].
pub async fn read_view_page<R, V>(
    reader: &R,
    view: &V,
    first: u64,
    after: Option<&str>,
) -> Result<(Vec<V::Row>, Option<String>), ViewError>
where
    R: crate::config_client::ConfigRead + ?Sized,
    V: View,
{
    let actor = reader.reader_did().ok_or(ViewError::ActorRequired)?;
    let query = view.query(&actor).render_cursor(first, after);
    let response = reader
        .execute_read_with_variables(&query.document, &query.variables)
        .await?;
    let data = response.get("data").unwrap_or(&response);
    if !data.is_object() {
        return Err(ViewError::InvalidResponse);
    }
    let collection = V::Collection::NAME;
    let Some(cursor) = data.get("_cursor").filter(|cursor| !cursor.is_null()) else {
        return Ok((view.finish(Vec::new()), None));
    };
    let rows: Vec<V::Row> = match cursor.get(collection) {
        None | Some(Value::Null) => return Ok((view.finish(Vec::new()), None)),
        Some(rows @ Value::Array(_)) => serde_json::from_value(rows.clone())
            .map_err(|source| ViewError::Decode { collection, source })?,
        Some(_) => return Err(ViewError::InvalidResponse),
    };
    let page_info = cursor.get("_pageInfo").ok_or(ViewError::InvalidResponse)?;
    let next = match page_info.get("hasNext").and_then(Value::as_bool) {
        Some(false) => None,
        Some(true) => Some(
            page_info
                .get("endCursor")
                .and_then(Value::as_str)
                .filter(|token| !token.is_empty())
                .ok_or(ViewError::InvalidResponse)?
                .to_owned(),
        ),
        None => return Err(ViewError::InvalidResponse),
    };
    if next.is_some() && rows.is_empty() {
        return Err(ViewError::InvalidResponse);
    }
    Ok((view.finish(rows), next))
}

pub async fn read_views<R, V>(reader: &R, views: &V) -> Result<V::Rows, ViewError>
where
    R: crate::config_client::ConfigRead + ?Sized,
    V: ViewSet + ?Sized,
{
    let actor = reader.reader_did().ok_or(ViewError::ActorRequired)?;
    if views.is_empty() {
        return views.decode(&serde_json::json!({}), &actor);
    }
    let query = views.render(&actor);
    let response = reader
        .execute_read_with_variables(&query.document, &query.variables)
        .await?;
    views.decode(&response, &actor)
}

impl ConfigAccess {
    pub async fn read_view<V>(&self, view: &V) -> Result<Vec<V::Row>, ViewError>
    where
        V: View,
    {
        read_view(self, view).await
    }

    pub async fn read_views<V>(&self, views: &V) -> Result<V::Rows, ViewError>
    where
        V: ViewSet + ?Sized,
    {
        read_views(self, views).await
    }
}

impl ConfigAccess {
    /// [`ConfigApplyTxn::read_configuration_view`] in its own snapshot.
    pub async fn read_configuration_view<V>(
        &self,
        node_did: &str,
        view: &V,
    ) -> Result<Vec<V::Row>, ViewError>
    where
        V: View + Sync,
        V::Row: Send,
    {
        self.transact_readonly("configuration.view", |txn| {
            Box::pin(txn.read_configuration_view(node_did, view))
        })
        .await
    }
}

impl ConfigApplyTxn<'_> {
    /// The rows of a configuration view whose owner may configure `node_did`,
    /// refused before decoding as [`Self::execute_configuration`] does. A
    /// contained row that does not decode is left out alone. The view must
    /// select `_docID` and, where the collection has one, `tenant_id`.
    pub async fn read_configuration_view<V>(
        &self,
        node_did: &str,
        view: &V,
    ) -> Result<Vec<V::Row>, ViewError>
    where
        V: View,
    {
        use crate::config_client::ConfigRead as _;
        let collection = V::Collection::NAME;
        let actor = self.reader_did().ok_or(ViewError::ActorRequired)?;
        let query = view.query(&actor);
        let (mut response, contained) = self
            .admitted_rendered(node_did, &query.render(), &[collection])
            .await?;
        if let Some(rows) = response
            .get_mut("data")
            .and_then(|data| data.get_mut(collection))
            .and_then(Value::as_array_mut)
        {
            rows.retain(|row| {
                let doc_id = row.get("_docID").and_then(Value::as_str);
                let Some(doc_id) = doc_id.filter(|doc_id| contained.contains(*doc_id)) else {
                    return true;
                };
                let decoded = view.decode_rows(Value::Array(vec![row.clone()]));
                if let Err(error) = &decoded {
                    tracing::warn!(collection, doc_id, %error, "leaving out a configuration row that does not decode");
                }
                decoded.is_ok()
            });
        }
        decode(view, &response, collection, query.is_count())
    }

    pub async fn read_view<V>(&self, view: &V) -> Result<Vec<V::Row>, ViewError>
    where
        V: View,
    {
        read_view(self, view).await
    }

    pub async fn read_views<V>(&self, views: &V) -> Result<V::Rows, ViewError>
    where
        V: ViewSet + ?Sized,
    {
        read_views(self, views).await
    }
}
