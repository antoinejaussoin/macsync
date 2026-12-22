.PHONY: build release test linux-amd64 macos clean deploy-linux

TARGET_LINUX ?= x86_64-unknown-linux-gnu

LINUX_HOST ?= 192.168.0.251
# Directory on the remote that holds the binary, Makefile, config, state, logs.
LINUX_REMOTE_DIR ?= /home/antoine/macsync
LINUX_BIN := target/$(TARGET_LINUX)/release/macsync

# macOS has no GNU ld; use zig as the Linux cross linker.
ifeq ($(shell uname -s),Darwin)
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER := $(CURDIR)/scripts/zig-cc
endif

build:
	cargo build

release:
	cargo build --release

test:
	cargo test

# Cross-compile (or native build) for Ubuntu/amd64.
#   rustup target add x86_64-unknown-linux-gnu
# On macOS: brew install zig  (Makefile points cargo at scripts/zig-cc)
linux-amd64:
	@if [ "$$(uname -s)" = Darwin ] && ! command -v zig >/dev/null 2>&1; then \
		echo "error: zig is required to cross-compile from macOS."; \
		echo "  brew install zig"; \
		exit 1; \
	fi
	cargo build --release --target $(TARGET_LINUX)

# Native host build (macOS or Linux).
macos: release

deploy-linux: linux-amd64
	ssh $(LINUX_HOST) 'mkdir -p "$(LINUX_REMOTE_DIR)"'
	rsync -a -e ssh \
		"$(LINUX_BIN)" \
		deploy/Makefile \
		config.example.toml \
		$(LINUX_HOST):"$(LINUX_REMOTE_DIR)/"
	@echo "Deployed to $(LINUX_HOST):$(LINUX_REMOTE_DIR)/"
	@echo "  macsync, Makefile, config.example.toml"
	@echo "On the box: cd $(LINUX_REMOTE_DIR)"
	@echo "            cp -n config.example.toml config.toml  # once"
	@echo "            make install-service"

clean:
	cargo clean
