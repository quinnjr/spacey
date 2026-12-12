#!/bin/bash
# Fetch the Test262 conformance suite for `spacey --test262`.
#
# Checks out a pinned Test262 commit into tests/test262 (gitignored), with
# only the harness and the language, built-ins and Annex B tests, at depth 1.
#
# Usage:
#   scripts/fetch-test262.sh            # the pinned commit
#   TEST262_REF=<sha> scripts/fetch-test262.sh
#
# Then, for example:
#   cargo run --release -- --test262 --es5 tests/test262/test/built-ins tests/test262/test/language
#   cargo run --release -- --test262 --es2015 tests/test262/test/built-ins \
#       tests/test262/test/language tests/test262/test/annexB

set -euo pipefail

TEST262_URL="https://github.com/tc39/test262.git"
# The commit the known-failures lists (tests/test262-es5-expected.txt and
# tests/test262-es2015-expected.txt) were recorded against; update them together.
TEST262_REF="${TEST262_REF:-022c08cbd30ff8936afc56e4dca5862fba8388af}"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dest="$root/tests/test262"

if [ ! -d "$dest/.git" ]; then
    git init -q "$dest"
    git -C "$dest" remote add origin "$TEST262_URL"
fi
git -C "$dest" sparse-checkout set harness test/language test/built-ins test/annexB
git -C "$dest" fetch -q --depth 1 origin "$TEST262_REF"
git -C "$dest" checkout -q --detach FETCH_HEAD

echo "Test262 $(git -C "$dest" rev-parse --short HEAD) is in $dest"
