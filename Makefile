.PHONY: build test lint deb release install

build:
	cargo build --release --locked

test:
	cargo test --locked

lint:
	cargo fmt --check
	cargo clippy --all-targets --locked -- -D warnings

deb:
	packaging/build-deb.sh

release:
	packaging/release.sh

install: deb
	sudo apt install ./target/avowatt_*.deb
