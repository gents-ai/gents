//! The provider exchange this workspace owns: the completion request and
//! response ([`completion`]), the stream a model yields ([`streaming`]), the
//! model and client traits ([`model`]), the HTTP transport a client is built
//! over ([`http`]), the server-sent event framing of a response body
//! ([`sse`]), the usage a response reports ([`usage`]) and the failures of a
//! call ([`error`]).

pub mod completion;
pub mod error;
pub mod exchange;
pub mod http;
pub mod model;
pub mod sse;
pub mod streaming;
pub mod usage;
pub mod wire;

pub use model::{DynProviderModel, ProviderClient, ProviderModel};
