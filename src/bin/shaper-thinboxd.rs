//! `shaper-thinboxd` — Generic SHAPER ThinBox Appliance Supervisor (Lot 2.3 + SHAPER OS DESK)
//!
//! Responsibilities:
//! 1. Validates ThinBox configuration, WireGuard multi-gateway list, and mandatory cryptographic
//!    server pinning:
//!    - `protocol: "shaper-desk"` -> mandatory 32-byte base64 X25519 `desk_agent_pubkey`
//!      (`Noise_XX_25519_ChaChaPoly_BLAKE2s` SSH-style mutual key admission, zero passwords!).
//!    - `protocol: "rdp"` -> mandatory pinned X.509 SHA-256 certificate fingerprint (`rdp_cert_sha256`).
//!    Refuses TOFU / unpinned targets in both modes.
//! 2. Brings up `wg-thinbox` (`1340` MTU) with every configured gateway peer's `/32` tunnel IP
//!    active simultaneously while binding `desktop_subnet_cidr` to the active gateway
//!    (`AllowedIPs` cryptokey roaming without tearing down `wg-thinbox`).
//! 3. Hardens local `cupsd` to listen strictly on `127.0.0.1:631` and `<wg_ip>:631` (zero LAN `:631`
//!    exposure).
//! 4. Probes `<desktop_vm_ip>:<target_port>` every `probe_interval_ms`, verifies encrypted tunnel
//!    liveness to candidate gateways (`ping -c 1 -W 1 <gw.wg_ip>`), automatically roams
//!    `AllowedIPs` to a live standby gateway when the primary gateway fails, supervises the
//!    fullscreen kiosk session (`cage -s -- shaper-desk-viewer kiosk ...` or `xfreerdp3`), and
//!    writes `/run/shaper-thinbox/status.json`.

use serde_json::{json, Value};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type Error = Box<dyn std::error::Error>;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sig(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn install_signals() {
    unsafe {
        libc::signal(libc::SIGTERM, on_sig as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_sig as *const () as libc::sighandler_t);
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SessionEngine {
    ShaperDesk {
        desk_port: u16,
        desk_agent_pubkey: String,
        desk_home: PathBuf,
        desk_viewer_bin: String,
        compositor: String,
    },
    Rdp {
        rdp_port: u16,
        rdp_user: String,
        rdp_password_file: String,
        rdp_cert_sha256: String,
        display: String,
        resolution: String,
        sound: bool,
    },
}

impl SessionEngine {
    fn protocol_name(&self) -> &'static str {
        match self {
            Self::ShaperDesk { .. } => "shaper-desk",
            Self::Rdp { .. } => "rdp",
        }
    }

    fn target_port(&self) -> u16 {
        match self {
            Self::ShaperDesk { desk_port, .. } => *desk_port,
            Self::Rdp { rdp_port, .. } => *rdp_port,
        }
    }
}

#[derive(Clone, Debug)]
struct GatewaySpec {
    name: String,
    wg_ip: String,
    endpoint: String,
    public_key: String,
}

#[derive(Clone, Debug)]
struct ThinBoxConfig {
    wg_iface: String,
    wg_private_key_file: String,
    wg_address_cidr: String,
    wg_ip_only: String,
    wg_mtu: u32,
    desktop_subnet_cidr: String,
    desktop_vm_ip: String,
    engine: SessionEngine,
    harden_cups: bool,
    probe_interval_ms: u64,
    failover_misses: u32,
    run_dir: PathBuf,
    gateways: Vec<GatewaySpec>,
}

fn req_str(v: &Value, k: &str) -> Result<String, Error> {
    v.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| format!("missing or empty '{k}' in ThinBox config").into())
}

fn normalize_sha256_colon_hex(fp: &str) -> Result<String, Error> {
    let hex_only: String = fp
        .chars()
        .filter(|c| *c != ':' && !c.is_whitespace())
        .collect();
    if hex_only.len() != 64 || !hex_only.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(
            "rdp_cert_sha256 must be a valid 32-byte (64 hex chars) SHA-256 fingerprint".into(),
        );
    }
    let lower = hex_only.to_ascii_lowercase();
    let pairs: Vec<&str> = (0..32).map(|i| &lower[i * 2..i * 2 + 2]).collect();
    Ok(pairs.join(":"))
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Validates a standard base64-encoded 32-byte X25519 public key (rejecting TOFU or malformed keys).
fn validate_x25519_pubkey_b64(raw: &str) -> Result<String, Error> {
    let token = raw
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim();
    if token.is_empty() || token.eq_ignore_ascii_case("tofu") {
        return Err(
            "desk_agent_pubkey is mandatory and cannot be 'tofu'; pin the 32-byte base64 X25519 key"
                .into(),
        );
    }
    let bytes = token.as_bytes();
    if bytes.len() != 44 || bytes[43] != b'=' || bytes[42] == b'=' {
        return Err("desk_agent_pubkey must be a 44-char standard base64 32-byte key".into());
    }
    let mut out = Vec::with_capacity(33);
    for chunk in bytes.chunks_exact(4) {
        let a = b64_val(chunk[0]).ok_or("invalid base64 char in desk_agent_pubkey")?;
        let b = b64_val(chunk[1]).ok_or("invalid base64 char in desk_agent_pubkey")?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = b64_val(chunk[2]).ok_or("invalid base64 char in desk_agent_pubkey")?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = b64_val(chunk[3]).ok_or("invalid base64 char in desk_agent_pubkey")?;
                out.push((c << 6) | d);
            }
        }
    }
    if out.len() != 32 {
        return Err("desk_agent_pubkey did not decode to 32 bytes".into());
    }
    Ok(token.to_string())
}

