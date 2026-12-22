#!/usr/bin/env bash
# End-to-end acceptance for Jackfield.
# Drives the compiled relay + relay-mock binaries over HTTP and asserts 11
# end-to-end behaviours. Requires curl, node, and `cargo` on PATH. Exits
# non-zero on any failure and cleans up all processes and temp files via trap.

set -euo pipefail

REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$REPO_ROOT"

UNAME_S=$(uname -s)
case "$UNAME_S" in
  MINGW*|MSYS*|CYGWIN*) IS_WINDOWS=1 ;;
  *) IS_WINDOWS=0 ;;
esac

command -v curl >/dev/null 2>&1 || { echo "e2e: curl is required" >&2; exit 1; }
command -v node >/dev/null 2>&1 || { echo "e2e: node is required for JSON assertions" >&2; exit 1; }

PYTHON=""
if [ "$IS_WINDOWS" = 1 ]; then
  for candidate in python python3 py; do
    if command -v "$candidate" >/dev/null 2>&1; then
      PYTHON="$candidate"
      break
    fi
  done
  if [ -z "$PYTHON" ]; then
    echo "e2e: Python 3 is required on Windows for the Ctrl+C helper" >&2
    exit 1
  fi
fi

echo "==> Building relay and relay-mock binaries"
cargo build -p relay-cli -p relay-mock

TARGET_DIR=$(cargo metadata --format-version 1 --no-deps | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>process.stdout.write(JSON.parse(s).target_directory));')
if [ "$IS_WINDOWS" = 1 ]; then
  EXE_SUFFIX=".exe"
else
  EXE_SUFFIX=""
fi
RELAY_BIN="$TARGET_DIR/debug/relay$EXE_SUFFIX"
MOCK_BIN="$TARGET_DIR/debug/relay-mock$EXE_SUFFIX"
[ -x "$RELAY_BIN" ] || { echo "e2e: relay binary not found at $RELAY_BIN" >&2; exit 1; }
[ -x "$MOCK_BIN" ] || { echo "e2e: relay-mock binary not found at $MOCK_BIN" >&2; exit 1; }

TMP_ROOT="${RELAY_E2E_TMP_ROOT:-${TMPDIR:-/tmp}}"
mkdir -p "$TMP_ROOT"
TMP_DIR="$TMP_ROOT/relay-e2e-$$-$RANDOM"
while [ -e "$TMP_DIR" ]; do
  TMP_DIR="$TMP_ROOT/relay-e2e-$$-$RANDOM"
done
mkdir -p "$TMP_DIR"
DATA_DIR="$TMP_DIR/data"
mkdir -p "$DATA_DIR"

MOCK_PID=""
RELAY_RUNNER_PID=""
RELAY_PID_FILE=""
RELAY_STOP_FILE=""
RELAY_LOG=""

cleanup() {
  local status=$?
  set +e
  if [ -n "$MOCK_PID" ]; then
    kill "$MOCK_PID" 2>/dev/null
    sleep 0.1
    kill -9 "$MOCK_PID" 2>/dev/null
    if command -v taskkill >/dev/null 2>&1; then
      taskkill //F //PID "$MOCK_PID" >/dev/null 2>&1
    fi
  fi
  if [ -n "$RELAY_RUNNER_PID" ] && kill -0 "$RELAY_RUNNER_PID" 2>/dev/null; then
    if [ "$IS_WINDOWS" = 1 ]; then
      [ -n "$RELAY_STOP_FILE" ] && : > "$RELAY_STOP_FILE" 2>/dev/null
    else
      kill -INT "$RELAY_RUNNER_PID" 2>/dev/null
    fi
    sleep 0.5
    kill -9 "$RELAY_RUNNER_PID" 2>/dev/null
  fi
  if [ "$IS_WINDOWS" = 1 ] && [ -n "$RELAY_PID_FILE" ] && [ -f "$RELAY_PID_FILE" ]; then
    local child_pid
    child_pid=$(cat "$RELAY_PID_FILE" 2>/dev/null)
    if [ -n "$child_pid" ] && command -v taskkill >/dev/null 2>&1; then
      taskkill //F //PID "$child_pid" >/dev/null 2>&1
    fi
  fi
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR" 2>/dev/null
    if [ -d "$TMP_DIR" ]; then
      sleep 0.3
      rm -rf "$TMP_DIR" 2>/dev/null
    fi
  fi
  trap - EXIT
  exit "$status"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

pass() {
  echo "PASS $1: $2"
}

wait_for_pattern() {
  local file="$1" pattern="$2" i
  for i in $(seq 1 150); do
    if [ -f "$file" ] && grep -q -- "$pattern" "$file" 2>/dev/null; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}

json_field() {
  node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));let v;try{v=new Function("d","return ("+process.argv[2]+")")(d);}catch(e){console.error("json_field error: "+e.message);process.exit(1);}if(v===undefined||v===null){console.error("missing field: "+process.argv[2]);process.exit(1);}process.stdout.write(typeof v==="string"?v:JSON.stringify(v));' "$1" "$2"
}

req_id_from_headers() {
  tr -d '\r' < "$1" | awk 'tolower($1) == "x-request-id:" { print $2 }' | tail -n 1
}

