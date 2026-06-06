#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
TASK_DIR="$ROOT_DIR/evaluation/tasks/simple-logreg"
OUT_DIR="$ROOT_DIR/evaluation/build/simple-logreg-problem"

mkdir -p "$OUT_DIR"
rm -f "$OUT_DIR"/*

docker build -t pouw-simple-logreg:latest "$TASK_DIR"
docker save pouw-simple-logreg:latest | gzip -c > "$OUT_DIR/0_model.tar.gz"

printf '{"epochs":[120]}\n' > "$OUT_DIR/1_hyperparams.json"
printf '0.900000;max\n' > "$OUT_DIR/2_metric.txt"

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

CID="$(ipfs dag put --input-codec dag-json --store-codec dag-cbor "$OUT_DIR/problem_dag.json")"
ipfs pin add "$CID" >/dev/null

echo "$CID"
echo
echo "Submit with:"
echo "docker exec tp submit_problem_client -u http://rest-api-0:8008 submit -c $CID -r 20"