fn parse_config(doc: &Value) -> Result<ThinBoxConfig, Error> {
    let wg_iface = doc
        .get("wg_iface")
        .and_then(Value::as_str)
        .unwrap_or("wg-thinbox")
        .to_string();
    let wg_private_key_file = req_str(doc, "wg_private_key_file")?;
    let wg_address_cidr = req_str(doc, "wg_address_cidr")?;
    let (wg_ip_only, _) = wg_address_cidr
        .split_once('/')
        .ok_or("wg_address_cidr must be CIDR (e.g. 10.202.0.10/24)")?;
    let _: std::net::Ipv4Addr = wg_ip_only.parse()?;

    let wg_mtu = doc.get("wg_mtu").and_then(Value::as_u64).unwrap_or(1340) as u32;
    if !(1280..=1500).contains(&wg_mtu) {
        return Err("wg_mtu must be in 1280..=1500".into());
    }
    let desktop_subnet_cidr = req_str(doc, "desktop_subnet_cidr")?;
    let desktop_vm_ip = req_str(doc, "desktop_vm_ip")?;
    let _: std::net::Ipv4Addr = desktop_vm_ip.parse()?;

    let protocol = doc
        .get("protocol")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("rdp");

    let engine = match protocol {
        "shaper-desk" => {
            let desk_port = doc.get("desk_port").and_then(Value::as_u64).unwrap_or(7070) as u16;
            let desk_agent_pubkey = validate_x25519_pubkey_b64(&req_str(doc, "desk_agent_pubkey")?)?;
            let desk_home = PathBuf::from(
                doc.get("desk_home")
                    .and_then(Value::as_str)
                    .unwrap_or("/var/lib/shaper-thinbox/desk"),
            );
            let desk_viewer_bin = doc
                .get("desk_viewer_bin")
                .and_then(Value::as_str)
                .unwrap_or("/usr/bin/shaper-desk-viewer")
                .to_string();
            let compositor = doc
                .get("compositor")
                .and_then(Value::as_str)
                .unwrap_or("cage")
                .to_string();
            if !matches!(compositor.as_str(), "cage" | "wayland" | "x11") {
                return Err("compositor must be 'cage', 'wayland', or 'x11'".into());
            }
            SessionEngine::ShaperDesk {
                desk_port,
                desk_agent_pubkey,
                desk_home,
                desk_viewer_bin,
                compositor,
            }
        }
        "rdp" => {
            let rdp_port = doc.get("rdp_port").and_then(Value::as_u64).unwrap_or(3389) as u16;
            let rdp_user = req_str(doc, "rdp_user")?;
            let rdp_password_file = req_str(doc, "rdp_password_file")?;
            let rdp_cert_sha256 = normalize_sha256_colon_hex(&req_str(doc, "rdp_cert_sha256")?)?;
            let display = doc
                .get("display")
                .and_then(Value::as_str)
                .unwrap_or(":0")
                .to_string();
            let resolution = doc
                .get("resolution")
                .and_then(Value::as_str)
                .unwrap_or("3840x1080")
                .to_string();
            let sound = doc.get("sound").and_then(Value::as_bool).unwrap_or(true);
            SessionEngine::Rdp {
                rdp_port,
                rdp_user,
                rdp_password_file,
                rdp_cert_sha256,
                display,
                resolution,
                sound,
            }
        }
        other => {
            return Err(
                format!("unsupported ThinBox protocol '{other}' (expected 'shaper-desk' or 'rdp')")
                    .into(),
            )
        }
    };

    let harden_cups = doc
        .get("harden_cups")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let probe_interval_ms = doc
        .get("probe_interval_ms")
        .and_then(Value::as_u64)
        .unwrap_or(1000)
        .clamp(300, 10_000);
    let failover_misses = doc
        .get("failover_misses")
        .and_then(Value::as_u64)
        .unwrap_or(2)
        .clamp(1, 20) as u32;
    let run_dir = PathBuf::from(
        doc.get("run_dir")
            .and_then(Value::as_str)
            .unwrap_or("/run/shaper-thinbox"),
    );

    let gw_arr = doc
        .get("gateways")
        .and_then(Value::as_array)
        .ok_or("missing 'gateways' array")?;
    if gw_arr.is_empty() {
        return Err("'gateways' must contain at least one MeshVPC gateway".into());
    }
    let mut gateways = Vec::with_capacity(gw_arr.len());
    for (idx, g) in gw_arr.iter().enumerate() {
        let name = g
            .get("name")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("gw-{idx}"));
        let wg_ip = req_str(g, "wg_ip")?;
        let _: std::net::Ipv4Addr = wg_ip.parse()?;
        let endpoint = req_str(g, "endpoint")?;
        let public_key = req_str(g, "public_key")?;
        gateways.push(GatewaySpec {
            name,
            wg_ip,
            endpoint,
            public_key,
        });
    }

    Ok(ThinBoxConfig {
        wg_iface,
        wg_private_key_file,
        wg_address_cidr: wg_address_cidr.clone(),
        wg_ip_only: wg_ip_only.to_string(),
        wg_mtu,
        desktop_subnet_cidr,
        desktop_vm_ip,
        engine,
        harden_cups,
        probe_interval_ms,
        failover_misses,
        run_dir,
        gateways,
    })
}

