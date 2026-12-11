use gents_documents::views::automation::GoalRows;
use gents_protocol::document_query::{fields, Query};
use gents_protocol::views::View;

pub struct CanonicalGoal {
    rows: GoalRows,
}

impl View for CanonicalGoal {
    type Collection = fields::goal::Doc;
    type Row = crate::goal::GoalDocument;

    fn query(&self, reader_did: &str) -> Query<Self::Collection> {
        self.rows.query(reader_did)
    }

    fn finish(&self, mut rows: Vec<Self::Row>) -> Vec<Self::Row> {
        crate::goal::sort_goals_canonical(&mut rows);
        rows.truncate(1);
        rows
    }
}

pub async fn canonical_goal(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<Option<crate::goal::GoalDocument>, gents_store::views::ViewError> {
    let view = CanonicalGoal {
        rows: GoalRows::new(node_did).sessions(vec![session_id.to_owned()]),
    };
    Ok(access.read_view(&view).await?.pop())
}
