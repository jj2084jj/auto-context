use crate::config::Config;
use crate::project::{
    build_five_step_markdown, enforce_five_step_format, project_hash, resolve_project_root,
    save_project_summary,
};
use anyhow::Result;
use serde_json::{json, Value};
use std::path::PathBuf;
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Anthropic,
    OpenAI,
    Gemini,
}

impl Provider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAI => "openai",
            Provider::Gemini => "gemini",
        }
    }
}

const COMPACT_SYSTEM_PROMPT: &str = r#"너는 AI 코딩 에이전트의 컨텍스트 압축 엔진이다.
주어진 대화 기록과 도구 실행 결과(tool_result)를 분석하여 반드시 아래 5개 항목만 남기고 불필요한 장황한 로그와 잡담은 제거하라.
다른 서론이나 결론 없이 정확히 아래 5개 마크다운 섹션만 출력하라:

## ① 현재 목표
- 현재 해결하려는 핵심 작업과 목표

## ② 수정된 파일 경로 및 핵심 변경점
- 수정/생성된 파일 경로와 변경 요약

## ③ 확정된 결정사항/제약조건
- 아키텍처 결정, 기술 스택, 지켜야 할 제약조건

## ④ 미해결 에러 및 다음 액션
- 남은 오류, 실패 원인, 바로 이어서 해야 할 다음 단계

## ⑤ 폐기된 시도
- 시도했으나 버린 접근법이나 원복한 변경"#;

pub fn estimate_tokens(val: &Value) -> usize {
    let serialized = serde_json::to_string(val).unwrap_or_default();
    // Conservative estimate (~3.5 chars per token for mixed English/Korean/code)
    ((serialized.chars().count() as f64) / 3.5).ceil() as usize
}

pub fn extract_model(provider: Provider, path: &str, body: &Value) -> String {
    if let Some(m) = body.get("model").and_then(|v| v.as_str()) {
        return m.to_string();
    }
    if provider == Provider::Gemini {
        // e.g. /v1beta/models/gemini-2.5-pro:streamGenerateContent
        if let Some(idx) = path.find("/models/") {
            let after = &path[idx + 8..];
            let model = after.split(':').next().unwrap_or(after);
            if !model.is_empty() {
                return model.to_string();
            }
        }
    }
    match provider {
        Provider::Anthropic => "claude-sonnet-4-5".to_string(),
        Provider::OpenAI => "gpt-4o".to_string(),
        Provider::Gemini => "gemini-2.5-pro".to_string(),
    }
}

pub struct CompressionOutcome {
    pub compressed_body: Value,
    pub original_tokens: usize,
    pub new_tokens: usize,
    pub project_hash: String,
}

pub async fn maybe_compress_request(
    client: &reqwest::Client,
    config: &Config,
    provider: Provider,
    path: &str,
    mut body: Value,
    auth_header: Option<&str>,
    api_key_header: Option<&str>,
    gemini_query_key: Option<&str>,
    cwd_hint: Option<&str>,
) -> Option<CompressionOutcome> {
    let model = extract_model(provider, path, &body);
    let limit = config.context_limit_for_model(&model);
    let original_tokens = estimate_tokens(&body);
    let threshold = (limit as f64 * config.threshold_ratio) as usize;

    if original_tokens < threshold {
        return None;
    }

    info!(
        provider = provider.as_str(),
        model = %model,
        original_tokens,
        threshold,
        limit,
        "Context threshold (>=70%) reached; compressing older turns and long tool_results"
    );

    let project_root = resolve_project_root(cwd_hint.map(PathBuf::from).as_deref());
    let proj_hash = project_hash(&project_root);

    let (transcript, did_split) = extract_older_transcript(provider, &mut body);
    if !did_split || transcript.trim().is_empty() {
        return None;
    }

    let summary_raw = match call_lightweight_summarizer(
        client,
        config,
        provider,
        &transcript,
        auth_header,
        api_key_header,
        gemini_query_key,
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            warn!("Lightweight LLM summarizer failed ({e}); using deterministic 5-step fallback");
            deterministic_five_step_fallback(&transcript)
        }
    };

    let formatted_md = enforce_five_step_format(&summary_raw, &project_root, provider.as_str());
    if let Err(e) = save_project_summary(&project_root, &formatted_md) {
        warn!("Failed to save project summary: {e}");
    }

    inject_compressed_summary(provider, &mut body, &formatted_md);
    let new_tokens = estimate_tokens(&body);

    Some(CompressionOutcome {
        compressed_body: body,
        original_tokens,
        new_tokens,
        project_hash: proj_hash,
    })
}

