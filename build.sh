#!/usr/bin/env bash
# Build a single-file Nuitka binary of hArnaïs.
# Usage: ./build.sh  ->  dist/harnais-<os>-<arch>
# Requires: gcc, python3-devel (sudo dnf install python3-devel patchelf)
set -euo pipefail

[ -x venv/bin/python ] || { echo "No venv/ — run: python3 -m venv venv && venv/bin/pip install -r requirements.txt"; exit 1; }
export PATH="$PWD/venv/bin:$PATH"

./venv/bin/pip install -q -r requirements.txt "nuitka>=2.0" "patchelf>=0.17"
OPENAI_FLAGS=$(find venv/lib/python*/site-packages/openai -name '*.py' | \
    sed 's|.*/site-packages/||; s|\.py$||; s|/|.|g' | sed 's/\.__init__//' | sort -u | \
    xargs -n1 -I{} printf -- '--include-module=%s ' {})

./venv/bin/python -m nuitka \
    --standalone --onefile --onefile-tempdir-spec={CACHE_DIR}/harnais \
    --assume-yes-for-downloads \
    --output-dir=build \
    --output-filename=harnais \
    --include-package=harness \
    $OPENAI_FLAGS \
    --include-package=pydantic \
    --include-package=httpx2 --include-package=httpcore2 \
    --include-package=truststore --include-package-data=certifi \
    --nofollow-import-to=pyte --nofollow-import-to=certifi.tests \
    main.py

NAME="harnais-$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
mkdir -p dist
cp build/harnais "dist/$NAME"
chmod +x "dist/$NAME"
echo "Built dist/$NAME"
