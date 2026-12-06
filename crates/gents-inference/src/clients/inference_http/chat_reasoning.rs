use super::*;

#[derive(Clone, Debug, Default)]
pub struct ChatReasoningHttpClient<H> {
    inner: H,
}

impl<H> ChatReasoningHttpClient<H> {
    pub fn new(inner: H) -> Self {
        Self { inner }
    }
}

fn encode_reasoning(
    call: &ProviderCall,
    request: Request<Bytes>,
) -> http_client::Result<Request<Bytes>> {
    let Some(replay) = call.chat_reasoning.as_ref() else {
        return Ok(request);
    };
    let (mut parts, bytes) = request.into_parts();
    let mut body = serde_json::from_slice(&bytes)
        .map_err(|error| http_client::Error::Instance(Box::new(error)))?;
    replay
        .apply(&mut body)
        .map_err(|error| http_client::Error::Instance(Box::new(error)))?;
    let bytes =
        serde_json::to_vec(&body).map_err(|error| http_client::Error::Instance(Box::new(error)))?;
    parts.headers.remove(reqwest::header::CONTENT_LENGTH);
    Ok(Request::from_parts(parts, bytes.into()))
}

impl<H> Transport for ChatReasoningHttpClient<H>
where
    H: Clone + Transport + 'static,
{
    fn send(
        &self,
        call: &ProviderCall,
        req: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<Bytes>>>> + Send + 'static {
        let inner = self.inner.clone();
        let call = call.clone();
        async move {
            let req = encode_reasoning(&call, req)?;
            Transport::send(&inner, &call, req).await
        }
    }

    fn send_multipart(
        &self,
        call: &ProviderCall,
        req: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<Bytes>>>> + Send + 'static {
        self.inner.send_multipart(call, req)
    }

    async fn send_streaming(
        &self,
        call: &ProviderCall,
        req: Request<Bytes>,
    ) -> http_client::Result<StreamingResponse> {
        let req = encode_reasoning(call, req)?;
        Transport::send_streaming(&self.inner, call, req).await
    }
}