fn run_cmd(prog: &str, args: &[&str]) -> Result<String, Error> {
    let out = Command::new(prog).args(args).output()?;
    if !out.status.success() {
        return Err(format!(
            "{prog} {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn setup_wg_interface(cfg: &ThinBoxConfig) -> Result<(), Error> {
    let exists = Path::new(&format!("/sys/class/net/{}", cfg.wg_iface)).exists();
    if !exists {
        run_cmd("ip", &["link", "add", "dev", &cfg.wg_iface, "type", "wireguard"])?;
    }
    run_cmd(
        "wg",
        &["set", &cfg.wg_iface, "private-key", &cfg.wg_private_key_file],
    )?;
    run_cmd(
        "ip",
        &["addr", "replace", &cfg.wg_address_cidr, "dev", &cfg.wg_iface],
    )?;
    run_cmd(
        "ip",
        &[
            "link",
            "set",
            "dev",
            &cfg.wg_iface,
            "mtu",
            &cfg.wg_mtu.to_string(),
            "up",
        ],
    )?;
    Ok(())
}

/// Atomically binds `desktop_subnet_cidr` to `gateways[active_idx]` while keeping every peer's
/// `/32` WireGuard IP reachable for encrypted tunnel health probing!
fn activate_gateway(cfg: &ThinBoxConfig, active_idx: usize) -> Result<(), Error> {
    for (idx, gw) in cfg.gateways.iter().enumerate() {
        if idx != active_idx {
            let allowed = format!("{}/32", gw.wg_ip);
            run_cmd(
                "wg",
                &[
                    "set",
                    &cfg.wg_iface,
                    "peer",
                    &gw.public_key,
                    "endpoint",
                    &gw.endpoint,
                    "persistent-keepalive",
                    "10",
                    "allowed-ips",
                    &allowed,
                ],
            )?;
        }
    }
    let active = &cfg.gateways[active_idx];
    let active_allowed = format!("{}/32,{}", active.wg_ip, cfg.desktop_subnet_cidr);
    run_cmd(
        "wg",
        &[
            "set",
            &cfg.wg_iface,
            "peer",
            &active.public_key,
            "endpoint",
            &active.endpoint,
            "persistent-keepalive",
            "10",
            "allowed-ips",
            &active_allowed,
        ],
    )?;
    run_cmd(
        "ip",
        &[
            "route",
            "replace",
            &cfg.desktop_subnet_cidr,
            "dev",
            &cfg.wg_iface,
        ],
    )?;
    Ok(())
}

fn harden_cups_wireguard_only(wg_ip: &str) -> Result<bool, Error> {
    let cupsd_conf = Path::new("/etc/cups/cupsd.conf");
    if !cupsd_conf.exists() {
        return Ok(false);
    }
    let orig = fs::read_to_string(cupsd_conf)?;
    let mut kept: Vec<String> = orig
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.starts_with("Listen ") && !t.starts_with("Port ") && !t.starts_with("Browsing ")
        })
        .map(String::from)
        .collect();
    kept.insert(0, "Browsing Off".into());
    kept.insert(0, format!("Listen {wg_ip}:631"));
    kept.insert(0, "Listen 127.0.0.1:631".into());
    let updated = format!("{}\n", kept.join("\n"));
    if updated != orig {
        fs::write(cupsd_conf, updated)?;
        let _ = Command::new("systemctl").args(["restart", "cups"]).output();
        return Ok(true);
    }
    Ok(false)
}

fn probe_gateway_tunnel(gw_wg_ip: &str) -> bool {
    Command::new("ping")
        .args(["-c", "1", "-W", "1", gw_wg_ip])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn probe_desktop_port(vm_ip: &str, port: u16) -> bool {
    let Ok(addr) = format!("{vm_ip}:{port}").parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(700)).is_ok()
}

fn build_xfreerdp_args(
    vm_ip: &str,
    rdp_port: u16,
    rdp_user: &str,
    password: &str,
    rdp_cert_sha256: &str,
    resolution: &str,
    sound: bool,
) -> Vec<String> {
    let mut args = vec![
        format!("/v:{vm_ip}:{rdp_port}"),
        format!("/u:{rdp_user}"),
        format!("/p:{password}"),
        format!("/cert:deny,fingerprint:sha256:{rdp_cert_sha256}"),
        format!("/size:{resolution}"),
        "/bpp:24".to_string(),
        "/network:lan".to_string(),
        "+clipboard".to_string(),
    ];
    if sound {
        args.push("/sound".to_string());
    }
    args
}

fn render_pinned_known_hosts(vm_ip: &str, desk_port: u16, agent_pubkey: &str) -> String {
    format!("{vm_ip}:{desk_port} {agent_pubkey}\n")
}

fn build_desk_launch_spec(
    vm_ip: &str,
    desk_port: u16,
    desk_viewer_bin: &str,
    compositor: &str,
) -> (String, Vec<String>) {
    let target = format!("{vm_ip}:{desk_port}");
    if compositor == "cage" {
        (
            "cage".to_string(),
            vec![
                "-s".to_string(),
                "--".to_string(),
                desk_viewer_bin.to_string(),
                "kiosk".to_string(),
                target,
            ],
        )
    } else {
        (
            desk_viewer_bin.to_string(),
            vec!["kiosk".to_string(), target],
        )
    }
}

fn spawn_session(cfg: &ThinBoxConfig) -> Result<Child, Error> {
    let home = Path::new("/var/lib/shaper-thinbox");
    fs::create_dir_all(home)?;
    fs::set_permissions(home, fs::Permissions::from_mode(0o700))?;

    match &cfg.engine {
        SessionEngine::Rdp {
            rdp_port,
            rdp_user,
            rdp_password_file,
            rdp_cert_sha256,
            display,
            resolution,
            sound,
        } => {
            let pass = fs::read_to_string(rdp_password_file)?
                .trim_end_matches(&['\r', '\n'][..])
                .to_string();
            let log_file = fs::File::create(cfg.run_dir.join("xfreerdp3.log"))?;
            let err_file = log_file.try_clone()?;
            let args = build_xfreerdp_args(
                &cfg.desktop_vm_ip,
                *rdp_port,
                rdp_user,
                &pass,
                rdp_cert_sha256,
                resolution,
                *sound,
            );
            let child = Command::new("xfreerdp3")
                .env("DISPLAY", display)
                .env("HOME", home)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::from(log_file))
                .stderr(Stdio::from(err_file))
                .spawn()?;
            Ok(child)
        }
        SessionEngine::ShaperDesk {
            desk_port,
            desk_agent_pubkey,
            desk_home,
            desk_viewer_bin,
            compositor,
        } => {
            fs::create_dir_all(desk_home)?;
            fs::set_permissions(desk_home, fs::Permissions::from_mode(0o700))?;
            let known_hosts_path = desk_home.join("known_hosts");
            let pinned_line =
                render_pinned_known_hosts(&cfg.desktop_vm_ip, *desk_port, desk_agent_pubkey);
            fs::write(&known_hosts_path, pinned_line)?;
            fs::set_permissions(&known_hosts_path, fs::Permissions::from_mode(0o600))?;

            let xdg_runtime = cfg.run_dir.join("xdg");
            fs::create_dir_all(&xdg_runtime)?;
            fs::set_permissions(&xdg_runtime, fs::Permissions::from_mode(0o700))?;

            let log_file = fs::File::create(cfg.run_dir.join("shaper-desk.log"))?;
            let err_file = log_file.try_clone()?;
            let (prog, args) =
                build_desk_launch_spec(&cfg.desktop_vm_ip, *desk_port, desk_viewer_bin, compositor);

            let mut cmd = Command::new(&prog);
            cmd.env("HOME", home)
                .env("GBS_REMOTE_HOME", desk_home)
                .env("SHAPER_DESK_REQUIRE_KNOWN_HOST", "1")
                .env("XDG_RUNTIME_DIR", &xdg_runtime)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::from(log_file))
                .stderr(Stdio::from(err_file));

            if compositor == "cage" {
                // Allow cage/wlroots to start cleanly even before USB keyboard/mouse hotplug
                // and use seatd DRM/KMS seat management on minimal Debian appliances.
                cmd.env("WLR_LIBINPUT_NO_DEVICES", "1")
                    .env("LIBSEAT_BACKEND", "seatd");
            }
            let child = cmd.spawn()?;
            Ok(child)
        }
    }
}

