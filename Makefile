.PHONY: test lint ci smoke

test:
	cargo test --workspace
	npm --prefix apps/github-app test

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	npm --prefix apps/github-app run lint
	npm --prefix apps/github-app run typecheck

ci: lint test

smoke:
	./scripts/smoke.sh
