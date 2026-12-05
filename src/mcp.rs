use crate::config::{Config, RuntimeState};
use crate::project::{
    build_five_step_markdown, enforce_five_step_format, list_projects, load_project_summary,
    project_context_path, resolve_project_root, save_project_summary,
};
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

pub fn run_mcp_server() -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(out, "{}", serde_json::to_string(&err_resp)?)?;
                out.flush()?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(json!({}));

        // Notifications have no "id" -> do not emit a response
        if id.is_none() {
            continue;
        }
        let id_val = id.unwrap_or(Value::Null);

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "ctx-guard",
                    "version": env!("CARGO_PKG_VERSION")
                }
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(handle_tools_list()),
            "tools/call" => handle_tools_call(&params),
            "resources/list" => handle_resources_list(),
            "resources/read" => handle_resources_read(&params),
            _ => Err((-32601, format!("Method not found: {method}"))),
        };

        let resp = match result {
            Ok(res) => json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": res
            }),
            Err((code, msg)) => json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "error": { "code": code, "message": msg }
            }),
        };

        writeln!(out, "{}", serde_json::to_string(&resp)?)?;
        out.flush()?;
    }

    Ok(())
}

fn handle_tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "get_project_context",
                "description": "현재 프로젝트(Git 루트 또는 PWD 기준)의 최신 5단계 압축 맥락 요약을 조회합니다. 새 AI CLI 세션 시작 시 이전 작업 맥락을 즉시 이어받기 위해 사용하세요.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "cwd": {
                            "type": "string",
                            "description": "프로젝트 경로 (생략 시 현재 작업 디렉토리)"
                        }
                    }
                }
            },
            {
                "name": "update_project_context",
                "description": "현재 프로젝트의 5단계 핵심 맥락 요약(①현재 목표 ②수정된 파일 경로 및 핵심 변경점 ③확정된 결정사항/제약조건 ④미해결 에러 및 다음 액션 ⑤폐기된 시도)을 저장/갱신합니다.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "cwd": { "type": "string", "description": "프로젝트 경로 (생략 시 현재 작업 디렉토리)" },
                        "goal": { "type": "string", "description": "① 현재 목표" },
                        "modified_files": { "type": "string", "description": "② 수정된 파일 경로 및 핵심 변경점" },
                        "decisions": { "type": "string", "description": "③ 확정된 결정사항/제약조건" },
                        "open_errors_next_actions": { "type": "string", "description": "④ 미해결 에러 및 다음 액션" },
                        "discarded_attempts": { "type": "string", "description": "⑤ 폐기된 시도" },
                        "raw_markdown": { "type": "string", "description": "개별 필드 대신 전체 마크다운을 전달할 경우 사용 (자동으로 5단계 포맷 정규화)" }
                    }
                }
            },
            {
                "name": "list_projects",
                "description": "ctx-guard에 저장된 모든 프로젝트별 압축 맥락 목록과 해시/경로를 조회합니다.",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            },
            {
                "name": "get_guard_status",
                "description": "ctx-guard 데몬 및 자동 압축 상태(활성/일시정지, 누적 압축 횟수, 임계치 설정)를 조회합니다.",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            }
        ]
    })
}