api_call() {
  local method="$1" path="$2" token="$3" body="$4" out_body="$5" out_hdr="$6"
  local -a args=(-sS -o "$out_body" -D "$out_hdr" -w "%{http_code}" -X "$method")
  if [ -n "$token" ]; then
    args+=(-H "Authorization: Bearer $token")
  fi
  if [ -n "$body" ]; then
    args+=(-H "Content-Type: application/json" --data-binary "@$body")
  fi
  curl "${args[@]}" "$BASE_URL$path" || true
}

wait_log() {
  local rid="$1" out="$2" i code
  for i in $(seq 1 150); do
    code=$(curl -sS -o "$out" -w "%{http_code}" -H "Authorization: Bearer $ADMIN_TOKEN" "$BASE_URL/api/logs/$rid" 2>/dev/null || true)
    if [ "$code" = "200" ]; then
      return 0
    fi
    sleep 0.1
  done
  echo "e2e: timed out waiting for log $rid (last status $code)" >&2
  cat "$out" 2>/dev/null >&2 || true
  return 1
}

start_relay() {
  local data_dir="$1" log="$2" pidf="$3" stopf="$4"
  RELAY_LOG="$log"
  RELAY_PID_FILE="$pidf"
  RELAY_STOP_FILE="$stopf"
  rm -f "$log" "$pidf" "$stopf"
  if [ "$IS_WINDOWS" = 1 ]; then
    RELAY_MEMORY_SECRET=1 "$PYTHON" "$REPO_ROOT/scripts/ctrlc_runner.py" \
      --log "$log" --pid-file "$pidf" --stop-file "$stopf" -- \
      "$RELAY_BIN" serve --data-dir "$data_dir" --bind 127.0.0.1:0 &
    RELAY_RUNNER_PID=$!
  else
    RELAY_MEMORY_SECRET=1 "$RELAY_BIN" serve --data-dir "$data_dir" --bind 127.0.0.1:0 >"$log" 2>&1 &
    RELAY_RUNNER_PID=$!
  fi
  if ! wait_for_pattern "$log" "listening on http://"; then
    echo "e2e: relay did not report listening address" >&2
    cat "$log" 2>/dev/null >&2 || true
    exit 1
  fi
  BASE_URL=$(sed -n 's/.*listening on \(http[^[:space:]]*\).*/\1/p' "$log" | head -n 1 | tr -d '\r')
  if [ -z "$BASE_URL" ]; then
    echo "e2e: failed to parse relay base URL from log" >&2
    cat "$log" 2>/dev/null >&2 || true
    exit 1
  fi
  local i health_code
  for i in $(seq 1 100); do
    health_code=$(curl -sS -o /dev/null -w "%{http_code}" "$BASE_URL/api/health" 2>/dev/null || true)
    if [ "$health_code" = "200" ]; then
      return 0
    fi
    sleep 0.1
  done
  echo "e2e: relay health did not become ready" >&2
  cat "$log" 2>/dev/null >&2 || true
  exit 1
}

stop_relay() {
  local code=0
  if [ "$IS_WINDOWS" = 1 ]; then
    : > "$RELAY_STOP_FILE"
  else
    kill -INT "$RELAY_RUNNER_PID"
  fi
  if wait "$RELAY_RUNNER_PID"; then
    code=0
  else
    code=$?
  fi
  RELAY_RUNNER_PID=""
  return "$code"
}

write_chat_body() {
  local file="$1" model="$2" stream="$3"
  cat > "$file" <<JSON
{"model":"$model","messages":[{"role":"user","content":"hello"}],"stream":$stream}
JSON
}

UPSTREAM_KEY="sk-e2e-upstream-SUPERSECRET-123456"

# ---------------------------------------------------------------------------
# Mock upstream script (7 actions consumed strictly in order):
# 0 nonstream 200, 1 SSE stream, 2 nonstream 500, 3 nonstream 200 (retry),
# 4-6 nonstream 5xx (retries exhausted).
# ---------------------------------------------------------------------------
cat > "$TMP_DIR/mock-script.json" <<'JSON'
{
  "expected_key": "sk-e2e-upstream-SUPERSECRET-123456",
  "actions": [
    {
      "action": "chat_non_stream",
      "status": 200,
      "body": {
        "id": "chatcmpl-e2e-1",
        "object": "chat.completion",
        "created": 0,
        "model": "upstream-chat",
        "choices": [
          {"index": 0, "message": {"role": "assistant", "content": "e2e hello"}, "finish_reason": "stop"}
        ],
        "usage": {
          "prompt_tokens": 13,
          "completion_tokens": 7,
          "total_tokens": 20,
          "prompt_tokens_details": {"cached_tokens": 2},
          "completion_tokens_details": {"reasoning_tokens": 3}
        }
      }
    },
    {
      "action": "chat_stream",
      "status": 200,
      "chunks": [
        "data: {\"id\":\"chatcmpl-e2e-stream\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"upstream-chat\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"e2e \"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-e2e-stream\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"upstream-chat\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"stream\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":21,\"completion_tokens\":4,\"total_tokens\":25,\"prompt_tokens_details\":{\"cached_tokens\":1},\"completion_tokens_details\":{\"reasoning_tokens\":2}}}\n\n",
        "data: [DONE]\n\n"
      ]
    },
    {
      "action": "chat_non_stream",
      "status": 500,
      "body": {"error": {"message": "mock transient 500", "type": "server_error", "code": "mock_500"}}
    },
    {
      "action": "chat_non_stream",
      "status": 200,
      "body": {
        "id": "chatcmpl-e2e-retry",
        "object": "chat.completion",
        "created": 0,
        "model": "upstream-chat",
        "choices": [
          {"index": 0, "message": {"role": "assistant", "content": "recovered after retry"}, "finish_reason": "stop"}
        ],
        "usage": {"prompt_tokens": 9, "completion_tokens": 5, "total_tokens": 14}
      }
    },
    {
      "action": "chat_non_stream",
      "status": 500,
      "body": {"error": {"message": "mock 500 attempt 1"}}
    },
    {
      "action": "chat_non_stream",
      "status": 503,
      "body": {"error": {"message": "mock 503 attempt 2"}}
    },
    {
      "action": "chat_non_stream",
      "status": 500,
      "body": {"error": {"message": "mock 500 attempt 3"}}
    }
  ]
}
JSON

