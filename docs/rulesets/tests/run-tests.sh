#!/usr/bin/env bash
# Test runner for the Barbacane vacuum ruleset.
# Usage: ./docs/rulesets/tests/run-tests.sh
#
# Requires: vacuum (https://quobix.com/vacuum/)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd -P)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../../.." && pwd -P)"
RULESET="$SCRIPT_DIR/../barbacane.yaml"
FUNCTIONS_DIR="$SCRIPT_DIR/../functions"
PASS=0
FAIL=0

# Count barbacane-specific violations using spectral-report JSON output.
# vacuum outputs `null` (not `[]`) when there are no violations, so jq receives
# empty input and exits 0 with no output — handle that with ${count:-0}.
count_barbacane_violations() {
  local spec="$1"
  local count
  count=$(vacuum spectral-report -r "$RULESET" --functions "$FUNCTIONS_DIR" -o "$spec" 2>/dev/null \
    | sed -n '/^\[/,$p' \
    | jq '[.[] | select(.code | startswith("barbacane-"))] | length' 2>/dev/null)
  echo "${count:-0}"
}

assert_zero_violations() {
  local spec="$1"
  local label="$2"
  local count
  count=$(count_barbacane_violations "$spec")
  if [ "$count" -eq 0 ]; then
    echo "  PASS  $label (0 barbacane violations)"
    PASS=$((PASS + 1))
  else
    echo "  FAIL  $label (expected 0 barbacane violations, got $count)"
    FAIL=$((FAIL + 1))
  fi
}

assert_has_violations() {
  local spec="$1"
  local label="$2"
  local expected_min="$3"
  local count
  count=$(count_barbacane_violations "$spec")
  if [ "$count" -ge "$expected_min" ]; then
    echo "  PASS  $label ($count barbacane violations, expected >= $expected_min)"
    PASS=$((PASS + 1))
  else
    echo "  FAIL  $label ($count barbacane violations, expected >= $expected_min)"
    FAIL=$((FAIL + 1))
  fi
}

# Assert the exact set of barbacane-* rule codes a spec reports (each once,
# sorted, comma-separated), so a rule that must stay silent is checked too.
assert_codes() {
  local spec="$1"
  local label="$2"
  local expected="$3"
  local actual
  actual=$(vacuum spectral-report -r "$RULESET" --functions "$FUNCTIONS_DIR" -o "$spec" 2>/dev/null \
    | sed -n '/^\[/,$p' \
    | jq -r '[.[] | select(.code | startswith("barbacane-")) | .code] | unique | join(",")' 2>/dev/null)
  if [ "${actual:-}" = "$expected" ]; then
    echo "  PASS  $label ($expected)"
    PASS=$((PASS + 1))
  else
    echo "  FAIL  $label: expected [$expected], got [${actual:-}]"
    FAIL=$((FAIL + 1))
  fi
}

assert_code_count() {
  local spec="$1"
  local label="$2"
  local code="$3"
  local expected="$4"
  local actual
  actual=$(vacuum spectral-report -r "$RULESET" --functions "$FUNCTIONS_DIR" -o "$spec" 2>/dev/null \
    | sed -n '/^\[/,$p' \
    | jq --arg code "$code" '[.[] | select(.code == $code)] | length' 2>/dev/null)
  if [ "${actual:-0}" -eq "$expected" ]; then
    echo "  PASS  $label ($expected $code)"
    PASS=$((PASS + 1))
  else
    echo "  FAIL  $label: expected $expected $code, got ${actual:-0}"
    FAIL=$((FAIL + 1))
  fi
}

echo "Running Barbacane vacuum ruleset tests..."
echo ""

