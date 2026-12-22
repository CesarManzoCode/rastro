#!/usr/bin/env python3
"""Local environment of rastro (contract §8): `up`, `reset [--symbol-cache-bytes N]`, `down`.

`up` builds `rastro:local`, pulls missing service images, applies deploy/tofu/ in two steps (the
services first; the `rastro` container once the `exceptions` topic and the schema exist) and waits
for every service to answer. `reset` stops the `rastro` container, waits until no insert of it is
still running, empties `events`, `issues` and `alerts`, deletes every record of the `exceptions`
topic (up to each partition's high watermark), deletes the notifications file and recreates the
`rastro` container so its counters start at zero. The topic must be emptied too: with no rows in
`rastro.events` the consumer starts every partition at its beginning (contract §7.1), and the
records of earlier runs would be written again. `down` destroys everything with `tofu destroy`.
Exits 77 when Docker is not reachable.
"""

import argparse
import base64
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CACHE = os.path.join(ROOT, ".cache")
TOFU = os.path.join(CACHE, "tools", "tofu", "tofu")
TOFU_PLUGIN_CACHE = os.path.join(CACHE, "tofu-plugins")
TOFU_MODULE = os.path.join(ROOT, "deploy", "tofu")
DOCKERFILE = os.path.join(ROOT, "deploy", "rastro.Dockerfile")
SCHEMA = os.path.join(ROOT, "deploy", "clickhouse", "schema.sql")
SYMBOLS_DIR = os.path.join(ROOT, "build", "symbols")
NOTIFY_DIR = os.path.join(ROOT, "build", "notify")
NOTIFY_FILE = os.path.join(NOTIFY_DIR, "notifications.jsonl")

RASTRO_IMAGE = "rastro:local"
SERVICE_IMAGES = [
    "apache/kafka:4.4.0",
    "clickhouse/clickhouse-server:26.8.58.3",
    "prom/prometheus:v3.16.0",
    "grafana/grafana:13.2.7",
]
SERVICE_TARGETS = [
    "docker_network.rastro",
    "docker_container.kafka",
    "docker_container.clickhouse",
    "docker_container.prometheus",
    "docker_container.grafana",
]
RASTRO_TARGET = "docker_container.rastro"

KAFKA_CONTAINER = "rastro-kafka"
KAFKA_BOOTSTRAP = "rastro-kafka:29092"
KAFKA_TOPICS = "/opt/kafka/bin/kafka-topics.sh"
KAFKA_GET_OFFSETS = "/opt/kafka/bin/kafka-get-offsets.sh"
KAFKA_DELETE_RECORDS = "/opt/kafka/bin/kafka-delete-records.sh"
DELETE_RECORDS_FILE = "/tmp/rastro-delete-records.json"
RASTRO_CONTAINER = "rastro"
RASTRO_STOP_TIMEOUT_S = 10
TOPIC = "exceptions"
TOPIC_PARTITIONS = 12
TOPIC_MAX_MESSAGE_BYTES = 4194304

CLICKHOUSE_URL = "http://127.0.0.1:18123"
CLICKHOUSE_USER = "rastro"
CLICKHOUSE_PASSWORD = "rastro"
GRAFANA_URL = "http://127.0.0.1:13000"
METRICS_URL = "http://127.0.0.1:13011/metrics"
RESET_TABLES = ["rastro.events", "rastro.issues", "rastro.alerts"]
RUNNING_INSERTS_SQL = ("SELECT count() FROM system.processes "
                       "WHERE startsWith(query, 'INSERT INTO rastro.events')")

DEFAULT_SYMBOL_CACHE_BYTES = 1073741824
HEALTH_TIMEOUT_S = 180
POLL_INTERVAL_S = 1.0
EXIT_NO_DOCKER = 77


class EnvError(Exception):
    pass


def log(msg):
    print(f"env: {msg}", file=sys.stderr, flush=True)


# Pure command and argument builders (tested in verify/test_env.py).


def topic_create_command(container=KAFKA_CONTAINER):
    """`docker exec` that creates the `exceptions` topic if it does not exist yet."""
    return [
        "docker", "exec", container, KAFKA_TOPICS,
        "--bootstrap-server", KAFKA_BOOTSTRAP,
        "--create", "--if-not-exists",
        "--topic", TOPIC,
        "--partitions", str(TOPIC_PARTITIONS),
        "--replication-factor", "1",
        "--config", f"max.message.bytes={TOPIC_MAX_MESSAGE_BYTES}",
    ]


def topic_list_command(container=KAFKA_CONTAINER):
    """`docker exec` that lists topics; it succeeds once the broker answers."""
    return ["docker", "exec", container, KAFKA_TOPICS, "--bootstrap-server", KAFKA_BOOTSTRAP, "--list"]


def topic_offsets_command(container=KAFKA_CONTAINER):
    """`docker exec` that prints `exceptions:<partition>:<high watermark>` per partition."""
    return [
        "docker", "exec", container, KAFKA_GET_OFFSETS,
        "--bootstrap-server", KAFKA_BOOTSTRAP,
        "--topic", TOPIC,
        "--time", "latest",
    ]