node -e 'const fs=require("fs");const s=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));fs.writeFileSync(process.argv[2],s.actions[1].chunks.join(""));' "$TMP_DIR/mock-script.json" "$TMP_DIR/expected.sse"

MOCK_LOG="$TMP_DIR/mock.log"
"$MOCK_BIN" --port 0 --script "$TMP_DIR/mock-script.json" >"$MOCK_LOG" 2>&1 &
MOCK_PID=$!
if ! wait_for_pattern "$MOCK_LOG" "relay-mock listening on"; then
  echo "e2e: relay-mock failed to start" >&2
  cat "$MOCK_LOG" >&2 || true
  exit 1
fi
MOCK_URL=$(sed -n 's/^relay-mock listening on \(http[^[:space:]]*\).*/\1/p' "$MOCK_LOG" | head -n 1 | tr -d '\r')
[ -n "$MOCK_URL" ] || fail "could not parse relay-mock URL"
echo "==> relay-mock at $MOCK_URL, relay data dir $DATA_DIR (temp)"

start_relay "$DATA_DIR" "$TMP_DIR/relay1.log" "$TMP_DIR/relay1.pid" "$TMP_DIR/relay1.stop"
echo "==> relay at $BASE_URL"

ADMIN_TOKEN=$(tr -d '\r\n' < "$DATA_DIR/admin-token.txt")
[ -n "$ADMIN_TOKEN" ] || fail "admin token file missing or empty"
[ "${#ADMIN_TOKEN}" -eq 64 ] || fail "admin token expected 64 hex chars"
echo "==> admin token loaded from data dir (not printed)"

# 1. health 200
code=$(curl -sS -o "$TMP_DIR/health.json" -w "%{http_code}" "$BASE_URL/api/health" || true)
[ "$code" = "200" ] || fail "1: /api/health expected 200, got $code: $(cat "$TMP_DIR/health.json" 2>/dev/null)"
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));if(d.ok!==true||typeof d.version!=="string"||!d.version){console.error("bad health body",d);process.exit(1);}' "$TMP_DIR/health.json"
pass 1 "GET /api/health -> 200 {ok:true, version}"

# 2. /api/providers without token -> 401
code=$(curl -sS -o "$TMP_DIR/unauth.json" -D "$TMP_DIR/unauth.hdr" -w "%{http_code}" "$BASE_URL/api/providers" || true)
[ "$code" = "401" ] || fail "2: /api/providers without token expected 401, got $code: $(cat "$TMP_DIR/unauth.json" 2>/dev/null)"
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const e=d.error;if(!e||e.code!=="invalid_admin_token"||e.type!=="invalid_request_error"||typeof e.request_id!=="string"||!e.request_id||typeof e.message!=="string"){console.error("bad error envelope",d);process.exit(1);}' "$TMP_DIR/unauth.json"
pass 2 "GET /api/providers without token -> 401 invalid_admin_token"

# 3. create provider/key/model/vkey/whitelist
cat > "$TMP_DIR/provider-req.json" <<JSON
{
  "name": "e2e-mock",
  "base_url": "$MOCK_URL/v1",
  "enabled": true,
  "key_strategy": "round_robin",
  "timeout_ms": 5000,
  "max_retries": 2
}
JSON
code=$(api_call POST "/api/providers" "$ADMIN_TOKEN" "$TMP_DIR/provider-req.json" "$TMP_DIR/provider.json" "$TMP_DIR/provider.hdr")
[ "$code" = "201" ] || fail "3: POST /api/providers expected 201, got $code: $(cat "$TMP_DIR/provider.json" 2>/dev/null)"
PROVIDER_ID=$(json_field "$TMP_DIR/provider.json" "d.id")
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));if(d.name!=="e2e-mock"||d.base_url!==process.argv[2]+"/v1"||d.max_retries!==2||!Array.isArray(d.keys)||d.keys.length!==0){console.error("bad provider create",d);process.exit(1);}' "$TMP_DIR/provider.json" "$MOCK_URL"

