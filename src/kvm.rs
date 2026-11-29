//! `podmeshd` Minimal KVM/QEMU Supervisor & OpenRaft Quorum HA Controller (`kvm_*` operations)
//!
//! Implements Lot 1.2 + Lot 2.1 + Lot 2.4 of the Huge-Tier Council roadmap:
//! - Launches `qemu-system-x86_64` over `meshfs-nbd` (`nbd+unix://...?socket=...`) with
//!   `cache=none,discard=unmap,werror=stop,rerror=stop` so NBD self-fencing immediately pauses
//!   the guest (`io-error`) rather than corrupting filesystems.
//! - Attaches precreated `MeshVPC` `tap` ports (`script=no,downscript=no`) with deterministic MACs.
//! - Exposes local Unix sockets (`0600`) for QMP (`qmp.sock`), headless serial console
//!   (`console.sock` for UC-2 microkernel/Framekernel testing), and rescue VNC (`vnc.sock`).
//! - Supports `windows-desktop` UEFI Secure Boot (`OVMF_CODE_4M.secboot.fd` + `OVMF_VARS_4M.ms.fd`
//!   with `q35,smm=on`), `swtpm` TPM 2.0, hidden `-vmx,-svm` + full Hyper-V enlightenments,
//!   secondary VirtIO driver ISO (`virtio_iso_path`), and pure-Rust FAT12/VFAT `Autounattend.xml`
//!   removable USB seed (`kvm_windows_unattend_seed`).
//! - Integrates autonomous HA reconciliation (`ha_reconcile_tick`) backed by 3-voter OpenRaft
//!   `NbdQuorumLease` in `meshfs`: monotonic self-fencing cleanup, periodic `push-epoch` delta +
//!   firmware replication, standby pre-staging, `/32` WireGuard route following, and zero-touch
//!   failover promotion (`kvm_failover_promote`).

use crate::meshvpc;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

type Error = Box<dyn std::error::Error>;

pub fn ensure_schema(db: &Connection) -> Result<(), Error> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS kvm_machines(
            vm_id TEXT PRIMARY KEY,
            vcpus INTEGER NOT NULL,
            memory_mb INTEGER NOT NULL,
            guest_os TEXT NOT NULL,
            nbd_volume TEXT NOT NULL,
            nbd_socket TEXT NOT NULL,
            vpc_id TEXT,
            tap_ifname TEXT,
            guest_ip TEXT,
            guest_mac TEXT,
            ovmf INTEGER NOT NULL,
            secure_boot INTEGER NOT NULL DEFAULT 0,
            swtpm INTEGER NOT NULL,
            kernel_path TEXT,
            initrd_path TEXT,
            kernel_cmdline TEXT,
            cdrom_path TEXT,
            virtio_iso_path TEXT,
            unattend_disk_path TEXT,
            created_at INTEGER NOT NULL,
            operation_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS kvm_ha_policies(
            vm_id TEXT PRIMARY KEY,
            enabled INTEGER NOT NULL,
            auto_promote INTEGER NOT NULL DEFAULT 1,
            priority_delay_ms INTEGER NOT NULL DEFAULT 0,
            node_id TEXT NOT NULL,
            cluster_url TEXT NOT NULL,
            cluster_token TEXT NOT NULL,
            meshfs_data_dir TEXT NOT NULL,
            meshfs_bin TEXT NOT NULL,
            lease_ttl_ms INTEGER NOT NULL,
            sync_interval_secs INTEGER NOT NULL,
            peer_urls_csv TEXT NOT NULL,
            node_wg_pubkeys_json TEXT NOT NULL DEFAULT '{}',
            thinbox_ip TEXT,
            last_synced_at INTEGER NOT NULL DEFAULT 0,
            last_fencing_epoch INTEGER NOT NULL DEFAULT 0,
            last_committed_seq INTEGER NOT NULL DEFAULT 0,
            last_action TEXT,
            updated_at INTEGER NOT NULL
        );",
    )?;
    for alter in [
        "ALTER TABLE kvm_machines ADD COLUMN secure_boot INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE kvm_machines ADD COLUMN virtio_iso_path TEXT",
        "ALTER TABLE kvm_machines ADD COLUMN unattend_disk_path TEXT",
    ] {
        let _ = db.execute(alter, []);
    }
    Ok(())
}

fn state_root() -> PathBuf {
    PathBuf::from(std::env::var("PODMESH_STATE_DIR").unwrap_or_else(|_| "/var/lib/podmesh".into()))
}

fn run_root() -> PathBuf {
    PathBuf::from(std::env::var("PODMESH_KVM_RUN_DIR").unwrap_or_else(|_| "/run/podmesh/kvm".into()))
}

fn vm_state_dir(vm_id: &str) -> PathBuf {
    state_root().join("kvm").join(vm_id)
}

fn vm_run_dir(vm_id: &str) -> PathBuf {
    run_root().join(vm_id)
}

fn req_str<'a>(req: &'a Value, key: &str) -> Result<&'a str, Error> {
    req.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or empty '{key}'").into())
}

fn sanitize_vm_id(s: &str) -> Result<String, Error> {
    if s.is_empty() || s.len() > 32 {
        return Err("vm_id must be 1..=32 characters".into());
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err("vm_id may only contain [a-z0-9_-]".into());
    }
    Ok(s.to_string())
}

fn locate_ovmf_pair(secure_boot: bool) -> Option<(String, String)> {
    if let (Ok(c), Ok(v)) = (
        std::env::var("PODMESH_OVMF_CODE"),
        std::env::var("PODMESH_OVMF_VARS"),
    ) {
        if Path::new(&c).exists() && Path::new(&v).exists() {
            return Some((c, v));
        }
    }
    let candidates: &[(&str, &str)] = if secure_boot {
        &[
            (
                "/usr/share/OVMF/OVMF_CODE_4M.secboot.fd",
                "/usr/share/OVMF/OVMF_VARS_4M.ms.fd",
            ),
            (
                "/usr/share/OVMF/OVMF_CODE.secboot.fd",
                "/usr/share/OVMF/OVMF_VARS.ms.fd",
            ),
        ]
    } else {
        &[
            (
                "/usr/share/OVMF/OVMF_CODE_4M.fd",
                "/usr/share/OVMF/OVMF_VARS_4M.fd",
            ),
            ("/usr/share/OVMF/OVMF_CODE.fd", "/usr/share/OVMF/OVMF_VARS.fd"),
        ]
    };
    for (code, vars) in candidates {
        if Path::new(code).exists() && Path::new(vars).exists() {
            return Some(((*code).to_string(), (*vars).to_string()));
        }
    }
    None
}

fn pid_alive(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    unsafe { libc::kill(pid, 0) == 0 }
}

fn read_pidfile(path: &Path) -> Option<i32> {
    fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|&p| pid_alive(p))
}

fn terminate_pidfile(path: &Path, sigkill_fallback: bool) {
    if let Some(pid) = read_pidfile(path) {
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        for _ in 0..15 {
            if !pid_alive(pid) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        if sigkill_fallback && pid_alive(pid) {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
    let _ = fs::remove_file(path);
}

/// Sends a single QMP command after negotiating `qmp_capabilities` on `qmp_sock`.
pub fn qmp_execute(qmp_sock: &Path, command: &str) -> Result<Value, Error> {
    let stream = UnixStream::connect(qmp_sock)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;

    // 1. Read QMP greeting line
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if !line.contains("QMP") {
        return Err(format!("unexpected QMP greeting: {}", line.trim()).into());
    }

    // 2. Negotiate capabilities
    writer.write_all(b"{\"execute\":\"qmp_capabilities\"}\r\n")?;
    writer.flush()?;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err("EOF waiting for qmp_capabilities ack".into());
        }
        let v: Value = serde_json::from_str(&line)?;
        if v.get("return").is_some() {
            break;
        }
    }

    // 3. Send requested command
    let req = json!({ "execute": command });
    writer.write_all(format!("{req}\r\n").as_bytes())?;
    writer.flush()?;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            if command == "quit" {
                return Ok(json!({"quit": true}));
            }
            return Err(format!("EOF waiting for QMP '{command}' reply").into());
        }
        let v: Value = serde_json::from_str(&line)?;
        if let Some(err) = v.get("error") {
            return Err(format!("QMP error on '{command}': {err}").into());
        }
        if let Some(ret) = v.get("return") {
            return Ok(ret.clone());
        }
    }
}

pub fn execute(db: &Connection, req: &Value) -> Result<Value, Error> {
    ensure_schema(db)?;
    let op = req_str(req, "operation")?;
    match op {
        "kvm_create" => kvm_create(db, req),
        "kvm_start" => kvm_start(db, req),
        "kvm_status" => kvm_status(db, req),
        "kvm_pause" => kvm_pause(db, req),
        "kvm_resume" => kvm_resume(db, req),
        "kvm_stop" => kvm_stop(db, req),
        "kvm_delete" => kvm_delete(db, req),
        "kvm_firmware_export" => kvm_firmware_export(db, req),
        "kvm_firmware_import" => kvm_firmware_import(db, req),
        "kvm_windows_unattend_seed" => kvm_windows_unattend_seed(db, req),
        "kvm_ha_policy_set" => kvm_ha_policy_set(db, req),
        "kvm_ha_status" => kvm_ha_status(db, req),
        "kvm_failover_promote" => kvm_failover_promote(db, req),
        _ => Err(format!("unsupported KVM operation '{op}'").into()),
    }
}

fn kvm_create(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let vcpus = req.get("vcpus").and_then(Value::as_u64).unwrap_or(2).clamp(1, 64) as i64;
    let memory_mb = req
        .get("memory_mb")
        .and_then(Value::as_u64)
        .unwrap_or(1024)
        .clamp(128, 262_144) as i64;
    let guest_os = req
        .get("guest_os")
        .and_then(Value::as_str)
        .unwrap_or("linux");
    if !matches!(guest_os, "linux" | "windows-desktop" | "framekernel") {
        return Err(
            format!("guest_os must be 'linux', 'windows-desktop', or 'framekernel' (got '{guest_os}')")
                .into(),
        );
    }
    let nbd_volume = req_str(req, "nbd_volume")?;
    let nbd_socket = req_str(req, "nbd_socket")?;
    let vpc_id = req.get("vpc_id").and_then(Value::as_str);
    let guest_ip = req.get("guest_ip").and_then(Value::as_str);
    let tap_ifname = match (vpc_id, req.get("tap_ifname").and_then(Value::as_str)) {
        (Some(_), Some(t)) => Some(t.to_string()),
        (Some(_), None) => {
            let suffix: String = vm_id.chars().take(10).collect();
            Some(format!("tap-{suffix}"))
        }
        (None, _) => None,
    };
    let guest_mac = match (guest_ip, req.get("guest_mac").and_then(Value::as_str)) {
        (_, Some(m)) => Some(m.to_ascii_lowercase()),
        (Some(ip_s), None) => {
            let ip: std::net::Ipv4Addr = ip_s.parse()?;
            Some(meshvpc::derive_guest_mac(ip))
        }
        (None, None) => None,
    };

    let ovmf = req.get("ovmf").and_then(Value::as_bool).unwrap_or(false);
    let secure_boot = req
        .get("secure_boot")
        .and_then(Value::as_bool)
        .unwrap_or(guest_os == "windows-desktop" && ovmf);
    if secure_boot && !ovmf {
        return Err("secure_boot requires ovmf=true".into());
    }
    let swtpm = req.get("swtpm").and_then(Value::as_bool).unwrap_or(false);
    let kernel_path = req.get("kernel_path").and_then(Value::as_str);
    let initrd_path = req.get("initrd_path").and_then(Value::as_str);
    let kernel_cmdline = req.get("kernel_cmdline").and_then(Value::as_str);
    let cdrom_path = req.get("cdrom_path").and_then(Value::as_str);
    let virtio_iso_path = req.get("virtio_iso_path").and_then(Value::as_str);
    let unattend_disk_path = req.get("unattend_disk_path").and_then(Value::as_str);
    let reset_ovmf_vars = req
        .get("reset_ovmf_vars")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let op_id = req
        .get("operation_id")
        .and_then(Value::as_str)
        .unwrap_or("kvm-create");

    let sdir = vm_state_dir(&vm_id);
    fs::create_dir_all(sdir.join("swtpm"))?;
    fs::set_permissions(&sdir, fs::Permissions::from_mode(0o700))?;

    if ovmf {
        let (_, vars_src) = locate_ovmf_pair(secure_boot).ok_or_else(|| {
            if secure_boot {
                "Secure Boot OVMF requested but /usr/share/OVMF/OVMF_CODE_4M.secboot.fd + OVMF_VARS_4M.ms.fd not found"
            } else {
                "OVMF requested but /usr/share/OVMF/*VARS*.fd not found"
            }
        })?;
        let vars_dst = sdir.join("OVMF_VARS.fd");
        if reset_ovmf_vars || !vars_dst.exists() {
            fs::copy(&vars_src, &vars_dst)?;
        }
    }

    db.execute(
        "INSERT INTO kvm_machines(
            vm_id, vcpus, memory_mb, guest_os, nbd_volume, nbd_socket, vpc_id, tap_ifname,
            guest_ip, guest_mac, ovmf, secure_boot, swtpm, kernel_path, initrd_path, kernel_cmdline,
            cdrom_path, virtio_iso_path, unattend_disk_path, created_at, operation_id
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
        ON CONFLICT(vm_id) DO UPDATE SET
            vcpus=excluded.vcpus, memory_mb=excluded.memory_mb, guest_os=excluded.guest_os,
            nbd_volume=excluded.nbd_volume, nbd_socket=excluded.nbd_socket, vpc_id=excluded.vpc_id,
            tap_ifname=excluded.tap_ifname, guest_ip=excluded.guest_ip, guest_mac=excluded.guest_mac,
            ovmf=excluded.ovmf, secure_boot=excluded.secure_boot, swtpm=excluded.swtpm,
            kernel_path=excluded.kernel_path, initrd_path=excluded.initrd_path,
            kernel_cmdline=excluded.kernel_cmdline, cdrom_path=excluded.cdrom_path,
            virtio_iso_path=COALESCE(excluded.virtio_iso_path, kvm_machines.virtio_iso_path),
            unattend_disk_path=COALESCE(excluded.unattend_disk_path, kvm_machines.unattend_disk_path),
            operation_id=excluded.operation_id",
        params![
            vm_id,
            vcpus,
            memory_mb,
            guest_os,
            nbd_volume,
            nbd_socket,
            vpc_id,
            tap_ifname,
            guest_ip,
            guest_mac,
            i64::from(ovmf),
            i64::from(secure_boot),
            i64::from(swtpm),
            kernel_path,
            initrd_path,
            kernel_cmdline,
            cdrom_path,
            virtio_iso_path,
            unattend_disk_path,
            crate::now() as i64,
            op_id,
        ],
    )?;

    Ok(json!({
        "vm_id": vm_id,
        "vcpus": vcpus,
        "memory_mb": memory_mb,
        "guest_os": guest_os,
        "nbd_volume": nbd_volume,
        "nbd_socket": nbd_socket,
        "vpc_id": vpc_id,
        "tap_ifname": tap_ifname,
        "guest_ip": guest_ip,
        "guest_mac": guest_mac,
        "ovmf": ovmf,
        "secure_boot": secure_boot,
        "swtpm": swtpm,
        "virtio_iso_path": virtio_iso_path,
        "unattend_disk_path": unattend_disk_path,
        "state_dir": sdir.to_string_lossy(),
    }))
}

