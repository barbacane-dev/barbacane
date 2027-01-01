#!/usr/bin/env bash
# The CI checks a change can break, run locally with CI's toolchain before a
# push. CI stays the final gate: images, FIPS, coverage, MSRV, semver, the fuzz
# build, benchmarks and workflow linting run only there.
#
# Usage: scripts/local-gate.sh [--full] [--services] [--base REF]
#
#   --base REF   what the change is compared with, to pick the plugins and
#                gateway tests it touches (default: origin/main)
#   --full       every plugin and the whole gateway suite: run it before a push
#   --services   start the PostgreSQL, LDAP and Kafka containers CI uses, with
#                podman or docker, when they are not already reachable, and
#                stop the ones it started when it ends
#
# Environment:
#   RUST_TOOLCHAIN  the toolchain CI uses (default 1.100.0); plugin WASM builds
#                   use the default toolchain, which has the wasm32 target
#   TEST_THREADS    test threads for the gateway suite (default 4)
#   DATABASE_URL    the control-plane tests' PostgreSQL (default
#                   postgres://barbacane:barbacane@localhost:5432/barbacane)
#
# The control-plane tests skip without PostgreSQL outside CI, so the gate
# refuses to run without it. The LDAP and Kafka gateway tests skip unless
# BARBACANE_TEST_LDAP_URL and BARBACANE_TEST_KAFKA_BROKERS are set, which
# --services does.

set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

base="origin/main"
full=false
services=false
while [[ $# -gt 0 ]]; do
  case "$1" in
    --base) base="$2"; shift 2 ;;
    --full) full=true; shift ;;
    --services) services=true; shift ;;
    -h|--help) sed -n '2,27p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

tc="+${RUST_TOOLCHAIN:-1.100.0}"
threads="${TEST_THREADS:-4}"
export DATABASE_URL="${DATABASE_URL:-postgres://barbacane:barbacane@localhost:5432/barbacane}"

started=()
cleanup() {
  for name in ${started[@]+"${started[@]}"}; do
    "$engine" rm -f "$name" >/dev/null 2>&1 || true
  done
}
trap cleanup EXIT

step() {
  local name="$1"; shift
  local start=$SECONDS
  printf '\n==> %s\n' "$name"
  "$@"
  printf '    ok (%ss)\n' "$((SECONDS - start))"
}

reachable() { (exec 3<>"/dev/tcp/$1/$2") 2>/dev/null; }

engine=""
start_service() {
  local name="$1" port="$2"; shift 2
  if reachable 127.0.0.1 "$port"; then
    return
  fi
  if [[ -z "$engine" ]]; then
    engine="$(command -v podman || command -v docker || true)"
    [[ -n "$engine" ]] || { echo "--services needs podman or docker" >&2; exit 1; }
  fi
  "$engine" run -d --rm --name "$name" -p "127.0.0.1:$port:$port" "$@" >/dev/null
  started+=("$name")
  for _ in $(seq 1 60); do
    reachable 127.0.0.1 "$port" && return
    sleep 1
  done
  echo "$name did not start listening on $port" >&2
  exit 1
}

if $services; then
  start_service barbacane-gate-postgres 5432 \
    -e POSTGRES_USER=barbacane -e POSTGRES_PASSWORD=barbacane -e POSTGRES_DB=barbacane \
    docker.io/library/postgres:16
  start_service barbacane-gate-ldap 3893 ghcr.io/glauth/glauth:v2.5.4
  start_service barbacane-gate-kafka 9092 docker.io/apache/kafka-native:4.4.0
  # Pebble validates acme.test on port 5001 of this host, where the ACME test's
  # gateway listens.
  start_service barbacane-gate-pebble 14000 -p 127.0.0.1:15000:15000 \
    --add-host acme.test:host-gateway -e PEBBLE_VA_NOSLEEP=1 \
    ghcr.io/letsencrypt/pebble:2.10.3
  export BARBACANE_TEST_LDAP_URL="${BARBACANE_TEST_LDAP_URL:-ldap://127.0.0.1:3893}"
  export BARBACANE_TEST_KAFKA_BROKERS="${BARBACANE_TEST_KAFKA_BROKERS:-localhost:9092}"
  export BARBACANE_TEST_ACME_DIRECTORY="${BARBACANE_TEST_ACME_DIRECTORY:-https://localhost:14000/dir}"
fi

db_host_port="$(sed -E 's#^[a-z]+://([^@]*@)?([^:/]+):?([0-9]*).*#\2 \3#' <<<"$DATABASE_URL")"
read -r db_host db_port <<<"$db_host_port"
if ! reachable "$db_host" "${db_port:-5432}"; then
  echo "PostgreSQL is not reachable at $DATABASE_URL: the control-plane tests would skip." >&2
  echo "Start one (scripts/local-gate.sh --services does) or set DATABASE_URL." >&2
  exit 1
