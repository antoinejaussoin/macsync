use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::lock::{daemon_status, pid_alive, read_daemon_pid};
use crate::paths::{config_path, data_dir, home};
#[cfg(target_os = "macos")]
use crate::paths::logs_dir;
use crate::rsync::{check_rsync, resolve_rsync_path};

#[cfg(target_os = "macos")]
pub const LAUNCHD_LABEL: &str = "com.macsync.daemon";
#[cfg(not(target_os = "macos"))]
const LAUNCHD_LABEL: &str = "com.macsync.daemon";

#[derive(Debug, Clone)]
pub struct ServiceInfo {
    pub backend: &'static str,
    pub installed: bool,
    pub unit_path: PathBuf,
}

pub fn service_info() -> ServiceInfo {
    let unit_path = unit_path();
    ServiceInfo {
        backend: backend_name(),
        installed: unit_path.is_file(),
        unit_path,
    }
}

pub fn backend_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "launchd"
    }
    #[cfg(target_os = "linux")]
    {
        "systemd"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        "unsupported"
    }
}

pub fn install_daemon() -> Result<String, String> {
    preflight()?;
    let exe = current_binary()?;
    let workdir = exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let env_vars = service_env(&exe);
    let already = service_info().installed;
    let (pid, alive) = daemon_status();
    if alive && !service_is_active() {
        return Err(format!(
            "daemon already running as pid {}; stop it before installing the service",
            pid.unwrap_or(0)
        ));
    }

    #[cfg(target_os = "linux")]
    {
        install_linux(&exe, &workdir, &env_vars, already)
    }
    #[cfg(target_os = "macos")]
    {
        install_macos(&exe, &workdir, &env_vars, already)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (exe, workdir, env_vars, already);
        Err("daemon install is supported on Linux and macOS".into())
    }
}

pub fn uninstall_daemon() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        uninstall_linux()
    }
    #[cfg(target_os = "macos")]
    {
        uninstall_macos()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err("daemon uninstall is supported on Linux and macOS".into())
    }
}

fn preflight() -> Result<(), String> {
    let cfg_path = config_path();
    if !cfg_path.is_file() {
        return Err(format!(
            "missing {}; open the TUI, add a project, and save first",
            cfg_path.display()
        ));
    }
    let mut cfg = Config::load(&cfg_path).map_err(|e| e.0)?;
    cfg.require_pairs().map_err(|e| e.0)?;
    cfg.rsync_path = resolve_rsync_path(&cfg.rsync_path);
    check_rsync(&cfg.rsync_path).map_err(|e| e.0)?;
    Ok(())
}

fn current_binary() -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|e| format!("could not resolve this binary: {e}"))?;
    Ok(fs::canonicalize(&exe).unwrap_or(exe))
}

fn service_env(exe: &Path) -> Vec<(String, String)> {
    let mut vars = vec![("PATH".into(), service_path(exe))];
    if let Some(value) = env::var_os("MACSYNC_CONFIG") {
        vars.push(("MACSYNC_CONFIG".into(), value.to_string_lossy().into_owned()));
    }
    if let Some(value) = env::var_os("MACSYNC_HOME") {
        vars.push(("MACSYNC_HOME".into(), value.to_string_lossy().into_owned()));
    }
    vars
}