# Valid specs should produce zero barbacane violations
echo "--- Valid specs (expect 0 barbacane violations) ---"
assert_zero_violations "$SCRIPT_DIR/valid-complete.yaml" "valid-complete"
assert_zero_violations "$SCRIPT_DIR/valid-dispatch-without-config.yaml" "valid-dispatch-without-config"
assert_zero_violations "$ROOT_DIR/tests/fixtures/minimal.yaml" "fixtures/minimal"
assert_zero_violations "$ROOT_DIR/tests/fixtures/jwt-auth.yaml" "fixtures/jwt-auth"
assert_zero_violations "$ROOT_DIR/tests/fixtures/rate-limit.yaml" "fixtures/rate-limit"
assert_zero_violations "$ROOT_DIR/tests/fixtures/cors.yaml" "fixtures/cors"
assert_zero_violations "$ROOT_DIR/tests/fixtures/http-upstream.yaml" "fixtures/http-upstream"
assert_zero_violations "$SCRIPT_DIR/valid-wildcard-paths.yaml" "valid-wildcard-paths"
# Operation middlewares merge with the global ones, so an operation adding only
# acl keeps the global auth and must not be reported as dropping it.
assert_zero_violations "$SCRIPT_DIR/valid-merged-middlewares.yaml" "valid-merged-middlewares"
assert_zero_violations "$ROOT_DIR/tests/fixtures/disabled-global-middleware.yaml" "fixtures/disabled-global-middleware"
assert_zero_violations "$SCRIPT_DIR/valid-gateway-side-references.yaml" "valid-gateway-side-references"
echo ""

# Invalid specs should produce violations
echo "--- Invalid specs (expect barbacane violations) ---"
assert_has_violations "$SCRIPT_DIR/invalid-dispatch.yaml" "invalid-dispatch" 3
assert_has_violations "$SCRIPT_DIR/invalid-middleware.yaml" "invalid-middleware" 3
assert_has_violations "$SCRIPT_DIR/invalid-upstream-secrets.yaml" "invalid-upstream-secrets" 2
assert_has_violations "$ROOT_DIR/tests/fixtures/invalid-missing-dispatch.yaml" "fixtures/invalid-missing-dispatch" 1
assert_has_violations "$ROOT_DIR/tests/fixtures/invalid-unknown-extension.yaml" "fixtures/invalid-unknown-extension" 1
assert_has_violations "$SCRIPT_DIR/invalid-wildcard-paths.yaml" "invalid-wildcard-paths" 2
# A `writeOnly` (secret) config field set to a plaintext literal must be flagged
# by the generated dispatch validator (mirrors compiler warning E1070).
assert_has_violations "$SCRIPT_DIR/invalid-plaintext-secret.yaml" "invalid-plaintext-secret" 1
# ADR-0033: the x-auth-* namespace is the auth plugins' output, so a spec cannot
# declare one. Three parameters (operation, path item, components) and one
# apiKey scheme, each mirroring compiler error E1056.
assert_has_violations "$SCRIPT_DIR/invalid-reserved-headers.yaml" "invalid-reserved-headers" 4
echo ""

# A reference in a field the client receives (compiler E1076), one per operation.
assert_has_violations "$SCRIPT_DIR/invalid-secret-reaches-client.yaml" "invalid-secret-reaches-client" 4
assert_codes "$SCRIPT_DIR/invalid-secret-reaches-client.yaml" "invalid-secret-reaches-client" \
  "barbacane-dispatch-config-valid,barbacane-op-middleware-config-valid"
echo ""

echo "--- middleware entries (exact rule codes) ---"
# A list that is null or not a list, or an entry with an unknown key, mirrors
# compiler error E1011.
assert_codes "$SCRIPT_DIR/invalid-middleware-entries.yaml" "invalid-middleware-entries" \
  "barbacane-middleware-config-valid,barbacane-middlewares-shape,barbacane-op-middleware-has-name,barbacane-op-middlewares-shape"
echo ""

echo "--- plaintext upstreams (E1031) ---"
assert_code_count "$SCRIPT_DIR/invalid-plaintext-upstream.yaml" "invalid-plaintext-upstream" \
  barbacane-no-plaintext-upstream 7
echo ""

echo "--- enabled: false (exact rule codes) ---"
assert_codes "$SCRIPT_DIR/invalid-disabled-middlewares.yaml" "invalid-disabled-middlewares" \
  "barbacane-auth-plugins-stacked,barbacane-global-auth-disabled,barbacane-global-middleware-disabled,barbacane-middleware-disabled-unmatched,barbacane-middleware-disabled-with-config"
assert_codes "$SCRIPT_DIR/valid-auth-replaced.yaml" "valid-auth-replaced" "barbacane-global-auth-disabled"
echo ""

echo "Results: $PASS passed, $FAIL failed"

if [ "$FAIL" -gt 0 ]; then
  exit 1
fi
