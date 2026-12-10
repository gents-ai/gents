mod error;
mod literals;
mod response;
mod transport;
mod turn_state;
mod validate;

pub use error::GraphqlError;
pub use literals::{
    graphql_bool_literal, graphql_input_literal, graphql_string_list_literal,
    normalize_optional_rfc3339, nullable_string_field, optional_bool_field, optional_f64_field,
    optional_i64_field, optional_i64_list_field, optional_string_field, string_list_field,
};
pub use response::{
    extract_mutation_doc_id, first_graphql_row, graphql_rows_from_response,
    is_collection_missing_error_message,
};
#[cfg(feature = "native")]
pub use transport::{
    execute_graphql_async, execute_graphql_encoded, execute_graphql_with_variables_async,
    graphql_endpoint_available, graphql_error_is_retryable, graphql_transport_error_in_chain,
    graphql_transport_source, http_client_builder, http_error_is_body, http_error_is_decode,
    http_error_is_request, http_error_url, install_process_edge, process_edge,
    store_http_client_builder, store_http_client_builder_on, RequestEncoding,
};
pub use transport::{GraphqlRequestOptions, POOLED_CONNECTION_IDLE_LIMIT};
pub use turn_state::{
    parse_session_shape_response, parse_turn_state_response, session_shape_query, turn_state_query,
    GraphqlSessionShape, GraphqlSubmittedRequest, GraphqlTurnState,
};
pub use validate::{
    escape_graphql_string, graphql_filter_top_level_fields, validate_collection_identifier,
    validate_graphql_filter_fragment, validate_graphql_name, DEFRADB_FILTER_OPERATORS,
    DEFRADB_FILTER_OPERATORS_HELP,
};

type Result<T, E = GraphqlError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "native"))]
mod retry_classification_tests;
#[cfg(all(test, feature = "native"))]
mod tx_tests;
