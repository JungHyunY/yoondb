# YoonDB (`v0.4.0`)

Single-file embedded Rust knowledge-graph DBMS & deterministic context compiler for AI agents and local LLMs.

---

## Core Capabilities

- **Crash-Safe Single File:** Dual 4KB CRC32C superblocks, append-only WAL, 2-barrier `fsync`, and automatic torn-write recovery.
- **Git-Style CoW DAG:** Atomic node/edge commits (`decision`, `fact`, `constraint`, `antipattern`, `exemplar`), branching, time-travel (`as_of`), and diff capsules.
- **Hybrid Search & Offline Fallback:** Code-identifier + multilingual 2-gram BM25 fused with L2-normalized `f16` vectors (RRF); falls back seamlessly to BM25 when embedding endpoints are offline.
- **4-Section Context Compiler (`ydb_compile_context`):** Prunes `superseded_by` rules, expands 1-hop `depends_on`/`derived_from` prerequisites, and packs within `max_tokens` into `[MUST OBEY]`, `[AVOID]`, `[REFERENCE EXAMPLES]`, and `[CONTEXT]`.
- **Multi-Interface:** Native MCP stdio server, CLI (`--json -`), C-ABI shared library, `.NET 8/9/10` Native AOT, Python `ctypes` SDK, npm (`npx`), and Homebrew.

---

## 5-Second One-Command Install (`v0.4.0`)

```bash
# npm / npx (Node.js 22+)
npx -y yoondb mcp --db ./memory.ydb

# PyPI / uvx (Python 3.9+, includes CLI + ctypes FFI)
pip install yoondb
uvx yoondb --version

# .NET 8 / 9 / 10 (NuGet Multi-RID + Native AOT)
dotnet add package YoonDb

# Homebrew (coming in v0.4.1)
brew install JungHyunY/tap/yoondb
```

## Supported Platforms

> **Note (`v0.4.0`):** Prebuilt binaries and registry packages for **Windows (`x86_64`)** and **Linux (`x86_64`, `glibc 2.28+`)** are available now.
> **macOS (`arm64` / `x86_64`) prebuilt packages and Homebrew (`brew install JungHyunY/tap/yoondb`) are planned for `v0.4.1`** due to temporary GitHub-hosted macOS runner availability issues during the `v0.4.0` release.

| Platform | Arch / Runtime | `v0.4.0` Status | Distribution Channels |
| :--- | :--- | :--- | :--- |
| **Windows** | `x86_64` | Supported | GitHub Release, npm (`yoondb`), PyPI (`win_amd64`), NuGet (`YoonDb` `win-x64`) |
| **Linux** | `x86_64` (`glibc 2.28+`) | Supported | GitHub Release, npm (`yoondb`), PyPI (`manylinux_2_28_x86_64`), NuGet (`YoonDb` `linux-x64`) |
| **macOS** | `arm64`, `x86_64` | Coming in `v0.4.1` | Source build via Cargo until `v0.4.1` |
| **Homebrew** | macOS / Linux tap | Coming in `v0.4.1` | Deferred alongside macOS binaries |

**Using macOS today?** Prebuilt `darwin-*` packages and wheels are not included in `v0.4.0` yet, so `npx yoondb`, `uvx yoondb`, NuGet native loading, and `brew install` will wait until `v0.4.1`. You can build the CLI from source right now:

```bash
git clone --branch v0.4.0 https://github.com/JungHyunY/yoondb.git
cd yoondb
cargo build --release -p yoondb-cli
./target/release/yoondb --version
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

### Compact Profile (`en_dense` Default)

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

## Local Small-LLM A/B Benchmark

12-case static code classification benchmark (`temperature: 0.15`, `seed: 42`, no JSON grammar enforcement):

| Model & Mode | Prompt | Total Eval | Est Think | Avg Latency | FPR | Accuracy | Raw JSON |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `gemma4:latest` (`think=default`) | Flat Prompt | 380.8 | 319.5 | 11.94 s | 12.5% | 91.7% | 0.0% |
| `gemma4:latest` (`think=default`) | **YoonDB (`en_dense`)** | **28.1** | **0.0** | **1.74 s (6.9x)** | **0.0%** | **100.0%** | **100.0%** |
| `gemma4:31b` (`think=off`) | Flat Prompt | 73.2 | 0.0 | 13.04 s | 0.0% | 100.0% | 0.0% |
| `gemma4:31b` (`think=off`) | **YoonDB (`en_dense`)** | **29.5** | **0.0** | **10.40 s (-20.3%)** | **0.0%** | **100.0%** | **100.0%** |
| `gpt-oss:20b` (`think=medium`) | Flat Prompt | 228.2 | 175.6 | 6.84 s | 0.0% | 100.0% | 0.0% |
| `gpt-oss:20b` (`think=medium`) | **YoonDB (`small_llm`)** | **134.0** | **108.6 (-38.2%)** | **4.89 s** | **0.0%** | **100.0%** | **100.0%** |

---

## Design Scope

- **Target Scale:** Optimized for thousands of agent memory nodes, engineering guardrails, and local RAG workloads on a local disk.
- **Local Disk Locking:** Uses OS file locks (`flock` / Windows `LockFile`); do not place `.ydb` files on NFS/SMB network shares or stateless serverless runtimes.
- **Storage Format:** Frame payloads are stored as plain JSON; use full-disk encryption when storing sensitive data.

## License

MIT