fn extract_older_transcript(provider: Provider, body: &mut Value) -> (String, bool) {
    const KEEP_RECENT: usize = 4;
    let mut lines = Vec::new();

    match provider {
        Provider::Anthropic | Provider::OpenAI => {
            let key = if body.get("messages").is_some() {
                "messages"
            } else if body.get("input").is_some() {
                "input"
            } else {
                return (String::new(), false);
            };

            let Some(arr) = body.get_mut(key).and_then(|v| v.as_array_mut()) else {
                return (String::new(), false);
            };

            if arr.len() <= KEEP_RECENT + 1 {
                // Even if few turns, check for huge tool_result blocks we can shrink
                let mut shrunk = false;
                for msg in arr.iter_mut() {
                    if shrink_large_tool_results(msg, &mut lines) {
                        shrunk = true;
                    }
                }
                return (lines.join("\n"), shrunk);
            }

            let split_at = arr.len().saturating_sub(KEEP_RECENT);
            // Keep first message if it's a system message in OpenAI
            let start_idx = if provider == Provider::OpenAI
                && arr
                    .first()
                    .and_then(|m| m.get("role"))
                    .and_then(|r| r.as_str())
                    == Some("system")
            {
                1
            } else {
                0
            };

            if split_at <= start_idx {
                return (String::new(), false);
            }

            let older: Vec<Value> = arr.drain(start_idx..split_at).collect();
            for msg in &older {
                let role = msg
                    .get("role")
                    .and_then(|r| r.as_str())
                    .unwrap_or("unknown");
                let text = flatten_message_text(msg);
                lines.push(format!("[{role}]: {text}"));
            }

            // Also shrink oversized tool_results in the remaining recent messages
            for msg in arr.iter_mut() {
                shrink_large_tool_results(msg, &mut lines);
            }

            (lines.join("\n"), true)
        }
        Provider::Gemini => {
            let Some(arr) = body.get_mut("contents").and_then(|v| v.as_array_mut()) else {
                return (String::new(), false);
            };

            if arr.len() <= KEEP_RECENT + 1 {
                let mut shrunk = false;
                for msg in arr.iter_mut() {
                    if shrink_large_tool_results(msg, &mut lines) {
                        shrunk = true;
                    }
                }
                return (lines.join("\n"), shrunk);
            }

            let split_at = arr.len().saturating_sub(KEEP_RECENT);
            let older: Vec<Value> = arr.drain(0..split_at).collect();
            for msg in &older {
                let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("user");
                let text = flatten_message_text(msg);
                lines.push(format!("[{role}]: {text}"));
            }
            for msg in arr.iter_mut() {
                shrink_large_tool_results(msg, &mut lines);
            }
            (lines.join("\n"), true)
        }
    }
}

fn shrink_large_tool_results(msg: &mut Value, transcript_out: &mut Vec<String>) -> bool {
    const MAX_TOOL_CHARS: usize = 4000;
    let mut modified = false;

    // Anthropic: content: [{ type: "tool_result", content: "..." | [...] }]
    if let Some(arr) = msg.get_mut("content").and_then(|c| c.as_array_mut()) {
        for block in arr.iter_mut() {
            if block.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                let s = serde_json::to_string(block).unwrap_or_default();
                if s.len() > MAX_TOOL_CHARS {
                    transcript_out.push(format!(
                        "[tool_result truncated]: {}",
                        truncate_chars(&s, 2000)
                    ));
                    block["content"] = json!(format!(
                        "[ctx-guard: compressed long tool_result ({} chars)] {}",
                        s.len(),
                        truncate_chars(&s, 600)
                    ));
                    modified = true;
                }
            }
        }
    }

    // OpenAI: role == "tool", content: "..."
    if msg.get("role").and_then(|r| r.as_str()) == Some("tool") {
        if let Some(s) = msg.get("content").and_then(|c| c.as_str()) {
            if s.len() > MAX_TOOL_CHARS {
                transcript_out.push(format!("[tool]: {}", truncate_chars(s, 2000)));
                msg["content"] = json!(format!(
                    "[ctx-guard: compressed long tool output ({} chars)] {}",
                    s.len(),
                    truncate_chars(s, 600)
                ));
                modified = true;
            }
        }
    }

    // Gemini: parts: [{ functionResponse: ... }]
    if let Some(parts) = msg.get_mut("parts").and_then(|p| p.as_array_mut()) {
        for part in parts.iter_mut() {
            if part.get("functionResponse").is_some() {
                let s = serde_json::to_string(part).unwrap_or_default();
                if s.len() > MAX_TOOL_CHARS {
                    transcript_out.push(format!(
                        "[functionResponse]: {}",
                        truncate_chars(&s, 2000)
                    ));
                    if let Some(fr) = part.get_mut("functionResponse") {
                        fr["response"] = json!({
                            "ctx_guard_compressed": truncate_chars(&s, 600)
                        });
                    }
                    modified = true;
                }
            }
        }
    }

    modified
}