fn kill_child(child_opt: &mut Option<Child>) {
    if let Some(mut c) = child_opt.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn write_status_atomic(cfg: &ThinBoxConfig, val: &Value) {
    let _ = fs::create_dir_all(&cfg.run_dir);
    let tmp = cfg.run_dir.join("status.json.tmp");
    let dst = cfg.run_dir.join("status.json");
    if let Ok(bytes) = serde_json::to_vec_pretty(val) {
        if fs::write(&tmp, bytes).is_ok() {
            let _ = fs::rename(&tmp, &dst);
        }
    }
}

fn run_daemon(cfg: ThinBoxConfig) -> Result<(), Error> {
    install_signals();
    fs::create_dir_all(&cfg.run_dir)?;
    fs::set_permissions(&cfg.run_dir, fs::Permissions::from_mode(0o755))?;

    setup_wg_interface(&cfg)?;
    let mut active_idx: usize = 0;
    activate_gateway(&cfg, active_idx)?;

    let cups_reconfigured = if cfg.harden_cups {
        harden_cups_wireguard_only(&cfg.wg_ip_only).unwrap_or(false)
    } else {
        false
    };

    let target_port = cfg.engine.target_port();
    let mut session_child: Option<Child> = None;
    let mut consecutive_misses: u32 = 0;
    let mut roam_count: u64 = 0;
    let mut session_launches: u64 = 0;
    let mut last_roam_at: u64 = 0;

    while !STOP.load(Ordering::Relaxed) {
        if let Some(ref mut c) = session_child {
            if let Ok(Some(_)) = c.try_wait() {
                session_child = None;
            }
        }

        let desktop_ok = probe_desktop_port(&cfg.desktop_vm_ip, target_port);
        if desktop_ok {
            consecutive_misses = 0;
            if session_child.is_none() {
                match spawn_session(&cfg) {
                    Ok(c) => {
                        session_child = Some(c);
                        session_launches += 1;
                    }
                    Err(e) => eprintln!(
                        "shaper-thinboxd: {} launch error: {e}",
                        cfg.engine.protocol_name()
                    ),
                }
            }
        } else {
            consecutive_misses = consecutive_misses.saturating_add(1);
            if consecutive_misses >= cfg.failover_misses && cfg.gateways.len() > 1 {
                let active_tunnel_alive = probe_gateway_tunnel(&cfg.gateways[active_idx].wg_ip);
                let mut chosen: Option<usize> = None;
                for step in 1..cfg.gateways.len() {
                    let cand = (active_idx + step) % cfg.gateways.len();
                    if probe_gateway_tunnel(&cfg.gateways[cand].wg_ip) {
                        chosen = Some(cand);
                        break;
                    }
                }
                if let Some(next_idx) = chosen {
                    if !active_tunnel_alive || consecutive_misses >= cfg.failover_misses * 2 {
                        eprintln!(
                            "shaper-thinboxd: roaming {} -> {} ({})",
                            cfg.gateways[active_idx].name,
                            cfg.gateways[next_idx].name,
                            cfg.gateways[next_idx].wg_ip
                        );
                        kill_child(&mut session_child);
                        if let Err(e) = activate_gateway(&cfg, next_idx) {
                            eprintln!("shaper-thinboxd: activate_gateway failed: {e}");
                        } else {
                            active_idx = next_idx;
                            roam_count += 1;
                            last_roam_at = now_secs();
                            consecutive_misses = 0;
                        }
                    }
                }
            }
        }

        let session_pid = session_child.as_ref().map(Child::id);
        let mut st = json!({
            "ok": desktop_ok && session_pid.is_some(),
            "observed_at": now_secs(),
            "protocol": cfg.engine.protocol_name(),
            "wg_iface": cfg.wg_iface,
            "wg_address_cidr": cfg.wg_address_cidr,
            "active_gateway_index": active_idx,
            "active_gateway": {
                "name": cfg.gateways[active_idx].name,
                "wg_ip": cfg.gateways[active_idx].wg_ip,
                "endpoint": cfg.gateways[active_idx].endpoint,
                "public_key": cfg.gateways[active_idx].public_key,
            },
            "desktop_vm_ip": cfg.desktop_vm_ip,
            "desktop_target_port": target_port,
            "desktop_reachable": desktop_ok,
            "desktop_rdp_reachable": desktop_ok,
            "session_pid": session_pid,
            "cups_hardened": cups_reconfigured || cfg.harden_cups,
            "consecutive_misses": consecutive_misses,
            "roam_count": roam_count,
            "last_roam_at": last_roam_at,
            "session_launches": session_launches,
        });
        if let Some(obj) = st.as_object_mut() {
            match &cfg.engine {
                SessionEngine::Rdp {
                    rdp_cert_sha256,
                    resolution,
                    ..
                } => {
                    obj.insert("xfreerdp3_pid".into(), json!(session_pid));
                    obj.insert("pinned_cert_sha256".into(), json!(rdp_cert_sha256));
                    obj.insert("resolution".into(), json!(resolution));
                }
                SessionEngine::ShaperDesk {
                    desk_agent_pubkey,
                    compositor,
                    desk_home,
                    ..
                } => {
                    obj.insert("shaper_desk_pid".into(), json!(session_pid));
                    obj.insert("pinned_agent_pubkey".into(), json!(desk_agent_pubkey));
                    obj.insert("compositor".into(), json!(compositor));
                    obj.insert("desk_home".into(), json!(desk_home.display().to_string()));
                }
            }
        }
        write_status_atomic(&cfg, &st);

        thread::sleep(Duration::from_millis(cfg.probe_interval_ms));
    }

    kill_child(&mut session_child);
    Ok(())
}

fn init_desk_key(desk_home: &Path, viewer_bin: &str) -> Result<Value, Error> {
    fs::create_dir_all(desk_home)?;
    fs::set_permissions(desk_home, fs::Permissions::from_mode(0o700))?;
    let out = Command::new(viewer_bin)
        .arg("key")
        .env("GBS_REMOTE_HOME", desk_home)
        .output()
        .map_err(|e| format!("failed to execute {viewer_bin} key: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{viewer_bin} key failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let pubkey = line
        .split_whitespace()
        .next()
        .ok_or("empty output from viewer key")?
        .to_string();
    let validated = validate_x25519_pubkey_b64(&pubkey)?;
    Ok(json!({
        "ok": true,
        "desk_home": desk_home.display().to_string(),
        "viewer_pubkey": validated,
        "authorized_keys_line": line,
    }))
}

fn find_flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

fn main() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().collect();
    let sub = args.get(1).map(String::as_str).unwrap_or("status");
    match sub {
        "check-config" => {
            let cfg_path =
                find_flag_value(&args, "--config").unwrap_or("/etc/shaper-thinbox/thinbox.json");
            let doc: Value = serde_json::from_str(&fs::read_to_string(cfg_path)?)?;
            let cfg = parse_config(&doc)?;
            let mut resp = json!({
                "ok": true,
                "protocol": cfg.engine.protocol_name(),
                "wg_iface": cfg.wg_iface,
                "wg_ip": cfg.wg_ip_only,
                "desktop_vm_ip": cfg.desktop_vm_ip,
                "target_port": cfg.engine.target_port(),
                "gateway_count": cfg.gateways.len(),
            });
            if let Some(obj) = resp.as_object_mut() {
                match &cfg.engine {
                    SessionEngine::Rdp { rdp_cert_sha256, .. } => {
                        obj.insert("pinned_cert_sha256".into(), json!(rdp_cert_sha256));
                    }
                    SessionEngine::ShaperDesk {
                        desk_agent_pubkey,
                        compositor,
                        ..
                    } => {
                        obj.insert("pinned_agent_pubkey".into(), json!(desk_agent_pubkey));
                        obj.insert("compositor".into(), json!(compositor));
                    }
                }
            }
            println!("{}", serde_json::to_string_pretty(&resp)?);
            Ok(())
        }
        "init-desk-key" => {
            let desk_home = PathBuf::from(
                find_flag_value(&args, "--desk-home").unwrap_or("/var/lib/shaper-thinbox/desk"),
            );
            let viewer_bin =
                find_flag_value(&args, "--viewer-bin").unwrap_or("/usr/bin/shaper-desk-viewer");
            let res = init_desk_key(&desk_home, viewer_bin)?;
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        "status" => {
            let run_dir = find_flag_value(&args, "--run-dir").unwrap_or("/run/shaper-thinbox");
            let p = Path::new(run_dir).join("status.json");
            let text = fs::read_to_string(&p)
                .map_err(|e| format!("cannot read {}: {e}", p.display()))?;
            println!("{}", text.trim());
            Ok(())
        }
        "daemon" => {
            let cfg_path =
                find_flag_value(&args, "--config").unwrap_or("/etc/shaper-thinbox/thinbox.json");
            let doc: Value = serde_json::from_str(&fs::read_to_string(cfg_path)?)?;
            let cfg = parse_config(&doc)?;
            run_daemon(cfg)
        }
        _ => Err(
            "usage: shaper-thinboxd <daemon|status|check-config|init-desk-key> [--config <path>]"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinbox_config_enforces_pinned_sha256_and_multi_gateway_rdp_args() {
        let bad = json!({
            "wg_private_key_file": "/etc/wireguard/tb.key",
            "wg_address_cidr": "10.202.0.10/24",
            "desktop_subnet_cidr": "10.200.0.0/16",
            "desktop_vm_ip": "10.200.1.50",
            "rdp_user": "shaper",
            "rdp_password_file": "/etc/shaper-thinbox/rdp.pass",
            "rdp_cert_sha256": "tofu",
            "gateways": [{"wg_ip": "10.202.0.1", "endpoint": "198.51.100.240:51822", "public_key": "pk1"}]
        });
        assert!(parse_config(&bad).is_err());

        let good = json!({
            "wg_private_key_file": "/etc/wireguard/tb.key",
            "wg_address_cidr": "10.202.0.10/24",
            "desktop_subnet_cidr": "10.200.0.0/16",
            "desktop_vm_ip": "10.200.1.50",
            "rdp_user": "shaper",
            "rdp_password_file": "/etc/shaper-thinbox/rdp.pass",
            "rdp_cert_sha256": "414BA1DF529C7A667965D8C354D3D4B258C542A38B31A842632C25557CBEA863",
            "gateways": [
                {"name": "gw-1", "wg_ip": "10.202.0.1", "endpoint": "198.51.100.240:51822", "public_key": "pk1"},
                {"name": "gw-2", "wg_ip": "10.202.0.2", "endpoint": "198.51.100.241:51822", "public_key": "pk2"}
            ]
        });
        let cfg = parse_config(&good).unwrap();
        assert_eq!(cfg.engine.protocol_name(), "rdp");
        let SessionEngine::Rdp {
            rdp_port,
            rdp_user,
            rdp_cert_sha256,
            resolution,
            sound,
            ..
        } = &cfg.engine
        else {
            panic!("expected rdp engine");
        };
        assert_eq!(
            rdp_cert_sha256,
            "41:4b:a1:df:52:9c:7a:66:79:65:d8:c3:54:d3:d4:b2:58:c5:42:a3:8b:31:a8:42:63:2c:25:55:7c:be:a8:63"
        );
        let rdp_args = build_xfreerdp_args(
            &cfg.desktop_vm_ip,
            *rdp_port,
            rdp_user,
            "secret",
            rdp_cert_sha256,
            resolution,
            *sound,
        );
        assert!(rdp_args
            .iter()
            .any(|a| a.starts_with("/cert:deny,fingerprint:sha256:41:4b:a1:")));
        assert!(rdp_args.iter().any(|a| a == "/size:3840x1080"));
    }

    #[test]
    fn thinbox_shaper_desk_enforces_pinned_x25519_key_and_cage_kiosk_args() {
        let bad_tofu = json!({
            "protocol": "shaper-desk",
            "wg_private_key_file": "/etc/wireguard/tb.key",
            "wg_address_cidr": "10.202.0.10/24",
            "desktop_subnet_cidr": "198.51.100.246/32",
            "desktop_vm_ip": "198.51.100.246",
            "desk_agent_pubkey": "tofu",
            "gateways": [{"wg_ip": "10.202.0.1", "endpoint": "198.51.100.240:51830", "public_key": "pk1"}]
        });
        assert!(parse_config(&bad_tofu).is_err());

        let good_desk = json!({
            "protocol": "shaper-desk",
            "wg_private_key_file": "/etc/wireguard/tb.key",
            "wg_address_cidr": "10.202.0.10/24",
            "desktop_subnet_cidr": "198.51.100.246/32",
            "desktop_vm_ip": "198.51.100.246",
            "desk_port": 7070,
            "desk_agent_pubkey": "XmaOuvG0JepmQJmvI4wKVinxNwMoBBcMTpRWWsxgqzY=",
            "compositor": "cage",
            "gateways": [
                {"name": "gw-1", "wg_ip": "10.202.0.1", "endpoint": "198.51.100.240:51830", "public_key": "pk1"},
                {"name": "gw-2", "wg_ip": "10.202.0.2", "endpoint": "198.51.100.241:51830", "public_key": "pk2"}
            ]
        });
        let cfg = parse_config(&good_desk).unwrap();
        assert_eq!(cfg.engine.protocol_name(), "shaper-desk");
        assert_eq!(cfg.engine.target_port(), 7070);
        let (prog, args) =
            build_desk_launch_spec(&cfg.desktop_vm_ip, 7070, "/usr/bin/shaper-desk-viewer", "cage");
        assert_eq!(prog, "cage");
        assert_eq!(
            args,
            vec![
                "-s",
                "--",
                "/usr/bin/shaper-desk-viewer",
                "kiosk",
                "198.51.100.246:7070"
            ]
        );
        let kh = render_pinned_known_hosts(
            "198.51.100.246",
            7070,
            "XmaOuvG0JepmQJmvI4wKVinxNwMoBBcMTpRWWsxgqzY=",
        );
        assert_eq!(
            kh,
            "198.51.100.246:7070 XmaOuvG0JepmQJmvI4wKVinxNwMoBBcMTpRWWsxgqzY=\n"
        );
    }
}
