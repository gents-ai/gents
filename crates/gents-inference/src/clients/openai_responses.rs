//! The OpenAI Responses client: the wire codec, in the dialect of the
//! provider it reaches, over a transport.

use std::sync::Arc;

use gents_loop::openai_responses_wire::{request_body, ResponsesDialect, ResponsesStream};
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::error::CompletionError;
use gents_loop::provider::http::{HeaderMap, Transport, Uri};
use gents_loop::provider::streaming::ModelStream;
use gents_loop::provider::{ProviderClient, ProviderModel};
use gents_loop::provider_call::ProviderCall;
use gents_loop::provider_input::ProviderInputError;
use serde_json::Value;

use super::openai_endpoint::{EndpointError, OpenAiEndpoint};
use crate::resolved::ServiceTier;

const PATH: &str = "/responses";

#[derive(Clone)]
pub struct OpenAiResponsesClient<T> {
    endpoint: OpenAiEndpoint<T>,
    dialect: ResponsesDialect,
    service_tier: Option<ServiceTier>,
}

impl<T> OpenAiResponsesClient<T>
where
    T: Transport + Clone + 'static,
{
    pub fn new(
        api_key: &str,
        base_url: &str,
        transport: T,
        headers: HeaderMap,
        dialect: ResponsesDialect,
    ) -> Result<Self, EndpointError> {
        Ok(Self {
            endpoint: OpenAiEndpoint::new(api_key, base_url, PATH, transport, headers)?,
            dialect,
            service_tier: None,
        })
    }

    pub fn with_service_tier(mut self, tier: Option<ServiceTier>) -> Self {
        self.service_tier = tier;
        self
    }

    pub fn destination(&self) -> &Uri {
        self.endpoint.uri()
    }
}

impl<T> ProviderClient for OpenAiResponsesClient<T>
where
    T: Transport + Clone + 'static,
{
    type CompletionModel = OpenAiResponsesModel<T>;

    fn completion_model(&self, model: &str) -> Self::CompletionModel {
        OpenAiResponsesModel {
            client: self.clone(),
            model: model.into(),
        }
    }
}

#[derive(Clone)]
pub struct OpenAiResponsesModel<T> {
    client: OpenAiResponsesClient<T>,
    model: Arc<str>,
}

impl<T> OpenAiResponsesModel<T> {
    fn body(&self, request: &CompletionRequest) -> Result<Value, ProviderInputError> {
        let mut body = request_body(&self.model, request, self.client.dialect)?;
        if let Some(tier) = self.client.service_tier {
            tier.apply(&mut body)?;
        }
        Ok(body)
    }
}

impl<T> ProviderModel for OpenAiResponsesModel<T>
where
    T: Transport + Clone + 'static,
{
    async fn stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        self.client
            .endpoint
            .events(call, self.body(request), ResponsesStream::default())
    }
}
