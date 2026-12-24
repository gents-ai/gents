use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use gents_protocol::google_ai_ultra_oauth::{GoogleAiUltraClient, QUOTA_SCOPE};
use nuclei::io::{AsyncReadExt as _, AsyncWriteExt as _};
use nuclei::net::TcpListener;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use serde_json::{json, Value};

use crate::dpop::{create_dpop_proof, EcPrivateJwk};
use crate::token::{check_id_token, refresh_tokens, revoke_token, GoogleOAuthError};
use crate::{parse_pasted_callback, run_loopback_login, LoginOptions};

fn test_client() -> GoogleAiUltraClient {
    GoogleAiUltraClient {
        client_id: "app-client".into(),
        client_secret: "app-secret".into(),
    }
}

fn decode_jwt_part(jwt: &str, index: usize) -> Value {
    let seg = jwt.split('.').nth(index).expect("jwt segment");
    let bytes = URL_SAFE_NO_PAD.decode(seg).expect("base64url");
    serde_json::from_slice(&bytes).expect("json")
}

fn fake_id_token(claims: Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("{header}.{payload}.sig")
}

struct ScriptedResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

async fn scripted_token_server(
    responses: Vec<ScriptedResponse>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_clone = recorded.clone();
    nuclei::spawn(async move {
        loop {
            let next = queue.lock().unwrap().pop_front();
            let Some(reply) = next else {
                break;
            };
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let read = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..read]).into_owned();
            recorded_clone.lock().unwrap().push(req);
            let mut header_lines = String::new();
            for (k, v) in &reply.headers {
                header_lines.push_str(&format!("{k}: {v}\r\n"));
            }
            let raw = format!(
                "HTTP/1.1 {} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}",
                reply.status,
                reply.body.len(),
                header_lines,
                reply.body
            );
            let _ = stream.write_all(raw.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    })
    .detach();
    (format!("http://{addr}/token"), recorded)
}

fn extract_dpop_claims(http_request: &str) -> Value {
    let dpop_line = http_request
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("dpop:"))
        .expect("DPoP header");
    let jwt = dpop_line.split_once(':').unwrap().1.trim();
    decode_jwt_part(jwt, 1)
}

#[test]
fn dpop_proof_carries_public_jwk_only_and_verifies_raw_rs_signature() {
    let key = EcPrivateJwk::generate();
    let proof = create_dpop_proof(
        &key,
        "https://oauth2.googleapis.com/token",
        "jti-123",
        Some("nonce-1"),
        1_795_521_600,
    )
    .expect("proof");
    let parts: Vec<&str> = proof.split('.').collect();
    assert_eq!(parts.len(), 3);

    let header = decode_jwt_part(&proof, 0);
    assert_eq!(header["typ"], "dpop+jwt");
    assert_eq!(header["alg"], "ES256");
    let jwk = header["jwk"].as_object().expect("jwk object");
    assert_eq!(jwk.len(), 4);
    assert!(jwk.get("d").is_none());
    assert!(jwk.get("ext").is_none());
    assert!(jwk.get("key_ops").is_none());

    let payload = decode_jwt_part(&proof, 1);
    assert_eq!(payload["jti"], "jti-123");
    assert_eq!(payload["htm"], "POST");
    assert_eq!(payload["htu"], "https://oauth2.googleapis.com/token");
    assert_eq!(payload["nonce"], "nonce-1");
    assert_eq!(payload["iat"], 1_795_521_600);

    let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).expect("sig b64");
    assert_eq!(sig_bytes.len(), 64);
    let sig = Signature::from_slice(&sig_bytes).expect("raw R||S signature");
    let x = URL_SAFE_NO_PAD.decode(&key.x).expect("x");
    let y = URL_SAFE_NO_PAD.decode(&key.y).expect("y");
    let uncompressed_point = [&[0x04_u8][..], &x, &y].concat();
    let verifier = VerifyingKey::from_sec1_bytes(&uncompressed_point).expect("verifying key");
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    verifier
        .verify(signing_input.as_bytes(), &sig)
        .expect("signature must verify");
}

#[test]
fn pasted_callback_url_validates_state_and_errors() {
    assert!(matches!(
        parse_pasted_callback("http://127.0.0.1:9999/oauth2callback?code=abc", "s1"),
        Err(GoogleOAuthError::StateMismatch)
    ));
    assert!(matches!(
        parse_pasted_callback(
            "http://127.0.0.1:9999/oauth2callback?code=abc&state=other",
            "s1"
        ),
        Err(GoogleOAuthError::StateMismatch)
    ));
    assert!(matches!(
        parse_pasted_callback(
            "http://127.0.0.1:9999/oauth2callback?error=access_denied&state=s1",
            "s1"
        ),
        Err(GoogleOAuthError::Cancelled)
    ));
    assert_eq!(
        parse_pasted_callback(
            "http://127.0.0.1:9999/oauth2callback?state=s1&code=4%2F0Aabc",
            "s1"
        )
        .expect("decoded code"),
        "4/0Aabc"
    );
}

