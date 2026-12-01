.PHONY: all dev dev-check prod test check clean health packages

all: check

# Development Mode: Launch MeshFS, PMBS, and the Showcase locally in isolation
dev:
	@bash scripts/dev.sh

# Dev Auto-Check Mode: Verify clean startup and shutdown without manual intervention
dev-check:
	@bash scripts/dev.sh --check

# Production Mode: Build LTO release binaries, generate all Debian (.deb) packages, and build web bundle
prod:
	@bash scripts/prod.sh

# Build all Debian packages
packages:
	@bash packaging/build-all-debs.sh

# Generate both Debian APT repositories (DEV channel and PROD channel)
apt-all:
	@bash packaging/generate-apt-repos.sh all

apt-dev:
	@bash packaging/generate-apt-repos.sh dev

apt-prod:
	@bash packaging/generate-apt-repos.sh prod

# Run all Rust workspace unit tests
test:
	@cargo test --workspace

# Fast syntax and type check
check:
	@cargo check --workspace

# Service health audit (HTTP + Unix sockets)
health:
	@bash scripts/healthcheck.sh

# Clean build binaries and artifacts
clean:
	@cargo clean
	@rm -rf data/dev/* dist/*
