# YoonDB (`v0.3.0`)

**AI 에이전트 메모리와 소형 LLM 컨텍스트 보정을 위한 단일 파일 임베디드 Rust DBMS**

외부 DB 서버나 SQL 런타임 없이 단일 `.ydb` 파일 하나로 **크래시 복구 스토리지 · Git형 브랜치/타임트래블 · 하이브리드 검색(BM25 + f16 벡터) · 결정론적 컨텍스트 컴파일러**를 제공합니다.

---

## 주요 특징

- **단일 파일 · 크래시 안전 스토리지:** 듀얼 슈퍼블록(CRC32C) + Append-only WAL + 2-Barrier `fsync`로 비정상 종료 시 자동 복구
- **Git형 CoW 지식그래프:** 노드(`decision`, `fact`, `constraint`, `antipattern`, `exemplar` 등)와 엣지(`superseded_by`, `depends_on`, `derived_from`)의 원자적 커밋, 브랜치 분기, 시점 복원(`as_of`), Diff 캡슐 생성
- **하이브리드 검색 & 오프라인 폴백:** 코드 식별자(`camelCase`/`PascalCase`) + 다국어 2-gram BM25와 L2 정규화 `f16` 벡터(RRF) 결합. 임베딩 서버(Ollama / OpenAI 호환) 오프라인 시 BM25로 무중단 자동 전환
- **컨텍스트 컴파일러 (`ydb_compile_context`):** 폐기된 규칙(`superseded_by`)을 자동 차단하고, 1-Hop 전제조건을 확장해 토큰 예산 내 4단 스키마(`[MUST OBEY]` · `[AVOID]` · `[REFERENCE EXAMPLES]` · `[CONTEXT]`)로 패킹
- **멀티 인터페이스 & 4-채널 배포:** MCP Stdio 서버, CLI (`--json -` 파이프), C-ABI 동적 라이브러리(`.dll` / `.dylib` / `.so`), `.NET 8/9/10` Native AOT(`YoonDb`), Python `ctypes`(`yoondb`), npm(`yoondb`), Homebrew(`yoondb`)

---

## 빠른 시작

### 설치 (4-채널 원커맨드)
```bash
# 1) npm / npx (Node.js 22+)
npx -y yoondb --help

# 2) PyPI / uvx (Python 3.9+, ctypes FFI + CLI 포함)
pip install yoondb        # 또는 uvx yoondb --help

# 3) Homebrew (macOS / Linux x86_64)
brew install JungHyunY/tap/yoondb

# 4) .NET 8 / 9 / 10 (NuGet Multi-RID + Native AOT)
dotnet add package YoonDb
```

### 소스 빌드
```bash
cargo test --workspace
cargo build --release
```
`target/release/`에 CLI 바이너리(`yoondb`)와 C-ABI 라이브러리(`yoondb_ffi.dll` / `libyoondb_ffi.dylib` / `libyoondb_ffi.so`)가 생성됩니다.
태그 릴리즈 아티팩트는 [Releases](../../releases)에서 OS별 바이너리를 직접 받을 수 있습니다.

### CLI 기본 사용
```bash
# 1) 노드 커밋 (stdin JSON)
echo '{"branch":"main","message":"init rule","upsert_nodes":[{"id":"c-utc","node_type":"constraint","project":"my-app","title":"UTC 저장 원칙","content":"모든 DB 타임스탬프는 UTC ISO-8601로 저장한다."}]}' \
  | yoondb commit --db ./memory.ydb --json -

# 2) 하이브리드 검색
echo '{"lexical":"UTC 타임스탬프","limit":5}' \
  | yoondb query --db ./memory.ydb --json -

# 3) 토큰 예산 기반 컨텍스트 컴파일
echo '{"project":"my-app","profile":"agent","query":"타임스탬프 저장"}' \
  | yoondb compile --db ./memory.ydb --json -

# 4) 임베딩 동기화 (선택)
yoondb sync --db ./memory.ydb --ollama-url http://127.0.0.1:11434 --model bge-m3
```

---

## MCP 서버 연동 (AI 코딩 에이전트)

MCP 호환 클라이언트 설정에 아래 항목을 추가합니다. 호출 단위로 공유/배타 락을 짧게 점유하므로 여러 에이전트가 동일 `.ydb` 파일을 안전하게 공유할 수 있습니다.

