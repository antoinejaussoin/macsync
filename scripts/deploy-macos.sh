#!/usr/bin/env bash
# Build a macOS release binary, copy it to the Mac host, and restart the daemon
# when config.toml already has at least one project. Never reads, writes,
# copies, or deletes the remote config.toml.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MAC_DIR="$ROOT/linux"
HOST="${MAC_HOST:-mini}"
REMOTE_DIR="${MAC_REMOTE_DIR:-/Users/antoine/macsync}"
# Always build into linux/target, even if the caller has CARGO_TARGET_DIR set.
unset CARGO_TARGET_DIR
REMOTE_BIN="$REMOTE_DIR/macsync"
REMOTE_NEW="$REMOTE_DIR/macsync.new"
LAUNCHD_LABEL="com.macsync.daemon"
SSH=(ssh -o BatchMode=yes -o ClearAllForwardings=yes)
SCP=(scp -q -o BatchMode=yes -o ClearAllForwardings=yes)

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
need file

[[ "$(uname -s)" == Darwin ]] || die "macOS binaries must be built on a Mac"

echo "==> Checking remote $HOST"
REMOTE_OS="$("${SSH[@]}" "$HOST" "uname -s")" || die "cannot ssh to $HOST"
REMOTE_ARCH="$("${SSH[@]}" "$HOST" "uname -m")" || die "cannot read remote architecture"
[[ "$REMOTE_OS" == Darwin ]] || die "$HOST is $REMOTE_OS, not Darwin"

case "$REMOTE_ARCH" in
	arm64 | aarch64)
		TARGET="aarch64-apple-darwin"
		FILE_ARCH="arm64"
		;;
	x86_64)
		TARGET="x86_64-apple-darwin"
		FILE_ARCH="x86_64"
		;;
	*)
		die "unsupported remote architecture: $REMOTE_ARCH"
		;;
esac

LOCAL_HOST="$(rustc -vV | sed -n 's/^host: //p')"
if [[ "$TARGET" == "$LOCAL_HOST" ]]; then
	BIN="$MAC_DIR/target/release/macsync"
	echo "==> Building release $TARGET"
	(
		cd "$MAC_DIR"
		cargo build --release
	)
else
	rustup target list --installed | grep -qx "$TARGET" \
		|| die "missing Rust target $TARGET (rustup target add $TARGET)"
	BIN="$MAC_DIR/target/$TARGET/release/macsync"
	echo "==> Building release $TARGET"
	(
		cd "$MAC_DIR"
		cargo build --release --target "$TARGET"
	)
fi
[[ -x "$BIN" ]] || die "build did not produce $BIN"
file "$BIN" | grep -Eq "Mach-O 64-bit executable ${FILE_ARCH}" \
	|| die "built binary is not a macOS ${FILE_ARCH} Mach-O: $(file "$BIN")"

echo "==> Checking remote $HOST:$REMOTE_DIR"
"${SSH[@]}" "$HOST" "test -d '$REMOTE_DIR'" \
	|| die "remote directory $REMOTE_DIR does not exist"

CONFIG_PRESENT=0
CONFIG_SUM_BEFORE=""
if "${SSH[@]}" "$HOST" "test -f '$REMOTE_DIR/config.toml'"; then
	CONFIG_PRESENT=1
	CONFIG_SUM_BEFORE="$("${SSH[@]}" "$HOST" "if command -v sha256sum >/dev/null 2>&1; then sha256sum '$REMOTE_DIR/config.toml'; else shasum -a 256 '$REMOTE_DIR/config.toml'; fi")" \
		|| die "could not hash remote config.toml"
	echo "    config.toml sha256: ${CONFIG_SUM_BEFORE%% *}"
else
	echo "    config.toml is missing; the TUI will create an empty one"
fi

echo "==> Copying binary only (config.toml is not touched)"
"${SCP[@]}" "$BIN" "$HOST:$REMOTE_NEW"
"${SSH[@]}" "$HOST" "chmod 755 '$REMOTE_NEW' && (xattr -d com.apple.quarantine '$REMOTE_NEW' 2>/dev/null || true)"

AGENT_INSTALLED=0
if "${SSH[@]}" "$HOST" "test -f \"\$HOME/Library/LaunchAgents/${LAUNCHD_LABEL}.plist\""; then
	AGENT_INSTALLED=1
	echo "==> Stopping daemon"
	"${SSH[@]}" "$HOST" bash -s <<EOF
set -euo pipefail
uid="\$(id -u)"
plist="\$HOME/Library/LaunchAgents/${LAUNCHD_LABEL}.plist"
launchctl bootout "gui/\$uid/${LAUNCHD_LABEL}" >/dev/null 2>&1 || true
launchctl bootout "user/\$uid/${LAUNCHD_LABEL}" >/dev/null 2>&1 || true
launchctl unload -w "\$plist" >/dev/null 2>&1 || true
EOF
fi

