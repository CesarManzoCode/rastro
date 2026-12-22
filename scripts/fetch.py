#!/usr/bin/env python3
"""Download pinned external inputs into .cache/ (contract §2, `make fetch`).

Idempotent: each step checks what is already in place and only downloads what is missing or
wrong. Versions, URLs and checksums come from vault/RESEARCH.md. Any download, checkout or
checksum failure exits with a non-zero code and a message on stderr.
"""

import hashlib
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CACHE = os.path.join(ROOT, ".cache")
TOOLS = os.path.join(CACHE, "tools")

SUITE_URL = "https://github.com/tc39/source-map-tests.git"
SUITE_COMMIT = "5bd68a1af9d62ec1c269e03264fecedc5c0b4d86"
SUITE_DIR = os.path.join(CACHE, "source-map-tests")

R8_VERSION = "9.5.34"
R8_URL = f"https://dl.google.com/android/maven2/com/android/tools/r8/{R8_VERSION}/r8-{R8_VERSION}.jar"
R8_SHA256 = "4707833a0187bc2715a0f7da0193954a27e411bfdf2f4ebdd320d35fdb630a35"
R8_JAR = os.path.join(TOOLS, f"r8-{R8_VERSION}.jar")

JS_FIXTURES = os.path.join(ROOT, "fixtures", "js")

TOFU_VERSION = "1.13.11"
TOFU_TARBALL = f"tofu_{TOFU_VERSION}_linux_amd64.tar.gz"
TOFU_URL = f"https://github.com/opentofu/opentofu/releases/download/v{TOFU_VERSION}/{TOFU_TARBALL}"
TOFU_SHA256 = "a1a6709a90d0e83a8ad8108df9a1aeec7e9d33127670e5a4ccbe244125a79e44"
TOFU_DIR = os.path.join(TOOLS, "tofu")
TOFU = os.path.join(TOFU_DIR, "tofu")
TOFU_PLUGIN_CACHE = os.path.join(CACHE, "tofu-plugins")
TOFU_MODULE = os.path.join(ROOT, "deploy", "tofu")

# Service images of contract §8 and the build and run images of deploy/rastro.Dockerfile.
SERVICE_IMAGES = [
    "apache/kafka:4.4.0",
    "clickhouse/clickhouse-server:26.8.58.3",
    "prom/prometheus:v3.16.0",
    "grafana/grafana:13.2.7",
]
BUILD_IMAGES = [
    "rust:1.98.1-slim-trixie",
    "debian:trixie-20261123-slim",
]

DOWNLOAD_ATTEMPTS = 3


class FetchError(Exception):
    pass


def log(message):
    print(f"fetch: {message}", flush=True)


def run(cmd, cwd=None):
    try:
        result = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    except FileNotFoundError as e:
        raise FetchError(f"`{cmd[0]}` not found: {e}") from e
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise FetchError(f"`{' '.join(cmd)}` exited {result.returncode}: {detail}")
    return result.stdout.strip()


def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def download(url, dest, sha256):
    """Download `url` to `dest` unless it is already there with the expected sha256."""
    if os.path.isfile(dest) and sha256_of(dest) == sha256:
        log(f"{os.path.relpath(dest, ROOT)} already present")
        return
    os.makedirs(os.path.dirname(dest), exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(dest), suffix=".part")
    try:
        with os.fdopen(fd, "wb") as out:
            for attempt in range(1, DOWNLOAD_ATTEMPTS + 1):
                log(f"downloading {url} (attempt {attempt}/{DOWNLOAD_ATTEMPTS})")
                out.seek(0)
                out.truncate()
                try:
                    with urllib.request.urlopen(url, timeout=120) as resp:
                        shutil.copyfileobj(resp, out)
                    break
                except OSError as e:
                    if attempt == DOWNLOAD_ATTEMPTS:
                        raise FetchError(f"download of {url} failed: {e}") from e
                    log(f"download failed ({e}), retrying")
        actual = sha256_of(tmp)
        if actual != sha256:
            raise FetchError(f"sha256 mismatch for {url}: expected {sha256}, got {actual}")
        os.replace(tmp, dest)
    finally:
        if os.path.exists(tmp):
            os.remove(tmp)


