//! Plugin execution layer: plugin executor, host call dispatch, application data writes, and plugin tool binding.

pub mod actor_calls;
pub mod application_write;
pub mod authoring_test;
pub mod data;
pub mod executor;
#[cfg(test)]
mod host_call_surface_tests;
pub mod host_calls;
#[cfg(test)]
mod http_calls_executor_tests;
pub mod job_calls;
pub mod model_calls;
pub mod rounds;
mod service;
mod service_lifecycle;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;
#[cfg(test)]
pub mod tests;
pub mod tool;
pub mod tool_calls;

#[cfg(test)]
mod access_classification_tests;