fn handle_tools_call(params: &Value) -> std::result::Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or((-32602, "Missing tool name".to_string()))?;
    let args = params.get("arguments").cloned().unwrap_or(json!({}));

    match name {
        "get_project_context" => {
            let cwd = args.get("cwd").and_then(|v| v.as_str()).map(PathBuf::from);
            let (info, content) = load_project_summary(cwd.as_deref())
                .map_err(|e| (-32000, format!("Failed to load project context: {e}")))?;

            let text = match content {
                Some(md) => md,
                None => format!(
                    "저장된 압축 맥락이 아직 없습니다.\n- Project: {}\n- Hash: {}\n- Expected File: {}",
                    info.root_path, info.hash, info.context_file
                ),
            };
            Ok(json!({ "content": [{ "type": "text", "text": text }] }))
        }
        "update_project_context" => {
            let cwd = args.get("cwd").and_then(|v| v.as_str()).map(PathBuf::from);
            let root = resolve_project_root(cwd.as_deref());

            let markdown = if let Some(raw) = args.get("raw_markdown").and_then(|v| v.as_str()) {
                enforce_five_step_format(raw, &root, "mcp")
            } else {
                let g = args
                    .get("goal")
                    .and_then(|v| v.as_str())
                    .unwrap_or("- (기록 없음)");
                let m = args
                    .get("modified_files")
                    .and_then(|v| v.as_str())
                    .unwrap_or("- (기록 없음)");
                let d = args
                    .get("decisions")
                    .and_then(|v| v.as_str())
                    .unwrap_or("- (기록 없음)");
                let o = args
                    .get("open_errors_next_actions")
                    .and_then(|v| v.as_str())
                    .unwrap_or("- (기록 없음)");
                let x = args
                    .get("discarded_attempts")
                    .and_then(|v| v.as_str())
                    .unwrap_or("- (기록 없음)");
                build_five_step_markdown(&root, "mcp", [g, m, d, o, x])
            };

            let path = save_project_summary(&root, &markdown)
                .map_err(|e| (-32000, format!("Failed to save project context: {e}")))?;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("프로젝트 맥락이 5단계 포맷으로 저장되었습니다: {}\n\n{}", path.display(), markdown)
                }]
            }))
        }
        "list_projects" => {
            let projects = list_projects()
                .map_err(|e| (-32000, format!("Failed to list projects: {e}")))?;
            let text = serde_json::to_string_pretty(&projects).unwrap_or_else(|_| "[]".into());
            Ok(json!({ "content": [{ "type": "text", "text": text }] }))
        }
        "get_guard_status" => {
            let cfg = Config::load_or_create().unwrap_or_default();
            let rt = RuntimeState::load();
            let payload = json!({
                "paused": rt.paused,
                "pid": rt.pid,
                "listen_addr": cfg.listen_addr,
                "threshold_ratio": cfg.threshold_ratio,
                "compressions_total": rt.compressions_total,
                "tokens_saved_estimate": rt.tokens_saved_estimate,
                "last_compression_at": rt.last_compression_at,
                "last_project_hash": rt.last_project_hash,
            });
            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap() }]
            }))
        }
        _ => Err((-32602, format!("Unknown tool: {name}"))),
    }
}

fn handle_resources_list() -> std::result::Result<Value, (i64, String)> {
    let projects =
        list_projects().map_err(|e| (-32000, format!("Failed to list projects: {e}")))?;
    let mut resources = vec![json!({
        "uri": "ctx-guard://current",
        "name": "Current Project Context",
        "description": "현재 작업 디렉토리 기준 프로젝트의 최신 5단계 압축 맥락",
        "mimeType": "text/markdown"
    })];

    for p in projects {
        resources.push(json!({
            "uri": format!("ctx-guard://project/{}", p.hash),
            "name": format!("Project {}", p.root_path),
            "description": format!("Updated: {}", p.updated_at.unwrap_or_else(|| "unknown".into())),
            "mimeType": "text/markdown"
        }));
    }

    Ok(json!({ "resources": resources }))
}

fn handle_resources_read(params: &Value) -> std::result::Result<Value, (i64, String)> {
    let uri = params
        .get("uri")
        .and_then(|v| v.as_str())
        .ok_or((-32602, "Missing uri".to_string()))?;

    let text = if uri == "ctx-guard://current" {
        let (info, content) = load_project_summary(None)
            .map_err(|e| (-32000, format!("Failed to read current context: {e}")))?;
        content.unwrap_or_else(|| {
            format!(
                "# Context Guard Summary\n- Project: {}\n- Status: 아직 저장된 압축 맥락이 없습니다.",
                info.root_path
            )
        })
    } else if let Some(hash) = uri.strip_prefix("ctx-guard://project/") {
        let path = project_context_path(hash);
        std::fs::read_to_string(&path)
            .map_err(|e| (-32000, format!("Failed to read {}: {e}", path.display())))?
    } else {
        return Err((-32602, format!("Unknown resource URI: {uri}")));
    };

    Ok(json!({
        "contents": [{
            "uri": uri,
            "mimeType": "text/markdown",
            "text": text
        }]
    }))
}
