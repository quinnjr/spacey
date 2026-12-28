#!/bin/bash
# Compare Spacey's native promises with bluebird.
#
# Runs the workloads of crates/spacey-satellite/benches/promises on Spacey,
# once with the native `Promise` and once with bluebird, and prints the
# nanoseconds per operation of each (the median of several samples). With
# node installed it runs both there too, for reference: that bluebird has a
# JIT compiler under it, which Spacey does not.
#
# Usage:
#   scripts/bench-promises.sh [--check] [--no-node] [WORKLOAD]
#
#   --check     fail if native is slower than bluebird on Spacey anywhere
#   --no-node   skip node
#   WORKLOAD    only the workloads whose name contains it
#
# SPACEY=<binary> measures that binary instead of building one, and
# BENCH_SAMPLES and BENCH_SAMPLE_MS set the length of a run.
#
# Bluebird's release build is fetched from the npm registry on the first run
# into benches/promises/bluebird (gitignored). Its bundled browser builds are
# not used: they are debug builds, with warnings and stack captures on.

set -euo pipefail

BLUEBIRD_VERSION="3.7.2"
BLUEBIRD_SHA512="5e9363e860d0cdd7d6fabd969e7ef189201ded33378f39311970464ed58ab925efd71515f9acf1026f2375664dd3a413424fb63765c1f6344392f6e6426711b6"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bench="$root/crates/spacey-satellite/benches/promises"
bluebird="$bench/bluebird"

check=false
node=true
filter=""
for arg in "$@"; do
    case "$arg" in
        --check) check=true ;;
        --no-node) node=false ;;
        -*) echo "unknown option '$arg'" >&2; exit 2 ;;
        *) filter="$arg" ;;
    esac
done
if [[ ! "$filter" =~ ^[a-z-]*$ ]]; then
    echo "not a workload name: '$filter'" >&2
    exit 2
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

if [ ! -f "$bluebird/js/release/bluebird.js" ]; then
    curl -fsSL -o "$work/bluebird.tgz" \
        "https://registry.npmjs.org/bluebird/-/bluebird-$BLUEBIRD_VERSION.tgz"
    echo "$BLUEBIRD_SHA512  $work/bluebird.tgz" | sha512sum --check --quiet
    mkdir -p "$bluebird"
    tar -xzf "$work/bluebird.tgz" -C "$bluebird" --strip-components 1
fi

if [ -z "${SPACEY:-}" ]; then
    cargo build --release --manifest-path "$root/Cargo.toml" --bin spacey
    SPACEY="${CARGO_TARGET_DIR:-$root/target}/release/spacey"
fi

# One script per implementation, since the engine has no `require`.
bundle_bluebird() {
    echo '(function () { var files = {}, loaded = {};'
    local f
    for f in "$bluebird"/js/release/*.js; do
        echo "files['./$(basename "$f" .js)'] = function (module, exports, require) {"
        cat "$f"
        printf '\n};\n'
    done
    cat <<'JS'
function require(id) {
    id = id.replace(/\.js$/, '');
    if (!files[id]) { throw new Error('no module ' + id); }
    if (!loaded[id]) {
        var module = loaded[id] = { exports: {} };
        files[id].call(module.exports, module, module.exports, require);
    }
    return loaded[id].exports;
}
benchConfig.bluebird = require('./bluebird');
})();
JS
}
script() {
    cat "$bench/workloads.js"
    echo "var benchConfig = { samples: ${BENCH_SAMPLES:-7}, sampleMs: ${BENCH_SAMPLE_MS:-25}," \
        "warmMs: 100, filter: '$filter' };"
    if [ "$1" = bluebird ]; then
        bundle_bluebird
    fi
    cat "$bench/driver.js"
}
script native > "$work/native.js"
script bluebird > "$work/bluebird.js"

# The two implementations run at once, each on a core of its own from among
# the fastest (cores differ on big.LITTLE machines).
mapfile -t cores < <(
    for f in /sys/devices/system/cpu/cpu[0-9]*/cpufreq/cpuinfo_max_freq; do
        if [ -r "$f" ]; then
            cpu="${f#*/cpu/cpu}"
            echo "$(cat "$f") ${cpu%%/*}"
        fi
    done | sort -k1,1nr -k2,2nr | awk '{ print $2 }'
)
pinned() {
    local core="${cores[$1]:-}"
    shift
    if [ -n "$core" ] && command -v taskset > /dev/null; then
        taskset -c "$core" "$@"
    else
        "$@"
    fi
}
measure() { # name, command...
    local name="$1" a b
    shift
    pinned 0 "$@" "$work/native.js" > "$work/$name-native" &
    a=$!
    pinned 1 "$@" "$work/bluebird.js" > "$work/$name-bluebird" &
    b=$!
    wait "$a"
    wait "$b"
}
measure spacey "$SPACEY"
results=("$work/spacey-native" "$work/spacey-bluebird")
if $node && command -v node > /dev/null; then
    # Anything but production turns on bluebird's debug mode.
    export NODE_ENV=production BLUEBIRD_DEBUG=0
    measure node node
    results+=("$work/node-native" "$work/node-bluebird")
fi

awk -F '\t' -v check="$check" '
    FNR == 1 { column++ }
    column == 1 { names[++count] = $1; sum[$1] = $2 }
    $2 != sum[$1] { printf "%s: checksum %s, not %s\n", $1, $2, sum[$1]; bad = 1 }
    { time[$1, column] = $4 }
    END {
        printf "%-16s %12s %12s %8s", "ns/op", "native", "bluebird", "speedup"
        if (column > 2) { printf " %14s %14s", "node native", "node bluebird" }
        print ""
        for (i = 1; i <= count; i++) {
            n = names[i]
            if (time[n, 2] == "") { printf "%s: no bluebird result\n", n; bad = 1; continue }
            ratio = time[n, 2] / time[n, 1]
            printf "%-16s %12.0f %12.0f %7.1fx", n, time[n, 1], time[n, 2], ratio
            if (column > 2) { printf " %14.0f %14.0f", time[n, 3], time[n, 4] }
            print ""
            if (check == "true" && ratio < 1) { printf "%s: native is slower\n", n; bad = 1 }
        }
        exit bad
    }
' "${results[@]}"