fn flatten_message_text(msg: &Value) -> String {
    if let Some(s) = msg.get("content").and_then(|c| c.as_str()) {
        return truncate_chars(s, 2500);
    }
    if let Some(arr) = msg.get("content").and_then(|c| c.as_array()) {
        let mut out = Vec::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                out.push(truncate_chars(t, 1500));
            } else if item.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                let s = serde_json::to_string(item).unwrap_or_default();
                out.push(format!("[tool_result]: {}", truncate_chars(&s, 1000)));
            } else if item.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
                out.push(format!("[tool_use: {name}]"));
            }
        }
        return out.join(" | ");
    }
    if let Some(parts) = msg.get("parts").and_then(|p| p.as_array()) {
        let mut out = Vec::new();
        for p in parts {
            if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                out.push(truncate_chars(t, 1500));
            } else if p.get("functionCall").is_some() {
                out.push("[functionCall]".to_string());
            } else if p.get("functionResponse").is_some() {
                let s = serde_json::to_string(p).unwrap_or_default();
                out.push(format!("[functionResponse]: {}", truncate_chars(&s, 1000)));
            }
        }
        return out.join(" | ");
    }
    truncate_chars(&serde_json::to_string(msg).unwrap_or_default(), 1000)
}

fn inject_compressed_summary(provider: Provider, body: &mut Value, summary_md: &str) {
    let banner = format!(
        "[ctx-guard 70% 자동 컨텍스트 압축 요약]\n이전 대화와 긴 도구 출력은 아래 5단계 핵심 맥락으로 압축되었습니다:\n\n{summary_md}"
    );

    match provider {
        Provider::Anthropic => {
            if let Some(arr) = body.get_mut("messages").and_then(|v| v.as_array_mut()) {
                // Ensure alternating user/assistant works cleanly by inserting a user summary + assistant ack if needed
                let first_is_user = arr
                    .first()
                    .and_then(|m| m.get("role"))
                    .and_then(|r| r.as_str())
                    == Some("user");
                if first_is_user {
                    arr.insert(
                        0,
                        json!({
                            "role": "assistant",
                            "content": "이전 작업 맥락 요약을 확인했습니다. 이어서 진행하겠습니다."
                        }),
                    );
                }
                arr.insert(
                    0,
                    json!({
                        "role": "user",
                        "content": banner
                    }),
                );
            }
        }
        Provider::OpenAI => {
            let key = if body.get("messages").is_some() {
                "messages"
            } else {
                "input"
            };
            if let Some(arr) = body.get_mut(key).and_then(|v| v.as_array_mut()) {
                let insert_pos = if arr
                    .first()
                    .and_then(|m| m.get("role"))
                    .and_then(|r| r.as_str())
                    == Some("system")
                {
                    1
                } else {
                    0
                };
                arr.insert(
                    insert_pos,
                    json!({
                        "role": "user",
                        "content": banner
                    }),
                );
            }
        }
        Provider::Gemini => {
            if let Some(arr) = body.get_mut("contents").and_then(|v| v.as_array_mut()) {
                arr.insert(
                    0,
                    json!({
                        "role": "user",
                        "parts": [{ "text": banner }]
                    }),
                );
            }
        }
    }
}