cat > "$TMP_DIR/key-req.json" <<JSON
{"label": "primary", "api_key": "$UPSTREAM_KEY", "weight": 1}
JSON
code=$(api_call POST "/api/providers/$PROVIDER_ID/keys" "$ADMIN_TOKEN" "$TMP_DIR/key-req.json" "$TMP_DIR/key.json" "$TMP_DIR/key.hdr")
[ "$code" = "201" ] || fail "3: POST /api/providers/:id/keys expected 201, got $code: $(cat "$TMP_DIR/key.json" 2>/dev/null)"
node -e 'const fs=require("fs");const raw=fs.readFileSync(process.argv[1],"utf8");const d=JSON.parse(raw);if(!d.id||!d.key_hint||d.sealed_key!==undefined||raw.includes(process.argv[2])||JSON.stringify(d).includes("api_key")){console.error("bad key response",raw);process.exit(1);}' "$TMP_DIR/key.json" "$UPSTREAM_KEY"

cat > "$TMP_DIR/model-chat-req.json" <<JSON
{"public_name": "public-chat", "provider_id": "$PROVIDER_ID", "upstream_name": "upstream-chat", "enabled": true, "source": "manual"}
JSON
code=$(api_call POST "/api/models" "$ADMIN_TOKEN" "$TMP_DIR/model-chat-req.json" "$TMP_DIR/model-chat.json" "$TMP_DIR/model-chat.hdr")
[ "$code" = "201" ] || fail "3: POST /api/models (public-chat) expected 201, got $code: $(cat "$TMP_DIR/model-chat.json" 2>/dev/null)"
CHAT_MODEL_ID=$(json_field "$TMP_DIR/model-chat.json" "d.id")

cat > "$TMP_DIR/model-other-req.json" <<JSON
{"public_name": "public-other", "provider_id": "$PROVIDER_ID", "upstream_name": "upstream-other", "enabled": true, "source": "manual"}
JSON
code=$(api_call POST "/api/models" "$ADMIN_TOKEN" "$TMP_DIR/model-other-req.json" "$TMP_DIR/model-other.json" "$TMP_DIR/model-other.hdr")
[ "$code" = "201" ] || fail "3: POST /api/models (public-other) expected 201, got $code: $(cat "$TMP_DIR/model-other.json" 2>/dev/null)"
OTHER_MODEL_ID=$(json_field "$TMP_DIR/model-other.json" "d.id")
[ "$OTHER_MODEL_ID" != "$CHAT_MODEL_ID" ] || fail "3: models returned duplicate ids"

cat > "$TMP_DIR/vkey-req.json" <<JSON
{"name": "e2e-client", "allowed_model_ids": ["$CHAT_MODEL_ID"]}
JSON
code=$(api_call POST "/api/virtual-keys" "$ADMIN_TOKEN" "$TMP_DIR/vkey-req.json" "$TMP_DIR/vkey.json" "$TMP_DIR/vkey.hdr")
[ "$code" = "201" ] || fail "3: POST /api/virtual-keys expected 201, got $code: $(cat "$TMP_DIR/vkey.json" 2>/dev/null)"
VKEY=$(json_field "$TMP_DIR/vkey.json" "d.key")
VKEY_ID=$(json_field "$TMP_DIR/vkey.json" "d.id")
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));if(!/^rk-[0-9a-f]{64}$/.test(d.key||"")){console.error("bad virtual key format");process.exit(1);}if(d.id!==process.argv[2]||!Array.isArray(d.allowed_model_ids)||d.allowed_model_ids.length!==1||d.allowed_model_ids[0]!==process.argv[3]||!Array.isArray(d.allowed_models)||d.allowed_models[0]!=="public-chat"){console.error("bad virtual key response",d);process.exit(1);}if(d.active_concurrency!==0){console.error("bad active_concurrency on create",d.active_concurrency);process.exit(1);}' "$TMP_DIR/vkey.json" "$VKEY_ID" "$CHAT_MODEL_ID"

cat > "$TMP_DIR/whitelist-req.json" <<JSON
{"model_ids": ["$CHAT_MODEL_ID"]}
JSON
code=$(api_call PUT "/api/virtual-keys/$VKEY_ID/models" "$ADMIN_TOKEN" "$TMP_DIR/whitelist-req.json" "$TMP_DIR/whitelist.json" "$TMP_DIR/whitelist.hdr")
[ "$code" = "200" ] || fail "3: PUT /api/virtual-keys/:id/models expected 200, got $code: $(cat "$TMP_DIR/whitelist.json" 2>/dev/null)"
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));if(!Array.isArray(d.allowed_models)||d.allowed_models.length!==1||d.allowed_models[0]!=="public-chat"){console.error("whitelist not applied",d);process.exit(1);}' "$TMP_DIR/whitelist.json"

