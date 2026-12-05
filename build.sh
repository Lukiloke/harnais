#!/usr/bin/env bash
# Build a single-file Nuitka binary of hArnaïs.
# Usage: ./build.sh  ->  dist/harnais-<os>-<arch>
# Requires: gcc, python3-devel (sudo dnf install python3-devel patchelf)
set -euo pipefail

[ -x venv/bin/python ] || { echo "No venv/ — run: python3 -m venv venv && venv/bin/pip install -r requirements.txt"; exit 1; }
export PATH="$PWD/venv/bin:$PATH"

./venv/bin/pip install -q -r requirements.txt "nuitka>=2.0" "patchelf>=0.17"
# --include-package=openai walks the installed package and force-includes
# every module found (the generator this replaces produced thousands of
# --include-module flags, which blow the OS command-line limit on Windows
# and with newer openai releases).

./venv/bin/python -m nuitka \
    --standalone --onefile --onefile-tempdir-spec={CACHE_DIR}/harnais \
    --assume-yes-for-downloads \
    --output-dir=build \
    --output-filename=harnais \
    --include-package=harness \
    --include-package=openai \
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
