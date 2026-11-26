#!/usr/bin/env bash
# Points this clone at the hooks in .githooks (pre-commit: fmt, clippy, docs checks; pre-push: the quick gate).
set -eu
cd "$(dirname "$0")/.."
chmod +x .githooks/pre-commit .githooks/pre-push
git config core.hooksPath .githooks
echo "Git hooks installed from .githooks (undo with: git config --unset core.hooksPath)."
