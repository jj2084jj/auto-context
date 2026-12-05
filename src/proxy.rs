use crate::compressor::{maybe_compress_request, Provider};
use crate::config::{Config, RuntimeState};
use anyhow::Result;
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Json, Router,
};
use bytes::Bytes;
use chrono::Utc;
use futures_util::StreamExt;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{error, info};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub client: reqwest::Client,
    pub runtime: Arc<RwLock<RuntimeState>>,
}

pub async fn run_daemon(config: Config) -> Result<()> {
    let mut rt = RuntimeState::load();
    rt.pid = Some(std::process::id());
    let _ = rt.save();

    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(16)
        .build()?;

    let state = AppState {
        config: Arc::new(config.clone()),
        client,
        runtime: Arc::new(RwLock::new(rt)),
    };

    let app = Router::new()
        .route("/__ctx_guard/status", get(handle_status))
        .route("/__ctx_guard/pause", post(handle_pause))
        .route("/__ctx_guard/resume", post(handle_resume))
        .fallback(any(handle_proxy))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&config.listen_addr).await?;
    info!("ctx-guard daemon listening on http://{}", config.listen_addr);
    axum::serve(listener, app).await?;
    Ok(())
}

async fn handle_status(State(state): State<AppState>) -> impl IntoResponse {
    let rt = state.runtime.read().await.clone();
    Json(serde_json::json!({
        "status": "running",
        "paused": rt.paused,
        "pid": rt.pid,
        "listen_addr": state.config.listen_addr,
        "threshold_ratio": state.config.threshold_ratio,
        "compressions_total": rt.compressions_total,
        "tokens_saved_estimate": rt.tokens_saved_estimate,
        "last_compression_at": rt.last_compression_at,
        "last_project_hash": rt.last_project_hash,
    }))
}

async fn handle_pause(State(state): State<AppState>) -> impl IntoResponse {
    let mut rt = state.runtime.write().await;
    rt.paused = true;
    let _ = rt.save();
    Json(serde_json::json!({ "paused": true }))
}

async fn handle_resume(State(state): State<AppState>) -> impl IntoResponse {
    let mut rt = state.runtime.write().await;
    rt.paused = false;
    let _ = rt.save();
    Json(serde_json::json!({ "paused": false }))
}

fn resolve_target(
    config: &Config,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<(Provider, String, String)> {
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());

    if let Some(rest) = path_and_query.strip_prefix("/anthropic") {
        let rest = if rest.is_empty() { "/" } else { rest };
        let url = format!("{}{}", config.upstreams.anthropic.trim_end_matches('/'), rest);
        return Some((Provider::Anthropic, rest.to_string(), url));
    }
    if let Some(rest) = path_and_query.strip_prefix("/openai") {
        let rest = if rest.is_empty() { "/" } else { rest };
        let url = format!("{}{}", config.upstreams.openai.trim_end_matches('/'), rest);
        return Some((Provider::OpenAI, rest.to_string(), url));
    }
    if let Some(rest) = path_and_query.strip_prefix("/gemini") {
        let rest = if rest.is_empty() { "/" } else { rest };
        let url = format!("{}{}", config.upstreams.gemini.trim_end_matches('/'), rest);
        return Some((Provider::Gemini, rest.to_string(), url));
    }

    let path = uri.path();
    if path.starts_with("/v1/messages") || headers.contains_key("anthropic-version") {
        let url = format!(
            "{}{}",
            config.upstreams.anthropic.trim_end_matches('/'),
            path_and_query
        );
        return Some((Provider::Anthropic, path_and_query.to_string(), url));
    }

    if path.starts_with("/v1beta/")
        || path.contains(":generateContent")
        || path.contains(":streamGenerateContent")
        || headers.contains_key("x-goog-api-key")
    {
        let url = format!(
            "{}{}",
            config.upstreams.gemini.trim_end_matches('/'),
            path_and_query
        );
        return Some((Provider::Gemini, path_and_query.to_string(), url));
    }

    if path.starts_with("/v1/") {
        let url = format!(
            "{}{}",
            config.upstreams.openai.trim_end_matches('/'),
            path_and_query
        );
        return Some((Provider::OpenAI, path_and_query.to_string(), url));
    }

    None
}

