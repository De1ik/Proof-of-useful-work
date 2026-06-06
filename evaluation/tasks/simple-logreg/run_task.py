import json
import math
import os
import sys


TRAIN = [
    (-2.0, -1.0, 0),
    (-1.6, -1.4, 0),
    (-1.3, -0.7, 0),
    (-0.8, -1.2, 0),
    (0.9, 1.1, 1),
    (1.2, 0.8, 1),
    (1.6, 1.4, 1),
    (2.0, 1.0, 1),
]

TEST = [
    (-1.9, -0.8, 0),
    (-1.1, -1.0, 0),
    (1.0, 0.9, 1),
    (1.8, 1.2, 1),
]


def parse_epochs(raw):
    if not raw:
        return 120
    values = json.loads(raw)
    if isinstance(values, list) and values:
        return int(values[0])
    return 120


def sigmoid(x):
    if x >= 0:
        z = math.exp(-x)
        return 1.0 / (1.0 + z)
    z = math.exp(x)
    return z / (1.0 + z)


def predict(weights, x1, x2):
    return sigmoid(weights[0] + weights[1] * x1 + weights[2] * x2)


def accuracy(weights, data):
    correct = 0
    for x1, x2, y in data:
        label = 1 if predict(weights, x1, x2) >= 0.5 else 0
        if label == y:
            correct += 1
    return correct / len(data)


def train(epochs):
    weights = [0.0, 0.0, 0.0]
    lr = 0.35
    losses = []

    for _ in range(epochs):
        grad = [0.0, 0.0, 0.0]
        loss = 0.0
        for x1, x2, y in TRAIN:
            p = predict(weights, x1, x2)
            err = p - y
            grad[0] += err
            grad[1] += err * x1
            grad[2] += err * x2
            p = min(max(p, 1e-12), 1.0 - 1e-12)
            loss += -(y * math.log(p) + (1 - y) * math.log(1 - p))

        n = len(TRAIN)
        weights[0] -= lr * grad[0] / n
        weights[1] -= lr * grad[1] / n
        weights[2] -= lr * grad[2] / n
        losses.append(loss / n)

    return weights, losses


def write_metric(path, value):
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(f"{value:.6f}\n")


def run_train(raw_hyperparams):
    epochs = parse_epochs(raw_hyperparams)
    weights, losses = train(epochs)
    metric = accuracy(weights, TEST)

    os.makedirs("/train_output", exist_ok=True)
    with open("/train_output/model.json", "w", encoding="utf-8") as handle:
        json.dump({"weights": weights, "epochs": epochs}, handle, sort_keys=True)
    with open("/train_output/metrics.json", "w", encoding="utf-8") as handle:
        json.dump(
            {
                "task": "simple-logreg",
                "metric": "accuracy",
                "accuracy": metric,
                "epochs": epochs,
                "final_loss": losses[-1],
                "loss_curve": losses,
            },
            handle,
            sort_keys=True,
        )
    write_metric("/train_output/training_output.txt", metric)


def run_test(_raw_hyperparams):
    with open("/train_output/model.json", "r", encoding="utf-8") as handle:
        model = json.load(handle)

    metric = accuracy(model["weights"], TEST)
    os.makedirs("/test_output", exist_ok=True)
    with open("/test_output/metrics.json", "w", encoding="utf-8") as handle:
        json.dump(
            {
                "task": "simple-logreg",
                "metric": "accuracy",
                "accuracy": metric,
                "epochs": model["epochs"],
            },
            handle,
            sort_keys=True,
        )
    write_metric("/test_output/testing_output.txt", metric)


def main():
    if len(sys.argv) < 2 or sys.argv[1] not in {"train", "test"}:
        raise SystemExit("usage: run_task.py train|test '<hyperparams-json-array>'")

    mode = sys.argv[1]
    raw_hyperparams = sys.argv[2] if len(sys.argv) > 2 else ""
    if mode == "train":
        run_train(raw_hyperparams)
    else:
        run_test(raw_hyperparams)


if __name__ == "__main__":
    main()