fi

# What the change touches: the commits since the merge base, and the working tree.
merge_base="$(git merge-base "$base" HEAD)"
changed="$( { git diff --name-only "$merge_base"...HEAD; git diff --name-only HEAD; git ls-files --others --exclude-standard; } | sort -u)"
touches() { grep -qE "$1" <<<"$changed"; }

all_plugins=()
for dir in plugins/*/; do
  [[ -f "$dir/Cargo.toml" ]] && all_plugins+=("$(basename "$dir")")
done
plugins=()
if $full || touches '^crates/barbacane-(plugin-sdk|plugin-macros|sigv4)/'; then
  plugins=("${all_plugins[@]}")
else
  for name in "${all_plugins[@]}"; do
    touches "^plugins/$name/" && plugins+=("$name")
  done
fi

step "fmt" cargo "$tc" fmt --all -- --check
step "clippy (lib, bins)" cargo "$tc" clippy --locked --workspace --lib --bins -- -D warnings
step "clippy (all targets)" cargo "$tc" clippy --locked --workspace --all-targets -- \
  -D warnings -A clippy::unwrap_used -A clippy::expect_used -A clippy::panic
step "rustdoc" env RUSTDOCFLAGS="-D warnings" \
  cargo "$tc" doc --locked --no-deps --workspace --exclude barbacane-test
fuzz_lock() {
  cargo "$tc" metadata --locked --format-version 1 --manifest-path fuzz/Cargo.toml >/dev/null
}
step "fuzz lock file" fuzz_lock

# The supply-chain policy CI's Security Audit applies (advisories, licenses,
# bans, sources, yanked crates), with the cargo-deny version CI installs.
deny_version="$(grep -oE 'cargo-deny@[0-9.]+' .github/workflows/ci.yml | head -1 | cut -d@ -f2)"
supply_chain() {
  local have
  have="$(cargo deny --version 2>/dev/null | awk '{ print $2 }')"
  if [[ -z "$deny_version" || "$have" != "$deny_version" ]]; then
    echo "the gate needs cargo-deny ${deny_version:-?}, as CI installs; found ${have:-none}" >&2
    echo "install it with: cargo install --locked cargo-deny@$deny_version" >&2
    return 1
  fi
  cargo deny --log-level error check
  for manifest in plugins/*/Cargo.toml; do
    cargo deny --log-level error --manifest-path "$manifest" --config deny.toml check
  done
}
if $full || touches '(^|/)Cargo\.(toml|lock)$|^deny\.toml$'; then
  step "supply-chain policy (cargo deny)" supply_chain
fi

step "unit tests" cargo "$tc" test --locked --workspace --exclude barbacane-test