#[derive(Debug)]
struct VmSpec {
    vm_id: String,
    vcpus: i64,
    memory_mb: i64,
    guest_os: String,
    nbd_volume: String,
    nbd_socket: String,
    vpc_id: Option<String>,
    tap_ifname: Option<String>,
    guest_ip: Option<String>,
    guest_mac: Option<String>,
    ovmf: bool,
    secure_boot: bool,
    swtpm: bool,
    kernel_path: Option<String>,
    initrd_path: Option<String>,
    kernel_cmdline: Option<String>,
    cdrom_path: Option<String>,
    virtio_iso_path: Option<String>,
    unattend_disk_path: Option<String>,
}

fn load_spec(db: &Connection, vm_id: &str) -> Result<VmSpec, Error> {
    db.query_row(
        "SELECT vm_id, vcpus, memory_mb, guest_os, nbd_volume, nbd_socket, vpc_id, tap_ifname,
                guest_ip, guest_mac, ovmf, secure_boot, swtpm, kernel_path, initrd_path,
                kernel_cmdline, cdrom_path, virtio_iso_path, unattend_disk_path
         FROM kvm_machines WHERE vm_id=?1",
        [vm_id],
        |r| {
            Ok(VmSpec {
                vm_id: r.get(0)?,
                vcpus: r.get(1)?,
                memory_mb: r.get(2)?,
                guest_os: r.get(3)?,
                nbd_volume: r.get(4)?,
                nbd_socket: r.get(5)?,
                vpc_id: r.get(6)?,
                tap_ifname: r.get(7)?,
                guest_ip: r.get(8)?,
                guest_mac: r.get(9)?,
                ovmf: r.get::<_, i64>(10)? != 0,
                secure_boot: r.get::<_, i64>(11)? != 0,
                swtpm: r.get::<_, i64>(12)? != 0,
                kernel_path: r.get(13)?,
                initrd_path: r.get(14)?,
                kernel_cmdline: r.get(15)?,
                cdrom_path: r.get(16)?,
                virtio_iso_path: r.get(17)?,
                unattend_disk_path: r.get(18)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| format!("unknown vm_id '{vm_id}'").into())
}

fn build_qemu_args(
    spec: &VmSpec,
    kvm_available: bool,
    sdir: &Path,
    rdir: &Path,
) -> Result<Vec<String>, Error> {
    let pidfile = rdir.join("qemu.pid");
    let qmp_sock = rdir.join("qmp.sock");
    let console_sock = rdir.join("console.sock");
    let vnc_sock = rdir.join("vnc.sock");
    let swtpm_sock = rdir.join("swtpm.sock");

    let mut args: Vec<String> = Vec::new();
    args.extend(["-name".into(), spec.vm_id.clone()]);
    if kvm_available {
        let machine = if spec.secure_boot {
            "q35,smm=on,accel=kvm"
        } else {
            "q35,accel=kvm"
        };
        args.extend(["-machine".into(), machine.into()]);
        if spec.secure_boot {
            args.extend([
                "-global".into(),
                "driver=cfi.pflash01,property=secure,value=on".into(),
            ]);
        }
        let cpu_arg = if spec.guest_os == "windows-desktop" {
            // Council Finding #8 + Lot 2.4: hide nested VMX/SVM and expose full Hyper-V enlightenments!
            "host,-vmx,-svm,hv_relaxed,hv_spinlocks=0x1fff,hv_vapic,hv_time,hv_vpindex,hv_runtime,hv_synic,hv_stimer,hv_reset".to_string()
        } else {
            "host".to_string()
        };
        args.extend(["-cpu".into(), cpu_arg]);
    } else {
        let machine = if spec.secure_boot {
            "q35,smm=on,accel=tcg"
        } else {
            "q35,accel=tcg"
        };
        args.extend(["-machine".into(), machine.into()]);
        if spec.secure_boot {
            args.extend([
                "-global".into(),
                "driver=cfi.pflash01,property=secure,value=on".into(),
            ]);
        }
        args.extend(["-cpu".into(), "max".into()]);
    }

    args.extend(["-smp".into(), spec.vcpus.to_string()]);
    args.extend(["-m".into(), spec.memory_mb.to_string()]);
    args.extend(["-nodefaults".into()]);

    if spec.ovmf {
        let (code_path, _) = locate_ovmf_pair(spec.secure_boot).ok_or("OVMF firmware missing")?;
        let vars_path = sdir.join("OVMF_VARS.fd");
        args.extend([
            "-drive".into(),
            format!("if=pflash,format=raw,readonly=on,file={code_path}"),
            "-drive".into(),
            format!("if=pflash,format=raw,file={}", vars_path.display()),
        ]);
    }

    if spec.swtpm {
        args.extend([
            "-chardev".into(),
            format!("socket,id=chrtpm,path={}", swtpm_sock.display()),
            "-tpmdev".into(),
            "emulator,id=tpm0,chardev=chrtpm".into(),
            "-device".into(),
            "tpm-tis,tpmdev=tpm0".into(),
        ]);
    }

    // Primary block drive over meshfs-nbd Unix socket with werror=stop,rerror=stop (Council §3.1)
    args.extend([
        "-drive".into(),
        format!(
            "file=nbd+unix:///{}?socket={},format=raw,if=none,id=drive0,cache=none,aio=threads,discard=unmap,werror=stop,rerror=stop",
            spec.nbd_volume, spec.nbd_socket
        ),
        "-device".into(),
        "virtio-blk-pci,drive=drive0,bootindex=1".into(),
    ]);

    if let Some(ref iso) = spec.cdrom_path {
        args.extend([
            "-drive".into(),
            format!("file={iso},media=cdrom,readonly=on,if=none,id=cd0"),
            "-device".into(),
            "ide-cd,bus=ide.0,drive=cd0,bootindex=2".into(),
        ]);
    }
    if let Some(ref viso) = spec.virtio_iso_path {
        args.extend([
            "-drive".into(),
            format!("file={viso},media=cdrom,readonly=on,if=none,id=cd1"),
            "-device".into(),
            "ide-cd,bus=ide.1,drive=cd1,bootindex=3".into(),
        ]);
    }
    if let Some(ref uimg) = spec.unattend_disk_path {
        if uimg.to_ascii_lowercase().ends_with(".iso") {
            args.extend([
                "-drive".into(),
                format!("file={uimg},media=cdrom,readonly=on,if=none,id=unattend0"),
                "-device".into(),
                "ide-cd,bus=ide.2,drive=unattend0".into(),
            ]);
        } else {
            args.extend([
                "-device".into(),
                "qemu-xhci,id=xhci0".into(),
                "-drive".into(),
                format!("file={uimg},format=raw,readonly=on,if=none,id=unattend0"),
                "-device".into(),
                "usb-storage,bus=xhci0.0,drive=unattend0,removable=on".into(),
            ]);
        }
    }

    // Direct kernel boot for UC-2 Framekernel / microkernel harness or instant cloud-kernel testing
    if let Some(ref kpath) = spec.kernel_path {
        args.extend(["-kernel".into(), kpath.clone()]);
        if let Some(ref ipath) = spec.initrd_path {
            args.extend(["-initrd".into(), ipath.clone()]);
        }
        if let Some(ref cmdline) = spec.kernel_cmdline {
            args.extend(["-append".into(), cmdline.clone()]);
        }
    }

    // Precreated MeshVPC tap attachment (zero QEMU shell scripts)
    if let Some(ref tap) = spec.tap_ifname {
        let mac = spec
            .guest_mac
            .clone()
            .unwrap_or_else(|| "02:50:4d:00:00:02".into());
        args.extend([
            "-netdev".into(),
            format!("tap,id=net0,ifname={tap},script=no,downscript=no"),
            "-device".into(),
            format!("virtio-net-pci,netdev=net0,mac={mac}"),
        ]);
    }

    // Serial / headless console Unix socket + rescue VNC Unix socket + QMP Unix socket
    args.extend([
        "-chardev".into(),
        format!(
            "socket,id=charserial0,path={},server=on,wait=off,logfile={}",
            console_sock.display(),
            rdir.join("serial.log").display()
        ),
        "-device".into(),
        "isa-serial,chardev=charserial0,id=serial0".into(),
        "-device".into(),
        "virtio-vga".into(),
        "-vnc".into(),
        format!("unix:{}", vnc_sock.display()),
        "-qmp".into(),
        format!("unix:{},server=on,wait=off", qmp_sock.display()),
        "-pidfile".into(),
        pidfile.to_string_lossy().to_string(),
        "-daemonize".into(),
    ]);

    Ok(args)
}

fn kvm_start(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let spec = load_spec(db, &vm_id)?;
    let rdir = vm_run_dir(&vm_id);
    let sdir = vm_state_dir(&vm_id);
    fs::create_dir_all(&rdir)?;
    fs::set_permissions(&rdir, fs::Permissions::from_mode(0o700))?;

    let pidfile = rdir.join("qemu.pid");
    let qmp_sock = rdir.join("qmp.sock");
    let console_sock = rdir.join("console.sock");
    let vnc_sock = rdir.join("vnc.sock");
    let swtpm_sock = rdir.join("swtpm.sock");

    if let Some(existing_pid) = read_pidfile(&pidfile) {
        if let Ok(st) = qmp_execute(&qmp_sock, "query-status") {
            return Ok(json!({
                "vm_id": vm_id,
                "already_running": true,
                "pid": existing_pid,
                "qmp_status": st,
            }));
        }
    }

    if !Path::new(&spec.nbd_socket).exists() {
        return Err(format!(
            "refusing kvm_start: meshfs-nbd socket '{}' does not exist",
            spec.nbd_socket
        )
        .into());
    }

    // 1. Attach precreated MeshVPC tap port with MAC/IP/ARP anti-spoofing if VPC-bound
    if let (Some(ref vid), Some(ref tap), Some(ref ip)) =
        (&spec.vpc_id, &spec.tap_ifname, &spec.guest_ip)
    {
        let mut attach_req = json!({
            "operation": "vpc_port_attach",
            "vpc_id": vid,
            "port_ifname": tap,
            "workload_id": vm_id,
            "guest_ip": ip,
        });
        if let Some(ref mac) = spec.guest_mac {
            attach_req["guest_mac"] = json!(mac);
        }
        meshvpc::execute(db, &attach_req)?;
    }

    // Clean stale sockets & stale swtpm daemon before relaunch
    terminate_pidfile(&rdir.join("swtpm.pid"), true);
    for s in [&qmp_sock, &console_sock, &vnc_sock, &swtpm_sock] {
        if s.exists() {
            let _ = fs::remove_file(s);
        }
    }

    // 2. Start swtpm if TPM 2.0 enabled
    if spec.swtpm {
        let tpm_dir = sdir.join("swtpm");
        fs::create_dir_all(&tpm_dir)?;
        let out = Command::new("swtpm")
            .args([
                "socket",
                "--tpm2",
                "--tpmstate",
                &format!("dir={}", tpm_dir.display()),
                "--ctrl",
                &format!("type=unixio,path={}", swtpm_sock.display()),
                "--pid",
                &format!("file={}", rdir.join("swtpm.pid").display()),
                "--daemon",
            ])
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "swtpm failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )
            .into());
        }
    }

    // 3. Build deterministic QEMU command line
    let kvm_available = Path::new("/dev/kvm").exists();
    let args = build_qemu_args(&spec, kvm_available, &sdir, &rdir)?;

    let out = Command::new("qemu-system-x86_64").args(&args).output()?;
    if !out.status.success() {
        return Err(format!(
            "qemu-system-x86_64 failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }

    for s in [&qmp_sock, &console_sock, &vnc_sock] {
        if s.exists() {
            let _ = fs::set_permissions(s, fs::Permissions::from_mode(0o600));
        }
    }

    // Poll QMP readiness
    let mut qmp_state = Value::Null;
    for _ in 0..30 {
        if let Ok(st) = qmp_execute(&qmp_sock, "query-status") {
            qmp_state = st;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let pid = read_pidfile(&pidfile).ok_or("QEMU daemonized but PID is not alive")?;

    Ok(json!({
        "vm_id": vm_id,
        "pid": pid,
        "accel": if kvm_available { "kvm" } else { "tcg" },
        "secure_boot": spec.secure_boot,
        "swtpm": spec.swtpm,
        "qmp_status": qmp_state,
        "qmp_sock": qmp_sock.to_string_lossy(),
        "console_sock": console_sock.to_string_lossy(),
        "serial_log": rdir.join("serial.log").to_string_lossy(),
        "vnc_sock": vnc_sock.to_string_lossy(),
    }))
}

fn kvm_status(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let spec = load_spec(db, &vm_id)?;
    let rdir = vm_run_dir(&vm_id);
    let pid = read_pidfile(&rdir.join("qemu.pid"));
    let nbd_pid = read_pidfile(&rdir.join("nbd.pid"));
    let qmp_sock = rdir.join("qmp.sock");
    let qmp_status = if pid.is_some() && qmp_sock.exists() {
        qmp_execute(&qmp_sock, "query-status").ok()
    } else {
        None
    };
    let status_str = qmp_status
        .as_ref()
        .and_then(|v| v.get("status"))
        .and_then(Value::as_str)
        .unwrap_or(if pid.is_some() { "unknown" } else { "stopped" });

    Ok(json!({
        "vm_id": spec.vm_id,
        "alive": pid.is_some(),
        "pid": pid,
        "nbd_pid": nbd_pid,
        "status": status_str,
        "qmp": qmp_status,
        "guest_os": spec.guest_os,
        "ovmf": spec.ovmf,
        "secure_boot": spec.secure_boot,
        "swtpm": spec.swtpm,
        "nbd_volume": spec.nbd_volume,
        "nbd_socket": spec.nbd_socket,
        "vpc_id": spec.vpc_id,
        "tap_ifname": spec.tap_ifname,
        "guest_ip": spec.guest_ip,
        "guest_mac": spec.guest_mac,
        "unattend_disk_path": spec.unattend_disk_path,
        "serial_log": rdir.join("serial.log").to_string_lossy(),
    }))
}

fn kvm_pause(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let _ = load_spec(db, &vm_id)?;
    let qmp_sock = vm_run_dir(&vm_id).join("qmp.sock");
    qmp_execute(&qmp_sock, "stop")?;
    let st = qmp_execute(&qmp_sock, "query-status")?;
    Ok(json!({"vm_id": vm_id, "qmp": st}))
}

fn kvm_resume(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let _ = load_spec(db, &vm_id)?;
    let qmp_sock = vm_run_dir(&vm_id).join("qmp.sock");
    qmp_execute(&qmp_sock, "cont")?;
    let st = qmp_execute(&qmp_sock, "query-status")?;
    Ok(json!({"vm_id": vm_id, "qmp": st}))
}

fn kvm_stop(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let spec = load_spec(db, &vm_id)?;
    let force = req.get("force").and_then(Value::as_bool).unwrap_or(false);
    let stop_nbd = req.get("stop_nbd").and_then(Value::as_bool).unwrap_or(true);
    let timeout_secs = req
        .get("timeout_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(10)
        .clamp(1, 120);
    let rdir = vm_run_dir(&vm_id);
    let pidfile = rdir.join("qemu.pid");
    let qmp_sock = rdir.join("qmp.sock");

    let pid_opt = read_pidfile(&pidfile);
    if let Some(pid) = pid_opt {
        if force {
            let _ = qmp_execute(&qmp_sock, "quit");
        } else {
            let _ = qmp_execute(&qmp_sock, "system_powerdown");
        }

        for _ in 0..(timeout_secs * 10) {
            if !pid_alive(pid) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }

        if pid_alive(pid) && force {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    terminate_pidfile(&rdir.join("swtpm.pid"), true);
    if stop_nbd && rdir.join("nbd.pid").exists() {
        terminate_pidfile(&rdir.join("nbd.pid"), true);
        let _ = fs::remove_file(&spec.nbd_socket);
    }

    let still_alive = pid_opt.is_some_and(pid_alive);
    Ok(json!({
        "vm_id": vm_id,
        "already_stopped": pid_opt.is_none(),
        "stopped": !still_alive,
        "pid": pid_opt,
    }))
}

fn kvm_delete(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let spec = load_spec(db, &vm_id)?;
    let rdir = vm_run_dir(&vm_id);
    if let Some(pid) = read_pidfile(&rdir.join("qemu.pid")) {
        return Err(format!("refusing kvm_delete: VM '{vm_id}' is still running (pid {pid})").into());
    }
    terminate_pidfile(&rdir.join("nbd.pid"), true);
    terminate_pidfile(&rdir.join("swtpm.pid"), true);
    if let Some(ref tap) = spec.tap_ifname {
        let _ = meshvpc::execute(
            db,
            &json!({
                "operation": "vpc_port_detach",
                "port_ifname": tap,
            }),
        );
    }
    db.execute("DELETE FROM kvm_ha_policies WHERE vm_id=?1", [&vm_id])?;
    db.execute("DELETE FROM kvm_machines WHERE vm_id=?1", [&vm_id])?;
    let _ = fs::remove_dir_all(&rdir);
    Ok(json!({"vm_id": vm_id, "deleted": true}))
}

/// Bundles writable `OVMF_VARS.fd` + `swtpm` files into a deterministic JSON+hex state file
/// protected by BLAKE3 so UEFI boot entries and TPM 2.0 NVRAM move atomically with NBD epochs!
fn kvm_firmware_export(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let out_path = PathBuf::from(req_str(req, "bundle_out")?);
    let _ = load_spec(db, &vm_id)?;
    let sdir = vm_state_dir(&vm_id);

    let mut files_map = serde_json::Map::new();
    let vars_path = sdir.join("OVMF_VARS.fd");
    if vars_path.exists() {
        let b = fs::read(&vars_path)?;
        files_map.insert("OVMF_VARS.fd".into(), json!(hex_encode(&b)));
    }
    let tpm_dir = sdir.join("swtpm");
    if tpm_dir.exists() {
        for entry in fs::read_dir(&tpm_dir)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                let name = format!("swtpm/{}", entry.file_name().to_string_lossy());
                let b = fs::read(entry.path())?;
                files_map.insert(name, json!(hex_encode(&b)));
            }
        }
    }

    let payload_bytes = serde_json::to_vec(&files_map)?;
    let digest = blake3::hash(&payload_bytes).to_hex().to_string();
    let doc = json!({
        "vm_id": vm_id,
        "blake3": digest,
        "files": files_map,
    });
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&out_path, serde_json::to_vec_pretty(&doc)?)?;
    Ok(json!({
        "vm_id": vm_id,
        "bundle_out": out_path.to_string_lossy(),
        "blake3": digest,
        "file_count": doc["files"].as_object().map(|m| m.len()).unwrap_or(0),
    }))
}

fn kvm_firmware_import(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let in_path = PathBuf::from(req_str(req, "bundle_in")?);
    let _ = load_spec(db, &vm_id)?;
    let doc: Value = serde_json::from_slice(&fs::read(&in_path)?)?;
    let expected = doc
        .get("blake3")
        .and_then(Value::as_str)
        .ok_or("missing blake3 in firmware bundle")?;
    let files_val = doc
        .get("files")
        .ok_or("missing files object in firmware bundle")?;
    let actual = blake3::hash(&serde_json::to_vec(files_val)?)
        .to_hex()
        .to_string();
    if actual != expected {
        return Err("firmware bundle BLAKE3 digest mismatch".into());
    }

    let sdir = vm_state_dir(&vm_id);
    fs::create_dir_all(sdir.join("swtpm"))?;
    let files_obj = files_val.as_object().ok_or("invalid files map")?;
    for (rel, hex_v) in files_obj {
        if rel.contains("..") || rel.starts_with('/') {
            return Err("invalid relative path in firmware bundle".into());
        }
        let raw = hex_decode(hex_v.as_str().ok_or("invalid hex string")?)?;
        let dst = sdir.join(rel);
        if let Some(p) = dst.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&dst, &raw)?;
    }

    Ok(json!({
        "vm_id": vm_id,
        "imported_files": files_obj.len(),
        "blake3": actual,
    }))
}

// -----------------------------------------------------------------------------
// Lot 2.4 — Pure-Rust Windows 11 24H2 `Autounattend.xml` + FAT12/VFAT Seed
// -----------------------------------------------------------------------------

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsSeedMode {
    Install,
    GoldenBake,
    Clone,
}

impl WindowsSeedMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, Error> {
        match raw.unwrap_or("install").trim().to_ascii_lowercase().as_str() {
            "install" | "" => Ok(Self::Install),
            "golden_bake" | "golden-bake" | "bake" => Ok(Self::GoldenBake),
            "clone" | "sysprep_clone" | "customize" => Ok(Self::Clone),
            other => Err(format!(
                "unsupported Windows seed mode '{other}' (expected 'install', 'golden_bake', or 'clone')"
            )
            .into()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::GoldenBake => "golden_bake",
            Self::Clone => "clone",
        }
    }
}

#[derive(Debug, Clone)]
pub struct WindowsUnattendOptions {
    pub mode: WindowsSeedMode,
    pub computer_name: String,
    pub admin_user: String,
    pub admin_password: String,
    pub ip_cidr: Option<String>,
    pub gateway_ip: Option<String>,
    pub dns_ip: Option<String>,
    pub locale: String,
    pub time_zone: Option<String>,
    pub image_index: u32,
    pub product_key: Option<String>,
    pub auto_sysprep: bool,
    pub custom_commands: Vec<String>,
}

/// Sanitizes an arbitrary identifier into a Windows Setup compliant NetBIOS `<ComputerName>`
/// (<= 15 chars, `A-Z0-9-`, not purely numeric, and distinct from `admin_user`).
pub fn sanitize_windows_computer_name(raw: &str, admin_user: &str) -> String {
    let mut cleaned = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            cleaned.push(ch.to_ascii_uppercase());
        } else if (ch == '-' || ch == '_' || ch == '.')
            && !cleaned.is_empty()
            && !cleaned.ends_with('-')
        {
            cleaned.push('-');
        }
    }
    while cleaned.ends_with('-') {
        cleaned.pop();
    }
    if cleaned.is_empty() || cleaned.chars().all(|c| c.is_ascii_digit()) {
        cleaned = format!("SHAPER-{}", if cleaned.is_empty() { "WIN11" } else { &cleaned });
    }
    if cleaned.len() > 15 {
        cleaned.truncate(15);
        while cleaned.ends_with('-') {
            cleaned.pop();
        }
    }
    if cleaned.eq_ignore_ascii_case(admin_user) {
        if cleaned.len() > 12 {
            cleaned.truncate(12);
            while cleaned.ends_with('-') {
                cleaned.pop();
            }
        }
        cleaned.push_str("-PC");
    }
    cleaned
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `powershell.exe -EncodedCommand`.
pub fn encode_powershell_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8) | (bytes[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = (bytes[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((bytes[i] as u32) << 16) | ((bytes[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push('=');
    }
    out
}

fn default_windows_time_zone(locale: &str) -> &'static str {
    if locale.to_ascii_lowercase().starts_with("fr") {
        "Romance Standard Time"
    } else {
        "UTC"
    }
}

fn render_winpe_driver_paths() -> String {
    let drives = ['D', 'E', 'F', 'G', 'H'];
    let subdirs = [
        "viostor\\w11\\amd64",
        "vioscsi\\w11\\amd64",
        "NetKVM\\w11\\amd64",
        "vioserial\\w11\\amd64",
        "Balloon\\w11\\amd64",
        "viogpudo\\w11\\amd64",
    ];
    let mut xml = String::new();
    let mut idx = 1u32;
    for drv in drives {
        for sub in subdirs {
            xml.push_str(&format!(
                "        <PathAndCredentials wcm:action=\"add\" wcm:keyValue=\"{idx}\"><Path>{drv}:\\{sub}</Path></PathAndCredentials>\n"
            ));
            idx += 1;
        }
    }
    xml
}

const SHAPER_RUN_DISPATCH_CMD: &str = "powershell.exe -NoProfile -ExecutionPolicy Bypass -Command \"foreach($d in 'A','D','E','F','G','H','I'){if(Test-Path ($d+':\\shaper-run.ps1')){& ($d+':\\shaper-run.ps1');break}}\"";

pub fn render_windows_seed_payloads(opts: &WindowsUnattendOptions) -> (String, String) {
    let safe_cname = sanitize_windows_computer_name(&opts.computer_name, &opts.admin_user);
    let cname = xml_escape(&safe_cname);
    let user = xml_escape(&opts.admin_user);
    let pass = xml_escape(&opts.admin_password);
    let loc = xml_escape(&opts.locale);
    let tz = xml_escape(
        opts.time_zone
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_windows_time_zone(&opts.locale)),
    );
    let admin_group = if opts.locale.to_ascii_lowercase().starts_with("fr") {
        "Administrateurs"
    } else {
        "Administrators"
    };
    let image_index = opts.image_index.max(1);
    let pkey_specialize = match opts.product_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => format!("      <ProductKey>{}</ProductKey>\n", xml_escape(k)),
        None => String::new(),
    };
    let dispatch_xml = xml_escape(SHAPER_RUN_DISPATCH_CMD);

    let winpe_block = if opts.mode == WindowsSeedMode::Clone {
        String::new()
    } else {
        let drv_paths = render_winpe_driver_paths();
        format!(
            r#"  <settings pass="windowsPE">
    <component name="Microsoft-Windows-International-Core-WinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <SetupUILanguage><UILanguage>{loc}</UILanguage></SetupUILanguage>
      <InputLocale>{loc}</InputLocale>
      <SystemLocale>{loc}</SystemLocale>
      <UILanguage>{loc}</UILanguage>
      <UserLocale>{loc}</UserLocale>
    </component>
    <component name="Microsoft-Windows-PnpCustomizationsWinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
      <DriverPaths>
{drv_paths}      </DriverPaths>
    </component>
    <component name="Microsoft-Windows-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add">
          <Order>1</Order>
          <Path>reg.exe add HKLM\SYSTEM\Setup\LabConfig /v BypassStorageCheck /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
        <RunSynchronousCommand wcm:action="add">
          <Order>2</Order>
          <Path>reg.exe add HKLM\SYSTEM\Setup\LabConfig /v BypassRAMCheck /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
      </RunSynchronous>
      <DiskConfiguration>
        <Disk wcm:action="add">
          <DiskID>0</DiskID>
          <WillWipeDisk>true</WillWipeDisk>
          <CreatePartitions>
            <CreatePartition wcm:action="add"><Order>1</Order><Type>EFI</Type><Size>260</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>
          </CreatePartitions>
          <ModifyPartitions>
            <ModifyPartition wcm:action="add"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format><Label>System</Label></ModifyPartition>
            <ModifyPartition wcm:action="add"><Order>2</Order><PartitionID>2</PartitionID></ModifyPartition>
            <ModifyPartition wcm:action="add"><Order>3</Order><PartitionID>3</PartitionID><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter></ModifyPartition>
          </ModifyPartitions>
        </Disk>
      </DiskConfiguration>
      <ImageInstall>
        <OSImage>
          <InstallFrom>
            <MetaData wcm:action="add">
              <Key>/IMAGE/INDEX</Key>
              <Value>{image_index}</Value>
            </MetaData>
          </InstallFrom>
          <InstallTo><DiskID>0</DiskID><PartitionID>3</PartitionID></InstallTo>
        </OSImage>
      </ImageInstall>
      <UserData>
        <AcceptEula>true</AcceptEula>
        <ProductKey><WillShowUI>Never</WillShowUI></ProductKey>
      </UserData>
    </component>
  </settings>
"#
        )
    };

    if opts.mode == WindowsSeedMode::GoldenBake {
        let mut bake_ps1 = String::from("\u{feff}");
        bake_ps1.push_str(
            r#"$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force -Path 'C:\Shaper\custom.d','C:\Shaper\logs' | Out-Null
Start-Transcript -Path 'C:\Shaper\logs\bake.log' -Append | Out-Null
powercfg.exe /hibernate off
reg.exe ADD "HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Power" /v HiberbootEnabled /t REG_DWORD /d 0 /f
reg.exe ADD "HKLM\SYSTEM\CurrentControlSet\Control\BitLocker" /v PreventDeviceEncryption /t REG_DWORD /d 1 /f
reg.exe ADD "HKLM\SYSTEM\CurrentControlSet\Control\Terminal Server" /v fDenyTSConnections /t REG_DWORD /d 0 /f
netsh.exe advfirewall firewall set rule group="@FirewallAPI.dll,-28752" new enable=Yes

$vio = (Get-PSDrive -PSProvider FileSystem | Where-Object { Test-Path "$($_.Root)virtio-win-gt-x64.msi" } | Select-Object -First 1).Root
if ($vio) {
  $cer = Join-Path $vio 'cert\Virtio_Win_Red_Hat_CA.cer'
  if (Test-Path $cer) {
    certutil.exe -addstore -f "Root" $cer
    certutil.exe -addstore -f "TrustedPublisher" $cer
  }
  $gt = Join-Path $vio 'virtio-win-gt-x64.msi'
  if (Test-Path $gt) {
    Start-Process -FilePath 'msiexec.exe' -ArgumentList "/i `"$gt`" /qn /norestart ADDLOCAL=ALL" -Wait
  }
  $ga = Join-Path $vio 'guest-agent\qemu-ga-x86_64.msi'
  if (Test-Path $ga) {
    Start-Process -FilePath 'msiexec.exe' -ArgumentList "/i `"$ga`" /qn /norestart" -Wait
  }
}
Set-Service -Name 'QEMU-GA' -StartupType Automatic -ErrorAction SilentlyContinue
Start-Service -Name 'QEMU-GA' -ErrorAction SilentlyContinue

$stageSeed = @'
@echo off
if not exist "C:\Windows\Panther" mkdir "C:\Windows\Panther"
if exist "C:\Windows\Panther\unattend.xml" exit /b 0
for %%d in (D E F G H I J A) do (
  if exist "%%d:\Autounattend.xml" (
    if exist "%%d:\shaper-run.ps1" (
      copy /y "%%d:\Autounattend.xml" "C:\Windows\Panther\unattend.xml" >nul
      exit /b 0
    )
  )
)
exit /b 0
'@
Set-Content -Path 'C:\Shaper\stage-seed.cmd' -Value $stageSeed -Encoding ASCII

$reseal = @'
$ErrorActionPreference = 'Continue'
Stop-Process -Name sysprep -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 2
New-Item -Path 'HKLM:\SYSTEM\Setup\FirstBoot\PreSysPrep' -Force | Out-Null
New-Item -Path 'HKLM:\SYSTEM\Setup\FirstBoot\PreOOBE' -Force | Out-Null
Set-ItemProperty -Path 'HKLM:\SYSTEM\Setup\FirstBoot\PreSysPrep' -Name '0' -Type String -Value 'C:\Windows\System32\cmd.exe /c C:\Shaper\stage-seed.cmd'
Set-ItemProperty -Path 'HKLM:\SYSTEM\Setup\FirstBoot\PreOOBE' -Name '0' -Type String -Value 'C:\Windows\System32\cmd.exe /c C:\Shaper\stage-seed.cmd'
Get-Volume | Where-Object { $_.FileSystemLabel -eq 'OEMDRV' -and $_.DriveLetter } | ForEach-Object { mountvol "$($_.DriveLetter):" /D }
Remove-Item -Path 'C:\Windows\Panther\unattend.xml','C:\Windows\Panther\Autounattend.xml','C:\Windows\Panther\Unattend\*','C:\Windows\System32\Sysprep\unattend.xml','C:\Windows\System32\Sysprep\Autounattend.xml' -Force -Recurse -ErrorAction SilentlyContinue
Remove-ItemProperty -Path 'HKLM:\SYSTEM\Setup' -Name 'UnattendFile' -ErrorAction SilentlyContinue
Start-Process -FilePath "$env:SystemRoot\System32\Sysprep\sysprep.exe" -ArgumentList '/generalize','/oobe','/shutdown','/quiet' -Wait
'@
Set-Content -Path 'C:\Shaper\reseal-golden.ps1' -Value $reseal -Encoding UTF8
New-Item -Path 'HKLM:\SYSTEM\Setup\FirstBoot\PreSysPrep' -Force | Out-Null
New-Item -Path 'HKLM:\SYSTEM\Setup\FirstBoot\PreOOBE' -Force | Out-Null
Set-ItemProperty -Path 'HKLM:\SYSTEM\Setup\FirstBoot\PreSysPrep' -Name '0' -Type String -Value 'C:\Windows\System32\cmd.exe /c C:\Shaper\stage-seed.cmd'
Set-ItemProperty -Path 'HKLM:\SYSTEM\Setup\FirstBoot\PreOOBE' -Name '0' -Type String -Value 'C:\Windows\System32\cmd.exe /c C:\Shaper\stage-seed.cmd'
Set-Content -Path 'C:\Shaper\reseal-golden.cmd' -Value "@echo off`r`npowershell.exe -NoProfile -ExecutionPolicy Bypass -File `"C:\Shaper\reseal-golden.ps1`"" -Encoding ASCII
Set-Content -Path 'C:\Shaper\README.txt' -Value "SHAPER Windows 11 Golden Stem-Cell Image`r`n1. Per-clone scripts: place .ps1 or .cmd files in C:\Shaper\custom.d\ or pass custom_commands via shaper-win11-seed.`r`n2. Interactive Audit Mode edits: run C:\Shaper\reseal-golden.cmd when ready to generalize and power off." -Encoding UTF8
"#,
        );
        for cmd in &opts.custom_commands {
            bake_ps1.push('\n');
            bake_ps1.push_str(cmd);
            bake_ps1.push('\n');
        }
        bake_ps1.push_str(
            "\nSet-Content -Path 'C:\\Shaper\\bake-ready.json' -Value '{\"ok\":true,\"stage\":\"auditUser_done\"}' -Encoding UTF8\nStop-Transcript | Out-Null\n",
        );
        if opts.auto_sysprep {
            bake_ps1.push_str(
                r#"Start-Process -FilePath 'powershell.exe' -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-Command','for ($i=0; $i -lt 180; $i++) { $s = (Get-ItemProperty HKLM:\SYSTEM\Setup -Name SystemSetupInProgress -ErrorAction SilentlyContinue).SystemSetupInProgress; if ($s -eq 0) { break }; Start-Sleep -Seconds 2 }; Start-Sleep -Seconds 6; & C:\Shaper\reseal-golden.ps1'
"#,
            );
        }

        let xml = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend">
{winpe_block}  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <TimeZone>{tz}</TimeZone>
{pkey_specialize}    </component>
    <component name="Microsoft-Windows-TerminalServices-LocalSessionManager" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <fDenyTSConnections>false</fDenyTSConnections>
    </component>
  </settings>
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <InputLocale>{loc}</InputLocale>
      <SystemLocale>{loc}</SystemLocale>
      <UILanguage>{loc}</UILanguage>
      <UserLocale>{loc}</UserLocale>
    </component>
    <component name="Microsoft-Windows-Deployment" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <Reseal>
        <Mode>Audit</Mode>
      </Reseal>
    </component>
  </settings>
  <settings pass="auditUser">
    <component name="Microsoft-Windows-Deployment" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
      <RunSynchronous>
        <RunSynchronousCommand wcm:action="add">
          <Order>1</Order>
          <Path>{dispatch_xml}</Path>
          <Description>SHAPER Golden Stem-Cell Bake</Description>
        </RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
</unattend>
"#
        );
        return (xml, bake_ps1);
    }

    let net_ps = match (opts.ip_cidr.as_deref(), opts.gateway_ip.as_deref()) {
        (Some(cidr), Some(gw)) if !cidr.trim().is_empty() && !gw.trim().is_empty() => {
            let (ip_only, prefix) = cidr.split_once('/').unwrap_or((cidr, "24"));
            let dns = opts.dns_ip.as_deref().unwrap_or(gw);
            format!(
                "$a = Get-NetAdapter | Where-Object Status -eq 'Up' | Select-Object -First 1; if ($a) {{ New-NetIPAddress -InterfaceIndex $a.ifIndex -IPAddress '{}' -PrefixLength {} -DefaultGateway '{}' -ErrorAction SilentlyContinue | Out-Null; Set-DnsClientServerAddress -InterfaceIndex $a.ifIndex -ServerAddresses '{}' -ErrorAction SilentlyContinue }}",
                ip_only.replace('\'', ""),
                prefix.replace('\'', ""),
                gw.replace('\'', ""),
                dns.replace('\'', ""),
            )
        }
        _ => "# DHCP active".to_string(),
    };

    let mut custom_ps = String::from("\u{feff}");
    custom_ps.push_str(&format!(
        r#"$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force -Path 'C:\Shaper\custom.d','C:\Shaper\logs' | Out-Null
Start-Transcript -Path 'C:\Shaper\logs\clone-init.log' -Append | Out-Null
Set-LocalUser -Name '{}' -PasswordNeverExpires $true -ErrorAction SilentlyContinue
{net_ps}
if (Test-Path 'C:\Shaper\custom.d') {{
  Get-ChildItem -Path 'C:\Shaper\custom.d' -File | Sort-Object Name | ForEach-Object {{
    if ($_.Extension -ieq '.ps1') {{ & $_.FullName }}
    elseif ($_.Extension -ieq '.cmd' -or $_.Extension -ieq '.bat') {{ & cmd.exe /c "`"$($_.FullName)`"" }}
  }}
}}
"#,
        opts.admin_user.replace('\'', "''"),
    ));
    for cmd in &opts.custom_commands {
        custom_ps.push('\n');
        custom_ps.push_str(cmd);
        custom_ps.push('\n');
    }
    custom_ps.push_str(
        r#"$receipt = @{
  ok = $true
  computer_name = $env:COMPUTERNAME
  user = $env:USERNAME
  timestamp = (Get-Date).ToString('o')
} | ConvertTo-Json -Compress
Set-Content -Path 'C:\Shaper\clone-ready.json' -Value $receipt -Encoding UTF8
Remove-Item -Force -Path 'C:\Windows\Panther\unattend.xml','C:\Windows\Panther\Unattend\Unattend.xml' -ErrorAction SilentlyContinue
Get-Volume | Where-Object { $_.FileSystemLabel -eq 'OEMDRV' -and $_.DriveLetter } | ForEach-Object { mountvol.exe "$($_.DriveLetter):" /D }
Stop-Transcript | Out-Null
"#,
    );

    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<unattend xmlns="urn:schemas-microsoft-com:unattend">
{winpe_block}  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <ComputerName>{cname}</ComputerName>
      <TimeZone>{tz}</TimeZone>
{pkey_specialize}    </component>
    <component name="Microsoft-Windows-TerminalServices-LocalSessionManager" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <fDenyTSConnections>false</fDenyTSConnections>
    </component>
  </settings>
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
      <InputLocale>{loc}</InputLocale>
      <SystemLocale>{loc}</SystemLocale>
      <UILanguage>{loc}</UILanguage>
      <UserLocale>{loc}</UserLocale>
    </component>
    <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
      <AutoLogon>
        <Password><Value>{pass}</Value><PlainText>true</PlainText></Password>
        <Enabled>true</Enabled>
        <LogonCount>1</LogonCount>
        <Username>{user}</Username>
      </AutoLogon>
      <OOBE>
        <HideEULAPage>true</HideEULAPage>
        <HideLocalAccountScreen>true</HideLocalAccountScreen>
        <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
        <ProtectYourPC>3</ProtectYourPC>
      </OOBE>
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add">
            <Name>{user}</Name>
            <Group>{admin_group}</Group>
            <Password><Value>{pass}</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add">
          <Order>1</Order>
          <CommandLine>powercfg.exe /hibernate off</CommandLine>
        </SynchronousCommand>
        <SynchronousCommand wcm:action="add">
          <Order>2</Order>
          <CommandLine>reg.exe ADD "HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Power" /v HiberbootEnabled /t REG_DWORD /d 0 /f</CommandLine>
        </SynchronousCommand>
        <SynchronousCommand wcm:action="add">
          <Order>3</Order>
          <CommandLine>reg.exe ADD "HKLM\SYSTEM\CurrentControlSet\Control\BitLocker" /v PreventDeviceEncryption /t REG_DWORD /d 1 /f</CommandLine>
        </SynchronousCommand>
        <SynchronousCommand wcm:action="add">
          <Order>4</Order>
          <CommandLine>netsh.exe advfirewall firewall set rule group="@FirewallAPI.dll,-28752" new enable=Yes</CommandLine>
        </SynchronousCommand>
        <SynchronousCommand wcm:action="add">
          <Order>5</Order>
          <CommandLine>{dispatch_xml}</CommandLine>
        </SynchronousCommand>
      </FirstLogonCommands>
    </component>
  </settings>
</unattend>
"#
    );
    (xml, custom_ps)
}

