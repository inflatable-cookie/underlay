#!/usr/bin/env bash
set -euo pipefail

# Read unset paths from the ignored machine-local configuration.
REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
read_local_path() (
  if [[ -f "$REPO_ROOT/.agents.local.env" ]]; then
    # shellcheck source=/dev/null
    source "$REPO_ROOT/.agents.local.env"
    printf '%s' "${!1-}"
  fi
)

SONGSPROUT_BLOOM_DIR="${SONGSPROUT_BLOOM_DIR:-$(read_local_path SONGSPROUT_BLOOM_DIR)}"
: "${SONGSPROUT_BLOOM_DIR:?Set SONGSPROUT_BLOOM_DIR to the relevant checkout path}"
ACOWTANCY_DAIRY_DIR="${ACOWTANCY_DAIRY_DIR:-$(read_local_path ACOWTANCY_DAIRY_DIR)}"
: "${ACOWTANCY_DAIRY_DIR:?Set ACOWTANCY_DAIRY_DIR to the relevant checkout path}"

printf 'Auth WebAuthn Regression\n'
printf 'Date: %s\n\n' "$(date -u +"%Y-%m-%dT%H:%M:%SZ")"

printf '## Songsprout Bloom (server auth actions)\n'
(
  cd "$SONGSPROUT_BLOOM_DIR"
  bun x vitest run \
    src/lib/server-tests/auth-login-page.server.test.ts \
    src/lib/server-tests/security-page.server.test.ts
)

printf '\n## Acowtancy Dairy (browser-path auth route)\n'
(
  cd "$ACOWTANCY_DAIRY_DIR"
  bun x vitest run tests/auth-login-page.test.ts
)

printf '\nAuth WebAuthn Regression complete.\n'
