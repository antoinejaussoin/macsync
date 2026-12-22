#!/usr/bin/env bash
# Build a Linux release binary, copy it to the backup box, and restart the daemon.
# Never reads, writes, copies, or deletes the remote config.toml.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
LINUX_DIR="$ROOT/linux"
HOST="${LINUX_HOST:-prunes}"
REMOTE_DIR="${LINUX_REMOTE_DIR:-/home/antoine/macsync}"
TARGET="${LINUX_TARGET:-x86_64-unknown-linux-gnu}"
# Always build into linux/target, even if the caller has CARGO_TARGET_DIR set.
unset CARGO_TARGET_DIR
BIN="$LINUX_DIR/target/$TARGET/release/macsync"
REMOTE_BIN="$REMOTE_DIR/macsync"
REMOTE_NEW="$REMOTE_DIR/macsync.new"

die() {
	echo "error: $*" >&2
	exit 1
}

need() {
	command -v "$1" >/dev/null 2>&1 || die "$1 is required"
}

need ssh
need scp
need cargo
need rustup

if [[ "$(uname -s)" == Darwin ]]; then
	need zig
	export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$LINUX_DIR/scripts/zig-cc"
fi

rustup target list --installed | grep -qx "$TARGET" \
	|| die "missing Rust target $TARGET (rustup target add $TARGET)"

echo "==> Building release $TARGET"
(
	cd "$LINUX_DIR"
	cargo build --release --target "$TARGET"
)
[[ -x "$BIN" ]] || die "build did not produce $BIN"
file "$BIN" | grep -q 'ELF .* x86-64' || die "built binary is not a Linux x86-64 ELF: $(file "$BIN")"

echo "==> Checking remote $HOST:$REMOTE_DIR"
ssh -o BatchMode=yes "$HOST" "test -d '$REMOTE_DIR'" \
	|| die "remote directory $REMOTE_DIR does not exist"
CONFIG_SUM_BEFORE="$(ssh -o BatchMode=yes "$HOST" "sha256sum '$REMOTE_DIR/config.toml'")" \
	|| die "remote config.toml is missing; refusing to continue"
echo "    config.toml sha256: ${CONFIG_SUM_BEFORE%% *}"

echo "==> Copying binary only (config.toml is not touched)"
scp -q "$BIN" "$HOST:$REMOTE_NEW"
ssh -o BatchMode=yes "$HOST" "chmod 755 '$REMOTE_NEW'"

echo "==> Stopping daemon"
ssh -o BatchMode=yes "$HOST" "systemctl --user stop macsync"

echo "==> Installing binary"
ssh -o BatchMode=yes "$HOST" "mv -f '$REMOTE_NEW' '$REMOTE_BIN'"

echo "==> Ensuring systemd unit starts macsync --daemon"
ssh -o BatchMode=yes "$HOST" bash -s <<EOF
set -euo pipefail
unit="\$HOME/.config/systemd/user/macsync.service"
mkdir -p "\$HOME/.config/systemd/user"
if [[ -f "\$unit" ]]; then
	if grep -q '^ExecStart=.*/macsync --daemon\$' "\$unit"; then
		echo "    unit already uses --daemon"
	else
		sed -i 's|^ExecStart=.*macsync.*|ExecStart=$REMOTE_BIN --daemon|' "\$unit"
		echo "    updated ExecStart to $REMOTE_BIN --daemon"
	fi
else
	cat > "\$unit" <<UNIT
[Unit]
Description=MacSync rsync snapshot daemon
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=$REMOTE_BIN --daemon
ExecReload=/bin/kill -HUP \$MAINPID
Restart=on-failure
RestartSec=10

[Install]
WantedBy=default.target
UNIT
	echo "    wrote \$unit"
fi
systemctl --user daemon-reload
systemctl --user enable macsync >/dev/null
EOF

echo "==> Starting daemon"
ssh -o BatchMode=yes "$HOST" "systemctl --user start macsync"
sleep 1

CONFIG_SUM_AFTER="$(ssh -o BatchMode=yes "$HOST" "sha256sum '$REMOTE_DIR/config.toml'")"
[[ "$CONFIG_SUM_BEFORE" == "$CONFIG_SUM_AFTER" ]] \
	|| die "config.toml changed during deploy; this should never happen"

echo "==> Remote status"
ssh -o BatchMode=yes "$HOST" "systemctl --user --no-pager --full status macsync"
ssh -o BatchMode=yes "$HOST" "ps -o pid,cmd -C macsync"
ssh -o BatchMode=yes "$HOST" "systemctl --user is-active --quiet macsync" \
	|| die "daemon is not active after restart"
echo "Deployed $BIN to $HOST:$REMOTE_BIN"
echo "config.toml was left unchanged"
