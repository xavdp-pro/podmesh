//! PMBS OP10 Hardware-Accelerated KVM Sandbox Boot Verification (`pmbs boot-verify`)
//!
//! Performs end-to-end OP10 verification:
//! 1. Audits referenced CAS chunk integrity on the server (`integrityVerified: true`).
//! 2. Restores the snapshot into a fresh, isolated target directory (`restore::run`),
//!    validating every chunk and full-file BLAKE3 digest.
//! 3. Boots a hardware-accelerated QEMU/KVM micro-sandbox (`qemu-system-x86_64 -enable-kvm`)
//!    using the restored artifacts, verifies `query-kvm` (`enabled: true, present: true`)
//!    over QMP, and confirms that the booted guest kernel reads the expected sentinel
//!    from the restored virtual disk and emits `PMBS_OP10_BOOT_VERIFIED_OK` over serial.

use pmbs::cli::{BootVerifyArgs, RestoreArgs};
use pmbs::datastore::{validate_file_path, validate_name};
use pmbs::server::api_client;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;

pub const OP10_SERIAL_MARKER: &str = "PMBS_OP10_BOOT_VERIFIED_OK";
const MAX_VERIFY_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_SERIAL_LINE_BYTES: usize = 4096;
const MAX_SERIAL_TOTAL_BYTES: usize = 256 * 1024;
const MAX_SERIAL_CAPTURE_LINES: usize = 512;
const MAX_SERIAL_PROOF_LINES: usize = 64;

fn validate_expected_sentinel(raw: &str) -> Result<&str, String> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 256
        || s.chars().any(|c| c.is_control() || c.is_whitespace())
        || s == OP10_SERIAL_MARKER
        || OP10_SERIAL_MARKER.contains(s)
        || s.contains(OP10_SERIAL_MARKER)
    {
        return Err(
            "expected_sentinel must be 1..=256 non-whitespace printable characters and must not overlap with OP10_SERIAL_MARKER"
                .into(),
        );
    }
    Ok(s)
}

fn line_has_exact_sentinel_field(line: &str, expected: &str) -> bool {
    line.split_whitespace().any(|tok| {
        tok.strip_prefix("sentinel=") == Some(expected)
            || tok.strip_prefix("OP10_DISK_SENTINEL=") == Some(expected)
    })
}

fn line_has_completion_marker_and_sentinel(line: &str, expected: &str) -> bool {
    let has_marker_token = line.split_whitespace().any(|tok| tok == OP10_SERIAL_MARKER);
    has_marker_token && line_has_exact_sentinel_field(line, expected)
}

/// Pure evaluation of OP10 sandbox boot proof conditions.
pub fn evaluate_boot_proof(
    integrity_verified: bool,
    kvm_present: bool,
    kvm_enabled: bool,
    serial_output: &str,
    expected_sentinel: &str,
) -> Result<(), String> {
    if !integrity_verified {
        return Err("referenced chunk integrity was not verified prior to sandbox boot".into());
    }
    let sentinel = validate_expected_sentinel(expected_sentinel)?;
    if !kvm_present || !kvm_enabled {
        return Err(format!(
            "hardware KVM acceleration not active (present={kvm_present}, enabled={kvm_enabled})"
        ));
    }
    if !serial_output
        .lines()
        .any(|l| line_has_exact_sentinel_field(l, sentinel))
    {
        return Err(format!(
            "guest serial output did not contain structured sentinel field for '{sentinel}'"
        ));
    }
    if !serial_output
        .lines()
        .any(|l| line_has_completion_marker_and_sentinel(l, sentinel))
    {
        return Err(format!(
            "guest serial output did not contain OP10 completion marker '{OP10_SERIAL_MARKER}' paired with sentinel='{sentinel}'"
        ));
    }
    Ok(())
}

fn validate_qemu_safe_path_chars(raw: &str, label: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if !raw
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
    {
        return Err(format!(
            "{label} '{raw}' contains characters outside strict QEMU-safe allowlist [A-Za-z0-9._/-] (commas, '=', ':', and whitespace are forbidden)"
        ));
    }
    Ok(())
}

fn escape_qemu_opt_value(val: &str) -> String {
    val.replace(',', ",,")
}

