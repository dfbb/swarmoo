#!/usr/bin/env bash
set -euo pipefail

# Live 3-engine mac-host E2E benchmark runner for Swarmoo v2 (project-1..project-10).
# Usage:
#   ./tests/e2e/ten_project_live.sh                 # Run full 1..10 suite
#   ./tests/e2e/ten_project_live.sh --project 5     # Run single project #5

ROOT_DIR="${SWARMOO_LIVE_ROOT:-/Users/dfbb/Sites/agents/tmp/ten-project-v2}"
HOME_DIR="${SWARMOO_HOME:-$ROOT_DIR/.swarmoo-home}"
PORT="${SWARMOO_DEBUG_API_PORT:-7788}"
API="http://127.0.0.1:${PORT}"
REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SWARMOO_BIN="${SWARMOO_BIN:-$REPO_ROOT/target/debug/swarmoo}"
ONLY_PROJECT=""
KEEP_DAEMON=0
METRICS_FILE="$ROOT_DIR/metrics.json"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --project) ONLY_PROJECT="${2:-}"; shift 2 ;;
    --keep-daemon) KEEP_DAEMON=1; shift ;;
    --root) ROOT_DIR="${2:-}"; HOME_DIR="$ROOT_DIR/.swarmoo-home"; METRICS_FILE="$ROOT_DIR/metrics.json"; shift 2 ;;
    --port) PORT="${2:-}"; API="http://127.0.0.1:${PORT}"; shift 2 ;;
    *) echo "Unknown flag: $1" >&2; exit 2 ;;
  esac
done

for bin in claude codex agy curl python3 git; do
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "Missing required host binary: $bin" >&2
    exit 1
  fi
done

if [[ ! -x "$SWARMOO_BIN" ]]; then
  echo "Swarmoo binary not found at $SWARMOO_BIN (build on mac-host first)" >&2
  exit 1
fi

mkdir -p "$ROOT_DIR" "$HOME_DIR"
export SWARMOO_HOME="$HOME_DIR"

