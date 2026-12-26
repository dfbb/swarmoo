use std::time::Duration;

use serde::{Deserialize, Serialize};
use swarmoo_core::CustomLlmApiConfig;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummarizeOutcome {
    Disabled,
    Summary(String),
}

#[derive(Debug, Error)]
pub enum SummarizerError {
    #[error("missing API key in env var {0}")]
    MissingApiKey(String),
    #[error("http client error: {0}")]
    Http(String),
    #[error("invalid api response: {0}")]
    InvalidResponse(String),
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 1],
    temperature: f32,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatReplyMessage,
}

#[derive(Deserialize)]
struct ChatReplyMessage {
    content: String,
}

/// Strictly opt-in OpenAI-compatible summarizer client (`rustls-tls`, zero egress by default).
#[derive(Debug, Clone)]
pub struct CustomSummarizerClient {
    http: reqwest::Client,
}

impl CustomSummarizerClient {
    pub fn new() -> Result<Self, SummarizerError> {
        let http = reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|err| SummarizerError::Http(err.to_string()))?;
        Ok(Self { http })
    }

    pub async fn summarize(
        &self,
        config: Option<&CustomLlmApiConfig>,
        prompt: &str,
    ) -> Result<SummarizeOutcome, SummarizerError> {
        let Some(cfg) = config else {
            return Ok(SummarizeOutcome::Disabled);
        };
        if cfg.base_url.trim().is_empty() {
            return Ok(SummarizeOutcome::Disabled);
        }
        let api_key = match cfg.api_key_env.as_deref() {
            Some(var) if !var.trim().is_empty() => {
                let val = std::env::var(var)
                    .map_err(|_| SummarizerError::MissingApiKey(var.to_string()))?;
                Some(val)
            }
            _ => None,
        };
        self.summarize_with_key(Some(cfg), api_key.as_deref(), prompt)
            .await
    }

    pub async fn summarize_with_key(
        &self,
        config: Option<&CustomLlmApiConfig>,
        api_key: Option<&str>,
        prompt: &str,
    ) -> Result<SummarizeOutcome, SummarizerError> {
        let Some(cfg) = config else {
            return Ok(SummarizeOutcome::Disabled);
        };
        let base = cfg.base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Ok(SummarizeOutcome::Disabled);
        }
        let url = if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{base}/chat/completions")
        };

        let mut req = self.http.post(&url).json(&ChatRequest {
            model: &cfg.model,
            messages: [ChatMessage {
                role: "user",
                content: prompt,
            }],
            temperature: 0.0,
        });
        if let Some(key) = api_key.filter(|k| !k.is_empty()) {
            req = req.bearer_auth(key);
        }

        let resp = req
            .send()
            .await
            .map_err(|err| SummarizerError::Http(err.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(SummarizerError::Http(format!("unexpected status {status}")));
        }
        let parsed: ChatResponse = resp
            .json()
            .await
            .map_err(|err| SummarizerError::InvalidResponse(err.to_string()))?;
        let content = parsed
            .choices
            .into_iter()
            .next()
            .map(|c| c.message.content.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| SummarizerError::InvalidResponse("missing choices[0].message.content".into()))?;
        Ok(SummarizeOutcome::Summary(content))
    }
}
