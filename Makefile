.PHONY: run install build check test fmt

run:
	cargo run

install:
	./scripts/install.sh

build:
	cargo build

check:
	cargo check

test:
	cargo test

fmt:
	cargo fmt