fn service_path(exe: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(dir) = exe.parent() {
        parts.push(dir.display().to_string());
    }
    if let Ok(cfg) = Config::load(&config_path()) {
        let rsync = resolve_rsync_path(&cfg.rsync_path);
        if let Some(dir) = Path::new(&rsync).parent() {
            let dir = dir.display().to_string();
            if !dir.is_empty() && !parts.iter().any(|p| p == &dir) {
                parts.push(dir);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for extra in [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ] {
            if !parts.iter().any(|p| p == extra) {
                parts.push(extra.into());
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        for extra in ["/usr/local/bin", "/usr/bin", "/bin"] {
            if !parts.iter().any(|p| p == extra) {
                parts.push(extra.into());
            }
        }
    }
    parts.join(":")
}

fn unit_path() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home()
            .join("Library/LaunchAgents")
            .join(format!("{LAUNCHD_LABEL}.plist"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        home()
            .join(".config/systemd/user")
            .join("macsync.service")
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn systemd_unit(exe: &Path, workdir: &Path, env_vars: &[(String, String)]) -> String {
    let mut lines = vec![
        "[Unit]".into(),
        "Description=MacSync rsync snapshot daemon".into(),
        "After=network-online.target".into(),
        "Wants=network-online.target".into(),
        String::new(),
        "[Service]".into(),
        "Type=simple".into(),
        format!("WorkingDirectory={}", systemd_escape(&workdir.display().to_string())),
        format!(
            "ExecStart={} --daemon",
            systemd_escape(&exe.display().to_string())
        ),
        "ExecReload=/bin/kill -HUP $MAINPID".into(),
        "Restart=on-failure".into(),
        "RestartSec=10".into(),
    ];
    for (key, value) in env_vars {
        lines.push(format!(
            "Environment={}={}",
            key,
            systemd_escape(value)
        ));
    }
    lines.push(String::new());
    lines.push("[Install]".into());
    lines.push("WantedBy=default.target".into());
    lines.push(String::new());
    lines.join("\n")
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn launchd_plist(exe: &Path, workdir: &Path, env_vars: &[(String, String)], log_path: &Path) -> String {
    let mut env_xml = String::new();
    for (key, value) in env_vars {
        env_xml.push_str(&format!(
            "        <key>{}</key>\n        <string>{}</string>\n",
            xml_escape(key),
            xml_escape(value)
        ));
    }
    format!(
        "\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>--daemon</string>
    </array>
    <key>WorkingDirectory</key>
    <string>{workdir}</string>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ProcessType</key>
    <string>Background</string>
    <key>EnvironmentVariables</key>
    <dict>
{env_xml}    </dict>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
",
        label = xml_escape(LAUNCHD_LABEL),
        exe = xml_escape(&exe.display().to_string()),
        workdir = xml_escape(&workdir.display().to_string()),
        log = xml_escape(&log_path.display().to_string()),
    )
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn systemd_escape(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "$$");
    if value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\\' | '\'' | '$'))
    {
        format!("\"{escaped}\"")
    } else {
        escaped
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn service_is_active() -> bool {
    #[cfg(target_os = "linux")]
    {
        Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", "macsync"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(target_os = "macos")]
    {
        launchd_domains().iter().any(|domain| {
            Command::new("launchctl")
                .args(["print", &format!("{domain}/{LAUNCHD_LABEL}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn install_linux(
    exe: &Path,
    workdir: &Path,
    env_vars: &[(String, String)],
    already: bool,
) -> Result<String, String> {
    need_cmd("systemctl")?;
    let unit = unit_path();
    if let Some(parent) = unit.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    fs::write(&unit, systemd_unit(exe, workdir, env_vars))
        .map_err(|e| format!("cannot write {}: {e}", unit.display()))?;

    let linger_warning = try_enable_linger();
    run_cmd("systemctl", &["--user", "daemon-reload"])?;
    run_cmd("systemctl", &["--user", "enable", "macsync"])?;
    run_cmd("systemctl", &["--user", "restart", "macsync"])?;
    wait_for_daemon(Duration::from_secs(5))?;
    thread::sleep(Duration::from_millis(400));
    if !daemon_status().1 {
        return Err("service started but the daemon exited immediately; check journalctl --user -u macsync".into());
    }

    let mut msg = if already {
        format!("Daemon service updated and restarted ({})", exe.display())
    } else {
        format!("Daemon installed and started ({})", exe.display())
    };
    if let Some(warn) = linger_warning {
        msg.push_str(". ");
        msg.push_str(&warn);
    }
    Ok(msg)
}

#[cfg(target_os = "linux")]
fn uninstall_linux() -> Result<String, String> {
    let unit = unit_path();
    if !unit.is_file() {
        return Err("daemon service is not installed".into());
    }
    if command_exists("systemctl") {
        let _ = run_cmd("systemctl", &["--user", "disable", "--now", "macsync"]);
        let _ = fs::remove_file(&unit);
        let _ = run_cmd("systemctl", &["--user", "daemon-reload"]);
    } else {
        fs::remove_file(&unit).map_err(|e| format!("cannot remove {}: {e}", unit.display()))?;
    }
    stop_leftover_daemon();
    Ok("Daemon uninstalled".into())
}

#[cfg(target_os = "linux")]
fn try_enable_linger() -> Option<String> {
    let user = env::var("USER")
        .or_else(|_| env::var("LOGNAME"))
        .ok()
        .filter(|s| !s.is_empty())?;
    if linger_enabled(&user) {
        return None;
    }
    if !command_exists("loginctl") {
        return Some(format!(
            "linger is off; run loginctl enable-linger {user} so the daemon stays up after logout"
        ));
    }
    match run_cmd_timeout("loginctl", &["enable-linger", &user], Duration::from_secs(3)) {
        Ok(_) if linger_enabled(&user) => None,
        _ => Some(format!(
            "linger is off; run loginctl enable-linger {user} so the daemon stays up after logout"
        )),
    }
}

#[cfg(target_os = "linux")]
fn linger_enabled(user: &str) -> bool {
    run_cmd("loginctl", &["show-user", user, "-p", "Linger"])
        .map(|out| out.lines().any(|line| line.trim() == "Linger=yes"))
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn install_macos(
    exe: &Path,
    workdir: &Path,
    env_vars: &[(String, String)],
    already: bool,
) -> Result<String, String> {
    need_cmd("launchctl")?;
    fs::create_dir_all(logs_dir()).map_err(|e| format!("cannot create {}: {e}", logs_dir().display()))?;
    let plist = unit_path();
    if let Some(parent) = plist.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let log_path = logs_dir().join("daemon.log");
    fs::write(&plist, launchd_plist(exe, workdir, env_vars, &log_path))
        .map_err(|e| format!("cannot write {}: {e}", plist.display()))?;

    bootout_macos();
    bootstrap_macos(&plist)?;
    wait_for_daemon(Duration::from_secs(5))?;
    thread::sleep(Duration::from_millis(400));
    if !daemon_status().1 {
        return Err(format!(
            "service started but the daemon exited immediately; check {}",
            logs_dir().join("daemon.log").display()
        ));
    }

    Ok(if already {
        format!("Daemon service updated and restarted ({})", exe.display())
    } else {
        format!("Daemon installed and started ({})", exe.display())
    })
}

#[cfg(target_os = "macos")]
fn uninstall_macos() -> Result<String, String> {
    let plist = unit_path();
    let installed = plist.is_file();
    if !installed && !service_is_active() {
        return Err("daemon service is not installed".into());
    }
    bootout_macos();
    if installed {
        fs::remove_file(&plist).map_err(|e| format!("cannot remove {}: {e}", plist.display()))?;
    }
    stop_leftover_daemon();
    Ok("Daemon uninstalled".into())
}

#[cfg(target_os = "macos")]
fn bootstrap_macos(plist: &Path) -> Result<(), String> {
    let plist = plist.display().to_string();
    let mut last_err = String::new();
    for domain in launchd_domains() {
        match run_cmd("launchctl", &["bootstrap", &domain, &plist]) {
            Ok(_) => return Ok(()),
            Err(e) => last_err = e,
        }
    }
    match run_cmd("launchctl", &["load", "-w", &plist]) {
        Ok(_) => Ok(()),
        Err(e) => Err(if last_err.is_empty() { e } else { last_err }),
    }
}

#[cfg(target_os = "macos")]
fn bootout_macos() {
    let plist = unit_path().display().to_string();
    for domain in launchd_domains() {
        let _ = run_cmd(
            "launchctl",
            &["bootout", &format!("{domain}/{LAUNCHD_LABEL}")],
        );
        let _ = run_cmd("launchctl", &["bootout", &domain, &plist]);
    }
    let _ = run_cmd("launchctl", &["unload", "-w", &plist]);
}

#[cfg(target_os = "macos")]
fn launchd_domains() -> Vec<String> {
    let uid = unsafe { libc::getuid() };
    vec![format!("gui/{uid}"), format!("user/{uid}")]
}

fn wait_for_daemon(timeout: Duration) -> Result<(), String> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if daemon_status().1 {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    let log_hint = data_dir().join("logs").join("daemon.log");
    Err(format!(
        "service started but the daemon pid did not appear; check {}",
        log_hint.display()
    ))
}

fn stop_leftover_daemon() {
    let Some(pid) = read_daemon_pid() else {
        return;
    };
    if !pid_alive(pid) {
        return;
    }
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if !pid_alive(pid) {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn need_cmd(name: &str) -> Result<(), String> {
    if command_exists(name) {
        Ok(())
    } else {
        Err(format!("{name} is required to manage the daemon service"))
    }
}

fn command_exists(name: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {name} >/dev/null 2>&1")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn run_cmd(program: &str, args: &[&str]) -> Result<String, String> {
    run_cmd_timeout(program, args, Duration::from_secs(15))
}

fn run_cmd_timeout(program: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {program}: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = io::Read::read_to_string(&mut out, &mut stdout);
                }
                if let Some(mut err) = child.stderr.take() {
                    let _ = io::Read::read_to_string(&mut err, &mut stderr);
                }
                let stdout = stdout.trim().to_string();
                let stderr = stderr.trim().to_string();
                if status.success() {
                    return Ok(if stdout.is_empty() { stderr } else { stdout });
                }
                let detail = if !stderr.is_empty() { stderr } else { stdout };
                return Err(format!(
                    "{program} {} failed{}{}",
                    args.join(" "),
                    if detail.is_empty() { "" } else { ": " },
                    detail
                ));
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{program} {} timed out", args.join(" ")));
                }
                thread::sleep(Duration::from_millis(40));
            }
            Err(e) => return Err(format!("could not wait for {program}: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn systemd_unit_points_at_daemon() {
        let unit = systemd_unit(
            Path::new("/home/antoine/macsync/macsync"),
            Path::new("/home/antoine/macsync"),
            &[("PATH".into(), "/usr/bin:/bin".into())],
        );
        assert!(unit.contains("ExecStart=/home/antoine/macsync/macsync --daemon"));
        assert!(unit.contains("WorkingDirectory=/home/antoine/macsync"));
        assert!(unit.contains("Environment=PATH=/usr/bin:/bin"));
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn systemd_unit_quotes_spaces() {
        let unit = systemd_unit(
            Path::new("/home/antoine/My Apps/macsync"),
            Path::new("/home/antoine/My Apps"),
            &[],
        );
        assert!(unit.contains("ExecStart=\"/home/antoine/My Apps/macsync\" --daemon"));
        assert!(unit.contains("WorkingDirectory=\"/home/antoine/My Apps\""));
    }

    #[test]
    fn launchd_plist_escapes_and_sets_args() {
        let plist = launchd_plist(
            Path::new("/Users/antoine/macsync & tools/macsync"),
            Path::new("/Users/antoine/macsync & tools"),
            &[("PATH".into(), "/opt/homebrew/bin:/usr/bin".into())],
            Path::new("/Users/antoine/macsync & tools/logs/daemon.log"),
        );
        assert!(plist.contains("<string>com.macsync.daemon</string>"));
        assert!(plist.contains("<string>/Users/antoine/macsync &amp; tools/macsync</string>"));
        assert!(plist.contains("<string>--daemon</string>"));
        assert!(plist.contains("<key>KeepAlive</key>"));
        assert!(plist.contains("<string>/opt/homebrew/bin:/usr/bin</string>"));
        assert!(!plist.contains("macsync & tools/macsync</string>"));
    }

    #[test]
    fn xml_escape_covers_markup() {
        assert_eq!(xml_escape("a&b<c>d\"e"), "a&amp;b&lt;c&gt;d&quot;e");
    }

    #[test]
    fn unit_path_is_user_level() {
        let path = unit_path();
        let text = path.to_string_lossy();
        #[cfg(target_os = "macos")]
        assert!(text.ends_with("Library/LaunchAgents/com.macsync.daemon.plist"));
        #[cfg(target_os = "linux")]
        assert!(text.ends_with(".config/systemd/user/macsync.service"));
        let _ = PathBuf::from(path);
    }
}
