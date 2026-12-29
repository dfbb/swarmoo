#!/usr/bin/env bash
set -euo pipefail

# Live 3-engine mac-host headless E2E benchmark & verification runner for all
# 4 Swarmoo orchestration modes (Boost x2, Swarm x2, Teamwork x2, Goal x2).
#
# Usage:
#   ./tests/e2e/orchestration_eight_projects_live.sh
#   ./tests/e2e/orchestration_eight_projects_live.sh --mode boost
#   ./tests/e2e/orchestration_eight_projects_live.sh --project 7 --fresh
#   ./tests/e2e/orchestration_eight_projects_live.sh --port 7799 --timeout 900 --keep-daemon

ROOT_DIR="${SWARMOO_LIVE_ROOT:-/Users/dfbb/Sites/agents/tmp/orchestration-8-projects}"
HOME_DIR="${SWARMOO_HOME:-$ROOT_DIR/.swarmoo-home}"
PORT="${SWARMOO_DEBUG_API_PORT:-7799}"
TIMEOUT_SECS="${SWARMOO_LIVE_TIMEOUT:-600}"
REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SWARMOO_BIN="${SWARMOO_BIN:-$REPO_ROOT/target/debug/swarmoo}"
ONLY_MODE=""
ONLY_PROJECT=""
KEEP_DAEMON=0
FRESH=0

usage() {
  cat <<'EOF'
Usage: orchestration_eight_projects_live.sh [options]

Options:
  --mode <boost|swarm|teamwork|goal>  Run only the 2 projects for one mode
  --project <1..8>                    Run only a single project index
  --port <port>                       Isolated daemon Debug API port (default: 7799)
  --root <dir>                        Isolated run root dir (default: /Users/dfbb/Sites/agents/tmp/orchestration-8-projects)
  --timeout <secs>                    Per-project poll timeout in seconds (default: 600)
  --keep-daemon                       Leave the spawned daemon running on exit
  --fresh                             Wipe --root cleanly before starting
  -h, --help                          Show this help message

Projects:
  1  boost-1-semver         Boost (explore_candidates=1, max_rounds=3)
  2  boost-2-ratelimiter    Boost (explore_candidates=2, max_rounds=3)
  3  swarm-1-csvkit         Swarm (4-task diamond DAG, Fast + Standard lanes)
  4  swarm-2-kvwal          Swarm (4-task diamond DAG, Fast + Standard lanes)
  5  teamwork-1-taskledger  Teamwork (2 sequential milestones, rotation + L1/L2/L3)
  6  teamwork-2-markdown-toc Teamwork (ms-1 Swarm -> ms-2 Boost, rotation + L1/L2/L3)
  7  goal-1-croncalc        Goal CLI (single-milestone, auto_decompose=false, L1+L2)
  8  goal-2-envdiff         Goal CLI (--auto-decompose, criteria preservation)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --mode) ONLY_MODE="${2:-}"; shift 2 ;;
    --project) ONLY_PROJECT="${2:-}"; shift 2 ;;
    --port) PORT="${2:-}"; shift 2 ;;
    --root)
      ROOT_DIR="${2:-}"
      HOME_DIR="$ROOT_DIR/.swarmoo-home"
      shift 2
      ;;
    --timeout) TIMEOUT_SECS="${2:-}"; shift 2 ;;
    --keep-daemon) KEEP_DAEMON=1; shift ;;
    --fresh) FRESH=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown flag: $1" >&2; usage >&2; exit 2 ;;
  esac
done

if [[ -n "$ONLY_MODE" && ! "$ONLY_MODE" =~ ^(boost|swarm|teamwork|goal)$ ]]; then
  echo "Invalid --mode '$ONLY_MODE' (expected boost|swarm|teamwork|goal)" >&2
  exit 2
fi
if [[ -n "$ONLY_PROJECT" && ! "$ONLY_PROJECT" =~ ^[1-8]$ ]]; then
  echo "Invalid --project '$ONLY_PROJECT' (expected 1..8)" >&2
  exit 2
fi
if [[ -n "$ONLY_MODE" && -n "$ONLY_PROJECT" ]]; then
  echo "Pass at most one of --mode or --project" >&2
  exit 2
fi
if ! [[ "$PORT" =~ ^[0-9]+$ ]] || (( PORT < 1 || PORT > 65535 )); then
  echo "Invalid --port '$PORT' (expected 1..65535)" >&2
  exit 2
fi
if ! [[ "$TIMEOUT_SECS" =~ ^[0-9]+$ ]] || (( TIMEOUT_SECS < 10 )); then
  echo "Invalid --timeout '$TIMEOUT_SECS' (expected integer >= 10)" >&2
  exit 2
fi

if [[ "$FRESH" -eq 1 ]]; then
  if [[ -z "$ROOT_DIR" || "$ROOT_DIR" == "/" || "$ROOT_DIR" == "$HOME" || "$ROOT_DIR" == "$REPO_ROOT" || "$ROOT_DIR" == "$(dirname "$REPO_ROOT")" ]]; then
    echo "Refusing --fresh on unsafe ROOT_DIR='$ROOT_DIR'" >&2
    exit 2
  fi
  rm -rf "$ROOT_DIR"
fi

API="http://127.0.0.1:${PORT}"
METRICS_FILE="$ROOT_DIR/metrics.json"
RUNS_TMP_DIR="$ROOT_DIR/.metrics-parts"

for bin in claude codex agy curl python3 git; do
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "Missing required host binary: $bin" >&2
    exit 1
  fi
done

if [[ ! -x "$SWARMOO_BIN" ]]; then
  echo "Swarmoo binary not found or not executable at $SWARMOO_BIN (build on mac-host first)" >&2
  exit 1
fi

if curl -sf "${API}/api/v1/health" >/dev/null 2>&1; then
  echo "Refusing to start: a daemon is already responding on ${API} (pass an alternate --port)" >&2
  exit 1
