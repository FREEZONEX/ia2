#!/bin/bash
set -eu
root=$(CDPATH='' cd "$(dirname "$0")" && pwd -P)
if [[ ! -t 1 ]]; then
    exec "$root/start-local.sh"
fi
exec "$root/start-local.sh" > >(while IFS= read -r line; do
    printf '%s\n' "$line"
    if [[ "$line" =~ ^http://127\.0\.0\.1:[0-9]+/$ ]]; then
        /usr/bin/open "$line" || true
    fi
done)
