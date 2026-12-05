use crate::config::Config;
use anyhow::Result;
use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub const SECTION_TITLES: [&str; 5] = [
    "① 현재 목표",
    "② 수정된 파일 경로 및 핵심 변경점",
    "③ 확정된 결정사항/제약조건",
    "④ 미해결 에러 및 다음 액션",
    "⑤ 폐기된 시도",
];

#[derive(Debug, Clone, Serialize)]
pub struct ProjectInfo {
    pub hash: String,
    pub root_path: String,
    pub context_file: String,
    pub updated_at: Option<String>,
    pub exists: bool,
}

pub fn resolve_project_root(cwd: Option<&Path>) -> PathBuf {
    let start = match cwd {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().unwrap_or_else(|_| Config::home_dir()),
    };

    let mut cur = start.as_path();
    loop {
        if cur.join(".git").exists() {
            return cur.to_path_buf();
        }
        match cur.parent() {
            Some(parent) => cur = parent,
            None => break,
        }
    }
    start
}

pub fn normalize_path_for_hash(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canonical.to_string_lossy().replace('\\', "/");
    // Strip Windows extended-length prefix if present
    s.strip_prefix("//?/").unwrap_or(&s).to_string()
}

pub fn project_hash(root: &Path) -> String {
    let normalized = normalize_path_for_hash(root);
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..8])
}

pub fn project_context_path(hash: &str) -> PathBuf {
    Config::projects_dir().join(format!("{hash}.md"))
}

pub fn build_five_step_markdown(
    project_root: &Path,
    source: &str,
    sections: [&str; 5],
) -> String {
    let now = Utc::now().to_rfc3339();
    let root_str = normalize_path_for_hash(project_root);
    format!(
        "# Context Guard Summary\n- Project: {root_str}\n- Updated: {now}\n- Source: {source}\n\n## {}\n{}\n\n## {}\n{}\n\n## {}\n{}\n\n## {}\n{}\n\n## {}\n{}\n",
        SECTION_TITLES[0],
        sections[0].trim(),
        SECTION_TITLES[1],
        sections[1].trim(),
        SECTION_TITLES[2],
        sections[2].trim(),
        SECTION_TITLES[3],
        sections[3].trim(),
        SECTION_TITLES[4],
        sections[4].trim(),
    )
}

/// Normalizes arbitrary LLM output so that ONLY the 5 required sections are preserved.
pub fn enforce_five_step_format(raw: &str, project_root: &Path, source: &str) -> String {
    let mut extracted = [
        String::from("- (기록 없음)"),
        String::from("- (기록 없음)"),
        String::from("- (기록 없음)"),
        String::from("- (기록 없음)"),
        String::from("- (기록 없음)"),
    ];

    let markers = [
        &["①", "1.", "1)", "현재 목표"][..],
        &["②", "2.", "2)", "수정된 파일"][..],
        &["③", "3.", "3)", "확정된 결정", "결정사항"][..],
        &["④", "4.", "4)", "미해결 에러", "다음 액션"][..],
        &["⑤", "5.", "5)", "폐기된 시도"][..],
    ];

    let mut current_idx: Option<usize> = None;
    let mut buckets: [Vec<String>; 5] = Default::default();

    for line in raw.lines() {
        let trimmed = line.trim();
        let mut matched_idx = None;

        // Check if this line starts a new numbered section
        let is_header_like = trimmed.starts_with('#')
            || trimmed.starts_with('①')
            || trimmed.starts_with('②')
            || trimmed.starts_with('③')
            || trimmed.starts_with('④')
            || trimmed.starts_with('⑤')
            || trimmed.starts_with("1.")
            || trimmed.starts_with("2.")
            || trimmed.starts_with("3.")
            || trimmed.starts_with("4.")
            || trimmed.starts_with("5.");

        if is_header_like {
            for (idx, keys) in markers.iter().enumerate() {
                if keys.iter().any(|k| trimmed.contains(k)) {
                    matched_idx = Some(idx);
                    break;
                }
            }
        }

        if let Some(idx) = matched_idx {
            current_idx = Some(idx);
            // Check if there's inline content after a colon on the same line
            if let Some(pos) = trimmed.find(':') {
                let after = trimmed[pos + 1..].trim();
                if !after.is_empty() {
                    buckets[idx].push(after.to_string());
                }
            }
        } else if let Some(idx) = current_idx {
            if !trimmed.is_empty() {
                buckets[idx].push(line.to_string());
            }
        }
    }

    for (i, b) in buckets.iter().enumerate() {
        let joined = b.join("\n").trim().to_string();
        if !joined.is_empty() {
            extracted[i] = joined;
        }
    }

    // If nothing matched at all, put the raw text into ① 현재 목표
    if buckets.iter().all(|b| b.is_empty()) && !raw.trim().is_empty() {
        extracted[0] = raw.trim().to_string();
    }

    build_five_step_markdown(
        project_root,
        source,
        [
            &extracted[0],
            &extracted[1],
            &extracted[2],
            &extracted[3],
            &extracted[4],
        ],
    )
}

pub fn save_project_summary(project_root: &Path, markdown: &str) -> Result<PathBuf> {
    Config::ensure_dirs()?;
    let hash = project_hash(project_root);
    let path = project_context_path(&hash);
    fs::write(&path, markdown)?;
    Ok(path)
}

pub fn load_project_summary(cwd: Option<&Path>) -> Result<(ProjectInfo, Option<String>)> {
    let root = resolve_project_root(cwd);
    let hash = project_hash(&root);
    let path = project_context_path(&hash);
    if path.exists() {
        let content = fs::read_to_string(&path)?;
        let updated_at = content
            .lines()
            .find_map(|l| l.strip_prefix("- Updated:").map(|s| s.trim().to_string()));
        Ok((
            ProjectInfo {
                hash,
                root_path: normalize_path_for_hash(&root),
                context_file: path.to_string_lossy().to_string(),
                updated_at,
                exists: true,
            },
            Some(content),
        ))
    } else {
        Ok((
            ProjectInfo {
                hash,
                root_path: normalize_path_for_hash(&root),
                context_file: path.to_string_lossy().to_string(),
                updated_at: None,
                exists: false,
            },
            None,
        ))
    }
}

pub fn list_projects() -> Result<Vec<ProjectInfo>> {
    Config::ensure_dirs()?;
    let mut out = Vec::new();
    for entry in fs::read_dir(Config::projects_dir())? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("md") {
            let hash = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let content = fs::read_to_string(&path).unwrap_or_default();
            let root_path = content
                .lines()
                .find_map(|l| l.strip_prefix("- Project:").map(|s| s.trim().to_string()))
                .unwrap_or_else(|| "unknown".to_string());
            let updated_at = content
                .lines()
                .find_map(|l| l.strip_prefix("- Updated:").map(|s| s.trim().to_string()));
            out.push(ProjectInfo {
                hash,
                root_path,
                context_file: path.to_string_lossy().to_string(),
                updated_at,
                exists: true,
            });
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(out)
}