# Rotate the virtual key: old key invalidated immediately, new key works.
VKEY_OLD="$VKEY"
code=$(api_call POST "/api/virtual-keys/$VKEY_ID/rotate" "$ADMIN_TOKEN" "" "$TMP_DIR/rotate.json" "$TMP_DIR/rotate.hdr")
[ "$code" = "200" ] || fail "3: POST /api/virtual-keys/:id/rotate expected 200, got $code: $(cat "$TMP_DIR/rotate.json" 2>/dev/null)"
ROTATED_VKEY=$(json_field "$TMP_DIR/rotate.json" "d.key")
node -e 'const fs=require("fs");const created=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const rotated=JSON.parse(fs.readFileSync(process.argv[2],"utf8"));if(!/^rk-[0-9a-f]{64}$/.test(rotated.key||"")){console.error("bad rotated virtual key format");process.exit(1);}if(rotated.key===process.argv[3]){console.error("rotated virtual key equals old key");process.exit(1);}if(rotated.id!==created.id||rotated.name!==created.name||rotated.key_prefix!==rotated.key.slice(0,11)||rotated.has_plaintext!==true||!Array.isArray(rotated.allowed_model_ids)||rotated.allowed_model_ids.length!==1||rotated.allowed_model_ids[0]!==process.argv[4]){console.error("bad rotated virtual key response",rotated);process.exit(1);}if(Object.prototype.hasOwnProperty.call(rotated,"key_hash")){console.error("key_hash leaked in rotate response");process.exit(1);}' "$TMP_DIR/vkey.json" "$TMP_DIR/rotate.json" "$VKEY_OLD" "$CHAT_MODEL_ID"
code=$(curl -sS -o "$TMP_DIR/old-v1-models.json" -w "%{http_code}" -H "Authorization: Bearer $VKEY_OLD" "$BASE_URL/v1/models" || true)
[ "$code" = "401" ] || fail "3: old virtual key /v1/models after rotate expected 401, got $code: $(cat "$TMP_DIR/old-v1-models.json" 2>/dev/null)"
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));if(!d.error||d.error.code!=="invalid_api_key"){console.error("bad old-key 401 body",d);process.exit(1);}' "$TMP_DIR/old-v1-models.json"
code=$(curl -sS -o "$TMP_DIR/new-v1-models.json" -w "%{http_code}" -H "Authorization: Bearer $ROTATED_VKEY" "$BASE_URL/v1/models" || true)
[ "$code" = "200" ] || fail "3: rotated virtual key /v1/models expected 200, got $code: $(cat "$TMP_DIR/new-v1-models.json" 2>/dev/null)"
VKEY="$ROTATED_VKEY"
pass 3 "created provider, upstream key, 2 models, virtual key, whitelist and rotated vkey"

# 4. non-stream chat 200 and body matches mock script action 0
write_chat_body "$TMP_DIR/chat4-req.json" "public-chat" false
code=$(curl -sS -D "$TMP_DIR/chat4.hdr" -o "$TMP_DIR/chat4.json" -w "%{http_code}" -X POST "$BASE_URL/v1/chat/completions" -H "Authorization: Bearer $VKEY" -H "Content-Type: application/json" --data-binary @"$TMP_DIR/chat4-req.json" || true)
[ "$code" = "200" ] || fail "4: non-stream chat expected 200, got $code: $(cat "$TMP_DIR/chat4.json" 2>/dev/null)"
node -e 'const fs=require("fs");const assert=require("node:assert");const actual=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const script=JSON.parse(fs.readFileSync(process.argv[2],"utf8"));try{assert.deepStrictEqual(actual,script.actions[0].body);}catch(e){console.error("non-stream body mismatch\nactual="+JSON.stringify(actual)+"\nexpected="+JSON.stringify(script.actions[0].body));process.exit(1);}' "$TMP_DIR/chat4.json" "$TMP_DIR/mock-script.json"
RID1=$(req_id_from_headers "$TMP_DIR/chat4.hdr")
[ -n "$RID1" ] || fail "4: missing X-Request-Id header"
wait_log "$RID1" "$TMP_DIR/log1.json" || exit 1
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));if(d.outcome!=="success"||d.http_status!==200||d.usage_source!=="upstream"||d.input_tokens!==13||d.output_tokens!==7||d.cache_read_tokens!==2||d.reasoning_tokens!==3||d.usage_estimated!==false){console.error("bad non-stream log",d);process.exit(1);}' "$TMP_DIR/log1.json"
pass 4 "non-stream chat -> 200 with body equal to mock script; log usage=upstream"

# 5. non-whitelisted model -> 403 model_not_allowed; mock queue untouched
write_chat_body "$TMP_DIR/chat5-req.json" "public-other" false
code=$(curl -sS -D "$TMP_DIR/chat5.hdr" -o "$TMP_DIR/chat5.json" -w "%{http_code}" -X POST "$BASE_URL/v1/chat/completions" -H "Authorization: Bearer $VKEY" -H "Content-Type: application/json" --data-binary @"$TMP_DIR/chat5-req.json" || true)
[ "$code" = "403" ] || fail "5: non-whitelisted model expected 403, got $code: $(cat "$TMP_DIR/chat5.json" 2>/dev/null)"
RID2=$(req_id_from_headers "$TMP_DIR/chat5.hdr")
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const e=d.error;if(!e||e.code!=="model_not_allowed"||e.type!=="invalid_request_error"||typeof e.request_id!=="string"||!e.request_id||e.request_id!==process.argv[2]){console.error("bad 403 envelope",d);process.exit(1);}' "$TMP_DIR/chat5.json" "$RID2"
wait_log "$RID2" "$TMP_DIR/log2.json" || exit 1
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));if(d.outcome!=="error"||d.error_code!=="model_not_allowed"||d.http_status!==403){console.error("bad 403 log",d);process.exit(1);}' "$TMP_DIR/log2.json"
pass 5 "non-whitelisted model -> 403 model_not_allowed (mock action queue untouched)"

