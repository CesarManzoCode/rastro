# Single check entry point: format, types (clippy), tests and crate boundaries.
# Rust steps are skipped until the Cargo workspace exists.
.PHONY: check fetch env-up env-down

FORBIDDEN_CORE_DEPS := tokio|rdkafka|rdkafka-sys|clickhouse|axum|hyper|reqwest|prometheus-client

check:
	@test ! -f Cargo.toml || cargo fmt --all --check
	@test ! -f Cargo.toml || cargo clippy --workspace --all-targets --locked -- -D warnings
	@test ! -f Cargo.toml || cargo test --workspace --locked
	@test ! -f Cargo.toml || { t=$$(cargo tree -p rastro-core -e normal --prefix none --locked) && ! printf '%s\n' "$$t" | grep -Eq '^($(FORBIDDEN_CORE_DEPS)) '; }
	@for d in verify scripts; do test ! -d $$d || python3 -m compileall -q $$d || exit 1; done
	@test ! -d verify || python3 -m unittest discover -s verify -p 'test_*.py' -q || [ $$? -eq 5 ]
	@echo "check: ok"

# Pinned external inputs (suites, tools, Node dependencies) into .cache/.
fetch:
	python3 scripts/fetch.py

# Local environment of contract §8 (Docker, OpenTofu, Prometheus, Grafana).
env-up:
	python3 scripts/env.py up

env-down:
	python3 scripts/env.py down
