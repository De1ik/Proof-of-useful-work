#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "Usage: $0 <task-name>" >&2
  echo "Tasks:" >&2
  find "$(dirname "$0")/tasks" -mindepth 1 -maxdepth 1 -type d -exec basename {} \; | sort >&2
  exit 1
fi

TASK="$1"
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
TASK_DIR="$ROOT_DIR/evaluation/tasks/$TASK"
OUT_DIR="$ROOT_DIR/evaluation/build/${TASK}-problem"
TP_CONTAINER="${TP_CONTAINER:-tp}"
REST_API_URL="${REST_API_URL:-http://rest-api-0:8008}"

if [ ! -d "$TASK_DIR" ]; then
  echo "Unknown task: $TASK" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
rm -f "$OUT_DIR"/*

IMAGE_TAG="pouw-${TASK}:latest"

if [ "${SKIP_IMAGE_BUILD:-0}" != "1" ]; then
  docker build -t "$IMAGE_TAG" "$TASK_DIR"
fi
docker save "$IMAGE_TAG" | gzip -c > "$OUT_DIR/0_model.tar.gz"

cp "$TASK_DIR/hyperparams.json" "$OUT_DIR/1_hyperparams.json"
cp "$TASK_DIR/metric.txt" "$OUT_DIR/2_metric.txt"

MODEL_CID="$(ipfs add -Q "$OUT_DIR/0_model.tar.gz")"
HYPERPARAMS_CID="$(ipfs add -Q "$OUT_DIR/1_hyperparams.json")"
METRIC_CID="$(ipfs add -Q "$OUT_DIR/2_metric.txt")"

MODEL_SIZE="$(wc -c < "$OUT_DIR/0_model.tar.gz" | tr -d ' ')"
HYPERPARAMS_SIZE="$(wc -c < "$OUT_DIR/1_hyperparams.json" | tr -d ' ')"
METRIC_SIZE="$(wc -c < "$OUT_DIR/2_metric.txt" | tr -d ' ')"

cat > "$OUT_DIR/problem_dag.json" <<EOF
{
  "data": "CAE=",
  "links": [
    {
      "Name": "0_model.tar.gz",
      "Size": $MODEL_SIZE,
      "Cid": {"/": "$MODEL_CID"}
    },
    {
      "Name": "1_hyperparams.json",
      "Size": $HYPERPARAMS_SIZE,
      "Cid": {"/": "$HYPERPARAMS_CID"}
    },
    {
      "Name": "2_metric.txt",
      "Size": $METRIC_SIZE,
      "Cid": {"/": "$METRIC_CID"}
    }
  ]
}
EOF

PROBLEM_CID="$(ipfs dag put --input-codec dag-json --store-codec dag-cbor "$OUT_DIR/problem_dag.json")"
ipfs pin add "$PROBLEM_CID" >/dev/null

COMMAND="docker exec $TP_CONTAINER submit_problem_client -u $REST_API_URL submit -c $PROBLEM_CID -r 20"

cat > "$OUT_DIR/submission.txt" <<EOF
task=$TASK
image=$IMAGE_TAG
problem_cid=$PROBLEM_CID
model_cid=$MODEL_CID
hyperparams_cid=$HYPERPARAMS_CID
metric_cid=$METRIC_CID
submit_command=$COMMAND
EOF

echo "$PROBLEM_CID"
echo
echo "Submit with:"
echo "$COMMAND"
