#!/usr/bin/env bash
# Writes the licenses of the third-party crates in the given packages to one
# text file: each distinct license text once, after the crates it covers.
#
# Run from repo root: ./scripts/third-party-licenses.sh OUTPUT MANIFEST...
#   e.g. ./scripts/third-party-licenses.sh THIRD-PARTY-LICENSES.txt \
#          crates/barbacane/Cargo.toml plugins/*/Cargo.toml
#
# Needs cargo-about 0.9 and jq. Fails when a crate's license cannot be
# determined or is not one about.toml accepts.
set -euo pipefail

if [ $# -lt 2 ]; then
  echo "usage: $0 OUTPUT MANIFEST..." >&2
  exit 2
fi
output=$1
shift

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

n=0
for manifest in "$@"; do
  n=$((n + 1))
  cargo about generate --locked --fail --format json \
    --config "$root/about.toml" --manifest-path "$manifest" \
    --output-file "$work/$n.json"
done

read -r -d '' render <<'JQ' || true
def rule: "================================================================================";
# Barbacane's own crates and plugins are the ones built from a path.
[.[].licenses[]
 | .used_by |= map(select(.crate.source != null))
 | select(.used_by | length > 0)]
| group_by(.text)
| map({
    name: .[0].name,
    id: .[0].id,
    text: (.[0].text | rtrimstr("\n")),
    crates: ([.[].used_by[].crate | "\(.name) \(.version)"] | unique)
  })
| sort_by(.id, .crates[0]) as $licenses
| ([$licenses[].crates[]] | unique | length) as $count
| "Barbacane: third-party licenses\n\n"
  + "Barbacane is licensed under the GNU Affero General Public License v3 (LICENSE)\n"
  + "or a commercial license (LICENSING.md). It includes \($count) third-party crates,\n"
  + "each under its own license. Each license text below follows the list of the\n"
  + "crates it covers.\n",
  ($licenses[]
   | "\(rule)\n\(.name) (\(.id))\n\nUsed by:\n"
     + (.crates | map("  " + .) | join("\n"))
     + "\n\n\(.text)\n")
JQ

jq -r -s "$render" "$work"/*.json > "$output"
echo "$output: $(grep -o '[0-9]* third-party crates' "$output")"