pub fn render_windows_autounattend_xml_with_options(opts: &WindowsUnattendOptions) -> String {
    render_windows_seed_payloads(opts).0
}

fn write_lfn_entry(slot_buf: &mut [u8], seq: u8, checksum: u8, utf16_slice: &[u16; 13]) {
    slot_buf.fill(0);
    slot_buf[0] = seq;
    for i in 0..5 {
        slot_buf[1 + i * 2..3 + i * 2].copy_from_slice(&utf16_slice[i].to_le_bytes());
    }
    slot_buf[11] = 0x0F; // ATTR_LONG_NAME
    slot_buf[12] = 0x00;
    slot_buf[13] = checksum;
    for i in 0..6 {
        slot_buf[14 + i * 2..16 + i * 2].copy_from_slice(&utf16_slice[5 + i].to_le_bytes());
    }
    slot_buf[26..28].copy_from_slice(&0u16.to_le_bytes());
    for i in 0..2 {
        slot_buf[28 + i * 2..30 + i * 2].copy_from_slice(&utf16_slice[11 + i].to_le_bytes());
    }
}

/// Builds a spec-compliant `1.44 MiB` (`2880 * 512` bytes) FAT12 volume containing `/Autounattend.xml`
/// (and optional `/shaper-run.ps1`) with VFAT Long Filename directory entries (`OEMDRV` label).
pub fn build_fat12_oemdrv_image(
    xml_bytes: &[u8],
    ps1_bytes: Option<&[u8]>,
) -> Result<Vec<u8>, Error> {
    const TOTAL_SECTORS: usize = 2880;
    const BYTES_PER_SECTOR: usize = 512;
    const FAT_SECTORS: usize = 9;
    const ROOT_ENTRIES: usize = 224;
    const ROOT_SECTORS: usize = (ROOT_ENTRIES * 32) / BYTES_PER_SECTOR; // 14
    const DATA_START_SECTOR: usize = 1 + 2 * FAT_SECTORS + ROOT_SECTORS; // 33
    const MAX_CLUSTERS: usize = TOTAL_SECTORS - DATA_START_SECTOR;

    let xml_clusters = xml_bytes.len().div_ceil(BYTES_PER_SECTOR);
    let ps1_slice = ps1_bytes.filter(|b| !b.is_empty());
    let ps1_clusters = ps1_slice
        .map(|b| b.len().div_ceil(BYTES_PER_SECTOR))
        .unwrap_or(0);
    if xml_bytes.is_empty() || xml_clusters + ps1_clusters > MAX_CLUSTERS {
        return Err("OEMDRV payload size out of bounds for 1.44 MiB FAT12 image".into());
    }

    let mut img = vec![0u8; TOTAL_SECTORS * BYTES_PER_SECTOR];

    // 1. Sector 0: FAT12 BIOS Parameter Block (BPB)
    img[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    img[3..11].copy_from_slice(b"MSWIN4.1");
    img[11..13].copy_from_slice(&(BYTES_PER_SECTOR as u16).to_le_bytes());
    img[13] = 1; // SecPerClus
    img[14..16].copy_from_slice(&1u16.to_le_bytes()); // RsvdSecCnt
    img[16] = 2; // NumFATs
    img[17..19].copy_from_slice(&(ROOT_ENTRIES as u16).to_le_bytes());
    img[19..21].copy_from_slice(&(TOTAL_SECTORS as u16).to_le_bytes());
    img[21] = 0xF0; // Media
    img[22..24].copy_from_slice(&(FAT_SECTORS as u16).to_le_bytes());
    img[24..26].copy_from_slice(&18u16.to_le_bytes()); // SecPerTrk
    img[26..28].copy_from_slice(&2u16.to_le_bytes()); // NumHeads
    img[38] = 0x29; // BootSig
    img[39..43].copy_from_slice(&0x5348_5052u32.to_le_bytes()); // VolID ("SHPR")
    img[43..54].copy_from_slice(b"OEMDRV     ");
    img[54..62].copy_from_slice(b"FAT12   ");
    img[510..512].copy_from_slice(&[0x55, 0xAA]);

    // 2. FAT12 cluster chain helper
    let mut fat = vec![0u8; FAT_SECTORS * BYTES_PER_SECTOR];
    fat[0] = 0xF0;
    fat[1] = 0xFF;
    fat[2] = 0xFF;
    let set_fat12 = |fat: &mut [u8], c: usize, val: u16| {
        let off = c + (c / 2);
        if c % 2 == 0 {
            fat[off] = (val & 0xFF) as u8;
            fat[off + 1] = (fat[off + 1] & 0xF0) | (((val >> 8) & 0x0F) as u8);
        } else {
            fat[off] = (fat[off] & 0x0F) | (((val & 0x0F) << 4) as u8);
            fat[off + 1] = ((val >> 4) & 0xFF) as u8;
        }
    };

    for idx in 0..xml_clusters {
        let c = 2 + idx;
        let val = if idx + 1 < xml_clusters {
            (c + 1) as u16
        } else {
            0x0FFF
        };
        set_fat12(&mut fat, c, val);
    }
    let ps1_start_cluster = 2 + xml_clusters;
    for idx in 0..ps1_clusters {
        let c = ps1_start_cluster + idx;
        let val = if idx + 1 < ps1_clusters {
            (c + 1) as u16
        } else {
            0x0FFF
        };
        set_fat12(&mut fat, c, val);
    }

    let fat1_off = BYTES_PER_SECTOR;
    let fat2_off = (1 + FAT_SECTORS) * BYTES_PER_SECTOR;
    img[fat1_off..fat1_off + fat.len()].copy_from_slice(&fat);
    img[fat2_off..fat2_off + fat.len()].copy_from_slice(&fat);

    // 3. Root directory: File 1 = "Autounattend.xml" ("AUTOUN~1XML"), File 2 = "shaper-run.ps1" ("SHAPER~1PS1")
    let root_off = (1 + 2 * FAT_SECTORS) * BYTES_PER_SECTOR;
    let fat_date: u16 = ((2026 - 1980) << 9) | (11 << 5) | 7;
    let write_two_slot_lfn_file =
        |dir_slice: &mut [u8], long_name: &str, short_name: &[u8; 11], first_cluster: u16, file_len: u32| {
            let mut chksum: u8 = 0;
            for &b in short_name {
                chksum = chksum.rotate_right(1).wrapping_add(b);
            }
            let lfn_utf16: Vec<u16> = long_name.encode_utf16().collect();
            let mut slot1 = [0xFFFFu16; 13];
            let mut slot2 = [0xFFFFu16; 13];
            slot1.copy_from_slice(&lfn_utf16[0..13]);
            let rem = lfn_utf16.len() - 13;
            slot2[0..rem].copy_from_slice(&lfn_utf16[13..]);
            if rem < 13 {
                slot2[rem] = 0x0000;
            }
            write_lfn_entry(&mut dir_slice[0..32], 0x42, chksum, &slot2);
            write_lfn_entry(&mut dir_slice[32..64], 0x01, chksum, &slot1);
            let sfn = &mut dir_slice[64..96];
            sfn[0..11].copy_from_slice(short_name);
            sfn[11] = 0x20;
            sfn[16..18].copy_from_slice(&fat_date.to_le_bytes());
            sfn[24..26].copy_from_slice(&fat_date.to_le_bytes());
            sfn[26..28].copy_from_slice(&first_cluster.to_le_bytes());
            sfn[28..32].copy_from_slice(&file_len.to_le_bytes());
        };

    write_two_slot_lfn_file(
        &mut img[root_off..root_off + 96],
        "Autounattend.xml",
        b"AUTOUN~1XML",
        2,
        xml_bytes.len() as u32,
    );
    let data_off = DATA_START_SECTOR * BYTES_PER_SECTOR;
    img[data_off..data_off + xml_bytes.len()].copy_from_slice(xml_bytes);

    if let Some(ps1) = ps1_slice {
        write_two_slot_lfn_file(
            &mut img[root_off + 96..root_off + 192],
            "shaper-run.ps1",
            b"SHAPER~1PS1",
            ps1_start_cluster as u16,
            ps1.len() as u32,
        );
        let ps1_off = (DATA_START_SECTOR + xml_clusters) * BYTES_PER_SECTOR;
        img[ps1_off..ps1_off + ps1.len()].copy_from_slice(ps1);
    }

    Ok(img)
}

pub fn build_fat12_unattend_image(xml_bytes: &[u8]) -> Result<Vec<u8>, Error> {
    build_fat12_oemdrv_image(xml_bytes, None)
}

fn write_iso_both_u16(buf: &mut [u8], val: u16) {
    buf[0..2].copy_from_slice(&val.to_le_bytes());
    buf[2..4].copy_from_slice(&val.to_be_bytes());
}

fn write_iso_both_u32(buf: &mut [u8], val: u32) {
    buf[0..4].copy_from_slice(&val.to_le_bytes());
    buf[4..8].copy_from_slice(&val.to_be_bytes());
}

fn write_iso_utf16be_padded(buf: &mut [u8], text: &str) {
    let mut i = 0;
    for u in text.encode_utf16() {
        if i + 2 > buf.len() {
            break;
        }
        buf[i..i + 2].copy_from_slice(&u.to_be_bytes());
        i += 2;
    }
    while i + 2 <= buf.len() {
        buf[i..i + 2].copy_from_slice(&0x0020u16.to_be_bytes());
        i += 2;
    }
}

fn write_iso_dir_record(
    buf: &mut [u8],
    lba: u32,
    size: u32,
    flags: u8,
    name_bytes: &[u8],
) -> usize {
    let raw_len = 33 + name_bytes.len();
    let rec_len = raw_len + (raw_len % 2);
    buf[0..rec_len].fill(0);
    buf[0] = rec_len as u8;
    buf[1] = 0;
    write_iso_both_u32(&mut buf[2..10], lba);
    write_iso_both_u32(&mut buf[10..18], size);
    buf[18..25].copy_from_slice(&[126, 11, 7, 12, 0, 0, 0]);
    buf[25] = flags;
    write_iso_both_u16(&mut buf[28..32], 1);
    buf[32] = name_bytes.len() as u8;
    buf[33..33 + name_bytes.len()].copy_from_slice(name_bytes);
    rec_len
}

/// Builds a spec-compliant ISO 9660 + Joliet (`OEMDRV` label) optical image containing
/// `/Autounattend.xml` (and optional `/shaper-run.ps1`) so WinPE / Sysprep mount it as `media=cdrom`.
pub fn build_iso9660_oemdrv_image(
    xml_bytes: &[u8],
    ps1_bytes: Option<&[u8]>,
) -> Result<Vec<u8>, Error> {
    const SECTOR_SIZE: usize = 2048;
    const DATA_LBA: usize = 25;
    let ps1_slice = ps1_bytes.filter(|b| !b.is_empty());
    let ps1_len = ps1_slice.map(|b| b.len()).unwrap_or(0);
    if xml_bytes.is_empty() || xml_bytes.len() + ps1_len > 16 * 1024 * 1024 {
        return Err("OEMDRV payload size out of bounds for ISO9660 seed".into());
    }
    let xml_sectors = xml_bytes.len().div_ceil(SECTOR_SIZE);
    let ps1_lba = DATA_LBA + xml_sectors;
    let ps1_sectors = ps1_len.div_ceil(SECTOR_SIZE);
    let total_sectors = (ps1_lba + ps1_sectors).max(180);
    let mut img = vec![0u8; total_sectors * SECTOR_SIZE];

    // Sector 16: Primary Volume Descriptor (PVD)
    {
        let pvd = &mut img[16 * SECTOR_SIZE..17 * SECTOR_SIZE];
        pvd[0] = 0x01;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[6] = 0x01;
        pvd[8..40].fill(b' ');
        pvd[8..14].copy_from_slice(b"SHAPER");
        pvd[40..72].fill(b' ');
        pvd[40..46].copy_from_slice(b"OEMDRV");
        write_iso_both_u32(&mut pvd[80..88], total_sectors as u32);
        write_iso_both_u16(&mut pvd[120..124], 1);
        write_iso_both_u16(&mut pvd[124..128], 1);
        write_iso_both_u16(&mut pvd[128..132], SECTOR_SIZE as u16);
        write_iso_both_u32(&mut pvd[132..140], 10);
        pvd[140..144].copy_from_slice(&19u32.to_le_bytes());
        pvd[148..152].copy_from_slice(&20u32.to_be_bytes());
        write_iso_dir_record(&mut pvd[156..190], 23, SECTOR_SIZE as u32, 0x02, &[0x00]);
        pvd[190..813].fill(b' ');
        pvd[813..830].copy_from_slice(b"2026110712000000\x00");
        pvd[830..847].copy_from_slice(b"2026110712000000\x00");
        pvd[847..864].copy_from_slice(b"0000000000000000\x00");
        pvd[864..881].copy_from_slice(b"0000000000000000\x00");
        pvd[881] = 0x01;
    }

    // Sector 17: Joliet Supplementary Volume Descriptor (UCS-2 Level 3)
    {
        let svd = &mut img[17 * SECTOR_SIZE..18 * SECTOR_SIZE];
        svd[0] = 0x02;
        svd[1..6].copy_from_slice(b"CD001");
        svd[6] = 0x01;
        write_iso_utf16be_padded(&mut svd[8..40], "SHAPER");
        write_iso_utf16be_padded(&mut svd[40..72], "OEMDRV");
        write_iso_both_u32(&mut svd[80..88], total_sectors as u32);
        svd[88..91].copy_from_slice(&[0x25, 0x2F, 0x45]);
        write_iso_both_u16(&mut svd[120..124], 1);
        write_iso_both_u16(&mut svd[124..128], 1);
        write_iso_both_u16(&mut svd[128..132], SECTOR_SIZE as u16);
        write_iso_both_u32(&mut svd[132..140], 10);
        svd[140..144].copy_from_slice(&21u32.to_le_bytes());
        svd[148..152].copy_from_slice(&22u32.to_be_bytes());
        write_iso_dir_record(&mut svd[156..190], 24, SECTOR_SIZE as u32, 0x02, &[0x00]);
        write_iso_utf16be_padded(&mut svd[190..702], "");
        write_iso_utf16be_padded(&mut svd[702..812], "");
        svd[813..830].copy_from_slice(b"2026110712000000\x00");
        svd[830..847].copy_from_slice(b"2026110712000000\x00");
        svd[847..864].copy_from_slice(b"0000000000000000\x00");
        svd[864..881].copy_from_slice(b"0000000000000000\x00");
        svd[881] = 0x01;
    }

    // Sector 18: Volume Descriptor Set Terminator
    {
        let term = &mut img[18 * SECTOR_SIZE..19 * SECTOR_SIZE];
        term[0] = 0xFF;
        term[1..6].copy_from_slice(b"CD001");
        term[6] = 0x01;
    }

    // Sectors 19..22: Type L & Type M Path Tables for PVD (23) and Joliet SVD (24)
    img[19 * SECTOR_SIZE..19 * SECTOR_SIZE + 10]
        .copy_from_slice(&[1, 0, 23, 0, 0, 0, 1, 0, 0, 0]);
    img[20 * SECTOR_SIZE..20 * SECTOR_SIZE + 10]
        .copy_from_slice(&[1, 0, 0, 0, 0, 23, 0, 1, 0, 0]);
    img[21 * SECTOR_SIZE..21 * SECTOR_SIZE + 10]
        .copy_from_slice(&[1, 0, 24, 0, 0, 0, 1, 0, 0, 0]);
    img[22 * SECTOR_SIZE..22 * SECTOR_SIZE + 10]
        .copy_from_slice(&[1, 0, 0, 0, 0, 24, 0, 1, 0, 0]);

    // Sector 23: PVD Root Directory
    {
        let dir = &mut img[23 * SECTOR_SIZE..24 * SECTOR_SIZE];
        let mut off = 0;
        off += write_iso_dir_record(&mut dir[off..], 23, SECTOR_SIZE as u32, 0x02, &[0x00]);
        off += write_iso_dir_record(&mut dir[off..], 23, SECTOR_SIZE as u32, 0x02, &[0x01]);
        off += write_iso_dir_record(
            &mut dir[off..],
            DATA_LBA as u32,
            xml_bytes.len() as u32,
            0x00,
            b"AUTOUNATTEND.XML;1",
        );
        if let Some(ps1) = ps1_slice {
            write_iso_dir_record(
                &mut dir[off..],
                ps1_lba as u32,
                ps1.len() as u32,
                0x00,
                b"SHAPER_RUN.PS1;1",
            );
        }
    }

    // Sector 24: Joliet Root Directory ("Autounattend.xml;1" and "shaper-run.ps1;1" in UTF-16BE)
    {
        let dir = &mut img[24 * SECTOR_SIZE..25 * SECTOR_SIZE];
        let mut off = 0;
        off += write_iso_dir_record(&mut dir[off..], 24, SECTOR_SIZE as u32, 0x02, &[0x00]);
        off += write_iso_dir_record(&mut dir[off..], 24, SECTOR_SIZE as u32, 0x02, &[0x01]);
        let jname_xml: Vec<u8> = "Autounattend.xml;1"
            .encode_utf16()
            .flat_map(|u| u.to_be_bytes())
            .collect();
        off += write_iso_dir_record(
            &mut dir[off..],
            DATA_LBA as u32,
            xml_bytes.len() as u32,
            0x00,
            &jname_xml,
        );
        if let Some(ps1) = ps1_slice {
            let jname_ps1: Vec<u8> = "shaper-run.ps1;1"
                .encode_utf16()
                .flat_map(|u| u.to_be_bytes())
                .collect();
            write_iso_dir_record(
                &mut dir[off..],
                ps1_lba as u32,
                ps1.len() as u32,
                0x00,
                &jname_ps1,
            );
        }
    }

    // Sector 25+: XML payload + optional PowerShell script payload
    let data_off = DATA_LBA * SECTOR_SIZE;
    img[data_off..data_off + xml_bytes.len()].copy_from_slice(xml_bytes);
    if let Some(ps1) = ps1_slice {
        let ps1_off = ps1_lba * SECTOR_SIZE;
        img[ps1_off..ps1_off + ps1.len()].copy_from_slice(ps1);
    }
    Ok(img)
}

pub fn build_iso9660_unattend_image(xml_bytes: &[u8]) -> Result<Vec<u8>, Error> {
    build_iso9660_oemdrv_image(xml_bytes, None)
}

fn kvm_windows_unattend_seed(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let spec = load_spec(db, &vm_id)?;
    let sdir = vm_state_dir(&vm_id);
    fs::create_dir_all(&sdir)?;

    let mode = WindowsSeedMode::parse(req.get("mode").and_then(Value::as_str))?;
    let computer_name = req
        .get("computer_name")
        .and_then(Value::as_str)
        .unwrap_or(&spec.vm_id);
    let admin_user = req
        .get("admin_user")
        .and_then(Value::as_str)
        .unwrap_or("shaper");
    let admin_password = if mode == WindowsSeedMode::GoldenBake {
        req.get("admin_password")
            .and_then(Value::as_str)
            .unwrap_or("")
    } else {
        req_str(req, "admin_password")?
    };
    let ip_cidr_owned: Option<String> = match req.get("ip_cidr") {
        Some(Value::Null) => None,
        Some(v) => v.as_str().map(String::from),
        None => spec.guest_ip.as_ref().map(|ip| format!("{ip}/16")),
    };
    let gateway_ip: Option<String> = match req.get("gateway_ip") {
        Some(Value::Null) => None,
        Some(v) => v.as_str().map(String::from),
        None => ip_cidr_owned.as_ref().map(|_| "10.200.0.1".to_string()),
    };
    let dns_ip: Option<String> = match req.get("dns_ip") {
        Some(Value::Null) => None,
        Some(v) => v.as_str().map(String::from),
        None => ip_cidr_owned.as_ref().map(|_| "1.1.1.1".to_string()),
    };
    let locale = req
        .get("locale")
        .and_then(Value::as_str)
        .unwrap_or("fr-FR");
    let time_zone = req
        .get("time_zone")
        .and_then(Value::as_str)
        .map(String::from);
    let image_index = req
        .get("image_index")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as u32;
    let product_key = req
        .get("product_key")
        .and_then(Value::as_str)
        .map(String::from);
    let auto_sysprep = req
        .get("auto_sysprep")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let custom_commands: Vec<String> = req
        .get("custom_commands")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();

    let safe_cname = sanitize_windows_computer_name(computer_name, admin_user);
    let opts = WindowsUnattendOptions {
        mode,
        computer_name: safe_cname.clone(),
        admin_user: admin_user.to_string(),
        admin_password: admin_password.to_string(),
        ip_cidr: ip_cidr_owned,
        gateway_ip,
        dns_ip,
        locale: locale.to_string(),
        time_zone,
        image_index,
        product_key,
        auto_sysprep,
        custom_commands,
    };

    let format_str = req
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("fat12")
        .to_ascii_lowercase();
    let (xml, ps1) = render_windows_seed_payloads(&opts);
    let (seed_img, img_filename) = if format_str == "iso" || format_str == "iso9660" {
        (
            build_iso9660_oemdrv_image(xml.as_bytes(), Some(ps1.as_bytes()))?,
            "autounattend.iso",
        )
    } else {
        (
            build_fat12_oemdrv_image(xml.as_bytes(), Some(ps1.as_bytes()))?,
            "autounattend.img",
        )
    };
    let xml_path = sdir.join("Autounattend.xml");
    let ps1_path = sdir.join("shaper-run.ps1");
    let img_path = sdir.join(img_filename);
    fs::write(&xml_path, xml.as_bytes())?;
    fs::write(&ps1_path, ps1.as_bytes())?;
    fs::write(&img_path, &seed_img)?;
    fs::set_permissions(&xml_path, fs::Permissions::from_mode(0o600))?;
    fs::set_permissions(&ps1_path, fs::Permissions::from_mode(0o600))?;
    fs::set_permissions(&img_path, fs::Permissions::from_mode(0o600))?;

    let img_path_str = img_path.to_string_lossy().to_string();
    db.execute(
        "UPDATE kvm_machines SET unattend_disk_path=?1 WHERE vm_id=?2",
        params![img_path_str, vm_id],
    )?;

    let blake3_hex = blake3::hash(&seed_img).to_hex().to_string();
    Ok(json!({
        "vm_id": vm_id,
        "mode": mode.as_str(),
        "format": if img_filename.ends_with(".iso") { "iso9660" } else { "fat12" },
        "computer_name": safe_cname,
        "unattend_disk_path": img_path_str,
        "xml_audit_path": xml_path.to_string_lossy(),
        "image_bytes": seed_img.len(),
        "xml_bytes": xml.len(),
        "blake3": blake3_hex,
        "locale": locale,
        "image_index": image_index,
        "rdp_enabled": true,
        "hiberboot_disabled": true,
    }))
}

// -----------------------------------------------------------------------------
// Lot 2.1 — OpenRaft Quorum Lease HA Policy & Autonomous Failover Controller
// -----------------------------------------------------------------------------

#[derive(Debug)]
struct HaPolicy {
    _vm_id: String,
    enabled: bool,
    auto_promote: bool,
    priority_delay_ms: i64,
    node_id: String,
    cluster_url: String,
    cluster_token: String,
    meshfs_data_dir: String,
    meshfs_bin: String,
    lease_ttl_ms: i64,
    sync_interval_secs: i64,
    peer_urls_csv: String,
    node_wg_pubkeys_json: String,
    thinbox_ip: Option<String>,
    last_synced_at: i64,
    last_fencing_epoch: i64,
    last_committed_seq: i64,
    last_action: Option<String>,
}

fn load_ha_policy(db: &Connection, vm_id: &str) -> Result<Option<HaPolicy>, Error> {
    Ok(db
        .query_row(
            "SELECT vm_id, enabled, auto_promote, priority_delay_ms, node_id, cluster_url,
                    cluster_token, meshfs_data_dir, meshfs_bin, lease_ttl_ms, sync_interval_secs,
                    peer_urls_csv, node_wg_pubkeys_json, thinbox_ip, last_synced_at,
                    last_fencing_epoch, last_committed_seq, last_action
             FROM kvm_ha_policies WHERE vm_id=?1",
            [vm_id],
            |r| {
                Ok(HaPolicy {
                    _vm_id: r.get(0)?,
                    enabled: r.get::<_, i64>(1)? != 0,
                    auto_promote: r.get::<_, i64>(2)? != 0,
                    priority_delay_ms: r.get(3)?,
                    node_id: r.get(4)?,
                    cluster_url: r.get(5)?,
                    cluster_token: r.get(6)?,
                    meshfs_data_dir: r.get(7)?,
                    meshfs_bin: r.get(8)?,
                    lease_ttl_ms: r.get(9)?,
                    sync_interval_secs: r.get(10)?,
                    peer_urls_csv: r.get(11)?,
                    node_wg_pubkeys_json: r.get(12)?,
                    thinbox_ip: r.get(13)?,
                    last_synced_at: r.get(14)?,
                    last_fencing_epoch: r.get(15)?,
                    last_committed_seq: r.get(16)?,
                    last_action: r.get(17)?,
                })
            },
        )
        .optional()?)
}

fn kvm_ha_policy_set(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let _ = load_spec(db, &vm_id)?;
    let enabled = req.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let auto_promote = req
        .get("auto_promote")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let priority_delay_ms = req
        .get("priority_delay_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(60_000) as i64;
    let node_id = req_str(req, "node_id")?;
    let cluster_url = req
        .get("cluster_url")
        .and_then(Value::as_str)
        .unwrap_or("http://127.0.0.1:7443");
    let cluster_token = req_str(req, "cluster_token")?;
    let meshfs_data_dir = req
        .get("meshfs_data_dir")
        .and_then(Value::as_str)
        .unwrap_or("/var/lib/meshfs");
    let meshfs_bin = req
        .get("meshfs_bin")
        .and_then(Value::as_str)
        .unwrap_or("/usr/local/bin/meshfs");
    let lease_ttl_ms = req
        .get("lease_ttl_ms")
        .and_then(Value::as_u64)
        .unwrap_or(6_000)
        .clamp(2_000, 60_000) as i64;
    let sync_interval_secs = req
        .get("sync_interval_secs")
        .and_then(Value::as_u64)
        .unwrap_or(8)
        .min(3_600) as i64;
    let peer_urls_csv = match req.get("peer_urls") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::String(s)) => s.trim().to_string(),
        _ => String::new(),
    };
    let node_wg_pubkeys_json = match req.get("node_wg_pubkeys") {
        Some(v @ Value::Object(_)) => serde_json::to_string(v)?,
        _ => "{}".to_string(),
    };
    let thinbox_ip = req.get("thinbox_ip").and_then(Value::as_str);

    db.execute(
        "INSERT INTO kvm_ha_policies(
            vm_id, enabled, auto_promote, priority_delay_ms, node_id, cluster_url, cluster_token,
            meshfs_data_dir, meshfs_bin, lease_ttl_ms, sync_interval_secs, peer_urls_csv,
            node_wg_pubkeys_json, thinbox_ip, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
        ON CONFLICT(vm_id) DO UPDATE SET
            enabled=excluded.enabled,
            auto_promote=excluded.auto_promote,
            priority_delay_ms=excluded.priority_delay_ms,
            node_id=excluded.node_id,
            cluster_url=excluded.cluster_url,
            cluster_token=excluded.cluster_token,
            meshfs_data_dir=excluded.meshfs_data_dir,
            meshfs_bin=excluded.meshfs_bin,
            lease_ttl_ms=excluded.lease_ttl_ms,
            sync_interval_secs=excluded.sync_interval_secs,
            peer_urls_csv=excluded.peer_urls_csv,
            node_wg_pubkeys_json=excluded.node_wg_pubkeys_json,
            thinbox_ip=excluded.thinbox_ip,
            updated_at=excluded.updated_at",
        params![
            vm_id,
            i64::from(enabled),
            i64::from(auto_promote),
            priority_delay_ms,
            node_id,
            cluster_url,
            cluster_token,
            meshfs_data_dir,
            meshfs_bin,
            lease_ttl_ms,
            sync_interval_secs,
            peer_urls_csv,
            node_wg_pubkeys_json,
            thinbox_ip,
            crate::now() as i64,
        ],
    )?;

    kvm_ha_status(db, &json!({"vm_id": vm_id}))
}