fi

mkdir -p "$ROOT_DIR" "$HOME_DIR" "$RUNS_TMP_DIR"
rm -f "$RUNS_TMP_DIR"/*.json
export SWARMOO_HOME="$HOME_DIR"

DAEMON_PID=""
VERIFY_WTS=()
cleanup() {
  local wt
  for wt in "${VERIFY_WTS[@]:-}"; do
    [[ -n "$wt" && -e "$wt" ]] || continue
    local repo_dir
    repo_dir="$(dirname "$wt")/.repo-ref"
    if [[ -f "$repo_dir" ]]; then
      git -C "$(cat "$repo_dir")" worktree remove --force "$wt" >/dev/null 2>&1 || true
    fi
    rm -rf "$wt"
  done
  if [[ "$KEEP_DAEMON" -eq 0 && -n "$DAEMON_PID" ]]; then
    kill "$DAEMON_PID" >/dev/null 2>&1 || true
    wait "$DAEMON_PID" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

api_get() { curl -sf "${API}$1"; }
api_post() {
  local path="$1"
  local body="$2"
  local tmp_body http_code
  tmp_body="$(mktemp)"
  http_code="$(curl -sS -o "$tmp_body" -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d "$body" "${API}${path}")"
  if [[ "$http_code" -lt 200 || "$http_code" -ge 300 ]]; then
    echo "HTTP ${http_code} POST ${path}: $(cat "$tmp_body")" >&2
    rm -f "$tmp_body"
    return 1
  fi
  cat "$tmp_body"
  rm -f "$tmp_body"
}

echo "[1/4] Starting isolated swarmoo daemon on ${API} (SWARMOO_HOME=${HOME_DIR})"
"$SWARMOO_BIN" daemon run --debug-api-port "$PORT" >"$ROOT_DIR/daemon.log" 2>&1 &
DAEMON_PID=$!

HEALTH_OK=0
for _ in $(seq 1 100); do
  if api_get /api/v1/health >/dev/null 2>&1; then
    HEALTH_OK=1
    break
  fi
  if ! kill -0 "$DAEMON_PID" >/dev/null 2>&1; then
    echo "Daemon exited prematurely; see ${ROOT_DIR}/daemon.log" >&2
    tail -n 40 "$ROOT_DIR/daemon.log" >&2 || true
    exit 1
  fi
  sleep 0.2
done
if [[ "$HEALTH_OK" -ne 1 ]]; then
  echo "Timed out waiting for daemon health on ${API}; see ${ROOT_DIR}/daemon.log" >&2
  exit 1
fi
echo "  Daemon ready: $(api_get /api/v1/health)"

project_meta() {
  case "$1" in
    1) echo "boost-1-semver|boost" ;;
    2) echo "boost-2-ratelimiter|boost" ;;
    3) echo "swarm-1-csvkit|swarm" ;;
    4) echo "swarm-2-kvwal|swarm" ;;
    5) echo "teamwork-1-taskledger|teamwork" ;;
    6) echo "teamwork-2-markdown-toc|teamwork" ;;
    7) echo "goal-1-croncalc|goal" ;;
    8) echo "goal-2-envdiff|goal" ;;
    *) echo "Unknown project index: $1" >&2; exit 2 ;;
  esac
}

init_project_repo() {
  local idx="$1"
  local pid="$2"
  local mode="$3"
  local dir="$ROOT_DIR/repos/${pid}"

  if [[ -d "$dir" && -d "$dir/.git" ]]; then
    :
  else
    mkdir -p "$dir/src" "$dir/tests"
    git -C "$dir" init -b main >/dev/null
    git -C "$dir" config user.name "Swarmoo Live E2E"
    git -C "$dir" config user.email "e2e@local"
    cat >"$dir/.gitignore" <<'EOF'
__pycache__/
*.pyc
.pytest_cache/
EOF
    cat >"$dir/workspace.yaml" <<'EOF'
write_allowlist:
  - "src/**"
  - "tests/**"
  - "README.md"
EOF
    : >"$dir/src/__init__.py"
    : >"$dir/tests/__init__.py"
    cat >"$dir/README.md" <<EOF
# ${pid}

Swarmoo live orchestration E2E project #${idx} (mode: ${mode}).
Pure Python 3 stdlib only. Run tests with:

    python3 -m unittest discover -s tests
EOF
    git -C "$dir" add .gitignore workspace.yaml src/__init__.py tests/__init__.py README.md
    git -C "$dir" commit -m "init ${pid}" >/dev/null
  fi

  local payload
  payload="$(python3 - "$pid" "$dir" <<'PY'
import json, sys
pid, repo_dir = sys.argv[1], sys.argv[2]
print(json.dumps({
    "id": pid,
    "name": pid,
    "primary_repo_path": repo_dir,
    "jrpg_theme": "office",
    "safety_mode": "tiered",
    "spawn_admin": False,
}))
PY
)"
  api_post /api/v1/projects "$payload" >/dev/null
}

build_orchestration_payload() {
  local idx="$1"
  local pid="$2"
  python3 - "$idx" "$pid" <<'PY'
import json, sys

idx = int(sys.argv[1])
pid = sys.argv[2]

def py_unittest_ratchet(rid="unittest", pattern=None):
    cmd = "python3 -m unittest discover -s tests"
    if pattern:
        cmd += f" -p {pattern}"
    return {
        "id": rid,
        "command": "sh",
        "args": ["-c", cmd],
        "timeout_secs": 60,
    }

if idx == 1:
    spec = {
        "project_id": pid,
        "strategy": "boost",
        "objective": (
            "Implement a SemVer 2.0.0 parser and comparator in src/semver.py (pure Python 3 stdlib) "
            "with parse(version: str) -> SemVer, SemVer dataclass (major, minor, patch, prerelease, build), "
            "total ordering comparisons per SemVer 2.0.0 (build metadata ignored in precedence; numeric "
            "prerelease identifiers sort numerically and lower than alphanumeric), and compare(a, b) -> int "
            "returning -1, 0, or 1. Reject invalid versions with ValueError. Add comprehensive unit tests "
            "in tests/test_semver.py."
        ),
        "constraints": ["Pure Python 3 stdlib only", "Do not modify workspace.yaml or .gitignore"],
        "criteria": [
            {"kind": "file_exists", "path": "src/semver.py"},
            {"kind": "ratchet_pass", "ratchet_id": "unittest"},
        ],
        "inline_ratchets": [py_unittest_ratchet("unittest")],
        "config": {
            "explore_candidates": 1,
            "max_rounds": 3,
            "plateau_limit": 2,
            "max_generations": 4,
            "write_allowlist": ["src/**", "tests/**", "README.md"],
            "merge_policy": "keep_branch",
        },
    }
elif idx == 2:
    spec = {
        "project_id": pid,
        "strategy": "boost",
        "objective": (
            "Implement a thread-safe token-bucket rate limiter in src/limiter.py (pure Python 3 stdlib) "
            "with TokenBucket(rate: float, capacity: float, clock=time.monotonic) supporting allow(tokens=1.0) -> bool, "
            "available() -> float, and wait_time(tokens=1.0) -> float. Validate positive rate/capacity and "
            "non-negative token requests (ValueError). Add deterministic unit tests using a fake clock in "
            "tests/test_limiter.py covering refill, bursting, partial exhaustion, wait_time, and thread safety."
        ),
        "constraints": ["Pure Python 3 stdlib only", "No real time.sleep calls in unit tests"],
        "criteria": [
            {"kind": "file_exists", "path": "src/limiter.py"},
            {"kind": "ratchet_pass", "ratchet_id": "unittest"},
        ],
        "inline_ratchets": [py_unittest_ratchet("unittest")],
        "config": {
            "explore_candidates": 2,
            "max_rounds": 3,
            "plateau_limit": 2,
            "max_generations": 4,
            "write_allowlist": ["src/**", "tests/**", "README.md"],
            "merge_policy": "keep_branch",
        },
    }
elif idx == 3:
    spec = {
        "project_id": pid,
        "strategy": "swarm",
        "objective": (
            "Build a pure Python 3 stdlib CSV toolkit across a 4-task diamond DAG: "
            "src/parser.py, src/filter.py, src/aggregator.py, and src/cli.py with tests."
        ),
        "constraints": ["Pure Python 3 stdlib only", "Stay strictly inside each task write_allowlist"],
        "swarm_tasks": [
            {
                "local_task_id": "t1-parser",
                "title": "CSV parser module",
                "description": (
                    "Create src/parser.py implementing parse_csv(text: str) -> list[dict[str, str]] using stdlib csv "
                    "(preserving header order, raising ValueError on empty header) and format_csv(rows, fieldnames) -> str. "
                    "Add tests in tests/test_parser.py."
                ),
                "deps": [],
                "scope": "parser",
                "write_allowlist": ["src/parser.py", "tests/test_parser.py"],
                "lane": "fast",
                "ratchets": [py_unittest_ratchet("test-parser", "test_parser.py")],
                "criteria": [{"kind": "file_exists", "path": "src/parser.py"}],
            },
            {
                "local_task_id": "t2-filter",
                "title": "CSV row filter module",
                "description": (
                    "Create src/filter.py implementing filter_rows(rows: list[dict[str, str]], expr: str) -> list[dict[str, str]] "
                    "supporting 'col=val' and 'col!=val' (raising ValueError on malformed expr). "
                    "Add tests in tests/test_filter.py."
                ),
                "deps": ["t1-parser"],
                "scope": "filter",
                "write_allowlist": ["src/filter.py", "tests/test_filter.py"],
                "lane": "standard",
                "ratchets": [py_unittest_ratchet("test-filter", "test_filter.py")],
                "criteria": [{"kind": "file_exists", "path": "src/filter.py"}],
            },
            {
                "local_task_id": "t3-agg",
                "title": "CSV aggregator module",
                "description": (
                    "Create src/aggregator.py implementing aggregate_rows(rows: list[dict[str, str]], op: str, "
                    "column: str | None = None) -> int | float supporting count, sum, avg, min, max "
                    "(ValueError on unknown op, missing column, or non-numeric values). "
                    "Add tests in tests/test_aggregator.py."
                ),
                "deps": ["t1-parser"],
                "scope": "aggregator",
                "write_allowlist": ["src/aggregator.py", "tests/test_aggregator.py"],
                "lane": "fast",
                "ratchets": [py_unittest_ratchet("test-agg", "test_aggregator.py")],
                "criteria": [{"kind": "file_exists", "path": "src/aggregator.py"}],
            },
            {
                "local_task_id": "t4-cli",
                "title": "CSV CLI integration",
                "description": (
                    "Create src/cli.py providing a main(argv=None) -> int CLI ('python3 -m src.cli [--filter col=val] "
                    "[--agg op[:col]] [file]') wired to src.parser.parse_csv, src.filter.filter_rows, and "
                    "src.aggregator.aggregate_rows (reads stdin when file omitted or '-'). "
                    "Add end-to-end tests in tests/test_csvkit.py."
                ),
                "deps": ["t2-filter", "t3-agg"],
                "scope": "cli",
                "write_allowlist": ["src/cli.py", "tests/test_csvkit.py"],
                "lane": "standard",
                "ratchets": [py_unittest_ratchet("test-csvkit")],
                "criteria": [{"kind": "file_exists", "path": "src/cli.py"}],
            },
        ],
        "config": {
            "max_parallel_workers": 2,
            "max_rounds": 3,
            "merge_policy": "keep_branch",
        },
    }
elif idx == 4:
    spec = {
        "project_id": pid,
        "strategy": "swarm",
        "objective": (
            "Build a pure Python 3 stdlib append-only WAL key-value store across a 4-task diamond DAG: "
            "src/codec.py, src/wal.py, src/compact.py, and src/cli.py with tests."
        ),
        "constraints": ["Pure Python 3 stdlib only", "Stay strictly inside each task write_allowlist"],
        "swarm_tasks": [
            {
                "local_task_id": "t1-codec",
                "title": "WAL record codec",
                "description": (
                    "Create src/codec.py implementing JSONL WAL records with CRC32 checksum: "
                    "encode_record(op: str, key: str, value: str | None = None) -> str (op in {'set','del'}) and "
                    "decode_record(line: str) -> dict (keys: op, key, value, crc; raises ValueError on corrupt JSON, "
                    "invalid op, or checksum mismatch). Add tests in tests/test_codec.py."
                ),
                "deps": [],
                "scope": "codec",
                "write_allowlist": ["src/codec.py", "tests/test_codec.py"],
                "lane": "fast",
                "ratchets": [py_unittest_ratchet("test-codec", "test_codec.py")],
                "criteria": [{"kind": "file_exists", "path": "src/codec.py"}],
            },
            {
                "local_task_id": "t2-wal",
                "title": "Append-only WAL store",
                "description": (
                    "Create src/wal.py implementing WalStore(path) using src.codec with set(key, value), "
                    "get(key) -> str | None, delete(key), keys() -> list[str], and replay() -> None "
                    "(ignores a single incomplete trailing line lacking '\\n'; raises ValueError on corrupt full line). "
                    "Add tests in tests/test_wal.py."
                ),
                "deps": ["t1-codec"],
                "scope": "wal",
                "write_allowlist": ["src/wal.py", "tests/test_wal.py"],
                "lane": "standard",
                "ratchets": [py_unittest_ratchet("test-wal", "test_wal.py")],
                "criteria": [{"kind": "file_exists", "path": "src/wal.py"}],
            },
            {
                "local_task_id": "t3-compact",
                "title": "WAL compaction helper",
                "description": (
                    "Create src/compact.py implementing compact_records(lines: list[str]) -> list[str] "
                    "using src.codec to fold records into sorted live 'set' entries (dropping deleted keys). "
                    "Add tests in tests/test_compact.py."
                ),
                "deps": ["t1-codec"],
                "scope": "compact",
                "write_allowlist": ["src/compact.py", "tests/test_compact.py"],
                "lane": "fast",
                "ratchets": [py_unittest_ratchet("test-compact", "test_compact.py")],
                "criteria": [{"kind": "file_exists", "path": "src/compact.py"}],
            },
            {
                "local_task_id": "t4-cli",
                "title": "KV WAL CLI integration",
                "description": (
                    "Create src/cli.py providing main(argv=None) -> int ('python3 -m src.cli --wal <path> "
                    "set <k> <v> | get <k> | del <k> | compact') integrating src.wal.WalStore and "
                    "src.compact.compact_records. Add end-to-end tests in tests/test_kvwal.py."
                ),
                "deps": ["t2-wal", "t3-compact"],
                "scope": "cli",
                "write_allowlist": ["src/cli.py", "tests/test_kvwal.py"],
                "lane": "standard",
                "ratchets": [py_unittest_ratchet("test-kvwal")],
                "criteria": [{"kind": "file_exists", "path": "src/cli.py"}],
            },
        ],
        "config": {
            "max_parallel_workers": 2,
            "max_rounds": 3,
            "merge_policy": "keep_branch",
        },
    }
elif idx == 5:
    spec = {
        "project_id": pid,
        "strategy": "teamwork",
        "objective": (
            "Build a pure Python 3 stdlib JSONL task ledger across 2 sequential milestones: "
            "ms-1 append/replay store, ms-2 query & CLI."
        ),
        "constraints": ["Pure Python 3 stdlib only"],
        "milestones": [
            {
                "id": "ms-1",
                "seq_order": 1,
                "title": "JSONL append/replay store",
                "description": (
                    "Implement src/store.py with TaskLedger(path) backed by append-only JSONL supporting "
                    "add(title, tags=None) -> dict, update_status(task_id, status) -> dict (open|done), "
                    "and replay() -> list[dict] (state rebuilt from events, ValueError on invalid status "
                    "or unknown task_id). Add tests in tests/test_store.py."
                ),
                "deps": [],
                "execution_mode": "single_worker",
                "write_allowlist": ["src/store.py", "tests/test_store.py"],
                "criteria": [
                    {"kind": "file_exists", "path": "src/store.py"},
                    {"kind": "ratchet_pass", "ratchet_id": "ms1-unittest"},
                ],
                "ratchet_ids": ["ms1-unittest"],
                "inline_ratchets": [py_unittest_ratchet("ms1-unittest", "test_store.py")],
            },
            {
                "id": "ms-2",
                "seq_order": 2,
                "title": "Query helpers and CLI",
                "description": (
                    "Implement src/cli.py building on src.store.TaskLedger with query_tasks(ledger, status=None, tag=None) "
                    "and main(argv=None) -> int ('python3 -m src.cli --file <path> add|done|list [--status ...] [--tag ...]'). "
                    "Keep tests/test_store.py passing untouched and add tests in tests/test_cli.py."
                ),
                "deps": ["ms-1"],
                "execution_mode": "single_worker",
                "write_allowlist": ["src/cli.py", "tests/test_cli.py"],
                "criteria": [
                    {"kind": "file_exists", "path": "src/cli.py"},
                    {"kind": "ratchet_pass", "ratchet_id": "ms2-unittest"},
                ],
                "ratchet_ids": ["ms2-unittest"],
                "inline_ratchets": [py_unittest_ratchet("ms2-unittest")],
            },
        ],
        "config": {
            "require_plan_approval": False,
            "max_rounds": 3,
            "max_generations": 6,
            "merge_policy": "keep_branch",
        },
    }
elif idx == 6:
    spec = {
        "project_id": pid,
        "strategy": "teamwork",
        "objective": (
            "Build a pure Python 3 stdlib Markdown TOC & anchor checker across 2 nested-mode milestones: "
            "ms-1 (Swarm: heading parser + slugger in parallel), ms-2 (Boost: TOC generator, anchor checker, and CLI)."
        ),
        "constraints": ["Pure Python 3 stdlib only"],
        "milestones": [
            {
                "id": "ms-1",
                "seq_order": 1,
                "title": "Parallel parser and slugger (nested Swarm)",
                "description": "Implement Markdown heading parser and GitHub-style anchor slugger in parallel.",
                "deps": [],
                "execution_mode": "swarm",
                "write_allowlist": ["src/parser.py", "src/slug.py", "tests/test_parser.py", "tests/test_slug.py"],
                "criteria": [
                    {"kind": "file_exists", "path": "src/parser.py"},
                    {"kind": "file_exists", "path": "src/slug.py"},
                    {"kind": "ratchet_pass", "ratchet_id": "ms1-unittest"},
                ],
                "ratchet_ids": ["ms1-unittest"],
                "inline_ratchets": [py_unittest_ratchet("ms1-unittest")],
                "swarm_tasks": [
                    {
                        "local_task_id": "parser",
                        "title": "Markdown heading parser",
                        "description": (
                            "Create src/parser.py implementing parse_headings(markdown: str) -> list[tuple[int, str]] "
                            "extracting ATX headings (levels 1..6) while ignoring fenced code blocks (``` or ~~~). "
                            "Add tests in tests/test_parser.py."
                        ),
                        "deps": [],
                        "scope": "parser",
                        "write_allowlist": ["src/parser.py", "tests/test_parser.py"],
                        "lane": "fast",
                        "ratchets": [py_unittest_ratchet("ms1-parser", "test_parser.py")],
                        "criteria": [{"kind": "file_exists", "path": "src/parser.py"}],
                    },
                    {
                        "local_task_id": "slug",
                        "title": "Markdown anchor slugger",
                        "description": (
                            "Create src/slug.py implementing slugify(text: str) -> str and "
                            "unique_slugs(titles: list[str]) -> list[str] (lowercase, strip punctuation except "
                            "spaces/hyphens, spaces->'-', append '-1', '-2' for duplicate titles). "
                            "Add tests in tests/test_slug.py."
                        ),
                        "deps": [],
                        "scope": "slug",
                        "write_allowlist": ["src/slug.py", "tests/test_slug.py"],
                        "lane": "standard",
                        "ratchets": [py_unittest_ratchet("ms1-slug", "test_slug.py")],
                        "criteria": [{"kind": "file_exists", "path": "src/slug.py"}],
                    },
                ],
            },
            {
                "id": "ms-2",
                "seq_order": 2,
                "title": "TOC generator, anchor checker, and CLI (nested Boost)",
                "description": (
                    "Create src/toc.py (generate_toc(markdown) -> str, find_broken_anchors(markdown) -> list[str] "
                    "checking internal [text](#anchor) links against src.parser.parse_headings and src.slug.unique_slugs) "
                    "and src/cli.py (main(argv=None) -> int supporting 'toc <file>' and 'check <file>', exiting 1 "
                    "on broken anchors). Keep tests/test_parser.py and tests/test_slug.py untouched and add tests in tests/test_cli.py."
                ),
                "deps": ["ms-1"],
                "execution_mode": "boost",
                "write_allowlist": ["src/toc.py", "src/cli.py", "tests/test_cli.py"],
                "criteria": [
                    {"kind": "file_exists", "path": "src/toc.py"},
                    {"kind": "file_exists", "path": "src/cli.py"},
                    {"kind": "ratchet_pass", "ratchet_id": "ms2-unittest"},
                ],
                "ratchet_ids": ["ms2-unittest"],
                "inline_ratchets": [py_unittest_ratchet("ms2-unittest")],
            },
        ],
        "config": {
            "require_plan_approval": False,
            "max_parallel_workers": 2,
            "max_rounds": 3,
            "max_generations": 6,
            "merge_policy": "keep_branch",
        },
    }
else:
    raise SystemExit(f"Unsupported JSON payload index: {idx}")

print(json.dumps(spec))
PY
}

launch_project_run() {
  local idx="$1"
  local pid="$2"
  local resp=""
  if [[ "$idx" -le 6 ]]; then
    local payload
    payload="$(build_orchestration_payload "$idx" "$pid")"
    resp="$(api_post /api/v1/orchestrations "$payload")"
  elif [[ "$idx" -eq 7 ]]; then
    resp="$("$SWARMOO_BIN" goal \
      --project "$pid" \
      --objective "Implement a pure Python 3 stdlib 5-field cron next-run calculator in src/croncalc.py with next_run(expr: str, after: datetime) -> datetime (supporting *, integers, comma lists, ranges a-b, and step */n) rejecting invalid expressions with ValueError. Add tests in tests/test_croncalc.py." \
      --constraint "Pure Python 3 stdlib only" \
      --criterion "file_exists:src/croncalc.py" \
      --ratchet-cmd "python3 -m unittest discover -s tests" \
      --max-rounds 3 \
      --max-generations 5)"
  elif [[ "$idx" -eq 8 ]]; then
    resp="$("$SWARMOO_BIN" goal \
      --project "$pid" \
      --auto-decompose \
      --objective "Implement a pure Python 3 stdlib .env diff & validator tool in src/envdiff.py (parse_env(text) -> dict[str,str], diff_env(left, right) -> dict with added/removed/changed keys, format_diff(diff) -> str) plus a small CLI main(argv=None) -> int. Add tests in tests/test_envdiff.py." \
      --constraint "Pure Python 3 stdlib only" \
      --criterion "file_exists:src/envdiff.py" \
      --ratchet-cmd "python3 -m unittest discover -s tests" \
      --max-rounds 3 \
      --max-generations 8)"
  fi
  echo "$resp"
}

