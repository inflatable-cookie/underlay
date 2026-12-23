#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
read_local_path() (
  if [[ -f "$REPO_ROOT/.agents.local.env" ]]; then
    # shellcheck source=/dev/null
    source "$REPO_ROOT/.agents.local.env"
    printf '%s' "${!1-}"
  fi
)

UNDERLAY_REFERENCE_DIR="${UNDERLAY_REFERENCE_DIR:-$(read_local_path UNDERLAY_REFERENCE_DIR)}"
: "${UNDERLAY_REFERENCE_DIR:?Set UNDERLAY_REFERENCE_DIR to the consumer root}"
SECOND_APP_DIR="${SECOND_APP_DIR:-$(read_local_path SECOND_APP_DIR)}"
: "${SECOND_APP_DIR:?Set SECOND_APP_DIR to the second consumer root}"

REFERENCE_API_ORIGIN="${REFERENCE_API_ORIGIN:-https://api.acme.test}"
REFERENCE_ADMIN_ORIGIN="${REFERENCE_ADMIN_ORIGIN:-https://admin.acme.test}"
REFERENCE_FRONT_ORIGIN="${REFERENCE_FRONT_ORIGIN:-https://acme.test}"
SECOND_APP_ENV_CONSUMER="${SECOND_APP_ENV_CONSUMER:-api}"
SECOND_APP_API_ORIGIN="${SECOND_APP_API_ORIGIN:-https://api.other.test}"
SECOND_APP_ADMIN_ORIGIN="${SECOND_APP_ADMIN_ORIGIN:-https://admin.other.test}"
SECOND_APP_FRONT_ORIGIN="${SECOND_APP_FRONT_ORIGIN:-https://other.test}"
SKIP_GOOGLE_OAUTH_CHECKS="${SKIP_GOOGLE_OAUTH_CHECKS:-0}"
PASS=0
FAIL=0

ok() { PASS=$((PASS + 1)); printf '[PASS] %s\n' "$1"; }
warn() { FAIL=$((FAIL + 1)); printf '[BLOCKED] %s\n' "$1"; }

check_posture() {
  local root="$1" label="$2" consumer="$3" authority="$1/node_modules/.bin/underlay-env-authority" probe
  if bun "$REPO_ROOT/scripts/auth-readiness-config.mjs" "$root"; then
    ok "$label typed config"
  else
    warn "$label typed config"
  fi
  if [[ ! -f "$root/config/env.toml" && -f "$root/config/required-secrets.txt" ]]; then
    printf '[INFO] %s uses legacy secret authority; live process key presence is not checked\n' "$label"
  elif [[ ! -f "$root/config/env.toml" ]]; then
    warn "$label config/env.toml missing; cannot check process keys"
  elif [[ ! -x "$authority" ]]; then
    warn "$label env-authority executable missing; install consumer dependencies"
  # A static-only checker can silently accept --live. Prove this consumer's
  # live check rejects absent JWT keys before trusting a successful result.
  elif probe="$(env -i PATH="$PATH" ENVIRONMENT=effigy "$authority" --live --consumer "$consumer" "$root" 2>&1)" || { [[ "$probe" != *AUTH_JWT_PRIVATE_KEY* || "$probe" != *AUTH_JWT_PUBLIC_KEY* ]]; }; then
    warn "$label env-authority cannot verify missing JWT keys for $consumer"
  elif "$authority" --live --consumer "$consumer" "$root"; then
    ok "$label required process environment keys"
  else
    warn "$label required process environment keys"
  fi
}

http_check() {
  local label="$1" url="$2" expected="$3" code
  code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 3 "$url" || true)"
  if [[ "$code" =~ $expected ]]; then
    ok "$label reachable ($code)"
  else
    warn "$label unreachable or unexpected (status=$code)"
  fi
}

printf 'Auth Live E2E Readiness\n\n'
printf 'Checks process environment, not the running services’ environment. Conditional OAuth credentials and actual browser round trips require separate verification.\n\n'
printf '## Underlay Reference: acme-api, admin, front\n'
check_posture "$UNDERLAY_REFERENCE_DIR" 'Underlay Reference' api
http_check 'Acme API login' "$REFERENCE_API_ORIGIN/v1/auth/login" '^(400|401|403|405|415|422)$'
http_check 'Acme API passkey login' "$REFERENCE_API_ORIGIN/v1/auth/passkeys/login/start" '^(400|401|403|405|415|422)$'
http_check 'Acme admin login' "$REFERENCE_ADMIN_ORIGIN/login" '^(200|30[12378])$'
http_check 'Acme front login' "$REFERENCE_FRONT_ORIGIN/login" '^(200|30[12378])$'

printf '\n## Second app: API, admin, front\n'
check_posture "$SECOND_APP_DIR" 'Second app' "$SECOND_APP_ENV_CONSUMER"
http_check 'Second app API login' "$SECOND_APP_API_ORIGIN/v1/auth/login" '^(400|401|403|405|415|422)$'
http_check 'Second app API passkey login' "$SECOND_APP_API_ORIGIN/v1/auth/passkeys/login/start" '^(400|401|403|405|415|422)$'
if [[ "$SKIP_GOOGLE_OAUTH_CHECKS" != 1 ]]; then
  http_check 'Second app API Google OAuth start' "$SECOND_APP_API_ORIGIN/v1/auth/oauth/google/start" '^(200|30[12378]|400|401|403|405|422)$'
fi
http_check 'Second app admin login' "$SECOND_APP_ADMIN_ORIGIN/login" '^(200|30[12378])$'
http_check 'Second app front login' "$SECOND_APP_FRONT_ORIGIN/login" '^(200|30[12378])$'
printf '\nSummary: %s pass, %s blocked\n' "$PASS" "$FAIL"
[[ "$FAIL" -eq 0 ]] || exit 2