# 6. streaming chat: byte-identical SSE, log usage=upstream
write_chat_body "$TMP_DIR/chat6-req.json" "public-chat" true
code=$(curl -sS -N -D "$TMP_DIR/chat6.hdr" -o "$TMP_DIR/chat6.sse" -w "%{http_code}" -X POST "$BASE_URL/v1/chat/completions" -H "Authorization: Bearer $VKEY" -H "Content-Type: application/json" --data-binary @"$TMP_DIR/chat6-req.json" || true)
[ "$code" = "200" ] || fail "6: streaming chat expected 200, got $code: $(head -c 400 "$TMP_DIR/chat6.sse" 2>/dev/null)"
if ! cmp -s "$TMP_DIR/chat6.sse" "$TMP_DIR/expected.sse"; then
  echo "e2e: stream bytes differ from mock SSE" >&2
  echo "--- expected ---" >&2
  cat "$TMP_DIR/expected.sse" >&2
  echo "--- actual ---" >&2
  cat "$TMP_DIR/chat6.sse" >&2
  fail "6: streaming response is not byte-identical to mock SSE (also proves step 5 did not consume a mock action)"
fi
tr -d '\r' < "$TMP_DIR/chat6.hdr" | grep -qi '^content-type: *text/event-stream' || fail "6: streaming response content-type is not text/event-stream"
RID3=$(req_id_from_headers "$TMP_DIR/chat6.hdr")
[ -n "$RID3" ] || fail "6: missing X-Request-Id header"
wait_log "$RID3" "$TMP_DIR/log3.json" || exit 1
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));if(d.stream!==true||d.outcome!=="success"||d.usage_source!=="upstream"||d.usage_estimated!==false||d.input_tokens!==21||d.output_tokens!==4||d.cache_read_tokens!==1||d.reasoning_tokens!==2){console.error("bad stream log",d);process.exit(1);}' "$TMP_DIR/log3.json"
pass 6 "streaming chat -> byte-identical SSE; log usage_source=upstream"

# 7. mock 500 -> 200: retry_count=1
write_chat_body "$TMP_DIR/chat7-req.json" "public-chat" false
code=$(curl -sS -D "$TMP_DIR/chat7.hdr" -o "$TMP_DIR/chat7.json" -w "%{http_code}" -X POST "$BASE_URL/v1/chat/completions" -H "Authorization: Bearer $VKEY" -H "Content-Type: application/json" --data-binary @"$TMP_DIR/chat7-req.json" || true)
[ "$code" = "200" ] || fail "7: retry chat expected 200, got $code: $(cat "$TMP_DIR/chat7.json" 2>/dev/null)"
node -e 'const fs=require("fs");const assert=require("node:assert");const actual=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const script=JSON.parse(fs.readFileSync(process.argv[2],"utf8"));try{assert.deepStrictEqual(actual,script.actions[3].body);}catch(e){console.error("retry body mismatch\nactual="+JSON.stringify(actual)+"\nexpected="+JSON.stringify(script.actions[3].body));process.exit(1);}' "$TMP_DIR/chat7.json" "$TMP_DIR/mock-script.json"
RID4=$(req_id_from_headers "$TMP_DIR/chat7.hdr")
wait_log "$RID4" "$TMP_DIR/log4.json" || exit 1
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const chain=d.retry_chain;if(d.retry_count!==1||d.retry_chain_count!==2||!Array.isArray(chain)||chain.length!==2||chain[0].attempt!==1||chain[0].status!==500||chain[1].attempt!==2||chain[1].status!==200||d.outcome!=="success"||d.usage_source!=="upstream"||d.input_tokens!==9||d.output_tokens!==5){console.error("bad retry log",d);process.exit(1);}' "$TMP_DIR/log4.json"
pass 7 "mock 500->200 retried: log retry_count=1, retry_chain=[500,200]"

# 8. mock 5xx retries exhausted -> 502 envelope
write_chat_body "$TMP_DIR/chat8-req.json" "public-chat" false
code=$(curl -sS -D "$TMP_DIR/chat8.hdr" -o "$TMP_DIR/chat8.json" -w "%{http_code}" -X POST "$BASE_URL/v1/chat/completions" -H "Authorization: Bearer $VKEY" -H "Content-Type: application/json" --data-binary @"$TMP_DIR/chat8-req.json" || true)
[ "$code" = "502" ] || fail "8: exhausted retries expected 502, got $code: $(cat "$TMP_DIR/chat8.json" 2>/dev/null)"
RID5=$(req_id_from_headers "$TMP_DIR/chat8.hdr")
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const e=d.error;if(!e||e.code!=="upstream_error"||e.type!=="server_error"||typeof e.message!=="string"||!e.message||typeof e.request_id!=="string"||!e.request_id||e.request_id!==process.argv[2]){console.error("bad 502 envelope",d);process.exit(1);}' "$TMP_DIR/chat8.json" "$RID5"
wait_log "$RID5" "$TMP_DIR/log5.json" || exit 1
node -e 'const fs=require("fs");const d=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));const chain=d.retry_chain;if(d.outcome!=="error"||d.error_code!=="upstream_error"||d.http_status!==502||d.retry_count!==2||d.retry_chain_count!==3||!Array.isArray(chain)||chain.length!==3||chain[0].status!==500||chain[1].status!==503||chain[2].status!==500){console.error("bad exhausted-retry log",d);process.exit(1);}' "$TMP_DIR/log5.json"
pass 8 "5xx retries exhausted -> 502 upstream_error envelope; log retry_count=2"

