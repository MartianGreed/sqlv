#!/bin/sh

set -eu

PREFIX="${HOME}/.local/bin"
FORCE=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --prefix)
            if [ "$#" -lt 2 ]; then
                printf '%s\n' 'missing value for --prefix' >&2
                exit 1
            fi
            PREFIX="$2"
            shift 2
            ;;
        --force)
            FORCE=1
            shift
            ;;
        *)
            printf '%s %s\n' 'unknown argument:' "$1" >&2
            exit 1
            ;;
    esac
done

if ! command -v cargo >/dev/null 2>&1; then
    printf '%s\n' 'cargo is required but was not found in PATH' >&2
    exit 1
fi

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "${SCRIPT_DIR}/.." && pwd)
BIN_SOURCE="${REPO_ROOT}/target/release/sqliteviewer"
LINK_TARGET="${PREFIX}/sqlv"

printf '%s\n' 'Building release binary...'
cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml"

if [ ! -x "${BIN_SOURCE}" ]; then
    printf '%s %s\n' 'expected binary not found:' "${BIN_SOURCE}" >&2
    exit 1
fi

mkdir -p "${PREFIX}"

if [ -L "${LINK_TARGET}" ] || [ -f "${LINK_TARGET}" ]; then
    rm -f "${LINK_TARGET}"
elif [ -e "${LINK_TARGET}" ]; then
    if [ "${FORCE}" -eq 1 ]; then
        rm -rf "${LINK_TARGET}"
    else
        printf '%s %s\n' 'install target exists and is not a file/symlink:' "${LINK_TARGET}" >&2
        printf '%s\n' 'rerun with --force to replace it' >&2
        exit 1
    fi
fi

ln -s "${BIN_SOURCE}" "${LINK_TARGET}"

printf '%s %s\n' 'Installed symlink:' "${LINK_TARGET}"

case ":${PATH}:" in
    *":${PREFIX}:"*) ;;
    *)
        printf '%s\n' "${PREFIX} is not currently in PATH"
        printf '%s %s\n' 'Add this to your shell profile:' "export PATH=\"${PREFIX}:\$PATH\""
        ;;
esac

printf '%s\n' 'Run with: sqlv'
