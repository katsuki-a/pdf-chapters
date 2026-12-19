#!/usr/bin/env bash
# Plan-Validate-Execute helper for pdf-chapters.
# Usage:
#   .agents/skills/pdf-splitting/scripts/preview_and_split.sh --preview <input.pdf> [extra pdf-chapters flags...]
#   .agents/skills/pdf-splitting/scripts/preview_and_split.sh --apply   <input.pdf> [extra pdf-chapters flags...]

set -euo pipefail

usage() {
  cat >&2 <<'EOF'
Usage:
  preview_and_split.sh --preview <input.pdf> [pdf-chapters options...]
  preview_and_split.sh --apply   <input.pdf> [pdf-chapters options...]

Examples:
  preview_and_split.sh --preview book.pdf -c configs/oreilly.toml
  preview_and_split.sh --apply   book.pdf -c configs/oreilly.toml -o ./chapters --no-clobber
EOF
  exit 2
}

if [[ $# -lt 2 ]]; then
  usage
fi

MODE="$1"
INPUT_PDF="$2"
shift 2

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../../.." && pwd)"
BIN="${REPO_ROOT}/target/release/pdf-chapters"

if [[ ! -x "${BIN}" ]]; then
  echo "[pdf-splitting] Building release binary..." >&2
  (cd "${REPO_ROOT}" && cargo build --release --locked >&2)
fi

case "${MODE}" in
  --preview)
    echo "=== [1/2] Outline Inspection ==="
    "${BIN}" inspect "${INPUT_PDF}"
    echo ""
    echo "=== [2/2] Dry-Run Split Plan (JSON) ==="
    "${BIN}" split --dry-run --format json "${INPUT_PDF}" "$@"
    ;;
  --apply)
    echo "=== [1/2] Validating Dry-Run Plan ===" >&2
    "${BIN}" split --dry-run --quiet "${INPUT_PDF}" "$@"
    echo "=== [2/2] Executing Split ===" >&2
    "${BIN}" split --format json "${INPUT_PDF}" "$@"
    ;;
  *)
    echo "Error: first argument must be --preview or --apply (got '${MODE}')" >&2
    usage
    ;;
esac
