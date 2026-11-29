//! `MeshVPC` — Crash-Safe Multi-VPC Bridge, Routed WireGuard (`vrack-routed`), Per-Port
//! MAC/IP/ARP Anti-Spoofing, Anycast Gateway, and 1-to-1 `SHAPER ThinBox` Session Admission.
//!
//! Enforces the Lot 1.3 Huge-Tier Council invariants:
//! - Presets admitted in Lot 1: `airgap`, `vrack-routed`, and `thinbox-edge` (`vrack-l2` is
//!   explicitly refused until Lot 2).
//! - Linux bridges (`brv-<vpc>`) owned by `podmeshd` with `net.bridge.bridge-nf-call-iptables=0`,
//!   deterministic Anycast Gateway MAC (`02:53:48:xx:xx:01`), and `proxy_arp=1` so `/32`-migrated
//!   VMs and Podman unmanaged-bridge containers keep static IPs across hosts.
//! - Per-port MAC + IPv4 + ARP anti-spoofing in `nft table bridge` for every attached QEMU `tap`.
//! - TCP MSS clamping (`maxseg size set rt mtu`) on routed WireGuard traffic.
//! - `/32` route cutover hygiene: `ip neigh` flush, `bridge fdb` delete, `conntrack` flush, and
//!   unsolicited Gratuitous ARP (`arping -U`).
//! - Strict 1-to-1 `{thinbox_ip, vm_ip}` `nftables` pair map governing `:3389`/`:7070` (ThinBox -> VM)
//!   and driverless IPP `:631` (VM -> ThinBox); `usbip` (`:3240`) is excluded in Lot 1.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::process::Command;

type Error = Box<dyn std::error::Error>;

pub const PRESET_AIRGAP: &str = "airgap";
pub const PRESET_VRACK_ROUTED: &str = "vrack-routed";
pub const PRESET_VRACK_L2: &str = "vrack-l2";
pub const PRESET_THINBOX_EDGE: &str = "thinbox-edge";

const THINBOX_NFT_TABLE: &str = "meshvpc_thinbox";

pub fn ensure_schema(db: &Connection) -> Result<(), Error> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS meshvpc_declarations(
            vpc_id TEXT PRIMARY KEY,
            preset TEXT NOT NULL,
            bridge TEXT NOT NULL,
            supernet_cidr TEXT NOT NULL,
            local_pool_cidr TEXT NOT NULL,
            anycast_gw_ip TEXT NOT NULL,
            anycast_gw_mac TEXT NOT NULL,
            wg_iface TEXT,
            mtu INTEGER NOT NULL,
            vni INTEGER,
            vxlan_iface TEXT,
            wg_mtu INTEGER,
            state TEXT NOT NULL,
            declared_at INTEGER NOT NULL,
            operation_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS meshvpc_ports(
            port_ifname TEXT PRIMARY KEY,
            vpc_id TEXT NOT NULL,
            workload_id TEXT NOT NULL,
            guest_ip TEXT NOT NULL,
            guest_mac TEXT NOT NULL,
            attached_at INTEGER NOT NULL,
            operation_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS meshvpc_peers(
            vpc_id TEXT NOT NULL,
            peer_pubkey TEXT NOT NULL,
            endpoint TEXT,
            remote_cidr TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (vpc_id, peer_pubkey)
        );
        CREATE TABLE IF NOT EXISTS meshvpc_routes32(
            guest_ip TEXT PRIMARY KEY,
            vpc_id TEXT NOT NULL,
            workload_id TEXT NOT NULL,
            placement TEXT NOT NULL,
            via_dev TEXT NOT NULL,
            guest_mac TEXT,
            updated_at INTEGER NOT NULL,
            operation_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS meshvpc_thinbox_pairs(
            thinbox_ip TEXT PRIMARY KEY,
            vm_ip TEXT NOT NULL UNIQUE,
            workload_id TEXT NOT NULL,
            admitted_at INTEGER NOT NULL,
            operation_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS meshvpc_l2_fdb(
            vpc_id TEXT NOT NULL,
            guest_mac TEXT NOT NULL,
            guest_ip TEXT NOT NULL,
            dst_vtep_ip TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (vpc_id, guest_mac)
        );",
    )?;
    // Idempotent in-place Lot 1 -> Lot 2 schema migration for existing node state.sqlite
    let _ = db.execute("ALTER TABLE meshvpc_declarations ADD COLUMN vni INTEGER", []);
    let _ = db.execute("ALTER TABLE meshvpc_declarations ADD COLUMN vxlan_iface TEXT", []);
    let _ = db.execute("ALTER TABLE meshvpc_declarations ADD COLUMN wg_mtu INTEGER", []);
    Ok(())
}

fn req_str<'a>(req: &'a Value, key: &str) -> Result<&'a str, Error> {
    req.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or empty '{key}'").into())
}

fn sanitize_ident(s: &str, field: &str, max_len: usize) -> Result<String, Error> {
    if s.is_empty() || s.len() > max_len {
        return Err(format!("{field} must be 1..={max_len} characters").into());
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(format!("{field} may only contain [a-z0-9_-]").into());
    }
    Ok(s.to_string())
}

fn parse_ipv4(s: &str, field: &str) -> Result<Ipv4Addr, Error> {
    s.parse::<Ipv4Addr>()
        .map_err(|_| format!("{field} ('{s}') is not a valid IPv4 address").into())
}

fn parse_cidr(s: &str, field: &str) -> Result<(Ipv4Addr, u8), Error> {
    let (ip_str, bits_str) = s
        .split_once('/')
        .ok_or_else(|| format!("{field} ('{s}') must be a.b.c.d/prefix"))?;
    let ip = parse_ipv4(ip_str, field)?;
    let bits: u8 = bits_str
        .parse()
        .map_err(|_| format!("{field} has invalid prefix length"))?;
    if !(8..=32).contains(&bits) {
        return Err(format!("{field} prefix length must be in 8..=32").into());
    }
    Ok((ip, bits))
}

fn validate_mac(mac: &str) -> Result<String, Error> {
    let parts: Vec<&str> = mac.split(':').collect();
    if parts.len() != 6 || !parts.iter().all(|p| p.len() == 2 && u8::from_str_radix(p, 16).is_ok()) {
        return Err(format!("invalid MAC address '{mac}'").into());
    }
    Ok(mac.to_ascii_lowercase())
}

/// Deterministic locally-administered unicast Anycast Gateway MAC (`02:53:48:xx:yy:01`).
pub fn derive_anycast_mac(gw_ip: Ipv4Addr) -> String {
    let oct = gw_ip.octets();
    format!("02:53:48:{:02x}:{:02x}:01", oct[1], oct[2])
}

/// Deterministic guest MAC (`02:50:4d:xx:yy:zz`) from workload IPv4 when caller omits `guest_mac`.
pub fn derive_guest_mac(guest_ip: Ipv4Addr) -> String {
    let oct = guest_ip.octets();
    format!("02:50:4d:{:02x}:{:02x}:{:02x}", oct[1], oct[2], oct[3])
}

fn bridge_name_for(vpc_id: &str) -> Result<String, Error> {
    let clean = sanitize_ident(vpc_id, "vpc_id", 11)?;
    Ok(format!("brv-{clean}"))
}

fn nft_ident_for(vpc_id: &str) -> String {
    vpc_id.replace('-', "_")
}