```json
{
  "mcpServers": {
    "yoondb": {
      "command": "/path/to/yoondb",
      "args": [
        "mcp",
        "--db", "./memory.ydb",
        "--ollama-url", "[http://127.0.0.1:11434](http://127.0.0.1:11434)",
        "--model", "bge-m3"
      ]
    }
  }
}
```
*(임베딩 서버 없이 사용하려면 `--ollama-url`, `--model` 인자를 생략하세요.)*

**제공 MCP 도구:** `ydb_commit` · `ydb_branch` · `ydb_query_hybrid` · `ydb_compile_context` · `ydb_diff_capsule` · `ydb_sync_embeddings`

---

## 컨텍스트 컴파일러 프로파일

작업 성격에 따라 `profile` 값으로 토큰 예산과 Few-Shot 비중을 조절합니다.

| `profile` | 기본 예산 | 용도 |
| :--- | :---: | :--- |
| `"agent"` *(기본)* | `2,000` 토큰 | 코딩 에이전트용 — 불변 규칙(`constraint`)·오답 패턴(`antipattern`)·의존성 문맥 중심 |
| `"small_llm"` | `1,000` 토큰 | 로컬 소형 모델(3B~8B)용 — 검증된 정답 예시(`exemplar`) 비중을 높여 포맷·분류 안정화 |

### 소형 LLM A/B 평가 요약
정적 분석 분류 태스크(12건, 로컬 `gemma4:latest`, `temperature: 0.0`, JSON 강제 옵션 미사용, `num_predict: 1024`)에서 구규칙이 혼재된 평면 프롬프트와 `ydb_compile_context(profile: "small_llm")`를 비교한 결과입니다.

| 지표 | 평면 프롬프트 | YoonDB (`small_llm`) |
| :--- | :---: | :---: |
| 엄격 Raw JSON 준수율 | 0.0% | **100.0%** |
| 오탐률 (FPR) | 12.5% | **0.0%** |
| 평균 생성 토큰 수 | 400.2 | **31.2 (-92.2%)** |
| 평균 응답 시간 | 12.18 s | **2.68 s (4.5x)** |

---

## 언어 바인딩 & 연동

- **C-ABI (`yoondb-ffi`):** UTF-8 JSON 문자열 기반 인터페이스로 Python(`ctypes`), Node.js, C/C++ 등에서 로드 가능
- **.NET 8 / 9 / 10 (`bindings/csharp/YoonDb`):** `[LibraryImport]` 기반 Native AOT 호환 관리형 래퍼 제공
- **Docker:** 순수 Rust(`rustls`) 기반으로 OpenSSL 의존성 없이 멀티스테이지 빌드 가능

---

## 설계 범위 (Design Scope)

- **권장 규모:** 수천 건 단위의 에이전트 메모리, 도메인 규칙 저장소, 로컬 RAG 워크로드에 최적화되어 있습니다.
- **로컬 디스크 전용:** OS 파일 락(`flock` / Windows LockFile)을 사용하므로 NFS/SMB 네트워크 드라이브나 무상태 서버리스 환경에는 적합하지 않습니다.
- **저장 형식:** 현재 버전은 평문 JSON 프레임으로 저장됩니다. 민감 데이터 적재 시 디스크 암호화 볼륨 사용을 권장합니다.

---

## 버전 이력 (Changelog)

- **`v0.3.0`:** 4-채널 원커맨드 배포 파이프라인(NuGet Multi-RID + OIDC, Homebrew Tap, npm `optionalDependencies` + Provenance, PyPI `ctypes` 4-OS 휠 + OIDC), Linux `glibc 2.28`(`cargo-zigbuild`) 통일, `.NET 8/9/10` Native AOT 소스 생성, Python `yoondb` SDK, CLI `--version`/`--help` 지원.
- **`v0.2.0`:** 6단계 결정론적 컨텍스트 컴파일러(`ydb_compile_context`, `agent`/`small_llm` 프로파일, `superseded_by` 프루닝, 1-Hop 확장), 락-프리 임베딩 동기화/조회, C# 강타입 `CompileContextRequest` 바인딩.

## License

MIT
