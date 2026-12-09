//! The Chat Completions client: the wire codec, in the dialect of the provider
//! it reaches, over a transport.

use std::sync::Arc;

use gents_loop::openai_chat_wire::{ChatDestination, ChatStream};
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::error::CompletionError;
use gents_loop::provider::http::{HeaderMap, Transport, Uri};
use gents_loop::provider::streaming::ModelStream;
use gents_loop::provider::wire::WireError;
use gents_loop::provider::{ProviderClient, ProviderModel};
use gents_loop::provider_call::ProviderCall;
use gents_loop::{openai_chat_wire, openrouter_wire};
use serde_json::Value;

use super::openai_endpoint::{EndpointError, OpenAiEndpoint};

const PATH: &str = "/chat/completions";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatDialect {
    OpenAi(ChatDestination),
    OpenRouter,
}

#[derive(Clone)]
pub struct OpenAiChatClient<T> {
    endpoint: OpenAiEndpoint<T>,
    dialect: ChatDialect,
}

impl<T> OpenAiChatClient<T>
where
    T: Transport + Clone + 'static,
{
    pub fn new(api_key: &str, base_url: &str, transport: T) -> Result<Self, EndpointError> {
        Ok(Self {
            endpoint: OpenAiEndpoint::new(api_key, base_url, PATH, transport, HeaderMap::new())?,
            dialect: ChatDialect::OpenAi(ChatDestination::for_base_url(base_url)),
        })
    }

    pub fn openrouter(api_key: &str, base_url: &str, transport: T) -> Result<Self, EndpointError> {
        Ok(Self {
            endpoint: OpenAiEndpoint::new(api_key, base_url, PATH, transport, HeaderMap::new())?,
            dialect: ChatDialect::OpenRouter,
        })
    }

    pub fn destination(&self) -> &Uri {
        self.endpoint.uri()
    }
}

impl<T> ProviderClient for OpenAiChatClient<T>
where
    T: Transport + Clone + 'static,
{
    type CompletionModel = OpenAiChatModel<T>;

    fn completion_model(&self, model: &str) -> Self::CompletionModel {
        OpenAiChatModel {
            client: self.clone(),
            model: model.into(),
        }
    }
}

#[derive(Clone)]
pub struct OpenAiChatModel<T> {
    client: OpenAiChatClient<T>,
    model: Arc<str>,
}

impl<T> OpenAiChatModel<T> {
    fn body(&self, request: &CompletionRequest, call: &ProviderCall) -> Result<Value, WireError> {
        match self.client.dialect {
            ChatDialect::OpenAi(destination) => openai_chat_wire::request_body(
                &self.model,
                request,
                call.chat_reasoning,
                destination,
            ),
            ChatDialect::OpenRouter => openrouter_wire::request_body(&self.model, request),
        }
    }
}

impl<T> ProviderModel for OpenAiChatModel<T>
where
    T: Transport + Clone + 'static,
{
    async fn stream(
        &self,
        request: &CompletionRequest,
        call: &ProviderCall,
    ) -> Result<ModelStream, CompletionError> {
        let decoder = match self.client.dialect {
            ChatDialect::OpenAi(_) => ChatStream::default(),
            ChatDialect::OpenRouter => ChatStream::openrouter(),
        };
        self.client
            .endpoint
            .events(call, self.body(request, call), decoder)
    }
}
