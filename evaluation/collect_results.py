#!/usr/bin/env python3
import csv
import html
import json
import math
import re
import shutil
import subprocess
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
EVALUATION_ROOT = ROOT / "evaluation"
TRAIN_ROOT = ROOT / "pouw" / "train_output"
TEST_ROOT = ROOT / "pouw" / "test_output"
NODE_ROOT = ROOT / "pouw" / "nodes"
BUILD_DIR = EVALUATION_ROOT / "build"
RESULTS_DIR = EVALUATION_ROOT / "results"

TASK_ORDER = ["simple-logreg", "ridge-regression", "mlp-classifier", "tiny-cnn"]
ENGINE_CONTAINERS = ["pouw-engine-0", "pouw-engine-1", "pouw-engine-2", "pouw-engine-3"]
LEGACY_NODE = "single-node"
NODE_COLORS = {
    "pouw-engine-0": "#2563eb",
    "pouw-engine-1": "#c05621",
    "pouw-engine-2": "#2f855a",
    "pouw-engine-3": "#dc2626",
    "node-0": "#2563eb",
    "node-1": "#c05621",
    "node-2": "#2f855a",
    "node-3": "#dc2626",
    LEGACY_NODE: "#6b7280",
}

TASK_CATALOG = {
    "simple-logreg": {
        "model_type": "logistic regression",
        "dataset": "embedded 2D binary classification",
        "why_selected": "Linear baseline for binary classification; quick deterministic sanity check.",
        "metric": "accuracy",
        "objective": "max",
        "threshold": 0.90,
    },
    "ridge-regression": {
        "model_type": "ridge regression",
        "dataset": "embedded linear regression",
        "why_selected": "Regression workload with a minimization metric (RMSE), not a classifier.",
        "metric": "rmse",
        "objective": "min",
        "threshold": 0.12,
    },
    "mlp-classifier": {
        "model_type": "2-hidden-layer softmax MLP",
        "dataset": "embedded three-class Iris classification",
        "why_selected": "Real benchmark measurements with deterministic augmentation and early stopping; demonstrates first-to-threshold PoUW competition.",
        "metric": "accuracy",
        "objective": "max",
        "threshold": 0.93,
    },
    "tiny-cnn": {
        "model_type": "fixed 3x3 convolution filters plus logistic head",
        "dataset": "embedded 5x5 shape images",
        "why_selected": "Image-like workload; tests convolution-style feature extraction.",
        "metric": "accuracy",
        "objective": "max",
        "threshold": 0.95,
    },
}

STATUS_LABELS = {
    "validated": "validated",
    "validation_failed": "failed",
    "trained_pending_validation": "trained only",
    "pending": "pending",
}

STATUS_COLORS = {
    "validated": "#2f7d4f",
    "validation_failed": "#b6423a",
    "trained_pending_validation": "#b7791f",
    "pending": "#6b7280",
}


def read_json(path):
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def write_json(path, value):
    with path.open("w", encoding="utf-8") as handle:
        json.dump(value, handle, indent=2, sort_keys=True)
        handle.write("\n")


def read_kv_file(path):
    values = {}
    if not path.exists():
        return values
    for raw_line in path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        values[key.strip()] = value.strip()
    return values


def parse_metric_spec(path):
    if not path.exists():
        return {}
    raw = path.read_text(encoding="utf-8").strip()
    if ";" not in raw:
        return {}
    threshold, objective = raw.split(";", 1)
    return {"threshold": float(threshold), "objective": objective.strip()}


def parse_epochs(path):
    if not path.exists():
        return ""
    try:
        data = read_json(path)
    except json.JSONDecodeError:
        return ""
    configurations = data.get("configurations")
    if isinstance(configurations, list):
        epochs = [
            first_nonempty(configuration.get("epochs"), configuration.get("max_epochs"))
            for configuration in configurations
            if isinstance(configuration, dict)
        ]
        return ",".join(str(item) for item in epochs if item != "")

    epochs = data.get("epochs", "")
    if isinstance(epochs, list):
        return ",".join(str(item) for item in epochs)
    return epochs


def discover_submissions():
    submissions = []
    seen_tasks = set()
    for path in sorted(BUILD_DIR.glob("*-problem/submission.txt")):
        submission = read_kv_file(path)
        task = submission.get("task", path.parent.name.removesuffix("-problem"))
        catalog = TASK_CATALOG.get(task, {})
        submission.update({key: value for key, value in catalog.items() if key not in submission})
        submission.update(parse_metric_spec(EVALUATION_ROOT / "tasks" / task / "metric.txt"))
        submission["epochs"] = parse_epochs(EVALUATION_ROOT / "tasks" / task / "hyperparams.json")
        submission["submission_file"] = str(path.relative_to(ROOT))
        submissions.append(submission)
        seen_tasks.add(task)

    for task in TASK_ORDER:
        if task in seen_tasks:
            continue
        catalog = TASK_CATALOG.get(task, {})
        fallback = {"task": task, "status_note": "not packaged"}
        fallback.update(catalog)
        fallback.update(parse_metric_spec(EVALUATION_ROOT / "tasks" / task / "metric.txt"))
        fallback["epochs"] = parse_epochs(EVALUATION_ROOT / "tasks" / task / "hyperparams.json")
        submissions.append(fallback)

    order = {task: index for index, task in enumerate(TASK_ORDER)}
    return sorted(submissions, key=lambda item: order.get(item.get("task", ""), 100))


def discover_metrics(root, subdir):
    metrics = {}
    if not root.exists():
        return metrics
    for path in root.glob(f"*_output/{subdir}/metrics.json"):
        model_cid = path.parent.parent.name.removesuffix("_output")
        try:
            payload = read_json(path)
        except json.JSONDecodeError:
            continue
        metrics[model_cid] = {
            "metrics": payload,
            "path": path,
            "mtime": path.stat().st_mtime,
        }
    return metrics


def discover_local_node_metrics(node_dir, subdir):
    metrics = {}
    if subdir == "train_output":
        pattern = "local/*/train_output/metrics.json"
    else:
        slot = node_slot(node_dir.name)
        pattern = f"local/slot-{slot}/*/test_output/metrics.json"

    for path in (node_dir / subdir).glob(pattern):
        if subdir == "train_output":
            model_cid = path.parent.parent.name
        else:
            model_cid = path.parent.parent.name
        try:
            payload = read_json(path)
        except json.JSONDecodeError:
            continue
        metrics[model_cid] = {
            "metrics": payload,
            "path": path,
            "mtime": path.stat().st_mtime,
        }
    return metrics


def discover_node_metrics(subdir):
    by_node = {}
    if NODE_ROOT.exists():
        for node_dir in sorted(NODE_ROOT.glob("node-*")):
            local_metrics = discover_local_node_metrics(node_dir, subdir)
            metrics = local_metrics or discover_metrics(node_dir / subdir, subdir)
            if metrics:
                by_node[node_dir.name] = metrics

    if by_node:
        return by_node

    legacy_root = TRAIN_ROOT if subdir == "train_output" else TEST_ROOT
    metrics = discover_metrics(legacy_root, subdir)
    if metrics:
        by_node[LEGACY_NODE] = metrics
    return by_node


def flatten_node_metrics(train_by_node, test_by_node):
    rows = []
    nodes = sorted(set(train_by_node) | set(test_by_node))
    for node in nodes:
        model_cids = sorted(set(train_by_node.get(node, {})) | set(test_by_node.get(node, {})))
        for model_cid in model_cids:
            train_info = train_by_node.get(node, {}).get(model_cid, {})
            test_info = test_by_node.get(node, {}).get(model_cid, {})
            train = train_info.get("metrics", {})
            test = test_info.get("metrics", {})
            if train and test:
                train_hyperparams = canonical_hyperparameters(train.get("hyperparameters"))
                test_hyperparams = canonical_hyperparameters(test.get("hyperparameters"))
                if train_hyperparams and test_hyperparams and train_hyperparams != test_hyperparams:
                    test = {}
                    test_info = {}
            task = first_nonempty(test.get("task"), train.get("task"))
            catalog = TASK_CATALOG.get(task, {})
            metric = first_nonempty(test.get("metric"), train.get("metric"), catalog.get("metric"))
            objective = first_nonempty(test.get("objective"), train.get("objective"), catalog.get("objective"), "max")
            threshold = first_nonempty(test.get("threshold"), train.get("threshold"), catalog.get("threshold"))
            threshold = float(threshold) if threshold != "" else None
            train_metric = metric_value(train)
            validator_metric = metric_value(test)
            hyperparameters = first_nonempty(
                train.get("hyperparameters"),
                test.get("hyperparameters"),
            )
            if isinstance(hyperparameters, (dict, list)):
                hyperparameters = json.dumps(hyperparameters, sort_keys=True)
            rows.append(
                {
                    "node": node,
                    "model_cid": model_cid,
                    "task": task,
                    "model_type": first_nonempty(train.get("model_type"), test.get("model_type"), catalog.get("model_type")),
                    "metric": metric,
                    "objective": objective,
                    "threshold": threshold,
                    "epochs": first_nonempty(train.get("epochs"), test.get("epochs")),
                    "max_epochs": first_nonempty(train.get("max_epochs"), test.get("max_epochs")),
                    "stopped_epoch": first_nonempty(train.get("stopped_epoch"), test.get("stopped_epoch")),
                    "threshold_epoch": first_nonempty(train.get("threshold_epoch"), test.get("threshold_epoch")),
                    "threshold_reached": first_nonempty(train.get("threshold_reached"), test.get("threshold_reached")),
                    "stop_reason": first_nonempty(train.get("stop_reason"), test.get("stop_reason")),
                    "hyperparameters": hyperparameters,
                    "train_metric": train_metric,
                    "validator_metric": validator_metric,
                    "normalized_score": normalized_score(first_nonempty(validator_metric, train_metric), threshold, objective),
                    "train_time_s": train.get("train_time_s", ""),
                    "validation_time_s": test.get("validation_time_s", ""),
                    "model_size_bytes": train.get("model_size_bytes", ""),
                    "metrics_mtime": max(train_info.get("mtime", 0), test_info.get("mtime", 0)),
                    "train_metrics_file": str(train_info.get("path", "")),
                    "test_metrics_file": str(test_info.get("path", "")),
                }
            )
    return rows


def canonical_hyperparameters(value):
    if value in (None, ""):
        return ""
    if isinstance(value, str):
        try:
            value = json.loads(value)
        except json.JSONDecodeError:
            return value.strip()
    return json.dumps(value, sort_keys=True, separators=(",", ":"))


def merge_latest_metrics(primary, by_node):
    merged = dict(primary)
    for metrics in by_node.values():
        for model_cid, info in metrics.items():
            previous = merged.get(model_cid)
            if previous is None or info.get("mtime", 0) >= previous.get("mtime", 0):
                merged[model_cid] = info
    return merged


def metric_value(metrics):
    for key in ("final_metric", "accuracy", "rmse"):
        if key in metrics and metrics[key] != "":
            return float(metrics[key])
    return None


def passed_threshold(value, threshold, objective):
    if value is None or threshold is None:
        return False
    if objective == "min":
        return value <= threshold
    return value >= threshold


def normalized_score(value, threshold, objective):
    if value is None or threshold is None:
        return None
    if threshold == 0:
        return 1.0 if value == 0 else 0.0
    if objective == "min":
        if value <= 0:
            return 2.0
        return threshold / value
    return value / threshold


def threshold_margin(value, threshold, objective):
    if value is None or threshold is None:
        return None
    if objective == "min":
        return threshold - value
    return value - threshold


def first_nonempty(*values):
    for value in values:
        if value not in (None, ""):
            return value
    return ""


def to_float(value):
    if value in (None, ""):
        return None
    try:
        return float(value)
    except (TypeError, ValueError):
        return None


def short_cid(value):
    if not value:
        return ""
    value = str(value)
    if len(value) <= 18:
        return value
    return f"{value[:10]}...{value[-6:]}"


