#!/usr/bin/env bash
# Build a standalone Nuitka binary of hArnaïs.
# Usage: ./build.sh [standalone|onefile]  (default: standalone)
#   standalone -> dist/harnais-<os>-<arch>.zip  (unzip once, instant launch)
#   onefile    -> dist/harnais-<os>-<arch>     (single file; extracts once to cache)
# Requires: gcc, python3-devel (sudo dnf install python3-devel patchelf)
set -euo pipefail

[ -x venv/bin/python ] || { echo "No venv/ — run: python3 -m venv venv && venv/bin/pip install -r requirements.txt"; exit 1; }
export PATH="$PWD/venv/bin:$PATH"

./venv/bin/pip install -q -r requirements.txt "nuitka>=2.0" "patchelf>=0.17"
OPENAI_FLAGS=$(find venv/lib/python*/site-packages/openai -name '*.py' | \
    sed 's|.*/site-packages/||; s|\.py$||; s|/|.|g' | sed 's/\.__init__//' | sort -u | \
    xargs -n1 -I{} printf -- '--include-module=%s ' {})

MODE="${1:-standalone}"
ONEFILE_FLAGS=""
if [ "$MODE" = "onefile" ]; then
    # {CACHE_DIR} spec: extraction happens once, later launches are instant
    ONEFILE_FLAGS="--onefile --onefile-tempdir-spec={CACHE_DIR}/harnais"
fi

./venv/bin/python -m nuitka \
    --standalone \
    $ONEFILE_FLAGS \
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
if [ "$MODE" = "onefile" ]; then
    NAME="$NAME-onefile"
    mkdir -p dist
    cp build/harnais "dist/$NAME"
    chmod +x "dist/$NAME"
    echo "Built dist/$NAME"
    exit 0
fi
mkdir -p dist
rm -rf "dist/$NAME.zip"
cp -r build/main.dist "dist/$NAME"
# Nuitka names the binary per --output-filename; handle both just in case
if [ -f "dist/$NAME/main" ]; then mv "dist/$NAME/main" "dist/$NAME/harnais"; fi
(cd dist && zip -qr "$NAME.zip" "$NAME")
echo "Built dist/$NAME.zip"
