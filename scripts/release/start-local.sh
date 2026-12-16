#!/bin/sh
# Run the bundled IDE with an isolated settings directory and no demo slave.
set -eu
root=$(CDPATH='' cd "$(dirname "$0")" && pwd -P)
umask 077
if [ "$#" -ne 0 ]; then
    printf '%s\n' 'Usage / 用法 / 使い方  ./start-local.sh' >&2
    exit 2
fi
home="$root/state"
mkdir -p "$home/config" "$home/data"
cd "$home"
# Seed the default project list once. Users can edit or remove these copies.
projects="$home/projects"
if [ "$(uname -s)" = Darwin ]; then
    mkdir -p "$home/Documents"
    projects="$home/Documents/IA2"
fi
if [ ! -d "$projects" ]; then
    mkdir "$projects"
    cp -R "$root/examples/native_writes" "$root/examples/native_faults" "$projects/"
fi
printf '%s\n' \
    'Open the URL below. Press Ctrl+C to stop.' \
    '打开下方网址。按 Ctrl+C 停止。' \
    '下の URL を開いてください。Ctrl+C で停止します。' >&2
exec env -i PATH="$root/bin:/usr/bin:/bin" HOME="$home" \
    XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" \
    IA2_PRINT_LISTEN_ADDR=url RUST_LOG=warn \
    "$root/bin/server" --bind 127.0.0.1:0 --demo-modbus-addr '' \
    --static-dir "$root/web" --library-dir "$root/library"
