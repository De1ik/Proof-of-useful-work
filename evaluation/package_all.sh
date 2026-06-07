#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
COMMANDS_FILE="$ROOT_DIR/evaluation/build/submission_commands.txt"

mkdir -p "$ROOT_DIR/evaluation/build"
: > "$COMMANDS_FILE"

for task in simple-logreg ridge-regression mlp-classifier tiny-cnn; do
  echo "Packaging $task..."
  "$ROOT_DIR/evaluation/package_task.sh" "$task"
  cat "$ROOT_DIR/evaluation/build/${task}-problem/submission.txt" >> "$COMMANDS_FILE"
  echo >> "$COMMANDS_FILE"
done

echo
echo "All submit commands were written to:"
echo "$COMMANDS_FILE"
