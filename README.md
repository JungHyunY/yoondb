# YoonDB (`v0.5.0`)

**AI 에이전트들이 함께 쓰는 기억.** A memory that AI agents share: your rules, decisions and facts in one file on your computer, handed to every agent when it needs them, and changed only with your approval.

Inside: a single-file embedded Rust knowledge graph, a deterministic context compiler, a local multi-client server, and the zero-build **YoonDB Studio** web UI.

---

## Core Capabilities

- **Crash-Safe Single File:** Dual 4KB CRC32C superblocks, append-only WAL, 2-barrier `fsync`, and automatic torn-write recovery.
- **Git-Style CoW DAG:** Atomic node/edge commits (`decision`, `fact`, `constraint`, `antipattern`, `exemplar`), branching, time-travel (`as_of`), and diff capsules.
- **Hybrid Search & Offline Fallback:** Code-identifier + multilingual 2-gram BM25 fused with L2-normalized `f16` vectors (RRF); falls back seamlessly to BM25 when embedding endpoints are offline.
- **Deterministic Context Compiler (`ydb_compile_context`):** Prunes `superseded_by` rules, expands optional 1-hop `depends_on`/`derived_from` prerequisites, and packs within `max_tokens` across `compact` (`en_dense` default), `small_llm`, and `agent` profiles (`dense`, `markdown`, `xml`).
- **Multi-Client Server & Actor Audit:** `yoondb serve` exposes REST, Streamable HTTP MCP (with per-session `Mcp-Session-Id` isolation), and the embedded **YoonDB Studio** UI on a single port with `actor_id` attribution and Append-Only `.audit.jsonl` logs.

---

## 5-Second One-Command Install (`v0.5.0`)

Supported platforms: **Windows (`x86_64`)**, **Linux (`x86_64`, `glibc 2.28+`)**, and **macOS (`arm64` / `x86_64`)**.

```bash
# npm / npx (Node.js 22+)
# Platform packages: @yoondb/cli-win32-x64, @yoondb/cli-linux-x64-gnu,
#                    @yoondb/cli-darwin-arm64, @yoondb/cli-darwin-x64
npx -y yoondb --version
npx -y yoondb serve --db ./memory.ydb

# PyPI / uvx (Python 3.9+, includes CLI + ctypes FFI)
pip install yoondb
uvx yoondb --version

# .NET 8 / 9 / 10 (NuGet Multi-RID + Native AOT)
dotnet add package YoonDb

# Homebrew (macOS / Linux x86_64)
brew install JungHyunY/tap/yoondb
```

### Build from Source

```bash
cargo test --workspace
cargo build --release -p yoondb-cli -p yoondb-ffi
```

---

## Connect Your Agents (`yoondb connect`)

Give Claude Code and agy (Antigravity CLI) the same rules and memory. Run it once in the folder that holds your projects:

```bash
yoondb connect --dry-run   # shows what would change
yoondb connect
yoondb disconnect          # takes YoonDB out of their settings; the memory stays
```

- **What agents get:** your rules when a session starts, rules tagged `when:<work>` (`code`, `ui`, `commit`, `sap`, `automation`, `plan`, `memory`) when that work starts, and saved decisions or facts that a prompt mentions.
- **Where:** only sessions under the connected folder. Each folder directly below it is one project; project `*` applies to all of them.
- **What agents save** waits for your approval in Studio (`http://127.0.0.1:4117`).
- **What changes on your computer:** hooks in `~/.claude/settings.json` and `~/.gemini/config/hooks.json`, one MCP server named `yoondb-memory` in each agent, and a copy of the program and the memory in `~/.yoondb`. Your other settings stay as they are, each edited file is backed up next to itself, and a file that is not plain JSON is left alone and stops the command.
- **Options:** `--root <folder>`, `--db <file.ydb>` for a memory you already have, `--port <n>`. After updating YoonDB, run `yoondb connect` again in the same folder.

Node.js is not needed for the hooks. The server starts by itself when an agent needs it.

---

## Multi-Client Server & YoonDB Studio (`yoondb serve`)

Start one local server to share a single `.ydb` file safely across CLI, SDKs, MCP clients, n8n workflows, and non-technical teammates:

```bash
yoondb serve --db my-rules.ydb
# or via npx:
npx -y yoondb serve --db my-rules.ydb
```

On the default loopback address (`http://127.0.0.1:4100`), a single port exposes three interfaces:

- **`GET /` — YoonDB Studio (Embedded Web UI):** Zero-build, offline-capable single-file HTML/CSS/JS UI embedded directly in the binary. Features `EN / KO` language toggle, 4 rule card types (`R:`, `X:`, `E:`, `C:`), search/filtering, live `compact` / `markdown` / `xml` compiler preview with 1-click copy, an agent/model audit timeline, and a graph that shows every entry around its project with the links between them. Pass `--no-ui` to disable `GET /`.
- **`recall` (MCP tool):** One question in, the closest entries out. Searches shared (`*`) entries and one project together, ranked by meaning plus a small word share. With an embedding model the server embeds questions and newly saved entries itself; without one, `recall` uses words only.
- **Built-in embedding model (optional):** Build with `--features local-embed` (about 22 MB larger), then run `yoondb install-model` once to download KoEn-E5-Tiny (Korean and English, 41 MB, Apache-2.0) next to the program. `serve` and `mcp` use it from then on, on the CPU, with no other server and without sending any text out. Use `--model-dir <dir>` for another location, or `--ollama-url <url> --model <name>` for your own embedding server.
- **`--backup-days <n>`:** `serve` copies the database once a day to `<db>.backups/` and keeps the newest 14 copies. `0` turns this off. To restore, stop the server and copy one of them over the database file.
- **`--require-approval`:** Writes from anyone but `actor_type: user` over REST are stored as proposals and never searched or compiled. Review them in Studio (`Proposed`) or with `GET /v1/proposals`, `POST /v1/proposals/approve`, `POST /v1/proposals/reject`. `actor_type` is self-declared, so this stops agents that write by habit, not a program that lies about who it is.
- **HTTP REST API + Remote CLI (`--endpoint`):** `GET /health`, `POST /v1/commit`, `POST /v1/compile`, `POST /v1/compact`, `GET /v1/nodes`, `GET /v1/links`, and `GET /v1/audit`. Use `--endpoint http://127.0.0.1:4100` from `yoondb commit`, `yoondb compile`, or `yoondb audit` to proxy through the running server.
- **Streamable HTTP MCP (`POST /mcp`, `DELETE /mcp`):** Reuses the full MCP toolset (`ydb_commit`, `ydb_commit_node`, `ydb_compile_context`, `ydb_query_hybrid`, `ydb_branch`, `ydb_diff_capsule`) with per-session `Mcp-Session-Id` isolation so concurrent clients never overwrite each other's `clientInfo`.

**Security defaults:**
- Acquires an OS exclusive lock (`<db>.lock`) so only one server owns a `.ydb` file at a time; direct CLI commands detect the lock and guide callers to `--endpoint`.
- Refuses non-loopback binds (e.g., `0.0.0.0`) unless `--api-key` (or `YOONDB_API_KEY`) is provided; verifies `Authorization: Bearer <key>` in constant time.
- Strict CSP (`default-src 'none'`), `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, strict `application/json` validation on write endpoints, and no wildcard CORS headers.

---

## Actor ID Attribution & Audit Logging

Every write (`commit`) records who created or updated a rule in both **node metadata** (`actor_id`, `actor_type`, `committed_at`, `session_id`) and an **Append-Only JSONL audit log** (`<db>.audit.jsonl`; earlier months are kept in `<db>.audit-YYYY-MM.jsonl`). `yoondb bridge` fills in the session ID of the conversation the agent is in, so agents do not have to report it and cannot misreport it.

Resolution priority for `actor_id`:
1. Request JSON body / MCP tool argument `actor_id` (CLI `--actor-id`)
2. HTTP header `X-YoonDB-Actor-Id` (with optional `X-YoonDB-Actor-Type`, `X-YoonDB-Session-Id`)
3. MCP `initialize` `clientInfo` (`<name>/<version>`) bound to the caller's `Mcp-Session-Id` (then `YOONDB_ACTOR_ID` env fallback; server writes without an actor are rejected unless `--allow-anonymous-writes` is set)

```bash
# Inspect who wrote or compiled what
yoondb audit --db my-rules.ydb
yoondb audit --db my-rules.ydb --actor-id claude-code:sonnet-4 --limit 20
```

---

## Maintenance: `compact` and `repair`

A `.ydb` file is append-only, so updates and re-embeddings leave dead frames behind. Reclaim them with `compact`:

```bash
# Keeps every commit (time-travel intact); drops duplicate vector patches and unreferenced frames
yoondb compact --db my-rules.ydb

# Keeps only each branch's current state. Irreversible, so a full copy is written first
# to my-rules.ydb.pre-compact-<unix_secs>.bak (skip with --no-backup)
yoondb compact --db my-rules.ydb --drop-history