# 9. /api/stats/overview matches /api/logs
NOW_MS=$(node -e 'process.stdout.write(String(Date.now()))')
FROM_MS=$((NOW_MS - 3600000))
TO_MS=$((NOW_MS + 60000))
code=$(api_call GET "/api/logs?limit=200" "$ADMIN_TOKEN" "" "$TMP_DIR/all-logs.json" "$TMP_DIR/all-logs.hdr")
[ "$code" = "200" ] || fail "9: GET /api/logs expected 200, got $code: $(cat "$TMP_DIR/all-logs.json" 2>/dev/null)"
code=$(api_call GET "/api/stats/overview?bucket=1m&from=$FROM_MS&to=$TO_MS" "$ADMIN_TOKEN" "" "$TMP_DIR/overview.json" "$TMP_DIR/overview.hdr")
[ "$code" = "200" ] || fail "9: GET /api/stats/overview expected 200, got $code: $(cat "$TMP_DIR/overview.json" 2>/dev/null)"
node -e '
const fs = require("fs");
const assert = require("node:assert");
const logs = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
const overview = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const items = logs.items;
assert.ok(Array.isArray(items), "logs.items must be an array");
assert.strictEqual(items.length, 6, "expected 6 request log rows");
assert.ok(Array.isArray(overview) && overview.length >= 1, "overview must have at least one bucket");
const sum = (key) => overview.reduce((acc, point) => acc + Number(point[key] || 0), 0);
const sumLogs = (key) => items.reduce((acc, item) => acc + Number(item[key] || 0), 0);
assert.strictEqual(sum("request_count"), items.length, "request_count");
assert.strictEqual(sum("success_count"), items.filter((i) => i.outcome === "success").length, "success_count");
assert.strictEqual(sum("error_count"), items.filter((i) => i.outcome !== "success").length, "error_count");
for (const key of ["input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens", "reasoning_tokens"]) {
  assert.strictEqual(sum(key), sumLogs(key), key);
}
assert.strictEqual(sum("retry_total"), sumLogs("retry_count"), "retry_total");
assert.strictEqual(sum("estimated_count"), items.filter((i) => i.usage_estimated).length, "estimated_count");
assert.strictEqual(items.filter((i) => i.outcome === "success").length, 3, "expected 3 successes");
assert.strictEqual(items.filter((i) => i.outcome === "error").length, 3, "expected 3 errors");
' "$TMP_DIR/all-logs.json" "$TMP_DIR/overview.json"
pass 9 "/api/stats/overview totals match /api/logs (6 requests, 3 success, 3 error)"

# 10. no plaintext upstream key or virtual key in logs/providers responses
code=$(api_call GET "/api/providers" "$ADMIN_TOKEN" "" "$TMP_DIR/r-providers.json" "$TMP_DIR/r-providers.hdr")
[ "$code" = "200" ] || fail "10: GET /api/providers expected 200, got $code"
code=$(api_call GET "/api/providers/$PROVIDER_ID" "$ADMIN_TOKEN" "" "$TMP_DIR/r-provider.json" "$TMP_DIR/r-provider.hdr")
[ "$code" = "200" ] || fail "10: GET /api/providers/:id expected 200, got $code"
code=$(api_call GET "/api/models" "$ADMIN_TOKEN" "" "$TMP_DIR/r-models.json" "$TMP_DIR/r-models.hdr")
[ "$code" = "200" ] || fail "10: GET /api/models expected 200, got $code"
code=$(api_call GET "/api/virtual-keys" "$ADMIN_TOKEN" "" "$TMP_DIR/r-vkeys.json" "$TMP_DIR/r-vkeys.hdr")
[ "$code" = "200" ] || fail "10: GET /api/virtual-keys expected 200, got $code"
for f in "$TMP_DIR/r-providers.json" "$TMP_DIR/r-provider.json" "$TMP_DIR/r-models.json" "$TMP_DIR/r-vkeys.json" "$TMP_DIR/all-logs.json" "$TMP_DIR/log1.json" "$TMP_DIR/log2.json" "$TMP_DIR/log3.json" "$TMP_DIR/log4.json" "$TMP_DIR/log5.json"; do
  [ -f "$f" ] || fail "10: missing response file $f"
  if grep -Fq -- "$UPSTREAM_KEY" "$f"; then
    fail "10: plaintext upstream key leaked in $f"
  fi
  if grep -Fq -- "$VKEY" "$f"; then
    fail "10: plaintext virtual key leaked in $f"
  fi
  if grep -Fq '"sealed_key"' "$f"; then
    fail "10: sealed_key exposed in $f"
  fi
done
if grep -Fq -- "$UPSTREAM_KEY" "$RELAY_LOG"; then
  fail "10: plaintext upstream key leaked in relay stdout log"
fi
if grep -Fq -- "$VKEY" "$RELAY_LOG"; then
  fail "10: plaintext virtual key leaked in relay stdout log"
fi
pass 10 "no plaintext upstream key or virtual key in providers/logs/vkeys responses"

# 11. SIGINT -> exit 0, restart preserves data
if stop_relay; then
  code=0
else
  code=$?