async fn call_lightweight_summarizer(
    client: &reqwest::Client,
    config: &Config,
    request_provider: Provider,
    transcript: &str,
    auth_header: Option<&str>,
    api_key_header: Option<&str>,
    gemini_query_key: Option<&str>,
) -> Result<String> {
    let target_provider = match config.summarizer.provider.as_str() {
        "anthropic" => Provider::Anthropic,
        "openai" => Provider::OpenAI,
        "gemini" => Provider::Gemini,
        _ => request_provider,
    };

    let clipped_transcript = truncate_chars(transcript, 36_000);

    match target_provider {
        Provider::Anthropic => {
            let key = config
                .summarizer
                .api_key
                .as_deref()
                .or(api_key_header)
                .or_else(|| auth_header.and_then(|h| h.strip_prefix("Bearer ")))
                .ok_or_else(|| anyhow::anyhow!("No Anthropic API key available for summarizer"))?;

            let url = format!("{}/v1/messages", config.upstreams.anthropic.trim_end_matches('/'));
            let payload = json!({
                "model": config.summarizer.anthropic_model,
                "max_tokens": 1200,
                "system": COMPACT_SYSTEM_PROMPT,
                "messages": [{
                    "role": "user",
                    "content": format!("다음 대화/로그를 5단계 포맷으로 압축하라:\n\n{clipped_transcript}")
                }]
            });

            let resp = client
                .post(&url)
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .json(&payload)
                .send()
                .await?;
            if !resp.status().is_success() {
                anyhow::bail!("Anthropic summarizer HTTP {}", resp.status());
            }
            let val: Value = resp.json().await?;
            let text = val["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            Ok(text)
        }
        Provider::OpenAI => {
            let auth = if let Some(k) = &config.summarizer.api_key {
                format!("Bearer {k}")
            } else if let Some(h) = auth_header {
                h.to_string()
            } else {
                anyhow::bail!("No OpenAI Authorization header available for summarizer");
            };

            let url = format!(
                "{}/v1/chat/completions",
                config.upstreams.openai.trim_end_matches('/')
            );
            let payload = json!({
                "model": config.summarizer.openai_model,
                "max_tokens": 1200,
                "messages": [
                    { "role": "system", "content": COMPACT_SYSTEM_PROMPT },
                    { "role": "user", "content": format!("다음 대화/로그를 5단계 포맷으로 압축하라:\n\n{clipped_transcript}") }
                ]
            });

            let resp = client
                .post(&url)
                .header("authorization", auth)
                .json(&payload)
                .send()
                .await?;
            if !resp.status().is_success() {
                anyhow::bail!("OpenAI summarizer HTTP {}", resp.status());
            }
            let val: Value = resp.json().await?;
            let text = val["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            Ok(text)
        }
        Provider::Gemini => {
            let key = config
                .summarizer
                .api_key
                .as_deref()
                .or(gemini_query_key)
                .or(api_key_header)
                .ok_or_else(|| anyhow::anyhow!("No Gemini API key available for summarizer"))?;

            let url = format!(
                "{}/v1beta/models/{}:generateContent?key={}",
                config.upstreams.gemini.trim_end_matches('/'),
                config.summarizer.gemini_model,
                key
            );
            let payload = json!({
                "systemInstruction": {
                    "parts": [{ "text": COMPACT_SYSTEM_PROMPT }]
                },
                "contents": [{
                    "role": "user",
                    "parts": [{ "text": format!("다음 대화/로그를 5단계 포맷으로 압축하라:\n\n{clipped_transcript}") }]
                }]
            });

            let resp = client.post(&url).json(&payload).send().await?;
            if !resp.status().is_success() {
                anyhow::bail!("Gemini summarizer HTTP {}", resp.status());
            }
            let val: Value = resp.json().await?;
            let text = val["candidates"][0]["content"]["parts"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            Ok(text)
        }
    }
}

fn deterministic_five_step_fallback(transcript: &str) -> String {
    let mut goals = Vec::new();
    let mut files = Vec::new();
    let mut errors = Vec::new();

    for line in transcript.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if goals.len() < 3 && trimmed.starts_with("[user]:") {
            goals.push(format!("- {}", truncate_chars(trimmed, 180)));
        }
        if files.len() < 8
            && (trimmed.contains(".rs")
                || trimmed.contains(".ts")
                || trimmed.contains(".py")
                || trimmed.contains(".json")
                || trimmed.contains(".toml")
                || trimmed.contains('/'))
        {
            files.push(format!("- {}", truncate_chars(trimmed, 160)));
        }
        if errors.len() < 5
            && (trimmed.to_lowercase().contains("error")
                || trimmed.to_lowercase().contains("failed")
                || trimmed.contains("실패"))
        {
            errors.push(format!("- {}", truncate_chars(trimmed, 180)));
        }
    }

    let g = if goals.is_empty() {
        "- 이전 대화 목표 계속 진행".to_string()
    } else {
        goals.join("\n")
    };
    let f = if files.is_empty() {
        "- (추출된 파일 경로 없음)".to_string()
    } else {
        files.join("\n")
    };
    let e = if errors.is_empty() {
        "- (추출된 미해결 에러 없음)".to_string()
    } else {
        errors.join("\n")
    };

    let root = resolve_project_root(None);
    build_five_step_markdown(
        &root,
        "fallback-extractive",
        [
            &g,
            &f,
            "- 기존 대화의 결정사항 유지",
            &e,
            "- (자동 추출 모드: 폐기된 시도 없음)",
        ],
    )
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}
