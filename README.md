# YoonDB (`v0.3.0`)

Single-file embedded Rust knowledge-graph DBMS & deterministic context compiler for AI agents and local LLMs.

---

## Core Capabilities

- **Crash-Safe Single File:** Dual 4KB CRC32C superblocks, append-only WAL, 2-barrier `fsync`, and automatic torn-write recovery.
- **Git-Style CoW DAG:** Atomic node/edge commits (`decision`, `fact`, `constraint`, `antipattern`, `exemplar`), branching, time-travel (`as_of`), and diff capsules.
- **Hybrid Search & Offline Fallback:** Code-identifier + multilingual 2-gram BM25 fused with L2-normalized `f16` vectors (RRF); falls back seamlessly to BM25 when embedding endpoints are offline.
- **4-Section Context Compiler (`ydb_compile_context`):** Prunes `superseded_by` rules, expands 1-hop `depends_on`/`derived_from` prerequisites, and packs within `max_tokens` into `[MUST OBEY]`, `[AVOID]`, `[REFERENCE EXAMPLES]`, and `[CONTEXT]`.
- **Multi-Interface:** Native MCP stdio server, CLI (`--json -`), C-ABI shared library, `.NET 8/9/10` Native AOT, Python `ctypes` SDK, npm (`npx`), and Homebrew.

---

## 5-Second One-Command Install (`v0.3.0`)

```bash
# npm / npx (Node.js 22+)
npx -y yoondb mcp --db ./memory.ydb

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

## MCP Client Configuration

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

12-case static code classification benchmark (`temperature: 0.15`, `seed: 42`, no JSON grammar enforcement):

| Model & Mode | Prompt | Total Eval | Est Think | Avg Latency | FPR | Accuracy | Raw JSON |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `gemma4:latest` (`think=default`) | Flat Prompt | 380.8 | 319.5 | 11.94 s | 12.5% | 91.7% | 0.0% |
| `gemma4:latest` (`think=default`) | **YoonDB (`small_llm`)** | **31.5** | **0.0** | **2.29 s (5.2x)** | **0.0%** | **100.0%** | **100.0%** |
| `gpt-oss:20b` (`think=medium`) | Flat Prompt | 228.2 | 175.6 | 6.84 s | 0.0% | 100.0% | 0.0% |
| `gpt-oss:20b` (`think=medium`) | **YoonDB (`small_llm`)** | **134.0** | **108.6 (-38.2%)** | **4.89 s** | **0.0%** | **100.0%** | **100.0%** |

---

## Design Scope

- **Target Scale:** Optimized for thousands of agent memory nodes, engineering guardrails, and local RAG workloads on a local disk.
- **Local Disk Locking:** Uses OS file locks (`flock` / Windows `LockFile`); do not place `.ydb` files on NFS/SMB network shares or stateless serverless runtimes.
- **Storage Format:** Frame payloads are stored as plain JSON; use full-disk encryption when storing sensitive data.

## License

MIT
