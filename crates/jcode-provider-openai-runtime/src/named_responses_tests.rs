use super::*;
use futures::{SinkExt, StreamExt};
use jcode_base::config::{NamedProviderAuth, NamedProviderConfig};

fn profile(base: String, key: &str) -> NamedProviderConfig {
    NamedProviderConfig {
        api: Some("responses".into()),
        base_url: base,
        api_key: Some(key.into()),
        default_model: Some("future-native-2099".into()),
        model_catalog: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn named_responses_websocket_handshake_auth_and_identity_isolation() {
    let _env = jcode_base::storage::lock_test_env();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let provider =
        OpenAIProvider::new_named_responses("cxyrs", &profile(base.clone(), "cxyrs-secret"))
            .unwrap();
    let other = OpenAIProvider::new_named_responses(
        "other",
        &profile("http://127.0.0.1:1/v1".into(), "other-secret"),
    )
    .unwrap();
    assert_eq!(provider.name(), "cxyrs");
    assert_eq!(other.name(), "other");
    assert_eq!(provider.model(), "future-native-2099");
    assert_eq!(
        provider.direct_openai_compatible_route_parts().unwrap().1,
        "openai-compatible:cxyrs"
    );
    assert_eq!(
        other.direct_openai_compatible_route_parts().unwrap().1,
        "openai-compatible:other"
    );
    assert_eq!(provider.fork().name(), "cxyrs");
    assert!(provider.set_oauth_account(Some("unrelated")).is_err());
    provider.set_transport("websocket").unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_hdr_async(
            tcp,
            |req: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                assert_eq!(req.uri().path(), "/v1/responses");
                assert_eq!(req.headers()["authorization"], "Bearer cxyrs-secret");
                assert!(req.headers().get("chatgpt-account-id").is_none());
                Ok(response)
            },
        )
        .await
        .unwrap();
        let request: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(request["type"], "response.create");
        assert_eq!(request["model"], "future-native-2099");
        for event in [
            serde_json::json!({"type":"response.created","response":{"id":"resp_named"}}),
            serde_json::json!({"type":"response.output_text.delta","delta":"named works"}),
            serde_json::json!({"type":"response.completed","response":{"id":"resp_named","status":"completed","output":[]}}),
        ] {
            ws.send(WsMessage::Text(event.to_string())).await.unwrap();
        }
    });
    let mut stream = provider
        .complete(&[ChatMessage::user("hello")], &[], "test", None)
        .await
        .unwrap();
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        if let StreamEvent::TextDelta(delta) = event.unwrap() {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "named works");
    server.await.unwrap();
    assert_eq!(other.model(), "future-native-2099");
}

#[test]
fn named_responses_rejects_unsupported_auth_and_request_overrides() {
    let _env = jcode_base::storage::lock_test_env();
    for auth in [NamedProviderAuth::None, NamedProviderAuth::Header] {
        let mut config = profile("http://127.0.0.1:8317/v1".into(), "key");
        config.auth = auth;
        assert!(OpenAIProvider::new_named_responses("cxyrs", &config).is_err());
    }
    let mut config = profile("http://127.0.0.1:8317/v1".into(), "key");
    config.headers.insert("x-api-key".into(), "secret".into());
    assert!(OpenAIProvider::new_named_responses("cxyrs", &config).is_err());
}

#[tokio::test]
async fn named_responses_catalog_force_refresh_and_last_good() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _env = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let old_home = std::env::var_os("JCODE_HOME");
    jcode_base::env::set_var("JCODE_HOME", home.path());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let provider = OpenAIProvider::new_named_responses(
        "responses-catalog-test",
        &profile(base.clone(), "catalog-key"),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        // Both explicit refreshes must reach the server, even with a fresh cache.
        for model in ["arbitrary-future-2099", "arbitrary-future-2100"] {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 8192];
            let n = tcp.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..n]);
            assert!(request.starts_with("GET /v1/models "));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer catalog-key")
            );
            let body = serde_json::json!({"object":"list","data":[{"id":model,"object":"model"}]})
                .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            tcp.write_all(response.as_bytes()).await.unwrap();
        }
    });
    provider.prefetch_models().await.unwrap();
    for model in ["arbitrary-future-2100"] {
        provider.refresh_model_catalog().await.unwrap();
        assert!(
            provider
                .available_models_for_switching()
                .contains(&model.to_owned())
        );
        assert!(
            provider
                .model_routes()
                .iter()
                .any(|route| route.model == model
                    && route.api_method == "openai-compatible:responses-catalog-test")
        );
        provider.set_model(model).unwrap();
        assert_eq!(provider.model_id().await, model);
    }
    server.await.unwrap();
    assert!(provider.refresh_model_catalog().await.is_err());
    assert!(
        provider
            .available_models_for_switching()
            .contains(&"arbitrary-future-2100".into())
    );
    if let Some(value) = old_home {
        jcode_base::env::set_var("JCODE_HOME", value);
    } else {
        jcode_base::env::remove_var("JCODE_HOME");
    }
}