wait_for_run() {
  local run_id="$1"
  local max_secs="$2"
  local approval_log="$3"
  local elapsed=0
  local approved_plan=0
  local approved_ratchets=","
  local resumed_after_ratchets=0

  while (( elapsed < max_secs )); do
    local detail_json status pause_kind
    detail_json="$(api_get "/api/v1/orchestrations/${run_id}")"
    read -r status pause_kind current_gen ms_done ms_total <<EOF
$(python3 -c '
import json, sys
d = json.loads(sys.stdin.read())
s = d["summary"]
pr = s.get("pause_reason") or {}
pk = pr.get("kind", "") if isinstance(pr, dict) else str(pr)
print(s["status"], pk or "-", s["current_generation"], s["milestones_completed"], s["milestones_total"])
' <<< "$detail_json")
EOF

    if [[ "$status" == "completed" || "$status" == "cancelled" || "$status" == "stopped_by_limit" || "$status" == "escalated" ]]; then
      echo "$status"
      return 0
    fi

    if [[ "$status" == "awaiting_plan_approval" && "$approved_plan" -eq 0 ]]; then
      echo "    [approval] ${run_id} awaiting_plan_approval -> approving plan" >&2
      if api_post "/api/v1/orchestrations/${run_id}/plan/approve" '{"approved":true,"note":"live-e2e auto-approve"}' >/dev/null; then
        approved_plan=1
        echo "plan_approved" >>"$approval_log"
      fi
    elif [[ "$status" == "paused" && "$pause_kind" == "pending_ratchet_approval" ]]; then
      local pending_ids rid did_approve=0
      pending_ids="$(python3 -c '
import json, sys
d = json.loads(sys.stdin.read())
for r in d.get("proposed_ratchets", []):
    if r.get("status") == "pending_approval":
        print(r["id"])
' <<< "$detail_json")"
      while IFS= read -r rid; do
        [[ -n "$rid" ]] || continue
        if [[ "$approved_ratchets" == *",${rid},"* ]]; then
          continue
        fi
        echo "    [approval] ${run_id} pending_ratchet_approval -> approving ${rid}" >&2
        if api_post "/api/v1/orchestrations/${run_id}/ratchets/${rid}/approve" '{"approved":true,"note":"live-e2e auto-approve"}' >/dev/null; then
          approved_ratchets="${approved_ratchets}${rid},"
          echo "ratchet_approved:${rid}" >>"$approval_log"
          did_approve=1
        fi
      done <<< "$pending_ids"
      if [[ "$did_approve" -eq 0 && -z "$pending_ids" && "$resumed_after_ratchets" -eq 0 ]]; then
        echo "    [resume] ${run_id} still paused after ratchet approvals -> resuming" >&2
        if api_post "/api/v1/orchestrations/${run_id}/resume" '{}' >/dev/null; then
          resumed_after_ratchets=1
          echo "resumed_after_ratchet" >>"$approval_log"
        fi
      fi
    fi

    if (( elapsed > 0 && elapsed % 30 == 0 )); then
      echo "    [poll ${elapsed}s/${max_secs}s] ${run_id} status=${status} gen=${current_gen} ms=${ms_done}/${ms_total}" >&2
    fi

    sleep 3
    elapsed=$((elapsed + 3))
  done

  echo "timeout"
}

verify_and_record() {
  local idx="$1"
  local pid="$2"
  local mode="$3"
  local run_id="$4"
  local final_status="$5"
  local duration_ms="$6"
  local approval_log="$7"
  local out_json="$8"

  local repo_dir="$ROOT_DIR/repos/${pid}"
  local detail_json bus_json
  detail_json="$(api_get "/api/v1/orchestrations/${run_id}")"
  bus_json="$(api_get "/api/v1/orchestrations/${run_id}/bus" || echo '[]')"

  local branch="swarmoo/orch/${run_id}"
  local branch_exists=0
  local main_sha=""
  local checkpoint_count=0
  local unittest_exit=-1
  local unittest_output=""
  local wt_dir=""

  if git -C "$repo_dir" rev-parse --verify "refs/heads/${branch}" >/dev/null 2>&1; then
    branch_exists=1
    checkpoint_count="$(git -C "$repo_dir" log "$branch" --format='%B' | grep -c '^Swarmoo-Checkpoint:' || true)"
    wt_dir="$ROOT_DIR/.verify-wt/${pid}-${run_id}"
    mkdir -p "$(dirname "$wt_dir")"
    echo "$repo_dir" >"$(dirname "$wt_dir")/.repo-ref"
    rm -rf "$wt_dir"
    if git -C "$repo_dir" worktree add --detach "$wt_dir" "$branch" >/dev/null 2>&1; then
      VERIFY_WTS+=("$wt_dir")
      set +e
      unittest_output="$(cd "$wt_dir" && python3 -m unittest discover -s tests -v 2>&1)"
      unittest_exit=$?
      set -e
      git -C "$repo_dir" worktree remove --force "$wt_dir" >/dev/null 2>&1 || true
      rm -rf "$wt_dir"
    else
      unittest_output="failed to create detached verification worktree for ${branch}"
    fi
  else
    unittest_output="missing branch ${branch}"
  fi
  main_sha="$(git -C "$repo_dir" rev-parse main 2>/dev/null || echo '')"

  local detail_file bus_file unittest_file
  detail_file="$(mktemp)"
  bus_file="$(mktemp)"
  unittest_file="$(mktemp)"
  printf '%s' "$detail_json" >"$detail_file"
  printf '%s' "$bus_json" >"$bus_file"
  printf '%s' "$unittest_output" >"$unittest_file"

  python3 - "$idx" "$pid" "$mode" "$run_id" "$final_status" "$duration_ms" "$HOME_DIR" \
    "$branch" "$branch_exists" "$main_sha" "$checkpoint_count" "$unittest_exit" \
    "$detail_file" "$bus_file" "$unittest_file" "$approval_log" "$out_json" <<'PY'
import glob, json, os, sys

(
    idx_s, pid, mode, run_id, final_status, duration_ms_s, home_dir,
    branch, branch_exists_s, main_sha, checkpoint_count_s, unittest_exit_s,
    detail_file, bus_file, unittest_file, approval_log, out_json,
) = sys.argv[1:]

idx = int(idx_s)
duration_ms = int(duration_ms_s)
branch_exists = branch_exists_s == "1"
checkpoint_count = int(checkpoint_count_s)
unittest_exit = int(unittest_exit_s)

with open(detail_file) as f:
    detail = json.load(f)
with open(bus_file) as f:
    bus = json.load(f)
with open(unittest_file) as f:
    unittest_tail = f.read()[-1200:]
approvals = []
if os.path.exists(approval_log):
    with open(approval_log) as f:
        approvals = [line.strip() for line in f if line.strip()]

summary = detail["summary"]
config = detail.get("config", {})
milestones = detail.get("milestones", [])
workers = detail.get("worker_runs", [])
verdicts = detail.get("audit_verdicts", [])
base_sha = detail.get("base_commit_sha") or ""
main_untouched = bool(base_sha) and (main_sha == base_sha)

ext_dir = detail.get("external_artifacts_dir") or os.path.join(
    home_dir, "projects", pid, "orchestrations", run_id
)
handoff_mds = sorted(glob.glob(os.path.join(ext_dir, "generations", "gen-*", "handoff.md")))
handoff_jsons = sorted(glob.glob(os.path.join(ext_dir, "generations", "gen-*", "handoff.json")))
audit_mds = sorted(glob.glob(os.path.join(ext_dir, "audits", "*.md")))
plan_md_exists = os.path.isfile(os.path.join(ext_dir, "plan.md"))
audit_layers = sorted({v.get("layer") for v in verdicts if v.get("layer")})
ms_modes = sorted({m.get("execution_mode") for m in milestones if m.get("execution_mode")})

checks = {
    "status_completed": final_status == "completed",
    "branch_exists": branch_exists,
    "main_untouched": main_untouched,
    "unittest_passed": unittest_exit == 0,
}

if idx in (1, 2):
    expected_explore = 1 if idx == 1 else 2
    checks["explore_candidates_ok"] = config.get("explore_candidates") == expected_explore
    checks["checkpoint_trailer_present"] = checkpoint_count >= 1
elif idx in (3, 4):
    checks["swarm_workers_ge_4"] = len(workers) >= 4
elif idx == 5:
    checks["milestones_completed_2"] = summary.get("milestones_completed") == 2
    checks["generation_rotated"] = summary.get("current_generation", 0) >= 2
    checks["handoff_mirror_present"] = len(handoff_mds) >= 1 and len(handoff_jsons) >= 1
    checks["audit_layers_l1_l2_l3"] = {"deterministic_ratchet", "spec_conformance", "adversarial_audit"}.issubset(audit_layers)
    checks["checkpoint_trailer_present"] = checkpoint_count >= 1
elif idx == 6:
    checks["milestones_completed_2"] = summary.get("milestones_completed") == 2
    checks["generation_rotated"] = summary.get("current_generation", 0) >= 2
    checks["handoff_mirror_present"] = len(handoff_mds) >= 1 and len(handoff_jsons) >= 1
    checks["audit_layers_l1_l2_l3"] = {"deterministic_ratchet", "spec_conformance", "adversarial_audit"}.issubset(audit_layers)
    checks["nested_swarm_and_boost"] = {"swarm", "boost"}.issubset(ms_modes)
    checks["checkpoint_trailer_present"] = checkpoint_count >= 1
elif idx == 7:
    checks["entry_alias_goal"] = summary.get("entry_alias") == "goal"
    checks["strategy_teamwork"] = summary.get("strategy") == "teamwork"
    checks["auto_decompose_false"] = config.get("auto_decompose") is False
    checks["single_milestone"] = len(milestones) == 1
    req_layers = milestones[0].get("required_audit_layers", []) if milestones else []
    checks["goal_l1_l2_only"] = set(req_layers) == {"deterministic_ratchet", "spec_conformance"}
    checks["checkpoint_trailer_present"] = checkpoint_count >= 1
elif idx == 8:
    checks["entry_alias_goal"] = summary.get("entry_alias") == "goal"
    checks["strategy_teamwork"] = summary.get("strategy") == "teamwork"
    checks["auto_decompose_true"] = config.get("auto_decompose") is True
    all_criteria = [c for m in milestones for c in m.get("criteria", [])]
    has_file = {"kind": "file_exists", "path": "src/envdiff.py"} in all_criteria
    has_ratchet = any(c.get("kind") == "ratchet_pass" and c.get("ratchet_id") == "cli-ratchet-1" for c in all_criteria)
    checks["goal_criteria_preserved"] = has_file and has_ratchet
    checks["audit_verdicts_present"] = len(verdicts) >= 1
    checks["checkpoint_trailer_present"] = checkpoint_count >= 1

failures = [k for k, ok in checks.items() if not ok]
record = {
    "index": idx,
    "project": pid,
    "mode": mode,
    "run_id": run_id,
    "strategy": summary.get("strategy"),
    "entry_alias": summary.get("entry_alias"),
    "status": final_status,
    "duration_ms": duration_ms,
    "branch": branch,
    "branch_exists": branch_exists,
    "landing_status": summary.get("landing_status"),
    "main_untouched": main_untouched,
    "checkpoint_trailers": checkpoint_count,
    "current_generation": summary.get("current_generation"),
    "milestones_completed": summary.get("milestones_completed"),
    "milestones_total": summary.get("milestones_total"),
    "milestone_modes": ms_modes,
    "workers_count": len(workers),
    "bus_messages_count": len(bus),
    "audit_layers_present": audit_layers,
    "audit_verdicts_count": len(verdicts),
    "external_artifacts_dir": ext_dir,
    "plan_md_exists": plan_md_exists,
    "handoff_md_files": [os.path.relpath(p, ext_dir) for p in handoff_mds],
    "handoff_json_files": [os.path.relpath(p, ext_dir) for p in handoff_jsons],
    "audit_md_files": [os.path.relpath(p, ext_dir) for p in audit_mds],
    "approvals": approvals,
    "total_input_tokens": summary.get("total_input_tokens", 0),
    "total_output_tokens": summary.get("total_output_tokens", 0),
    "unittest_exit": unittest_exit,
    "unittest_tail": unittest_tail if unittest_exit != 0 else "",
    "checks": checks,
    "failures": failures,
    "passed": len(failures) == 0,
}

with open(out_json, "w") as f:
    json.dump(record, f, indent=2)

verdict = "PASS" if record["passed"] else f"FAIL ({', '.join(failures)})"
print(
    f"  [{idx}/8] {pid} ({mode}) run={run_id}: {verdict} | "
    f"status={final_status} dur={duration_ms}ms gen={record['current_generation']} "
    f"ms={record['milestones_completed']}/{record['milestones_total']} "
    f"workers={record['workers_count']} bus={record['bus_messages_count']} "
    f"ho={len(handoff_mds)} cp={checkpoint_count} unittest={unittest_exit}"
)
PY
  rm -f "$detail_file" "$bus_file" "$unittest_file"
}

run_project() {
  local idx="$1"
  local meta pid mode
  meta="$(project_meta "$idx")"
  pid="${meta%%|*}"
  mode="${meta##*|}"

  echo "  -> [${idx}/8] ${pid} (mode=${mode}, timeout=${TIMEOUT_SECS}s)"
  init_project_repo "$idx" "$pid" "$mode"

  local start_ms end_ms launch_json run_id final_status approval_log out_json
  approval_log="$(mktemp)"
  out_json="$RUNS_TMP_DIR/${idx}-${pid}.json"
  start_ms="$(python3 -c 'import time; print(int(time.time()*1000))')"

  if ! launch_json="$(launch_project_run "$idx" "$pid")"; then
    end_ms="$(python3 -c 'import time; print(int(time.time()*1000))')"
    echo "    launch error output: ${launch_json}" >&2
    python3 - "$idx" "$pid" "$mode" "$((end_ms - start_ms))" "$out_json" <<'PY'
import json, sys
idx, pid, mode, dur, out_json = int(sys.argv[1]), sys.argv[2], sys.argv[3], int(sys.argv[4]), sys.argv[5]
with open(out_json, "w") as f:
    json.dump({
        "index": idx, "project": pid, "mode": mode, "run_id": None,
        "status": "launch_failed", "duration_ms": dur,
        "checks": {"launch_ok": False}, "failures": ["launch_failed"], "passed": False,
    }, f, indent=2)
PY
    rm -f "$approval_log"
    echo "  [${idx}/8] ${pid} (${mode}): FAIL (launch_failed)" >&2
    return 0
  fi

  run_id="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["summary"]["id"])' <<< "$launch_json")"
  echo "    launched run_id=${run_id}"
  final_status="$(wait_for_run "$run_id" "$TIMEOUT_SECS" "$approval_log")"
  end_ms="$(python3 -c 'import time; print(int(time.time()*1000))')"

  verify_and_record "$idx" "$pid" "$mode" "$run_id" "$final_status" "$((end_ms - start_ms))" "$approval_log" "$out_json"
  rm -f "$approval_log"
}

SELECTED=()
for i in 1 2 3 4 5 6 7 8; do
  meta="$(project_meta "$i")"
  mode="${meta##*|}"
  if [[ -n "$ONLY_PROJECT" && "$i" != "$ONLY_PROJECT" ]]; then
    continue
  fi
  if [[ -n "$ONLY_MODE" && "$mode" != "$ONLY_MODE" ]]; then
    continue
  fi
  SELECTED+=("$i")
done

echo "[2/4] Selected ${#SELECTED[@]} project(s): ${SELECTED[*]}"
echo "[3/4] Running live orchestration projects"
for idx in "${SELECTED[@]}"; do
  run_project "$idx"
done

echo "[4/4] Writing metrics report -> ${METRICS_FILE}"
python3 - "$ROOT_DIR" "$HOME_DIR" "$API" "$RUNS_TMP_DIR" "$METRICS_FILE" <<'PY'
import glob, json, os, sys

root_dir, home_dir, api, parts_dir, metrics_file = sys.argv[1:]
projects = []
for path in sorted(glob.glob(os.path.join(parts_dir, "*.json")), key=lambda p: int(os.path.basename(p).split("-", 1)[0])):
    with open(path) as f:
        projects.append(json.load(f))

passed = sum(1 for p in projects if p.get("passed"))
failed = [f'{p["project"]}({",".join(p.get("failures", [p["status"]]))})' for p in projects if not p.get("passed")]
report = {
    "root": root_dir,
    "swarmoo_home": home_dir,
    "api": api,
    "selected_count": len(projects),
    "passed_count": passed,
    "failed_count": len(failed),
    "all_passed": len(failed) == 0 and len(projects) > 0,
    "projects": projects,
}
tmp_path = metrics_file + ".tmp"
with open(tmp_path, "w") as f:
    json.dump(report, f, indent=2)
os.replace(tmp_path, metrics_file)
print(json.dumps(report, indent=2))
if not report["all_passed"]:
    print(f"FAILED live orchestration projects: {', '.join(failed)}", file=sys.stderr)
    sys.exit(1)
PY