def parse_topic_offsets(text, topic=TOPIC):
    """`{partition: offset}` from the `topic:partition:offset` lines of kafka-get-offsets.sh."""
    offsets = {}
    for line in text.splitlines():
        name, sep, rest = line.strip().rpartition(":")
        if not sep:
            continue
        found_topic, sep, partition = name.rpartition(":")
        if sep and found_topic == topic and partition.isdigit() and rest.isdigit():
            offsets[int(partition)] = int(rest)
    return offsets


def delete_records_json(offsets, topic=TOPIC):
    """Offset JSON of kafka-delete-records.sh that deletes every record before `offsets`; `None`
    when no partition has records."""
    partitions = [{"topic": topic, "partition": p, "offset": o}
                  for p, o in sorted(offsets.items()) if o > 0]
    if not partitions:
        return None
    return json.dumps({"partitions": partitions, "version": 1})


def delete_records_command(container=KAFKA_CONTAINER):
    """`docker exec -i` that writes stdin to a file in the container and deletes the records it
    lists."""
    script = (f"cat > {DELETE_RECORDS_FILE} && {KAFKA_DELETE_RECORDS} "
              f"--bootstrap-server {KAFKA_BOOTSTRAP} --offset-json-file {DELETE_RECORDS_FILE}")
    return ["docker", "exec", "-i", container, "sh", "-c", script]


def tofu_vars(repo_root, symbol_cache_bytes=DEFAULT_SYMBOL_CACHE_BYTES):
    """`-var` arguments of deploy/tofu/ (variables.tf)."""
    if not os.path.isabs(repo_root):
        raise ValueError(f"repo_root must be absolute: {repo_root!r}")
    if isinstance(symbol_cache_bytes, bool) or not isinstance(symbol_cache_bytes, int) or symbol_cache_bytes < 0:
        raise ValueError(f"symbol_cache_bytes must be a non-negative integer: {symbol_cache_bytes!r}")
    return [f"-var=repo_root={repo_root}", f"-var=symbol_cache_bytes={symbol_cache_bytes}"]


def tofu_command(action, repo_root, symbol_cache_bytes=DEFAULT_SYMBOL_CACHE_BYTES, targets=(), replace=()):
    """`tofu apply` or `tofu destroy` of deploy/tofu/ without prompts."""
    if action not in ("apply", "destroy"):
        raise ValueError(f"unknown tofu action {action!r}")
    cmd = [TOFU, f"-chdir={TOFU_MODULE}", action, "-auto-approve", "-input=false", "-no-color"]
    cmd += tofu_vars(repo_root, symbol_cache_bytes)
    cmd += [f"-target={t}" for t in targets]
    cmd += [f"-replace={r}" for r in replace]
    return cmd


def schema_statements(sql):
    """Statements of schema.sql: comment lines dropped, split on `;`, empty ones skipped."""
    lines = [line for line in sql.splitlines() if not line.lstrip().startswith("--")]
    return [s.strip() for s in "\n".join(lines).split(";") if s.strip()]


def truncate_statements(tables=RESET_TABLES):
    return [f"TRUNCATE TABLE IF EXISTS {t}" for t in tables]


# Side effects.


def run(cmd, env=None, check=True, stdin_text=None):
    try:
        result = subprocess.run(cmd, capture_output=True, text=True, env=env, input=stdin_text)
    except FileNotFoundError as e:
        raise EnvError(f"`{cmd[0]}` not found: {e}") from e
    if check and result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()[-2000:]
        raise EnvError(f"{' '.join(cmd[:4])} exited {result.returncode}: {detail}")
    return result


def docker_reachable():
    try:
        return subprocess.run(["docker", "info"], capture_output=True).returncode == 0
    except FileNotFoundError:
        return False


def tofu_env():
    os.makedirs(TOFU_PLUGIN_CACHE, exist_ok=True)
    return dict(os.environ, TF_PLUGIN_CACHE_DIR=TOFU_PLUGIN_CACHE, TF_IN_AUTOMATION="1")


def tofu(cmd):
    if not os.path.isfile(TOFU):
        raise EnvError(f"{os.path.relpath(TOFU, ROOT)} missing; run `make fetch`")
    log(" ".join([os.path.relpath(cmd[0], ROOT)] + cmd[1:3]))
    run(cmd, env=tofu_env())


def tofu_init():
    tofu([TOFU, f"-chdir={TOFU_MODULE}", "init", "-input=false", "-no-color"])


def build_rastro_image():
    log(f"docker build {RASTRO_IMAGE}")
    run(["docker", "build", "-f", DOCKERFILE, "-t", RASTRO_IMAGE, ROOT], env=dict(os.environ, DOCKER_BUILDKIT="1"))


def pull_images():
    for image in SERVICE_IMAGES:
        if run(["docker", "image", "inspect", image], check=False).returncode == 0:
            continue
        log(f"docker pull {image}")
        run(["docker", "pull", "--quiet", image])


