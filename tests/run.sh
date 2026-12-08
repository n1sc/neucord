#!/bin/sh
set -eu
tests=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
project=$(mktemp -d)
trap 'rm -rf "$project"' EXIT
mkdir -p "$project/.ntsc/neucord"
cp "$tests/main.nt" "$tests/neutron.toml" "$project/"
cp -R "$tests/../src" "$tests/../neutron.toml" "$project/.ntsc/neucord/"
if [ "${1:-}" = "--gateway" ]; then
    shift
    websocket="$tests/../../websocket"
    mkdir -p "$project/.ntsc/websocket"
    cp -R "$websocket/src" "$websocket/native" "$websocket/neutron.toml" "$project/.ntsc/websocket/"
    (cd "$project" && make -f "$tests/../Makefile" gateway)
    cp "$tests/gateway.nt" "$project/main.nt"
    cp "$tests/../examples/ping/neutron.toml" "$project/neutron.toml"
elif [ "${1:-}" = "--audio" ]; then
    shift
    native=$(CDPATH= cd -- "$tests/../native/voice" && pwd)
    cargo build --locked --manifest-path "$native/Cargo.toml" --target-dir "$native/target"
    cp "$tests/audio.nt" "$project/main.nt"
    cat >> "$project/neutron.toml" <<EOF

[ffi]
search_paths = ["$native/target/debug"]
libraries = ["neucord_voice", "opus", "m", "gcc_s", "util", "rt", "pthread", "dl", "c"]
EOF
fi
cd "$project"
"${NTSC:-ntsc}" run "$@"