fn run_meshfs_json(pol: &HaPolicy, args: &[&str]) -> Result<Value, Error> {
    let out = Command::new(&pol.meshfs_bin)
        .env("MESHFS_CLUSTER_TOKEN", &pol.cluster_token)
        .args(args)
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "meshfs {:?} failed: {} {}",
            args.get(1),
            stderr.trim(),
            stdout.trim()
        )
        .into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn read_local_nbd_lease(pol: &HaPolicy, nbd_volume: &str) -> Option<Value> {
    let p = Path::new(&pol.meshfs_data_dir)
        .join("nbd")
        .join(nbd_volume)
        .join("lease.json");
    let raw = fs::read(&p).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn kvm_ha_status(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let spec = load_spec(db, &vm_id)?;
    let vm_st = kvm_status(db, &json!({"vm_id": vm_id}))?;
    let Some(pol) = load_ha_policy(db, &vm_id)? else {
        return Ok(json!({
            "vm_id": vm_id,
            "ha_configured": false,
            "vm": vm_st,
        }));
    };
    let local_lease = read_local_nbd_lease(&pol, &spec.nbd_volume);
    let quorum = run_meshfs_json(
        &pol,
        &[
            "nbd",
            "quorum-status",
            &spec.nbd_volume,
            "--cluster-url",
            &pol.cluster_url,
        ],
    )
    .ok();

    Ok(json!({
        "vm_id": vm_id,
        "ha_configured": true,
        "enabled": pol.enabled,
        "auto_promote": pol.auto_promote,
        "priority_delay_ms": pol.priority_delay_ms,
        "node_id": pol.node_id,
        "lease_ttl_ms": pol.lease_ttl_ms,
        "sync_interval_secs": pol.sync_interval_secs,
        "peer_urls_csv": pol.peer_urls_csv,
        "thinbox_ip": pol.thinbox_ip,
        "last_synced_at": pol.last_synced_at,
        "last_fencing_epoch": pol.last_fencing_epoch,
        "last_committed_seq": pol.last_committed_seq,
        "last_action": pol.last_action,
        "local_lease": local_lease,
        "quorum": quorum,
        "vm": vm_st,
    }))
}

/// Atomically promotes `vm_id` onto this node under the 3-voter OpenRaft `NbdQuorumLease`.
fn kvm_failover_promote(db: &Connection, req: &Value) -> Result<Value, Error> {
    let vm_id = sanitize_vm_id(req_str(req, "vm_id")?)?;
    let force = req.get("force").and_then(Value::as_bool).unwrap_or(false);
    let spec = load_spec(db, &vm_id)?;
    let pol = load_ha_policy(db, &vm_id)?
        .ok_or_else(|| format!("no kvm_ha_policy configured for '{vm_id}'"))?;

    let rdir = vm_run_dir(&vm_id);
    fs::create_dir_all(&rdir)?;
    fs::set_permissions(&rdir, fs::Permissions::from_mode(0o700))?;

    // 1. Acquire linearized OpenRaft NBD lease first! If another standby won the race, abort cleanly.
    let ttl_s = pol.lease_ttl_ms.to_string();
    let mut acq_args = vec![
        "nbd",
        "quorum-acquire",
        spec.nbd_volume.as_str(),
        "--holder",
        pol.node_id.as_str(),
        "--lease-ttl-ms",
        ttl_s.as_str(),
        "--cluster-url",
        pol.cluster_url.as_str(),
        "--data-dir",
        pol.meshfs_data_dir.as_str(),
    ];
    if force {
        acq_args.push("--force");
    }
    let qlease = run_meshfs_json(&pol, &acq_args)?;
    let fencing_epoch = qlease["fencing_epoch"]
        .as_u64()
        .ok_or("missing fencing_epoch in quorum-acquire response")?;
    let committed_seq = qlease["committed_epoch_seq"].as_u64().unwrap_or(0);
    let expected_blake3 = qlease["last_bundle_blake3"]
        .as_str()
        .unwrap_or("")
        .to_string();

    // 2. Stop any stale local NBD/QEMU process before importing committed epoch & relaunching
    let _ = kvm_stop(
        db,
        &json!({
            "vm_id": vm_id,
            "force": true,
            "stop_nbd": true,
            "timeout_seconds": 3,
        }),
    );

    // 3. Ensure latest committed .nbdepoch + UEFI/TPM firmware bundle are applied locally (RPO = 0)
    let mut pull_receipt = Value::Null;
    if committed_seq > 0 {
        let seq_s = committed_seq.to_string();
        let fw_in = rdir.join("firmware-in.json");
        let _ = fs::remove_file(&fw_in);
        let fw_in_s = fw_in.to_string_lossy().to_string();
        let mut pull_args = vec![
            "nbd",
            "pull-epoch",
            spec.nbd_volume.as_str(),
            "--epoch-seq",
            seq_s.as_str(),
            "--firmware-out",
            fw_in_s.as_str(),
            "--peer-urls",
            pol.peer_urls_csv.as_str(),
            "--data-dir",
            pol.meshfs_data_dir.as_str(),
        ];
        if !expected_blake3.is_empty() {
            pull_args.push("--expected-blake3");
            pull_args.push(expected_blake3.as_str());
        }
        let pulled = run_meshfs_json(&pol, &pull_args)?;
        if pulled["firmware_staged"].as_bool() == Some(true) && fw_in.exists() {
            let _ = kvm_firmware_import(
                db,
                &json!({
                    "vm_id": vm_id,
                    "bundle_in": fw_in_s,
                }),
            )?;
        }
        pull_receipt = pulled;
    }

    // 4. Spawn supervised `meshfs nbd serve` with OpenRaft heartbeat & QMP self-fencing!
    if let Some(sock_parent) = Path::new(&spec.nbd_socket).parent() {
        fs::create_dir_all(sock_parent)?;
    }
    let _ = fs::remove_file(&spec.nbd_socket);
    let qmp_sock = rdir.join("qmp.sock");
    let nbd_log = fs::File::create(rdir.join("nbd.log"))?;
    let nbd_err = nbd_log.try_clone()?;
    let child = Command::new(&pol.meshfs_bin)
        .env("MESHFS_CLUSTER_TOKEN", &pol.cluster_token)
        .args([
            "nbd",
            "serve",
            &spec.nbd_volume,
            "--socket",
            &spec.nbd_socket,
            "--data-dir",
            &pol.meshfs_data_dir,
            "--cluster-url",
            &pol.cluster_url,
            "--holder-id",
            &pol.node_id,
            "--lease-ttl-ms",
            &ttl_s,
            "--qmp-sock",
            &qmp_sock.to_string_lossy(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(nbd_log))
        .stderr(Stdio::from(nbd_err))
        .spawn()?;
    let nbd_pid = child.id() as i32;
    fs::write(rdir.join("nbd.pid"), format!("{nbd_pid}\n"))?;

    for _ in 0..40 {
        if Path::new(&spec.nbd_socket).exists() {
            break;
        }
        if !pid_alive(nbd_pid) {
            return Err("meshfs nbd serve exited before binding Unix socket".into());
        }
        thread::sleep(Duration::from_millis(75));
    }
    if !Path::new(&spec.nbd_socket).exists() {
        return Err("timed out waiting for meshfs nbd serve socket".into());
    }

    // 5. Boot QEMU guest (`kvm_start`)
    let start_res = kvm_start(db, &json!({"vm_id": vm_id}))?;

    // 6. Cut over MeshVPC /32 placement to local bridge + admit paired ThinBox if configured
    let mut route_res = Value::Null;
    if let (Some(ref vid), Some(ref gip)) = (&spec.vpc_id, &spec.guest_ip) {
        let mut rreq = json!({
            "operation": "vpc_route_migrate",
            "vpc_id": vid,
            "workload_id": vm_id,
            "guest_ip": gip,
            "placement": "local",
        });
        if let Some(ref mac) = spec.guest_mac {
            rreq["guest_mac"] = json!(mac);
        }
        route_res = meshvpc::execute(db, &rreq)?;

        if let Some(ref tb_ip) = pol.thinbox_ip {
            let _ = meshvpc::execute(
                db,
                &json!({
                    "operation": "vpc_pair_admit",
                    "thinbox_ip": tb_ip,
                    "vm_ip": gip,
                    "workload_id": vm_id,
                }),
            );
        }
    }

    let now_s = crate::now() as i64;
    let action_tag = format!("promoted:epoch_{fencing_epoch}:seq_{committed_seq}");
    db.execute(
        "UPDATE kvm_ha_policies
         SET last_synced_at=?1, last_fencing_epoch=?2, last_committed_seq=?3, last_action=?4, updated_at=?1
         WHERE vm_id=?5",
        params![now_s, fencing_epoch as i64, committed_seq as i64, action_tag, vm_id],
    )?;

    Ok(json!({
        "vm_id": vm_id,
        "node_id": pol.node_id,
        "fencing_epoch": fencing_epoch,
        "committed_epoch_seq": committed_seq,
        "nbd_pid": nbd_pid,
        "pull": pull_receipt,
        "qemu": start_res,
        "route": route_res,
    }))
}

fn demote_and_reap_local(db: &Connection, spec: &VmSpec, pol: &HaPolicy, reason: &str) {
    let _ = kvm_stop(
        db,
        &json!({
            "vm_id": spec.vm_id,
            "force": true,
            "stop_nbd": true,
            "timeout_seconds": 2,
        }),
    );
    if let (Some(ref vid), Some(ref gip)) = (&spec.vpc_id, &spec.guest_ip) {
        let _ = meshvpc::execute(
            db,
            &json!({
                "operation": "vpc_route_migrate",
                "vpc_id": vid,
                "workload_id": spec.vm_id,
                "guest_ip": gip,
                "placement": "withdraw",
            }),
        );
    }
    if let Some(ref tb_ip) = pol.thinbox_ip {
        let _ = meshvpc::execute(
            db,
            &json!({
                "operation": "vpc_pair_revoke",
                "thinbox_ip": tb_ip,
            }),
        );
    }
    let _ = db.execute(
        "UPDATE kvm_ha_policies SET last_action=?1, updated_at=?2 WHERE vm_id=?3",
        params![reason, crate::now() as i64, spec.vm_id],
    );
}

/// Invoked every `1.5 s` by `podmeshd`'s main event loop.
/// Drives self-fenced reaping, periodic `push-epoch` replication, standby pre-staging, `/32`
/// route following, and zero-touch quorum failover promotion.
pub fn ha_reconcile_tick(db: &Connection) -> Result<Value, Error> {
    ensure_schema(db)?;
    let mut stmt = db.prepare("SELECT vm_id FROM kvm_ha_policies WHERE enabled=1 ORDER BY vm_id")?;
    let vm_ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut actions = Vec::new();
    for vm_id in vm_ids {
        let (Ok(spec), Ok(Some(pol))) = (load_spec(db, &vm_id), load_ha_policy(db, &vm_id)) else {
            continue;
        };
        let rdir = vm_run_dir(&vm_id);
        let qemu_alive = read_pidfile(&rdir.join("qemu.pid")).is_some();
        let nbd_alive = read_pidfile(&rdir.join("nbd.pid")).is_some();

        // Case A: Immediate offline-capable self-fence reaping (zero network required!)
        if qemu_alive || nbd_alive {
            let local_fenced = read_local_nbd_lease(&pol, &spec.nbd_volume)
                .and_then(|v| v.get("fenced").and_then(Value::as_bool))
                .unwrap_or(false);
            if local_fenced {
                demote_and_reap_local(db, &spec, &pol, "self_fenced_reaped");
                actions.push(json!({"vm_id": vm_id, "action": "self_fenced_reaped"}));
                continue;
            }
        }

        // Query linearizable 3-voter OpenRaft lease state
        let qres = Command::new(&pol.meshfs_bin)
            .env("MESHFS_CLUSTER_TOKEN", &pol.cluster_token)
            .args([
                "nbd",
                "quorum-status",
                &spec.nbd_volume,
                "--cluster-url",
                &pol.cluster_url,
            ])
            .output();

        let (no_lease, qdoc_opt) = match qres {
            Ok(o) if o.status.success() => (false, serde_json::from_slice::<Value>(&o.stdout).ok()),
            Ok(o) => {
                let msg = format!(
                    "{} {}",
                    String::from_utf8_lossy(&o.stderr),
                    String::from_utf8_lossy(&o.stdout)
                );
                if msg.contains("nbd_lease_not_found") || msg.contains("404") {
                    (true, None)
                } else {
                    // Local node cannot reach Raft quorum right now; never promote without quorum!
                    continue;
                }
            }
            Err(_) => continue,
        };

        if no_lease {
            if pol.auto_promote {
                if let Ok(p) = kvm_failover_promote(db, &json!({"vm_id": vm_id, "force": false})) {
                    actions.push(json!({"vm_id": vm_id, "action": "initial_promote", "receipt": p}));
                }
            }
            continue;
        }

        let Some(qdoc) = qdoc_opt else {
            continue;
        };
        let now_ms = qdoc["now_ms"].as_u64().unwrap_or(0);
        let lease = &qdoc["lease"];
        let holder = lease["holder_id"].as_str().unwrap_or("");
        let fencing_epoch = lease["fencing_epoch"].as_u64().unwrap_or(0);
        let expires_at_ms = lease["expires_at_ms"].as_u64().unwrap_or(0);
        let fenced = lease["fenced"].as_bool().unwrap_or(false);
        let committed_seq = lease["committed_epoch_seq"].as_u64().unwrap_or(0);
        let bundle_b3 = lease["last_bundle_blake3"].as_str().unwrap_or("");

        let lease_expired_for_this_node =
            fenced || now_ms > expires_at_ms.saturating_add(pol.priority_delay_ms.max(0) as u64);

        // Case B: Active lease held by THIS node
        if holder == pol.node_id && !fenced && now_ms <= expires_at_ms {
            if !qemu_alive || !nbd_alive {
                if let Ok(p) = kvm_failover_promote(db, &json!({"vm_id": vm_id, "force": false})) {
                    actions.push(json!({"vm_id": vm_id, "action": "local_holder_restart", "receipt": p}));
                }
                continue;
            }
            let now_s = crate::now() as i64;
            if pol.sync_interval_secs > 0
                && now_s >= pol.last_synced_at.saturating_add(pol.sync_interval_secs)
            {
                let mut fw_arg: Option<String> = None;
                if spec.ovmf || spec.swtpm {
                    let fw_out = rdir.join("firmware-out.json");
                    if kvm_firmware_export(
                        db,
                        &json!({
                            "vm_id": vm_id,
                            "bundle_out": fw_out.to_string_lossy(),
                        }),
                    )
                    .is_ok()
                    {
                        fw_arg = Some(fw_out.to_string_lossy().to_string());
                    }
                }
                let ep_s = fencing_epoch.to_string();
                let mut pargs = vec![
                    "nbd",
                    "push-epoch",
                    spec.nbd_volume.as_str(),
                    "--holder",
                    pol.node_id.as_str(),
                    "--epoch",
                    ep_s.as_str(),
                    "--cluster-url",
                    pol.cluster_url.as_str(),
                    "--peer-urls",
                    pol.peer_urls_csv.as_str(),
                    "--data-dir",
                    pol.meshfs_data_dir.as_str(),
                ];
                if let Some(ref fwp) = fw_arg {
                    pargs.push("--firmware-file");
                    pargs.push(fwp.as_str());
                }
                if let Ok(pushed) = run_meshfs_json(&pol, &pargs) {
                    let new_seq = pushed["epoch_seq"].as_u64().unwrap_or(committed_seq) as i64;
                    let act = format!("push_epoch:{new_seq}");
                    let _ = db.execute(
                        "UPDATE kvm_ha_policies
                         SET last_synced_at=?1, last_fencing_epoch=?2, last_committed_seq=?3, last_action=?4, updated_at=?1
                         WHERE vm_id=?5",
                        params![now_s, fencing_epoch as i64, new_seq, act, vm_id],
                    );
                    actions.push(json!({"vm_id": vm_id, "action": act}));
                }
            }
            continue;
        }

        // Case C: Active lease held by ANOTHER node -> enforce non-overlap, follow /32 route & pre-stage!
        if holder != pol.node_id && !fenced && now_ms <= expires_at_ms {
            if qemu_alive || nbd_alive {
                demote_and_reap_local(db, &spec, &pol, "superseded_by_remote_holder");
            }
            if fencing_epoch as i64 != pol.last_fencing_epoch {
                if let (Some(ref vid), Some(ref gip)) = (&spec.vpc_id, &spec.guest_ip) {
                    let pk_map: BTreeMap<String, String> =
                        serde_json::from_str(&pol.node_wg_pubkeys_json).unwrap_or_default();
                    if let Some(peer_pk) = pk_map.get(holder) {
                        let _ = meshvpc::execute(
                            db,
                            &json!({
                                "operation": "vpc_route_migrate",
                                "vpc_id": vid,
                                "workload_id": vm_id,
                                "guest_ip": gip,
                                "placement": "remote",
                                "peer_pubkey": peer_pk,
                            }),
                        );
                    }
                }
                if let Some(ref tb_ip) = pol.thinbox_ip {
                    let _ = meshvpc::execute(
                        db,
                        &json!({
                            "operation": "vpc_pair_revoke",
                            "thinbox_ip": tb_ip,
                        }),
                    );
                }
                let act = format!("followed:{holder}:epoch_{fencing_epoch}");
                let _ = db.execute(
                    "UPDATE kvm_ha_policies SET last_fencing_epoch=?1, last_action=?2, updated_at=?3 WHERE vm_id=?4",
                    params![fencing_epoch as i64, act, crate::now() as i64, vm_id],
                );
            }

            if committed_seq as i64 > pol.last_committed_seq && !pol.peer_urls_csv.is_empty() {
                let seq_s = committed_seq.to_string();
                let fw_in = rdir.join("firmware-in.json");
                let _ = fs::create_dir_all(&rdir);
                let fw_in_s = fw_in.to_string_lossy().to_string();
                let mut pull_args = vec![
                    "nbd",
                    "pull-epoch",
                    spec.nbd_volume.as_str(),
                    "--epoch-seq",
                    seq_s.as_str(),
                    "--firmware-out",
                    fw_in_s.as_str(),
                    "--peer-urls",
                    pol.peer_urls_csv.as_str(),
                    "--data-dir",
                    pol.meshfs_data_dir.as_str(),
                ];
                if !bundle_b3.is_empty() {
                    pull_args.push("--expected-blake3");
                    pull_args.push(bundle_b3);
                }
                if let Ok(pulled) = run_meshfs_json(&pol, &pull_args) {
                    if pulled["firmware_staged"].as_bool() == Some(true) && fw_in.exists() {
                        let _ = kvm_firmware_import(
                            db,
                            &json!({
                                "vm_id": vm_id,
                                "bundle_in": fw_in_s,
                            }),
                        );
                    }
                    let act = format!("prestaged_epoch:{committed_seq}");
                    let _ = db.execute(
                        "UPDATE kvm_ha_policies SET last_committed_seq=?1, last_action=?2, updated_at=?3 WHERE vm_id=?4",
                        params![committed_seq as i64, act, crate::now() as i64, vm_id],
                    );
                }
            }
            continue;
        }

        // Case D: Lease is expired or fenced -> autonomous failover takeover!
        if lease_expired_for_this_node && pol.auto_promote {
            if qemu_alive || nbd_alive {
                demote_and_reap_local(db, &spec, &pol, "expired_local_reap_before_repromote");
            }
            if let Ok(p) = kvm_failover_promote(db, &json!({"vm_id": vm_id, "force": false})) {
                actions.push(json!({"vm_id": vm_id, "action": "failover_promoted", "receipt": p}));
            }
        }
    }

    Ok(json!({"reconciled_actions": actions}))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn hex_decode(hex: &str) -> Result<Vec<u8>, Error> {
    if hex.len() % 2 != 0 {
        return Err("odd hex length".into());
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for i in (0..hex.len()).step_by(2) {
        out.push(u8::from_str_radix(&hex[i..i + 2], 16)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kvm_create_firmware_bundle_and_windows_unattend_fat12_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("podmesh-kvm-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        std::env::set_var("PODMESH_STATE_DIR", &tmp);

        let db = Connection::open_in_memory().unwrap();
        let created = execute(
            &db,
            &json!({
                "operation": "kvm_create",
                "vm_id": "desk-win11",
                "vcpus": 4,
                "memory_mb": 4096,
                "guest_os": "windows-desktop",
                "nbd_volume": "win11-vol",
                "nbd_socket": "/run/podmesh/nbd/win11.sock",
                "vpc_id": "desk",
                "guest_ip": "10.200.1.50",
            }),
        )
        .unwrap();
        assert_eq!(created["tap_ifname"], "tap-desk-win11");
        assert_eq!(created["guest_mac"], "02:50:4d:c8:01:32");

        // Test pure-Rust FAT12 + VFAT LFN `Autounattend.xml` seed (`en-US` explicit)
        let seeded = execute(
            &db,
            &json!({
                "operation": "kvm_windows_unattend_seed",
                "vm_id": "desk-win11",
                "admin_user": "shaper",
                "admin_password": "ShaperWin11!",
                "locale": "en-US",
                "ip_cidr": "10.200.1.60/16",
                "gateway_ip": "10.200.0.1",
            }),
        )
        .unwrap();
        assert_eq!(seeded["image_bytes"], 1_474_560);
        let img = fs::read(seeded["unattend_disk_path"].as_str().unwrap()).unwrap();
        assert_eq!(&img[510..512], &[0x55, 0xAA]);
        assert_eq!(&img[43..54], b"OEMDRV     ");
        // Root dir starts at sector 19: entry 0 = LFN seq 0x42, entry 1 = LFN seq 0x01, entry 2 = AUTOUN~1XML
        let root_off = 19 * 512;
        assert_eq!(img[root_off], 0x42);
        assert_eq!(img[root_off + 11], 0x0F);
        assert_eq!(img[root_off + 32], 0x01);
        assert_eq!(&img[root_off + 64..root_off + 75], b"AUTOUN~1XML");
        let xml_slice = &img[33 * 512..33 * 512 + (seeded["xml_bytes"].as_u64().unwrap() as usize)];
        let xml_str = std::str::from_utf8(xml_slice).unwrap();
        assert!(xml_str.contains("D:\\viostor\\w11\\amd64"));
        assert!(xml_str.contains("G:\\viogpudo\\w11\\amd64"));
        assert!(xml_str.contains("HiberbootEnabled"));
        assert!(xml_str.contains("<Group>Administrators</Group>"));
        assert!(xml_str.contains("@FirewallAPI.dll,-28752"));
        assert!(xml_str.contains("<Key>/IMAGE/INDEX</Key>"));

        // Verify `golden_bake` Audit Mode + `clone` customization mode (no WillWipeDisk!)
        assert!(SHAPER_RUN_DISPATCH_CMD.len() < 259);
        let bake_seed = execute(
            &db,
            &json!({
                "operation": "kvm_windows_unattend_seed",
                "vm_id": "desk-win11",
                "mode": "golden_bake",
                "format": "iso",
                "locale": "fr-FR",
                "image_index": 1,
            }),
        )
        .unwrap();
        assert_eq!(bake_seed["mode"], "golden_bake");
        assert_eq!(bake_seed["format"], "iso9660");
        let img_bake = fs::read(bake_seed["unattend_disk_path"].as_str().unwrap()).unwrap();
        assert_eq!(&img_bake[16 * 2048 + 1..16 * 2048 + 6], b"CD001");
        let xml_bake = std::str::from_utf8(
            &img_bake[25 * 2048..25 * 2048 + (bake_seed["xml_bytes"].as_u64().unwrap() as usize)],
        )
        .unwrap();
        assert!(xml_bake.contains("<Mode>Audit</Mode>"));
        assert!(xml_bake.contains("pass=\"auditUser\""));
        assert!(xml_bake.contains("Romance Standard Time"));
        let ps1_bake = fs::read_to_string(tmp.join("kvm/desk-win11/shaper-run.ps1")).unwrap();
        assert!(ps1_bake.contains("stage-seed.cmd"));
        assert!(ps1_bake.contains("HKLM:\\SYSTEM\\Setup\\FirstBoot\\PreSysPrep"));

        let clone_seed = execute(
            &db,
            &json!({
                "operation": "kvm_windows_unattend_seed",
                "vm_id": "desk-win11",
                "mode": "clone",
                "computer_name": "win11_dev_super_long_hostname_01",
                "admin_user": "xavier",
                "admin_password": "ShaperWin11!",
                "locale": "fr-FR",
                "product_key": "W269N-WFGWX-YVC9B-4J6C9-T83GX",
                "custom_commands": ["Set-Content -Path C:\\Shaper\\marker.txt -Value 'OK'"],
            }),
        )
        .unwrap();
        assert_eq!(clone_seed["mode"], "clone");
        assert_eq!(clone_seed["computer_name"], "WIN11-DEV-SUPER");
        let img_fr = fs::read(clone_seed["unattend_disk_path"].as_str().unwrap()).unwrap();
        let xml_fr = std::str::from_utf8(
            &img_fr[33 * 512..33 * 512 + (clone_seed["xml_bytes"].as_u64().unwrap() as usize)],
        )
        .unwrap();
        assert!(!xml_fr.contains("WillWipeDisk"));
        assert!(xml_fr.contains("<Group>Administrateurs</Group>"));
        assert!(xml_fr.contains("<UILanguage>fr-FR</UILanguage>"));
        assert!(xml_fr.contains("<ProductKey>W269N-WFGWX-YVC9B-4J6C9-T83GX</ProductKey>"));
        assert!(xml_fr.contains("<AutoLogon>"));

        // Verify Secure Boot + Hyper-V enlightenment QEMU args generation
        let fake_code = tmp.join("OVMF_CODE.secboot.fd");
        let fake_vars = tmp.join("OVMF_VARS.ms.fd");
        fs::write(&fake_code, b"CODE").unwrap();
        fs::write(&fake_vars, b"VARS").unwrap();
        std::env::set_var("PODMESH_OVMF_CODE", &fake_code);
        std::env::set_var("PODMESH_OVMF_VARS", &fake_vars);

        let sb_vm = execute(
            &db,
            &json!({
                "operation": "kvm_create",
                "vm_id": "desk-win11",
                "vcpus": 4,
                "memory_mb": 4096,
                "guest_os": "windows-desktop",
                "nbd_volume": "win11-vol",
                "nbd_socket": "/run/podmesh/nbd/win11.sock",
                "vpc_id": "desk",
                "guest_ip": "10.200.1.50",
                "ovmf": true,
                "swtpm": true,
            }),
        )
        .unwrap();
        assert_eq!(sb_vm["secure_boot"], true);
        let spec = load_spec(&db, "desk-win11").unwrap();
        let sdir = tmp.join("kvm").join("desk-win11");
        let rdir = tmp.join("run").join("desk-win11");
        let qargs = build_qemu_args(&spec, true, &sdir, &rdir).unwrap();
        assert!(qargs.iter().any(|a| a == "q35,smm=on,accel=kvm"));
        assert!(qargs
            .iter()
            .any(|a| a == "driver=cfi.pflash01,property=secure,value=on"));
        assert!(qargs
            .iter()
            .any(|a| a.contains("host,-vmx,-svm") && a.contains("hv_vpindex")));
        assert!(qargs.iter().any(|a| a.contains("usb-storage")));

        std::env::remove_var("PODMESH_OVMF_CODE");
        std::env::remove_var("PODMESH_OVMF_VARS");

        // Seed synthetic OVMF_VARS.fd + swtpm state and test BLAKE3 export/import
        fs::write(sdir.join("OVMF_VARS.fd"), b"UEFI-VARS-STATE").unwrap();
        fs::write(sdir.join("swtpm/tpm2-00.permall"), b"TPM2-NVRAM-KEYS").unwrap();

        let bundle = tmp.join("fw.json");
        let exp = execute(
            &db,
            &json!({
                "operation": "kvm_firmware_export",
                "vm_id": "desk-win11",
                "bundle_out": bundle.to_string_lossy(),
            }),
        )
        .unwrap();
        assert_eq!(exp["file_count"], 2);

        fs::remove_file(sdir.join("OVMF_VARS.fd")).unwrap();
        let imp = execute(
            &db,
            &json!({
                "operation": "kvm_firmware_import",
                "vm_id": "desk-win11",
                "bundle_in": bundle.to_string_lossy(),
            }),
        )
        .unwrap();
        assert_eq!(imp["imported_files"], 2);
        assert_eq!(fs::read(sdir.join("OVMF_VARS.fd")).unwrap(), b"UEFI-VARS-STATE");

        let _ = fs::remove_dir_all(&tmp);
    }
}
