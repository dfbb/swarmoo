use swarmoo_core::CustomLlmApiConfig;
use swarmoo_quota::{CustomSummarizerClient, SummarizeOutcome};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[tokio::test]
async fn unconfigured_summarizer_returns_disabled_with_zero_egress() {
    let client = CustomSummarizerClient::new().unwrap();
    let out = client
        .summarize_with_key(None, None, "Summarize this diff.")
        .await
        .unwrap();
    assert_eq!(out, SummarizeOutcome::Disabled);

    let blank = CustomLlmApiConfig {
        base_url: "   ".into(),
        model: "cheap-model".into(),
        api_key_env: None,
    };
    let out2 = client
        .summarize_with_key(Some(&blank), None, "Summarize.")
        .await
        .unwrap();
    assert_eq!(out2, SummarizeOutcome::Disabled);
}

#[tokio::test]
async fn configured_summarizer_posts_chat_completions_to_loopback_server() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let mut total = 0usize;
        loop {
            let n = socket.read(&mut buf[total..]).await.unwrap();
            if n == 0 {
                break;
            }
            total += n;
            let text = String::from_utf8_lossy(&buf[..total]);
            if let Some(hdr_end) = text.find("\r\n\r\n") {
                let headers = &text[..hdr_end];
                let content_len = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if total >= hdr_end + 4 + content_len {
                    break;
                }
            }
        }
        let req_text = String::from_utf8_lossy(&buf[..total]).into_owned();
        let body = serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "Concise summary result."
                }
            }]
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(resp.as_bytes()).await.unwrap();
        req_text
    });

    let cfg = CustomLlmApiConfig {
        base_url: format!("http://{addr}/v1"),
        model: "local-mini".into(),
        api_key_env: None,
    };
    let client = CustomSummarizerClient::new().unwrap();
    let outcome = client
        .summarize_with_key(Some(&cfg), Some("test-local-token"), "Summarize status.")
        .await
        .unwrap();
    assert_eq!(
        outcome,
        SummarizeOutcome::Summary("Concise summary result.".into())
    );

    let req = server.await.unwrap();
    assert!(req.starts_with("POST /v1/chat/completions HTTP/1.1"));
    assert!(
        req.to_ascii_lowercase()
            .contains("authorization: bearer test-local-token")
    );
    let (_, raw_body) = req.split_once("\r\n\r\n").unwrap();
    let parsed: serde_json::Value = serde_json::from_str(raw_body).unwrap();
    assert_eq!(parsed["model"], "local-mini");
    assert_eq!(parsed["messages"][0]["role"], "user");
    assert_eq!(parsed["messages"][0]["content"], "Summarize status.");
}