fn resolve_artifact_path(restored_dir: &Path, spec: &str) -> Result<PathBuf, String> {
    validate_qemu_safe_path_chars(spec, "artifact path")?;
    let p = Path::new(spec);
    if p.is_absolute() {
        return Err(format!(
            "artifact path '{}' must be a snapshot-relative path inside restored_dir, not an absolute host path",
            spec
        ));
    }
    validate_file_path(spec).map_err(|e| e.to_string())?;
    let canon_root = fs::canonicalize(restored_dir).map_err(|e| {
        format!(
            "failed to canonicalize restored snapshot directory '{}': {e}",
            restored_dir.display()
        )
    })?;
    let resolved = restored_dir.join(spec);
    let sym_meta = fs::symlink_metadata(&resolved).map_err(|_| {
        format!(
            "restored snapshot does not contain required artifact '{}'",
            spec
        )
    })?;
    if sym_meta.file_type().is_symlink() || !sym_meta.file_type().is_file() {
        return Err(format!(
            "restored artifact '{}' must be a regular non-symlink file inside restored_dir",
            spec
        ));
    }
    let canon_art = fs::canonicalize(&resolved).map_err(|e| {
        format!(
            "failed to canonicalize restored artifact '{}': {e}",
            resolved.display()
        )
    })?;
    if !canon_art.starts_with(&canon_root) {
        return Err(format!(
            "restored artifact '{}' escaped restored snapshot root '{}'",
            canon_art.display(),
            canon_root.display()
        ));
    }
    let canon_art_str = canon_art.to_str().ok_or_else(|| {
        format!(
            "restored artifact '{}' is not valid UTF-8",
            canon_art.display()
        )
    })?;
    validate_qemu_safe_path_chars(canon_art_str, "canonical artifact path")?;
    Ok(canon_art)
}

async fn query_qmp_kvm_and_quit(
    qmp_sock: &Path,
    mut quit_rx: tokio::sync::oneshot::Receiver<()>,
) -> Result<(bool, bool), String> {
    let mut connected = None;
    for _ in 0..80 {
        if let Ok(stream) = UnixStream::connect(qmp_sock).await {
            connected = Some(stream);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let stream = connected.ok_or_else(|| {
        format!(
            "timed out connecting to QEMU QMP socket {}",
            qmp_sock.display()
        )
    })?;
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();

    // 1. Read QMP greeting
    let _greeting = lines
        .next_line()
        .await
        .map_err(|e| format!("QMP greeting read error: {e}"))?
        .ok_or_else(|| "QMP closed before greeting".to_string())?;

    // 2. Negotiate qmp_capabilities
    writer
        .write_all(b"{\"execute\":\"qmp_capabilities\"}\n")
        .await
        .map_err(|e| format!("QMP capabilities write failed: {e}"))?;
    writer.flush().await.map_err(|e| e.to_string())?;
    let _cap_ack = lines
        .next_line()
        .await
        .map_err(|e| format!("QMP capabilities ack error: {e}"))?;

    // 3. Query KVM status
    writer
        .write_all(b"{\"execute\":\"query-kvm\"}\n")
        .await
        .map_err(|e| format!("QMP query-kvm write failed: {e}"))?;
    writer.flush().await.map_err(|e| e.to_string())?;

    let mut kvm_present = false;
    let mut kvm_enabled = false;
    for _ in 0..10 {
        if let Ok(Some(line)) = lines.next_line().await {
            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                if let Some(ret) = val.get("return") {
                    if ret.get("enabled").is_some() || ret.get("present").is_some() {
                        kvm_enabled = ret
                            .get("enabled")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        kvm_present = ret
                            .get("present")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        break;
                    }
                }
            }
        }
    }

    // Wait for serial sentinel signal (or timeout/drop) before issuing clean QMP quit
    let _ = (&mut quit_rx).await;
    let _ = writer.write_all(b"{\"execute\":\"quit\"}\n").await;
    let _ = writer.flush().await;

    Ok((kvm_present, kvm_enabled))
}

/// Reads from an `AsyncRead` stream into bounded lines without ever allocating more than
/// `MAX_SERIAL_LINE_BYTES` for a single line (even if `\n` is absent) or reading more than
/// `MAX_SERIAL_TOTAL_BYTES` total from the stream.
async fn read_bounded_serial_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    expected_sentinel: String,
    mut quit_tx: Option<tokio::sync::oneshot::Sender<()>>,
) -> Result<String, String> {
    let mut captured: Vec<String> = Vec::with_capacity(64);
    let mut current_line: Vec<u8> = Vec::with_capacity(256);
    let mut total_bytes: usize = 0;
    let mut chunk = [0u8; 1024];

    let flush_line = |line_bytes: &mut Vec<u8>,
                      captured: &mut Vec<String>,
                      quit_tx: &mut Option<tokio::sync::oneshot::Sender<()>>|
     -> bool {
        if line_bytes.ends_with(b"\r") {
            line_bytes.pop();
        }
        let line_str = String::from_utf8_lossy(line_bytes).into_owned();
        line_bytes.clear();
        let saw_marker = line_has_completion_marker_and_sentinel(&line_str, &expected_sentinel);
        if captured.len() >= MAX_SERIAL_CAPTURE_LINES {
            captured.remove(0);
        }
        captured.push(line_str);
        if saw_marker {
            if let Some(tx) = quit_tx.take() {
                let _ = tx.send(());
            }
            return true;
        }
        false
    };

    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|e| format!("serial stdout read error: {e}"))?;
        if n == 0 {
            if !current_line.is_empty() {
                let _ = flush_line(&mut current_line, &mut captured, &mut quit_tx);
            }
            break;
        }
        total_bytes = total_bytes.saturating_add(n);
        if total_bytes > MAX_SERIAL_TOTAL_BYTES {
            return Err(format!(
                "QEMU serial output exceeded maximum allowed {} bytes without completing OP10 proof",
                MAX_SERIAL_TOTAL_BYTES
            ));
        }
        let mut slice = &chunk[..n];
        while !slice.is_empty() {
            if let Some(nl_pos) = slice.iter().position(|&b| b == b'\n') {
                let take_len = nl_pos.min(MAX_SERIAL_LINE_BYTES.saturating_sub(current_line.len()));
                current_line.extend_from_slice(&slice[..take_len]);
                slice = &slice[nl_pos + 1..];
                if flush_line(&mut current_line, &mut captured, &mut quit_tx) {
                    return Ok(captured.join("\n"));
                }
            } else {
                let take_len = slice
                    .len()
                    .min(MAX_SERIAL_LINE_BYTES.saturating_sub(current_line.len()));
                current_line.extend_from_slice(&slice[..take_len]);
                break;
            }
        }
    }
    Ok(captured.join("\n"))
}

