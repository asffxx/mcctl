.PHONY: fmt fmt-check lint test snapshot build release install audit check qc clean

CARGO ?= cargo

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all -- --check

lint:
	$(CARGO) clippy --all-targets -- -D warnings

test:
	$(CARGO) test --all

snapshot:
	# Writes /tmp/mcctl-views-<size>.txt for all views at four terminal sizes.
	$(CARGO) test --release dump_all_views -- --ignored

build:
	$(CARGO) build --release

release: check snapshot build
	@echo "Release binary: target/release/mcctl-rs"

install:
	bash install.sh

audit:
	$(CARGO) deny check
	$(CARGO) audit

check: fmt-check lint test build

qc: check snapshot audit

clean:
	$(CARGO) clean
