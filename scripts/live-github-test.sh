#!/usr/bin/env bash
# Run a live end-to-end GitHub and Discord smoke test for nixpkgs-notifier.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

DEFAULT_HOST="127.0.0.1"
DEFAULT_PORT="18787"
HOST="${DEFAULT_HOST}"
PORT="${DEFAULT_PORT}"
LISTEN_ADDR=""
API_URL=""
VISIBILITY_FLAG="--private"
REPO_NAME=""
BIN_OVERRIDE=""
WEBHOOK_URL_ARG=""
WEBHOOK_FILE_ARG=""
REPO_CLEANUP_MODE="prompt"
PAUSE_BEFORE_EXIT=0

WORK_DIR=""
DAEMON_LOG=""
DAEMON_PID=""
CLEANED_UP=0
REPO_CREATED=0
REPO_DELETED=0
TEST_COMPLETED=0
FULL_REPO=""
JSON_TOOL=""

usage() {
  cat <<'EOF'
Usage: ./scripts/live-github-test.sh [OPTIONS]

Run a live end-to-end GitHub and Discord smoke test for nixpkgs-notifier.

The script executes five steps:
  1. Create and seed a temporary GitHub test repository.
  2. Start a local nixpkgs-notifier daemon against that test repository.
  3. Create two pull requests and one issue, then add them with the CLI.
  4. Merge, promote branches, and close items to trigger Discord alerts.
  5. Verify that all three items complete and all eight alerts deliver.

Options:
  --webhook-url <URL>    Use this Discord webhook URL.
  --webhook-file <PATH>  Read the Discord webhook URL from this file.
  --repo-name <NAME>     Set the test repository name under your GitHub user.
                         Default: nixpkgs-notifier-test-<YYYYMMDD-HHMMSS>
  --public               Create a public test repository.
                         Default: create a private test repository.
  --host <HOST>          Set the local daemon bind host or IP. Default: 127.0.0.1.
  --port <PORT>          Set the local daemon TCP port. Default: 18787.
  --bin <PATH>           Use this nixpkgs-notifier binary.
                         Default: ./result/bin/nixpkgs-notifier (runs nix build
                         automatically when missing).
  --keep-repo            Keep the GitHub test repository when the test ends.
  --delete-repo          Delete the GitHub test repository when the test ends.
  --pause                Wait for Enter before shutdown so you can inspect the
                         web dashboard in a browser.
  -h, --help             Show this help text and exit.

Environment:
  DISCORD_WEBHOOK_URL    Discord webhook URL when --webhook-url and
                         --webhook-file are unset. When no webhook input is
                         set, the script prompts you interactively.
EOF
}

log_step() {
  printf '\n==> %s\n' "$1"
}

log_info() {
  printf '  - %s\n' "$1"
}

log_warn() {
  printf 'Warning: %s\n' "$1" >&2
}

die() {
  printf 'Error: %s\n' "$1" >&2
  exit 1
}