def collect_engine_logs():
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    logs = {}

    if shutil.which("docker"):
        for container in ENGINE_CONTAINERS:
            try:
                result = subprocess.run(
                    ["docker", "logs", container, "--tail", "5000"],
                    capture_output=True,
                    text=True,
                    timeout=15,
                    check=False,
                )
                combined = "\n".join(part for part in [result.stdout, result.stderr] if part)
                if combined.strip() and "No such container" not in combined:
                    (RESULTS_DIR / f"{container}.log").write_text(combined, encoding="utf-8")
                    logs[container] = combined
            except (subprocess.SubprocessError, OSError):
                pass

    for path in sorted(RESULTS_DIR.glob("pouw-engine-*.log")):
        node = path.stem
        text = path.read_text(encoding="utf-8", errors="replace")
        if text.strip():
            logs.setdefault(node, text)

    if not logs:
        for path in [RESULTS_DIR / "pouw-engine.log", ROOT / "pouw" / "logs" / "log_file.log"]:
            if path.exists() and path.stat().st_size > 0:
                text = path.read_text(encoding="utf-8", errors="replace")
                if text.strip():
                    logs.setdefault(LEGACY_NODE, text)

    return logs


def collect_engine_log(logs):
    return "\n".join(logs.values())


def parse_timestamp(line):
    match = re.match(r"^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})", line)
    return match.group(1) if match else ""


def parse_network_log(log_text, problem_to_task):
    selected_counts = {}
    solution_by_problem = {}
    events = []
    blocks = {}
    active_block_id = ""
    active_problem = ""

    def add_event(line, event_type, problem_cid="", solution_cid="", block_id="", block_num=""):
        task = problem_to_task.get(problem_cid, "")
        events.append(
            {
                "timestamp": parse_timestamp(line),
                "event": event_type,
                "task": task,
                "problem_cid": problem_cid,
                "solution_cid": solution_cid,
                "block_num": block_num,
                "block_id": block_id,
                "message": line.strip(),
            }
        )

    for line in log_text.splitlines():
        block_match = re.search(r"PouwNode\.on_block_new: Got BlockNew: ([0-9]+) / ([0-9a-f]+)", line)
        if block_match:
            active_block_id = block_match.group(2)
            active_problem = ""
            blocks.setdefault(
                active_block_id,
                {
                    "block_num": block_match.group(1),
                    "block_id": active_block_id,
                    "problem_cid": "",
                    "task": "",
                    "valid_proof": False,
                },
            )
            continue

        selected_match = re.search(r"PouwNode\.perform_useful_work: Selected problem CID: (\S+)", line)
        if selected_match:
            active_problem = selected_match.group(1)
            selected_counts[active_problem] = selected_counts.get(active_problem, 0) + 1
            add_event(line, "problem_selected", problem_cid=active_problem)
            continue

        solution_match = re.search(r"PouwNode\.perform_useful_work: CID of uploaded solution: (\S+)", line)
        if solution_match:
            solution_cid = solution_match.group(1)
            if active_problem:
                solution_by_problem[active_problem] = solution_cid
            add_event(line, "solution_uploaded", problem_cid=active_problem, solution_cid=solution_cid)
            continue

        if "PouwNode.on_block_new: Block has valid proof." in line:
            if active_block_id in blocks:
                blocks[active_block_id]["valid_proof"] = True
            add_event(line, "block_valid_proof", block_id=active_block_id)
            continue

        payload_match = re.search(r' - problem\s+"([^"]+)"', line)
        if payload_match and active_block_id:
            problem_cid = payload_match.group(1)
            blocks.setdefault(active_block_id, {"block_num": "", "block_id": active_block_id})
            blocks[active_block_id]["problem_cid"] = problem_cid
            blocks[active_block_id]["task"] = problem_to_task.get(problem_cid, "PoW" if problem_cid == "PoW" else "")
            add_event(
                line,
                "block_payload_problem",
                problem_cid=problem_cid,
                block_id=active_block_id,
                block_num=blocks[active_block_id].get("block_num", ""),
            )
            continue

        if "PouwNode.check_testing_output: The outputs match:" in line:
            add_event(line, "validator_outputs_match", problem_cid=active_problem)
            continue

        if "No problems available: Falling back to PoW" in line:
            add_event(line, "fallback_pow")
            continue

        commit_match = re.search(r"PouwNode\.on_block_commit: Got BlockCommit: ([0-9a-f]+)", line)
        if commit_match:
            add_event(line, "block_commit", block_id=commit_match.group(1))
            continue

        if "PouwEngine: Commit result: Ok" in line:
            add_event(line, "commit_result_ok")
            continue

    block_rows = sorted(blocks.values(), key=lambda block: int(block.get("block_num") or 0))
    useful_blocks = [
        block for block in block_rows
        if block.get("valid_proof") and block.get("problem_cid") not in ("", "PoW")
    ]
    fallback_blocks = [
        block for block in block_rows
        if block.get("valid_proof") and block.get("problem_cid") == "PoW"
    ]

    return {
        "events": events,
        "blocks": block_rows,
        "selected_counts": selected_counts,
        "solution_by_problem": solution_by_problem,
        "useful_block_count": len(useful_blocks),
        "fallback_block_count": len(fallback_blocks),
        "event_count": len(events),
        "log_available": bool(log_text.strip()),
    }


def unquote_log_value(value):
    value = str(value or "").strip()
    while len(value) >= 2 and value[0] == '"' and value[-1] == '"':
        value = value[1:-1]
    value = value.replace('\\"', '"')
    return value


def parse_node_attempts(node_logs, problem_to_task):
    attempts = []
    attempt_by_solution = {}
    block_payloads = {}

    def ensure_attempt(node, solution_cid):
        key = (node, solution_cid)
        if key not in attempt_by_solution:
            attempt_by_solution[key] = {
                "node": node,
                "role": "trained",
                "status": "uploaded",
                "timestamp": "",
                "block_num": "",
                "block_id": "",
                "task": "",
                "problem_cid": "",
                "solution_cid": solution_cid,
                "hyperparams": "",
                "train_metric": "",
                "payload_metric": "",
                "objective": "",
                "node_slot": "",
                "valid_claim": "",
                "accepted": False,
            }
            attempts.append(attempt_by_solution[key])
        return attempt_by_solution[key]

    for node, log_text in sorted(node_logs.items()):
        active_problem = ""
        active_hyperparams = ""
        active_metric = ""
        active_solution = ""
        active_block_id = ""
        active_block_num = ""

        for line in log_text.splitlines():
            selected_match = re.search(r"PouwNode\.perform_useful_work: Selected problem CID: (\S+)", line)
            if selected_match:
                active_problem = selected_match.group(1)
                active_hyperparams = ""
                active_metric = ""
                active_solution = ""
                continue

            hyper_match = re.search(r"PouwNode\.perform_useful_work: Selected hyperparameters: (.+)$", line)
            if hyper_match:
                active_hyperparams = unquote_log_value(hyper_match.group(1))
                continue

            metric_match = re.search(r"PouwNode\.perform_useful_work: Training metric: ([+-]?\d+(?:\.\d+)?)", line)
            if metric_match:
                active_metric = metric_match.group(1)
                continue

            solution_match = re.search(r"PouwNode\.perform_useful_work: CID of uploaded solution: (\S+)", line)
            if solution_match:
                active_solution = solution_match.group(1)
                attempt = ensure_attempt(node, active_solution)
                attempt.update(
                    {
                        "timestamp": parse_timestamp(line),
                        "problem_cid": active_problem,
                        "task": problem_to_task.get(active_problem, ""),
                        "solution_cid": active_solution,
                        "hyperparams": active_hyperparams,
                        "train_metric": active_metric,
                    }
                )
                continue

            block_match = re.search(r"PouwNode\.on_block_new: Got BlockNew: ([0-9]+) / ([0-9a-f]+)", line)
            if block_match:
                active_block_num = block_match.group(1)
                active_block_id = block_match.group(2)
                block_payloads.setdefault(
                    (node, active_block_id),
                    {
                        "node": node,
                        "block_num": active_block_num,
                        "block_id": active_block_id,
                        "solution_cid": "",
                        "problem_cid": "",
                        "hyperparams": "",
                        "payload_metric": "",
                        "objective": "",
                        "node_slot": "",
                        "valid_claim": "",
                        "accepted": False,
                    },
                )
                continue

            if not active_block_id:
                continue

            payload = block_payloads.setdefault(
                (node, active_block_id),
                {
                    "node": node,
                    "block_num": active_block_num,
                    "block_id": active_block_id,
                    "solution_cid": "",
                    "problem_cid": "",
                    "hyperparams": "",
                    "payload_metric": "",
                    "objective": "",
                    "node_slot": "",
                    "valid_claim": "",
                    "accepted": False,
                },
            )

            payload_solution = re.search(r' - solution\s+"([^"]+)"', line)
            if payload_solution:
                payload["solution_cid"] = payload_solution.group(1)
                continue

            payload_problem = re.search(r' - problem\s+"([^"]+)"', line)
            if payload_problem:
                payload["problem_cid"] = payload_problem.group(1)
                continue

            payload_hyper = re.search(r' - hyperparams\s+"(.+)"', line)
            if payload_hyper:
                payload["hyperparams"] = unquote_log_value(payload_hyper.group(1))
                continue

            payload_metric = re.search(r" - metric\s+([+-]?\d+(?:\.\d+)?)", line)
            if payload_metric:
                payload["payload_metric"] = payload_metric.group(1)
                continue

            payload_objective = re.search(r' - objective\s+"([^"]*)"', line)
            if payload_objective:
                payload["objective"] = payload_objective.group(1)
                continue

            payload_node_slot = re.search(r" - node_slot\s+(\d+)", line)
            if payload_node_slot:
                payload["node_slot"] = payload_node_slot.group(1)
                continue

            payload_valid = re.search(r" - valid\s+(true|false)", line)
            if payload_valid:
                payload["valid_claim"] = payload_valid.group(1)
                continue

            commit_match = re.search(r"PouwNode\.on_block_commit: Got BlockCommit: ([0-9a-f]+)", line)
            if commit_match:
                committed_block = commit_match.group(1)
                key = (node, committed_block)
                if key in block_payloads:
                    block_payloads[key]["accepted"] = True
                continue

    for payload in block_payloads.values():
        solution_cid = payload.get("solution_cid")
        problem_cid = payload.get("problem_cid")
        if not solution_cid or problem_cid in ("", "PoW"):
            continue
        node = payload["node"]
        key = (node, solution_cid)
        if key in attempt_by_solution:
            attempt = attempt_by_solution[key]
            attempt["status"] = "accepted" if payload.get("accepted") else "candidate"
        else:
            attempt = {
                "node": node,
                "role": "validated",
                "status": "accepted" if payload.get("accepted") else "observed",
                "timestamp": "",
                "block_num": payload.get("block_num", ""),
                "block_id": payload.get("block_id", ""),
                "task": problem_to_task.get(problem_cid, ""),
                "problem_cid": problem_cid,
                "solution_cid": solution_cid,
                "hyperparams": payload.get("hyperparams", ""),
                "train_metric": "",
                "payload_metric": payload.get("payload_metric", ""),
                "objective": payload.get("objective", ""),
                "node_slot": payload.get("node_slot", ""),
                "valid_claim": payload.get("valid_claim", ""),
                "accepted": payload.get("accepted", False),
            }
            attempts.append(attempt)
        attempt.update(
            {
                "block_num": payload.get("block_num", ""),
                "block_id": payload.get("block_id", ""),
                "task": problem_to_task.get(problem_cid, attempt.get("task", "")),
                "problem_cid": problem_cid,
                "hyperparams": first_nonempty(attempt.get("hyperparams"), payload.get("hyperparams", "")),
                "payload_metric": payload.get("payload_metric", ""),
                "objective": payload.get("objective", ""),
                "node_slot": payload.get("node_slot", ""),
                "valid_claim": payload.get("valid_claim", ""),
                "accepted": payload.get("accepted", False),
            }
        )

    return sorted(
        attempts,
        key=lambda row: (
            row.get("task", ""),
            row.get("block_num") or "999999",
            row.get("node", ""),
            row.get("solution_cid", ""),
        ),
    )