DAEMON_PID=""
cleanup() {
  if [[ "$KEEP_DAEMON" -eq 0 && -n "$DAEMON_PID" ]]; then
    kill "$DAEMON_PID" >/dev/null 2>&1 || true
    wait "$DAEMON_PID" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

api_get() { curl -sf "$API$1"; }
api_post() { curl -sf -X POST -H 'Content-Type: application/json' -d "$2" "$API$1"; }
api_put() { curl -sf -X PUT -H 'Content-Type: application/json' -d "$2" "$API$1"; }

echo "[1/4] Starting isolated swarmoo daemon on $API (SWARMOO_HOME=$HOME_DIR)"
"$SWARMOO_BIN" daemon run --debug-api-port "$PORT" >"$ROOT_DIR/daemon.log" 2>&1 &
DAEMON_PID=$!

for _ in $(seq 1 50); do
  if api_get /api/v1/health >/dev/null 2>&1; then break; fi
  sleep 0.2
done
api_get /api/v1/health >/dev/null

echo "[2/4] Verifying Unified Capability Library (import, 4-layer bind, preview, skill_read telemetry)"
ORCA_DIR="$REPO_ROOT/3rd/orca-flow"
IMPORTED_ID=""
if [[ -d "$ORCA_DIR" ]]; then
  IMPORTED_ID="$(api_post /api/v1/capabilities/skills/import "{\"src_dir\":\"$ORCA_DIR\",\"layer\":\"global\",\"project_id\":null}" | python3 -c 'import sys,json; print(json.load(sys.stdin)["asset"]["id"])')"
  echo "  Imported external skill: $IMPORTED_ID (scripts default untrusted)"
fi

CUSTOM_SKILL_BODY='---\nname: Live Check\ndescription: Verify test.sh exits 0\ndefault_mode: on_demand\n---\nImplementers: run sh test.sh before finishing. Read-only reviewers: inspect test.sh and Daemon Ratchet output without executing tests.\n'
api_put /api/v1/capabilities/skill/live-check "{\"layer\":\"global\",\"content\":\"${CUSTOM_SKILL_BODY}\",\"note\":\"live-e2e\"}" >/dev/null
api_post /api/v1/capabilities/bindings '{"id":"bind-live-global","project_id":"","scope":{"scope_kind":"global"},"prompt_override":null,"prompt_version":{"kind":"latest"},"scenarios":["bugfix-fast"],"skill_ops":[{"skill_id":"live-check","op":{"op":"add","mode":"on_demand","version":{"kind":"latest"}}},{"skill_id":"adversarial-review","op":{"op":"add","mode":"on_demand","version":{"kind":"latest"}}}],"updated_at":1}' >/dev/null

init_project_repo() {
  local idx="$1"
  local slug="$2"
  local dir="$ROOT_DIR/project-${idx}"
  mkdir -p "$dir"
  if [[ ! -d "$dir/.git" ]]; then
    git -C "$dir" init -b main >/dev/null
    git -C "$dir" config user.name "Swarmoo E2E"
    git -C "$dir" config user.email "e2e@local"
    cat >"$dir/README.md" <<EOF
# project-${idx} (${slug})
Minimal Swarmoo v2 live collaboration benchmark repository.
EOF
    git -C "$dir" add README.md
    git -C "$dir" commit -m "init project-${idx}" >/dev/null
  fi
  api_post /api/v1/projects "{\"id\":\"project-${idx}\",\"name\":\"${slug}\",\"primary_repo_path\":\"${dir}\",\"jrpg_theme\":\"office\",\"safety_mode\":\"tiered\",\"spawn_admin\":false}" >/dev/null
}

wait_for_task() {
  local tid="$1"
  local max_secs="${2:-240}"
  local elapsed=0
  while (( elapsed < max_secs )); do
    local st
    st="$(api_get "/api/v1/tasks?task_id=${tid}" | python3 -c 'import sys,json; ts=json.load(sys.stdin); print(ts[0]["status"] if ts else "missing")')"
    if [[ "$st" == "done" || "$st" == "escalated" ]]; then
      echo "$st"
      return 0
    fi
    sleep 2
    elapsed=$((elapsed + 2))
  done
  echo "timeout"
}

run_project() {
  local idx="$1"
  local slug lane mode title desc
  case "$idx" in
    1) slug="sysinfo"; lane="fast"; mode="single"; title="CPU/mem/macOS sysinfo script"; desc="Create sysinfo.sh and test.sh verifying exit 0 and stdout fields." ;;
    2) slug="battery"; lane="fast"; mode="single"; title="Battery inspector script"; desc="Create battery.sh and test.sh printing battery status or AC fallback." ;;
    3) slug="dir-stats"; lane="fast"; mode="single"; title="Directory stats script"; desc="Create dir_stats.sh and test.sh counting files/bytes." ;;
    4) slug="clipboard"; lane="standard"; mode="single"; title="Clipboard trimmer script"; desc="Create trim_clip.sh and test.sh trimming trailing whitespace." ;;
    5) slug="process-check"; lane="standard"; mode="single"; title="Process checker script"; desc="Create proc_check.sh and test.sh checking a process name safely." ;;
    6) slug="disk-alert"; lane="standard"; mode="single"; title="Disk alert script"; desc="Create disk_alert.sh and test.sh reporting df usage threshold." ;;
    7) slug="dedup-lines"; lane="standard"; mode="single"; title="Deduplicate lines script"; desc="Create dedup.sh and test.sh deduplicating stdin lines preserving order." ;;
    8) slug="sysinfo-md"; lane="standard"; mode="dag"; title="Sysinfo markdown DAG"; desc="3-task parallel DAG (p8-t1 || p8-t2 -> p8-t3) generating sysinfo Markdown table." ;;
    9) slug="sha256-tool"; lane="full"; mode="race"; title="SHA-256 helper script"; desc="Create sha256_tool.sh and test.sh hashing sample input." ;;
    10) slug="aggregator"; lane="standard"; mode="single"; title="Cross-project aggregator"; desc="Create run_all.sh and test.sh that discover sibling projects under ${ROOT_DIR}/project-1 through ${ROOT_DIR}/project-9 (or via project_list primary_repo_path), execute sh test.sh inside each existing project directory, and verify exit 0." ;;
    *) echo "Invalid project index: $idx" >&2; exit 2 ;;
  esac

  init_project_repo "$idx" "$slug"
  local start_ms end_ms preview_json tokens bundle_hash spec_field=""
  preview_json="$(api_post /api/v1/capabilities/preview "{\"project_id\":\"project-${idx}\",\"role\":\"worker\"}")"
  tokens="$(echo "$preview_json" | python3 -c 'import sys,json; print(json.load(sys.stdin)["estimated_tokens"])')"
  bundle_hash="$(echo "$preview_json" | python3 -c 'import sys,json; print(json.load(sys.stdin)["bundle"]["bundle_hash"])')"
  api_post /api/v1/capabilities/skills/live-check/read "{\"project_id\":\"project-${idx}\",\"bundle_hash\":\"${bundle_hash}\",\"caller_id\":\"live-p${idx}\"}" >/dev/null

  if [[ "$idx" == "2" ]]; then
    api_post /api/v1/inbox "{\"scope\":\"user\",\"target_bot_id\":null,\"project_id\":\"project-${idx}\",\"category\":\"decision\",\"payload_json\":\"{\\\"topic\\\":\\\"battery-e2e\\\"}\",\"pow_evidence_json\":null,\"priority\":10}" >/dev/null
    api_get "/api/v1/inbox?scope=user&project_id=project-${idx}" | python3 -c 'import sys,json; items=json.load(sys.stdin); assert any("battery-e2e" in i.get("payload_json","") for i in items), f"missing inbox item: {items}"'
  fi

  if [[ "$idx" == "3" ]]; then
    api_post /api/v1/blackboard/set "{\"namespace\":\"project:project-${idx}\",\"key\":\"cas/p${idx}\",\"expected_version\":0,\"value_json\":\"{\\\"step\\\":1}\",\"updated_by\":\"human\"}" >/dev/null
    local cas_code
    cas_code="$(curl -s -o /dev/null -w '%{http_code}' -X POST -H 'Content-Type: application/json' -d "{\"namespace\":\"project:project-${idx}\",\"key\":\"cas/p${idx}\",\"expected_version\":0,\"value_json\":\"{\\\"step\\\":2}\",\"updated_by\":\"human\"}" "$API/api/v1/blackboard/set")"
    if [[ "$cas_code" != "409" ]]; then
      echo "Expected 409 cas_conflict on project-${idx}, got HTTP ${cas_code}" >&2
      exit 1
    fi
    api_get "/api/v1/blackboard/get?namespace=project:project-${idx}&key=cas%2Fp${idx}" | python3 -c 'import sys,json; entry=json.load(sys.stdin); assert entry["version"] == 1, f"unexpected bb version: {entry}"'
  fi

  if [[ "$idx" == "4" ]]; then
    api_post /api/v1/chat "{\"project_id\":\"project-${idx}\",\"channel_id\":\"main\",\"sender_id\":\"human\",\"content\":\"@all trim_clip check ready\"}" >/dev/null
    api_get "/api/v1/chat?project_id=project-${idx}&channel_id=main&limit=20" | python3 -c 'import sys,json; msgs=json.load(sys.stdin); assert any("@all trim_clip check ready" in m.get("content","") for m in msgs), f"missing chat msg: {msgs}"'
  fi

  if [[ "$lane" == "full" ]]; then
    api_post /api/v1/blackboard/set "{\"namespace\":\"project:project-${idx}\",\"key\":\"spec/p${idx}\",\"expected_version\":0,\"value_json\":\"{\\\"goal\\\":\\\"${title}\\\"}\",\"updated_by\":\"human\"}" >/dev/null
    spec_field=",\"spec_key\":\"spec/p${idx}\""
  fi

  start_ms="$(python3 -c 'import time; print(int(time.time()*1000))')"
  local final_status
  if [[ "$idx" == "8" ]]; then
    api_post /api/v1/tasks "{\"id\":\"p8-t1\",\"project_id\":\"project-8\",\"title\":\"Collect sysinfo rows\",\"description\":\"Create collect.sh emitting Markdown sysinfo rows and exiting 0.\",\"lane\":\"standard\",\"execution_mode\":\"single\",\"scope\":\"collect\",\"write_allowlist\":[\"collect.sh\"],\"deps\":[],\"ratchets\":[{\"id\":\"collect-sh\",\"command\":\"sh\",\"args\":[\"-c\",\"test -f collect.sh && sh collect.sh\"],\"timeout_secs\":60}]}" >/dev/null
    api_post /api/v1/tasks "{\"id\":\"p8-t2\",\"project_id\":\"project-8\",\"title\":\"Create runner and docs\",\"description\":\"Create run.sh wrapping Markdown table output and document usage in README.md.\",\"lane\":\"standard\",\"execution_mode\":\"single\",\"scope\":\"runner\",\"write_allowlist\":[\"run.sh\",\"README.md\"],\"deps\":[],\"ratchets\":[{\"id\":\"run-sh\",\"command\":\"sh\",\"args\":[\"-c\",\"test -f run.sh && test -f README.md\"],\"timeout_secs\":60}]}" >/dev/null
    api_post /api/v1/tasks "{\"id\":\"p8-t3\",\"project_id\":\"project-8\",\"title\":\"Integrate test.sh\",\"description\":\"Create test.sh verifying collect.sh and run.sh exit 0 and emit Markdown table output.\",\"lane\":\"standard\",\"execution_mode\":\"single\",\"scope\":\"integration\",\"write_allowlist\":[\"test.sh\"],\"deps\":[\"p8-t1\",\"p8-t2\"],\"ratchets\":[{\"id\":\"test-sh\",\"command\":\"sh\",\"args\":[\"-c\",\"test -f test.sh && sh test.sh\"],\"timeout_secs\":60}]}" >/dev/null
    local st1 st2
    st1="$(wait_for_task "p8-t1" 240)"
    st2="$(wait_for_task "p8-t2" 240)"
    if [[ "$st1" == "done" && "$st2" == "done" ]]; then
      final_status="$(wait_for_task "p8-t3" 240)"
    else
      final_status="upstream_failed:${st1},${st2}"
    fi
  else
    api_post /api/v1/tasks "{\"id\":\"p${idx}-t1\",\"project_id\":\"project-${idx}\",\"title\":\"${title}\",\"description\":\"${desc}\",\"lane\":\"${lane}\",\"execution_mode\":\"${mode}\",\"scope\":\"main\",\"write_allowlist\":[\"*.sh\",\"README.md\"]${spec_field},\"ratchets\":[{\"id\":\"test-sh\",\"command\":\"sh\",\"args\":[\"-c\",\"test -f test.sh && sh test.sh\"],\"timeout_secs\":60}]}" >/dev/null
    final_status="$(wait_for_task "p${idx}-t1" 240)"
  fi
  end_ms="$(python3 -c 'import time; print(int(time.time()*1000))')"
  local duration_ms=$((end_ms - start_ms))
  echo "  project-${idx} (${slug}, lane=${lane}, mode=${mode}): status=${final_status} duration=${duration_ms}ms tokens=${tokens} bundle=${bundle_hash:0:12}"
  RESULTS_LINES+=("{\"project\":\"project-${idx}\",\"slug\":\"${slug}\",\"lane\":\"${lane}\",\"mode\":\"${mode}\",\"status\":\"${final_status}\",\"duration_ms\":${duration_ms},\"hot_memory_tokens\":${tokens},\"bundle_hash\":\"${bundle_hash}\"}")
}