#[test]
fn id_token_validation_checks_issuer_audience_nonce_and_expiry() {
    let now = 1_800_000_000;
    let valid = fake_id_token(json!({
        "iss": "https://accounts.google.com",
        "aud": "app-client",
        "nonce": "n1",
        "exp": now + 300,
        "sub": "user-123",
        "email": "ada@gmail.com"
    }));
    let claims = check_id_token(Some(&valid), "n1", "app-client", now).expect("valid id token");
    assert_eq!(claims.sub.as_deref(), Some("user-123"));
    assert_eq!(claims.email.as_deref(), Some("ada@gmail.com"));

    let wrong_nonce = fake_id_token(json!({
        "iss": "https://accounts.google.com",
        "aud": "app-client",
        "nonce": "wrong",
        "exp": now + 300
    }));
    assert!(matches!(
        check_id_token(Some(&wrong_nonce), "n1", "app-client", now),
        Err(GoogleOAuthError::InvalidIdToken)
    ));
}

#[nuclei::test]
async fn revoke_posts_the_token_and_reports_a_refusal() {
    let (revoke_url, recorded) = scripted_token_server(vec![
        ScriptedResponse {
            status: 200,
            headers: Vec::new(),
            body: "{}".into(),
        },
        ScriptedResponse {
            status: 400,
            headers: Vec::new(),
            body:
                json!({"error": "invalid_token", "error_description": "Token expired or revoked"})
                    .to_string(),
        },
    ])
    .await;
    let http = crate::login_http_client().expect("http client");

    revoke_token(&http, &revoke_url, "ref-1")
        .await
        .expect("Google revoked the token");
    let error = revoke_token(&http, &revoke_url, "ref-1")
        .await
        .expect_err("Google refused the token");

    assert!(error.to_string().contains("invalid_token"), "{error}");
    let recorded = recorded.lock().unwrap();
    assert!(recorded[0].starts_with("POST "), "{}", recorded[0]);
    assert!(recorded[0].ends_with("token=ref-1"), "{}", recorded[0]);
}

#[nuclei::test]
async fn refresh_names_the_clock_when_google_keeps_refusing_the_proof() {
    let refused = || ScriptedResponse {
        status: 400,
        headers: vec![("Date".into(), "Wed, 25 Nov 2026 12:00:00 GMT".into())],
        body: json!({"error": "invalid_dpop_proof"}).to_string(),
    };
    let (token_url, recorded) = scripted_token_server(vec![refused(), refused()]).await;

    let key = EcPrivateJwk::generate();
    let http = crate::login_http_client().expect("http client");
    let error = refresh_tokens(&http, &token_url, &test_client(), "ref-1", &key, None)
        .await
        .expect_err("the proof stays refused");
    assert_eq!(error.to_string(), crate::token::CHECK_CLOCK);
    assert_eq!(
        recorded.lock().unwrap().len(),
        2,
        "one retry at Google's clock"
    );
}

#[nuclei::test]
async fn refresh_handles_nonce_and_clock_skew_retries_in_one_call() {
    let server_date = "Wed, 25 Nov 2026 12:00:00 GMT";
    let (token_url, recorded) = scripted_token_server(vec![
        ScriptedResponse {
            status: 400,
            headers: vec![
                ("DPoP-Nonce".into(), "n1".into()),
                ("Date".into(), server_date.into()),
            ],
            body: json!({"error": "use_dpop_nonce"}).to_string(),
        },
        ScriptedResponse {
            status: 400,
            headers: vec![("Date".into(), server_date.into())],
            body: json!({"error": "invalid_dpop_proof"}).to_string(),
        },
        ScriptedResponse {
            status: 200,
            headers: vec![],
            body: json!({"access_token": "new-access", "expires_in": 3599}).to_string(),
        },
    ])
    .await;

    let key = EcPrivateJwk::generate();
    let http = crate::login_http_client().expect("http client");
    let refreshed = refresh_tokens(&http, &token_url, &test_client(), "ref-1", &key, None)
        .await
        .expect("refreshed after nonce + clock retry");
    assert_eq!(refreshed.access_token, "new-access");
    assert_eq!(refreshed.refresh_token, "ref-1");
    assert_eq!(refreshed.dpop_nonce.as_deref(), Some("n1"));

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let claims: Vec<Value> = requests.iter().map(|r| extract_dpop_claims(r)).collect();
    assert!(claims[0].get("nonce").is_none());
    assert_eq!(claims[1]["nonce"], "n1");
    assert_eq!(claims[2]["nonce"], "n1");
    assert_eq!(
        claims[2]["iat"],
        chrono::DateTime::parse_from_rfc2822(server_date)
            .unwrap()
            .timestamp()
    );
    assert_ne!(claims[0]["jti"], claims[1]["jti"]);
    assert_ne!(claims[1]["jti"], claims[2]["jti"]);
}

