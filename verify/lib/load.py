"""Load runs of `verify/perf.py` and `verify/resilience.py` (contract §7.7, §7.8 and §9).

- The load corpus `build/perf/corpus.jsonl`, joined from `build/js/events.jsonl` and
  `build/jvm/events.jsonl` (built with `verify/lib/js_build.py` and `verify/lib/jvm_build.py`
  when missing).
- `rastro loadgen --corpus --rate --duration` as a child process, reaped with `os.wait4` so its
  own peak RSS (`ru_maxrss`) is known.
- Peak memory of every process of a container: PIDs from `docker top`, `VmHWM` from
  `/proc/<pid>/status`.
- The SQL of §9 for one `run_id` (rows, duplicates by `$rastro_seq`, R and p99 of
  `inserted_at − $rastro_sent_at`) and `METRICS dif` from a Prometheus/OpenMetrics exposition.

Standard library only.
"""

import json
import math
import os
import re
import subprocess
import time
import urllib.error
import urllib.request

from . import ch, service

PERF_DIR = os.path.join(service.ROOT, "build", "perf")
CORPUS = os.path.join(PERF_DIR, "corpus.jsonl")
JS_EVENTS = os.path.join(service.ROOT, "build", "js", "events.jsonl")
JVM_EVENTS = os.path.join(service.ROOT, "build", "jvm", "events.jsonl")
METRICS_URL = "http://127.0.0.1:13011/metrics"

# Contract §8: the containers whose processes count in MEM, by component name.
CONTAINERS = {
    "rastro": "rastro",
    "kafka": "rastro-kafka",
    "clickhouse": "rastro-clickhouse",
    "prometheus": "rastro-prometheus",
    "grafana": "rastro-grafana",
}
GENERATOR = "loadgen"
KIB_PER_MIB = 1024

RUN_ID_PATTERN = re.compile(r"^[A-Za-z0-9_.:-]+$")


# --- Corpus -----------------------------------------------------------------------------------


def corpus_lines(texts):
    """Compact one-line JSON of every non-empty line of the given JSONL texts, in order."""
    lines = []
    for text in texts:
        for raw in text.splitlines():
            if raw.strip():
                lines.append(json.dumps(json.loads(raw), ensure_ascii=False, separators=(",", ":")))
    return lines


def ensure_inputs(js_events=JS_EVENTS, jvm_events=JVM_EVENTS):
    """Builds `build/js/events.jsonl` and `build/jvm/events.jsonl` when they are missing."""
    from . import js_build, jvm_build  # jvm_build reuses MissingTool and BuildError of js_build
    for path, name, builder in ((js_events, "js_build", js_build.build), (jvm_events, "jvm_build", jvm_build.build)):
        if os.path.exists(path):
            continue
        try:
            builder()
        except js_build.MissingTool as e:
            raise service.Skip(f"{name}: {e}") from e
        except js_build.BuildError as e:
            raise service.Failure(f"{name}: {e}") from e


def build_corpus(path=CORPUS, sources=(JS_EVENTS, JVM_EVENTS)):
    """Writes the load corpus and returns its line count."""
    ensure_inputs(*sources)
    texts = []
    for source in sources:
        with open(source, encoding="utf-8") as f:
            texts.append(f.read())
    lines = corpus_lines(texts)
    if not lines:
        raise service.Failure("the load corpus is empty")
    service.write_jsonl(path, lines)
    return len(lines)


# --- SQL of §9 --------------------------------------------------------------------------------


def run_filter(run_id):
    """`WHERE` condition selecting the rows of one load run by `$rastro_run_id`."""
    if not RUN_ID_PATTERN.match(run_id):
        raise ValueError(f"unsafe run_id: {run_id!r}")
    return f"JSONExtractString(properties, '$rastro_run_id') = '{run_id}'"


def rows_sql(run_id):
    return f"SELECT count() FROM rastro.events WHERE {run_filter(run_id)}"


def duplicates_sql(run_id):
    """Rows minus distinct `$rastro_seq` values of the run."""
    return ("SELECT count() - uniqExact(JSONExtractUInt(properties, '$rastro_seq')) AS duplicates "
            f"FROM rastro.events WHERE {run_filter(run_id)}")