# Build a plugin's WASM with the default toolchain and copy it where the
# manifests and gateway tests read it, as `make plugins` does.
plugin_wasm() {
  local name="$1"
  (
    cd "plugins/$name"
    cargo build --locked --release --target wasm32-unknown-unknown
    local built=(target/wasm32-unknown-unknown/release/*.wasm)
    cp "${built[0]}" "$name.wasm"
  )
}
plugin_checks() {
  local name="$1"
  (
    cd "plugins/$name"
    cargo "$tc" fmt --check
    cargo "$tc" clippy --locked --all-targets -- -D warnings
    cargo "$tc" test --locked
  )
  plugin_wasm "$name"
}
for name in ${plugins[@]+"${plugins[@]}"}; do
  step "plugin $name" plugin_checks "$name"
done

# The fixture plugins' own unit tests; compat-1.0 stays as written for 1.x,
# so the fixtures get no format or lint gate.
if $full || touches '^tests/fixture-plugins/|^crates/barbacane-(plugin-sdk|plugin-macros)/'; then
  fixture_tests() {
    for manifest in tests/fixture-plugins/*/Cargo.toml tests/fixture-plugins/*/*/Cargo.toml; do
      [[ -f "$manifest" ]] || continue
      (cd "$(dirname "$manifest")" && cargo "$tc" test --locked)
    done
  }
  step "fixture plugin tests" fixture_tests
fi

# vacuum's rules differ between versions, so the gate runs the one CI pins,
# installed once under the user's cache.
vacuum_version="$(grep -oE '@quobix/vacuum@[0-9.]+' .github/workflows/ci.yml | head -1 | cut -d@ -f3)"
ci_vacuum() {
  [[ -n "$vacuum_version" ]] || return 1
  local dir="${XDG_CACHE_HOME:-$HOME/.cache}/barbacane-gate/vacuum-$vacuum_version"
  if [[ ! -x "$dir/node_modules/.bin/vacuum" ]]; then
    command -v npm >/dev/null || return 1
    npm install --silent --prefix "$dir" "@quobix/vacuum@$vacuum_version" >/dev/null || return 1
  fi
  PATH="$dir/node_modules/.bin:$PATH"
}
have_vacuum=false
if $full || touches '^plugins/[^/]+/config-schema\.json$|^docs/rulesets/|^crates/barbacane-control/openapi'; then
  if ci_vacuum; then
    have_vacuum=true
  else
    echo "vacuum $vacuum_version cannot be installed (it needs npm): the vacuum checks run in CI only"
  fi
fi

if $full || touches '^plugins/[^/]+/config-schema\.json$|^docs/rulesets/'; then
  rulesets() {
    node docs/rulesets/generate.mjs >/dev/null
    git diff --exit-code -- docs/rulesets
    if $have_vacuum; then
      docs/rulesets/tests/run-tests.sh
    fi
  }
  step "rulesets" rulesets
fi

if $have_vacuum && ($full || touches '^crates/barbacane-control/openapi'); then
  step "control-plane API spec (vacuum $vacuum_version)" vacuum lint \
    --ruleset crates/barbacane-control/openapi-ruleset.yaml crates/barbacane-control/openapi.yaml
fi

if $full || touches '^docs/|^book\.toml$|^scripts/docs-agent-files\.py$|^plugins/[^/]+/config-schema\.json$'; then
  if command -v mdbook >/dev/null && command -v lychee >/dev/null; then
    book_links() {
      mdbook build >/dev/null
      python3 scripts/docs-agent-files.py >/dev/null
      lychee --offline --include-fragments --no-progress --exclude-path 'llms-full\.txt$' book/
    }
    step "book and its links" book_links
  else
    echo "mdbook or lychee not installed: the book's links are checked in CI only"
  fi
fi

# The gateway suite runs the prebuilt data-plane binary and the plugins' WASM.
# A test target is its file and the folder of its modules (tests/security.rs
# and tests/security/); it runs when either changes, when it names a changed
# fixture spec, or when it names a touched plugin.
fixtures=()
while IFS= read -r path; do
  [[ "$path" == tests/fixtures/* ]] && fixtures+=("$(basename "$path")")
done <<<"$changed"
gateway_tests=()
if $full; then
  gateway_tests=(all)
else
  for file in crates/barbacane-test/tests/*.rs; do
    stem="$(basename "$file" .rs)"
    sources=("$file")
    [[ -d "${file%.rs}" ]] && sources+=("${file%.rs}")
    if touches "^$file\$|^${file%.rs}/"; then
      gateway_tests+=("$stem")
      continue
    fi
    for fixture in ${fixtures[@]+"${fixtures[@]}"}; do
      if grep -rqF "\"$fixture\"" "${sources[@]}"; then
        gateway_tests+=("$stem")
        continue 2
      fi
    done
    for name in ${plugins[@]+"${plugins[@]}"}; do
      if grep -rqE "plugins/$name/|\"$name\"|name: $name\b" "${sources[@]}"; then
        gateway_tests+=("$stem")
        break
      fi
    done
  done
fi

if [[ ${#gateway_tests[@]} -gt 0 ]]; then
  # Every plugin's WASM is current, so a test does not run another one's
  # older build.
  every_wasm() {
    for name in "${all_plugins[@]}"; do plugin_wasm "$name"; done
    # A fixture crate sits one or two folders down (compat-1.0 holds two).
    for manifest in tests/fixture-plugins/*/Cargo.toml tests/fixture-plugins/*/*/Cargo.toml; do
      [[ -f "$manifest" ]] || continue
      (cd "$(dirname "$manifest")" && cargo build --locked --release --target wasm32-unknown-unknown)
    done
  }
  step "plugin and fixture WASM" every_wasm
  step "data-plane binary" cargo "$tc" build --locked -p barbacane
  if [[ "${gateway_tests[0]}" == all ]]; then
    step "gateway suite" cargo "$tc" test --locked -p barbacane-test --no-fail-fast -- \
      --test-threads="$threads"
  else
    targets=()
    for stem in "${gateway_tests[@]}"; do targets+=(--test "$stem"); done
    step "gateway tests: ${gateway_tests[*]}" cargo "$tc" test --locked -p barbacane-test \
      "${targets[@]}" --no-fail-fast -- --test-threads="$threads"
  fi
fi

if ! $full && touches '^crates/'; then
  printf '\nThe change touches the workspace crates: run --full before pushing.\n'
fi
printf '\nLocal gate passed.\n'