/// Reads an HTTP response body in chunks, failing closed immediately if the accumulated payload
/// exceeds `max_bytes` (even when `Content-Length` is omitted or chunked transfer encoding is used).
async fn read_bounded_response_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!("server verify response exceeds {} bytes", max_bytes));
        }
    }
    let mut out = Vec::with_capacity(max_bytes.min(4096));
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading server verify response chunk: {e}"))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "server verify response body exceeds {} bytes",
                max_bytes
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub async fn run(args: &BootVerifyArgs) -> Result<Value, String> {
    validate_name(&args.datastore).map_err(|e| e.to_string())?;
    validate_name(&args.snapshot).map_err(|e| e.to_string())?;
    validate_name(&args.backup_type).map_err(|e| e.to_string())?;
    crate::restore::endpoint(&args.remote)?;
    pmbs::server::configured_token()?;
    let expected_sentinel_trimmed = validate_expected_sentinel(&args.expected_sentinel)?.to_string();

    if !Path::new("/dev/kvm").exists() {
        return Err("/dev/kvm is not available on this host; OP10 requires hardware KVM".into());
    }

    fs::create_dir_all(&args.work_dir)
        .map_err(|e| format!("failed to create work_dir {}: {e}", args.work_dir.display()))?;
    let _ = fs::set_permissions(&args.work_dir, fs::Permissions::from_mode(0o700));
    let work_dir_str = args
        .work_dir
        .to_str()
        .ok_or_else(|| "work_dir path is not valid UTF-8".to_string())?;
    validate_qemu_safe_path_chars(work_dir_str, "work_dir")?;
    validate_qemu_safe_path_chars(&args.kernel, "kernel artifact path")?;
    validate_qemu_safe_path_chars(&args.initrd, "initrd artifact path")?;
    validate_qemu_safe_path_chars(&args.disk, "disk artifact path")?;

    // Step 1: Server-side referenced-chunk verification
    let client = api_client();
    let timeout = Duration::from_secs(args.timeout_secs.max(5));
    let verify_url = format!(
        "{}/api/v1/datastores/{}/verify",
        args.remote.trim_end_matches('/'),
        args.datastore
    );
    let verify_resp = client
        .post(&verify_url)
        .timeout(timeout)
        .json(&json!({ "snapshotId": args.snapshot }))
        .send()
        .await
        .map_err(|e| format!("server verify request failed: {e}"))?;
    if !verify_resp.status().is_success() {
        return Err(format!(
            "server verify returned HTTP {}",
            verify_resp.status()
        ));
    }
    let verify_bytes = read_bounded_response_bytes(verify_resp, MAX_VERIFY_RESPONSE_BYTES).await?;
    let verify_json: Value = serde_json::from_slice(&verify_bytes)
        .map_err(|e| format!("invalid server verify JSON: {e}"))?;
    let integrity_verified = verify_json
        .get("ok")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !integrity_verified {
        return Err("server verify reported integrityVerified=false".into());
    }

    // Step 2: Authenticated restore into isolated per-run staging root so both
    // `restored_dir` AND any failed/partial `.pmbs-restore-*` sibling directory created by
    // `restore::run` in `restored_dir.parent()` are 100% contained and removed on drop.
    let run_stage_root = args
        .work_dir
        .join(format!("op10-run-{}-{}", args.snapshot, std::process::id()));
    if run_stage_root.exists() {
        return Err(format!(
            "staging root directory already exists: {}",
            run_stage_root.display()
        ));
    }
    fs::create_dir_all(&run_stage_root).map_err(|e| {
        format!(
            "failed to create OP10 run staging directory {}: {e}",
            run_stage_root.display()
        )
    })?;
    let _ = fs::set_permissions(&run_stage_root, fs::Permissions::from_mode(0o700));

    let restored_dir = run_stage_root.join(format!("restored-{}-{}", args.snapshot, std::process::id()));
    let qmp_sock = run_stage_root.join(format!("op10-qmp-{}.sock", std::process::id()));

    struct StagingCleanupGuard {
        run_stage_root: PathBuf,
    }
    impl Drop for StagingCleanupGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.run_stage_root);
        }
    }
    let _cleanup_guard = StagingCleanupGuard {
        run_stage_root: run_stage_root.clone(),
    };

    let restore_args = RestoreArgs {
        destination: restored_dir.clone(),
        datastore: args.datastore.clone(),
        snapshot: args.snapshot.clone(),
        backup_type: args.backup_type.clone(),
        remote: args.remote.clone(),
        max_bytes: args.max_bytes,
        allow_forensic_restore: false,
    };
    let restore_report = crate::restore::run(&restore_args).await?;

    // Step 3: Resolve restored kernel, initrd, and disk image
    let kernel_path = resolve_artifact_path(&restored_dir, &args.kernel)?;
    let initrd_path = resolve_artifact_path(&restored_dir, &args.initrd)?;
    validate_file_path(&args.disk).map_err(|e| e.to_string())?;
    let disk_path = resolve_artifact_path(&restored_dir, &args.disk)?;

    // Step 4: Boot isolated QEMU/KVM sandbox with restored artifacts
    let qmp_sock_escaped = escape_qemu_opt_value(&qmp_sock.to_string_lossy());
    let disk_path_escaped = escape_qemu_opt_value(&disk_path.to_string_lossy());

    let mut child = Command::new("qemu-system-x86_64")
        .args([
            "-enable-kvm",
            "-cpu",
            "host",
            "-m",
            "256M",
            "-smp",
            "1",
            "-display",
            "none",
            "-no-reboot",
            "-no-user-config",
            "-nodefaults",
            "-serial",
            "stdio",
            "-qmp",
            &format!("unix:{qmp_sock_escaped},server=on,wait=off"),
            "-kernel",
            &kernel_path.to_string_lossy(),
            "-initrd",
            &initrd_path.to_string_lossy(),
            "-drive",
            &format!("file={disk_path_escaped},format=raw,if=virtio,readonly=on"),
            "-append",
            "console=ttyS0,115200n8 panic=-1 reboot=t",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn qemu-system-x86_64: {e}"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "failed to capture QEMU serial stdout".to_string())?;
    let (quit_tx, quit_rx) = tokio::sync::oneshot::channel::<()>();
    let qmp_path_clone = qmp_sock.clone();
    let qmp_task =
        tokio::spawn(async move { query_qmp_kvm_and_quit(&qmp_path_clone, quit_rx).await });

    let expected_sentinel = expected_sentinel_trimmed.clone();
    let serial_task = tokio::spawn(async move {
        read_bounded_serial_stream(stdout, expected_sentinel, Some(quit_tx)).await
    });

    let serial_output = match tokio::time::timeout(timeout, serial_task).await {
        Ok(Ok(Ok(out))) => out,
        Ok(Ok(Err(e))) => {
            let _ = child.kill().await;
            let _ = fs::remove_file(&qmp_sock);
            return Err(e);
        }
        Ok(Err(e)) => {
            let _ = child.kill().await;
            let _ = fs::remove_file(&qmp_sock);
            return Err(format!("serial reader task failed: {e}"));
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = fs::remove_file(&qmp_sock);
            return Err(format!(
                "QEMU/KVM OP10 sandbox boot timed out after {}s",
                args.timeout_secs
            ));
        }
    };

    let (kvm_present, kvm_enabled) = match tokio::time::timeout(Duration::from_secs(5), qmp_task).await {
        Ok(Ok(Ok(pair))) => pair,
        Ok(Ok(Err(e))) => {
            let _ = child.kill().await;
            let _ = fs::remove_file(&qmp_sock);
            return Err(e);
        }
        _ => {
            let _ = child.kill().await;
            let _ = fs::remove_file(&qmp_sock);
            return Err("QMP query-kvm task timed out".into());
        }
    };

    if tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    let _ = fs::remove_file(&qmp_sock);

    evaluate_boot_proof(
        integrity_verified,
        kvm_present,
        kvm_enabled,
        &serial_output,
        &args.expected_sentinel,
    )?;

    let matched_lines: Vec<&str> = serial_output
        .lines()
        .filter(|l| {
            l.contains("OP10_")
                || l.contains(OP10_SERIAL_MARKER)
                || line_has_exact_sentinel_field(l, &expected_sentinel_trimmed)
                || l.contains("Linux version")
        })
        .take(MAX_SERIAL_PROOF_LINES)
        .collect();

    Ok(json!({
        "ok": true,
        "datastore": args.datastore,
        "snapshot": args.snapshot,
        "backupType": args.backup_type,
        "integrityVerified": true,
        "op10SandboxBootProof": true,
        "bootReadiness": "VERIFIED_LIVE_KVM",
        "kvm": {
            "present": kvm_present,
            "enabled": kvm_enabled
        },
        "expectedSentinel": args.expected_sentinel,
        "sentinelVerified": true,
        "serialMarker": OP10_SERIAL_MARKER,
        "restoredDestination": restored_dir,
        "restoredBytes": restore_report["bytes"],
        "restoredFiles": restore_report["files"],
        "serialProofLines": matched_lines
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use pmbs::cli::{Cli, Commands};

    #[test]
    fn evaluate_boot_proof_requires_integrity_kvm_sentinel_and_marker() {
        let sentinel = "OP10-RESTORED-BOOT-SENTINEL-2026-11-08";
        let valid_serial = format!(
            "Linux version 7.0.2-6-pve\nOP10_DISK_SENTINEL={sentinel}\n{OP10_SERIAL_MARKER} sentinel={sentinel}\n"
        );
        assert!(evaluate_boot_proof(true, true, true, &valid_serial, sentinel).is_ok());

        // Fails if chunk integrity is false
        assert!(evaluate_boot_proof(false, true, true, &valid_serial, sentinel).is_err());
        // Fails if KVM is not enabled
        assert!(evaluate_boot_proof(true, true, false, &valid_serial, sentinel).is_err());
        // Fails if sentinel is missing or mismatched
        assert!(evaluate_boot_proof(
            true,
            true,
            true,
            &valid_serial,
            "OP10-WRONG-SENTINEL"
        )
        .is_err());
        // Fails if OP10 completion marker is absent
        assert!(evaluate_boot_proof(true, true, true, sentinel, sentinel).is_err());
        // Fails if expected_sentinel is a substring of OP10_SERIAL_MARKER ("PMBS_OP10_BOOT")
        assert!(evaluate_boot_proof(
            true,
            true,
            true,
            OP10_SERIAL_MARKER,
            "PMBS_OP10_BOOT"
        )
        .is_err());
    }

    #[test]
    fn cli_parses_boot_verify_subcommand() {
        let cli = Cli::try_parse_from([
            "pmbs",
            "boot-verify",
            "/tmp/op10-sandbox-proof/work",
            "--datastore",
            "datastore-default",
            "--snapshot",
            "snap-op10-kvm-001",
            "--backup-type",
            "vm",
            "--expected-sentinel",
            "OP10-RESTORED-BOOT-SENTINEL-2026-11-08",
        ])
        .unwrap();
        match cli.command {
            Commands::BootVerify(b) => {
                assert_eq!(b.snapshot, "snap-op10-kvm-001");
                assert_eq!(b.backup_type, "vm");
                assert_eq!(
                    b.expected_sentinel,
                    "OP10-RESTORED-BOOT-SENTINEL-2026-11-08"
                );
            }
            _ => panic!("expected BootVerify command"),
        }
    }

    #[tokio::test]
    async fn bounded_serial_stream_caps_long_lines_and_rejects_excessive_streams() {
        let sentinel = "OP10-RESTORED-BOOT-SENTINEL-2026-11-08";
        let long_prefix = "A".repeat(10_000);
        let payload = format!(
            "{long_prefix}\nOP10_DISK_SENTINEL={sentinel}\n{OP10_SERIAL_MARKER} sentinel={sentinel}\n"
        );
        let cursor = std::io::Cursor::new(payload.into_bytes());
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let captured = read_bounded_serial_stream(cursor, sentinel.to_string(), Some(tx))
            .await
            .expect("bounded serial read should succeed");
        let first_line = captured.lines().next().unwrap();
        assert_eq!(first_line.len(), MAX_SERIAL_LINE_BYTES);
        assert!(evaluate_boot_proof(true, true, true, &captured, sentinel).is_ok());

        // Stream exceeding MAX_SERIAL_TOTAL_BYTES without completion marker must fail closed
        let huge = vec![b'X'; MAX_SERIAL_TOTAL_BYTES + 2048];
        let cursor_huge = std::io::Cursor::new(huge);
        assert!(
            read_bounded_serial_stream(cursor_huge, sentinel.to_string(), None)
                .await
                .is_err()
        );
    }

    #[test]
    fn resolve_artifact_path_rejects_absolute_host_paths_and_symlinks() {
        let dir = std::env::temp_dir().join(format!("pmbs-op10-resolve-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let valid_kernel = dir.join("vmlinuz");
        fs::write(&valid_kernel, b"kernel-bytes").unwrap();

        // Snapshot-relative regular file inside `restored_dir` succeeds:
        let ok_path = resolve_artifact_path(&dir, "vmlinuz").expect("relative artifact must resolve");
        assert!(ok_path.ends_with("vmlinuz"));

        // Absolute host path (`/etc/hosts` or `valid_kernel` passed as absolute path) MUST fail closed:
        assert!(resolve_artifact_path(&dir, "/etc/hosts").is_err());
        assert!(resolve_artifact_path(&dir, &valid_kernel.to_string_lossy()).is_err());
        assert!(resolve_artifact_path(&dir, "../vmlinuz").is_err());

        // Symlink inside `restored_dir` MUST fail closed:
        let sym_path = dir.join("symlink-initrd");
        std::os::unix::fs::symlink(&valid_kernel, &sym_path).unwrap();
        assert!(resolve_artifact_path(&dir, "symlink-initrd").is_err());

        // QEMU option injection characters (',', '=', ':', whitespace) MUST fail closed
        // even if the relative path exists as a regular file inside `restored_dir`:
        let injected_rel = "disk.img,file=/etc/hostname";
        let injected_full = dir.join(injected_rel);
        fs::create_dir_all(injected_full.parent().unwrap()).unwrap();
        fs::write(&injected_full, b"fake-disk").unwrap();
        assert!(resolve_artifact_path(&dir, injected_rel).is_err());
        assert!(validate_qemu_safe_path_chars(injected_rel, "disk").is_err());
        assert!(validate_qemu_safe_path_chars("/tmp/work,inject=1", "work_dir").is_err());
        assert_eq!(escape_qemu_opt_value("/tmp/a,b"), "/tmp/a,,b");

        let _ = fs::remove_dir_all(&dir);
    }
}
