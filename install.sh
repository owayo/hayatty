#!/bin/bash
set -eu
cd "$(dirname "$0")"
if ! command -v mise >/dev/null 2>&1; then
    echo 'Install mise and add it to PATH.' >&2
    exit 1
fi
mise install
exec mise exec -- make install