def throughput_sql(run_id):
    """Rows, max(`inserted_at`) and min(`$rastro_sent_at`) in Unix ms: the inputs of R."""
    return ("SELECT count() AS rows, "
            "toUnixTimestamp64Milli(max(inserted_at)) AS last_inserted_ms, "
            "min(JSONExtractUInt(properties, '$rastro_sent_at')) AS first_sent_ms "
            f"FROM rastro.events WHERE {run_filter(run_id)}")


def p99_sql(run_id):
    """p99 of `inserted_at − $rastro_sent_at` in ms over the rows of the run."""
    return ("SELECT quantileExact(0.99)(toUnixTimestamp64Milli(inserted_at) "
            "- JSONExtractInt(properties, '$rastro_sent_at')) AS p99_ms "
            f"FROM rastro.events WHERE {run_filter(run_id)}")


STATUS_COUNTS_SQL = "SELECT status, count() AS n FROM rastro.events GROUP BY status"


def events_per_minute(rows, first_sent_ms, last_inserted_ms):
    """R = rows / ((max(inserted_at) − min($rastro_sent_at)) in minutes)."""
    span_ms = last_inserted_ms - first_sent_ms
    if rows <= 0 or span_ms <= 0:
        return 0.0
    return rows / (span_ms / 60000.0)


def run_stats(run_id, query=ch.query):
    """Rows, duplicates, R and p99 (ms) of one run, read from ClickHouse."""
    t = query(throughput_sql(run_id))[0]
    rows = int(t["rows"])
    duplicates = int(query(duplicates_sql(run_id))[0]["duplicates"]) if rows else 0
    first, last = int(t["first_sent_ms"] or 0), int(t["last_inserted_ms"] or 0)
    p99 = float(query(p99_sql(run_id))[0]["p99_ms"]) if rows else 0.0
    return {
        "rows": rows,
        "duplicates": duplicates,
        "first_sent_ms": first,
        "last_inserted_ms": last,
        "events_per_min": events_per_minute(rows, first, last),
        "p99_ms": p99,
    }


def status_counts(query=ch.query):
    counts = {"ok": 0, "dead": 0}
    for row in query(STATUS_COUNTS_SQL):
        counts[row["status"]] = int(row["n"])
    return counts


# --- Metrics ----------------------------------------------------------------------------------

SAMPLE = re.compile(r"^([A-Za-z_:][A-Za-z0-9_:]*)(\{[^}]*\})?\s+(\S+)")


def metric_sum(text, name):
    """Sum of every sample called exactly `name` (all label sets) in an exposition text."""
    total = 0.0
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        m = SAMPLE.match(line)
        if m and m.group(1) == name:
            total += float(m.group(3))
    return total


def metrics_dif(text, ok_rows, dead_rows):
    """|rastro_events_written_total − ok rows| + |rastro_events_dead_total − dead rows|."""
    written = metric_sum(text, "rastro_events_written_total")
    dead = metric_sum(text, "rastro_events_dead_total")
    return abs(written - ok_rows) + abs(dead - dead_rows)


def scrape(url=METRICS_URL, timeout=10):
    try:
        with urllib.request.urlopen(url, timeout=timeout) as response:
            return response.read().decode("utf-8")
    except (urllib.error.URLError, OSError) as e:
        raise service.Failure(f"cannot scrape {url}: {e}") from e


# --- Memory -----------------------------------------------------------------------------------


def parse_vm_hwm_kib(status_text):
    """`VmHWM` of a `/proc/<pid>/status` text in KiB, or None (kernel threads have none)."""
    for line in status_text.splitlines():
        if line.startswith("VmHWM:"):
            return int(line.split()[1])
    return None


def parse_top_pids(output):
    """Host PIDs from `docker top <container> -eo pid` (a `PID` header, then one per line)."""
    pids = []
    for line in output.splitlines()[1:]:
        line = line.strip()
        if line.isdigit():
            pids.append(int(line))
    return pids