def build_task_rows(submissions, train_metrics, test_metrics, network):
    rows = []
    for submission in submissions:
        task = submission.get("task", "")
        model_cid = submission.get("model_cid", "")
        problem_cid = submission.get("problem_cid", "")
        catalog = TASK_CATALOG.get(task, {})
        train = train_metrics.get(model_cid, {}).get("metrics", {}) if model_cid else {}
        test = test_metrics.get(model_cid, {}).get("metrics", {}) if model_cid else {}

        metric = first_nonempty(test.get("metric"), train.get("metric"), submission.get("metric"), catalog.get("metric"))
        objective = first_nonempty(
            test.get("objective"),
            train.get("objective"),
            submission.get("objective"),
            catalog.get("objective"),
            "max",
        )
        threshold = first_nonempty(
            test.get("threshold"),
            train.get("threshold"),
            submission.get("threshold"),
            catalog.get("threshold"),
        )
        threshold = float(threshold) if threshold != "" else None

        train_metric = metric_value(train)
        validator_metric = metric_value(test)
        match = bool(
            train_metric is not None
            and validator_metric is not None
            and abs(train_metric - validator_metric) < 1e-9
        )
        passed = passed_threshold(validator_metric, threshold, objective)
        score = normalized_score(validator_metric, threshold, objective)
        margin = threshold_margin(validator_metric, threshold, objective)

        if validator_metric is not None:
            status = "validated" if passed and match else "validation_failed"
        elif train_metric is not None:
            status = "trained_pending_validation"
        else:
            status = "pending"

        solution_cid = network["solution_by_problem"].get(problem_cid, "")
        rows.append(
            {
                "task": task,
                "status": status,
                "status_label": STATUS_LABELS[status],
                "model_type": first_nonempty(test.get("model_type"), train.get("model_type"), submission.get("model_type"), catalog.get("model_type")),
                "dataset": first_nonempty(test.get("dataset"), train.get("dataset"), submission.get("dataset"), catalog.get("dataset")),
                "why_selected": first_nonempty(submission.get("why_selected"), catalog.get("why_selected")),
                "problem_cid": problem_cid,
                "model_cid": model_cid,
                "solution_cid": solution_cid,
                "metric": metric,
                "objective": objective,
                "threshold": threshold,
                "epochs": first_nonempty(test.get("epochs"), train.get("epochs"), submission.get("epochs")),
                "max_epochs": first_nonempty(test.get("max_epochs"), train.get("max_epochs"), submission.get("max_epochs")),
                "stopped_epoch": first_nonempty(test.get("stopped_epoch"), train.get("stopped_epoch")),
                "threshold_epoch": first_nonempty(test.get("threshold_epoch"), train.get("threshold_epoch")),
                "threshold_reached": first_nonempty(test.get("threshold_reached"), train.get("threshold_reached")),
                "stop_reason": first_nonempty(test.get("stop_reason"), train.get("stop_reason")),
                "train_metric": train_metric,
                "validator_metric": validator_metric,
                "train_validator_match": match if validator_metric is not None else "",
                "passed_threshold": passed if validator_metric is not None else "",
                "normalized_score": score,
                "threshold_margin": margin,
                "train_time_s": train.get("train_time_s", ""),
                "validation_time_s": test.get("validation_time_s", ""),
                "model_size_bytes": train.get("model_size_bytes", ""),
                "selected_by_engine": network["selected_counts"].get(problem_cid, 0),
                "submission_file": submission.get("submission_file", ""),
                "status_note": submission.get("status_note", ""),
            }
        )
    return rows


def apply_competition_winners(rows, node_metric_rows, node_attempts):
    latest_by_task_slot = {}
    rows_by_task_model = {}
    for node_row in node_metric_rows:
        task = node_row.get("task", "")
        if not task:
            continue
        slot = node_slot(node_row.get("node"))
        if slot == 999:
            continue
        model_cid = node_row.get("model_cid", "")
        if model_cid:
            rows_by_task_model.setdefault((task, model_cid), []).append(node_row)
        key = (task, slot)
        previous = latest_by_task_slot.get(key)
        if previous is None or float(node_row.get("metrics_mtime") or 0) >= float(previous.get("metrics_mtime") or 0):
            latest_by_task_slot[key] = node_row

    accepted_by_problem = {}
    for attempt in node_attempts:
        if str(attempt.get("accepted")).lower() != "true":
            continue
        if not str(attempt.get("node_slot", "")).isdigit():
            continue
        task = attempt.get("task", "")
        problem_cid = attempt.get("problem_cid", "")
        if not task or not problem_cid:
            continue
        accepted_by_problem.setdefault((task, problem_cid), attempt)

    for row in rows:
        accepted = accepted_by_problem.get((row.get("task", ""), row.get("problem_cid", "")))
        slot = None
        node_row = None
        if accepted:
            slot = int(accepted["node_slot"])
            node_row = latest_by_task_slot.get((row.get("task", ""), slot))
        if not node_row:
            candidates = rows_by_task_model.get((row.get("task", ""), row.get("model_cid", "")), [])
            node_row = competition_winner(candidates, node_attempts)
            if node_row:
                slot = node_slot(node_row.get("node"))
        if not node_row:
            continue

        accepted = accepted or {}
        objective = first_nonempty(node_row.get("objective"), accepted.get("objective"), row.get("objective"), "max")
        threshold = to_float(first_nonempty(node_row.get("threshold"), row.get("threshold")))
        train_metric = to_float(first_nonempty(node_row.get("train_metric"), accepted.get("train_metric")))
        validator_metric = to_float(
            first_nonempty(
                node_row.get("validator_metric"),
                accepted.get("payload_metric"),
                accepted.get("train_metric"),
                node_row.get("train_metric"),
            )
        )
        match = bool(
            train_metric is not None
            and validator_metric is not None
            and abs(train_metric - validator_metric) < 1e-9
        )
        passed = passed_threshold(validator_metric, threshold, objective)
        valid_claim = str(accepted.get("valid_claim", "")).lower() != "false"
        if validator_metric is not None:
            status = "validated" if passed and valid_claim else "validation_failed"
        elif train_metric is not None:
            status = "trained_pending_validation"
        else:
            status = row.get("status", "pending")

        row.update(
            {
                "status": status,
                "status_label": STATUS_LABELS[status],
                "model_type": first_nonempty(node_row.get("model_type"), row.get("model_type")),
                "model_cid": first_nonempty(node_row.get("model_cid"), row.get("model_cid")),
                "solution_cid": first_nonempty(accepted.get("solution_cid"), row.get("solution_cid")),
                "metric": first_nonempty(node_row.get("metric"), row.get("metric")),
                "objective": objective,
                "threshold": threshold,
                "epochs": first_nonempty(node_row.get("epochs"), row.get("epochs")),
                "max_epochs": first_nonempty(node_row.get("max_epochs"), row.get("max_epochs")),
                "stopped_epoch": first_nonempty(node_row.get("stopped_epoch"), row.get("stopped_epoch")),
                "threshold_epoch": first_nonempty(node_row.get("threshold_epoch"), row.get("threshold_epoch")),
                "threshold_reached": first_nonempty(node_row.get("threshold_reached"), row.get("threshold_reached")),
                "stop_reason": first_nonempty(node_row.get("stop_reason"), row.get("stop_reason")),
                "train_metric": train_metric,
                "validator_metric": validator_metric,
                "train_validator_match": match if validator_metric is not None else "",
                "passed_threshold": passed if validator_metric is not None else "",
                "normalized_score": normalized_score(validator_metric, threshold, objective),
                "threshold_margin": threshold_margin(validator_metric, threshold, objective),
                "train_time_s": first_nonempty(node_row.get("train_time_s"), row.get("train_time_s")),
                "validation_time_s": first_nonempty(node_row.get("validation_time_s"), row.get("validation_time_s")),
                "model_size_bytes": first_nonempty(node_row.get("model_size_bytes"), row.get("model_size_bytes")),
                "status_note": f"multi-node winner: node_slot={slot}",
            }
        )
    return rows


def build_attempt_rows(train_metrics, test_metrics):
    rows = []
    all_model_cids = sorted(set(train_metrics) | set(test_metrics))
    for model_cid in all_model_cids:
        train = train_metrics.get(model_cid, {}).get("metrics", {})
        test = test_metrics.get(model_cid, {}).get("metrics", {})
        train_metric = metric_value(train)
        validator_metric = metric_value(test)
        rows.append(
            {
                "model_cid": model_cid,
                "task": first_nonempty(test.get("task"), train.get("task")),
                "model_type": first_nonempty(test.get("model_type"), train.get("model_type")),
                "metric": first_nonempty(test.get("metric"), train.get("metric")),
                "train_metric": train_metric,
                "validator_metric": validator_metric,
                "train_metrics_file": str(train_metrics.get(model_cid, {}).get("path", "")),
                "test_metrics_file": str(test_metrics.get(model_cid, {}).get("path", "")),
            }
        )
    return rows


def write_csv(path, rows, fields):
    with path.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        for row in rows:
            writer.writerow({field: row.get(field, "") for field in fields})


def write_summary(rows, attempt_rows, network, node_attempts, node_metric_rows):
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    summary_fields = [
        "task",
        "status",
        "model_type",
        "dataset",
        "why_selected",
        "problem_cid",
        "model_cid",
        "solution_cid",
        "metric",
        "objective",
        "threshold",
        "epochs",
        "max_epochs",
        "stopped_epoch",
        "threshold_epoch",
        "threshold_reached",
        "stop_reason",
        "train_metric",
        "validator_metric",
        "train_validator_match",
        "passed_threshold",
        "normalized_score",
        "threshold_margin",
        "train_time_s",
        "validation_time_s",
        "model_size_bytes",
        "selected_by_engine",
        "submission_file",
        "status_note",
    ]
    write_csv(RESULTS_DIR / "summary.csv", rows, summary_fields)
    write_json(RESULTS_DIR / "summary.json", rows)

    attempt_fields = [
        "model_cid",
        "task",
        "model_type",
        "metric",
        "train_metric",
        "validator_metric",
        "train_metrics_file",
        "test_metrics_file",
    ]
    write_csv(RESULTS_DIR / "attempts.csv", attempt_rows, attempt_fields)

    event_fields = ["timestamp", "event", "task", "problem_cid", "solution_cid", "block_num", "block_id", "message"]
    write_csv(RESULTS_DIR / "network_events.csv", network["events"], event_fields)
    block_fields = ["block_num", "block_id", "problem_cid", "task", "valid_proof"]
    write_csv(RESULTS_DIR / "network_blocks.csv", network["blocks"], block_fields)

    node_attempt_fields = [
        "node",
        "role",
        "status",
        "timestamp",
        "block_num",
        "block_id",
        "task",
        "problem_cid",
        "solution_cid",
        "hyperparams",
        "train_metric",
        "payload_metric",
        "objective",
        "node_slot",
        "valid_claim",
        "accepted",
    ]
    write_csv(RESULTS_DIR / "node_attempts.csv", node_attempts, node_attempt_fields)

    node_metric_fields = [
        "node",
        "model_cid",
        "task",
        "model_type",
        "metric",
        "objective",
        "threshold",
        "epochs",
        "max_epochs",
        "stopped_epoch",
        "threshold_epoch",
        "threshold_reached",
        "stop_reason",
        "hyperparameters",
        "train_metric",
        "validator_metric",
        "normalized_score",
        "train_time_s",
        "validation_time_s",
        "model_size_bytes",
        "metrics_mtime",
        "train_metrics_file",
        "test_metrics_file",
    ]
    write_csv(RESULTS_DIR / "node_metrics.csv", node_metric_rows, node_metric_fields)


