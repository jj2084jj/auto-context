<div align="center">

<img width="120" height="120" alt="ctx-guard logo" src="https://github.com/user-attachments/assets/5ab3242c-1aa9-4649-9762-6fc41609325f" />

# ctx-guard

**70% 컨텍스트 자동 압축 & 크로스 에이전트 맥락 브리지**

[기능](#-주요-기능) · [설치](#-빌드-및-설치) · [커맨드](#-하위-커맨드) · [아키텍처](#-동작-구조)

[https://img.shields.io/badge/Rust-100%25-000000?style=flat-square&logo=rust]
[https://img.shields.io/badge/Platform-macOS%20%7C%20Windows-0ea5e9?style=flat-square]
[https://img.shields.io/badge/MCP-stdio%20Server-6366f1?style=flat-square]

</div>

---

AI 코딩 CLI(`claude`, `codex`, `agy`, `raon` 등)가 **컨텍스트 한계의 70%**에 도달하는 순간을 자동으로 감지·압축하고, 어떤 터미널이나 에이전트를 새로 열어도 작업 맥락을 즉시 이어받을 수 있게 해주는 단일 Rust 바이너리입니다.

## ✨ 주요 기능

- **경로 A: 로컬 HTTP 리버스 프록시 (`daemon`)** — `127.0.0.1:8787`에서 Anthropic · OpenAI · Gemini API 요청을 SSE 스트리밍까지 투명하게 중계합니다. 모델 최대 컨텍스트 대비 70% 이상 도달 시 오래된 대화와 긴 `tool_result`를 경량 LLM(Haiku / GPT-4o-mini / Gemini Flash)으로 즉시 압축해 교체 전송합니다.
- **경로 B: PTY/ConPTY 터미널 래퍼 (`wrap`)** — OAuth 구독 로그인 등으로 프록시를 우회하는 CLI(`agy` 등)를 가상 터미널로 감싸 실행합니다. 출력 스트림의 70% 도달 신호 또는 누적 바이트 임계치 + 입력 유휴(Idle) 상태를 감지해 `/compact`와 5단계 요약 지시어를 자동 주입합니다.
- **5단계 핵심 요약 강제** — 압축 시 불필요한 로그는 걷어내고 반드시 아래 5개 섹션만 남깁니다.
  `① 현재 목표` · `② 수정된 파일 경로 및 핵심 변경점` · `③ 확정된 결정사항/제약조건` · `④ 미해결 에러 및 다음 액션` · `⑤ 폐기된 시도`
- **크로스 에이전트 MCP 공유 (`mcp`)** — 요약본을 Git 루트(또는 PWD) 해시 기준 `~/.ctx-guard/projects/<hash>.md`에 저장합니다. 표준 stdio MCP 서버로 동작해 어떤 AI CLI를 새로 켜든 최신 맥락을 바로 조회·갱신합니다.
- **원클릭 자동 설치 (`install`)** — macOS(`LaunchAgents`, `~/.zshrc`)와 Windows(작업 스케줄러 `CtxGuardDaemon`, PowerShell `$PROFILE`, 사용자 환경변수)는 물론 `~/.claude.json`, `~/.gemini/settings.json` 등 전역 MCP 설정까지 기존 파일 백업 후 자동 등록합니다.
- **단일 Rust 바이너리, zero runtime** — Electron이나 Node 런타임 없이 네이티브로 가볍게 상주합니다.

## ⚡ 빌드 및 설치

### macOS (zsh)

```zsh
git clone [https://github.com/jj2084jj/auto-context.git](https://github.com/jj2084jj/auto-context.git)
cd auto-context
cargo build --release
./target/release/ctx-guard install && source ~/.zshrc
```

### Windows (PowerShell)

```powershell
git clone [https://github.com/jj2084jj/auto-context.git](https://github.com/jj2084jj/auto-context.git)
cd auto-context
cargo build --release
.\target\release\ctx-guard.exe install
. $PROFILE
```

## 🛠 하위 커맨드

| 커맨드 | 설명 |
| :--- | :--- |
| `ctx-guard daemon` | 로컬 HTTP 리버스 프록시 데몬 실행 (`127.0.0.1:8787`) |
| `ctx-guard mcp` | 표준 stdio MCP 서버 실행 (프로젝트 맥락 조회/갱신 툴 & 리소스) |
| `ctx-guard wrap <cli>` | PTY/ConPTY 래퍼로 CLI 실행 (70% 감지 및 Idle 시 `/compact` 자동 주입) |
| `ctx-guard install` | 설정, 백그라운드 데몬, 쉘 래퍼, 전역 MCP 원클릭 설치 |
| `ctx-guard status` | 데몬 상태, 누적 압축 횟수, 현재 프로젝트 맥락 파일 확인 |
| `ctx-guard pause` / `resume` | 프록시 중계는 유지한 채 자동 압축만 일시정지 / 재개 |
| `ctx-guard uninstall` | 백그라운드 서비스, 쉘 래퍼, MCP 등록 깔끔하게 제거 |

## 🧩 동작 구조

```text
  [claude / codex / agy / raon]
         │               │
         │ (API 요청)     │ (OAuth / 대화형 TUI)
         ▼               ▼
   ctx-guard daemon    ctx-guard wrap (PTY / ConPTY)
   (127.0.0.1:8787)    (70% 신호 + Idle 감지 → /compact)
         │               │
         └───────┬───────┘
                 ▼
    ~/.ctx-guard/projects/<hash>.md  (5단계 핵심 요약)
                 │
                 ▼
          ctx-guard mcp (stdio)  ──▶  모든 새 AI CLI 세션에서 즉시 이어받기
```