class MemorySampler:
    """Highest `VmHWM` seen for each (component, pid); a component is the sum over its PIDs."""

    def __init__(self, containers=CONTAINERS):
        self.containers = dict(containers)
        self.peaks = {}  # component -> {pid: kib}
        self.samples = 0

    def record(self, component, pid, kib):
        per_pid = self.peaks.setdefault(component, {})
        if kib > per_pid.get(pid, 0):
            per_pid[pid] = kib

    def sample(self):
        """One sample of every container; a stopped container or a vanished PID is skipped."""
        for component, container in self.containers.items():
            result = subprocess.run(["docker", "top", container, "-eo", "pid"], capture_output=True, text=True)
            if result.returncode != 0:
                continue
            for pid in parse_top_pids(result.stdout):
                try:
                    with open(f"/proc/{pid}/status", encoding="utf-8") as f:
                        kib = parse_vm_hwm_kib(f.read())
                except OSError:
                    continue
                if kib is not None:
                    self.record(component, pid, kib)
        self.samples += 1

    def components_mib(self, generator_kib=None):
        return components_mib(self.peaks, generator_kib, self.containers)


def components_mib(peaks, generator_kib=None, containers=CONTAINERS):
    """MiB per component: sum of the per-PID peaks, plus the generator's own peak RSS."""
    out = {name: sum(peaks.get(name, {}).values()) / KIB_PER_MIB for name in containers}
    if generator_kib is not None:
        out[GENERATOR] = generator_kib / KIB_PER_MIB
    return out


def total_mib(components):
    return sum(components.values())


def mib_ceil(value):
    return int(math.ceil(value))


# --- Load generator ---------------------------------------------------------------------------


def loadgen_command(run_id, report_path, rate, duration_s, corpus=CORPUS, rastro=service.RASTRO):
    return [rastro, "loadgen", "--brokers", service.KAFKA_BROKERS, "--topic", service.KAFKA_TOPIC,
            "--run-id", run_id, "--report", report_path,
            "--corpus", corpus, "--rate", str(rate), "--duration", str(duration_s)]


class Generator:
    """`rastro loadgen` as a child. `poll` reaps it with `os.wait4` (its own `ru_maxrss`, KiB)."""

    def __init__(self, cmd, log_path):
        os.makedirs(os.path.dirname(log_path), exist_ok=True)
        self.log_path = log_path
        self._log = open(log_path, "w", encoding="utf-8")
        self.proc = subprocess.Popen(cmd, stdout=self._log, stderr=subprocess.STDOUT)
        self.started = time.monotonic()
        self.exit_code = None
        self.maxrss_kib = 0
        self.hwm_kib = 0

    @property
    def pid(self):
        return self.proc.pid

    def elapsed(self):
        return time.monotonic() - self.started

    def sample_self(self):
        """`VmHWM` of the running generator, a lower bound kept in case `wait4` is not reached."""
        try:
            with open(f"/proc/{self.pid}/status", encoding="utf-8") as f:
                kib = parse_vm_hwm_kib(f.read())
        except OSError:
            return
        if kib:
            self.hwm_kib = max(self.hwm_kib, kib)

    def poll(self):
        """True once the generator has exited (and was reaped)."""
        if self.exit_code is not None:
            return True
        pid, status, usage = os.wait4(self.pid, os.WNOHANG)
        if pid == 0:
            return False
        self.exit_code = os.waitstatus_to_exitcode(status)
        self.maxrss_kib = usage.ru_maxrss
        self.proc.returncode = self.exit_code
        self._log.close()
        return True

    def wait(self, seconds, step=0.1):
        """Waits up to `seconds` for the generator to exit; True once it has.

        `Popen.wait` is not used: it would reap the child before `os.wait4` reads its usage.
        """
        deadline = time.monotonic() + seconds
        while not self.poll():
            if time.monotonic() >= deadline:
                return False
            time.sleep(step)
        return True

    def peak_kib(self):
        return max(self.maxrss_kib, self.hwm_kib)

    def kill(self):
        if self.exit_code is None:
            self.proc.kill()
            while not self.wait(1):
                pass

    def tail(self, chars=1000):
        try:
            with open(self.log_path, encoding="utf-8", errors="replace") as f:
                return f.read().strip()[-chars:]
        except OSError:
            return ""


def read_loadgen_report(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def wait_rows(run_id, target, timeout_s):
    """Waits until the run has at least `target` rows in `rastro.events` (or the deadline)."""
    return ch.wait_count(rows_sql(run_id), target, timeout_s)
