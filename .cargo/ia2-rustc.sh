#!/bin/sh
# The macOS release config loads this wrapper so it can see both RUSTFLAGS
# and the extra options from 'cargo rustc -- ...'.
set -eu
compiler=$1
shift

# macOS clears Cargo's DYLD_* variables when starting /bin/sh. Restore
# the toolchain search path so rust-objcopy can load its own libLLVM.
if [ -z "${DYLD_FALLBACK_LIBRARY_PATH-}" ] && [ -f "${compiler%/*}/../lib/libLLVM.dylib" ]; then
    export DYLD_FALLBACK_LIBRARY_PATH="${compiler%/*}/../lib"
fi

if [ "${IA2_MACOS_RELEASE-}" != 1 ] || [ -z "${CARGO_BIN_NAME-}" ]; then
    exec "$compiler" "$@"
fi

# Apple ld hashes the debug map into LC_UUID before rustc strips it.
# Respect the last debug and strip settings. Pass opaque response files
# and unfamiliar short option groups through unchanged.
debug=no
strip=
linker=
flavor=
codegen=no
for arg do
    if [ "$codegen" = yes ]; then
        arg="-C$arg"
        codegen=no
    fi
    case "$arg" in
        --codegen=*) arg="-C${arg#--codegen=}" ;;
    esac
    case "$arg" in
        -C|--codegen) codegen=yes ;;
        --test|--|@*|-g?*|-O?*|-v?*) exec "$compiler" "$@" ;;
        -Cdebuginfo=0|-Cdebuginfo=none) debug=no ;;
        -g|-Cdebuginfo=*) debug=yes ;;
        -Cstrip=*) strip=${arg#*=} ;;
        -Clinker=*) linker=${arg#*=} ;;
        -Clinker-flavor=*) flavor=${arg#*=} ;;
    esac
done
case "$debug:$strip" in
    no:debuginfo|no:symbols) ;;
    *) exec "$compiler" "$@" ;;
esac

# rustc defaults to a C driver for Darwin. Explicit linker flavors take
# precedence over names. Unknown custom linkers keep the original argv.
case "$flavor" in
    gcc|darwin-cc|darwin-lld-cc) strip_arg=-Wl,-S ;;
    ld|ld64.lld|darwin|darwin-lld) strip_arg=-S ;;
    "")
        name=${linker##*/}
        case "${name##*-}" in
            ""|*[!0-9]*) ;;
            *) name=${name%-*} ;;
        esac
        case "$name" in
            ""|cc|gcc|g++|clang|clang++|*-gcc|*-g++|*-clang|*-clang++) strip_arg=-Wl,-S ;;
            ld|*-ld|ld.lld|lld|rust-lld) strip_arg=-S ;;
            *) exec "$compiler" "$@" ;;
        esac
        ;;
    *) exec "$compiler" "$@" ;;
esac
exec "$compiler" "$@" -C "link-arg=$strip_arg"
