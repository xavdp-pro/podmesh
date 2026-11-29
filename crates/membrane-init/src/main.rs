//! CLI and Two-Stage Re-Exec Trampoline & Kernel Attestation entrypoint for `podmesh-membrane-init` (`v2.5.3`).
//!
//! Subcommands & Stages:
//! - `podmesh-membrane-init validate <manifest.json>` (declarative contract validation)
//! - `podmesh-membrane-init plan <manifest.json>` (deterministic declarative plan generation)
//! - `podmesh-membrane-init sample-manifest <space-id>` (sample SpaceMembraneContract generator)
//! - `podmesh-membrane-init --stage pid1 --manifest <manifest.json>` (declarative PID 1 socket-bus & trampoline plan)
//! - `podmesh-membrane-init --stage organelle --unit <name> --plan-hash <hash> --manifest <manifest.json>` (Stage 2 trampoline invocation spec & hash verification)
//! - `podmesh-membrane-init --stage attest --pid <pid> --unit <name> --plan-hash <hash> --expected-listen-ino <ino> --manifest <manifest.json> [--expected-memory-max-bytes <bytes>]` (live Linux `/proc/<pid>` kernel state inspection & fail-closed post-exec attestation)

#![forbid(unsafe_code)]

use podmesh_membrane_init::{
    inspect_linux_proc_attestation, inspect_linux_proc_attestation_with_listen_ino,
    verify_post_exec_attestation, PureMembraneValidator, SocketBusPlanner, SpaceMembraneContract,
};
use serde_json::json;
use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

fn print_usage() {
    eprintln!(
        "Usage:\n  \
         podmesh-membrane-init validate <manifest.json>\n  \
         podmesh-membrane-init plan <manifest.json>\n  \
         podmesh-membrane-init sample-manifest <space-id>\n  \
         podmesh-membrane-init --stage pid1 --manifest <manifest.json>\n  \
         podmesh-membrane-init --stage organelle --unit <name> --plan-hash <hash> --manifest <manifest.json>\n  \
         podmesh-membrane-init --stage attest --pid <pid> --unit <name> --plan-hash <hash> --expected-listen-ino <ino> --manifest <manifest.json> [--expected-memory-max-bytes <bytes>]"
    );
}

fn load_contract(path: &str) -> Result<SpaceMembraneContract, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read manifest '{}': {}", path, e))?;
    serde_json::from_str::<SpaceMembraneContract>(&raw)
        .map_err(|e| format!("invalid SpaceMembraneContract JSON in '{}': {}", path, e))
}