fi
[ "$code" = "0" ] || fail "11: relay exit code after SIGINT expected 0, got $code"
old_code=$(curl -sS -o /dev/null --max-time 2 -w "%{http_code}" "$BASE_URL/api/health" 2>/dev/null || true)
if [ -n "$old_code" ] && [ "$old_code" != "000" ]; then
  fail "11: relay still answered after shutdown (status $old_code)"
fi
start_relay "$DATA_DIR" "$TMP_DIR/relay2.log" "$TMP_DIR/relay2.pid" "$TMP_DIR/relay2.stop"
TOKEN2=$(tr -d '\r\n' < "$DATA_DIR/admin-token.txt")
[ "$TOKEN2" = "$ADMIN_TOKEN" ] || fail "11: admin token changed across restart"
code=$(api_call GET "/api/providers" "$ADMIN_TOKEN" "" "$TMP_DIR/r2-providers.json" "$TMP_DIR/r2-providers.hdr")
[ "$code" = "200" ] || fail "11: GET /api/providers after restart expected 200, got $code: $(cat "$TMP_DIR/r2-providers.json" 2>/dev/null)"
code=$(api_call GET "/api/models" "$ADMIN_TOKEN" "" "$TMP_DIR/r2-models.json" "$TMP_DIR/r2-models.hdr")
[ "$code" = "200" ] || fail "11: GET /api/models after restart expected 200, got $code"
code=$(api_call GET "/api/virtual-keys" "$ADMIN_TOKEN" "" "$TMP_DIR/r2-vkeys.json" "$TMP_DIR/r2-vkeys.hdr")
[ "$code" = "200" ] || fail "11: GET /api/virtual-keys after restart expected 200, got $code"
code=$(api_call GET "/api/logs?limit=200" "$ADMIN_TOKEN" "" "$TMP_DIR/r2-logs.json" "$TMP_DIR/r2-logs.hdr")
[ "$code" = "200" ] || fail "11: GET /api/logs after restart expected 200, got $code"
code=$(curl -sS -o "$TMP_DIR/r2-v1-models.json" -w "%{http_code}" -H "Authorization: Bearer $VKEY" "$BASE_URL/v1/models" || true)
[ "$code" = "200" ] || fail "11: GET /v1/models after restart expected 200, got $code"
code=$(api_call GET "/api/virtual-keys/$VKEY_ID/key" "$ADMIN_TOKEN" "" "$TMP_DIR/r2-vkey-reveal.json" "$TMP_DIR/r2-vkey-reveal.hdr")
[ "$code" = "200" ] || fail "11: GET /api/virtual-keys/:id/key after restart expected 200, got $code"
node -e '
const fs = require("fs");
const assert = require("node:assert");
const providers = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
const models = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const vkeys = JSON.parse(fs.readFileSync(process.argv[3], "utf8"));
const logs = JSON.parse(fs.readFileSync(process.argv[4], "utf8"));
const v1models = JSON.parse(fs.readFileSync(process.argv[5], "utf8"));
const reveal = JSON.parse(fs.readFileSync(process.argv[6], "utf8"));
assert.strictEqual(providers.length, 1, "providers preserved");
assert.strictEqual(providers[0].id, process.argv[7], "provider id preserved");
assert.strictEqual(providers[0].keys.length, 1, "provider key preserved");
assert.strictEqual(providers[0].keys[0].key_hint, "sk-***3456", "provider key hint preserved");
assert.strictEqual(models.length, 2, "models preserved");
assert.strictEqual(vkeys.length, 1, "virtual keys preserved");
assert.strictEqual(vkeys[0].id, process.argv[8], "virtual key id preserved");
assert.strictEqual(vkeys[0].has_plaintext, true, "has_plaintext preserved");
assert.strictEqual(vkeys[0].active_concurrency, 0, "active_concurrency resets on restart");
assert.ok(typeof vkeys[0].last_used_at === "number" && vkeys[0].last_used_at > 0, "last_used_at updated");
assert.deepStrictEqual(vkeys[0].allowed_models, ["public-chat"], "whitelist preserved");
assert.strictEqual(logs.items.length, 6, "request logs preserved");
assert.strictEqual(v1models.object, "list", "v1 models list");
assert.deepStrictEqual(v1models.data.map((m) => m.id), ["e2e-mock/public-chat"], "v1 models qualified id after restart");
assert.strictEqual(v1models.data[0].owned_by, "e2e-mock", "v1 models owned_by after restart");
assert.strictEqual(v1models.data[0].provider, "e2e-mock", "v1 models provider after restart");
assert.strictEqual(v1models.data[0].public_name, "public-chat", "v1 models public_name after restart");
assert.strictEqual(reveal.key, process.argv[9], "revealed virtual key survives restart");
' "$TMP_DIR/r2-providers.json" "$TMP_DIR/r2-models.json" "$TMP_DIR/r2-vkeys.json" "$TMP_DIR/r2-logs.json" "$TMP_DIR/r2-v1-models.json" "$TMP_DIR/r2-vkey-reveal.json" "$PROVIDER_ID" "$VKEY_ID" "$VKEY"
if stop_relay; then
  code=0
else
  code=$?
fi
[ "$code" = "0" ] || fail "11: relay second SIGINT exit code expected 0, got $code"
pass 11 "SIGINT exit 0; restart preserved provider/key/models/vkey/whitelist/logs"

echo "All 11 e2e acceptance assertions passed."