trim_whitespace() {
  local val="$1"
  val="${val#"${val%%[![:space:]]*}"}"
  val="${val%"${val##*[![:space:]]}"}"
  printf '%s' "$val"
}

toml_escape() {
  local val="$1"
  val="${val//\\/\\\\}"
  val="${val//\"/\\\"}"
  printf '%s' "$val"
}

resolve_existing_path() {
  local target="$1"
  local dir base
  dir="$(cd "$(dirname "$target")" && pwd)"
  base="$(basename "$target")"
  printf '%s/%s' "$dir" "$base"
}

stop_daemon() {
  if [[ -n "${DAEMON_PID}" ]] && kill -0 "${DAEMON_PID}" 2>/dev/null; then
    kill "${DAEMON_PID}" 2>/dev/null || true
    local i
    for ((i = 0; i < 15; i++)); do
      if ! kill -0 "${DAEMON_PID}" 2>/dev/null; then
        break
      fi
      sleep 0.2
    done
    if kill -0 "${DAEMON_PID}" 2>/dev/null; then
      kill -9 "${DAEMON_PID}" 2>/dev/null || true
    fi
    wait "${DAEMON_PID}" 2>/dev/null || true
  fi
  DAEMON_PID=""
}

cleanup() {
  local exit_code=$?
  if [[ "${CLEANED_UP}" -eq 1 ]]; then
    return
  fi
  CLEANED_UP=1

  stop_daemon

  if [[ "${exit_code}" -ne 0 && -n "${DAEMON_LOG}" && -s "${DAEMON_LOG}" ]]; then
    printf '\nLast 40 lines from daemon log (%s):\n' "${DAEMON_LOG}" >&2
    tail -n 40 "${DAEMON_LOG}" >&2 || true
  fi

  if [[ -n "${WORK_DIR}" && -d "${WORK_DIR}" ]]; then
    rm -rf "${WORK_DIR}" 2>/dev/null || true
  fi

  if [[ "${REPO_CREATED}" -eq 1 && "${REPO_DELETED}" -eq 0 && "${TEST_COMPLETED}" -eq 0 ]]; then
    printf '\nNote: Temporary GitHub test repository %s still exists.\n' "${FULL_REPO}" >&2
    printf 'To delete it manually, run:\n  gh repo delete "%s" --yes\n' "${FULL_REPO}" >&2
  fi
}

trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      -h|--help)
        usage
        exit 0
        ;;
      --webhook-url)
        [[ $# -ge 2 ]] || die "Option --webhook-url requires a URL argument."
        WEBHOOK_URL_ARG="$2"
        shift 2
        ;;
      --webhook-url=*)
        WEBHOOK_URL_ARG="${1#*=}"
        shift
        ;;
      --webhook-file)
        [[ $# -ge 2 ]] || die "Option --webhook-file requires a file path."
        WEBHOOK_FILE_ARG="$2"
        shift 2
        ;;
      --webhook-file=*)
        WEBHOOK_FILE_ARG="${1#*=}"
        shift
        ;;
      --repo-name)
        [[ $# -ge 2 ]] || die "Option --repo-name requires a repository name."
        REPO_NAME="$2"
        shift 2
        ;;
      --repo-name=*)
        REPO_NAME="${1#*=}"
        shift
        ;;
      --public)
        VISIBILITY_FLAG="--public"
        shift
        ;;
      --host)
        [[ $# -ge 2 ]] || die "Option --host requires a host or IP address."
        HOST="$2"
        shift 2
        ;;
      --host=*)
        HOST="${1#*=}"
        shift
        ;;
      --port)
        [[ $# -ge 2 ]] || die "Option --port requires a TCP port number."
        PORT="$2"
        shift 2
        ;;
      --port=*)
        PORT="${1#*=}"
        shift
        ;;
      --bin)
        [[ $# -ge 2 ]] || die "Option --bin requires an executable path."
        BIN_OVERRIDE="$2"
        shift 2
        ;;
      --bin=*)
        BIN_OVERRIDE="${1#*=}"
        shift
        ;;
      --keep-repo)
        if [[ "${REPO_CLEANUP_MODE}" == "delete" ]]; then
          die "Do not pass both --keep-repo and --delete-repo."
        fi
        REPO_CLEANUP_MODE="keep"
        shift
        ;;
      --delete-repo)
        if [[ "${REPO_CLEANUP_MODE}" == "keep" ]]; then
          die "Do not pass both --keep-repo and --delete-repo."
        fi
        REPO_CLEANUP_MODE="delete"
        shift
        ;;
      --pause)
        PAUSE_BEFORE_EXIT=1
        shift
        ;;
      *)
        die "Unknown option '$1'. Run '$0 --help' for usage."
        ;;
    esac
  done

  if [[ -n "${WEBHOOK_URL_ARG}" && -n "${WEBHOOK_FILE_ARG}" ]]; then
    die "Pass either --webhook-url or --webhook-file, not both."
  fi

  if [[ ! "${PORT}" =~ ^[0-9]+$ ]] || (( PORT < 1 || PORT > 65535 )); then
    die "Port '${PORT}' is invalid. Specify an integer from 1 to 65535."
  fi

  HOST="$(trim_whitespace "${HOST}")"
  [[ -n "${HOST}" ]] || die "Host must not be empty."
  if [[ "${HOST}" =~ [[:space:]/] ]]; then
    die "Host '${HOST}' contains unsupported characters. Pass a hostname or IP without a scheme or path."
  fi

  local bind_host="${HOST}"
  if [[ "${bind_host}" == \[*\] ]]; then
    :
  elif [[ "${bind_host}" == *:*:* ]]; then
    bind_host="[${bind_host}]"
  elif [[ "${bind_host}" == *:* ]]; then
    die "Pass only the host or IP to --host, and set the port with --port."
  fi

  local client_host="${bind_host}"
  case "${bind_host}" in
    0.0.0.0)
      client_host="127.0.0.1"
      ;;
    "[::]")
      client_host="[::1]"
      ;;
  esac

  LISTEN_ADDR="${bind_host}:${PORT}"
  API_URL="http://${client_host}:${PORT}"

  if [[ -z "${REPO_NAME}" ]]; then
    REPO_NAME="nixpkgs-notifier-test-$(date +%Y%m%d-%H%M%S)"
  fi
  if [[ "${REPO_NAME}" == */* ]]; then
    die "Pass only the repository name to --repo-name without an owner prefix."
  fi
  if [[ ! "${REPO_NAME}" =~ ^[A-Za-z0-9._-]+$ ]]; then
    die "Repository name '${REPO_NAME}' contains unsupported characters."
  fi
}

check_prerequisites() {
  log_step "Checking prerequisites"

  local cmd
  for cmd in gh git curl; do
    command -v "${cmd}" >/dev/null 2>&1 || die "Required command '${cmd}' is not in PATH."
  done

  if command -v jq >/dev/null 2>&1; then
    JSON_TOOL="jq"
  elif command -v python3 >/dev/null 2>&1; then
    JSON_TOOL="python3"
  else
    die "Install 'jq' (or 'python3' as fallback) to parse daemon JSON responses."
  fi
  log_info "JSON parser: ${JSON_TOOL}"

  if ! gh auth status >/dev/null 2>&1; then
    die "GitHub CLI is not authenticated. Run 'gh auth login' first."
  fi

  GH_USER="$(gh api user --jq .login)"
  GH_USER="$(trim_whitespace "${GH_USER}")"
  [[ -n "${GH_USER}" ]] || die "Failed to read GitHub username from 'gh api user'."
  FULL_REPO="${GH_USER}/${REPO_NAME}"
  log_info "Authenticated GitHub user: ${GH_USER}"
  log_info "Target test repository: ${FULL_REPO} (${VISIBILITY_FLAG#--})"

  if curl -sf --max-time 1 "${API_URL}/api/v1/health" >/dev/null 2>&1; then
    die "A service already responds at ${API_URL}. Choose another address with --host or --port."
  fi
}

resolve_binary() {
  if [[ -n "${BIN_OVERRIDE}" ]]; then
    [[ -f "${BIN_OVERRIDE}" ]] || die "Binary '${BIN_OVERRIDE}' does not exist."
    [[ -x "${BIN_OVERRIDE}" ]] || die "Binary '${BIN_OVERRIDE}' is not executable."
    BIN="$(resolve_existing_path "${BIN_OVERRIDE}")"
    log_info "Using provided binary: ${BIN}"
    return
  fi

  local default_bin="${PROJECT_ROOT}/result/bin/nixpkgs-notifier"
  if [[ -x "${default_bin}" ]]; then
    BIN="${default_bin}"
    log_info "Using existing build: ${BIN}"
    return
  fi

  command -v nix >/dev/null 2>&1 || die "Binary '${default_bin}' is missing and 'nix' is not in PATH."
  log_info "Building nixpkgs-notifier with 'nix build'..."
  (cd "${PROJECT_ROOT}" && nix build)
  [[ -x "${default_bin}" ]] || die "Build finished, but '${default_bin}' is missing or not executable."
  BIN="${default_bin}"
  log_info "Built binary: ${BIN}"
}

resolve_webhook_url() {
  local raw_webhook=""

  if [[ -n "${WEBHOOK_URL_ARG}" ]]; then
    raw_webhook="${WEBHOOK_URL_ARG}"
  elif [[ -n "${WEBHOOK_FILE_ARG}" ]]; then
    [[ -f "${WEBHOOK_FILE_ARG}" ]] || die "Webhook file '${WEBHOOK_FILE_ARG}' does not exist."
    [[ -r "${WEBHOOK_FILE_ARG}" ]] || die "Webhook file '${WEBHOOK_FILE_ARG}' is not readable."
    raw_webhook="$(<"${WEBHOOK_FILE_ARG}")"
  elif [[ -n "${DISCORD_WEBHOOK_URL:-}" ]]; then
    raw_webhook="${DISCORD_WEBHOOK_URL}"
  elif [[ -n "${NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL:-}" ]]; then
    raw_webhook="${NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL}"
  else
    if [[ ! -t 0 ]]; then
      die "No Discord webhook URL provided. Set --webhook-url, --webhook-file, or DISCORD_WEBHOOK_URL."
    fi
    read -r -s -p "Enter Discord webhook URL: " raw_webhook
    printf '\n' >&2
  fi

  WEBHOOK_URL="$(trim_whitespace "${raw_webhook}")"
  [[ -n "${WEBHOOK_URL}" ]] || die "Discord webhook URL must not be empty."
  if [[ "${WEBHOOK_URL}" != https://* && "${WEBHOOK_URL}" != http://* ]]; then
    die "Discord webhook URL must start with https:// or http://."
  fi
}

json_event_delivery_status() {
  local events_json="$1"
  local item_num="$2"
  local milestone="$3"

  if [[ "${JSON_TOOL}" == "jq" ]]; then
    jq -r --argjson num "${item_num}" --arg ms "${milestone}" \
      '[.[] | select(.item_number == $num and .milestone == $ms) | .delivery_status][0] // empty' \
      <<<"${events_json}"
  else
    python3 -c '
import json, sys
num = int(sys.argv[1])
ms = sys.argv[2]
events = json.load(sys.stdin)
for ev in events:
    if ev.get("item_number") == num and ev.get("milestone") == ms:
        print(ev.get("delivery_status", ""))
        break
' "${item_num}" "${milestone}" <<<"${events_json}"
  fi
}

json_verify_final_state() {
  local items_json="$1"
  local events_json="$2"
  local pr_a="$3"
  local pr_b="$4"
  local issue_c="$5"

  if [[ "${JSON_TOOL}" == "jq" ]]; then
    jq -e \
      --argjson pr_a "${pr_a}" \
      --argjson pr_b "${pr_b}" \
      --argjson issue_c "${issue_c}" \
      '
      (length == 3)
      and ([.[] | select(.number == $pr_a and .tracking_status == "completed")] | length == 1)
      and ([.[] | select(.number == $pr_b and .tracking_status == "completed")] | length == 1)
      and ([.[] | select(.number == $issue_c and .tracking_status == "completed")] | length == 1)
      ' <<<"${items_json}" >/dev/null || die "Final item check failed: not all 3 watched items are marked completed."

    jq -e \
      --argjson pr_a "${pr_a}" \
      --argjson pr_b "${pr_b}" \
      --argjson issue_c "${issue_c}" \
      '
      ([.[] | select(.delivery_status == "delivered")] | length == 8)
      and ([.[] | select(.item_number == $pr_a and .milestone == "item_added" and .delivery_status == "delivered")] | length == 1)
      and ([.[] | select(.item_number == $pr_b and .milestone == "item_added" and .delivery_status == "delivered")] | length == 1)
      and ([.[] | select(.item_number == $issue_c and .milestone == "item_added" and .delivery_status == "delivered")] | length == 1)
      and ([.[] | select(.item_number == $pr_a and .milestone == "pr_merged" and .delivery_status == "delivered")] | length == 1)
      and ([.[] | select(.item_number == $pr_a and .milestone == "branch:nixpkgs-unstable" and .delivery_status == "delivered")] | length == 1)
      and ([.[] | select(.item_number == $pr_a and .milestone == "branch:nixos-unstable" and .delivery_status == "delivered")] | length == 1)
      and ([.[] | select(.item_number == $pr_b and .milestone == "pr_closed" and .delivery_status == "delivered")] | length == 1)
      and ([.[] | select(.item_number == $issue_c and .milestone == "issue_closed" and .delivery_status == "delivered")] | length == 1)
      ' <<<"${events_json}" >/dev/null || die "Final event check failed: expected 8 delivered Discord notifications."
  else
    python3 -c '
import json, sys
items = json.loads(sys.argv[1])
events = json.loads(sys.argv[2])
pr_a, pr_b, issue_c = int(sys.argv[3]), int(sys.argv[4]), int(sys.argv[5])

completed = {it.get("number") for it in items if it.get("tracking_status") == "completed"}
if len(items) != 3 or completed != {pr_a, pr_b, issue_c}:
    sys.exit(1)

delivered = [
    (ev.get("item_number"), ev.get("milestone"))
    for ev in events
    if ev.get("delivery_status") == "delivered"
]
expected = {
    (pr_a, "item_added"),
    (pr_b, "item_added"),
    (issue_c, "item_added"),
    (pr_a, "pr_merged"),
    (pr_a, "branch:nixpkgs-unstable"),
    (pr_a, "branch:nixos-unstable"),
    (pr_b, "pr_closed"),
    (issue_c, "issue_closed"),
}
if len(delivered) != 8 or set(delivered) != expected:
    sys.exit(2)
' "${items_json}" "${events_json}" "${pr_a}" "${pr_b}" "${issue_c}" \
      || die "Final state verification failed: expected 3 completed items and 8 delivered notifications."
  fi
}

poll_until_delivered() {
  local item_num="$1"
  local milestone="$2"
  local label="$3"

  local attempt status events_json
  for ((attempt = 1; attempt <= 6; attempt++)); do
    sleep 2
    "${BIN}" --api-url "${API_URL}" poll
    events_json="$(curl -sf "${API_URL}/api/v1/events?limit=20")"
    status="$(json_event_delivery_status "${events_json}" "${item_num}" "${milestone}")"
    if [[ "${status}" == "delivered" ]]; then
      log_info "Verified ${label}: milestone '${milestone}' for #${item_num} is delivered."
      return 0
    fi
    log_info "Waiting for GitHub state or webhook delivery (${attempt}/6, current status: ${status:-unrecorded})..."
  done

  die "Timed out waiting for milestone '${milestone}' on #${item_num} to reach 'delivered'."
}

delete_remote_repo() {
  local delete_args=("${FULL_REPO}" "--yes")
  if [[ "${VISIBILITY_FLAG}" == "--private" ]] \
    && gh repo delete --help 2>&1 | grep -q -- '--accept-cascading-deletion-of-private-forks'; then
    delete_args+=("--accept-cascading-deletion-of-private-forks")
  fi

  local delete_output=""
  if delete_output="$(gh repo delete "${delete_args[@]}" 2>&1)"; then
    REPO_DELETED=1
    log_info "Deleted GitHub test repository ${FULL_REPO}."
  else
    log_warn "Could not delete ${FULL_REPO} automatically."
    if [[ -n "${delete_output}" ]]; then
      printf '  gh output: %s\n' "${delete_output}" >&2
    fi
    printf 'To grant delete_repo scope and remove the test repository, run:\n' >&2
    printf '  gh auth refresh -h github.com -s delete_repo && gh repo delete "%s" --yes\n' "${FULL_REPO}" >&2
  fi
}

handle_repo_retention() {
  case "${REPO_CLEANUP_MODE}" in
    delete)
      log_step "Deleting temporary GitHub test repository"
      delete_remote_repo
      ;;
    keep)
      log_step "Keeping temporary GitHub test repository"
      log_info "Repository URL: https://github.com/${FULL_REPO}"
      log_info "Delete later with: gh repo delete \"${FULL_REPO}\" --yes"
      ;;
    prompt)
      log_step "Repository cleanup"
      if [[ -t 0 ]]; then
        local answer=""
        read -r -p "Delete temporary GitHub test repository ${FULL_REPO}? [y/N]: " answer
        if [[ "${answer}" =~ ^[Yy]([Ee][Ss])?$ ]]; then
          delete_remote_repo
        else
          log_info "Kept repository: https://github.com/${FULL_REPO}"
          log_info "Delete later with: gh repo delete \"${FULL_REPO}\" --yes"
        fi
      else
        log_info "Standard input is not a terminal. Kept https://github.com/${FULL_REPO}."
        log_info "Delete later with: gh repo delete \"${FULL_REPO}\" --yes"
      fi
      ;;
  esac
}

main() {
  parse_args "$@"
  check_prerequisites
  resolve_binary
  resolve_webhook_url

  # Clear ambient service environment variables so the test config.toml stays authoritative.
  unset \
    NIXPKGS_NOTIFIER_CONFIG \
    NIXPKGS_NOTIFIER_API_URL \
    NIXPKGS_NOTIFIER_API_KEY \
    NIXPKGS_NOTIFIER_API_KEY_FILE \
    NIXPKGS_NOTIFIER_LISTEN \
    NIXPKGS_NOTIFIER_DB_PATH \
    NIXPKGS_NOTIFIER_POLL_INTERVAL_SECS \
    NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL \
    NIXPKGS_NOTIFIER_DISCORD_WEBHOOK_URL_FILE \
    NIXPKGS_NOTIFIER_GITHUB_TOKEN \
    NIXPKGS_NOTIFIER_GITHUB_TOKEN_FILE \
    NIXPKGS_NOTIFIER_DEFAULT_REPO \
    NIXPKGS_NOTIFIER_BRANCHES \
    NIXPKGS_NOTIFIER_BASE_BRANCHES \
    NIXPKGS_NOTIFIER_EVENTS \
    NIXPKGS_NOTIFIER_NOTIFY_ON_ADD \
    NIXPKGS_NOTIFIER_WATCH

  umask 077
  WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/nixpkgs-notifier-live-test.XXXXXX")"
  REPO_DIR="${WORK_DIR}/repo"
  CONFIG_FILE="${WORK_DIR}/config.toml"
  DB_FILE="${WORK_DIR}/state.db"
  DAEMON_LOG="${WORK_DIR}/daemon.log"

  # ---------------------------------------------------------------------------
  # Step 1: Create and seed the temporary GitHub test repository
  # ---------------------------------------------------------------------------
  log_step "Step 1/5: Creating and seeding GitHub test repository ${FULL_REPO}"
  mkdir -p "${REPO_DIR}/pkgs"
  git -C "${REPO_DIR}" init -q
  git -C "${REPO_DIR}" symbolic-ref HEAD refs/heads/master
  git -C "${REPO_DIR}" config commit.gpgsign false
  git -C "${REPO_DIR}" config tag.gpgsign false

  if ! git -C "${REPO_DIR}" config user.name >/dev/null 2>&1; then
    git -C "${REPO_DIR}" config user.name "${GH_USER}"
  fi
  if ! git -C "${REPO_DIR}" config user.email >/dev/null 2>&1; then
    git -C "${REPO_DIR}" config user.email "${GH_USER}@users.noreply.github.com"
  fi

  local gh_bin
  gh_bin="$(command -v gh)"
  git -C "${REPO_DIR}" config credential.https://github.com.helper ""
  git -C "${REPO_DIR}" config --add credential.https://github.com.helper "!\"${gh_bin}\" auth git-credential"

  cat >"${REPO_DIR}/README.md" <<EOF
# ${REPO_NAME}

Temporary live smoke-test repository for \`nixpkgs-notifier\`.
EOF
  printf 'seed = true\n' >"${REPO_DIR}/pkgs/seed.toml"

  git -C "${REPO_DIR}" add README.md pkgs/seed.toml
  git -C "${REPO_DIR}" commit -q -m "Initial seed commit on master"
  git -C "${REPO_DIR}" branch nixpkgs-unstable master
  git -C "${REPO_DIR}" branch nixos-unstable master

  gh repo create "${FULL_REPO}" "${VISIBILITY_FLAG}" \
    --description "Temporary live smoke-test repository for nixpkgs-notifier"
  REPO_CREATED=1

  git -C "${REPO_DIR}" remote add origin "https://github.com/${FULL_REPO}.git"
  log_info "Pushing master, nixpkgs-unstable, and nixos-unstable branches..."
  GIT_TERMINAL_PROMPT=0 git -C "${REPO_DIR}" push -q -u origin master
  GIT_TERMINAL_PROMPT=0 git -C "${REPO_DIR}" push -q -u origin nixpkgs-unstable nixos-unstable
  log_info "Repository ready: https://github.com/${FULL_REPO}"

  # ---------------------------------------------------------------------------
  # Step 2: Start the local nixpkgs-notifier daemon
  # ---------------------------------------------------------------------------
  log_step "Step 2/5: Starting nixpkgs-notifier daemon on ${LISTEN_ADDR}"
  local gh_token
  gh_token="$(gh auth token)"
  gh_token="$(trim_whitespace "${gh_token}")"
  [[ -n "${gh_token}" ]] || die "Failed to obtain a GitHub token from 'gh auth token'."

  install -m 0600 /dev/null "${CONFIG_FILE}"
  cat >"${CONFIG_FILE}" <<EOF
listen = "$(toml_escape "${LISTEN_ADDR}")"
db_path = "$(toml_escape "${DB_FILE}")"
poll_interval_secs = 300
discord_webhook_url = "$(toml_escape "${WEBHOOK_URL}")"
github_token = "$(toml_escape "${gh_token}")"
default_repo = "$(toml_escape "${FULL_REPO}")"
branches = ["nixpkgs-unstable", "nixos-unstable"]
base_branches = ["master"]
events = ["pr_merged", "pr_branch", "pr_closed", "issue_closed"]
EOF
  unset WEBHOOK_URL gh_token

  "${BIN}" --config "${CONFIG_FILE}" serve >"${DAEMON_LOG}" 2>&1 &
  DAEMON_PID=$!

  local ready=0
  local check_idx
  for ((check_idx = 0; check_idx < 50; check_idx++)); do
    if ! kill -0 "${DAEMON_PID}" 2>/dev/null; then
      die "Daemon exited early during startup. Check the log output below."
    fi
    if curl -sf "${API_URL}/api/v1/health" >/dev/null 2>&1; then
      ready=1
      break
    fi
    sleep 0.2
  done
  [[ "${ready}" -eq 1 ]] || die "Daemon did not respond at ${API_URL}/api/v1/health within 10 seconds."

  log_info "Daemon PID ${DAEMON_PID} is healthy (listening on ${LISTEN_ADDR})."
  log_info "Web dashboard URL: ${API_URL}/"

  # ---------------------------------------------------------------------------
  # Step 3: Create two pull requests and one issue, then register via CLI
  # ---------------------------------------------------------------------------
  log_step "Step 3/5: Creating GitHub items and registering them via CLI"

  # PR A: full merge and branch promotion pipeline (registered by bare number).
  git -C "${REPO_DIR}" checkout -q -b feat/pkg-alpha master
  printf 'pname = "pkg-alpha"\nversion = "1.0.0"\n' >"${REPO_DIR}/pkgs/pkg-alpha.toml"
  git -C "${REPO_DIR}" add pkgs/pkg-alpha.toml
  git -C "${REPO_DIR}" commit -q -m "pkg-alpha: init at 1.0.0"
  GIT_TERMINAL_PROMPT=0 git -C "${REPO_DIR}" push -q -u origin feat/pkg-alpha

  local pr_a_url pr_a_num
  pr_a_url="$(gh pr create -R "${FULL_REPO}" \
    --base master \
    --head feat/pkg-alpha \
    --title "pkg-alpha: init at 1.0.0" \
    --body "Live smoke test PR A: tracks merge into master and promotion to nixpkgs-unstable and nixos-unstable.")"
  pr_a_url="$(printf '%s\n' "${pr_a_url}" | tail -n 1 | tr -d '\r')"
  pr_a_num="${pr_a_url##*/}"
  [[ "${pr_a_num}" =~ ^[0-9]+$ ]] || die "Could not parse PR A number from '${pr_a_url}'."
  log_info "Created PR A (#${pr_a_num}): ${pr_a_url}"
  log_info "Registering PR A by bare number (${pr_a_num})..."
  "${BIN}" --api-url "${API_URL}" add "${pr_a_num}"

  # PR B: closed without merge (registered by owner/repo#number shorthand).
  git -C "${REPO_DIR}" checkout -q -b feat/pkg-beta master
  printf 'pname = "pkg-beta"\nversion = "0.1.0-draft"\n' >"${REPO_DIR}/pkgs/pkg-beta.toml"
  git -C "${REPO_DIR}" add pkgs/pkg-beta.toml
  git -C "${REPO_DIR}" commit -q -m "pkg-beta: experimental draft"
  GIT_TERMINAL_PROMPT=0 git -C "${REPO_DIR}" push -q -u origin feat/pkg-beta
  git -C "${REPO_DIR}" checkout -q master

  local pr_b_url pr_b_num
  pr_b_url="$(gh pr create -R "${FULL_REPO}" \
    --base master \
    --head feat/pkg-beta \
    --title "pkg-beta: experimental draft" \
    --body "Live smoke test PR B: closes without merge to test pr_closed alerts.")"
  pr_b_url="$(printf '%s\n' "${pr_b_url}" | tail -n 1 | tr -d '\r')"
  pr_b_num="${pr_b_url##*/}"
  [[ "${pr_b_num}" =~ ^[0-9]+$ ]] || die "Could not parse PR B number from '${pr_b_url}'."
  log_info "Created PR B (#${pr_b_num}): ${pr_b_url}"
  log_info "Registering PR B by repo shorthand (${FULL_REPO}#${pr_b_num})..."
  "${BIN}" --api-url "${API_URL}" add "${FULL_REPO}#${pr_b_num}"

  # Issue C: issue close lifecycle (registered by full GitHub URL).
  local issue_c_url issue_c_num
  issue_c_url="$(gh issue create -R "${FULL_REPO}" \
    --title "pkg-alpha: build failure on aarch64-linux" \
    --body "Live smoke test Issue C: closes to test issue_closed alerts.")"
  issue_c_url="$(printf '%s\n' "${issue_c_url}" | tail -n 1 | tr -d '\r')"
  issue_c_num="${issue_c_url##*/}"
  [[ "${issue_c_num}" =~ ^[0-9]+$ ]] || die "Could not parse Issue C number from '${issue_c_url}'."
  log_info "Created Issue C (#${issue_c_num}): ${issue_c_url}"
  log_info "Registering Issue C by full URL (${issue_c_url})..."
  "${BIN}" --api-url "${API_URL}" add "${issue_c_url}"

  log_info "Listing active watched items:"
  "${BIN}" --api-url "${API_URL}" list --status active

  # ---------------------------------------------------------------------------
  # Step 4: Trigger lifecycle and branch milestones + Discord notifications
  # ---------------------------------------------------------------------------
  log_step "Step 4/5: Triggering milestones and live Discord notifications"

  # 4.1 Merge PR A into master -> pr_merged
  log_info "1/5 Merging PR A (#${pr_a_num}) into master..."
  local merge_ok=0
  local merge_try
  for ((merge_try = 1; merge_try <= 5; merge_try++)); do
    if gh pr merge "${pr_a_num}" -R "${FULL_REPO}" --merge; then
      merge_ok=1
      break
    fi
    sleep 2
  done
  [[ "${merge_ok}" -eq 1 ]] || die "Failed to merge PR A (#${pr_a_num})."
  poll_until_delivered "${pr_a_num}" "pr_merged" "Discord Notification 1/5"

  # 4.2 Promote master into nixpkgs-unstable -> branch:nixpkgs-unstable
  log_info "2/5 Promoting master into nixpkgs-unstable..."
  GIT_TERMINAL_PROMPT=0 git -C "${REPO_DIR}" fetch -q origin master
  GIT_TERMINAL_PROMPT=0 git -C "${REPO_DIR}" push -q origin origin/master:refs/heads/nixpkgs-unstable
  poll_until_delivered "${pr_a_num}" "branch:nixpkgs-unstable" "Discord Notification 2/5"

  # 4.3 Promote master into nixos-unstable -> branch:nixos-unstable (completes PR A)
  log_info "3/5 Promoting master into nixos-unstable..."
  GIT_TERMINAL_PROMPT=0 git -C "${REPO_DIR}" push -q origin origin/master:refs/heads/nixos-unstable
  poll_until_delivered "${pr_a_num}" "branch:nixos-unstable" "Discord Notification 3/5"

  # 4.4 Close PR B without merging -> pr_closed (completes PR B)
  log_info "4/5 Closing PR B (#${pr_b_num}) without merge..."
  gh pr close "${pr_b_num}" -R "${FULL_REPO}"
  poll_until_delivered "${pr_b_num}" "pr_closed" "Discord Notification 4/5"

  # 4.5 Close Issue C -> issue_closed (completes Issue C)
  log_info "5/5 Closing Issue C (#${issue_c_num})..."
  gh issue close "${issue_c_num}" -R "${FULL_REPO}"
  poll_until_delivered "${issue_c_num}" "issue_closed" "Discord Notification 5/5"

  # ---------------------------------------------------------------------------
  # Step 5: Verify final CLI output and API delivery state
  # ---------------------------------------------------------------------------
  log_step "Step 5/5: Verifying final watched items and notification event log"

  printf '\n--- Watched items (--status all) ---\n'
  "${BIN}" --api-url "${API_URL}" list --status all

  printf '\n--- Milestone events (--limit 20) ---\n'
  "${BIN}" --api-url "${API_URL}" events --limit 20

  local final_items_json final_events_json
  final_items_json="$(curl -sf "${API_URL}/api/v1/items?status=all")"
  final_events_json="$(curl -sf "${API_URL}/api/v1/events?limit=20")"
  json_verify_final_state \
    "${final_items_json}" \
    "${final_events_json}" \
    "${pr_a_num}" \
    "${pr_b_num}" \
    "${issue_c_num}"

  TEST_COMPLETED=1
  printf '\nSUCCESS: All 3 items reached completed status and all 8 Discord notifications delivered.\n'
  printf 'Check your Discord channel for the 8 embeds from %s.\n' "${FULL_REPO}"

  if [[ "${PAUSE_BEFORE_EXIT}" -eq 1 ]]; then
    printf '\nWeb dashboard is live at %s/ (listening on %s)\n' "${API_URL}" "${LISTEN_ADDR}"
    if [[ -t 0 ]]; then
      read -r -p "Press Enter to stop the daemon and continue cleanup..." _
    else
      log_warn "Option --pause ignored because standard input is not a terminal."
    fi
  fi

  stop_daemon
  handle_repo_retention
}

main "$@"