async fn handle_proxy(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body_bytes: Bytes,
) -> Response {
    let Some((provider, upstream_path, target_url)) =
        resolve_target(&state.config, &uri, &headers)
    else {
        return (
            StatusCode::BAD_GATEWAY,
            "ctx-guard: could not determine upstream AI provider for path",
        )
            .into_response();
    };

    let mut forward_body = body_bytes;
    let is_paused = state.runtime.read().await.paused;

    if !is_paused && method == Method::POST && !forward_body.is_empty() {
        if let Ok(json_val) = serde_json::from_slice::<Value>(&forward_body) {
            let auth_header = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let api_key_header = headers
                .get("x-api-key")
                .or_else(|| headers.get("x-goog-api-key"))
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let gemini_query_key = uri.query().and_then(|q| {
                q.split('&')
                    .find_map(|kv| kv.strip_prefix("key=").map(str::to_string))
            });
            let cwd_hint = headers
                .get("x-ctx-guard-cwd")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);

            if let Some(outcome) = maybe_compress_request(
                &state.client,
                &state.config,
                provider,
                &upstream_path,
                json_val,
                auth_header.as_deref(),
                api_key_header.as_deref(),
                gemini_query_key.as_deref(),
                cwd_hint.as_deref(),
            )
            .await
            {
                if let Ok(new_bytes) = serde_json::to_vec(&outcome.compressed_body) {
                    forward_body = Bytes::from(new_bytes);
                    let saved = outcome.original_tokens.saturating_sub(outcome.new_tokens) as u64;
                    let mut rt = state.runtime.write().await;
                    rt.compressions_total += 1;
                    rt.tokens_saved_estimate += saved;
                    rt.last_compression_at = Some(Utc::now().to_rfc3339());
                    rt.last_project_hash = Some(outcome.project_hash);
                    let _ = rt.save();
                    info!(
                        original_tokens = outcome.original_tokens,
                        new_tokens = outcome.new_tokens,
                        saved,
                        "Context compressed successfully"
                    );
                }
            }
        }
    }

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::POST);
    let mut req_builder = state.client.request(req_method, &target_url);

    for (name, val) in headers.iter() {
        let n = name.as_str().to_ascii_lowercase();
        if matches!(
            n.as_str(),
            "host" | "content-length" | "connection" | "transfer-encoding" | "x-ctx-guard-cwd"
        ) {
            continue;
        }
        if let Ok(v) = val.to_str() {
            req_builder = req_builder.header(name.as_str(), v);
        }
    }

    if !forward_body.is_empty() {
        req_builder = req_builder.body(forward_body);
    }

    let upstream_resp = match req_builder.send().await {
        Ok(r) => r,
        Err(e) => {
            error!("Upstream request to {target_url} failed: {e}");
            return (
                StatusCode::BAD_GATEWAY,
                format!("ctx-guard upstream error: {e}"),
            )
                .into_response();
        }
    };

    let status =
        StatusCode::from_u16(upstream_resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);

    let mut resp_headers = HeaderMap::new();
    for (name, val) in upstream_resp.headers().iter() {
        let n = name.as_str().to_ascii_lowercase();
        if matches!(n.as_str(), "transfer-encoding" | "connection") {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(name.as_str().as_bytes()),
            HeaderValue::from_bytes(val.as_bytes()),
        ) {
            resp_headers.insert(hn, hv);
        }
    }

    let stream = upstream_resp
        .bytes_stream()
        .map(|chunk| chunk.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e)));

    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    *response.headers_mut() = resp_headers;
    response
}
