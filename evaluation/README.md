# PoUW Evaluation Tasks

This folder contains lightweight deterministic ML workloads for the PoUW prototype.
The tasks are intentionally CPU-only and self-contained so validators do not need to
download datasets at validation time.

## Tasks

| Task | Model | Dataset | Metric |
|---|---|---|---|
| `simple-logreg` | Logistic regression | Embedded 2D binary classification | accuracy, max |
| `ridge-regression` | Ridge regression | Embedded linear regression | RMSE, min |
| `mlp-classifier` | 2-hidden-layer softmax MLP | Embedded three-class Iris classification | accuracy, max |
| `tiny-cnn` | Fixed 3x3 convolution filters + logistic head | Embedded 5x5 image patterns | accuracy, max |

## Package Problems

Run the IPFS daemon in a separate terminal first:

```bash
ipfs daemon
```

`ipfs add` can work in offline mode, but the transaction processors and PoUW
engines require the HTTP API on `127.0.0.1:5001`.

Then start the Sawtooth/PoUW Docker stack.

Package one task:

```bash
./evaluation/package_task.sh mlp-classifier
```

Package all tasks:

```bash
./evaluation/package_all.sh
```

The generated submit commands are written to:

```text
evaluation/build/submission_commands.txt
```

## Submit And Trigger

Submit each printed command, for example:

```bash
docker exec tp submit_problem_client -u http://rest-api-0:8008 submit -c <CID> -r 20
```

Trigger block production after submissions:

```bash
docker exec shell intkey set eval_1 1 --url http://rest-api-0:8008
docker logs -f pouw-engine-0
```

Repeat with different keys (`eval_2`, `eval_3`, ...) until the submitted problems
have been selected, trained, validated, and committed.

## Multi-node Hyperparameter Evaluation

For the thesis figure where multiple PoUW nodes train the same problem with
different hyperparameters, use the multi-node compose file.

Stop the single-node stack first:

```bash
docker compose --project-directory . -f docker-compose/sawtooth-with-pouw.yaml down
```

Rebuild the PoUW engine and transaction-processor images:

```bash
docker build -t pouw:latest ./pouw
docker build -t tp:latest ./submit_problem_tp
```

Start the four-node stack:

```bash
docker compose --project-directory . -f docker-compose/sawtooth-with-pouw_multiple.yaml up -d
```

The compose file starts validators, transaction processors, consensus engines,
and REST APIs for four nodes. Each engine has a deterministic slot and selects
one complete hyperparameter configuration:

```text
pouw-engine-0 -> NODE_SLOT=0 -> Miner A
pouw-engine-1 -> NODE_SLOT=1 -> Miner B
pouw-engine-2 -> NODE_SLOT=2 -> Miner C
pouw-engine-3 -> NODE_SLOT=3 -> Miner D
```

Training and validation outputs are kept separate:

```text
pouw/nodes/node-0/train_output
pouw/nodes/node-0/test_output
pouw/nodes/node-1/train_output
pouw/nodes/node-1/test_output
pouw/nodes/node-2/train_output
pouw/nodes/node-2/test_output
pouw/nodes/node-3/train_output
pouw/nodes/node-3/test_output
```

For the four-miner demonstration, package the MLP task. Its four configurations
use the same `max_epochs` and vary hidden units, learning rate, batch size,
weight decay, and a fixed per-epoch delay used only to make the stop event
visible in a local demo:

```bash
TP_CONTAINER=tp-0 ./evaluation/package_task.sh mlp-classifier
cat evaluation/build/mlp-classifier-problem/submission.txt
```

Submit the printed command:

```bash
docker exec tp-0 submit_problem_client -u http://rest-api-0:8008 submit -c <CID> -r 20
```

Trigger block production after the problem transaction is committed:

```bash
docker exec shell intkey set multinode_1 1 --url http://rest-api-0:8008
docker logs -f pouw-engine-0
docker logs -f pouw-engine-1
docker logs -f pouw-engine-2
docker logs -f pouw-engine-3
```

The first miner that reaches the configured accuracy threshold writes its
training output and publishes the candidate block immediately. Other engines
process the incoming block and start validation while their own training
containers are still running. When the winning block commits, their containers
are stopped and the latest `metrics.json` is saved with
`stop_reason=stopped_by_winner`.

For the clearest per-node graph, submit only `mlp-classifier` first, then trigger
one or more blocks. The task is tuned so Miner B reaches the threshold early and
the other miners normally stop because the winner was committed.

## Collect Results

After useful-work blocks commit, collect CSV/JSON summaries and SVG plots:

```bash
python3 evaluation/collect_results.py
```

Outputs:

```text
evaluation/results/summary.csv
evaluation/results/summary.json
evaluation/results/curves.csv
evaluation/results/evaluation_training_progress.svg
evaluation/results/evaluation_validation_summary.svg
evaluation/results/evaluation_node_hyperparams.svg
evaluation/results/evaluation_node_training_curves.svg
evaluation/results/miner_final_result_summary.svg
evaluation/results/validation_metric_by_miner.svg
evaluation/results/training_loss_by_miner.svg
evaluation/results/miner_curves.csv
evaluation/results/final_metric_by_task.svg
evaluation/results/runtime_by_task.svg
evaluation/results/training_loss_curves.svg
```

For the thesis evaluation section, the two most useful figures are:

- `evaluation_training_progress.svg`: normalized training loss over epochs for each solved model.
- `evaluation_validation_summary.svg`: model family, why it was selected, validation metric, threshold, and pass/pending status.
- `evaluation_node_hyperparams.svg`: per-node hyperparameter attempts and metric values.
- `evaluation_node_training_curves.svg`: per-node training curves from node-specific output folders.
- `miner_final_result_summary.svg`: final validator metric, measured training time, configurations, threshold, and winner.
- `validation_metric_by_miner.svg`: real validation metric after every epoch for the four miners.
- `training_loss_by_miner.svg`: real raw loss after every epoch for the four miners.
- `miner_curves.csv`: the exact source values used by the four miner figures.

The other CSV/SVG files are supporting artifacts for debugging and reproducibility.