fn get_flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        print_usage();
        return ExitCode::from(2);
    }

    if args[1] == "--stage" {
        let stage = args[2].as_str();
        let manifest_path = match get_flag_value(&args, "--manifest") {
            Some(p) => p,
            None => {
                eprintln!("missing required --manifest <manifest.json> for --stage {}", stage);
                return ExitCode::from(2);
            }
        };
        let contract = match load_contract(&manifest_path) {
            Ok(c) => c,
            Err(err) => {
                eprintln!("{}", err);
                return ExitCode::FAILURE;
            }
        };
        let plan = match SocketBusPlanner::plan(&contract) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("membrane contract validation failed: {}", err);
                return ExitCode::FAILURE;
            }
        };

        return match stage {
            "pid1" => {
                let output = json!({
                    "ok": true,
                    "stage": "pid1",
                    "execution_mode": "declarative_plan_generation",
                    "space_id": plan.space_id,
                    "shape": plan.shape,
                    "runtime_executor": plan.runtime_executor,
                    "contract_sha256": plan.contract_sha256,
                    "listen_fds": plan.listen_fds,
                    "trampolines": plan.trampolines,
                });
                println!("{}", serde_json::to_string_pretty(&output).unwrap());
                ExitCode::SUCCESS
            }
            "organelle" => {
                let unit = match get_flag_value(&args, "--unit") {
                    Some(u) => u,
                    None => {
                        eprintln!("missing required --unit <name> for --stage organelle");
                        return ExitCode::from(2);
                    }
                };
                let expected_hash = match get_flag_value(&args, "--plan-hash") {
                    Some(h) => h,
                    None => {
                        eprintln!("missing required --plan-hash <sha256> for --stage organelle");
                        return ExitCode::from(2);
                    }
                };
                if expected_hash != plan.contract_sha256 {
                    eprintln!(
                        "fail-closed abort: --plan-hash '{}' does not match compiled contract_sha256 '{}'",
                        expected_hash, plan.contract_sha256
                    );
                    return ExitCode::FAILURE;
                }
                let tramp = match plan.trampolines.get(&unit) {
                    Some(t) => t,
                    None => {
                        eprintln!("fail-closed abort: unknown organelle unit '{}'", unit);
                        return ExitCode::FAILURE;
                    }
                };
                let view = plan.mount_views.get(&unit).unwrap();
                let net = plan.network_policies.get(&unit).unwrap();
                let output = json!({
                    "ok": true,
                    "stage": "organelle",
                    "execution_mode": "declarative_plan_generation",
                    "trampoline": tramp,
                    "mount_view": view,
                    "network_policy": net,
                });
                println!("{}", serde_json::to_string_pretty(&output).unwrap());
                ExitCode::SUCCESS
            }
            "attest" => {
                let pid_str = match get_flag_value(&args, "--pid") {
                    Some(p) => p,
                    None => {
                        eprintln!("missing required --pid <pid> for --stage attest");
                        return ExitCode::from(2);
                    }
                };
                let pid: u32 = match pid_str.parse::<u32>() {
                    Ok(p) => p,
                    Err(_) => {
                        eprintln!("invalid --pid '{}': expected unsigned integer", pid_str);
                        return ExitCode::from(2);
                    }
                };
                let expected_hash = match get_flag_value(&args, "--plan-hash") {
                    Some(h) => h,
                    None => {
                        eprintln!("missing required --plan-hash <sha256> for --stage attest");
                        return ExitCode::from(2);
                    }
                };
                if expected_hash != plan.contract_sha256 {
                    let report = json!({
                        "ok": false,
                        "stage": "attest",
                        "execution_mode": "linux_procfs_kernel_inspection",
                        "attested_pid": pid,
                        "error": format!(
                            "fail-closed abort: --plan-hash '{}' does not match compiled contract_sha256 '{}'",
                            expected_hash, plan.contract_sha256
                        ),
                    });
                    eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                    return ExitCode::FAILURE;
                }
                let expected_unit = match get_flag_value(&args, "--unit") {
                    Some(u) if !u.trim().is_empty() => u.trim().to_string(),
                    _ => {
                        eprintln!("missing required --unit <organelle> for --stage attest");
                        return ExitCode::from(2);
                    }
                };
                let expected_listen_ino_opt: Option<u64> =
                    match get_flag_value(&args, "--expected-listen-ino") {
                        Some(s) if !s.trim().is_empty() => {
                            match s.trim().parse::<u64>() {
                                Ok(ino) if ino > 0 => Some(ino),
                                _ => {
                                    let report = json!({
                                        "ok": false,
                                        "stage": "attest",
                                        "execution_mode": "linux_procfs_kernel_inspection",
                                        "attested_pid": pid,
                                        "error": format!(
                                            "fail-closed abort: invalid --expected-listen-ino '{}' (expected positive socket inode)",
                                            s
                                        ),
                                    });
                                    eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                                    return ExitCode::FAILURE;
                                }
                            }
                        }
                        _ => {
                            let ino_file =
                                Path::new("/run/shaper_bus").join(format!("{}.ino", expected_unit));
                            if !ino_file.exists() {
                                eprintln!(
                                    "missing required --expected-listen-ino <socket_ino> (and no '{}' file present) for --stage attest",
                                    ino_file.display()
                                );
                                return ExitCode::from(2);
                            }
                            None
                        }
                    };
                if pid == std::process::id() {
                    let report = json!({
                        "ok": false,
                        "stage": "attest",
                        "execution_mode": "linux_procfs_kernel_inspection",
                        "attested_pid": pid,
                        "error": "fail-closed abort: cannot attest supervisor's own PID; organelle must execute in an isolated child process",
                    });
                    eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                    return ExitCode::FAILURE;
                }
                let mut attestation = match match expected_listen_ino_opt {
                    Some(expected_listen_ino) => inspect_linux_proc_attestation_with_listen_ino(
                        pid,
                        &expected_unit,
                        &expected_hash,
                        expected_listen_ino,
                    ),
                    None => inspect_linux_proc_attestation(pid, &expected_unit, &expected_hash),
                } {
                    Ok(a) => a,
                    Err(err) => {
                        let report = json!({
                            "ok": false,
                            "stage": "attest",
                            "execution_mode": "linux_procfs_kernel_inspection",
                            "attested_pid": pid,
                            "error": err.to_string(),
                        });
                        eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                        return ExitCode::FAILURE;
                    }
                };
                if attestation.standard_streams_null_verified != Some(true)
                    || attestation.cwd_root_verified != Some(true)
                    || attestation.observed_visible_sockets.is_none()
                {
                    let report = json!({
                        "ok": false,
                        "stage": "attest",
                        "execution_mode": "linux_procfs_kernel_inspection",
                        "attested_pid": pid,
                        "attestation": attestation,
                        "error": "fail-closed abort: live attestation is missing standard-stream '/dev/null' verification, 'root'/'cwd' provenance verification, or '/proc/<pid>/root/run/shaper' visibility proof",
                    });
                    eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                    return ExitCode::FAILURE;
                }
                if let Some(mem_ceiling_str) =
                    get_flag_value(&args, "--expected-memory-max-bytes")
                {
                    match mem_ceiling_str.parse::<u64>() {
                        Ok(bytes) if bytes > 0 && bytes < u64::MAX => {
                            attestation.expected_memory_max_bytes = bytes;
                        }
                        _ => {
                            let report = json!({
                                "ok": false,
                                "stage": "attest",
                                "execution_mode": "linux_procfs_kernel_inspection",
                                "attested_pid": pid,
                                "error": format!(
                                    "fail-closed abort: invalid --expected-memory-max-bytes '{}' (expected finite positive integer)",
                                    mem_ceiling_str
                                ),
                            });
                            eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                            return ExitCode::FAILURE;
                        }
                    }
                }
                match verify_post_exec_attestation(&plan, &attestation) {
                    Ok(()) => {
                        let report = json!({
                            "ok": true,
                            "stage": "attest",
                            "execution_mode": "linux_procfs_kernel_inspection",
                            "attested_pid": pid,
                            "attestation": attestation,
                        });
                        println!("{}", serde_json::to_string_pretty(&report).unwrap());
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        let report = json!({
                            "ok": false,
                            "stage": "attest",
                            "execution_mode": "linux_procfs_kernel_inspection",
                            "attested_pid": pid,
                            "attestation": attestation,
                            "error": err.to_string(),
                            "violation": err,
                        });
                        eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                        ExitCode::FAILURE
                    }
                }
            }
            _ => {
                print_usage();
                ExitCode::from(2)
            }
        };
    }

    match args[1].as_str() {
        "validate" => {
            let path = &args[2];
            let contract = match load_contract(path) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("{}", err);
                    return ExitCode::FAILURE;
                }
            };
            match PureMembraneValidator::validate(&contract) {
                Ok(()) => {
                    let report = json!({
                        "ok": true,
                        "space_id": contract.space_id,
                        "shape": contract.shape,
                        "organelle_count": contract.organelles.len(),
                        "contract_sha256": contract.sha256_digest(),
                    });
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    let report = json!({
                        "ok": false,
                        "space_id": contract.space_id,
                        "error": err.to_string(),
                        "violation": err,
                    });
                    eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                    ExitCode::FAILURE
                }
            }
        }
        "plan" => {
            let path = &args[2];
            let contract = match load_contract(path) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("{}", err);
                    return ExitCode::FAILURE;
                }
            };
            match SocketBusPlanner::plan(&contract) {
                Ok(plan) => {
                    println!("{}", serde_json::to_string_pretty(&plan).unwrap());
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    let report = json!({
                        "ok": false,
                        "space_id": contract.space_id,
                        "error": err.to_string(),
                        "violation": err,
                    });
                    eprintln!("{}", serde_json::to_string_pretty(&report).unwrap());
                    ExitCode::FAILURE
                }
            }
        }
        "sample-manifest" => {
            let space_id = &args[2];
            let sample = SpaceMembraneContract::canonical_sample(space_id);
            println!("{}", serde_json::to_string_pretty(&sample).unwrap());
            ExitCode::SUCCESS
        }
        _ => {
            print_usage();
            ExitCode::from(2)
        }
    }
}