def http(url, data=None, auth=None, timeout=10):
    request = urllib.request.Request(url, data=data, method="POST" if data is not None else "GET")
    if auth:
        token = base64.b64encode(f"{auth[0]}:{auth[1]}".encode()).decode()
        request.add_header("Authorization", f"Basic {token}")
    with urllib.request.urlopen(request, timeout=timeout) as response:
        return response.status, response.read().decode("utf-8", "replace")


def clickhouse(statement):
    """Runs `statement` and returns the body of the answer."""
    try:
        _, body = http(CLICKHOUSE_URL + "/", data=statement.encode(), auth=(CLICKHOUSE_USER, CLICKHOUSE_PASSWORD),
                       timeout=60)
        return body
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace").strip()
        raise EnvError(f"ClickHouse rejected `{statement.splitlines()[0]}`: {detail}") from e


def wait_for(name, probe, timeout=HEALTH_TIMEOUT_S):
    """Polls `probe` until it returns True or the deadline passes."""
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            if probe():
                log(f"{name} ready")
                return
        except (OSError, EnvError) as e:
            last = e
        time.sleep(POLL_INTERVAL_S)
    raise EnvError(f"{name} not ready after {timeout} s" + (f": {last}" if last else ""))


def kafka_ready():
    return run(topic_list_command(), check=False).returncode == 0


def clickhouse_ready():
    status, body = http(CLICKHOUSE_URL + "/ping")
    return status == 200 and body.strip() == "Ok."


def grafana_ready():
    status, body = http(GRAFANA_URL + "/api/health")
    return status == 200 and '"ok"' in body


def metrics_ready():
    status, _ = http(METRICS_URL)
    return status == 200


def no_running_inserts():
    return clickhouse(RUNNING_INSERTS_SQL).strip() == "0"


def stop_rastro():
    """Stops the `rastro` container, if there is one, so nothing writes while the tables and
    the topic are emptied."""
    result = run(["docker", "stop", "--time", str(RASTRO_STOP_TIMEOUT_S), RASTRO_CONTAINER], check=False)
    if result.returncode == 0:
        log(f"{RASTRO_CONTAINER} stopped")


def empty_topic():
    """Deletes every record of the topic, up to each partition's high watermark."""
    offsets = parse_topic_offsets(run(topic_offsets_command()).stdout)
    if not offsets:
        raise EnvError(f"no offsets read for topic {TOPIC}")
    payload = delete_records_json(offsets)
    if payload is None:
        log(f"topic {TOPIC} already empty")
        return
    run(delete_records_command(), stdin_text=payload)
    log(f"topic {TOPIC} emptied ({sum(offsets.values())} records)")


def ensure_mount_dirs():
    for d in (SYMBOLS_DIR, NOTIFY_DIR):
        os.makedirs(d, exist_ok=True)


def cmd_up(args):
    ensure_mount_dirs()
    build_rastro_image()
    pull_images()
    tofu_init()
    tofu(tofu_command("apply", ROOT, args.symbol_cache_bytes, targets=SERVICE_TARGETS))
    wait_for("Kafka", kafka_ready)
    wait_for("ClickHouse", clickhouse_ready)
    wait_for("Grafana", grafana_ready)
    log(f"topic {TOPIC} ({TOPIC_PARTITIONS} partitions)")
    run(topic_create_command())
    with open(SCHEMA, encoding="utf-8") as f:
        statements = schema_statements(f.read())
    for statement in statements:
        clickhouse(statement)
    log(f"schema applied ({len(statements)} statements)")
    tofu(tofu_command("apply", ROOT, args.symbol_cache_bytes))
    wait_for("rastro /metrics", metrics_ready)
    log("up")


def cmd_reset(args):
    ensure_mount_dirs()
    stop_rastro()
    wait_for("no running insert into rastro.events", no_running_inserts)
    for statement in truncate_statements():
        clickhouse(statement)
    empty_topic()
    if os.path.exists(NOTIFY_FILE):
        os.remove(NOTIFY_FILE)
    tofu(tofu_command("apply", ROOT, args.symbol_cache_bytes, replace=[RASTRO_TARGET]))
    wait_for("rastro /metrics", metrics_ready)
    log(f"reset (symbol cache {args.symbol_cache_bytes} bytes)")


def cmd_down(args):
    tofu_init()
    tofu(tofu_command("destroy", ROOT, args.symbol_cache_bytes))
    log("down")


def non_negative_int(text):
    value = int(text)
    if value < 0:
        raise argparse.ArgumentTypeError("must be >= 0")
    return value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    for name, handler in (("up", cmd_up), ("reset", cmd_reset), ("down", cmd_down)):
        p = sub.add_parser(name)
        p.set_defaults(handler=handler, symbol_cache_bytes=DEFAULT_SYMBOL_CACHE_BYTES)
        if name == "reset":
            p.add_argument("--symbol-cache-bytes", type=non_negative_int, default=DEFAULT_SYMBOL_CACHE_BYTES,
                           metavar="N", help="RASTRO_SYMBOL_CACHE_BYTES of the recreated container")
    args = parser.parse_args(argv)
    if not docker_reachable():
        log("Docker is not reachable")
        return EXIT_NO_DOCKER
    try:
        args.handler(args)
    except EnvError as e:
        log(f"error: {e}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
