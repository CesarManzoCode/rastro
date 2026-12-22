#!/usr/bin/env python3
"""IAC: the OpenTofu module of deploy/tofu/ validates and plans against the running environment.

Contract §8 and §9 (IAC row).

1. Exit 77 when `.cache/tools/tofu/tofu` (from `make fetch`) is missing or Docker is not reachable.
2. `scripts/env.py reset`.
3. `tofu -chdir=deploy/tofu validate -no-color` and
   `tofu -chdir=deploy/tofu plan -input=false -lock=false -no-color` with the same variables that
   `scripts/env.py` applies.

Prints `IAC validate=<code> plan=<code>` and writes `build/reports/iac.json` with both outputs.
Exit 0 when both codes are 0.
"""

import os
import subprocess
import sys

from lib import service

NAME = "iac"
TOFU = os.path.join(service.ROOT, ".cache", "tools", "tofu", "tofu")
MODULE = os.path.join(service.ROOT, "deploy", "tofu")
PLUGIN_CACHE = os.path.join(service.ROOT, ".cache", "tofu-plugins")
OUTPUT_TAIL = 20000


# --- Pure helpers (covered by verify/test_service_scripts.py) ---------------------------------


def validate_command(tofu=TOFU):
    return [tofu, "-chdir=deploy/tofu", "validate", "-no-color"]


def plan_command(tofu=TOFU, repo_root=service.ROOT):
    return [tofu, "-chdir=deploy/tofu", "plan", "-input=false", "-lock=false", "-no-color",
            f"-var=repo_root={repo_root}"]


def summary_line(validate_code, plan_code):
    return f"IAC validate={validate_code} plan={plan_code}"


def passes(validate_code, plan_code):
    return validate_code == 0 and plan_code == 0


# --- I/O --------------------------------------------------------------------------------------


def run_tofu(cmd):
    os.makedirs(PLUGIN_CACHE, exist_ok=True)
    env = dict(os.environ, TF_PLUGIN_CACHE_DIR=PLUGIN_CACHE, TF_IN_AUTOMATION="1")
    result = subprocess.run(cmd, cwd=service.ROOT, env=env, capture_output=True, text=True)
    return {"command": [service.rel(cmd[0])] + cmd[1:], "exit_code": result.returncode,
            "stdout": result.stdout[-OUTPUT_TAIL:], "stderr": result.stderr[-OUTPUT_TAIL:]}


def main():
    try:
        if not os.access(TOFU, os.X_OK):
            raise service.Skip(f"{service.rel(TOFU)} missing; run `make fetch`")
        service.prepare()
        validate = run_tofu(validate_command())
        plan = run_tofu(plan_command())
    except (service.Skip, service.Failure, OSError) as e:
        return service.abort(NAME, "iac", e)

    line = summary_line(validate["exit_code"], plan["exit_code"])
    exit_code = 0 if passes(validate["exit_code"], plan["exit_code"]) else 1
    return service.finish(NAME, [line], exit_code, {"outputs": {"validate": validate, "plan": plan}})


if __name__ == "__main__":
    sys.exit(main())