#[nuclei::test]
async fn refresh_maps_invalid_grant_and_unauthorized_client_separately() {
    let (token_url, _) = scripted_token_server(vec![ScriptedResponse {
        status: 400,
        headers: vec![],
        body: json!({"error": "invalid_grant"}).to_string(),
    }])
    .await;
    let key = EcPrivateJwk::generate();
    let err = refresh_tokens(
        &crate::login_http_client().expect("http client"),
        &token_url,
        &test_client(),
        "ref-1",
        &key,
        None,
    )
    .await
    .expect_err("must fail");
    assert!(matches!(err, GoogleOAuthError::InvalidGrant(_)), "{err:?}");

    let (token_url, _) = scripted_token_server(vec![ScriptedResponse {
        status: 401,
        headers: vec![],
        body: json!({"error": "unauthorized_client"}).to_string(),
    }])
    .await;
    let err = refresh_tokens(
        &crate::login_http_client().expect("http client"),
        &token_url,
        &test_client(),
        "ref-1",
        &key,
        None,
    )
    .await
    .expect_err("must fail");
    assert!(
        matches!(err, GoogleOAuthError::Endpoint(ref msg) if msg.contains("not authorized")),
        "{err:?}"
    );
}

#[nuclei::test]
async fn malformed_token_response_never_leaks_raw_body_into_error() {
    let (token_url, _) = scripted_token_server(vec![ScriptedResponse {
        status: 200,
        headers: vec![],
        body: r#"{"access_token":"secret-token-leak","expires_in":"not-a-number"}"#.to_owned(),
    }])
    .await;
    let key = EcPrivateJwk::generate();
    let err = refresh_tokens(
        &crate::login_http_client().expect("http client"),
        &token_url,
        &test_client(),
        "ref-1",
        &key,
        None,
    )
    .await
    .expect_err("must fail");
    let rendered = err.to_string();
    assert!(!rendered.contains("secret-token-leak"), "{rendered}");
}

#[nuclei::test]
async fn loopback_callback_completes_exchange_and_validates_scope_and_id_token() {
    let now = chrono::Utc::now().timestamp();
    let id_token = fake_id_token(json!({
        "iss": "https://accounts.google.com",
        "aud": "app-client",
        "nonce": "fixed-nonce",
        "exp": now + 600,
        "sub": "google-sub-42",
        "email": "dev@gmail.com"
    }));
    let (token_url, recorded) = scripted_token_server(vec![
        ScriptedResponse {
            status: 400,
            headers: vec![("DPoP-Nonce".into(), "exchange-nonce-1".into())],
            body: json!({"error": "use_dpop_nonce"}).to_string(),
        },
        ScriptedResponse {
            status: 200,
            headers: vec![("DPoP-Nonce".into(), "exchange-nonce-2".into())],
            body: json!({
                "access_token": "ya29.access",
                "refresh_token": "1//refresh",
                "expires_in": 3599,
                "scope": format!("openid email {QUOTA_SCOPE}"),
                "id_token": id_token
            })
            .to_string(),
        },
    ])
    .await;

    let mut options = LoginOptions::with_client(test_client());
    options.token_url = token_url;
    options.open_browser = false;
    options.force_state = Some("fixed-state".into());
    options.force_nonce = Some("fixed-nonce".into());

    let server = run_loopback_login(options).expect("start server");
    let callback_url = format!("{}?state=fixed-state&code=4%2F0Aabc", server.redirect_uri);
    let response = crate::login_http_client()
        .expect("http client")
        .get(&callback_url)
        .send()
        .await
        .expect("hit callback");
    assert_eq!(response.status(), 200);

    let tokens = server.block_until_done().await.expect("login tokens");
    assert_eq!(tokens.access_token, "ya29.access");
    assert_eq!(tokens.refresh_token, "1//refresh");
    assert_eq!(tokens.account_key.as_deref(), Some("google-sub-42"));
    assert_eq!(tokens.account_email.as_deref(), Some("dev@gmail.com"));
    assert_eq!(tokens.dpop_nonce.as_deref(), Some("exchange-nonce-2"));

    let requests = recorded.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let first = extract_dpop_claims(&requests[0]);
    let second = extract_dpop_claims(&requests[1]);
    let expected_jti = crate::dpop::code_exchange_jti("4/0Aabc");
    assert_eq!(first["jti"], expected_jti);
    assert_eq!(second["jti"], expected_jti);
    assert_eq!(second["nonce"], "exchange-nonce-1");
}