def write_curves(rows, train_metrics):
    row_by_model = {row.get("model_cid"): row for row in rows if row.get("model_cid")}
    with (RESULTS_DIR / "curves.csv").open("w", encoding="utf-8", newline="") as handle:
        writer = csv.DictWriter(
            handle,
            fieldnames=["model_cid", "task", "step", "loss", "loss_remaining_pct", "metric"],
        )
        writer.writeheader()
        for model_cid, row in row_by_model.items():
            info = train_metrics.get(model_cid)
            if not info:
                continue
            metrics = info["metrics"]
            losses = [float(value) for value in metrics.get("loss_curve", [])]
            metric_curve = metrics.get("metric_curve", [])
            initial_loss = losses[0] if losses else None
            max_len = max(len(losses), len(metric_curve))
            for index in range(max_len):
                loss = losses[index] if index < len(losses) else ""
                loss_remaining = ""
                if initial_loss and index < len(losses):
                    loss_remaining = 100.0 * losses[index] / initial_loss
                writer.writerow(
                    {
                        "model_cid": model_cid,
                        "task": row.get("task", ""),
                        "step": index + 1,
                        "loss": loss,
                        "loss_remaining_pct": loss_remaining,
                        "metric": metric_curve[index] if index < len(metric_curve) else "",
                    }
                )


def svg_header(width, height, title, subtitle=""):
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">',
        '<rect width="100%" height="100%" fill="#ffffff"/>',
        f'<text x="28" y="36" font-family="Arial" font-size="22" font-weight="700" fill="#111827">{html.escape(title)}</text>',
    ]
    if subtitle:
        out.append(f'<text x="28" y="60" font-family="Arial" font-size="13" fill="#4b5563">{html.escape(subtitle)}</text>')
    return out


def svg_footer():
    return ["</svg>"]


def svg_text(out, x, y, text, size=12, weight="400", fill="#111827", anchor="start"):
    out.append(
        f'<text x="{x}" y="{y}" font-family="Arial" font-size="{size}" font-weight="{weight}" fill="{fill}" text-anchor="{anchor}">{html.escape(str(text))}</text>'
    )


def wrap_text(text, max_chars, max_lines=2):
    text = str(text or "")
    if len(text) <= max_chars:
        return [text]
    words = text.split()
    lines = []
    current = ""
    for word in words:
        if len(word) > max_chars:
            if current:
                lines.append(current)
                current = ""
            lines.append(word[: max_chars - 3] + "...")
            continue
        candidate = f"{current} {word}".strip()
        if len(candidate) <= max_chars:
            current = candidate
        else:
            if current:
                lines.append(current)
            current = word
    if current:
        lines.append(current)
    return lines[:max_lines]


def format_number(value, digits=4):
    if value in (None, ""):
        return ""
    value = float(value)
    if math.isclose(value, 0.0, abs_tol=1e-12):
        return "0"
    if value.is_integer():
        return str(int(value))
    if abs(value) >= 100:
        return f"{value:.1f}"
    if abs(value) >= 1:
        return f"{value:.3f}".rstrip("0").rstrip(".")
    return f"{value:.{digits}f}".rstrip("0").rstrip(".")


