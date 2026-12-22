# MacSync (Rust TUI and daemon)

`macsync` keeps dated snapshots of folders with rsync and hard links (`--link-dest`). Unchanged files share disk blocks, the same idea as Time Machine.

Running `macsync` with no arguments opens the TUI. The scheduler is `macsync --daemon`. That daemon runs as **your** user: a systemd user service on Linux, or a LaunchAgent on macOS. Install or uninstall it from the TUI daemon screen.

Sources may be a local folder or `user@host:path`. Destinations are always a local snapshot root.

## Requirements

- GNU `rsync` **3.1 or newer** (not Apple openrsync)
- `openssh-client` / OpenSSH for remote sources
- `curl` for optional [ntfy.sh](https://ntfy.sh) notifications

On Ubuntu:

```bash
sudo apt update
sudo apt install -y rsync openssh-client curl
rsync --version   # confirm 3.1+
```

On macOS, install Homebrew rsync. Apple’s `/usr/bin/rsync` is openrsync and is rejected. If `rsync_path` is missing or openrsync, macsync looks for `/opt/homebrew/bin/rsync` and `/usr/local/bin/rsync`.

```bash
brew install rsync
```

On each remote host: GNU rsync 3.1+ and an SSH login that can **read** the source folders. On a Mac remote, set:

```toml
remote_rsync_path = "/opt/homebrew/bin/rsync"
```

## Build

Host build (macOS or Linux):

```bash
make release
# binary: target/release/macsync
```

The version string lives in the repo-root `VERSION` file. Edit that file and rebuild; `macsync --version` and the TUI header show it.

Cross-compile for Ubuntu amd64:

```bash
rustup target add x86_64-unknown-linux-gnu
make linux-amd64
# binary: target/x86_64-unknown-linux-gnu/release/macsync
```

On Ubuntu amd64 that uses the host linker. From macOS, `make linux-amd64` uses `zig` as the cross linker (`brew install zig`).

## Install the binary

```bash
mkdir -p ~/.local/bin
install -m 755 macsync ~/.local/bin/macsync
```

## SSH (your key)

For remote sources, macsync runs `ssh -o BatchMode=yes` so `~/.ssh/config` Host aliases work. It will not prompt for a new host key.

```bash
ssh -o BatchMode=yes antoine@mini 'echo ok'
```

Only set `[ssh] identity_file` / `port` when you need to override ssh_config.

## Config

`config.toml` lives **next to the binary** (same directory). `MACSYNC_CONFIG` overrides if set. If the file is missing, `macsync` creates an empty one. Open the TUI and press `a` to add the first project.

| Path | Purpose |
|------|---------|
| `<dir-of-macsync>/config.toml` | Config |
| `<dir-of-macsync>/state.toml` | Last run, scheduler anchor, cached snapshot sizes |
| `<dir-of-macsync>/logs/<id>.log` | Per-pair logs |

Each `[[pair]]` needs:

- `source` = absolute local path, or `user@host:absolute/path`
- `destination` = **absolute local** directory that holds dated snapshots. Create it first.

Empty `backup_schedule` / `integrity_schedule` means that job is manual only. The TUI shows the cron formula and an English translation, for example `0 4 * * 0 (every Sunday at 4am)`.

## TUI

```bash
macsync
# same as:
macsync --interactive
```

The TUI needs a terminal. Cheap stats (snapshot count, last run, free space, cached sizes) refresh without walking backup trees. After a successful backup, macsync measures the new snapshot and stores that unique size in `state.toml`. Press **m** to fill any missing snapshot sizes. Those sizes are saved as each snapshot finishes, so cancelling Measure keeps the snapshots already done. Finished snapshots do not change, so cached sizes stay valid until retention deletes an older snapshot. Incomplete `.inprogress-*` folders are never measured. Source folder size is separate: press **M** on a project with a local source.

Useful keys:

| Key | Action |
| --- | --- |
| `enter` | Open the selected project |
| `b` / `B` | Back up the selected pair / all enabled pairs |
| `m` | Measure unique snapshot sizes |
| `M` | Measure local source folder size |
| `i` | Integrity check |
| `c` / `g` | Edit pair config / global settings |
| `e` | Show and copy a restore `rsync` command |
| `d` | Delete the selected snapshot (asks for confirmation) |
| `d` | Daemon view |
| `i` / `u` | On the daemon screen: install or uninstall the user service |
| `x` | Cancel the current job and clear the TUI queue |
| `J` | Maximize or minimize the job view |
| `esc` | Minimize the job view, or go back |
| `?` | Help |
| `q` | Quit from Home |

While a job is running, a red status bar appears under the header for both TUI jobs and daemon jobs. The job view starts maximized; minimize it to keep working on the project screen, with progress and the job log in the bottom panel.

Mouse click selects a row; click again opens it. Keyboard covers every action.

If the daemon is already running, the TUI can still start a backup. A lock file prevents two rsync jobs at once; the TUI waits and shows the wait list.

## Deploy to the Linux box

From the repo root, on a machine that can `ssh prunes`:

```bash
scripts/deploy-linux.sh
```

That builds a Linux release binary, copies **only** the binary to `/home/antoine/macsync/macsync`, updates the user unit to `macsync --daemon` if needed, and restarts the daemon. It never modifies or deletes `config.toml`. Override with `LINUX_HOST` and `LINUX_REMOTE_DIR`.

## Deploy to the Mac

From the repo root, on a Mac that can `ssh mini`:

```bash
scripts/deploy-macos.sh
```

That builds a macOS release binary for the remote architecture, copies **only** the binary to `/Users/antoine/macsync/macsync`, and restarts the LaunchAgent when `config.toml` already has at least one project. It never modifies or deletes `config.toml`. Override with `MAC_HOST` and `MAC_REMOTE_DIR`. If the remote config is missing or empty, the script leaves the daemon stopped so you can open the TUI, add a project, and install the LaunchAgent.

## Daemon

The scheduler is `macsync --daemon`. From the TUI, press `d` then `i` to install and start the user service, or `u` to uninstall it. The same actions are available as:

```bash
macsync --install-daemon
macsync --uninstall-daemon
```

Install writes a user-level service that starts **this** binary with `--daemon`, then starts it. Add at least one project and save before installing.

On Linux the service is a systemd user unit at `~/.config/systemd/user/macsync.service`. Install tries `loginctl enable-linger` so the daemon can keep running after logout.

On macOS the service is a LaunchAgent at `~/Library/LaunchAgents/com.macsync.daemon.plist`. Logs go to `<data-dir>/logs/daemon.log`.

`make deploy-linux` copies `macsync`, a `Makefile`, and `config.example.toml` into `/home/antoine/macsync/` (override with `LINUX_REMOTE_DIR`). On the Linux box you can still install with Make:

```bash
cd ~/macsync
cp -n config.example.toml config.toml   # once, then edit
make install-service                    # linger + systemd --user unit + enable --now
```

If you installed an older unit that ran bare `macsync`, reinstall the service or change `ExecStart`.

```bash
systemctl --user status macsync
journalctl --user -u macsync -f
systemctl --user reload macsync    # SIGHUP — reread config
systemctl --user stop macsync
```

## Notifications (ntfy.sh)

Set a topic in `config.toml`, or in the TUI with `g` (settings). Empty topic turns alerts off.

```toml
[notify]
topic = "https://ntfy.sh/your-secret-topic"
mount_remind_hours = 6
```

macsync posts to that topic when a backup fails, an integrity check fails, or a destination is missing or unmounted. Mount alerts repeat at most once every `mount_remind_hours` while the destination stays unavailable. Cancelled jobs do not notify.

```bash
macsync --test-notify
```

In the TUI settings screen, `ctrl-t` sends the same test notification.

## Notes

- Only one rsync runs at a time (pairs are sequential). The TUI and daemon share that lock.
- Destination must be local; hard links and retention live on this disk.
- Snapshot names look like `2026-10-11T081300`; `latest` is a relative symlink updated only after a successful run.
- Unique size of the first snapshot is about its full allocated size. Later snapshots count only files whose inode first appears there, so hard-linked files are not counted again.
