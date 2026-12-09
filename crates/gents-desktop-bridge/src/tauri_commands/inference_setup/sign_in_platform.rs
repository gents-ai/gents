use gents_inference::backends::setup::{InferenceAuthMethod, InferenceSetupCatalog};

use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;

/// The desktop callback servers require a host browser and a loopback listener.
/// Sign-in on a phone (iOS, Android) needs a native authentication session
/// before these methods can be offered there. Device-code and API-key methods
/// do not use that callback.
fn supported(method: InferenceAuthMethod, phone: bool) -> bool {
    match method {
        InferenceAuthMethod::ChatGptOauth
        | InferenceAuthMethod::ClaudeOauth
        | InferenceAuthMethod::GoogleAiUltraOauth => !phone,
        InferenceAuthMethod::ApiKey
        | InferenceAuthMethod::GrokOauth
        | InferenceAuthMethod::OptionalApiKey => true,
    }
}

pub(super) fn setup_catalog(phone: bool) -> InferenceSetupCatalog {
    let mut catalog = gents_inference::backends::setup::inference_setup_catalog();
    for provider in &mut catalog.providers {
        provider
            .auth_methods
            .retain(|method| supported(*method, phone));
        provider
            .auth_options
            .retain(|option| supported(option.method, phone));
        if !supported(provider.default_auth_method, phone) {
            if let Some(option) = provider.auth_options.first() {
                provider.default_auth_method = option.method;
                provider.default_endpoint = option.default_endpoint.clone();
                provider.description = format!("Use an {}.", option.display_name);
            }
        }
    }
    catalog
        .providers
        .retain(|provider| !provider.auth_options.is_empty());
    catalog
}

pub(super) fn require_supported(
    method: InferenceAuthMethod,
    phone: bool,
) -> Result<(), BridgeError> {
    if supported(method, phone) {
        return Ok(());
    }
    Err(BridgeError::new(
        BridgeErrorCode::Unsupported,
        "Browser sign-in is not available on a phone. Use an API key or connect this account from the desktop app.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_inference::backends::setup::InferenceProviderId;

    #[test]
    fn desktop_retains_the_canonical_catalog() {
        assert_eq!(
            setup_catalog(false),
            gents_inference::backends::setup::inference_setup_catalog()
        );
    }

    #[test]
    fn a_phone_offers_only_sign_ins_the_bridge_accepts() {
        let catalog = setup_catalog(true);
        for provider in &catalog.providers {
            assert!(!provider.auth_options.is_empty());
            assert!(provider
                .auth_methods
                .contains(&provider.default_auth_method));
            let default = provider
                .auth_options
                .iter()
                .find(|option| option.method == provider.default_auth_method)
                .unwrap();
            assert_eq!(provider.default_endpoint, default.default_endpoint);
            for option in &provider.auth_options {
                assert!(provider.auth_methods.contains(&option.method));
                require_supported(option.method, true).unwrap();
            }
        }
        let openai = catalog
            .providers
            .iter()
            .find(|provider| provider.id == InferenceProviderId::OpenAi)
            .unwrap();
        assert_eq!(openai.default_auth_method, InferenceAuthMethod::ApiKey);
        assert_eq!(
            openai.default_endpoint,
            gents_inference::backends::setup::OPENAI_ENDPOINT
        );
        assert!(catalog.providers.iter().any(|provider| provider
            .auth_methods
            .contains(&InferenceAuthMethod::GrokOauth)));
    }

    #[test]
    fn a_phone_refuses_callback_sign_ins_without_a_retry() {
        for method in [
            InferenceAuthMethod::ChatGptOauth,
            InferenceAuthMethod::ClaudeOauth,
            InferenceAuthMethod::GoogleAiUltraOauth,
        ] {
            let error = require_supported(method, true).unwrap_err();
            assert_eq!(error.code, BridgeErrorCode::Unsupported);
            assert!(!error.retryable);
            assert!(error.message.contains("phone"));
            require_supported(method, false).unwrap();
        }
    }
}