echo "[3/4] Running live projects"
RESULTS_LINES=()
if [[ -n "$ONLY_PROJECT" ]]; then
  run_project "$ONLY_PROJECT"
else
  for i in $(seq 1 10); do
    run_project "$i"
  done
fi

echo "[4/4] Writing metrics report -> $METRICS_FILE"
SKILL_HITS="$(api_get '/api/v1/capabilities?kind=skill&q=live-check' | python3 -c 'import sys,json; items=json.load(sys.stdin); print(items[0]["hit_count"] if items else 0)')"
JSON_ARRAY="[$(IFS=,; echo "${RESULTS_LINES[*]}")]"
python3 - <<PY
import json, sys
data = {
    "root": "$ROOT_DIR",
    "api": "$API",
    "imported_orca_skill": "$IMPORTED_ID" or None,
    "live_check_skill_hits": int("$SKILL_HITS"),
    "projects": json.loads('''$JSON_ARRAY'''),
}
with open("$METRICS_FILE", "w") as f:
    json.dump(data, f, indent=2)
print(json.dumps(data, indent=2))
failed = [f'{p["project"]}({p["status"]})' for p in data["projects"] if p["status"] != "done"]
if failed:
    print(f"FAILED live projects: {', '.join(failed)}", file=sys.stderr)
    sys.exit(1)
PY