def write_validation_matrix_svg(path, rows, network):
    width = 1480
    row_h = 62
    top = 126
    height = top + 54 + row_h * len(rows)
    out = svg_header(
        width,
        height,
        "PoUW Task Validation Matrix",
        "Shows packaged problems, model architectures, validator metrics, thresholds, and engine selection evidence.",
    )

    total = len(rows)
    validated = sum(1 for row in rows if row["status"] == "validated")
    trained = sum(1 for row in rows if row["status"] in ("validated", "validation_failed", "trained_pending_validation"))
    arch_count = len({row["model_type"] for row in rows if row.get("model_type")})
    cards = [
        ("Validated tasks", f"{validated}/{total}"),
        ("Trained artifacts", f"{trained}/{total}"),
        ("Architectures", str(arch_count)),
        ("Useful blocks", str(network["useful_block_count"]) if network["log_available"] else "log missing"),
        ("Fallback blocks", str(network["fallback_block_count"]) if network["log_available"] else "log missing"),
    ]
    card_w = 174
    for index, (label, value) in enumerate(cards):
        x = 28 + index * (card_w + 14)
        out.append(f'<rect x="{x}" y="76" width="{card_w}" height="42" rx="5" fill="#f3f4f6" stroke="#d1d5db"/>')
        svg_text(out, x + 12, 95, label, size=11, fill="#4b5563")
        svg_text(out, x + 12, 112, value, size=16, weight="700")

    columns = [
        ("Task", 30, 145),
        ("Architecture", 190, 315),
        ("Problem CID", 520, 160),
        ("Status", 700, 118),
        ("Metric", 845, 110),
        ("Threshold", 970, 96),
        ("Validator", 1085, 96),
        ("Pass ratio", 1205, 96),
        ("Engine evidence", 1320, 130),
    ]
    out.append(f'<rect x="24" y="{top - 30}" width="{width - 48}" height="34" fill="#111827"/>')
    for label, x, _ in columns:
        svg_text(out, x, top - 9, label, size=12, weight="700", fill="#ffffff")

    for index, row in enumerate(rows):
        y = top + 16 + index * row_h
        bg = "#ffffff" if index % 2 == 0 else "#f9fafb"
        out.append(f'<rect x="24" y="{y - 28}" width="{width - 48}" height="{row_h}" fill="{bg}" stroke="#e5e7eb"/>')
        svg_text(out, 30, y, row["task"], size=13, weight="700")
        for line_index, line in enumerate(wrap_text(row["model_type"], 42)):
            svg_text(out, 190, y + line_index * 15, line, size=12)
        svg_text(out, 520, y, short_cid(row.get("problem_cid")), size=12, fill="#374151")

        status = row["status"]
        status_color = STATUS_COLORS[status]
        out.append(f'<rect x="700" y="{y - 18}" width="112" height="24" rx="12" fill="{status_color}"/>')
        svg_text(out, 756, y - 1, row["status_label"], size=11, weight="700", fill="#ffffff", anchor="middle")

        objective = row.get("objective", "")
        metric_label = f'{row.get("metric", "")} {objective}'.strip()
        svg_text(out, 845, y, metric_label, size=12)
        svg_text(out, 970, y, format_number(row.get("threshold")), size=12)
        svg_text(out, 1085, y, format_number(row.get("validator_metric")), size=12, weight="700")
        svg_text(out, 1205, y, format_number(row.get("normalized_score")), size=12, weight="700")

        evidence = "not selected"
        if row.get("selected_by_engine"):
            evidence = f'selected {row["selected_by_engine"]}x'
        if row.get("solution_cid"):
            evidence = f'solution {short_cid(row["solution_cid"])}'
        svg_text(out, 1320, y, evidence, size=12, fill="#374151")

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_normalized_score_svg(path, rows):
    width = 1180
    height = 500
    margin_left = 95
    margin_right = 40
    margin_top = 90
    margin_bottom = 120
    plot_w = width - margin_left - margin_right
    plot_h = height - margin_top - margin_bottom

    scores = [float(row["normalized_score"]) for row in rows if row.get("normalized_score") is not None]
    max_value = max([1.2] + scores)
    max_value = min(max_value, 3.0)
    group_w = plot_w / max(1, len(rows))
    bar_w = group_w * 0.52

    out = svg_header(
        width,
        height,
        "Validator Score Relative to Required Threshold",
        "Different metrics are normalized: value >= 1 means the validator metric passed the task threshold.",
    )
    axis_bottom = margin_top + plot_h
    out.append(f'<line x1="{margin_left}" y1="{margin_top}" x2="{margin_left}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{margin_left}" y1="{axis_bottom}" x2="{margin_left + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    threshold_y = axis_bottom - (1.0 / max_value) * plot_h
    out.append(f'<line x1="{margin_left}" y1="{threshold_y:.1f}" x2="{margin_left + plot_w}" y2="{threshold_y:.1f}" stroke="#b45309" stroke-dasharray="6 5"/>')
    svg_text(out, margin_left + plot_w - 5, threshold_y - 7, "pass threshold", size=11, fill="#92400e", anchor="end")
    svg_text(out, 22, margin_top + plot_h / 2, "pass ratio", size=12, fill="#111827")

    for index, row in enumerate(rows):
        score = row.get("normalized_score")
        value = min(float(score), max_value) if score is not None else 0.0
        x = margin_left + index * group_w + (group_w - bar_w) / 2
        bar_h = (value / max_value) * plot_h
        y = axis_bottom - bar_h
        color = STATUS_COLORS[row["status"]]
        out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{bar_w:.1f}" height="{bar_h:.1f}" fill="{color}"/>')
        label = format_number(score) if score is not None else "pending"
        svg_text(out, x + bar_w / 2, y - 7, label, size=11, weight="700", anchor="middle")
        metric_line = f'{row.get("metric", "")}: {format_number(row.get("validator_metric")) or "-"}'
        svg_text(out, x + bar_w / 2, axis_bottom + 24, row["task"], size=12, weight="700", anchor="middle")
        svg_text(out, x + bar_w / 2, axis_bottom + 42, metric_line, size=11, fill="#4b5563", anchor="middle")
        svg_text(out, x + bar_w / 2, axis_bottom + 58, f'threshold {format_number(row.get("threshold"))}', size=11, fill="#4b5563", anchor="middle")

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_evaluation_summary_svg(path, rows):
    width = 1500
    height = 760
    out = svg_header(
        width,
        height,
        "Evaluation Workloads and Validation Outcome",
        "A compact figure for the evaluation section: model diversity, reason for selection, metric threshold, and validator result.",
    )

    total = len(rows)
    validated = sum(1 for row in rows if row["status"] == "validated")
    trained = sum(1 for row in rows if row["status"] in ("validated", "validation_failed", "trained_pending_validation"))
    model_types = [row["model_type"] for row in rows if row.get("model_type")]
    stats = [
        ("Submitted tasks", str(total)),
        ("Model families", str(len(set(model_types)))),
        ("Validated", f"{validated}/{total}"),
        ("Training outputs", f"{trained}/{total}"),
    ]
    card_w = 190
    for index, (label, value) in enumerate(stats):
        x = 34 + index * (card_w + 16)
        out.append(f'<rect x="{x}" y="78" width="{card_w}" height="54" rx="6" fill="#f3f4f6" stroke="#d1d5db"/>')
        svg_text(out, x + 14, 101, label, size=12, fill="#4b5563")
        svg_text(out, x + 14, 124, value, size=20, weight="700")

    # Left side: model choice table.
    table_x = 34
    table_y = 174
    table_w = 890
    row_h = 92
    out.append(f'<rect x="{table_x}" y="{table_y}" width="{table_w}" height="38" fill="#111827"/>')
    headers = [("Task", 18), ("Model type", 160), ("Why this model is included", 390), ("Result", 750)]
    for label, offset in headers:
        svg_text(out, table_x + offset, table_y + 25, label, size=12, weight="700", fill="#ffffff")

    for index, row in enumerate(rows):
        y = table_y + 38 + index * row_h
        bg = "#ffffff" if index % 2 == 0 else "#f9fafb"
        out.append(f'<rect x="{table_x}" y="{y}" width="{table_w}" height="{row_h}" fill="{bg}" stroke="#e5e7eb"/>')
        svg_text(out, table_x + 18, y + 28, row["task"], size=13, weight="700")
        for line_index, line in enumerate(wrap_text(row["model_type"], 28)):
            svg_text(out, table_x + 160, y + 28 + line_index * 16, line, size=12)
        for line_index, line in enumerate(wrap_text(row.get("why_selected", ""), 48)):
            svg_text(out, table_x + 390, y + 28 + line_index * 16, line, size=12, fill="#374151")
        status_color = STATUS_COLORS[row["status"]]
        out.append(f'<rect x="{table_x + 750}" y="{y + 18}" width="116" height="26" rx="13" fill="{status_color}"/>')
        svg_text(out, table_x + 808, y + 36, row["status_label"], size=11, weight="700", fill="#ffffff", anchor="middle")
        metric = row.get("metric", "")
        objective = row.get("objective", "")
        validator = format_number(row.get("validator_metric")) or "pending"
        threshold = format_number(row.get("threshold"))
        svg_text(out, table_x + 750, y + 66, f"{metric} {objective}: {validator} / {threshold}", size=11, fill="#4b5563")

    # Right side: normalized validation bars.
    chart_x = 975
    chart_y = 174
    chart_w = 470
    chart_h = 390
    out.append(f'<rect x="{chart_x}" y="{chart_y}" width="{chart_w}" height="{chart_h}" fill="#ffffff" stroke="#d1d5db"/>')
    svg_text(out, chart_x + 22, chart_y + 32, "Validator score vs threshold", size=15, weight="700")
    svg_text(out, chart_x + 22, chart_y + 52, "pass ratio >= 1 means accepted", size=11, fill="#4b5563")

    margin_left = 62
    margin_bottom = 76
    margin_top = 78
    plot_w = chart_w - margin_left - 26
    plot_h = chart_h - margin_top - margin_bottom
    axis_x = chart_x + margin_left
    axis_y = chart_y + margin_top
    axis_bottom = axis_y + plot_h
    scores = [float(row["normalized_score"]) for row in rows if row.get("normalized_score") is not None]
    max_value = max([1.2] + scores)
    max_value = min(max_value, 2.0)
    out.append(f'<line x1="{axis_x}" y1="{axis_y}" x2="{axis_x}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{axis_x}" y1="{axis_bottom}" x2="{axis_x + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    threshold_y = axis_bottom - (1.0 / max_value) * plot_h
    out.append(f'<line x1="{axis_x}" y1="{threshold_y:.1f}" x2="{axis_x + plot_w}" y2="{threshold_y:.1f}" stroke="#b45309" stroke-dasharray="5 4"/>')
    svg_text(out, axis_x + plot_w - 4, threshold_y - 7, "threshold", size=10, fill="#92400e", anchor="end")

    group_w = plot_w / max(1, len(rows))
    bar_w = group_w * 0.50
    for index, row in enumerate(rows):
        score = row.get("normalized_score")
        value = min(float(score), max_value) if score is not None else 0.0
        x = axis_x + index * group_w + (group_w - bar_w) / 2
        bar_h = (value / max_value) * plot_h
        y = axis_bottom - bar_h
        color = STATUS_COLORS[row["status"]]
        out.append(f'<rect x="{x:.1f}" y="{y:.1f}" width="{bar_w:.1f}" height="{bar_h:.1f}" fill="{color}"/>')
        svg_text(out, x + bar_w / 2, y - 7, format_number(score) if score is not None else "-", size=10, weight="700", anchor="middle")
        for line_index, line in enumerate(wrap_text(row["task"], 12)):
            svg_text(out, x + bar_w / 2, axis_bottom + 20 + line_index * 13, line, size=10, anchor="middle")

    note_y = 610
    svg_text(out, 975, note_y, "How to read this figure", size=15, weight="700")
    notes = [
        "The workloads are intentionally lightweight and deterministic so that a validator can reproduce the result.",
        "The threshold is task-specific: accuracy is maximized, while RMSE in ridge regression is minimized.",
        "A validated row means training and validator output matched and the task-specific threshold was satisfied.",
    ]
    for index, note in enumerate(notes):
        svg_text(out, 975, note_y + 28 + index * 24, f"- {note}", size=12, fill="#374151")

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_runtime_svg(path, rows):
    width = 1180
    height = 500
    margin_left = 95
    margin_right = 40
    margin_top = 90
    margin_bottom = 120
    plot_w = width - margin_left - margin_right
    plot_h = height - margin_top - margin_bottom

    raw_values = []
    for row in rows:
        for field in ("train_time_s", "validation_time_s"):
            value = row.get(field)
            if value != "":
                raw_values.append(float(value))
    multiplier = 1000.0 if raw_values and max(raw_values) < 1 else 1.0
    unit = "ms" if multiplier == 1000.0 else "s"
    values = [value * multiplier for value in raw_values]
    max_value = max(values) if values else 1.0
    max_value = max(max_value, 1.0)
    group_w = plot_w / max(1, len(rows))
    bar_w = group_w * 0.22

    out = svg_header(
        width,
        height,
        "Task Script Runtime",
        "Measured inside each model container; this is not full Docker/IPFS/Sawtooth block time.",
    )
    axis_bottom = margin_top + plot_h
    out.append(f'<line x1="{margin_left}" y1="{margin_top}" x2="{margin_left}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{margin_left}" y1="{axis_bottom}" x2="{margin_left + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    svg_text(out, 24, margin_top + plot_h / 2, unit, size=12)
    out.append('<rect x="920" y="36" width="14" height="14" fill="#2563eb"/><text x="942" y="48" font-family="Arial" font-size="12">train</text>')
    out.append('<rect x="990" y="36" width="14" height="14" fill="#c05621"/><text x="1012" y="48" font-family="Arial" font-size="12">validation</text>')

    for index, row in enumerate(rows):
        train = row.get("train_time_s")
        valid = row.get("validation_time_s")
        x0 = margin_left + index * group_w + group_w * 0.26
        for offset, value, color in [
            (0, train, "#2563eb"),
            (bar_w * 1.25, valid, "#c05621"),
        ]:
            if value == "":
                continue
            plot_value = float(value) * multiplier
            bar_h = (plot_value / max_value) * plot_h
            y = axis_bottom - bar_h
            out.append(f'<rect x="{x0 + offset:.1f}" y="{y:.1f}" width="{bar_w:.1f}" height="{bar_h:.1f}" fill="{color}"/>')
            svg_text(out, x0 + offset + bar_w / 2, y - 7, format_number(plot_value, digits=2), size=10, anchor="middle")
        svg_text(out, x0 + bar_w, axis_bottom + 24, row["task"], size=12, weight="700", anchor="middle")
        svg_text(out, x0 + bar_w, axis_bottom + 42, row["status_label"], size=11, fill="#4b5563", anchor="middle")

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_loss_svg(path, rows, train_metrics):
    width = 1180
    height = 540
    margin_left = 90
    margin_right = 250
    margin_top = 85
    margin_bottom = 70
    plot_w = width - margin_left - margin_right
    plot_h = height - margin_top - margin_bottom
    colors = ["#2563eb", "#c05621", "#2f855a", "#6b46c1", "#111827"]
    row_by_model = {row.get("model_cid"): row for row in rows if row.get("model_cid")}

    series = []
    for model_cid, row in row_by_model.items():
        info = train_metrics.get(model_cid)
        if not info:
            continue
        losses = [float(value) for value in info["metrics"].get("loss_curve", [])]
        if losses and losses[0] != 0:
            normalized = [100.0 * value / losses[0] for value in losses]
            series.append((row["task"], normalized))

    out = svg_header(
        width,
        height,
        "Training Progress",
        "Loss remaining as percent of the initial loss; lower is better and curves are comparable across tasks.",
    )
    axis_bottom = margin_top + plot_h
    out.append(f'<line x1="{margin_left}" y1="{margin_top}" x2="{margin_left}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{margin_left}" y1="{axis_bottom}" x2="{margin_left + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    svg_text(out, 16, margin_top + plot_h / 2, "loss remaining (%)", size=12)
    svg_text(out, margin_left + plot_w / 2, height - 26, "training progress (% of epochs)", size=12, anchor="middle")

    for pct in [100, 75, 50, 25, 0]:
        y = margin_top + plot_h - (pct / 100) * plot_h
        out.append(f'<line x1="{margin_left}" y1="{y:.1f}" x2="{margin_left + plot_w}" y2="{y:.1f}" stroke="#e5e7eb"/>')
        svg_text(out, margin_left - 12, y + 4, str(pct), size=10, fill="#4b5563", anchor="end")

    max_len = max((len(values) for _, values in series), default=1)
    for index, (task, values) in enumerate(series):
        color = colors[index % len(colors)]
        points = []
        for step, value in enumerate(values):
            x = margin_left + (step / max(1, max_len - 1)) * plot_w
            value = max(0.0, min(100.0, value))
            y = margin_top + plot_h - (value / 100.0) * plot_h
            points.append(f"{x:.1f},{y:.1f}")
        out.append(f'<polyline fill="none" stroke="{color}" stroke-width="2.5" points="{" ".join(points)}"/>')
        legend_y = margin_top + index * 24
        out.append(f'<line x1="{margin_left + plot_w + 32}" y1="{legend_y}" x2="{margin_left + plot_w + 58}" y2="{legend_y}" stroke="{color}" stroke-width="3"/>')
        svg_text(out, margin_left + plot_w + 68, legend_y + 4, task, size=12)

    if not series:
        svg_text(out, margin_left + 20, margin_top + 50, "No trained task metrics found yet.", size=14, fill="#6b7280")

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_network_svg(path, rows, network):
    width = 1280
    height = 520
    out = svg_header(
        width,
        height,
        "PoUW Network Evidence",
        "Block sequence from pouw-engine logs; useful blocks carry a submitted problem CID, fallback blocks carry PoW.",
    )
    if not network["log_available"]:
        svg_text(out, 36, 110, "No PoUW engine log was captured.", size=16, weight="700", fill="#92400e")
        svg_text(out, 36, 138, "Run python3 evaluation/collect_results.py on the host where Docker CLI is available.", size=13, fill="#4b5563")
        svg_text(out, 36, 160, "Alternative: docker logs pouw-engine-0 --tail 5000 > evaluation/results/pouw-engine.log", size=13, fill="#4b5563")
        out.extend(svg_footer())
        path.write_text("\n".join(out), encoding="utf-8")
        return

    svg_text(out, 36, 92, f'Useful proof blocks: {network["useful_block_count"]}', size=15, weight="700", fill="#2f7d4f")
    svg_text(out, 250, 92, f'Fallback PoW blocks: {network["fallback_block_count"]}', size=15, weight="700", fill="#92400e")
    svg_text(out, 490, 92, f'Parsed log events: {network["event_count"]}', size=15, weight="700")

    blocks = network["blocks"][-16:]
    x0 = 44
    y0 = 138
    block_w = 68
    gap = 10
    for index, block in enumerate(blocks):
        problem = block.get("problem_cid", "")
        task = block.get("task") or ("PoW" if problem == "PoW" else "unknown")
        color = "#2f7d4f" if problem not in ("", "PoW") else "#b7791f" if problem == "PoW" else "#9ca3af"
        x = x0 + index * (block_w + gap)
        out.append(f'<rect x="{x}" y="{y0}" width="{block_w}" height="72" rx="5" fill="{color}"/>')
        svg_text(out, x + block_w / 2, y0 + 22, f'#{block.get("block_num", "?")}', size=13, weight="700", fill="#ffffff", anchor="middle")
        svg_text(out, x + block_w / 2, y0 + 43, task[:10], size=10, fill="#ffffff", anchor="middle")
        svg_text(out, x + block_w / 2, y0 + 60, "valid" if block.get("valid_proof") else "seen", size=10, fill="#ffffff", anchor="middle")

    svg_text(out, 44, 260, "Submitted task status", size=16, weight="700")
    row_y = 292
    for row in rows:
        color = STATUS_COLORS[row["status"]]
        out.append(f'<rect x="44" y="{row_y - 15}" width="14" height="14" fill="{color}"/>')
        svg_text(out, 68, row_y - 3, row["task"], size=12, weight="700")
        evidence = "not selected"
        if row.get("selected_by_engine"):
            evidence = f'selected {row["selected_by_engine"]}x'
        if row.get("solution_cid"):
            evidence += f', solution {short_cid(row["solution_cid"])}'
        svg_text(out, 220, row_y - 3, evidence, size=12, fill="#374151")
        row_y += 28

    recent_events = [event for event in network["events"] if event["event"] in ("problem_selected", "solution_uploaded", "validator_outputs_match", "block_commit")][-8:]
    svg_text(out, 620, 260, "Recent useful events", size=16, weight="700")
    event_y = 292
    for event in recent_events:
        label = event["event"].replace("_", " ")
        task = event.get("task") or short_cid(event.get("problem_cid")) or short_cid(event.get("block_id"))
        svg_text(out, 620, event_y - 3, label, size=12, weight="700")
        svg_text(out, 800, event_y - 3, task, size=12, fill="#374151")
        event_y += 28

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_node_hyperparams_svg(path, node_attempts, node_metric_rows):
    trained = [row for row in node_attempts if row.get("role") == "trained"]
    if not trained and node_metric_rows:
        for row in node_metric_rows:
            if row.get("train_metric") in (None, ""):
                continue
            trained.append(
                {
                    "node": row.get("node", ""),
                    "role": "trained",
                    "status": "local output",
                    "task": row.get("task", ""),
                    "hyperparams": f'epochs={row.get("epochs", "")}',
                    "train_metric": row.get("train_metric", ""),
                    "payload_metric": row.get("validator_metric", ""),
                    "accepted": "",
                    "block_num": "",
                }
            )

    width = 1420
    height = 620
    margin_left = 95
    margin_right = 40
    margin_top = 110
    margin_bottom = 140
    plot_w = width - margin_left - margin_right
    plot_h = height - margin_top - margin_bottom
    out = svg_header(
        width,
        height,
        "Node Hyperparameter Competition",
        "Each PoUW node can train the same submitted problem with a different hyperparameter combination.",
    )

    if not trained:
        svg_text(out, 42, 110, "No per-node training attempts found yet.", size=16, weight="700", fill="#92400e")
        svg_text(out, 42, 140, "Run the multi-node stack and then rerun python3 -B evaluation/collect_results.py.", size=13, fill="#4b5563")
        out.extend(svg_footer())
        path.write_text("\n".join(out), encoding="utf-8")
        return

    values = []
    for row in trained:
        raw = first_nonempty(row.get("payload_metric"), row.get("train_metric"))
        if raw != "":
            values.append(float(raw))
    max_value = max(values) if values else 1.0
    if max_value <= 0:
        max_value = 1.0
    group_w = plot_w / max(1, len(trained))
    bar_w = group_w * 0.50
    axis_bottom = margin_top + plot_h
    out.append(f'<line x1="{margin_left}" y1="{margin_top}" x2="{margin_left}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{margin_left}" y1="{axis_bottom}" x2="{margin_left + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    svg_text(out, 24, margin_top + plot_h / 2, "metric", size=12)

    for index, row in enumerate(trained):
        raw_value = first_nonempty(row.get("payload_metric"), row.get("train_metric"))
        value = float(raw_value) if raw_value != "" else 0.0
        x = margin_left + index * group_w + (group_w - bar_w) / 2
        bar_h = plot_h * value / max_value
        y = axis_bottom - bar_h
        node = row.get("node", "")
        color = NODE_COLORS.get(node, "#6b7280")
        if str(row.get("accepted")).lower() == "true":
            stroke = "#111827"
            stroke_w = 2.5
        else:
            stroke = "#d1d5db"
            stroke_w = 1
        out.append(
            f'<rect x="{x:.1f}" y="{y:.1f}" width="{bar_w:.1f}" height="{bar_h:.1f}" fill="{color}" stroke="{stroke}" stroke-width="{stroke_w}"/>'
        )
        svg_text(out, x + bar_w / 2, y - 7, format_number(value), size=11, weight="700", anchor="middle")
        label_lines = [
            row.get("task", ""),
            node.replace("pouw-engine-", "node-"),
            str(row.get("hyperparams", "")).replace("[", "").replace("]", ""),
        ]
        for line_index, label in enumerate(label_lines):
            svg_text(out, x + bar_w / 2, axis_bottom + 22 + line_index * 15, label[:26], size=10, anchor="middle", fill="#111827" if line_index == 0 else "#4b5563")
        status = "accepted" if str(row.get("accepted")).lower() == "true" else row.get("status", "candidate")
        svg_text(out, x + bar_w / 2, axis_bottom + 72, status, size=10, anchor="middle", fill="#4b5563")

    legend_x = 44
    legend_y = 78
    for index, node in enumerate(sorted({row.get("node", "") for row in trained if row.get("node")})):
        x = legend_x + index * 150
        out.append(f'<rect x="{x}" y="{legend_y}" width="14" height="14" fill="{NODE_COLORS.get(node, "#6b7280")}"/>')
        svg_text(out, x + 22, legend_y + 12, node.replace("pouw-engine-", "node-"), size=12)
    svg_text(out, width - 340, 90, "Black outline = accepted block payload", size=12, fill="#374151")

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_node_training_curves_svg(path, node_metric_rows, train_by_node):
    series = []
    for row in node_metric_rows:
        node = row.get("node", "")
        model_cid = row.get("model_cid", "")
        info = train_by_node.get(node, {}).get(model_cid)
        if not info:
            continue
        losses = [float(value) for value in info["metrics"].get("loss_curve", [])]
        if not losses or losses[0] == 0:
            continue
        normalized = [100.0 * value / losses[0] for value in losses]
        label = f'{node.replace("pouw-engine-", "node-")} {row.get("task", "")} e={row.get("epochs", "")}'
        series.append((node, label, normalized))

    width = 1280
    height = 560
    margin_left = 92
    margin_right = 300
    margin_top = 90
    margin_bottom = 70
    plot_w = width - margin_left - margin_right
    plot_h = height - margin_top - margin_bottom
    out = svg_header(
        width,
        height,
        "Per-node Training Curves",
        "Loss remaining relative to the initial loss for each node output; lower is better.",
    )
    axis_bottom = margin_top + plot_h
    out.append(f'<line x1="{margin_left}" y1="{margin_top}" x2="{margin_left}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{margin_left}" y1="{axis_bottom}" x2="{margin_left + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    svg_text(out, 18, margin_top + plot_h / 2, "loss remaining (%)", size=12)
    svg_text(out, margin_left + plot_w / 2, height - 26, "training progress (% of epochs)", size=12, anchor="middle")

    for pct in [100, 75, 50, 25, 0]:
        y = margin_top + plot_h - (pct / 100) * plot_h
        out.append(f'<line x1="{margin_left}" y1="{y:.1f}" x2="{margin_left + plot_w}" y2="{y:.1f}" stroke="#e5e7eb"/>')
        svg_text(out, margin_left - 12, y + 4, str(pct), size=10, fill="#4b5563", anchor="end")

    if not series:
        svg_text(out, margin_left + 20, margin_top + 50, "No per-node metric files found yet.", size=14, fill="#6b7280")
        out.extend(svg_footer())
        path.write_text("\n".join(out), encoding="utf-8")
        return

    max_len = max(len(values) for _, _, values in series)
    for index, (node, label, values) in enumerate(series[:10]):
        base_color = NODE_COLORS.get(node, "#6b7280")
        points = []
        for step, value in enumerate(values):
            x = margin_left + (step / max(1, max_len - 1)) * plot_w
            y = margin_top + plot_h - (max(0.0, min(100.0, value)) / 100.0) * plot_h
            points.append(f"{x:.1f},{y:.1f}")
        dash = "" if index % 2 == 0 else ' stroke-dasharray="7 5"'
        out.append(f'<polyline fill="none" stroke="{base_color}" stroke-width="2.5"{dash} points="{" ".join(points)}"/>')
        legend_y = margin_top + index * 24
        out.append(f'<line x1="{margin_left + plot_w + 32}" y1="{legend_y}" x2="{margin_left + plot_w + 58}" y2="{legend_y}" stroke="{base_color}" stroke-width="3"{dash}/>')
        svg_text(out, margin_left + plot_w + 68, legend_y + 4, label[:36], size=12)

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def node_slot(node):
    match = re.search(r"(\d+)$", str(node or ""))
    return int(match.group(1)) if match else 999


def miner_name(node):
    slot = node_slot(node)
    if slot < 26:
        return f"Miner {chr(ord('A') + slot)}"
    return f"Miner {slot + 1}"


def format_hyperparameters(raw):
    if not raw:
        return ""
    if isinstance(raw, dict):
        values = raw
    else:
        try:
            values = json.loads(str(raw))
        except json.JSONDecodeError:
            return str(raw).replace("{", "").replace("}", "").replace('"', "")
    if isinstance(values, list) and len(values) == 1 and isinstance(values[0], dict):
        values = values[0]
    if isinstance(values, dict):
        return ", ".join(f"{key}={format_number(value)}" for key, value in sorted(values.items()))
    if isinstance(values, list):
        return ", ".join(format_number(value) for value in values)
    return str(values)


def format_stop_reason(value):
    value = str(value or "").strip()
    labels = {
        "threshold_reached": "threshold reached",
        "stopped_by_winner": "stopped by winner",
        "max_epochs": "max epochs",
        "running": "running",
    }
    return labels.get(value, value.replace("_", " "))


def select_competition_rows(node_metric_rows):
    latest_by_task_model_node = {}
    for row in node_metric_rows:
        if not row.get("task") or row.get("train_metric") is None:
            continue
        if node_slot(row.get("node")) == 999:
            continue
        if not row.get("model_cid"):
            continue
        key = (row["task"], row["model_cid"], row["node"])
        previous = latest_by_task_model_node.get(key)
        if previous is None or float(row.get("metrics_mtime") or 0) >= float(previous.get("metrics_mtime") or 0):
            latest_by_task_model_node[key] = row

    by_task_model = {}
    for (task, model_cid, _), row in latest_by_task_model_node.items():
        by_task_model.setdefault((task, model_cid), []).append(row)
    if not by_task_model:
        return []

    (_, _), rows = max(
        by_task_model.items(),
        key=lambda item: (
            item[0][0] == "mlp-classifier",
            max(float(row.get("metrics_mtime") or 0) for row in item[1]),
            len(item[1]),
        ),
    )
    return sorted(rows, key=lambda row: node_slot(row.get("node")))


def competition_winner(rows, node_attempts):
    if not rows:
        return None
    task = rows[0].get("task", "")
    accepted_slots = [
        int(attempt["node_slot"])
        for attempt in node_attempts
        if attempt.get("task") == task
        and str(attempt.get("accepted")).lower() == "true"
        and str(attempt.get("node_slot", "")).isdigit()
    ]
    if accepted_slots:
        accepted_slot = accepted_slots[0]
        for row in rows:
            if node_slot(row.get("node")) == accepted_slot:
                return row

    objective = rows[0].get("objective", "max")
    candidates = [
        row for row in rows
        if first_nonempty(row.get("validator_metric"), row.get("train_metric")) != ""
    ]
    if not candidates:
        return None
    threshold = to_float(rows[0].get("threshold"))
    threshold_candidates = []
    for row in candidates:
        threshold_epoch = first_nonempty(row.get("threshold_epoch"), "")
        value = to_float(first_nonempty(row.get("validator_metric"), row.get("train_metric")))
        if threshold_epoch == "" or not passed_threshold(value, threshold, objective):
            continue
        threshold_candidates.append(row)

    if threshold_candidates:
        return sorted(
            threshold_candidates,
            key=lambda row: (
                int(float(first_nonempty(row.get("threshold_epoch"), row.get("stopped_epoch"), row.get("epochs"), 999999))),
                node_slot(row.get("node")),
            ),
        )[0]

    reverse = objective != "min"
    return sorted(
        candidates,
        key=lambda row: float(first_nonempty(row.get("validator_metric"), row.get("train_metric"))),
        reverse=reverse,
    )[0]


def node_curve(row, train_by_node, curve_name):
    info = train_by_node.get(row.get("node", ""), {}).get(row.get("model_cid", ""))
    if not info:
        return []
    return [float(value) for value in info["metrics"].get(curve_name, [])]


def write_miner_curves_csv(path, rows, train_by_node):
    fields = [
        "task",
        "node",
        "miner",
        "model_cid",
        "epoch",
        "loss",
        "validation_metric",
        "stop_reason",
        "hyperparameters",
        "train_time_s",
    ]
    output = []
    for row in rows:
        losses = node_curve(row, train_by_node, "loss_curve")
        metrics = node_curve(row, train_by_node, "metric_curve")
        for index in range(max(len(losses), len(metrics))):
            output.append(
                {
                    "task": row.get("task", ""),
                    "node": row.get("node", ""),
                    "miner": miner_name(row.get("node")),
                    "model_cid": row.get("model_cid", ""),
                    "epoch": index + 1,
                    "loss": losses[index] if index < len(losses) else "",
                    "validation_metric": metrics[index] if index < len(metrics) else "",
                    "stop_reason": row.get("stop_reason", ""),
                    "hyperparameters": row.get("hyperparameters", ""),
                    "train_time_s": row.get("train_time_s", ""),
                }
            )
    write_csv(path, output, fields)


def draw_empty_competition(path, title):
    out = svg_header(
        1400,
        520,
        title,
        "The figure is generated only from per-node metrics.json files.",
    )
    svg_text(out, 44, 130, "No multi-node training data found.", size=17, weight="700", fill="#92400e")
    svg_text(out, 44, 162, "Run the four-node workload and execute python3 -B evaluation/collect_results.py again.", size=13, fill="#4b5563")
    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_miner_final_summary_svg(path, rows, node_attempts):
    if not rows:
        draw_empty_competition(path, "Final Result Summary")
        return

    width = 1580
    height = 850
    margin_left = 95
    margin_top = 105
    plot_w = 980
    plot_h = 470
    side_x = 1120
    side_w = 420
    axis_bottom = margin_top + plot_h
    task = rows[0].get("task", "")
    metric = rows[0].get("metric", "metric")
    objective = rows[0].get("objective", "max")
    threshold = rows[0].get("threshold")
    winner = competition_winner(rows, node_attempts)
    final_values = [
        float(first_nonempty(row.get("validator_metric"), row.get("train_metric")))
        for row in rows
    ]
    times = [float(row.get("train_time_s") or 0) for row in rows]
    max_time = max(times) if times else 1.0
    max_time = max_time or 1.0
    axis_max = max([1.0] + final_values + ([float(threshold)] if threshold is not None else []))
    axis_max *= 1.08

    out = svg_header(
        width,
        height,
        "Final Result Summary",
        f"Real validator metrics and measured training time for {task}; winner is the first validated block that satisfies the threshold.",
    )
    out.append(f'<line x1="{margin_left}" y1="{margin_top}" x2="{margin_left}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{margin_left}" y1="{axis_bottom}" x2="{margin_left + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    for index in range(6):
        value = axis_max * index / 5
        y = axis_bottom - (value / axis_max) * plot_h
        out.append(f'<line x1="{margin_left}" y1="{y:.1f}" x2="{margin_left + plot_w}" y2="{y:.1f}" stroke="#e5e7eb"/>')
        svg_text(out, margin_left - 12, y + 4, format_number(value, 3), size=11, fill="#4b5563", anchor="end")
    svg_text(out, 24, margin_top + plot_h / 2, f"{metric} / normalized time", size=13)

    if threshold is not None:
        threshold_y = axis_bottom - (float(threshold) / axis_max) * plot_h
        out.append(f'<line x1="{margin_left}" y1="{threshold_y:.1f}" x2="{margin_left + plot_w}" y2="{threshold_y:.1f}" stroke="#2563eb" stroke-dasharray="8 6"/>')
        svg_text(out, margin_left + plot_w - 8, threshold_y - 8, f"threshold {format_number(threshold)}", size=11, fill="#1d4ed8", anchor="end")

    group_w = plot_w / len(rows)
    bar_w = min(78, group_w * 0.28)
    for index, row in enumerate(rows):
        center = margin_left + group_w * (index + 0.5)
        metric_value_raw = float(first_nonempty(row.get("validator_metric"), row.get("train_metric")))
        normalized_time = float(row.get("train_time_s") or 0) / max_time
        metric_h = metric_value_raw / axis_max * plot_h
        time_h = normalized_time / axis_max * plot_h
        metric_x = center - bar_w - 4
        time_x = center + 4
        out.append(f'<rect x="{metric_x:.1f}" y="{axis_bottom - metric_h:.1f}" width="{bar_w:.1f}" height="{metric_h:.1f}" fill="#2171b5"/>')
        out.append(f'<rect x="{time_x:.1f}" y="{axis_bottom - time_h:.1f}" width="{bar_w:.1f}" height="{time_h:.1f}" fill="#f97316"/>')
        svg_text(out, metric_x + bar_w / 2, axis_bottom - metric_h - 9, format_number(metric_value_raw), size=12, weight="700", anchor="middle")
        elapsed = float(row.get("train_time_s") or 0)
        elapsed_label = f"{elapsed * 1000:.2f} ms" if elapsed < 1 else f"{elapsed:.2f} s"
        svg_text(out, time_x + bar_w / 2, axis_bottom - time_h - 9, elapsed_label, size=11, weight="700", anchor="middle")
        svg_text(out, center, axis_bottom + 30, miner_name(row.get("node")), size=14, weight="700", anchor="middle")
        svg_text(out, center, axis_bottom + 50, row.get("node", ""), size=10, fill="#6b7280", anchor="middle")

    legend_y = axis_bottom + 84
    out.append(f'<rect x="{margin_left + 210}" y="{legend_y}" width="18" height="18" fill="#2171b5"/>')
    svg_text(out, margin_left + 238, legend_y + 14, f"Final validation {metric}", size=12)
    out.append(f'<rect x="{margin_left + 510}" y="{legend_y}" width="18" height="18" fill="#f97316"/>')
    svg_text(out, margin_left + 538, legend_y + 14, "Training time / maximum time", size=12)

    svg_text(out, side_x, 92, "Hyperparameters per miner", size=17, weight="700")
    panel_h = 128
    for index, row in enumerate(rows):
        y = 112 + index * (panel_h + 8)
        color = NODE_COLORS.get(row.get("node"), "#6b7280")
        out.append(f'<rect x="{side_x}" y="{y}" width="{side_w}" height="{panel_h}" fill="#ffffff" stroke="#9ca3af"/>')
        svg_text(out, side_x + 16, y + 28, miner_name(row.get("node")), size=15, weight="700", fill=color)
        parameters = format_hyperparameters(row.get("hyperparameters"))
        for line_index, line in enumerate(wrap_text(parameters, 52, max_lines=2)):
            svg_text(out, side_x + 18, y + 55 + line_index * 20, line, size=12)
        status = format_stop_reason(row.get("stop_reason"))
        if status:
            svg_text(out, side_x + 18, y + 100, f"stop: {status}, epoch {row.get('stopped_epoch')}", size=11, fill="#111827")
        svg_text(out, side_x + 18, y + 119, f"model CID: {short_cid(row.get('model_cid'))}", size=10, fill="#6b7280")

    box_y = 705
    out.append(f'<rect x="54" y="{box_y}" width="{width - 108}" height="95" rx="6" fill="#f8fafc" stroke="#2563eb" stroke-width="2"/>')
    svg_text(out, 78, box_y + 30, f"Threshold: {format_number(threshold)} ({objective})", size=14, weight="700")
    if winner:
        winner_value = first_nonempty(winner.get("validator_metric"), winner.get("train_metric"))
        threshold_epoch = first_nonempty(winner.get("threshold_epoch"), winner.get("stopped_epoch"), winner.get("epochs"))
        epoch_suffix = f" at epoch {threshold_epoch}" if threshold_epoch != "" else ""
        svg_text(
            out,
            78,
            box_y + 62,
            f"Winner: {miner_name(winner.get('node'))} first satisfied the threshold{epoch_suffix}; validated {metric}={format_number(winner_value)}.",
            size=15,
            weight="700",
            fill="#1d4ed8",
        )
    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_miner_validation_curves_svg(path, rows, train_by_node, node_attempts):
    if not rows:
        draw_empty_competition(path, "Validation Metric by Miner")
        return

    series = [(row, node_curve(row, train_by_node, "metric_curve")) for row in rows]
    series = [(row, values) for row, values in series if values]
    if not series:
        draw_empty_competition(path, "Validation Metric by Miner")
        return

    width = 1500
    height = 760
    margin_left = 100
    margin_top = 95
    margin_right = 360
    margin_bottom = 90
    plot_w = width - margin_left - margin_right
    plot_h = height - margin_top - margin_bottom
    axis_bottom = margin_top + plot_h
    metric = rows[0].get("metric", "metric")
    objective = rows[0].get("objective", "max")
    threshold = rows[0].get("threshold")
    winner = competition_winner(rows, node_attempts)
    all_values = [value for _, values in series for value in values]
    values_for_axis = all_values + ([float(threshold)] if threshold is not None else [])
    if str(metric).lower() == "accuracy":
        data_min = min(values_for_axis)
        y_min = 0.0 if data_min < 0.50 else max(0.0, data_min - 0.05)
        y_max = 1.00
    else:
        y_min = min(values_for_axis)
        y_max = max(values_for_axis)
        padding = max((y_max - y_min) * 0.18, 0.02)
        y_min = max(0.0, y_min - padding)
        y_max += padding
        if 0.0 <= y_min <= 1.0 and y_max <= 1.2:
            y_max = min(1.0, y_max)
            if y_max - y_min < 0.10:
                y_min = max(0.0, y_min - 0.05)
                y_max = min(1.0, y_max + 0.05)
    max_epoch = max(len(values) for _, values in series)

    out = svg_header(
        width,
        height,
        f"Validation {metric.title()} by Miner",
        f"Real per-epoch values recorded during {rows[0].get('task', '')} training.",
    )
    out.append(f'<line x1="{margin_left}" y1="{margin_top}" x2="{margin_left}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{margin_left}" y1="{axis_bottom}" x2="{margin_left + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    for index in range(6):
        value = y_min + (y_max - y_min) * index / 5
        y = axis_bottom - (value - y_min) / (y_max - y_min) * plot_h
        out.append(f'<line x1="{margin_left}" y1="{y:.1f}" x2="{margin_left + plot_w}" y2="{y:.1f}" stroke="#e5e7eb"/>')
        svg_text(out, margin_left - 12, y + 4, format_number(value, 3), size=11, fill="#4b5563", anchor="end")
    for epoch in range(1, max_epoch + 1, max(1, max_epoch // 10)):
        x = margin_left + (epoch - 1) / max(1, max_epoch - 1) * plot_w
        out.append(f'<line x1="{x:.1f}" y1="{margin_top}" x2="{x:.1f}" y2="{axis_bottom}" stroke="#f3f4f6"/>')
        svg_text(out, x, axis_bottom + 24, epoch, size=10, fill="#4b5563", anchor="middle")
    svg_text(out, 24, margin_top + plot_h / 2, f"validation {metric}", size=13)
    svg_text(out, margin_left + plot_w / 2, height - 28, "epoch", size=13, anchor="middle")

    if threshold is not None:
        threshold_y = axis_bottom - (float(threshold) - y_min) / (y_max - y_min) * plot_h
        out.append(f'<line x1="{margin_left}" y1="{threshold_y:.1f}" x2="{margin_left + plot_w}" y2="{threshold_y:.1f}" stroke="#2563eb" stroke-dasharray="8 6"/>')

    winner_crossing = None
    if winner:
        raw_crossing = first_nonempty(winner.get("threshold_epoch"), winner.get("stopped_epoch"))
        if raw_crossing != "":
            winner_crossing = int(float(raw_crossing))
        else:
            winner_values = node_curve(winner, train_by_node, "metric_curve")
            if threshold is not None:
                for index, value in enumerate(winner_values):
                    if passed_threshold(value, float(threshold), objective):
                        winner_crossing = index + 1
                        break

    if winner_crossing is not None and max_epoch > 1:
        winner_x = margin_left + (winner_crossing - 1) / max(1, max_epoch - 1) * plot_w
        out.append(f'<line x1="{winner_x:.1f}" y1="{margin_top}" x2="{winner_x:.1f}" y2="{axis_bottom}" stroke="#111827" stroke-dasharray="4 5"/>')
        svg_text(out, winner_x + 8, margin_top + 18, f"winner threshold epoch {winner_crossing}", size=11, weight="700")

    for series_index, (row, values) in enumerate(series):
        color = NODE_COLORS.get(row.get("node"), "#6b7280")
        points = []
        for index, value in enumerate(values):
            x = margin_left + index / max(1, max_epoch - 1) * plot_w
            y = axis_bottom - (value - y_min) / (y_max - y_min) * plot_h
            points.append(f"{x:.1f},{y:.1f}")
        out.append(f'<polyline fill="none" stroke="{color}" stroke-width="3" points="{" ".join(points)}"/>')
        point_step = max(1, len(values) // 18)
        for index in range(0, len(values), point_step):
            x, y = points[index].split(",")
            out.append(f'<circle cx="{x}" cy="{y}" r="3.5" fill="{color}"/>')
        end_x, end_y = points[-1].split(",")
        if row.get("stop_reason") == "stopped_by_winner":
            out.append(f'<rect x="{float(end_x) - 6:.1f}" y="{float(end_y) - 6:.1f}" width="12" height="12" fill="#ffffff" stroke="{color}" stroke-width="3"/>')
        elif winner and row.get("node") == winner.get("node"):
            out.append(f'<circle cx="{end_x}" cy="{end_y}" r="7" fill="#ffffff" stroke="{color}" stroke-width="3"/>')
        legend_y = margin_top + series_index * 90
        out.append(f'<line x1="{margin_left + plot_w + 32}" y1="{legend_y}" x2="{margin_left + plot_w + 64}" y2="{legend_y}" stroke="{color}" stroke-width="3"/>')
        svg_text(out, margin_left + plot_w + 76, legend_y + 5, miner_name(row.get("node")), size=14, weight="700")
        status = format_stop_reason(row.get("stop_reason"))
        if status:
            svg_text(out, margin_left + plot_w + 76, legend_y + 24, f"{status}, epoch {len(values)}", size=11, fill="#111827")
        for line_index, line in enumerate(wrap_text(format_hyperparameters(row.get("hyperparameters")), 40, max_lines=3)):
            svg_text(out, margin_left + plot_w + 76, legend_y + 42 + line_index * 15, line, size=10, fill="#4b5563")

    if winner:
        winner_values = node_curve(winner, train_by_node, "metric_curve")
        if winner_values:
            crossing = None
            if threshold is not None:
                for index, value in enumerate(winner_values):
                    if passed_threshold(value, float(threshold), objective):
                        crossing = index + 1
                        break
            winner_x = margin_left + (len(winner_values) - 1) / max(1, max_epoch - 1) * plot_w
            winner_y = axis_bottom - (winner_values[-1] - y_min) / (y_max - y_min) * plot_h
            out.append(f'<circle cx="{winner_x:.1f}" cy="{winner_y:.1f}" r="8" fill="none" stroke="#111827" stroke-width="3"/>')
            annotation_lines = [
                f"Winner: {miner_name(winner.get('node'))}",
                f"final {metric}={format_number(winner_values[-1])}",
            ]
            if crossing is not None:
                annotation_lines.append(f"threshold reached at epoch {crossing}")
            for line_index, line in enumerate(annotation_lines):
                svg_text(
                    out,
                    margin_left + plot_w + 32,
                    axis_bottom - 75 + line_index * 18,
                    line,
                    size=11,
                    weight="700",
                )

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_miner_training_loss_svg(path, rows, train_by_node):
    if not rows:
        draw_empty_competition(path, "Training Loss by Miner")
        return
    series = [(row, node_curve(row, train_by_node, "loss_curve")) for row in rows]
    series = [(row, values) for row, values in series if values]
    if not series:
        draw_empty_competition(path, "Training Loss by Miner")
        return

    width = 1500
    height = 760
    margin_left = 100
    margin_top = 95
    margin_right = 360
    margin_bottom = 90
    plot_w = width - margin_left - margin_right
    plot_h = height - margin_top - margin_bottom
    axis_bottom = margin_top + plot_h
    max_epoch = max(len(values) for _, values in series)
    y_min = 0.0
    y_max = max(value for _, values in series for value in values) * 1.08

    out = svg_header(
        width,
        height,
        "Training Loss by Miner",
        f"Raw loss values recorded during {rows[0].get('task', '')} training; no synthetic interpolation or normalization.",
    )
    out.append(f'<line x1="{margin_left}" y1="{margin_top}" x2="{margin_left}" y2="{axis_bottom}" stroke="#111827"/>')
    out.append(f'<line x1="{margin_left}" y1="{axis_bottom}" x2="{margin_left + plot_w}" y2="{axis_bottom}" stroke="#111827"/>')
    for index in range(6):
        value = y_min + (y_max - y_min) * index / 5
        y = axis_bottom - value / y_max * plot_h
        out.append(f'<line x1="{margin_left}" y1="{y:.1f}" x2="{margin_left + plot_w}" y2="{y:.1f}" stroke="#e5e7eb"/>')
        svg_text(out, margin_left - 12, y + 4, format_number(value, 3), size=11, fill="#4b5563", anchor="end")
    for epoch in range(1, max_epoch + 1, max(1, max_epoch // 10)):
        x = margin_left + (epoch - 1) / max(1, max_epoch - 1) * plot_w
        svg_text(out, x, axis_bottom + 24, epoch, size=10, fill="#4b5563", anchor="middle")
    svg_text(out, 24, margin_top + plot_h / 2, "training loss", size=13)
    svg_text(out, margin_left + plot_w / 2, height - 28, "epoch", size=13, anchor="middle")

    winner_epochs = []
    for row in rows:
        if row.get("threshold_reached") in (True, "True", "true") or row.get("stop_reason") == "threshold_reached":
            threshold_epoch = first_nonempty(row.get("threshold_epoch"), row.get("stopped_epoch"))
            if threshold_epoch != "":
                winner_epochs.append(int(float(threshold_epoch)))
    if winner_epochs and max_epoch > 1:
        winner_epoch = min(winner_epochs)
        winner_x = margin_left + (winner_epoch - 1) / max(1, max_epoch - 1) * plot_w
        out.append(f'<line x1="{winner_x:.1f}" y1="{margin_top}" x2="{winner_x:.1f}" y2="{axis_bottom}" stroke="#111827" stroke-dasharray="4 5"/>')
        svg_text(out, winner_x + 8, margin_top + 18, f"winner threshold epoch {winner_epoch}", size=11, weight="700")

    for series_index, (row, values) in enumerate(series):
        color = NODE_COLORS.get(row.get("node"), "#6b7280")
        points = []
        for index, value in enumerate(values):
            x = margin_left + index / max(1, max_epoch - 1) * plot_w
            y = axis_bottom - value / y_max * plot_h
            points.append(f"{x:.1f},{y:.1f}")
        out.append(f'<polyline fill="none" stroke="{color}" stroke-width="3" points="{" ".join(points)}"/>')
        point_step = max(1, len(values) // 18)
        for index in range(0, len(values), point_step):
            x, y = points[index].split(",")
            out.append(f'<circle cx="{x}" cy="{y}" r="3.5" fill="{color}"/>')
        end_x, end_y = points[-1].split(",")
        if row.get("stop_reason") == "stopped_by_winner":
            out.append(f'<rect x="{float(end_x) - 6:.1f}" y="{float(end_y) - 6:.1f}" width="12" height="12" fill="#ffffff" stroke="{color}" stroke-width="3"/>')
        elif row.get("stop_reason") == "threshold_reached":
            out.append(f'<circle cx="{end_x}" cy="{end_y}" r="7" fill="#ffffff" stroke="{color}" stroke-width="3"/>')
        legend_y = margin_top + series_index * 94
        out.append(f'<line x1="{margin_left + plot_w + 32}" y1="{legend_y}" x2="{margin_left + plot_w + 64}" y2="{legend_y}" stroke="{color}" stroke-width="3"/>')
        svg_text(out, margin_left + plot_w + 76, legend_y + 5, miner_name(row.get("node")), size=14, weight="700")
        status = format_stop_reason(row.get("stop_reason"))
        status_suffix = f", {status}" if status else ""
        svg_text(out, margin_left + plot_w + 76, legend_y + 25, f"final loss={format_number(values[-1])}{status_suffix}", size=11, fill="#111827")
        svg_text(out, margin_left + plot_w + 76, legend_y + 42, f"stopped epoch={len(values)}", size=10, fill="#4b5563")
        for line_index, line in enumerate(wrap_text(format_hyperparameters(row.get("hyperparameters")), 40, max_lines=3)):
            svg_text(out, margin_left + plot_w + 76, legend_y + 58 + line_index * 14, line, size=10, fill="#4b5563")

    out.extend(svg_footer())
    path.write_text("\n".join(out), encoding="utf-8")


def write_legacy_compat_svgs(rows):
    write_normalized_score_svg(RESULTS_DIR / "final_metric_by_task.svg", rows)
    write_runtime_svg(RESULTS_DIR / "runtime_by_task.svg", rows)


def main():
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    submissions = discover_submissions()
    problem_to_task = {
        submission.get("problem_cid", ""): submission.get("task", "")
        for submission in submissions
        if submission.get("problem_cid")
    }
    train_metrics = discover_metrics(TRAIN_ROOT, "train_output")
    test_metrics = discover_metrics(TEST_ROOT, "test_output")
    train_by_node = discover_node_metrics("train_output")
    test_by_node = discover_node_metrics("test_output")
    train_metrics = merge_latest_metrics(train_metrics, train_by_node)
    test_metrics = merge_latest_metrics(test_metrics, test_by_node)
    node_metric_rows = flatten_node_metrics(train_by_node, test_by_node)
    engine_logs = collect_engine_logs()
    engine_log = collect_engine_log(engine_logs)
    network = parse_network_log(engine_log, problem_to_task)
    node_attempts = parse_node_attempts(engine_logs, problem_to_task)
    rows = build_task_rows(submissions, train_metrics, test_metrics, network)
    attempt_rows = build_attempt_rows(train_metrics, test_metrics)
    competition_rows = select_competition_rows(node_metric_rows)
    rows = apply_competition_winners(rows, node_metric_rows, node_attempts)

    write_summary(rows, attempt_rows, network, node_attempts, node_metric_rows)
    write_curves(rows, train_metrics)
    write_miner_curves_csv(RESULTS_DIR / "miner_curves.csv", competition_rows, train_by_node)
    write_miner_final_summary_svg(RESULTS_DIR / "miner_final_result_summary.svg", competition_rows, node_attempts)
    write_miner_validation_curves_svg(
        RESULTS_DIR / "validation_metric_by_miner.svg",
        competition_rows,
        train_by_node,
        node_attempts,
    )
    write_miner_training_loss_svg(
        RESULTS_DIR / "training_loss_by_miner.svg",
        competition_rows,
        train_by_node,
    )

    print(f"Collected {len(rows)} submitted task(s).")
    print(f"Validated {sum(1 for row in rows if row['status'] == 'validated')} task(s).")
    print(f"Collected {len(node_attempts)} per-node attempt(s).")
    pending_rows = [row for row in rows if row["status"] != "validated"]
    if pending_rows:
        pending = ", ".join(f"{row['task']} ({row['status_label']})" for row in pending_rows)
        print(f"Pending: {pending}")
    print(f"Wrote {RESULTS_DIR / 'summary.csv'}")
    print(f"Wrote {RESULTS_DIR / 'node_attempts.csv'}")
    print(f"Wrote {RESULTS_DIR / 'miner_final_result_summary.svg'}")
    print(f"Wrote {RESULTS_DIR / 'validation_metric_by_miner.svg'}")
    print(f"Wrote {RESULTS_DIR / 'training_loss_by_miner.svg'}")
    print(f"Wrote {RESULTS_DIR / 'miner_curves.csv'}")


if __name__ == "__main__":
    main()