echo "==> Installing binary"
"${SSH[@]}" "$HOST" "mv -f '$REMOTE_NEW' '$REMOTE_BIN'"
"${SSH[@]}" "$HOST" "'$REMOTE_BIN' --help" >/dev/null \
	|| die "copied binary did not run on $HOST"

HAS_PAIRS=0
if [[ "$CONFIG_PRESENT" -eq 1 ]] && "${SSH[@]}" "$HOST" "grep -q '^\\[\\[pair\\]\\]' '$REMOTE_DIR/config.toml'"; then
	HAS_PAIRS=1
fi

if [[ "$HAS_PAIRS" -eq 1 ]]; then
	echo "==> Ensuring LaunchAgent starts macsync --daemon"
	"${SSH[@]}" "$HOST" bash -s <<EOF
set -euo pipefail
plist="\$HOME/Library/LaunchAgents/${LAUNCHD_LABEL}.plist"
log_dir="$REMOTE_DIR/logs"
log_path="\$log_dir/daemon.log"
uid="\$(id -u)"
mkdir -p "\$HOME/Library/LaunchAgents" "\$log_dir"
if [[ -f "\$plist" ]] && grep -q "<string>$REMOTE_BIN</string>" "\$plist" && grep -q "<string>--daemon</string>" "\$plist"; then
	echo "    plist already uses --daemon"
else
	cat > "\$plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>${LAUNCHD_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>$REMOTE_BIN</string>
        <string>--daemon</string>
    </array>
    <key>WorkingDirectory</key>
    <string>$REMOTE_DIR</string>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ProcessType</key>
    <string>Background</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>$REMOTE_DIR:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    </dict>
    <key>StandardOutPath</key>
    <string>\$log_path</string>
    <key>StandardErrorPath</key>
    <string>\$log_path</string>
</dict>
</plist>
PLIST
	echo "    wrote \$plist"
fi
launchctl bootout "gui/\$uid/${LAUNCHD_LABEL}" >/dev/null 2>&1 || true
launchctl bootout "user/\$uid/${LAUNCHD_LABEL}" >/dev/null 2>&1 || true
if ! launchctl bootstrap "gui/\$uid" "\$plist" >/dev/null 2>&1; then
	if ! launchctl bootstrap "user/\$uid" "\$plist" >/dev/null 2>&1; then
		launchctl load -w "\$plist"
	fi
fi
EOF

	echo "==> Starting daemon"
	sleep 1

	if [[ "$CONFIG_PRESENT" -eq 1 ]]; then
		CONFIG_SUM_AFTER="$("${SSH[@]}" "$HOST" "if command -v sha256sum >/dev/null 2>&1; then sha256sum '$REMOTE_DIR/config.toml'; else shasum -a 256 '$REMOTE_DIR/config.toml'; fi")"
		[[ "$CONFIG_SUM_BEFORE" == "$CONFIG_SUM_AFTER" ]] \
			|| die "config.toml changed during deploy; this should never happen"
	fi

	echo "==> Remote status"
	"${SSH[@]}" "$HOST" "launchctl print gui/\$(id -u)/${LAUNCHD_LABEL} 2>/dev/null || launchctl print user/\$(id -u)/${LAUNCHD_LABEL}"
	"${SSH[@]}" "$HOST" "ps -ax -o pid,command | grep '[m]acsync --daemon' || true"
	"${SSH[@]}" "$HOST" "launchctl print gui/\$(id -u)/${LAUNCHD_LABEL} >/dev/null 2>&1 || launchctl print user/\$(id -u)/${LAUNCHD_LABEL} >/dev/null 2>&1" \
		|| die "daemon is not loaded after restart"
	"${SSH[@]}" "$HOST" "pgrep -f '$REMOTE_BIN --daemon' >/dev/null" \
		|| die "daemon is not running after restart; check $REMOTE_DIR/logs/daemon.log"
else
	if [[ "$AGENT_INSTALLED" -eq 1 ]]; then
		echo "==> LaunchAgent left stopped (config has no projects yet)"
	fi
	if [[ "$CONFIG_PRESENT" -eq 1 ]]; then
		CONFIG_SUM_AFTER="$("${SSH[@]}" "$HOST" "if command -v sha256sum >/dev/null 2>&1; then sha256sum '$REMOTE_DIR/config.toml'; else shasum -a 256 '$REMOTE_DIR/config.toml'; fi")"
		[[ "$CONFIG_SUM_BEFORE" == "$CONFIG_SUM_AFTER" ]] \
			|| die "config.toml changed during deploy; this should never happen"
	fi
	echo "==> Remote status"
	"${SSH[@]}" "$HOST" "ls -l '$REMOTE_BIN'"
	echo "Daemon was not started."
	echo "On the Mac: ssh $HOST"
	echo "            $REMOTE_BIN"
	echo "            add a project, then install the daemon from the TUI (d then i)"
fi

echo "Deployed $BIN to $HOST:$REMOTE_BIN"
if [[ "$CONFIG_PRESENT" -eq 1 ]]; then
	echo "config.toml was left unchanged"
else
	echo "config.toml was not present and was not created"
fi
