# ctx-guard

AI 터미널 CLI(`claude`, `codex`, `agy`, `raon` 등)의 컨텍스트를 **70% 임계치**에서 자동으로 감지·압축하고, 터미널/에이전트 간 작업 맥락을 공유하는 단일 Rust 바이너리 도구입니다. (macOS & Windows 지원)

## 주요 기능

1. **이중 안전망 70% 자동 압축**
   - **경로 A (`daemon`)**: `127.0.0.1:8787` 로컬 HTTP 리버스 프록시. Anthropic / OpenAI / Gemini API 요청을 투명하게 중계(SSE 스트리밍 포함)하며, 모델 최대 컨텍스트 대비 70% 이상 시 오래된 대화와 긴 `tool_result`를 경량 LLM(Haiku / GPT-4o-mini / Gemini Flash)으로 압축합니다.
   - **경로 B (`wrap <cli>`)**: OAuth 구독 로그인 등으로 프록시를 타지 않는 CLI를 가상 터미널(PTY / Windows ConPTY)로 감싸 실행하고, 70% 도달 신호 또는 누적 바이트 임계치 + 입력 유휴(Idle) 감지 시 자동으로 `/compact` 및 5단계 요약 지시어를 주입합니다.
2. **5단계 핵심 요약 포맷 & 크로스 에이전트 공유 (`mcp`)**
   - `① 현재 목표` `② 수정된 파일 경로 및 핵심 변경점` `③ 확정된 결정사항/제약조건` `④ 미해결 에러 및 다음 액션` `⑤ 폐기된 시도`
   - Git 루트(또는 PWD) 해시 기준으로 `~/.ctx-guard/projects/<hash>.md`에 자동 저장되며, 표준 stdio MCP 서버(`ctx-guard mcp`)로 모든 AI CLI에서 즉시 조회·갱신할 수 있습니다.
3. **원클릭 자동 설치 (`install`)**
   - macOS: `LaunchAgents`, `~/.zshrc`, `~/.claude.json`, `~/.gemini/settings.json` 등 자동 구성 (기존 파일 백업)
   - Windows: 작업 스케줄러(`CtxGuardDaemon`), PowerShell `$PROFILE`, 사용자 환경변수, 전역 MCP 설정 자동 구성

## 빌드 및 설치

### macOS (zsh)
```bash
cargo build --release
./target/release/ctx-guard install
source ~/.zshrc
```

### Windows (PowerShell)
```powershell
cargo build --release
.\target\release\ctx-guard.exe install
. $PROFILE
```

## 하위 커맨드

- `ctx-guard daemon` : 로컬 HTTP 리버스 프록시 데몬 실행 (`127.0.0.1:8787`)
- `ctx-guard mcp` : 표준 stdio MCP 서버 실행
- `ctx-guard wrap <cli> [args...]` : PTY/ConPTY 래퍼로 CLI 실행
- `ctx-guard install` : 설정, 백그라운드 데몬, 쉘 래퍼, 전역 MCP 원클릭 설치
- `ctx-guard status` : 데몬 및 현재 프로젝트 컨텍스트 상태 확인
- `ctx-guard pause` / `ctx-guard resume` : 자동 압축 일시정지 / 재개
- `ctx-guard uninstall` : 데몬, 쉘 래퍼, MCP 등록 제거