# Against a running server (requires an actor, recorded in the audit log)
yoondb compact --endpoint http://127.0.0.1:4100 --actor-id ops:me --drop-history
```

Compaction writes a new file, re-reads it to check every branch head against the original, then atomically renames it into place. An interruption before the rename leaves the original untouched. Head commit IDs and LSNs are preserved; with `--drop-history`, older commit IDs stop resolving (`as_of` on them fails).

Opening a file fails loudly when a frame inside the committed range is damaged. Salvage it explicitly:

```bash
yoondb repair --db my-rules.ydb
```

`repair` keeps everything up to the first damaged frame, drops the rest, and rebuilds both superblocks. The damaged original is kept as `my-rules.ydb.corrupt-<unix_secs>.bak`. A healthy file is left untouched. Stop `yoondb serve` first; `repair` refuses a file that is open elsewhere.

---

## Compact Profile (`en_dense` Default)

Use `--profile compact` (defaulting to `--format dense`) for ultra-low-latency local LLMs (`300`-token budget, `40`-token per-node cap, `R:`/`X:`/`E:`/`C:` sections, `stable_prefix_sort`, and anti-oversteering `max_per_tag`):

```bash
yoondb compile --db ./memory.ydb --profile compact --format dense --project my-app --query "cache rule"
# Output:
# R:
# - Store timestamps as UTC ISO-8601 only.
# X:
# - Avoid marking cache read as write.
# E:
# - `SELECT id FROM cache_tbl` => {"tier":"read_only","is_db_write":false}
```

---

## MCP Client Configuration (Stdio)

```json
{
  "mcpServers": {
    "yoondb": {
      "command": "/path/to/yoondb",
      "args": [
        "mcp",
        "--db", "./memory.ydb",
        "--ollama-url", "http://127.0.0.1:11434",
        "--model", "bge-m3"
      ]
    }
  }
}
```

---

## Local Small-LLM A/B Benchmark

12-case static code classification benchmark (`temperature: 0.15`, `seed: 42`, no JSON grammar enforcement; core `compile_ms` measured at **~1.1–1.2 ms**):

| Model & Mode | Profile | Total Eval (Est Think) | Net LLM (ms) | Strict JSON | FPR | Accuracy |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| `gemma4:latest` (`off`) | Flat Prompt | 65.4 (0.0) | 2,517.4 | 0.0% | 0.0% | 100.0% |
| `gemma4:latest` (`off`) | **YoonDB (`compact`, legacy fallback)** | **27.2 (0.0)** | **1,749.0** | **100.0%** | **0.0%** | **100.0%** |
| `gemma4:latest` (`default`) | Flat Prompt | 380.8 (319.5) | 11,936.9 | 0.0% | 12.5% | 91.7% |
| `gemma4:latest` (`default`) | **YoonDB (`compact`, `en_dense`)** | **28.5 (0.0)** | **1,773.6** | **100.0%** | **0.0%** | **83.3%*** |
| `gpt-oss:20b` (`low`) | `small_llm` | 61.1 (28.0) | 2,810.9 | 100.0% | 0.0% | 91.7% |
| `gpt-oss:20b` (`low`) | **YoonDB (`compact`, `en_dense`)** | **72.3 (47.7)** | **2,698.0** | **100.0%** | **0.0%** | **100.0%** |
| `gpt-oss:20b` (`medium`) | Flat Prompt | 228.2 (175.6) | 6,836.9 | 0.0% | 0.0% | 100.0% |
| `gpt-oss:20b` (`medium`) | **YoonDB (`compact`, `en_dense`)** | **192.4 (169.2)** | **6,119.1** | **100.0%** | **0.0%** | **100.0%** |
| `gemma4:31b` (`off`) | Flat Prompt | 73.2 (0.0) | 13,044.4 | 0.0% | 0.0% | 100.0% |
| `gemma4:31b` (`off`) | `small_llm` | 30.2 (0.0) | 13,980.3 | 100.0% | 0.0% | 100.0% |
| `gemma4:31b` (`off`) | **YoonDB (`compact`, `en_dense`)** | **25.1 (0.0)** | **9,789.5 (-25.0%)** | **100.0%** | **0.0%** | **100.0%** |

*\*On the 8B `compact` (`en_dense`) run, 2 cases echoed the test prompt's pipe-delimited enum literal verbatim while keeping `is_db_write` accurate (`0.0%` FPR). The `compact` legacy-fallback run scored `100.0%`.*

---

## Design Scope

- **Target Scale:** Optimized for thousands of agent memory nodes, engineering guardrails, and local RAG workloads on a local disk.
- **Local Disk Locking:** Uses OS file locks (`flock` / Windows `LockFile`); do not place `.ydb` files on NFS/SMB network shares or stateless serverless runtimes.
- **Storage Format:** Frame payloads are stored as plain JSON; use full-disk encryption when storing sensitive data.

## License

MIT