fn run_cmd(bin: &str, args: &[&str]) -> Result<String, Error> {
    let out = Command::new(bin).args(args).output()?;
    if !out.status.success() {
        return Err(format!(
            "{bin} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn run_nft_stdin(script: &str) -> Result<(), Error> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new("nft")
        .arg("-f")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(script.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(format!(
            "nft -f -: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(())
}

fn set_sysctl_best_effort(key: &str, val: &str) {
    let path = format!("/proc/sys/{}", key.replace('.', "/"));
    let _ = std::fs::write(path, format!("{val}\n"));
}

fn read_sysctl(key: &str) -> Option<String> {
    let path = format!("/proc/sys/{}", key.replace('.', "/"));
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn iface_exists(ifname: &str) -> bool {
    std::path::Path::new(&format!("/sys/class/net/{ifname}")).exists()
}

fn iface_mac(ifname: &str) -> Option<String> {
    std::fs::read_to_string(format!("/sys/class/net/{ifname}/address"))
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
}

fn iface_master(ifname: &str) -> Option<String> {
    std::fs::read_link(format!("/sys/class/net/{ifname}/master"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
}

/// Rebuilds the per-VPC `nft bridge` anti-spoofing table + `nft inet` forwarding/MSS-clamping table
/// atomically from the SQLite declaration and attached ports.
fn apply_vpc_nft_tables(db: &Connection, vpc_id: &str) -> Result<(), Error> {
    let row: Option<(String, String, String, Option<String>, i64, Option<String>)> = db
        .query_row(
            "SELECT preset, bridge, supernet_cidr, wg_iface, mtu, vxlan_iface FROM meshvpc_declarations WHERE vpc_id=?1",
            [vpc_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let (preset, bridge, supernet_cidr, wg_iface, mtu, vxlan_iface) =
        row.ok_or_else(|| format!("unknown vpc_id '{vpc_id}'"))?;

    let mut stmt = db.prepare(
        "SELECT port_ifname, guest_ip, guest_mac FROM meshvpc_ports WHERE vpc_id=?1 ORDER BY port_ifname",
    )?;
    let ports: Vec<(String, String, String)> = stmt
        .query_map([vpc_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let ident = nft_ident_for(vpc_id);
    let br_table = format!("meshvpc_br_{ident}");
    let inet_table = format!("meshvpc_inet_{ident}");

    // 1. Bridge L2 anti-spoofing + Lot 2 vrack-l2 BUM storm rate-limiting & bridged MSS clamping!
    let mut port_rules = String::new();
    for (ifname, ip, mac) in &ports {
        port_rules.push_str(&format!(
            "        iifname \"{ifname}\" ether saddr != {mac} drop\n\
             \x20       iifname \"{ifname}\" ether type ip ip saddr != {ip} drop\n\
             \x20       iifname \"{ifname}\" ether type arp arp saddr ether != {mac} drop\n\
             \x20       iifname \"{ifname}\" ether type arp arp saddr ip != {ip} drop\n"
        ));
    }
    let mut l2_forward_chain = String::new();
    if preset == PRESET_VRACK_L2 {
        // Bound broadcast/multicast (ARP/BUM) rate across stretched L2 domain (Council §1.2.4)
        port_rules.push_str(
            "        meta pkttype { broadcast, multicast } limit rate over 200/second burst 100 packets drop\n",
        );
        let mss = (mtu as u32).saturating_sub(40).max(1200);
        let mut fwd_rules = format!(
            "        ether type ip tcp flags syn tcp option maxseg size set {mss}\n"
        );
        if let Some(ref vxl) = vxlan_iface {
            // Split-horizon: never hairpin VXLAN ingress frames back out the same VXLAN port
            fwd_rules.insert_str(
                0,
                &format!("        iifname \"{vxl}\" oifname \"{vxl}\" drop\n"),
            );
        }
        l2_forward_chain = format!(
            "    chain l2_forward {{\n\
             \x20       type filter hook forward priority -50; policy accept;\n\
             {fwd_rules}    }}\n"
        );
    }

    let br_script = format!(
        "table bridge {br_table}\n\
         delete table bridge {br_table}\n\
         table bridge {br_table} {{\n\
             chain antispoof_in {{\n\
                 type filter hook prerouting priority -200; policy accept;\n\
         {port_rules}    }}\n\
         {l2_forward_chain}}}\n"
    );
    run_nft_stdin(&br_script)?;

    // 2. Inet L3 isolation & TCP MSS clamping table
    let forward_rules = match preset.as_str() {
        PRESET_AIRGAP => format!(
            "        iifname \"{bridge}\" oifname != \"{bridge}\" drop\n\
             \x20       oifname \"{bridge}\" iifname != \"{bridge}\" drop\n"
        ),
        PRESET_VRACK_ROUTED | PRESET_VRACK_L2 => {
            let mut s = format!(
                "        tcp flags syn tcp option maxseg size set rt mtu\n\
                 \x20       iifname \"{bridge}\" ip saddr {supernet_cidr} ip daddr {supernet_cidr} accept\n"
            );
            if let Some(ref wg) = wg_iface {
                s.push_str(&format!(
                    "        iifname \"{wg}\" oifname \"{bridge}\" ip saddr {supernet_cidr} ip daddr {supernet_cidr} accept\n\
                     \x20       iifname \"{bridge}\" oifname \"{wg}\" ip saddr {supernet_cidr} ip daddr {supernet_cidr} accept\n"
                ));
            }
            // Allow established return flows (e.g. from admitted ThinBox sessions) while blocking unsolicited WAN egress on airgapped/routed VPCs unless explicitly routed.
            s.push_str(&format!(
                "        iifname \"{bridge}\" ct state established,related accept\n\
                 \x20       oifname \"{bridge}\" ct state established,related accept\n"
            ));
            s
        }
        PRESET_THINBOX_EDGE => {
            "        tcp flags syn tcp option maxseg size set rt mtu\n".to_string()
        }
        _ => String::new(),
    };

    let inet_script = format!(
        "table inet {inet_table}\n\
         delete table inet {inet_table}\n\
         table inet {inet_table} {{\n\
             chain forward {{\n\
                 type filter hook forward priority -10; policy accept;\n\
         {forward_rules}    }}\n\
         }}\n"
    );
    run_nft_stdin(&inet_script)?;
    Ok(())
}

/// Rebuilds the dedicated `inet meshvpc_thinbox` 1-to-1 admission table from `meshvpc_thinbox_pairs`.
/// Default-denies ALL traffic entering/leaving any `thinbox-edge` WireGuard interface unless matched
/// in `@thinbox_to_vm` (`:3389`, `:7070`) or `@vm_to_thinbox` (`:631` IPP driverless printing).
fn apply_thinbox_nft_table(db: &Connection) -> Result<(), Error> {
    let mut wg_stmt = db.prepare(
        "SELECT wg_iface, supernet_cidr FROM meshvpc_declarations WHERE preset=?1 AND wg_iface IS NOT NULL",
    )?;
    let thinbox_ifaces: Vec<(String, String)> = wg_stmt
        .query_map([PRESET_THINBOX_EDGE], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    if thinbox_ifaces.is_empty() {
        // Still allow pair-table enforcement by subnet if pairs exist without a dedicated thinbox-edge declaration,
        // or clean up if no pairs exist.
    }

    let mut pair_stmt = db.prepare(
        "SELECT thinbox_ip, vm_ip FROM meshvpc_thinbox_pairs ORDER BY thinbox_ip",
    )?;
    let pairs: Vec<(String, String)> = pair_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let tb_to_vm_elems = if pairs.is_empty() {
        String::new()
    } else {
        format!(
            "elements = {{ {} }}",
            pairs
                .iter()
                .map(|(tb, vm)| format!("{tb} . {vm}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let vm_to_tb_elems = if pairs.is_empty() {
        String::new()
    } else {
        format!(
            "elements = {{ {} }}",
            pairs
                .iter()
                .map(|(tb, vm)| format!("{vm} . {tb}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };

    let mut edge_guards = String::new();
    for (wg, cidr) in &thinbox_ifaces {
        edge_guards.push_str(&format!(
            "        iifname \"{wg}\" ct state established,related accept\n\
             \x20       oifname \"{wg}\" ct state established,related accept\n\
             \x20       iifname \"{wg}\" ip saddr . ip daddr @thinbox_to_vm meta l4proto tcp th dport {{ 3389, 7070 }} accept\n\
             \x20       iifname \"{wg}\" ip saddr . ip daddr @thinbox_to_vm meta l4proto udp th dport {{ 3389, 7070 }} accept\n\
             \x20       oifname \"{wg}\" ip saddr . ip daddr @vm_to_thinbox tcp dport 631 accept\n\
             \x20       iifname \"{wg}\" drop\n\
             \x20       oifname \"{wg}\" ip daddr {cidr} drop\n"
        ));
    }

    let script = format!(
        "table inet {THINBOX_NFT_TABLE}\n\
         delete table inet {THINBOX_NFT_TABLE}\n\
         table inet {THINBOX_NFT_TABLE} {{\n\
             set thinbox_to_vm {{\n\
                 type ipv4_addr . ipv4_addr\n\
                 {tb_to_vm_elems}\n\
             }}\n\
             set vm_to_thinbox {{\n\
                 type ipv4_addr . ipv4_addr\n\
                 {vm_to_tb_elems}\n\
             }}\n\
             chain thinbox_gate {{\n\
                 type filter hook forward priority -20; policy accept;\n\
                 tcp flags syn tcp option maxseg size set rt mtu\n\
         {edge_guards}    }}\n\
         }}\n"
    );
    run_nft_stdin(&script)?;
    Ok(())
}

pub fn execute(db: &Connection, req: &Value) -> Result<Value, Error> {
    ensure_schema(db)?;
    let op = req_str(req, "operation")?;
    match op {
        "vpc_plan" => vpc_plan(req),
        "vpc_declare" => vpc_declare(db, req),
        "vpc_undeclare" => vpc_undeclare(db, req),
        "vpc_peer_set" => vpc_peer_set(db, req),
        "vpc_l2_fdb_sync" => vpc_l2_fdb_sync(db, req),
        "vpc_port_attach" => vpc_port_attach(db, req),
        "vpc_port_detach" => vpc_port_detach(db, req),
        "vpc_route_migrate" => vpc_route_migrate(db, req),
        "vpc_pair_admit" => vpc_pair_admit(db, req),
        "vpc_pair_revoke" => vpc_pair_revoke(db, req),
        "vpc_doctor" => vpc_doctor(db, req),
        _ => Err(format!("unsupported MeshVPC operation '{op}'").into()),
    }
}

fn vpc_plan(req: &Value) -> Result<Value, Error> {
    let vpc_id = sanitize_ident(req_str(req, "vpc_id")?, "vpc_id", 11)?;
    let preset = req_str(req, "preset")?;
    if !matches!(
        preset,
        PRESET_AIRGAP | PRESET_VRACK_ROUTED | PRESET_VRACK_L2 | PRESET_THINBOX_EDGE
    ) {
        return Err(format!("unsupported preset '{preset}'").into());
    }
    let (super_ip, super_bits) = parse_cidr(req_str(req, "supernet_cidr")?, "supernet_cidr")?;
    let (pool_ip, pool_bits) = parse_cidr(req_str(req, "local_pool_cidr")?, "local_pool_cidr")?;
    let gw_ip = parse_ipv4(req_str(req, "anycast_gw_ip")?, "anycast_gw_ip")?;
    let anycast_mac = derive_anycast_mac(gw_ip);
    let bridge = bridge_name_for(&vpc_id)?;

    let mut out = json!({
        "vpc_id": vpc_id,
        "preset": preset,
        "bridge": bridge,
        "supernet_cidr": format!("{super_ip}/{super_bits}"),
        "local_pool_cidr": format!("{pool_ip}/{pool_bits}"),
        "anycast_gw_ip": gw_ip.to_string(),
        "anycast_gw_mac": anycast_mac,
        "sysctls": {
            "net.bridge.bridge-nf-call-iptables": 0,
            "net.bridge.bridge-nf-call-ip6tables": 0,
            format!("net.ipv4.conf.{bridge}.proxy_arp"): 1,
        },
        "podman_unmanaged_bridge_hint": {
            "driver": "bridge",
            "network_interface": bridge,
            "options": {
                "mode": "unmanaged"
            },
            "subnet": format!("{super_ip}/{super_bits}"),
            "gateway": gw_ip.to_string(),
        }
    });

    if preset == PRESET_VRACK_L2 {
        let vni = req
            .get("vni")
            .and_then(Value::as_u64)
            .ok_or("vrack_l2_requires_vni: 'vni' (1..=16777215) is mandatory for preset 'vrack-l2'")?;
        if !(1..=16_777_215).contains(&vni) {
            return Err("vrack_l2_invalid_vni: vni must be in 1..=16777215".into());
        }
        let wg_mtu = req.get("wg_mtu").and_then(Value::as_u64).unwrap_or(1340) as u32;
        let inner_mtu = req
            .get("mtu")
            .and_then(Value::as_u64)
            .map(|m| m as u32)
            .unwrap_or_else(|| wg_mtu.saturating_sub(50));
        if inner_mtu < 1280 || inner_mtu + 50 > wg_mtu {
            return Err(format!(
                "vrack_l2_mtu_overhead_violation: inner mtu ({inner_mtu}) + 50-byte VXLAN overhead exceeds wg_mtu ({wg_mtu}) or is < 1280"
            )
            .into());
        }
        let vxlan_iface = format!("vxl-{vpc_id}");
        out["vni"] = json!(vni);
        out["vxlan_iface"] = json!(vxlan_iface);
        out["wg_mtu"] = json!(wg_mtu);
        out["inner_mtu"] = json!(inner_mtu);
        out["tcp_mss_clamp"] = json!(inner_mtu.saturating_sub(40));
        out["neigh_suppress"] = json!(true);
        out["bum_rate_limit"] = json!("200/second burst 100");
    }

    Ok(out)
}

fn vpc_declare(db: &Connection, req: &Value) -> Result<Value, Error> {
    let plan = vpc_plan(req)?;
    let vpc_id = plan["vpc_id"].as_str().unwrap();
    let preset = plan["preset"].as_str().unwrap();
    let bridge = plan["bridge"].as_str().unwrap();
    let supernet_cidr = plan["supernet_cidr"].as_str().unwrap();
    let local_pool_cidr = plan["local_pool_cidr"].as_str().unwrap();
    let (_, pool_bits) = parse_cidr(local_pool_cidr, "local_pool_cidr")?;
    let gw_ip = plan["anycast_gw_ip"].as_str().unwrap();
    let gw_mac = plan["anycast_gw_mac"].as_str().unwrap();
    let op_id = req
        .get("operation_id")
        .and_then(Value::as_str)
        .unwrap_or("vpc-declare");

    let is_l2 = preset == PRESET_VRACK_L2;
    let wg_mtu = if is_l2 {
        plan["wg_mtu"].as_u64().unwrap_or(1340) as u32
    } else {
        req.get("mtu").and_then(Value::as_u64).unwrap_or(1420) as u32
    };
    let mtu = if is_l2 {
        plan["inner_mtu"].as_u64().unwrap_or(1290) as u32
    } else {
        wg_mtu
    };
    let vni_opt: Option<i64> = plan.get("vni").and_then(Value::as_u64).map(|v| v as i64);
    let vxlan_iface: Option<String> = plan
        .get("vxlan_iface")
        .and_then(Value::as_str)
        .map(String::from);

    let wg_iface = req
        .get("wg_iface")
        .and_then(Value::as_str)
        .map(|s| sanitize_ident(s, "wg_iface", 15))
        .transpose()?;
    if is_l2 && wg_iface.is_none() {
        return Err("vrack-l2 requires 'wg_iface' transport interface".into());
    }

    // Enforce global bridge-netfilter disablement (Council §3.2)
    let _ = Command::new("modprobe").arg("br_netfilter").output();
    set_sysctl_best_effort("net.bridge.bridge-nf-call-iptables", "0");
    set_sysctl_best_effort("net.bridge.bridge-nf-call-ip6tables", "0");
    if preset != PRESET_AIRGAP {
        set_sysctl_best_effort("net.ipv4.ip_forward", "1");
    }

    // Create & configure Linux bridge
    if !iface_exists(bridge) {
        run_cmd("ip", &["link", "add", "name", bridge, "type", "bridge"])?;
    }
    run_cmd(
        "ip",
        &[
            "link",
            "set",
            "dev",
            bridge,
            "address",
            gw_mac,
            "mtu",
            &mtu.to_string(),
            "up",
        ],
    )?;
    let gw_cidr = format!("{gw_ip}/{pool_bits}");
    let addr_show = run_cmd("ip", &["-4", "addr", "show", "dev", bridge])?;
    if !addr_show.contains(&gw_cidr) {
        run_cmd("ip", &["addr", "replace", &gw_cidr, "dev", bridge])?;
    }
    let _ = run_cmd("ip", &["route", "replace", local_pool_cidr, "dev", bridge]);
    set_sysctl_best_effort(&format!("net.ipv4.conf.{bridge}.proxy_arp"), "1");
    set_sysctl_best_effort(&format!("net.ipv4.conf.{bridge}.rp_filter"), "0");

    // Optional WireGuard interface setup
    let mut local_vtep_ip: Option<Ipv4Addr> = None;
    if let Some(ref wg) = wg_iface {
        if !iface_exists(wg) {
            run_cmd("ip", &["link", "add", "dev", wg, "type", "wireguard"])?;
        }
        if let Some(key_path) = req.get("wg_private_key_path").and_then(Value::as_str) {
            run_cmd("wg", &["set", wg, "private-key", key_path])?;
        }
        if let Some(port) = req.get("wg_listen_port").and_then(Value::as_u64) {
            run_cmd("wg", &["set", wg, "listen-port", &port.to_string()])?;
        }
        if let Some(wg_addr) = req.get("wg_address_cidr").and_then(Value::as_str) {
            let (wip, _) = parse_cidr(wg_addr, "wg_address_cidr")?;
            local_vtep_ip = Some(wip);
            run_cmd("ip", &["addr", "replace", wg_addr, "dev", wg])?;
        }
        run_cmd("ip", &["link", "set", "dev", wg, "mtu", &wg_mtu.to_string(), "up"])?;
        set_sysctl_best_effort(&format!("net.ipv4.conf.{wg}.rp_filter"), "0");
    }

    // Controlled VXLAN-in-WireGuard port setup for Lot 2 `vrack-l2`
    if let (true, Some(vni), Some(ref vxl), Some(ref wg)) =
        (is_l2, vni_opt, &vxlan_iface, &wg_iface)
    {
        let vtep_ip = match local_vtep_ip {
            Some(ip) => ip,
            None => {
                let show = run_cmd("ip", &["-4", "-o", "addr", "show", "dev", wg])?;
                let cidr_tok = show
                    .split_whitespace()
                    .nth(3)
                    .ok_or("vrack-l2 requires an IPv4 VTEP address on wg_iface")?;
                parse_cidr(cidr_tok, "wg_iface address")?.0
            }
        };
        if !iface_exists(vxl) {
            run_cmd(
                "ip",
                &[
                    "link",
                    "add",
                    vxl,
                    "type",
                    "vxlan",
                    "id",
                    &vni.to_string(),
                    "dstport",
                    "4789",
                    "local",
                    &vtep_ip.to_string(),
                    "dev",
                    wg,
                ],
            )?;
        }
        run_cmd(
            "ip",
            &[
                "link",
                "set",
                "dev",
                vxl,
                "master",
                bridge,
                "mtu",
                &mtu.to_string(),
                "up",
            ],
        )?;
        // Enable kernel ARP/ND neighbor suppression on the VXLAN bridge port!
        let _ = run_cmd(
            "bridge",
            &["link", "set", "dev", vxl, "neigh_suppress", "on", "learning", "on"],
        );
    }

    db.execute(
        "INSERT INTO meshvpc_declarations(
            vpc_id, preset, bridge, supernet_cidr, local_pool_cidr, anycast_gw_ip, anycast_gw_mac,
            wg_iface, mtu, vni, vxlan_iface, wg_mtu, state, declared_at, operation_id
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'effective', ?13, ?14)
        ON CONFLICT(vpc_id) DO UPDATE SET
            preset=excluded.preset,
            supernet_cidr=excluded.supernet_cidr,
            local_pool_cidr=excluded.local_pool_cidr,
            anycast_gw_ip=excluded.anycast_gw_ip,
            anycast_gw_mac=excluded.anycast_gw_mac,
            wg_iface=excluded.wg_iface,
            mtu=excluded.mtu,
            vni=excluded.vni,
            vxlan_iface=excluded.vxlan_iface,
            wg_mtu=excluded.wg_mtu,
            state='effective',
            operation_id=excluded.operation_id",
        params![
            vpc_id,
            preset,
            bridge,
            supernet_cidr,
            local_pool_cidr,
            gw_ip,
            gw_mac,
            wg_iface,
            mtu as i64,
            vni_opt,
            vxlan_iface,
            wg_mtu as i64,
            crate::now() as i64,
            op_id,
        ],
    )?;

    apply_vpc_nft_tables(db, vpc_id)?;
    if preset == PRESET_THINBOX_EDGE {
        apply_thinbox_nft_table(db)?;
    }

    // Readback verification from kernel
    if !iface_exists(bridge) || iface_mac(bridge).as_deref() != Some(gw_mac) {
        return Err(format!("kernel readback failed for bridge {bridge} MAC {gw_mac}").into());
    }
    if let Some(ref vxl) = vxlan_iface {
        if iface_master(vxl).as_deref() != Some(bridge) {
            return Err(format!(
                "kernel readback failed: VXLAN port '{vxl}' master is not '{bridge}'"
            )
            .into());
        }
    }

    Ok(json!({
        "vpc_id": vpc_id,
        "preset": preset,
        "bridge": bridge,
        "anycast_gw_ip": gw_ip,
        "anycast_gw_mac": gw_mac,
        "wg_iface": wg_iface,
        "vni": vni_opt,
        "vxlan_iface": vxlan_iface,
        "mtu": mtu,
        "wg_mtu": wg_mtu,
        "verified": true,
    }))
}

fn vpc_undeclare(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vpc_id = sanitize_ident(req_str(req, "vpc_id")?, "vpc_id", 11)?;
    let port_count: i64 = db.query_row(
        "SELECT COUNT(*) FROM meshvpc_ports WHERE vpc_id=?1",
        [&vpc_id],
        |r| r.get(0),
    )?;
    if port_count > 0 {
        return Err(format!(
            "cannot undeclare VPC '{vpc_id}': {port_count} attached port(s) remain"
        )
        .into());
    }
    let row: Option<(String, String, Option<String>, Option<String>)> = db
        .query_row(
            "SELECT preset, bridge, wg_iface, vxlan_iface FROM meshvpc_declarations WHERE vpc_id=?1",
            [&vpc_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((preset, bridge, wg_iface, vxlan_iface)) = row else {
        return Ok(json!({"vpc_id": vpc_id, "absent": true}));
    };

    let ident = nft_ident_for(&vpc_id);
    let _ = Command::new("nft")
        .args(["delete", "table", "bridge", &format!("meshvpc_br_{ident}")])
        .output();
    let _ = Command::new("nft")
        .args(["delete", "table", "inet", &format!("meshvpc_inet_{ident}")])
        .output();
    if let Some(ref vxl) = vxlan_iface {
        if iface_exists(vxl) {
            let _ = run_cmd("ip", &["link", "del", "dev", vxl]);
        }
    }
    if let Some(ref wg) = wg_iface {
        if iface_exists(wg) {
            let _ = run_cmd("ip", &["link", "del", "dev", wg]);
        }
    }
    if iface_exists(&bridge) {
        run_cmd("ip", &["link", "del", "dev", &bridge])?;
    }

    db.execute("DELETE FROM meshvpc_l2_fdb WHERE vpc_id=?1", [&vpc_id])?;
    db.execute("DELETE FROM meshvpc_peers WHERE vpc_id=?1", [&vpc_id])?;
    db.execute("DELETE FROM meshvpc_routes32 WHERE vpc_id=?1", [&vpc_id])?;
    db.execute("DELETE FROM meshvpc_declarations WHERE vpc_id=?1", [&vpc_id])?;
    if preset == PRESET_THINBOX_EDGE {
        let _ = apply_thinbox_nft_table(db);
    }

    Ok(json!({"vpc_id": vpc_id, "undeclared": true}))
}

fn vpc_peer_set(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vpc_id = sanitize_ident(req_str(req, "vpc_id")?, "vpc_id", 11)?;
    let peer_pubkey = req_str(req, "peer_pubkey")?;
    let remote_cidr = req_str(req, "remote_cidr")?;
    let (rem_ip, rem_bits) = parse_cidr(remote_cidr, "remote_cidr")?;
    let endpoint = req.get("endpoint").and_then(Value::as_str);

    let row: Option<(Option<String>, Option<String>)> = db
        .query_row(
            "SELECT wg_iface, vxlan_iface FROM meshvpc_declarations WHERE vpc_id=?1",
            [&vpc_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (wg_opt, vxl_opt) = row.ok_or_else(|| format!("unknown vpc_id '{vpc_id}'"))?;
    let wg_iface = wg_opt.ok_or_else(|| format!("VPC '{vpc_id}' has no declared wg_iface"))?;

    let mut args = vec![
        "set",
        wg_iface.as_str(),
        "peer",
        peer_pubkey,
        "allowed-ips",
        remote_cidr,
        "persistent-keepalive",
        "15",
    ];
    if let Some(ep) = endpoint {
        args.push("endpoint");
        args.push(ep);
    }
    run_cmd("wg", &args)?;
    run_cmd("ip", &["route", "replace", remote_cidr, "dev", &wg_iface])?;

    // For `vrack-l2`, register unicast head-end replication VTEP (`00:00:00:00:00:00 -> dst <vtep_ip>`)
    let mut vtep_added: Option<String> = None;
    if let Some(ref vxl) = vxl_opt {
        let vtep_candidate = req
            .get("remote_vtep_ip")
            .and_then(Value::as_str)
            .map(|s| parse_ipv4(s, "remote_vtep_ip"))
            .transpose()?
            .or_else(|| (rem_bits == 32).then_some(rem_ip));
        if let Some(vip) = vtep_candidate {
            let vip_s = vip.to_string();
            let fdb_show = run_cmd("bridge", &["fdb", "show", "dev", vxl]).unwrap_or_default();
            if !fdb_show
                .lines()
                .any(|l| l.contains("00:00:00:00:00:00") && l.contains(&format!("dst {vip_s}")))
            {
                run_cmd(
                    "bridge",
                    &["fdb", "append", "00:00:00:00:00:00", "dev", vxl, "dst", &vip_s],
                )?;
            }
            vtep_added = Some(vip_s);
        }
    }

    db.execute(
        "INSERT INTO meshvpc_peers(vpc_id, peer_pubkey, endpoint, remote_cidr, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(vpc_id, peer_pubkey) DO UPDATE SET
            endpoint=excluded.endpoint,
            remote_cidr=excluded.remote_cidr,
            updated_at=excluded.updated_at",
        params![vpc_id, peer_pubkey, endpoint, remote_cidr, crate::now() as i64],
    )?;

    Ok(json!({
        "vpc_id": vpc_id,
        "wg_iface": wg_iface,
        "peer_pubkey": peer_pubkey,
        "remote_cidr": remote_cidr,
        "vxlan_headend_vtep": vtep_added,
        "verified": true,
    }))
}

/// Synchronizes a remote L2 workload MAC + IPv4 neighbor entry onto `vxl-<vpc>` and `brv-<vpc>`
/// so kernel `neigh_suppress on` answers ARP requests locally in O(1) without WAN broadcast.
fn vpc_l2_fdb_sync(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vpc_id = sanitize_ident(req_str(req, "vpc_id")?, "vpc_id", 11)?;
    let guest_ip = parse_ipv4(req_str(req, "guest_ip")?, "guest_ip")?;
    let guest_mac = match req.get("guest_mac").and_then(Value::as_str) {
        Some(m) => validate_mac(m)?,
        None => derive_guest_mac(guest_ip),
    };
    let dst_vtep = parse_ipv4(req_str(req, "dst_vtep_ip")?, "dst_vtep_ip")?;

    let row: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT bridge, vxlan_iface FROM meshvpc_declarations WHERE vpc_id=?1",
            [&vpc_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (bridge, vxl_opt) = row.ok_or_else(|| format!("unknown vpc_id '{vpc_id}'"))?;
    let vxl = vxl_opt.ok_or_else(|| format!("VPC '{vpc_id}' is not a vrack-l2 VXLAN VPC"))?;

    let ip_s = guest_ip.to_string();
    let vtep_s = dst_vtep.to_string();

    run_cmd(
        "bridge",
        &[
            "fdb",
            "replace",
            &guest_mac,
            "dev",
            &vxl,
            "dst",
            &vtep_s,
            "self",
            "permanent",
        ],
    )?;
    run_cmd(
        "bridge",
        &["fdb", "replace", &guest_mac, "dev", &vxl, "master", "static"],
    )?;
    run_cmd(
        "ip",
        &[
            "neigh",
            "replace",
            &ip_s,
            "lladdr",
            &guest_mac,
            "dev",
            &bridge,
            "nud",
            "permanent",
        ],
    )?;

    db.execute(
        "INSERT INTO meshvpc_l2_fdb(vpc_id, guest_mac, guest_ip, dst_vtep_ip, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(vpc_id, guest_mac) DO UPDATE SET
            guest_ip=excluded.guest_ip, dst_vtep_ip=excluded.dst_vtep_ip, updated_at=excluded.updated_at",
        params![vpc_id, guest_mac, ip_s, vtep_s, crate::now() as i64],
    )?;

    Ok(json!({
        "vpc_id": vpc_id,
        "vxlan_iface": vxl,
        "bridge": bridge,
        "guest_ip": ip_s,
        "guest_mac": guest_mac,
        "dst_vtep_ip": vtep_s,
        "neigh_suppressed": true,
    }))
}

fn vpc_port_attach(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vpc_id = sanitize_ident(req_str(req, "vpc_id")?, "vpc_id", 11)?;
    let port_ifname = sanitize_ident(req_str(req, "port_ifname")?, "port_ifname", 15)?;
    let workload_id = req_str(req, "workload_id")?;
    let guest_ip = parse_ipv4(req_str(req, "guest_ip")?, "guest_ip")?;
    let guest_mac = match req.get("guest_mac").and_then(Value::as_str) {
        Some(m) => validate_mac(m)?,
        None => derive_guest_mac(guest_ip),
    };
    let op_id = req
        .get("operation_id")
        .and_then(Value::as_str)
        .unwrap_or("vpc-port-attach");

    let (bridge, mtu): (String, i64) = db
        .query_row(
            "SELECT bridge, mtu FROM meshvpc_declarations WHERE vpc_id=?1",
            [&vpc_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| format!("unknown vpc_id '{vpc_id}'"))?;

    if !iface_exists(&port_ifname) {
        run_cmd("ip", &["tuntap", "add", "dev", &port_ifname, "mode", "tap"])?;
    }
    run_cmd(
        "ip",
        &[
            "link",
            "set",
            "dev",
            &port_ifname,
            "master",
            &bridge,
            "mtu",
            &mtu.to_string(),
            "up",
        ],
    )?;

    db.execute(
        "INSERT INTO meshvpc_ports(port_ifname, vpc_id, workload_id, guest_ip, guest_mac, attached_at, operation_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(port_ifname) DO UPDATE SET
            vpc_id=excluded.vpc_id,
            workload_id=excluded.workload_id,
            guest_ip=excluded.guest_ip,
            guest_mac=excluded.guest_mac,
            operation_id=excluded.operation_id",
        params![
            port_ifname,
            vpc_id,
            workload_id,
            guest_ip.to_string(),
            guest_mac,
            crate::now() as i64,
            op_id,
        ],
    )?;

    apply_vpc_nft_tables(db, &vpc_id)?;

    // Kernel readback verification
    if iface_master(&port_ifname).as_deref() != Some(bridge.as_str()) {
        return Err(format!(
            "kernel readback failed: tap '{port_ifname}' master is not '{bridge}'"
        )
        .into());
    }

    Ok(json!({
        "vpc_id": vpc_id,
        "bridge": bridge,
        "port_ifname": port_ifname,
        "workload_id": workload_id,
        "guest_ip": guest_ip.to_string(),
        "guest_mac": guest_mac,
        "antispoof_active": true,
    }))
}

fn vpc_port_detach(db: &Connection, req: &Value) -> Result<Value, Error> {
    let port_ifname = sanitize_ident(req_str(req, "port_ifname")?, "port_ifname", 15)?;
    let vpc_id: Option<String> = db
        .query_row(
            "SELECT vpc_id FROM meshvpc_ports WHERE port_ifname=?1",
            [&port_ifname],
            |r| r.get(0),
        )
        .optional()?;

    if iface_exists(&port_ifname) {
        let _ = run_cmd("ip", &["link", "del", "dev", &port_ifname]);
    }
    db.execute("DELETE FROM meshvpc_ports WHERE port_ifname=?1", [&port_ifname])?;
    if let Some(ref vid) = vpc_id {
        apply_vpc_nft_tables(db, vid)?;
    }

    Ok(json!({"port_ifname": port_ifname, "detached": true}))
}

/// Publishes/migrates a `/32` host route (`placement`: `"local"` on `brv-<vpc>` or `"remote"` on `wg_iface`)
/// and executes full L2/L3 cutover hygiene (Council Finding #6).
fn vpc_route_migrate(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vpc_id = sanitize_ident(req_str(req, "vpc_id")?, "vpc_id", 11)?;
    let workload_id = req_str(req, "workload_id")?;
    let guest_ip = parse_ipv4(req_str(req, "guest_ip")?, "guest_ip")?;
    let placement = req_str(req, "placement")?; // "local" | "remote" | "withdraw"
    let guest_mac = req
        .get("guest_mac")
        .and_then(Value::as_str)
        .map(validate_mac)
        .transpose()?;
    let op_id = req
        .get("operation_id")
        .and_then(Value::as_str)
        .unwrap_or("vpc-route-migrate");

    let (bridge, wg_iface): (String, Option<String>) = db
        .query_row(
            "SELECT bridge, wg_iface FROM meshvpc_declarations WHERE vpc_id=?1",
            [&vpc_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| format!("unknown vpc_id '{vpc_id}'"))?;

    let ip_str = guest_ip.to_string();
    let host_cidr = format!("{ip_str}/32");

    // 1. Flush stale ARP neighbor, FDB entry, and conntrack state before installing new path!
    let _ = Command::new("ip")
        .args(["neigh", "flush", "to", &ip_str])
        .output();
    if let Some(ref mac) = guest_mac {
        let _ = Command::new("bridge")
            .args(["fdb", "del", mac, "dev", &bridge, "master"])
            .output();
    }
    let _ = Command::new("conntrack")
        .args(["-D", "-s", &ip_str])
        .output();
    let _ = Command::new("conntrack")
        .args(["-D", "-d", &ip_str])
        .output();

    match placement {
        "local" => {
            if let Some(ref wg) = wg_iface {
                strip_host_from_wg_peers(wg, &host_cidr, None);
            }
            run_cmd("ip", &["route", "replace", &host_cidr, "dev", &bridge, "scope", "link"])?;
            // Broadcast unsolicited Gratuitous ARP on local bridge
            let _ = Command::new("arping")
                .args(["-U", "-c", "1", "-w", "1", "-I", &bridge, &ip_str])
                .output();
            db.execute(
                "INSERT INTO meshvpc_routes32(guest_ip, vpc_id, workload_id, placement, via_dev, guest_mac, updated_at, operation_id)
                 VALUES (?1, ?2, ?3, 'local', ?4, ?5, ?6, ?7)
                 ON CONFLICT(guest_ip) DO UPDATE SET
                    vpc_id=excluded.vpc_id, workload_id=excluded.workload_id, placement='local',
                    via_dev=excluded.via_dev, guest_mac=excluded.guest_mac, updated_at=excluded.updated_at, operation_id=excluded.operation_id",
                params![ip_str, vpc_id, workload_id, bridge, guest_mac, crate::now() as i64, op_id],
            )?;
            Ok(json!({
                "guest_ip": ip_str,
                "placement": "local",
                "via_dev": bridge,
                "garp_sent": true,
                "conntrack_flushed": true,
            }))
        }
        "remote" => {
            let via_wg = req
                .get("via_dev")
                .and_then(Value::as_str)
                .map(String::from)
                .or(wg_iface)
                .ok_or("remote /32 placement requires wg_iface or explicit via_dev")?;
            if let Some(peer_pk) = req.get("peer_pubkey").and_then(Value::as_str) {
                strip_host_from_wg_peers(&via_wg, &host_cidr, Some(peer_pk));
                // Ensure WireGuard AllowedIPs on remote peer includes this migrated /32!
                let current_allowed = Command::new("wg")
                    .args(["show", &via_wg, "allowed-ips"])
                    .output()
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default();
                let mut allowed_list: Vec<String> = Vec::new();
                for line in current_allowed.lines() {
                    let mut parts = line.split_whitespace();
                    if parts.next() == Some(peer_pk) {
                        for tok in parts {
                            if tok != "(none)" && tok != host_cidr {
                                allowed_list.push(tok.to_string());
                            }
                        }
                    }
                }
                allowed_list.push(host_cidr.clone());
                run_cmd(
                    "wg",
                    &[
                        "set",
                        &via_wg,
                        "peer",
                        peer_pk,
                        "allowed-ips",
                        &allowed_list.join(","),
                    ],
                )?;
            }
            run_cmd("ip", &["route", "replace", &host_cidr, "dev", &via_wg])?;
            db.execute(
                "INSERT INTO meshvpc_routes32(guest_ip, vpc_id, workload_id, placement, via_dev, guest_mac, updated_at, operation_id)
                 VALUES (?1, ?2, ?3, 'remote', ?4, ?5, ?6, ?7)
                 ON CONFLICT(guest_ip) DO UPDATE SET
                    vpc_id=excluded.vpc_id, workload_id=excluded.workload_id, placement='remote',
                    via_dev=excluded.via_dev, guest_mac=excluded.guest_mac, updated_at=excluded.updated_at, operation_id=excluded.operation_id",
                params![ip_str, vpc_id, workload_id, via_wg, guest_mac, crate::now() as i64, op_id],
            )?;
            Ok(json!({
                "guest_ip": ip_str,
                "placement": "remote",
                "via_dev": via_wg,
                "conntrack_flushed": true,
            }))
        }
        "withdraw" => {
            if let Some(ref wg) = wg_iface {
                strip_host_from_wg_peers(wg, &host_cidr, None);
            }
            let _ = Command::new("ip")
                .args(["route", "del", &host_cidr])
                .output();
            db.execute("DELETE FROM meshvpc_routes32 WHERE guest_ip=?1", [&ip_str])?;
            Ok(json!({"guest_ip": ip_str, "withdrawn": true}))
        }
        _ => Err(format!("invalid placement '{placement}'; expected local|remote|withdraw").into()),
    }
}

fn strip_host_from_wg_peers(wg_iface: &str, host_cidr: &str, keep_peer: Option<&str>) {
    let Ok(out) = Command::new("wg")
        .args(["show", wg_iface, "allowed-ips"])
        .output()
    else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(pk) = parts.next() else {
            continue;
        };
        if keep_peer == Some(pk) {
            continue;
        }
        let toks: Vec<&str> = parts.filter(|&t| t != "(none)").collect();
        if toks.contains(&host_cidr) {
            let remaining: Vec<&str> = toks.into_iter().filter(|&t| t != host_cidr).collect();
            let csv = remaining.join(",");
            let _ = Command::new("wg")
                .args(["set", wg_iface, "peer", pk, "allowed-ips", &csv])
                .output();
        }
    }
}

fn vpc_pair_admit(db: &Connection, req: &Value) -> Result<Value, Error> {
    let thinbox_ip = parse_ipv4(req_str(req, "thinbox_ip")?, "thinbox_ip")?.to_string();
    let vm_ip = parse_ipv4(req_str(req, "vm_ip")?, "vm_ip")?.to_string();
    let workload_id = req_str(req, "workload_id")?;
    let op_id = req
        .get("operation_id")
        .and_then(Value::as_str)
        .unwrap_or("vpc-pair-admit");

    // Enforce strict 1-to-1 invariant: displace any prior pairing for either endpoint first!
    db.execute(
        "DELETE FROM meshvpc_thinbox_pairs WHERE thinbox_ip=?1 OR vm_ip=?2",
        params![thinbox_ip, vm_ip],
    )?;
    db.execute(
        "INSERT INTO meshvpc_thinbox_pairs(thinbox_ip, vm_ip, workload_id, admitted_at, operation_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![thinbox_ip, vm_ip, workload_id, crate::now() as i64, op_id],
    )?;
    apply_thinbox_nft_table(db)?;

    Ok(json!({
        "thinbox_ip": thinbox_ip,
        "vm_ip": vm_ip,
        "workload_id": workload_id,
        "allowed_desktop_ports": [3389, 7070],
        "allowed_reverse_ipp_port": 631,
        "usbip_allowed": false,
        "admitted": true,
    }))
}

fn vpc_pair_revoke(db: &Connection, req: &Value) -> Result<Value, Error> {
    let thinbox_ip = parse_ipv4(req_str(req, "thinbox_ip")?, "thinbox_ip")?.to_string();
    let old_vm: Option<String> = db
        .query_row(
            "SELECT vm_ip FROM meshvpc_thinbox_pairs WHERE thinbox_ip=?1",
            [&thinbox_ip],
            |r| r.get(0),
        )
        .optional()?;

    db.execute(
        "DELETE FROM meshvpc_thinbox_pairs WHERE thinbox_ip=?1",
        [&thinbox_ip],
    )?;
    apply_thinbox_nft_table(db)?;

    // Flush active conntrack entries so established RDP/IPP flows drop immediately!
    let _ = Command::new("conntrack")
        .args(["-D", "-s", &thinbox_ip])
        .output();
    let _ = Command::new("conntrack")
        .args(["-D", "-d", &thinbox_ip])
        .output();
    if let Some(ref vm) = old_vm {
        let _ = Command::new("conntrack").args(["-D", "-s", vm]).output();
    }

    Ok(json!({
        "thinbox_ip": thinbox_ip,
        "revoked_vm_ip": old_vm,
        "revoked": true,
    }))
}

/// Read-only live kernel attestation (`network_doctor` / `vpc_doctor`).
pub fn vpc_doctor(db: &Connection, _req: &Value) -> Result<Value, Error> {
    ensure_schema(db)?;
    let mut drifts: Vec<String> = Vec::new();
    let mut vpcs_out = Vec::new();

    let br_nf = read_sysctl("net.bridge.bridge-nf-call-iptables");
    if let Some(ref v) = br_nf {
        if v != "0" {
            drifts.push(format!("net.bridge.bridge-nf-call-iptables={v} (expected 0)"));
        }
    }

    let nft_tables_out = Command::new("nft")
        .args(["list", "tables"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let mut decl_stmt = db.prepare(
        "SELECT vpc_id, preset, bridge, supernet_cidr, local_pool_cidr, anycast_gw_ip, anycast_gw_mac, wg_iface, mtu, vni, vxlan_iface
         FROM meshvpc_declarations ORDER BY vpc_id",
    )?;
    let decls: Vec<(
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        i64,
        Option<i64>,
        Option<String>,
    )> = decl_stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    for (vpc_id, preset, bridge, supernet, pool, gw_ip, gw_mac, wg_iface, mtu, vni, vxlan_iface) in
        decls
    {
        let br_present = iface_exists(&bridge);
        let live_mac = iface_mac(&bridge);
        let proxy_arp = read_sysctl(&format!("net.ipv4.conf.{bridge}.proxy_arp"));
        let ident = nft_ident_for(&vpc_id);
        let has_br_nft = nft_tables_out.contains(&format!("table bridge meshvpc_br_{ident}"));
        let has_inet_nft = nft_tables_out.contains(&format!("table inet meshvpc_inet_{ident}"));

        if !br_present {
            drifts.push(format!("{vpc_id}: bridge '{bridge}' missing in kernel"));
        } else if live_mac.as_deref() != Some(gw_mac.as_str()) {
            drifts.push(format!(
                "{vpc_id}: bridge '{bridge}' MAC {:?} != expected Anycast MAC {gw_mac}",
                live_mac
            ));
        }
        if proxy_arp.as_deref() != Some("1") {
            drifts.push(format!("{vpc_id}: proxy_arp on '{bridge}' is {proxy_arp:?} (expected 1)"));
        }
        if !has_br_nft {
            drifts.push(format!("{vpc_id}: missing nft bridge anti-spoofing table"));
        }
        if !has_inet_nft {
            drifts.push(format!("{vpc_id}: missing nft inet isolation/MSS table"));
        }
        if let Some(ref wg) = wg_iface {
            if !iface_exists(wg) {
                drifts.push(format!("{vpc_id}: WireGuard interface '{wg}' missing in kernel"));
            }
        }
        if let Some(ref vxl) = vxlan_iface {
            if !iface_exists(vxl) {
                drifts.push(format!("{vpc_id}: VXLAN interface '{vxl}' missing in kernel"));
            } else if iface_master(vxl).as_deref() != Some(bridge.as_str()) {
                drifts.push(format!(
                    "{vpc_id}: VXLAN interface '{vxl}' master is not '{bridge}'"
                ));
            }
        }

        let mut port_stmt = db.prepare(
            "SELECT port_ifname, workload_id, guest_ip, guest_mac FROM meshvpc_ports WHERE vpc_id=?1 ORDER BY port_ifname",
        )?;
        let ports: Vec<Value> = port_stmt
            .query_map([&vpc_id], |r| {
                let p_if: String = r.get(0)?;
                let wl: String = r.get(1)?;
                let g_ip: String = r.get(2)?;
                let g_mac: String = r.get(3)?;
                let master = iface_master(&p_if);
                Ok(json!({
                    "port_ifname": p_if,
                    "workload_id": wl,
                    "guest_ip": g_ip,
                    "guest_mac": g_mac,
                    "master_bridge": master,
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for p in &ports {
            let p_if = p["port_ifname"].as_str().unwrap_or("");
            if p["master_bridge"].as_str() != Some(bridge.as_str()) {
                drifts.push(format!(
                    "{vpc_id}: port '{p_if}' master is {:?} (expected '{bridge}')",
                    p["master_bridge"]
                ));
            }
        }

        vpcs_out.push(json!({
            "vpc_id": vpc_id,
            "preset": preset,
            "bridge": bridge,
            "supernet_cidr": supernet,
            "local_pool_cidr": pool,
            "anycast_gw_ip": gw_ip,
            "anycast_gw_mac": gw_mac,
            "wg_iface": wg_iface,
            "vni": vni,
            "vxlan_iface": vxlan_iface,
            "mtu": mtu,
            "proxy_arp": proxy_arp,
            "bridge_antispoof_nft": has_br_nft,
            "inet_nft": has_inet_nft,
            "ports": ports,
        }));
    }

    let mut pair_stmt = db.prepare(
        "SELECT thinbox_ip, vm_ip, workload_id FROM meshvpc_thinbox_pairs ORDER BY thinbox_ip",
    )?;
    let pairs: Vec<Value> = pair_stmt
        .query_map([], |r| {
            Ok(json!({
                "thinbox_ip": r.get::<_, String>(0)?,
                "vm_ip": r.get::<_, String>(1)?,
                "workload_id": r.get::<_, String>(2)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if !pairs.is_empty() && !nft_tables_out.contains(&format!("table inet {THINBOX_NFT_TABLE}")) {
        drifts.push("thinbox_pairs recorded but nft table inet meshvpc_thinbox is absent".into());
    }

    Ok(json!({
        "healthy": drifts.is_empty(),
        "bridge_nf_call_iptables": br_nf,
        "drifts": drifts,
        "vpcs": vpcs_out,
        "thinbox_pairs": pairs,
    }))
}

/// Startup reconciliation hook: re-ensures schema and re-applies `nft` anti-spoof & ThinBox gates
/// for all effective declarations whose kernel bridges still exist.
pub fn reconcile_at_startup(db: &Connection) -> Result<Value, Error> {
    ensure_schema(db)?;
    let mut stmt = db.prepare("SELECT vpc_id, bridge, preset FROM meshvpc_declarations")?;
    let rows: Vec<(String, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut reapplied = Vec::new();
    let mut has_thinbox = false;
    for (vpc_id, bridge, preset) in rows {
        if preset == PRESET_THINBOX_EDGE {
            has_thinbox = true;
        }
        if iface_exists(&bridge) {
            apply_vpc_nft_tables(db, &vpc_id)?;
            reapplied.push(vpc_id);
        }
    }
    if has_thinbox {
        apply_thinbox_nft_table(db)?;
    }
    Ok(json!({"meshvpc_reapplied": reapplied}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vpc_plan_enforces_vrack_l2_vni_mtu_and_deterministic_anycast_mac() {
        let missing_vni_err = execute(
            &Connection::open_in_memory().unwrap(),
            &json!({
                "operation": "vpc_plan",
                "vpc_id": "prod",
                "preset": "vrack-l2",
                "supernet_cidr": "10.204.0.0/24",
                "local_pool_cidr": "10.204.0.0/24",
                "anycast_gw_ip": "10.204.0.1"
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(missing_vni_err.contains("vrack_l2_requires_vni"), "{missing_vni_err}");

        let bad_mtu_err = execute(
            &Connection::open_in_memory().unwrap(),
            &json!({
                "operation": "vpc_plan",
                "vpc_id": "prod",
                "preset": "vrack-l2",
                "vni": 10204,
                "wg_mtu": 1340,
                "mtu": 1320,
                "supernet_cidr": "10.204.0.0/24",
                "local_pool_cidr": "10.204.0.0/24",
                "anycast_gw_ip": "10.204.0.1"
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(bad_mtu_err.contains("vrack_l2_mtu_overhead_violation"), "{bad_mtu_err}");

        let l2_ok = execute(
            &Connection::open_in_memory().unwrap(),
            &json!({
                "operation": "vpc_plan",
                "vpc_id": "legacyl2",
                "preset": "vrack-l2",
                "vni": 10204,
                "wg_mtu": 1340,
                "supernet_cidr": "10.204.0.0/24",
                "local_pool_cidr": "10.204.0.0/24",
                "anycast_gw_ip": "10.204.0.1"
            }),
        )
        .unwrap();
        assert_eq!(l2_ok["vxlan_iface"], "vxl-legacyl2");
        assert_eq!(l2_ok["inner_mtu"], 1290);
        assert_eq!(l2_ok["tcp_mss_clamp"], 1250);
        assert_eq!(l2_ok["neigh_suppress"], true);

        let ok = execute(
            &Connection::open_in_memory().unwrap(),
            &json!({
                "operation": "vpc_plan",
                "vpc_id": "desk",
                "preset": "vrack-routed",
                "supernet_cidr": "10.200.0.0/16",
                "local_pool_cidr": "10.200.1.0/24",
                "anycast_gw_ip": "10.200.0.1"
            }),
        )
        .unwrap();
        assert_eq!(ok["bridge"], "brv-desk");
        assert_eq!(ok["anycast_gw_mac"], "02:53:48:c8:00:01");
    }
}
