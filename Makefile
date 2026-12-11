# make            build release
# make install    build + install for this user (Linux launcher entry / macOS rusted.app, plus `rusted` command)
# make uninstall  remove it again
# make check      what CI runs: build, test, clippy
#
# PREFIX=~/.local by default; the `rusted` command goes to $(PREFIX)/bin.

PREFIX ?= $(HOME)/.local
export PREFIX

.PHONY: build install uninstall run test check clean

build:
	cargo build --release --locked

install: build
	sh scripts/install.sh install

uninstall:
	sh scripts/install.sh uninstall

run:
	cargo run -- .

test:
	cargo test --locked

check:
	cargo build --locked
	cargo test --locked
	cargo clippy --locked

clean:
	cargo clean