def fetch_suite():
    """tc39/source-map-tests checked out (detached) at the pinned commit."""
    if not os.path.isdir(os.path.join(SUITE_DIR, ".git")):
        if os.path.exists(SUITE_DIR):
            shutil.rmtree(SUITE_DIR)
        log(f"cloning {SUITE_URL}")
        run(["git", "clone", "--quiet", "--no-checkout", SUITE_URL, SUITE_DIR])
    head = run(["git", "-C", SUITE_DIR, "rev-parse", "HEAD"]) if has_head() else ""
    if head == SUITE_COMMIT and not run(["git", "-C", SUITE_DIR, "status", "--porcelain"]):
        log(f"source-map-tests already at {SUITE_COMMIT}")
        return
    if not has_commit(SUITE_COMMIT):
        run(["git", "-C", SUITE_DIR, "fetch", "--quiet", "origin", SUITE_COMMIT])
    run(["git", "-C", SUITE_DIR, "checkout", "--quiet", "--force", "--detach", SUITE_COMMIT])
    run(["git", "-C", SUITE_DIR, "clean", "--quiet", "-fdx"])
    head = run(["git", "-C", SUITE_DIR, "rev-parse", "HEAD"])
    if head != SUITE_COMMIT:
        raise FetchError(f"source-map-tests is at {head}, expected {SUITE_COMMIT}")
    log(f"source-map-tests at {SUITE_COMMIT}")


def has_head():
    return subprocess.run(["git", "-C", SUITE_DIR, "rev-parse", "--verify", "--quiet", "HEAD"],
                          capture_output=True).returncode == 0


def has_commit(commit):
    return subprocess.run(["git", "-C", SUITE_DIR, "cat-file", "-e", f"{commit}^{{commit}}"],
                          capture_output=True).returncode == 0


def fetch_r8():
    download(R8_URL, R8_JAR, R8_SHA256)


def fetch_node_deps():
    """`npm ci` in fixtures/js/ once its lockfile exists."""
    if not os.path.isfile(os.path.join(JS_FIXTURES, "package-lock.json")):
        log("fixtures/js/package-lock.json not present, skipping npm ci")
        return
    log("npm ci in fixtures/js/")
    run(["npm", "ci", "--ignore-scripts"], cwd=JS_FIXTURES)


def fetch_tofu():
    """OpenTofu's release tarball (sha256 of D13), unpacked into .cache/tools/tofu/."""
    tarball = os.path.join(TOOLS, TOFU_TARBALL)
    download(TOFU_URL, tarball, TOFU_SHA256)
    if os.path.isfile(TOFU) and tofu_version() == TOFU_VERSION:
        log(f"OpenTofu {TOFU_VERSION} already unpacked")
        return
    if os.path.exists(TOFU_DIR):
        shutil.rmtree(TOFU_DIR)
    os.makedirs(TOFU_DIR)
    with tarfile.open(tarball) as archive:
        archive.extractall(TOFU_DIR, filter="data")
    if not os.path.isfile(TOFU):
        raise FetchError(f"{TOFU_TARBALL} has no `tofu` binary")
    os.chmod(TOFU, 0o755)
    version = tofu_version()
    if version != TOFU_VERSION:
        raise FetchError(f"unpacked OpenTofu reports {version!r}, expected {TOFU_VERSION}")
    log(f"OpenTofu {TOFU_VERSION} in {os.path.relpath(TOFU_DIR, ROOT)}")


def tofu_version():
    """The version `tofu version` reports, or None when it does not run."""
    try:
        out = run([TOFU, "version"])
    except FetchError:
        return None
    first = out.splitlines()[0] if out else ""
    return first.removeprefix("OpenTofu v").strip() or None


def tofu_init():
    """`tofu init` of deploy/tofu/ (kreuzwerker/docker as pinned in .terraform.lock.hcl), with the
    provider kept in .cache/tofu-plugins/."""
    os.makedirs(TOFU_PLUGIN_CACHE, exist_ok=True)
    env = dict(os.environ, TF_PLUGIN_CACHE_DIR=TOFU_PLUGIN_CACHE, TF_IN_AUTOMATION="1")
    cmd = [TOFU, f"-chdir={TOFU_MODULE}", "init", "-input=false", "-no-color"]
    log("tofu init in deploy/tofu/")
    try:
        result = subprocess.run(cmd, capture_output=True, text=True, env=env)
    except FileNotFoundError as e:
        raise FetchError(f"`{TOFU}` not found: {e}") from e
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise FetchError(f"tofu init exited {result.returncode}: {detail}")


def fetch_images():
    """`docker pull` of every image the environment and the rastro image need."""
    for image in SERVICE_IMAGES + BUILD_IMAGES:
        if subprocess.run(["docker", "image", "inspect", image], capture_output=True).returncode == 0:
            log(f"image {image} already present")
            continue
        log(f"docker pull {image}")
        run(["docker", "pull", "--quiet", image])


# Steps in order.
STEPS = [
    ("tc39/source-map-tests", fetch_suite),
    (f"R8 {R8_VERSION}", fetch_r8),
    ("Node dependencies", fetch_node_deps),
    (f"OpenTofu {TOFU_VERSION}", fetch_tofu),
    ("OpenTofu providers", tofu_init),
    ("Docker images", fetch_images),
]


def main():
    for name, step in STEPS:
        try:
            step()
        except FetchError as e:
            print(f"fetch: {name}: {e}", file=sys.stderr)
            return 1
    log("ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
