#!/usr/bin/env bash
#
# Underlay consumer security conformance checks.
#
# Statically verifies that a consumer repo follows the canonical Underlay
# security shapes (docs/knowledge/architecture/070-consumer-drift-prevention.md).
# Run from anywhere:
#
#   bunx underlay-consumer-security .
#   ../underlay/scripts/check-consumer-conformance.sh .  # checkout compatibility
#
# Exit code 0 = executed checks pass, 1 = at least one check fails,
# 2 = no checks ran (coverage was not assessed).
# Skip individual checks with CONFORMANCE_SKIP="check1,check2".

set -uo pipefail

if ! command -v rg >/dev/null 2>&1; then
  echo "error: ripgrep (rg) is required on PATH to run underlay-consumer-security." >&2
  exit 2
fi

if ! command -v bun >/dev/null 2>&1; then
  echo "error: bun is required on PATH to run underlay-consumer-security." >&2
  exit 2
fi

SOURCE="${BASH_SOURCE[0]}"
while [[ -h "$SOURCE" ]]; do
  SOURCE_DIR="$(cd -- "$(dirname -- "$SOURCE")" && pwd)"
  SOURCE="$(readlink "$SOURCE")"
  [[ "$SOURCE" == /* ]] || SOURCE="$SOURCE_DIR/$SOURCE"
done
SCRIPT_DIR="$(cd -- "$(dirname -- "$SOURCE")" && pwd)"
ANALYZER="$SCRIPT_DIR/../src/tools/consumer-security-analysis.ts"

ROOT="${1:-.}"
ROOT="$(cd -- "$ROOT" && pwd)"
cd -- "$ROOT"
SCAN_ROOT="."
FAILURES=()
PASSES=()
ALLOWANCES=()
ALLOWANCE_COUNT=0
CHECKS_EXECUTED=0
CHECKS_SKIPPED=0
PASS_COUNT=0
FAILURE_COUNT=0

SKIP=",${CONFORMANCE_SKIP:-},"

skip() {
  if [[ "$SKIP" == *",$1,"* ]]; then
    CHECKS_SKIPPED=$((CHECKS_SKIPPED + 1))
    return 0
  fi
  CHECKS_EXECUTED=$((CHECKS_EXECUTED + 1))
  return 1
}

pass() {
  PASSES+=("$1")
  PASS_COUNT=$((PASS_COUNT + 1))
}

fail() {
  FAILURES+=("$1: $2")
  FAILURE_COUNT=$((FAILURE_COUNT + 1))
}

# The legacy checks keep their existing waiver shapes and scopes: the broad
# marker text is the same literal `conformance: allow` search as before
# (case-sensitive, single space), `per-row-reorder` waives the whole file and
# `build-env-read` waives only the matching line. Only the row-enrichment-loop
# marker is treated specially: it owns its own phrase and its reason, so the
# analyzer's named marker (case-insensitive rule name, exact rule boundary)
# cannot waive another check even when it is differently cased or its reason
# quotes the broad phrase. A literal broad marker before the scoped one still
# waives, and a rule-name prefix such as `row-enrichment-loops` keeps the old
# broad meaning.
RULE_SCOPED_WAIVER_AWK='
BEGIN {
  broad_pattern = "conformance: allow"
  scoped_pattern = \
    "[Cc][Oo][Nn][Ff][Oo][Rr][Mm][Aa][Nn][Cc][Ee]:[[:space:]]*[Aa][Ll][Ll][Oo][Ww][[:space:]]+" \
    "[Rr][Oo][Ww]-[Ee][Nn][Rr][Ii][Cc][Hh][Mm][Ee][Nn][Tt]-[Ll][Oo][Oo][Pp]"
}
function line_waives(line,   broad_start, scoped_end, next_char) {
  if (!index(line, broad_pattern)) return 0
  broad_start = index(line, broad_pattern)
  if (!match(line, scoped_pattern)) return 1
  scoped_end = RSTART + RLENGTH
  next_char = substr(line, scoped_end, 1)
  if (next_char != "" && next_char ~ /[[:alnum:]_-]/) return 1
  return broad_start < RSTART
}
'

keep_unwaived_lines() {
  awk "$RULE_SCOPED_WAIVER_AWK"'
    { if (!line_waives($0)) print $0 }
  '
}

file_has_broad_allowance() {
  awk "$RULE_SCOPED_WAIVER_AWK"'
    { if (line_waives($0)) found = 1 }
    END { exit found ? 0 : 1 }
  ' "$1"
}

# --------------------------------------------------------------------------
# check-env-fail-closed: environment variables must not default to local/dev
# --------------------------------------------------------------------------
if ! skip "env-fail-closed"; then
  hits=$(rg -U --type rust \
    'env::var\([^)]*\)[^;]{0,300}unwrap_or(_else)?\([^)]*"(local|dev|development)"' \
    "$SCAN_ROOT" -g '!target' -g '!*.md' 2>/dev/null \
    | rg -v "test|example|//" || true)
  if [[ -z "$hits" ]]; then
    pass "env-fail-closed"
  else
    fail "env-fail-closed" "environment defaults to local/dev (fail open):\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# check-db-errors: describe_db_error only inside the canonical helper
# --------------------------------------------------------------------------
if ! skip "db-errors"; then
  hits=$(rg -l "describe_db_error" "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null \
    | rg -v "db_errors\.rs|/underlay/" | while read -r f; do rg -L "fn db_op_message|fn internal_db_error" "$f" >/dev/null 2>&1 || echo "$f"; done || true)
  if [[ -z "$hits" ]]; then
    pass "db-errors"
  else
    fail "db-errors" "describe_db_error used outside the canonical helper:\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# check-openapi-gated: each Swagger/OpenAPI mount must have a local dev gate
# --------------------------------------------------------------------------
if ! skip "openapi-gated"; then
  status=0
  hits=$(bun "$ANALYZER" openapi-gated "$ROOT" 2>&1) || status=$?
  if [[ $status -eq 0 ]]; then
    pass "openapi-gated"
  elif [[ $status -eq 1 ]]; then
    fail "openapi-gated" "OpenAPI mount without a development-only gate:\n$hits"
  else
    fail "openapi-gated" "OpenAPI analysis could not run (status $status):\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# check-seeds-gated: dev seeds require env AND local-database-host gates
# --------------------------------------------------------------------------
if ! skip "seeds-gated"; then
  seeds_failed=0
  while IFS= read -r -d '' file; do
    if rg -q "run_dev_seeds|run_bootstrap_seed" "$file"; then
      if ! rg -q "is_local_database_url" "$file"; then
        fail "seeds-gated" "seed runner without local-database-host guard: $file"
        seeds_failed=1
      fi
    fi
  done < <(rg -l "run_dev_seeds|run_bootstrap_seed" "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null \
    | rg -v "/underlay/|test|/db/src/lib.rs|/bin/|/crates/migration/" | tr '\n' '\0')
  if [[ "$seeds_failed" -eq 0 ]]; then
    pass "seeds-gated"
  fi
fi

# --------------------------------------------------------------------------
# check-html-sanitized: {@html} requires a sanitizer in the same file
# --------------------------------------------------------------------------
if ! skip "html-sanitized"; then
  bad=""
  while IFS= read -r -d '' file; do
    if ! rg -q "sanitizeHtml|sanitizeSvgHtml|sanitizeEmbedHtml|DOMPurify|renderSafeMarkdownPreview|renderMarkdown\(" "$file"; then
      bad="$bad$file\n"
    fi
  done < <(rg -l "\{@html" "$SCAN_ROOT" -g '*.svelte' -g '!node_modules' 2>/dev/null | tr '\n' '\0')
  if [[ -z "$bad" ]]; then
    pass "html-sanitized"
  else
    fail "html-sanitized" "{@html} without a sanitizer in the same file:\n$bad"
  fi
fi

# --------------------------------------------------------------------------
# check-no-svg-blacklist: no regex-blacklist SVG "validation"
# --------------------------------------------------------------------------
if ! skip "svg-blacklist"; then
  hits=$(rg "validateQrSvg|dangerous = /<script|dangerous = /\\\\bon" "$SCAN_ROOT" --type-add 'appsource:*.{ts,tsx,js,jsx,mts,cts,mjs,cjs,svelte}' --type appsource -g '**/{src,apps,packages}/**' -g '!node_modules' -g '!target' -g '!**/scripts/**' -g '!**/test/**' -g '!**/tests/**' -g '!**/*.test.*' -g '!**/*.spec.*' 2>/dev/null || true)
  if [[ -z "$hits" ]]; then
    pass "svg-blacklist"
  else
    fail "svg-blacklist" "regex-blacklist SVG validation found (use sanitizeSvgHtml):\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# check-csp-served: CSP must exist at the real serving layer
# --------------------------------------------------------------------------
if ! skip "csp-served"; then
  status=0
  analysis=$(bun "$ANALYZER" csp-served "$ROOT" 2>&1) || status=$?
  if [[ $status -gt 1 ]]; then
    fail "csp-served" "CSP analysis could not run (status $status):\n$analysis"
  elif [[ -z "$analysis" ]]; then
    pass "csp-served (no web apps)"
  else
    while IFS= read -r line; do
      case "$line" in
        pass\ *) pass "csp-served ${line#pass }" ;;
        fail\ *) fail "csp-served" "${line#fail }: no CSP source found (looked for serving headers, app/index HTML meta, Tauri app.security.csp, SvelteKit config, and imported workspace dependency helpers)" ;;
      esac
    done <<<"$analysis"
  fi
fi

# --------------------------------------------------------------------------
# check-no-tracked-secrets: .env and local.toml must not be tracked
# --------------------------------------------------------------------------
if ! skip "tracked-secrets"; then
  bad=""
  if git -C "$ROOT" rev-parse --is-inside-work-tree &>/dev/null; then
    tracked=$(git -C "$ROOT" ls-files | rg '(^|/)\.env($|\.)|(^|/)config/local\.toml$' | rg -v '\.example$' || true)
    if [[ -n "$tracked" ]]; then
      bad="$tracked"
    fi
  fi
  if [[ -z "$bad" ]]; then
    pass "tracked-secrets"
  else
    fail "tracked-secrets" "secret-bearing files tracked in git:\n$bad"
  fi
fi

# --------------------------------------------------------------------------
# check-totp-cipher: TOTP secrets must go through SecretCipher
# --------------------------------------------------------------------------
if ! skip "totp-cipher"; then
  totp_files=$(rg -l "secret_base32" "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null \
    | rg -v "/underlay/" || true)
  if [[ -z "$totp_files" ]]; then
    pass "totp-cipher (no TOTP)"
  else
    if rg -l "SecretCipher|totp_cipher" "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null | rg -q "."; then
      pass "totp-cipher"
    else
      fail "totp-cipher" "TOTP secrets present but no SecretCipher usage:\n$totp_files"
    fi
  fi
fi

# --------------------------------------------------------------------------
# check-canonical-sessions: session rotation via underlay_auth::session only
# --------------------------------------------------------------------------
if ! skip "canonical-sessions"; then
  hits=$(rg -l "fn rotate_session_if_current|\.rotate_session_if_current\(" "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null \
    | rg -v "session_repo\.rs|/underlay/" || true)
  if [[ -z "$hits" ]]; then
    pass "canonical-sessions"
  else
    fail "canonical-sessions" "local session rotation logic outside the session_repo adapter:\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# check-role-hierarchy: admin user mutations require the hierarchy guard
# --------------------------------------------------------------------------
if ! skip "role-hierarchy"; then
  mutation_files=$(rg -l "pub async fn (update_user|create_user|suspend_user|update_user_role)" "$SCAN_ROOT" \
    --type rust -g '!target' 2>/dev/null | rg "routes/" | rg -v "/underlay/" || true)
  if [[ -z "$mutation_files" ]]; then
    pass "role-hierarchy (no admin user mutations)"
  else
    if rg -l "RoleHierarchy|can_manage_user|guard_can_manage|can_assign_role" "$SCAN_ROOT" \
      --type rust -g '!target' 2>/dev/null | rg -q "."; then
      pass "role-hierarchy"
    else
      fail "role-hierarchy" "admin user mutations without hierarchy guard:\n$mutation_files"
    fi
  fi
fi

# --------------------------------------------------------------------------
# check-refresh-recheck: refresh must re-check account status
# (implied by canonical-sessions when using the shared session service)
# --------------------------------------------------------------------------
if ! skip "refresh-recheck"; then
  if rg -lU 'underlay_auth\s*::\s*(\{[^;]*\b)?session\b' "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null \
       | rg -qv '/underlay/'; then
    pass "refresh-recheck"
  else
    refresh_files=$(rg -l "verify_refresh_token" "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null \
      | rg -v "/underlay/" || true)
    if [[ -z "$refresh_files" ]]; then
      pass "refresh-recheck (no refresh path)"
    else
      fail "refresh-recheck" "refresh token handling without underlay_auth::session::SessionService:\n$refresh_files"
    fi
  fi
fi

# --------------------------------------------------------------------------
# check-no-per-row-reorder: no per-row write loops in reorder paths
# --------------------------------------------------------------------------
if ! skip "per-row-reorder"; then
  hits=$(rg -lU "for [^\n]*enumerate\(\)[^\n]*\n(\s|\S){0,400}?\.execute\(" "$SCAN_ROOT" \
    --type rust -g '!target' 2>/dev/null \
    | while read -r f; do
        rg -q "pool\.begin\(\)" "$f" 2>/dev/null || echo "$f"
      done \
    | while read -r f; do
        file_has_broad_allowance "$f" 2>/dev/null || echo "$f"
      done | rg -v "/underlay/|/tests/" || true)
  if [[ -z "$hits" ]]; then
    pass "per-row-reorder"
  else
    fail "per-row-reorder" "iterative writes inside a loop without a transaction (use reorder_scoped or a transaction):\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# check-no-row-enrichment-loop: no per-item fetch loops (N+1)
# Each detected loop is reported at its own file and line. A deliberate
# sequential loop can carry a rule-scoped, reasoned
# `// conformance: allow row-enrichment-loop: <reason>` line comment directly
# above it. One marker covers one loop; an empty reason or a marker whose next
# line is not a detected loop is itself a conformance failure.
# --------------------------------------------------------------------------
if ! skip "row-enrichment-loop"; then
  status=0
  analysis=$(bun "$ANALYZER" row-enrichment-loop "$ROOT" 2>&1) || status=$?
  allowed=$(printf '%s\n' "$analysis" | rg '^allowance ' | sed 's/^allowance //' || true)
  findings=$(printf '%s\n' "$analysis" | rg -v '^allowance ' | rg -v '^$' || true)
  if [[ $status -eq 0 ]]; then
    pass "row-enrichment-loop"
  elif [[ $status -eq 1 ]]; then
    fail "row-enrichment-loop" "await inside a row loop — possible N+1 (batch with ANY(\$1) or ?include=):\n$findings"
  else
    fail "row-enrichment-loop" "row-enrichment-loop analysis could not run (status $status):\n$analysis"
  fi
  if [[ -n "$allowed" ]]; then
    while IFS= read -r allowance; do
      ALLOWANCES+=("$allowance")
      ALLOWANCE_COUNT=$((ALLOWANCE_COUNT + 1))
    done <<<"$allowed"
  fi
fi

# --------------------------------------------------------------------------
# check-bounded-queries: list/search reads must have a query-scoped bound
# (or an adjacent, reasoned conformance allowance for a deliberate whole-set
# read such as a migration)
# --------------------------------------------------------------------------
if ! skip "bounded-queries"; then
  status=0
  hits=$(bun "$ANALYZER" bounded-queries "$ROOT" 2>&1) || status=$?
  if [[ $status -eq 0 ]]; then
    pass "bounded-queries"
  elif [[ $status -eq 1 ]]; then
    fail "bounded-queries" "list/search query is not bounded:\n$hits"
  else
    fail "bounded-queries" "bounded-query analysis could not run (status $status):\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# check-no-detail-fanout: no Promise.all per-item fetch fan-outs in detail pages
# --------------------------------------------------------------------------
if ! skip "detail-fanout"; then
  hits=$(rg -l "Promise\.all\([^)]*map\(async" "$SCAN_ROOT" -g '*.svelte' -g '*.ts' -g '!node_modules' 2>/dev/null || true)
  if [[ -z "$hits" ]]; then
    pass "detail-fanout"
  else
    fail "detail-fanout" "Promise.all with per-item async fetches (use ?include= or a batch endpoint):\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# check-cors-canonical: CORS built via underlay admin_cors_layer or
# CorsConfig::admin_from_section, no clones
# --------------------------------------------------------------------------
if ! skip "cors-canonical"; then
  clones=$(rg -n "fn (underlay_env|build_cors_layer|cors_config_from_app)" "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null \
    | rg -v "/underlay/" || true)
  missing=$(rg -l "admin_cors_layer|admin_from_section" "$SCAN_ROOT" --type rust -g '!target' 2>/dev/null | head -1)
  if [[ -z "$clones" && -n "$missing" ]]; then
    pass "cors-canonical"
  elif [[ -n "$clones" ]]; then
    fail "cors-canonical" "app-local CORS/env clone functions (use underlay admin_cors_layer or CorsConfig::admin_from_section):\n$clones"
  else
    fail "cors-canonical" "no admin_cors_layer or CorsConfig::admin_from_section usage found — CORS must be built via the underlay helpers"
  fi
fi

# --------------------------------------------------------------------------
# check-build-env-read: frontend build config must not read ENVIRONMENT
# (the bundle env schema applies to builds too — a build that bakes the dev
# identifier would ship it to prod; public config comes from the config stack)
# --------------------------------------------------------------------------
if ! skip "build-env-read"; then
  # A line whose first non-space characters are `//` counts as a comment
  # only when it starts in plain code. Matching the file text directly
  # keeps the `path:line:` prefix that `rg -n` adds from hiding that
  # leading marker, and tracking `/* */` block, string, and template state
  # across lines keeps a `//`-led line inside a block comment, a template
  # literal, or a backslash-continued string (where `//` is not a comment)
  # from passing. Every other ENVIRONMENT line counts too, including code
  # with a trailing `//` comment and a line with `//` inside a string: for
  # a security check a false alarm is better than a missed read.
  #
  # Regex literals are modelled with a previous-token heuristic: a `/`
  # after an operator, opening bracket, comma, colon, semicolon, or a
  # keyword such as `return` or `typeof` opens a regex, scanned to its
  # closing `/` outside any `[...]` character class. The previous token
  # is carried across lines. Some slashes are ambiguous and fail closed
  # for the rest of the file instead of guessing: a `/` after `}` or
  # `)`, after `of`, `await`, or `yield` (also valid identifiers), after
  # a keyword-named property such as `cfg.in`, after a postfix `++` or
  # `--`, or a regex that never closes on its line.
  raw_hits=""
  while IFS= read -r -d '' file; do
    file_hits=$(awk -v file="$file" '
      BEGIN {
        sq = sprintf("%c", 39)
        bt = sprintf("%c", 96)
        cr = sprintf("%c", 13)
        sp = 0
        prev_sig = ""
        prev2_sig = ""
        prev_word = ""
        prev_word_after_dot = 0
        word_buf = ""
        word_after_dot = 0
        uncertain = 0
      }
      function push_mode(mode, brace_depth) {
        sp++
        stack[sp] = mode
        depth[sp] = brace_depth
      }
      function pop_mode() {
        sp--
      }
      function top_mode() {
        return sp > 0 ? stack[sp] : "normal"
      }
      function set_prev(c) {
        prev2_sig = prev_sig
        prev_sig = c
      }
      function start_is_special(    i, top) {
        if (sp == 0) return 0
        top = stack[sp]
        if (top == "block" || top == "sq" || top == "dq" || top == "interp" || top == "regex") return 1
        for (i = 1; i <= sp; i++) {
          if (stack[i] == "template") return 1
        }
        return 0
      }
      function regex_can_open(prev) {
        return prev == "" || prev == "(" || prev == "," || prev == "=" || \
          prev == "[" || prev == "{" || prev == ":" || prev == ";" || \
          prev == "!" || prev == "&" || prev == "|" || prev == "?" || \
          prev == "+" || prev == "-" || prev == "*" || prev == "%" || \
          prev == "^" || prev == "~" || prev == "<" || prev == ">" || \
          prev == "/" || prev == "."
      }
      function is_word_char(c) {
        return c ~ /^[A-Za-z0-9_$]$/
      }
      function is_regex_keyword(w) {
        return w == "return" || w == "typeof" || w == "instanceof" || \
          w == "in" || w == "void" || w == "delete" || \
          w == "throw" || w == "case" || w == "do" || w == "else" || \
          w == "new"
      }
      function is_ambiguous_word(w) {
        return w == "of" || w == "await" || w == "yield"
      }
      function scan_line(line,    i, len, c, nc, top) {
        len = length(line)
        i = 1
        while (i <= len) {
          c = substr(line, i, 1)
          nc = (i < len) ? substr(line, i + 1, 1) : ""
          top = top_mode()
          if (top == "normal" || top == "interp") {
            if (is_word_char(c)) {
              if (word_buf == "") word_after_dot = (prev_sig == ".")
              word_buf = word_buf c
            } else if (word_buf != "") {
              prev_word = word_buf
              prev_word_after_dot = word_after_dot
              word_buf = ""
            }
          }
          if (top == "block") {
            if (c == "*" && nc == "/") {
              pop_mode()
              i += 2
            } else {
              i++
            }
          } else if (top == "template") {
            if (c == "\\") {
              i += 2
            } else if (c == bt) {
              pop_mode()
              set_prev(bt)
              prev_word = ""
              prev_word_after_dot = 0
              word_buf = ""
              i++
            } else if (c == "$" && nc == "{") {
              push_mode("interp", 1)
              set_prev("{")
              i += 2
            } else {
              i++
            }
          } else if (top == "regex") {
            if (c == "\\") {
              i += 2
            } else if (c == "[") {
              in_class[sp] = 1
              i++
            } else if (c == "]" && in_class[sp]) {
              in_class[sp] = 0
              i++
            } else if (c == "/" && !in_class[sp]) {
              pop_mode()
              set_prev(")")
              prev_word = ""
              prev_word_after_dot = 0
              word_buf = ""
              i++
              while (i <= len && substr(line, i, 1) ~ /[A-Za-z]/) i++
            } else {
              i++
            }
          } else if (top == "sq" || top == "dq") {
            if (c == "\\") {
              i += 2
            } else if ((top == "sq" && c == sq) || (top == "dq" && c == "\"")) {
              pop_mode()
              set_prev(c)
              prev_word = ""
              prev_word_after_dot = 0
              word_buf = ""
              i++
            } else {
              i++
            }
          } else if (c == "/" && nc == "/") {
            break
          } else if (c == "/" && nc == "*") {
            push_mode("block", 0)
            i += 2
          } else if (c == "/") {
            if (prev_sig == "}" || prev_sig == ")" || \
                is_ambiguous_word(prev_word) || \
                (is_regex_keyword(prev_word) && prev_word_after_dot) || \
                ((prev_sig == "+" || prev_sig == "-") && \
                 (prev2_sig == "+" || prev2_sig == "-"))) {
              uncertain = 1
              set_prev("/")
            } else if (regex_can_open(prev_sig) || is_regex_keyword(prev_word)) {
              push_mode("regex", 0)
              in_class[sp] = 0
            } else {
              set_prev("/")
            }
            i++
          } else if (c == sq) {
            push_mode("sq", 0)
            i++
          } else if (c == "\"") {
            push_mode("dq", 0)
            i++
          } else if (c == bt) {
            push_mode("template", 0)
            i++
          } else if (top == "interp" && c == "{") {
            depth[sp]++
            set_prev(c)
            i++
          } else if (top == "interp" && c == "}") {
            depth[sp]--
            set_prev(c)
            i++
            if (depth[sp] == 0) pop_mode()
          } else {
            if (c != " " && c != "\t" && c != cr) set_prev(c)
            i++
          }
        }
        if (word_buf != "") {
          prev_word = word_buf
          prev_word_after_dot = word_after_dot
          word_buf = ""
        }
        # Quoted strings end at the newline unless it is escaped by a
        # trailing backslash, which carries the string onto the next line.
        # A regex never spans lines: one left open at the newline marks
        # the file uncertain instead of carrying possibly-wrong state.
        top = top_mode()
        if (top == "regex") {
          pop_mode()
          uncertain = 1
          set_prev(")")
        } else if ((top == "sq" || top == "dq") && substr(line, len, 1) != "\\") {
          pop_mode()
        }
      }
      {
        line = $0
        special_at_start = start_is_special() || uncertain
        is_comment_only = (line ~ /^[[:space:]]*\/\//)
        if (index(line, "ENVIRONMENT") && \
            !(is_comment_only && !special_at_start)) {
          printf "%s:%d:%s\n", file, NR, line
        }
        scan_line(line)
      }
    ' "$file" || true)
    if [[ -n "$file_hits" ]]; then
      raw_hits="${raw_hits}${file_hits}
"
    fi
  done < <(rg -l "ENVIRONMENT" "$SCAN_ROOT" \
    -g 'vite.config.*' -g 'svelte.config.*' -g '*generate-public-config*' \
    -g '!node_modules' 2>/dev/null | tr '\n' '\0')
  hits=$(printf '%s' "$raw_hits" | keep_unwaived_lines || true)
  if [[ -z "$hits" ]]; then
    pass "build-env-read"
  else
    fail "build-env-read" "ENVIRONMENT read in frontend build config (public config must come from the config stack):\n$hits"
  fi
fi

# --------------------------------------------------------------------------
# Report
# --------------------------------------------------------------------------
echo "Conformance report for: $ROOT"
echo
echo "Checks executed: $CHECKS_EXECUTED; skipped: $CHECKS_SKIPPED"
echo

if [[ $CHECKS_EXECUTED -eq 0 ]]; then
  echo "No conformance checks ran; coverage was not assessed."
  exit 2
fi

if [[ $PASS_COUNT -gt 0 ]]; then
  for p in "${PASSES[@]}"; do
    echo "  PASS  $p"
  done
fi

if [[ $ALLOWANCE_COUNT -gt 0 ]]; then
  for a in "${ALLOWANCES[@]}"; do
    echo "  ALLOW  row-enrichment-loop $a"
  done
fi

if [[ $FAILURE_COUNT -gt 0 ]]; then
  echo
  for f in "${FAILURES[@]}"; do
    echo -e "  FAIL  $f"
  done
  echo
  echo "${#FAILURES[@]} conformance violation(s) found."
  exit 1
fi

echo
if [[ $CHECKS_SKIPPED -eq 0 ]]; then
  echo "All conformance checks passed."
else
  echo "All executed conformance checks passed; $CHECKS_SKIPPED check(s) skipped."
fi
exit 0
