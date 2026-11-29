//! PodMesh `membrane-init` — Pure Membrane & Framekernel Supervisor (`v2.5.3`)
//!
//! Enforces the three core constitutional laws of PodMesh `v2.5.x` × Shaper OS, hardened
//! per the Council of 4 Global Constellation Verdict (`v2.5.3`):
//! - **Law 26 (`PureMembraneValidator` & `NetworkIsolationPolicy`)**: Pure Membrane (`< 150 MiB`),
//!   zero business runtimes or databases in the outer membrane, and complete Zero-Internal-IP &
//!   IPC lockdown (`allow_af_inet: false`, `allow_af_inet6: false`, `allow_af_packet: false`,
//!   `allow_af_vsock: false`, `forbid_io_uring_setup: true` to block `IORING_OP_SOCKET` seccomp
//!   bypasses, `forbid_abstract_unix_sockets: true` to block `@*` namespace escapes,
//!   `forbid_scm_rights_passing: true` across non-adjacent organelles, and `/proc` `hidepid=invisible`).
//! - **Law 27 (`SocketBusPlanner` & `TrampolineStage`)**: `1 Organelle = 1 Socket = 1 Contract`
//!   over `/run/shaper/<unit>.sock` (`0660`), deterministic `LISTEN_FDS` pre-creation plan by PID 1
//!   (`membrane-init`), isolated `ScopedSocketMountView` mount views, and a `#![forbid(unsafe_code)]`
//!   two-stage **Safe Re-Exec Trampoline** (`--stage pid1` -> `--stage organelle --unit <name> --plan-hash <hash>`)
//!   that avoids `unsafe` `CommandExt::pre_exec` hooks after `fork()`.
//!   Note: `SocketBusPlanner::plan` and `--stage pid1` / `--stage organelle` perform deterministic
//!   declarative plan generation and hash verification, whereas `inspect_linux_proc_attestation`
//!   (`--stage attest --pid <pid>`) performs live Linux `/proc/<pid>` kernel state inspection.
//! - **Law 28 (`StorageTripartitionLayout` & `ForkOnAlertPolicy`)**: Mandatory 3-Tier Storage
//!   Tripartition (`Tier 0: CODE` read-only `< 20 MiB`, `Tier 1: SOURCE CAS & DB` with
//!   `@space_{id}_mariadb` `nodatacow`, `@space_{id}_ged_cas` BLAKE3 CAS with O(1) Zero-Transit
//!   backup, and `MlsDisk` AEAD for `funit-vault`, and `Tier 2: DERIVED CACHE` with `nosav/cache/`
//!   and `@space_{id}_ged_qdrant` strictly marked `excluded_from_backup: true`), plus
//!   `RuntimeExecutor` capability verification and fail-closed `PostExecAttestation` via live
//!   `/proc/<pid>/mountinfo`, `/proc/<pid>/status`, `/proc/<pid>/fd`, and cgroup v2 `memory.max`
//!   inspection (`inspect_linux_proc_attestation`).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;

/// Canonical schema identifier for `v2.5.3` Space Membrane Contracts.
pub const MEMBRANE_CONTRACT_SCHEMA: &str = "podmesh-membrane-contract/2.5";

/// Maximum outer membrane RAM footprint (`150 MiB`) permitted by Law 26.
pub const MAX_PURE_MEMBRANE_RAM_MIB: u32 = 150;

/// Maximum `Tier 0 (CODE)` immutable layer budget (`20 MiB`) permitted by Law 28.
pub const MAX_TIER0_CODE_BYTES: u64 = 20 * 1024 * 1024;

/// Required POSIX file mode (`0660`) for every `/run/shaper/<unit>.sock` endpoint under Law 27.
pub const CANONICAL_SOCKET_MODE: u16 = 0o660;

/// Standard `systemd` / `membrane-init` starting file descriptor (`3`) for `LISTEN_FDS` socket activation.
pub const SD_LISTEN_FDS_START: i32 = 3;

/// Default hard quarantine ceiling (`5 GiB`) for Kerckhoffs-compliant `Fork-on-Alert` CoW branches.
pub const DEFAULT_MAX_QUARANTINE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Canonical binary path of `podmesh-membrane-init` inside the Space membrane.
pub const MEMBRANE_INIT_BINARY_PATH: &str = "/sbin/podmesh-membrane-init";

/// Default trusted supervisor per-organelle physical RSS ceiling (`512 MiB`).
pub const DEFAULT_ORGANELLE_MEMORY_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// SHAPER Framekernel `ShaperCapMask::LOCKED` bit (`1 << 0`).
pub const SHAPER_CAP_LOCKED: u64 = 1 << 0;
/// SHAPER Framekernel `ShaperCapMask::FORBID_AF_INET` bit (`1 << 1`).
pub const SHAPER_CAP_FORBID_AF_INET: u64 = 1 << 1;
/// SHAPER Framekernel `ShaperCapMask::FORBID_AF_VSOCK` bit (`1 << 2`).
pub const SHAPER_CAP_FORBID_AF_VSOCK: u64 = 1 << 2;
/// SHAPER Framekernel `ShaperCapMask::FORBID_ABSTRACT_UNIX` bit (`1 << 3`).
pub const SHAPER_CAP_FORBID_ABSTRACT_UNIX: u64 = 1 << 3;
/// SHAPER Framekernel `ShaperCapMask::FORBID_SCM_RIGHTS` bit (`1 << 4`).
pub const SHAPER_CAP_FORBID_SCM_RIGHTS: u64 = 1 << 4;
/// SHAPER Framekernel `ShaperCapMask::HIDE_SIBLING_PROC` bit (`1 << 5`).
pub const SHAPER_CAP_HIDE_SIBLING_PROC: u64 = 1 << 5;

/// Computes the exact required `ShaperCapMask` bitmask for a `NetworkIsolationPolicy` on `shaper-framekernel`.
pub fn required_shaper_cap_mask(policy: &NetworkIsolationPolicy) -> u64 {
    let mut mask = SHAPER_CAP_LOCKED;
    if !policy.allow_af_inet || !policy.allow_af_inet6 {
        mask |= SHAPER_CAP_FORBID_AF_INET;
    }
    if !policy.allow_af_vsock {
        mask |= SHAPER_CAP_FORBID_AF_VSOCK;
    }
    if policy.forbid_abstract_unix_sockets {
        mask |= SHAPER_CAP_FORBID_ABSTRACT_UNIX;
    }
    if policy.forbid_scm_rights_passing {
        mask |= SHAPER_CAP_FORBID_SCM_RIGHTS;
    }
    if policy.hide_proc_pid_root {
        mask |= SHAPER_CAP_HIDE_SIBLING_PROC;
    }
    mask
}

/// Sovereign execution shapes supported by PodMesh `v2.5.x`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionShape {
    /// Shared host kernel Linux container (`lxc`).
    Lxc,
    /// Nested rootless Podman inside an outer container (`nested`).
    Nested,
    /// Dedicated 100% Safe Rust Framekernel KVM guest (`framekernel` — Asterinas profile v2).
    Framekernel,
}

impl ExecutionShape {
    /// Returns the canonical lowercase identifier for the execution shape.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lxc => "lxc",
            Self::Nested => "nested",
            Self::Framekernel => "framekernel",
        }
    }

    /// Returns `true` when the execution shape provides Ring-0 memory safety via a Safe Rust Framekernel.
    pub fn is_ring0_safe_rust(self) -> bool {
        matches!(self, Self::Framekernel)
    }

    /// Returns the number of semantic containment depths enforced by the shape.
    pub fn containment_depths(self) -> u8 {
        match self {
            Self::Lxc => 2,
            Self::Nested => 3,
            Self::Framekernel => 4,
        }
    }
}

impl fmt::Display for ExecutionShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Functional classification of an organelle inside a Space membrane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganelleRole {
    /// Constitutional Stem Cell unit (`funit-vault`, `funit-logger`, `funit-queue`, `funit-maestro`, `funit-cognition-bridge`).
    StemCell,
    /// Pure Rust domain business star (`*-engine`).
    BusinessEngine,
    /// Space-local relational persistence engine (`mariadbd`).
    Database,
    /// Reactive frontend web server (`*-web` using `univ-webapp-core` React 19 + Tailwind 4).
    WebGateway,
    /// Dedicated edge ingress reverse-proxy organelle (`funit-ingress`).
    IngressGateway,
}

/// Complete Law 26 & Council `v2.5.1` network and IPC syscall lockdown policy for an organelle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkIsolationPolicy {
    /// Permits `AF_INET` IPv4 sockets (strictly `false` for internal organelles).
    pub allow_af_inet: bool,
    /// Permits `AF_INET6` IPv6 sockets (strictly `false` for internal organelles).
    pub allow_af_inet6: bool,
    /// Permits `AF_PACKET` raw L2 packet sockets (strictly `false` for all organelles).
    pub allow_af_packet: bool,
    /// Permits `AF_VSOCK` hypervisor sockets (strictly `false` for Depth 2 organelles; reserved for PID 1 `membrane-init`).
    pub allow_af_vsock: bool,
    /// Blocks `io_uring_setup` / `io_uring_enter` to prevent `IORING_OP_SOCKET` seccomp filter bypasses.
    pub forbid_io_uring_setup: bool,
    /// Blocks abstract UNIX domain sockets (`sun_path[0] == '\0'`, `@*`) that bypass `/run/shaper` mount namespaces.
    pub forbid_abstract_unix_sockets: bool,
    /// Blocks `SCM_RIGHTS` file-descriptor passing over UNIX sockets to prevent socket-handle smuggling across non-adjacent organelles.
    pub forbid_scm_rights_passing: bool,
    /// Enforces `hidepid=invisible` / `subset=pid` on `/proc` to prevent `/proc/<pid>/root/run/shaper/*` cross-organelle traversal.
    pub hide_proc_pid_root: bool,
}

impl NetworkIsolationPolicy {
    /// Canonical hardened lockdown policy for an internal organelle (`allow_af_inet: false`).
    pub fn canonical_internal() -> Self {
        Self {
            allow_af_inet: false,
            allow_af_inet6: false,
            allow_af_packet: false,
            allow_af_vsock: false,
            forbid_io_uring_setup: true,
            forbid_abstract_unix_sockets: true,
            forbid_scm_rights_passing: true,
            hide_proc_pid_root: true,
        }
    }

    /// Canonical hardened policy for an external ingress/web gateway organelle (`allow_af_inet: true`).
    pub fn canonical_gateway(allow_af_inet: bool) -> Self {
        Self {
            allow_af_inet,
            allow_af_inet6: allow_af_inet,
            allow_af_packet: false,
            allow_af_vsock: false,
            forbid_io_uring_setup: true,
            forbid_abstract_unix_sockets: true,
            forbid_scm_rights_passing: true,
            hide_proc_pid_root: true,
        }
    }
}

/// Specification of a single isolated organelle (`shaper-funit-*` or domain unit) inside the Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrganelleSpec {
    /// Canonical organelle unit name (e.g., `"funit-vault"`, `"compta-engine"`, `"compta-web"`).
    pub name: String,
    /// Functional role of the organelle in the Space topology.
    pub role: OrganelleRole,
    /// Single listening UNIX domain socket path (`/run/shaper/<name>.sock`).
    pub listen_socket: String,
    /// Octal permission mode of the listening socket (must be `0o660` / `432` decimal).
    pub socket_mode: u16,
    /// Whether `AF_INET` / `AF_INET6` sockets are permitted in this organelle's syscall dispatch table.
    pub allow_af_inet: bool,
    /// Explicit directional list of target organelle names this unit is authorized to call over `/run/shaper/`.
    pub allowed_targets: Vec<String>,
    /// Optional explicit Law 26 `v2.5.1` network and IPC syscall lockdown override.
    /// When omitted (`None`), `effective_network_policy()` derives the canonical hardened policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_isolation: Option<NetworkIsolationPolicy>,
    /// Optional explicit finite physical memory ceiling (`memory.max` in bytes) for this organelle.
    /// When omitted (`None`), `effective_memory_max_bytes()` defaults to `DEFAULT_ORGANELLE_MEMORY_MAX_BYTES` (`512 MiB`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_max_bytes: Option<u64>,
}

impl OrganelleSpec {
    /// Resolves the trusted supervisor physical memory ceiling (`memory.max`) for this organelle.
    pub fn effective_memory_max_bytes(&self) -> u64 {
        self.memory_max_bytes
            .unwrap_or(DEFAULT_ORGANELLE_MEMORY_MAX_BYTES)
    }
    /// Returns `true` if this organelle is an internal unit that must never hold `AF_INET*` capabilities under Law 26.
    ///
    /// Both the declared role and canonical unit naming conventions are checked so a misconfigured
    /// role cannot bypass the Zero-Internal-IP invariant.
    pub fn is_internal_only(&self) -> bool {
        let name = self.name.as_str();
        let named_internal = matches!(
            name,
            "funit-vault"
                | "funit-logger"
                | "funit-queue"
                | "funit-maestro"
                | "funit-cognition-bridge"
                | "mariadbd"
        ) || name.ends_with("-engine");

        let named_gateway = name == "funit-ingress" || name.ends_with("-web");

        if named_internal {
            return true;
        }
        if named_gateway {
            return matches!(
                self.role,
                OrganelleRole::StemCell | OrganelleRole::BusinessEngine | OrganelleRole::Database
            );
        }

        !matches!(
            self.role,
            OrganelleRole::WebGateway | OrganelleRole::IngressGateway
        )
    }

    /// Returns `true` if this organelle is an external-facing web or ingress gateway (`*-web` or `funit-ingress`).
    pub fn is_external_gateway(&self) -> bool {
        matches!(
            self.role,
            OrganelleRole::WebGateway | OrganelleRole::IngressGateway
        ) || self.name == "funit-ingress"
            || self.name.ends_with("-web")
    }

    /// Resolves the effective `NetworkIsolationPolicy` for this organelle.
    pub fn effective_network_policy(&self) -> NetworkIsolationPolicy {
        if let Some(ref policy) = self.network_isolation {
            let mut resolved = policy.clone();
            if self.allow_af_inet {
                resolved.allow_af_inet = true;
            }
            resolved
        } else if self.is_internal_only() {
            let mut pol = NetworkIsolationPolicy::canonical_internal();
            pol.allow_af_inet = self.allow_af_inet;
            pol
        } else {
            NetworkIsolationPolicy::canonical_gateway(self.allow_af_inet)
        }
    }
}

/// Two-stage Safe Re-Exec Trampoline execution mode (`v2.5.1`).
///
/// Because `#![forbid(unsafe_code)]` forbids `unsafe` `CommandExt::pre_exec` closures between
/// `fork()` and `execve()`, `membrane-init` operates as a two-stage binary:
/// 1. `TrampolineStage::Pid1`: Runs as PID 1, validates the contract, pre-binds all `/run/shaper/<unit>.sock`
///    descriptors, and spawns single-threaded child trampoline invocations.
/// 2. `TrampolineStage::Organelle`: Runs in a fresh single-threaded child process for `--unit <name>`,
///    verifies `--plan-hash`, maps its assigned socket to `FD 3` (`LISTEN_FDS=1`), closes all sibling
///    listening FDs, configures its private `/run/shaper` mount view and seccomp/capability policy,
///    and execs `/usr/libexec/shaper/<unit>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum TrampolineStage {
    /// Outer membrane PID 1 supervisor stage (`--stage pid1`).
    Pid1,
    /// Per-organelle single-threaded isolation trampoline stage (`--stage organelle --unit <unit> --plan-hash <plan_hash>`).
    Organelle {
        /// Target organelle unit name.
        unit: String,
        /// Expected `SHA-256` digest of the compiled `SpaceMembraneContract`.
        plan_hash: String,
    },
}

/// Deterministic specification of the Stage 2 trampoline invocation spawned by PID 1 for an organelle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrampolineInvocation {
    /// Trampoline stage (`Organelle`).
    pub stage: TrampolineStage,
    /// Organelle unit name.
    pub organelle: String,
    /// Expected `SHA-256` contract digest verified before privilege drop.
    pub plan_hash: String,
    /// Path to the `podmesh-membrane-init` trampoline binary (`/sbin/podmesh-membrane-init`).
    pub trampoline_binary: String,
    /// Exact CLI arguments passed to the Stage 2 trampoline process.
    pub trampoline_args: Vec<String>,
    /// Final organelle binary executed after mount/seccomp isolation (`/usr/libexec/shaper/<unit>`).
    pub target_binary: String,
    /// Pre-allocated socket descriptor number in PID 1.
    pub inherited_pid1_fd: i32,
    /// Mapped socket descriptor in the child process (`3` = `SD_LISTEN_FDS_START`).
    pub mapped_listen_fd: i32,
    /// All sibling PID 1 listening FDs that MUST be closed in Stage 2 before `execve` so no peer socket handle leaks.
    pub closed_sibling_fds: Vec<i32>,
    /// Deterministic environment variables injected into the organelle (`LISTEN_FDS=1`, `SHAPER_UNIT`, etc.).
    pub env_vars: BTreeMap<String, String>,
}

/// Kernel or Framekernel isolation primitives required by a `RuntimeExecutorProfile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePrimitive {
    /// Linux `unshare(CLONE_NEWNS)` + `pivot_root` private mount namespace.
    LinuxMountNamespace,
    /// Linux `unshare(CLONE_NEWNET)` network namespace isolation.
    LinuxNetNamespace,
    /// Linux `PR_SET_NO_NEW_PRIVS` + `SECCOMP_SET_MODE_FILTER` BPF syscall filter.
    LinuxSeccompBpf,
    /// Linux cgroup v2 (`memory.max`, `pids.max`) resource enforcement.
    LinuxCgroupV2,
    /// Linux `unshare(CLONE_NEWUSER)` unprivileged user namespace (required by `Nested`).
    LinuxUserNamespace,
    /// Asterinas Framekernel `ostd` hardware MMU (`CR3`) address-space isolation.
    FramekernelOstdMmu,
    /// Asterinas Framekernel `#![deny(unsafe_code)]` capability syscall dispatch table filter.
    FramekernelSyscallTableFilter,
    /// Asterinas `MlsDisk` 5-layer AEAD + Merkle authenticated block store.
    FramekernelMlsDiskAead,
    /// Asterinas `virtio-vsock` (`AF_VSOCK`) host handshake channel for PID 1.
    FramekernelVirtioVsockBridge,
}

/// Shape-specific `RuntimeExecutor` profile mapping declarative membrane plans to kernel/hypervisor primitives (`v2.5.1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeExecutorProfile {
    /// Target execution shape (`lxc`, `nested`, or `framekernel`).
    pub shape: ExecutionShape,
    /// Executor implementation name (`"LinuxLxcExecutor"`, `"LinuxNestedExecutor"`, or `"AsterinasFramekernelExecutor"`).
    pub executor_name: String,
    /// Mandatory isolation primitives required before any organelle may be spawned (fails closed if any is absent).
    pub required_primitives: Vec<RuntimePrimitive>,
    /// Enforces post-`execve` runtime attestation before marking the organelle ready.
    pub post_exec_attestation_required: bool,
}

impl RuntimeExecutorProfile {
    /// Returns the canonical `RuntimeExecutorProfile` for `shape`.
    pub fn for_shape(shape: ExecutionShape) -> Self {
        match shape {
            ExecutionShape::Lxc => Self {
                shape,
                executor_name: "LinuxLxcExecutor".to_string(),
                required_primitives: vec![
                    RuntimePrimitive::LinuxMountNamespace,
                    RuntimePrimitive::LinuxNetNamespace,
                    RuntimePrimitive::LinuxSeccompBpf,
                    RuntimePrimitive::LinuxCgroupV2,
                ],
                post_exec_attestation_required: true,
            },
            ExecutionShape::Nested => Self {
                shape,
                executor_name: "LinuxNestedExecutor".to_string(),
                required_primitives: vec![
                    RuntimePrimitive::LinuxUserNamespace,
                    RuntimePrimitive::LinuxMountNamespace,
                    RuntimePrimitive::LinuxNetNamespace,
                    RuntimePrimitive::LinuxSeccompBpf,
                    RuntimePrimitive::LinuxCgroupV2,
                ],
                post_exec_attestation_required: true,
            },
            ExecutionShape::Framekernel => Self {
                shape,
                executor_name: "AsterinasFramekernelExecutor".to_string(),
                required_primitives: vec![
                    RuntimePrimitive::FramekernelOstdMmu,
                    RuntimePrimitive::FramekernelSyscallTableFilter,
                    RuntimePrimitive::FramekernelMlsDiskAead,
                    RuntimePrimitive::FramekernelVirtioVsockBridge,
                ],
                post_exec_attestation_required: true,
            },
        }
    }

    /// Verifies that the host or Framekernel guest provides all required isolation primitives for this shape.
    ///
    /// Fails closed with `PureMembraneError::UnsupportedRuntimePrimitive` if any required primitive is missing.
    pub fn verify_host_capabilities(
        &self,
        available: &BTreeSet<RuntimePrimitive>,
    ) -> Result<(), PureMembraneError> {
        for req in &self.required_primitives {
            if !available.contains(req) {
                return Err(PureMembraneError::UnsupportedRuntimePrimitive {
                    shape: self.shape,
                    missing_primitive: *req,
                });
            }
        }
        Ok(())
    }
}

/// Kernel-observed state of the organelle's cgroup v2 `memory.max` quota file (`v2.5.3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CgroupMemoryQuotaState {
    /// Concrete finite positive byte limit (`1 <= bytes < u64::MAX`) read from `memory.max`.
    Finite,
    /// Explicit `"max"` string observed in `memory.max` (unbounded; rejected by fail-closed attestation).
    UnlimitedMax,
    /// Organelle resides in the root cgroup (`0::/`) where no `memory.max` quota applies.
    RootCgroupUnbounded,
    /// `/proc/<pid>/cgroup` or `<cgroup_root>/<slice>/memory.max` was missing or unreadable.
    MissingOrUnreadable,
    /// `memory.max` contained `0`, `u64::MAX`, or non-numeric garbage.
    Malformed,
}

/// Observed runtime state of an organelle immediately after Stage 2 trampoline `execve` (`v2.5.1`).
///
/// Inspected by PID 1 via `/proc/<pid>/mountinfo`, `/proc/<pid>/status`, `/proc/<pid>/fd`, and cgroup v2
/// `memory.max` (or Asterinas Framekernel task introspection) to guarantee the active kernel state matches
/// the compiled `MembraneActivationPlan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostExecAttestation {
    /// Organelle unit name being attested.
    pub organelle: String,
    /// `SHAPER_PLAN_HASH` observed in the child organelle's attested environment.
    pub observed_plan_hash: String,
    /// Socket paths physically observed in the child organelle's `/run/shaper` mount namespace.
    pub observed_mounted_sockets: Vec<String>,
    /// Whether seccomp BPF (`SECCOMP_MODE_FILTER`) or Framekernel syscall table filtering is active.
    pub seccomp_filter_active: bool,
    /// Whether `io_uring_setup` (`IORING_OP_SOCKET`) is blocked for this organelle.
    pub io_uring_blocked: bool,
    /// Whether abstract UNIX domain sockets (`@*`) are blocked for this organelle.
    pub abstract_unix_blocked: bool,
    /// Active `memory.max` limit in bytes observed on the organelle's cgroup / task quota.
    pub memory_max_bytes: u64,
    /// Expected maximum memory ceiling in bytes from trusted supervisor policy.
    pub expected_memory_max_bytes: u64,
    /// Explicit classification of the kernel `memory.max` observation (`Finite` vs unbounded/missing/malformed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup_memory_max_state: Option<CgroupMemoryQuotaState>,
    /// Open file descriptors observed in `/proc/<pid>/fd` at the attestation barrier (must only be `0, 1, 2, 3`).
    pub open_fds: Vec<i32>,
    /// Optional thread-group aggregated `ShaperCapMask` observed across `/proc/<pid>/task/*/status` on Framekernel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shaper_cap_mask: Option<u64>,
    /// Optional observed UID (`0` if any real/effective/saved/fs UID across any thread is `0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_uid: Option<u32>,
    /// Optional bitwise OR of permitted and effective Linux capability sets across all threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_caps: Option<u64>,
    /// Optional number of thread status records inspected under `/proc/<pid>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_count_attested: Option<usize>,
    /// Optional `SHAPER_ORGANELLE_UNIT` observed in `/proc/<pid>/environ` for comparison against supervisor `organelle`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_env_unit: Option<String>,
    /// Optional socket paths physically visible in `<root>/run/shaper` across all threads, verified separately from `mountinfo` without unioning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_visible_sockets: Option<Vec<String>>,
    /// Optional `sockfs` inode number (`socket:[<ino>]`) observed on `SD_LISTEN_FDS_START` (`FD 3`) across all threads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_listen_socket_ino: Option<u64>,
    /// Optional supervisor-authorized `sockfs` inode number (`socket:[<ino>]`) required on `SD_LISTEN_FDS_START` (`FD 3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_listen_socket_ino: Option<u64>,
    /// Whether all open standard stream descriptors (`FD 0..=2`) across all threads were verified against `/dev/null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standard_streams_null_verified: Option<bool>,
    /// Whether `cwd` and `root` across `/proc/<pid>` and every `/proc/<pid>/task/<tid>` were verified to match canonical `/` and active root `(st_dev, st_ino)` without masked-directory retention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd_root_verified: Option<bool>,
}

/// Law 28 `Tier 0 (CODE)`: Read-only immutable OCI / EROFS / OverlayFS `lowerdir` layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier0CodeSpec {
    /// Mount driver (`"erofs"`, `"overlayfs-lowerdir"`, or `"oci-ro"`).
    pub driver: String,
    /// Mount path inside the membrane (`/usr/share/shaper/code` or organelle rootfs `lowerdir`).
    pub mount_path: String,
    /// Total uncompressed code and static binary footprint in bytes (must be `< 20 MiB`).
    pub code_size_bytes: u64,
    /// Must always be `true` under Law 28 (`Tier 0` is strictly immutable).
    pub read_only: bool,
    /// Immutable image digest (`BLAKE3` hex digest).
    pub image_blake3: String,
}

/// Law 28 `Tier 1 (SOURCE CAS & DB)`: Irreplaceable transactional state and content-addressed media.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier1SourceSpec {
    /// Dedicated MariaDB subvolume name (`@space_{id}_mariadb`).
    pub mariadb_subvolume: String,
    /// Must be `true` for `@space_{id}_mariadb` to prevent CoW fragmentation on relational journals.
    pub mariadb_nodatacow: bool,
    /// Dedicated Content-Addressed Storage subvolume name (`@space_{id}_ged_cas`).
    pub ged_cas_subvolume: String,
    /// Disk hashing algorithm for CAS chunks (must be `"BLAKE3"` per INV-6).
    pub cas_hash_algorithm: String,
    /// Enables O(1) Zero-Transit incremental backup on `@space_{id}_ged_cas`.
    pub zero_transit_backup: bool,
    /// Enables `MlsDisk` AEAD authenticated encryption block device for `funit-vault`.
    pub mlsdisk_vault_aead: bool,
    /// Path to the `MlsDisk` encrypted backing store inside the membrane.
    pub vault_device_path: String,
}

/// Law 28 `Tier 2 (DERIVED CACHE)`: Regenerable caches and vector indices, strictly excluded from backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier2DerivedCacheSpec {
    /// Ephemeral cache mount path (must be or end with `"nosav/cache/"`).
    pub cache_mount_path: String,
    /// Reconstructible vector index subvolume (`@space_{id}_ged_qdrant`).
    pub qdrant_subvolume: String,
    /// Must be `true`: derived cache and vector index are never included in Git or PMBS backups.
    pub excluded_from_backup: bool,
    /// Indicates that the Qdrant vector index can be deterministically rebuilt from Tier 1 CAS + MariaDB.
    pub reconstructible: bool,
}

/// Law 28 3-Tier Storage Tripartition layout for a Space membrane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageTripartitionLayout {
    /// `Tier 0 (CODE)`: Read-only immutable code layer (`< 20 MiB`).
    pub tier0_code: Tier0CodeSpec,
    /// `Tier 1 (SOURCE CAS & DB)`: `@space_{id}_mariadb`, `@space_{id}_ged_cas`, and `MlsDisk` AEAD vault.
    pub tier1_source: Tier1SourceSpec,
    /// `Tier 2 (DERIVED CACHE)`: `nosav/cache/` + `@space_{id}_ged_qdrant` (`excluded_from_backup: true`).
    pub tier2_derived_cache: Tier2DerivedCacheSpec,
}

/// Kerckhoffs-compliant `"Fork-on-Alert"` active anti-ransomware defense policy passed to `MeshFS`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForkOnAlertPolicy {
    /// Must be `true` on canonical `v2.5.x` Spaces.
    pub enabled: bool,
    /// Hard ceiling quota in bytes for the disposable CoW quarantine subvolume (`@space_{id}_quarantine_{session}`).
    pub max_quarantine_bytes: u64,
    /// Secret reference in `funit-vault` used to seed dynamic canary documents (`bilan_2025.xlsx`, etc.).
    pub canary_seed_ref: String,
    /// Maximum allowed delta-entropy spike ($\Delta H(X)$) on in-place file updates before branching quarantine.
    pub delta_entropy_threshold: f64,
    /// Maximum artificial tarpit delay in milliseconds applied to a quarantined writer stream.
    pub max_tarpit_ms: u64,
}

/// Complete declarative contract for a PodMesh `v2.5.1` Space Membrane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpaceMembraneContract {
    /// Contract schema identifier (`"podmesh-membrane-contract/2.5"`).
    pub schema_version: String,
    /// Unique Space identifier (e.g., `"compta"`, `"rh"`, `"ged"`).
    pub space_id: String,
    /// Execution shape (`lxc`, `nested`, or `framekernel`).
    pub shape: ExecutionShape,
    /// Base outer membrane RAM budget in MiB (`<= 150 MiB` per Law 26).
    pub membrane_ram_budget_mib: u32,
    /// Processes permitted directly in the Depth 1 outer membrane (only `membrane-init` allowed).
    pub outer_membrane_processes: Vec<String>,
    /// Isolated Depth 2 organelles belonging to this Space.
    pub organelles: Vec<OrganelleSpec>,
    /// Law 28 3-Tier Storage Tripartition specification.
    pub storage: StorageTripartitionLayout,
    /// Kerckhoffs-compliant `Fork-on-Alert` storage defense policy.
    pub fork_on_alert: ForkOnAlertPolicy,
}

impl SpaceMembraneContract {
    /// Generates a canonical `v2.5.1` Space Membrane Contract (`shape: framekernel`) for `space_id`.
    pub fn canonical_sample(space_id: &str) -> Self {
        let sanitized = space_id.trim().replace('-', "_");
        let engine_name = format!("{}-engine", space_id.trim());
        let web_name = format!("{}-web", space_id.trim());

        Self {
            schema_version: MEMBRANE_CONTRACT_SCHEMA.to_string(),
            space_id: space_id.trim().to_string(),
            shape: ExecutionShape::Framekernel,
            membrane_ram_budget_mib: 64,
            outer_membrane_processes: vec!["membrane-init".to_string()],
            organelles: vec![
                OrganelleSpec {
                    name: "funit-vault".to_string(),
                    role: OrganelleRole::StemCell,
                    listen_socket: "/run/shaper/funit-vault.sock".to_string(),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: false,
                    allowed_targets: vec!["funit-logger".to_string()],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
                    memory_max_bytes: None,
                },
                OrganelleSpec {
                    name: "funit-logger".to_string(),
                    role: OrganelleRole::StemCell,
                    listen_socket: "/run/shaper/funit-logger.sock".to_string(),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: false,
                    allowed_targets: vec![],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
                    memory_max_bytes: None,
                },
                OrganelleSpec {
                    name: "funit-queue".to_string(),
                    role: OrganelleRole::StemCell,
                    listen_socket: "/run/shaper/funit-queue.sock".to_string(),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: false,
                    allowed_targets: vec!["funit-logger".to_string()],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
                    memory_max_bytes: None,
                },
                OrganelleSpec {
                    name: "funit-maestro".to_string(),
                    role: OrganelleRole::StemCell,
                    listen_socket: "/run/shaper/funit-maestro.sock".to_string(),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: false,
                    allowed_targets: vec![
                        "funit-vault".to_string(),
                        "funit-logger".to_string(),
                        "funit-queue".to_string(),
                        "funit-cognition-bridge".to_string(),
                        engine_name.clone(),
                    ],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
                    memory_max_bytes: None,
                },
                OrganelleSpec {
                    name: "funit-cognition-bridge".to_string(),
                    role: OrganelleRole::StemCell,
                    listen_socket: "/run/shaper/funit-cognition-bridge.sock".to_string(),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: false,
                    allowed_targets: vec!["funit-logger".to_string(), "funit-queue".to_string()],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
                    memory_max_bytes: None,
                },
                OrganelleSpec {
                    name: "mariadbd".to_string(),
                    role: OrganelleRole::Database,
                    listen_socket: "/run/shaper/mariadbd.sock".to_string(),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: false,
                    allowed_targets: vec!["funit-logger".to_string()],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
                    memory_max_bytes: None,
                },
                OrganelleSpec {
                    name: engine_name.clone(),
                    role: OrganelleRole::BusinessEngine,
                    listen_socket: format!("/run/shaper/{}.sock", engine_name),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: false,
                    allowed_targets: vec![
                        "funit-vault".to_string(),
                        "funit-logger".to_string(),
                        "funit-queue".to_string(),
                        "funit-cognition-bridge".to_string(),
                        "mariadbd".to_string(),
                    ],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
                    memory_max_bytes: None,
                },
                OrganelleSpec {
                    name: web_name.clone(),
                    role: OrganelleRole::WebGateway,
                    listen_socket: format!("/run/shaper/{}.sock", web_name),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: true,
                    allowed_targets: vec![engine_name, "funit-logger".to_string()],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_gateway(true)),
                    memory_max_bytes: None,
                },
                OrganelleSpec {
                    name: "funit-ingress".to_string(),
                    role: OrganelleRole::IngressGateway,
                    listen_socket: "/run/shaper/funit-ingress.sock".to_string(),
                    socket_mode: CANONICAL_SOCKET_MODE,
                    allow_af_inet: true,
                    allowed_targets: vec![web_name, "funit-logger".to_string()],
                    network_isolation: Some(NetworkIsolationPolicy::canonical_gateway(true)),
                    memory_max_bytes: None,
                },
            ],
            storage: StorageTripartitionLayout {
                tier0_code: Tier0CodeSpec {
                    driver: "erofs+overlayfs".to_string(),
                    mount_path: "/usr/share/shaper/code".to_string(),
                    code_size_bytes: 12 * 1024 * 1024,
                    read_only: true,
                    image_blake3:
                        "b3:8f4e2a1c9d0b7e6f5a4c3b2d1e0f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f"
                            .to_string(),
                },
                tier1_source: Tier1SourceSpec {
                    mariadb_subvolume: format!("@space_{}_mariadb", sanitized),
                    mariadb_nodatacow: true,
                    ged_cas_subvolume: format!("@space_{}_ged_cas", sanitized),
                    cas_hash_algorithm: "BLAKE3".to_string(),
                    zero_transit_backup: true,
                    mlsdisk_vault_aead: true,
                    vault_device_path: "/dev/mlsdisk/funit-vault".to_string(),
                },
                tier2_derived_cache: Tier2DerivedCacheSpec {
                    cache_mount_path: "/var/cache/shaper/nosav/cache/".to_string(),
                    qdrant_subvolume: format!("@space_{}_ged_qdrant", sanitized),
                    excluded_from_backup: true,
                    reconstructible: true,
                },
            },
            fork_on_alert: ForkOnAlertPolicy {
                enabled: true,
                max_quarantine_bytes: DEFAULT_MAX_QUARANTINE_BYTES,
                canary_seed_ref: format!("funit-vault://spaces/{}/canary-seed", space_id.trim()),
                delta_entropy_threshold: 1.75,
                max_tarpit_ms: 1500,
            },
        }
    }

    /// Computes the canonical `SHA-256` protocol digest of the contract (`INV-6`).
    pub fn sha256_digest(&self) -> String {
        let serialized =
            serde_json::to_vec(self).expect("SpaceMembraneContract JSON serialization is infallible");
        let mut hasher = Sha256::new();
        hasher.update(&serialized);
        let bytes = hasher.finalize();
        let mut hex_out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut hex_out, "{:02x}", b);
        }
        hex_out
    }
}

/// Constitutional validation and runtime attestation errors emitted by `membrane-init` (Laws 26, 27, 28 & `v2.5.1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PureMembraneError {
    /// Space identifier is empty.
    EmptySpaceId,
    /// Outer membrane RAM budget exceeds the 150 MiB Pure Membrane ceiling (Law 26).
    MembraneRamBudgetExceeded {
        requested_mib: u32,
        max_allowed_mib: u32,
    },
    /// A business engine, web server, or database was declared in the outer membrane outside an isolated `OrganelleSpec` (Law 26).
    ImpureOuterMembraneProcess { process: String },
    /// No organelles were declared in the Space contract.
    EmptyOrganelleSet,
    /// Duplicate organelle unit name detected.
    DuplicateOrganelle { organelle: String },
    /// An internal organelle (`funit-vault`, `mariadbd`, `*-engine`, etc.) requested `AF_INET`, `AF_INET6`, `AF_PACKET`, or `AF_VSOCK` (Law 26 Zero-Internal-IP Invariant).
    ForbiddenInternalNetwork { organelle: String },
    /// An organelle left `io_uring_setup` (`IORING_OP_SOCKET`) enabled, permitting seccomp socket bypasses (`v2.5.1`).
    IoUringSocketBypassForbidden { organelle: String },
    /// An organelle permitted abstract UNIX domain sockets (`@*`), permitting mount-namespace bypasses (`v2.5.1`).
    AbstractUnixSocketForbidden { organelle: String },
    /// An organelle permitted unrestricted `SCM_RIGHTS` file-descriptor passing or `/proc/<pid>/root` visibility (`v2.5.1`).
    ScmRightsSmugglingForbidden { organelle: String },
    /// An organelle's listening socket path or permissions violate the Law 27 Single Seam contract (`/run/shaper/<unit>.sock`, mode `0660`).
    InvalidSingleSeamSocket {
        organelle: String,
        socket_path: String,
        socket_mode: u16,
    },
    /// An organelle referenced an unknown target in `allowed_targets` or targeted itself.
    InvalidSocketTarget { organelle: String, target: String },
    /// An external gateway (`*-web` or `funit-ingress`) attempted to declare a direct capability edge to a sensitive internal unit (`funit-vault` or `mariadbd`).
    ForbiddenCapabilityEdge { from: String, to: String },
    /// `Tier 0 (CODE)` violates the `< 20 MiB` budget or is not mounted read-only (Law 28).
    InvalidTier0CodeLayer {
        code_size_bytes: u64,
        read_only: bool,
    },
    /// `Tier 1 (SOURCE CAS & DB)` violates `@space_{id}_mariadb` `nodatacow`, `@space_{id}_ged_cas` BLAKE3 Zero-Transit, or `MlsDisk` AEAD requirements (Law 28).
    InvalidTier1SourceLayer { reason: String },
    /// `Tier 2 (DERIVED CACHE)` is not marked `excluded_from_backup: true` or misses `nosav/cache/` / `@space_{id}_ged_qdrant` (Law 28).
    Tier2BackupExclusionRequired { reason: String },
    /// Anti-ransomware `ForkOnAlertPolicy` is disabled or has invalid bounds.
    InvalidForkOnAlertPolicy { reason: String },
    /// Host or Framekernel guest lacks a mandatory isolation primitive required by the `ExecutionShape` (`v2.5.1` fail-closed).
    UnsupportedRuntimePrimitive {
        shape: ExecutionShape,
        missing_primitive: RuntimePrimitive,
    },
    /// Post-`execve` runtime attestation detected a divergence between the compiled `MembraneActivationPlan` and the active organelle process (`v2.5.1` fail-closed).
    PostExecAttestationFailed {
        organelle: String,
        reason: String,
    },
}

impl fmt::Display for PureMembraneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySpaceId => write!(f, "Law 26 violation: space_id must not be empty"),
            Self::MembraneRamBudgetExceeded {
                requested_mib,
                max_allowed_mib,
            } => write!(
                f,
                "Law 26 violation: outer membrane RAM budget ({} MiB) exceeds {} MiB limit",
                requested_mib, max_allowed_mib
            ),
            Self::ImpureOuterMembraneProcess { process } => write!(
                f,
                "Law 26 violation: process '{}' cannot run in the outer membrane outside an isolated OrganelleSpec",
                process
            ),
            Self::EmptyOrganelleSet => {
                write!(f, "Law 26 violation: Space contract must declare at least one organelle")
            }
            Self::DuplicateOrganelle { organelle } => {
                write!(f, "Law 27 violation: duplicate organelle name '{}'", organelle)
            }
            Self::ForbiddenInternalNetwork { organelle } => write!(
                f,
                "Law 26 Zero-Internal-IP violation: internal organelle '{}' must forbid AF_INET, AF_INET6, AF_PACKET, and AF_VSOCK",
                organelle
            ),
            Self::IoUringSocketBypassForbidden { organelle } => write!(
                f,
                "Law 26 v2.5.1 violation: organelle '{}' must set forbid_io_uring_setup = true to block IORING_OP_SOCKET bypasses",
                organelle
            ),
            Self::AbstractUnixSocketForbidden { organelle } => write!(
                f,
                "Law 27 v2.5.1 violation: organelle '{}' must set forbid_abstract_unix_sockets = true to block @* namespace escapes",
                organelle
            ),
            Self::ScmRightsSmugglingForbidden { organelle } => write!(
                f,
                "Law 27 v2.5.1 violation: organelle '{}' must forbid SCM_RIGHTS descriptor smuggling and hide /proc/<pid>/root",
                organelle
            ),
            Self::InvalidSingleSeamSocket {
                organelle,
                socket_path,
                socket_mode,
            } => write!(
                f,
                "Law 27 Single Seam violation: organelle '{}' must listen on '/run/shaper/{}.sock' with mode 0660 (got '{}' mode {:04o})",
                organelle, organelle, socket_path, socket_mode
            ),
            Self::InvalidSocketTarget { organelle, target } => write!(
                f,
                "Law 27 violation: organelle '{}' references invalid or unknown target '{}'",
                organelle, target
            ),
            Self::ForbiddenCapabilityEdge { from, to } => write!(
                f,
                "Law 27 directional capability violation: gateway '{}' is strictly forbidden from directly targeting '{}'",
                from, to
            ),
            Self::InvalidTier0CodeLayer {
                code_size_bytes,
                read_only,
            } => write!(
                f,
                "Law 28 Tier 0 violation: code layer must be read-only (got {}) and < {} bytes (got {} bytes)",
                read_only, MAX_TIER0_CODE_BYTES, code_size_bytes
            ),
            Self::InvalidTier1SourceLayer { reason } => {
                write!(f, "Law 28 Tier 1 violation: {}", reason)
            }
            Self::Tier2BackupExclusionRequired { reason } => {
                write!(f, "Law 28 Tier 2 violation: {}", reason)
            }
            Self::InvalidForkOnAlertPolicy { reason } => {
                write!(f, "Fork-on-Alert policy violation: {}", reason)
            }
            Self::UnsupportedRuntimePrimitive {
                shape,
                missing_primitive,
            } => write!(
                f,
                "RuntimeExecutor fail-closed: execution shape '{}' requires missing primitive '{:?}'",
                shape, missing_primitive
            ),
            Self::PostExecAttestationFailed { organelle, reason } => write!(
                f,
                "PostExecAttestation fail-closed abort for organelle '{}': {}",
                organelle, reason
            ),
        }
    }
}

impl std::error::Error for PureMembraneError {}

/// Law 26, Law 27 & Law 28 Constitutional Validator for Space Membrane Contracts.
pub struct PureMembraneValidator;

impl PureMembraneValidator {
    /// Validates a `SpaceMembraneContract` prior to membrane boot.
    pub fn validate(contract: &SpaceMembraneContract) -> Result<(), PureMembraneError> {
        if contract.space_id.trim().is_empty() {
            return Err(PureMembraneError::EmptySpaceId);
        }

        // Law 26: Outer membrane RAM budget must remain <= 150 MiB.
        if contract.membrane_ram_budget_mib == 0
            || contract.membrane_ram_budget_mib > MAX_PURE_MEMBRANE_RAM_MIB
        {
            return Err(PureMembraneError::MembraneRamBudgetExceeded {
                requested_mib: contract.membrane_ram_budget_mib,
                max_allowed_mib: MAX_PURE_MEMBRANE_RAM_MIB,
            });
        }

        // Law 26: Outer membrane must remain 100% pure (only PID 1 membrane-init allowed).
        if contract.outer_membrane_processes.is_empty() {
            return Err(PureMembraneError::ImpureOuterMembraneProcess {
                process: "<none>".to_string(),
            });
        }
        for proc_name in &contract.outer_membrane_processes {
            let trimmed = proc_name.trim();
            if trimmed != "membrane-init" && trimmed != "podmesh-membrane-init" {
                return Err(PureMembraneError::ImpureOuterMembraneProcess {
                    process: proc_name.clone(),
                });
            }
        }

        if contract.organelles.is_empty() {
            return Err(PureMembraneError::EmptyOrganelleSet);
        }

        let mut known_organelles = BTreeSet::new();
        for org in &contract.organelles {
            if org.name.trim().is_empty() || !known_organelles.insert(org.name.clone()) {
                return Err(PureMembraneError::DuplicateOrganelle {
                    organelle: org.name.clone(),
                });
            }

            // Law 26 & v2.5.1 Complete Network & IPC Lockdown:
            let net_policy = org.effective_network_policy();
            if org.is_internal_only()
                && (org.allow_af_inet
                    || net_policy.allow_af_inet
                    || net_policy.allow_af_inet6
                    || net_policy.allow_af_packet
                    || net_policy.allow_af_vsock)
            {
                return Err(PureMembraneError::ForbiddenInternalNetwork {
                    organelle: org.name.clone(),
                });
            }
            if net_policy.allow_af_packet || net_policy.allow_af_vsock {
                return Err(PureMembraneError::ForbiddenInternalNetwork {
                    organelle: org.name.clone(),
                });
            }
            if !net_policy.forbid_io_uring_setup {
                return Err(PureMembraneError::IoUringSocketBypassForbidden {
                    organelle: org.name.clone(),
                });
            }
            if !net_policy.forbid_abstract_unix_sockets {
                return Err(PureMembraneError::AbstractUnixSocketForbidden {
                    organelle: org.name.clone(),
                });
            }
            if !net_policy.forbid_scm_rights_passing || !net_policy.hide_proc_pid_root {
                return Err(PureMembraneError::ScmRightsSmugglingForbidden {
                    organelle: org.name.clone(),
                });
            }

            // Law 27 Single Seam Contract: /run/shaper/<unit>.sock with mode 0660.
            let expected_socket = format!("/run/shaper/{}.sock", org.name);
            if org.listen_socket != expected_socket || org.socket_mode != CANONICAL_SOCKET_MODE {
                return Err(PureMembraneError::InvalidSingleSeamSocket {
                    organelle: org.name.clone(),
                    socket_path: org.listen_socket.clone(),
                    socket_mode: org.socket_mode,
                });
            }
            if let Some(mem_max) = org.memory_max_bytes {
                if mem_max == 0 || mem_max == u64::MAX {
                    return Err(PureMembraneError::PostExecAttestationFailed {
                        organelle: org.name.clone(),
                        reason: format!(
                            "organelle memory_max_bytes must be a finite positive quota, got {}",
                            mem_max
                        ),
                    });
                }
            }
        }

        // Validate Law 27 directional capability edges.
        for org in &contract.organelles {
            for target in &org.allowed_targets {
                if target == &org.name || !known_organelles.contains(target) {
                    return Err(PureMembraneError::InvalidSocketTarget {
                        organelle: org.name.clone(),
                        target: target.clone(),
                    });
                }
                if SocketBusPlanner::is_prohibited_capability_edge(org, target) {
                    return Err(PureMembraneError::ForbiddenCapabilityEdge {
                        from: org.name.clone(),
                        to: target.clone(),
                    });
                }
            }
        }

        // Validate Law 28 3-Tier Storage Tripartition.
        Self::validate_storage(&contract.space_id, &contract.storage)?;

        // Validate Fork-on-Alert Anti-Ransomware contract.
        Self::validate_fork_on_alert(&contract.fork_on_alert)?;

        Ok(())
    }

    /// Validates the Law 28 3-Tier Storage Tripartition layout for a Space.
    pub fn validate_storage(
        space_id: &str,
        storage: &StorageTripartitionLayout,
    ) -> Result<(), PureMembraneError> {
        let sanitized = space_id.trim().replace('-', "_");

        // Tier 0 (CODE): read-only and < 20 MiB.
        if !storage.tier0_code.read_only
            || storage.tier0_code.code_size_bytes == 0
            || storage.tier0_code.code_size_bytes >= MAX_TIER0_CODE_BYTES
        {
            return Err(PureMembraneError::InvalidTier0CodeLayer {
                code_size_bytes: storage.tier0_code.code_size_bytes,
                read_only: storage.tier0_code.read_only,
            });
        }

        // Tier 1 (SOURCE CAS & DB):
        let expected_mariadb = format!("@space_{}_mariadb", sanitized);
        if storage.tier1_source.mariadb_subvolume != expected_mariadb {
            return Err(PureMembraneError::InvalidTier1SourceLayer {
                reason: format!(
                    "expected mariadb_subvolume '{}', got '{}'",
                    expected_mariadb, storage.tier1_source.mariadb_subvolume
                ),
            });
        }
        if !storage.tier1_source.mariadb_nodatacow {
            return Err(PureMembraneError::InvalidTier1SourceLayer {
                reason: "@space_{id}_mariadb must enforce nodatacow = true".to_string(),
            });
        }

        let expected_cas = format!("@space_{}_ged_cas", sanitized);
        if storage.tier1_source.ged_cas_subvolume != expected_cas {
            return Err(PureMembraneError::InvalidTier1SourceLayer {
                reason: format!(
                    "expected ged_cas_subvolume '{}', got '{}'",
                    expected_cas, storage.tier1_source.ged_cas_subvolume
                ),
            });
        }
        if storage.tier1_source.cas_hash_algorithm != "BLAKE3" {
            return Err(PureMembraneError::InvalidTier1SourceLayer {
                reason: format!(
                    "Tier 1 CAS disk hash algorithm must be 'BLAKE3', got '{}'",
                    storage.tier1_source.cas_hash_algorithm
                ),
            });
        }
        if !storage.tier1_source.zero_transit_backup {
            return Err(PureMembraneError::InvalidTier1SourceLayer {
                reason: "Tier 1 @space_{id}_ged_cas must enable O(1) zero_transit_backup"
                    .to_string(),
            });
        }
        if !storage.tier1_source.mlsdisk_vault_aead
            || storage.tier1_source.vault_device_path.trim().is_empty()
        {
            return Err(PureMembraneError::InvalidTier1SourceLayer {
                reason: "Tier 1 must enable MlsDisk AEAD encrypted block device for funit-vault"
                    .to_string(),
            });
        }

        // Tier 2 (DERIVED CACHE):
        if !storage.tier2_derived_cache.excluded_from_backup {
            return Err(PureMembraneError::Tier2BackupExclusionRequired {
                reason: "Tier 2 derived cache must have excluded_from_backup = true".to_string(),
            });
        }
        if !storage.tier2_derived_cache.reconstructible {
            return Err(PureMembraneError::Tier2BackupExclusionRequired {
                reason: "Tier 2 @space_{id}_ged_qdrant must be marked reconstructible = true"
                    .to_string(),
            });
        }
        if !storage
            .tier2_derived_cache
            .cache_mount_path
            .contains("nosav/cache")
        {
            return Err(PureMembraneError::Tier2BackupExclusionRequired {
                reason: format!(
                    "Tier 2 ephemeral mount path '{}' must reside under 'nosav/cache/'",
                    storage.tier2_derived_cache.cache_mount_path
                ),
            });
        }
        let expected_qdrant = format!("@space_{}_ged_qdrant", sanitized);
        if storage.tier2_derived_cache.qdrant_subvolume != expected_qdrant {
            return Err(PureMembraneError::Tier2BackupExclusionRequired {
                reason: format!(
                    "expected qdrant_subvolume '{}', got '{}'",
                    expected_qdrant, storage.tier2_derived_cache.qdrant_subvolume
                ),
            });
        }

        Ok(())
    }

    /// Validates the Kerckhoffs-compliant `ForkOnAlertPolicy`.
    pub fn validate_fork_on_alert(policy: &ForkOnAlertPolicy) -> Result<(), PureMembraneError> {
        if !policy.enabled {
            return Err(PureMembraneError::InvalidForkOnAlertPolicy {
                reason: "ForkOnAlertPolicy must be enabled (enabled = true)".to_string(),
            });
        }
        if policy.max_quarantine_bytes == 0 {
            return Err(PureMembraneError::InvalidForkOnAlertPolicy {
                reason: "max_quarantine_bytes must be greater than zero".to_string(),
            });
        }
        if policy.canary_seed_ref.trim().is_empty() {
            return Err(PureMembraneError::InvalidForkOnAlertPolicy {
                reason: "canary_seed_ref must reference a funit-vault seed key".to_string(),
            });
        }
        if policy.delta_entropy_threshold <= 0.0 || policy.delta_entropy_threshold > 8.0 {
            return Err(PureMembraneError::InvalidForkOnAlertPolicy {
                reason: "delta_entropy_threshold must be in (0.0, 8.0]".to_string(),
            });
        }
        if policy.max_tarpit_ms == 0 {
            return Err(PureMembraneError::InvalidForkOnAlertPolicy {
                reason: "max_tarpit_ms must be greater than zero".to_string(),
            });
        }
        Ok(())
    }
}

/// Pre-created `LISTEN_FDS` socket descriptor entry allocated by PID 1 (`membrane-init`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreCreatedListenFd {
    /// Organelle that owns this listening socket.
    pub organelle: String,
    /// Socket path inside `/run/shaper/<unit>.sock`.
    pub socket_path: String,
    /// Octal mode (`0o660`).
    pub socket_mode: u16,
    /// File descriptor number pre-allocated in PID 1 (`membrane-init`) prior to spawning Stage 2 trampolines.
    pub pid1_fd: i32,
    /// Target file descriptor (`3` = `SD_LISTEN_FDS_START`) inherited by the spawned organelle process.
    pub child_listen_fd: i32,
    /// Enforces `SO_PEERCRED` verification on every incoming `accept()`.
    pub so_peercred_enforced: bool,
}

/// Isolated `/run/shaper` mount namespace view (`MountNamespace`) projected for a single organelle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedSocketMountView {
    /// Organelle receiving this isolated `/run/shaper` tmpfs projection.
    pub organelle: String,
    /// Synthetic tmpfs root (`/run/shaper`).
    pub mount_root: String,
    /// The organelle's own listening socket bound RW for `accept()`.
    pub own_listen_socket: String,
    /// Sorted list of peer sockets bound into this organelle's `/run/shaper` namespace for `connect()`.
    pub visible_target_sockets: Vec<String>,
    /// Complete sorted set of socket paths physically present in this organelle's `/run/shaper` mount namespace.
    pub mounted_socket_paths: Vec<String>,
    /// Targets that were stripped by the directional capability filter (e.g., if a `*-web` unit attempted to request `funit-vault`).
    pub blocked_targets: Vec<String>,
}

impl ScopedSocketMountView {
    /// Returns `true` if `socket_path` exists inside this organelle's `/run/shaper` mount namespace.
    pub fn can_see_socket(&self, socket_path: &str) -> bool {
        self.mounted_socket_paths.iter().any(|p| p == socket_path)
    }
}

/// Resolved storage mount entry produced by the Law 28 Storage Tripartition planner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedStorageMount {
    /// Storage tier (`"Tier 0 (CODE)"`, `"Tier 1 (SOURCE CAS & DB)"`, or `"Tier 2 (DERIVED CACHE)"`).
    pub tier: String,
    /// Source volume, subvolume, or block device.
    pub source: String,
    /// Target mount point inside the Space membrane.
    pub target: String,
    /// Filesystem or block store driver (`"erofs+overlayfs"`, `"btrfs-subvol"`, `"mlsdisk-aead"`, `"tmpfs-nosav"`).
    pub fstype: String,
    /// Mount flags (e.g., `["ro", "immutable"]`, `["rw", "nodatacow"]`).
    pub options: Vec<String>,
    /// Whether this mount is strictly excluded from PMBS / Zero-Transit backups.
    pub excluded_from_backup: bool,
}

/// Deterministic PID 1 execution, trampoline, and socket activation plan produced by `membrane-init` (`v2.5.1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MembraneActivationPlan {
    /// Contract schema version.
    pub schema_version: String,
    /// Space identifier.
    pub space_id: String,
    /// Sovereign execution shape (`lxc`, `nested`, `framekernel`).
    pub shape: ExecutionShape,
    /// Shape-specific `RuntimeExecutorProfile` enforcing required kernel/Framekernel primitives.
    pub runtime_executor: RuntimeExecutorProfile,
    /// `SHA-256` in-flight protocol digest of the validated `SpaceMembraneContract` (`INV-6`).
    pub contract_sha256: String,
    /// Pre-created `LISTEN_FDS` descriptors allowing concurrent, order-independent organelle startup.
    pub listen_fds: Vec<PreCreatedListenFd>,
    /// Deterministic Stage 2 Safe Re-Exec Trampoline invocations keyed by organelle name (`v2.5.1`).
    pub trampolines: BTreeMap<String, TrampolineInvocation>,
    /// Per-organelle isolated `/run/shaper` mount views keyed by organelle name.
    pub mount_views: BTreeMap<String, ScopedSocketMountView>,
    /// Per-organelle hardened Law 26 network & IPC syscall lockdown policies.
    pub network_policies: BTreeMap<String, NetworkIsolationPolicy>,
    /// Per-organelle trusted supervisor finite physical memory ceilings (`memory.max` in bytes).
    #[serde(default)]
    pub memory_quotas: BTreeMap<String, u64>,
    /// Planned 3-Tier storage mounts conforming to Law 28.
    pub storage_mounts: Vec<PlannedStorageMount>,
    /// Embedded Kerckhoffs-compliant `ForkOnAlertPolicy` handed to `MeshFS`.
    pub fork_on_alert: ForkOnAlertPolicy,
}

/// Verifies a post-`execve` runtime attestation (`PostExecAttestation`) against the compiled `MembraneActivationPlan`.
///
/// Fails closed immediately if the plan hash mismatches, if any unauthorized socket appears in the organelle's
/// `/run/shaper` mount namespace, if seccomp / `io_uring` / abstract-socket filters are inactive, if `memory.max`
/// exceeds the expected limit, or if any sibling PID 1 socket FD (`>= 4`) leaked into the child process.
pub fn verify_post_exec_attestation(
    plan: &MembraneActivationPlan,
    attestation: &PostExecAttestation,
) -> Result<(), PureMembraneError> {
    if attestation.organelle.trim().is_empty() {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: "<empty>".to_string(),
            reason: "supervisor must specify a non-empty expected organelle identity".to_string(),
        });
    }

    if let Some(ref observed_unit) = attestation.observed_env_unit {
        if observed_unit != &attestation.organelle {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "SHAPER_ORGANELLE_UNIT mismatch: supervisor expected '{}', observed '{}' in /proc/<pid>/environ",
                    attestation.organelle, observed_unit
                ),
            });
        }
    }

    if attestation.observed_plan_hash != plan.contract_sha256 {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: format!(
                "plan_hash mismatch: expected '{}', observed '{}'",
                plan.contract_sha256, attestation.observed_plan_hash
            ),
        });
    }

    let expected_view = plan.mount_views.get(&attestation.organelle).ok_or_else(|| {
        PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: "organelle not found in compiled MembraneActivationPlan".to_string(),
        }
    })?;

    let expected_net_policy =
        plan.network_policies
            .get(&attestation.organelle)
            .ok_or_else(|| PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: "organelle network policy missing in compiled MembraneActivationPlan"
                    .to_string(),
            })?;

    let mut observed_sorted = attestation.observed_mounted_sockets.clone();
    observed_sorted.sort();
    observed_sorted.dedup();

    if observed_sorted != expected_view.mounted_socket_paths {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: format!(
                "mounted socket view divergence: expected {:?}, observed {:?}",
                expected_view.mounted_socket_paths, observed_sorted
            ),
        });
    }

    if let Some(ref visible_raw) = attestation.observed_visible_sockets {
        let mut visible_sorted = visible_raw.clone();
        visible_sorted.sort();
        visible_sorted.dedup();
        if visible_sorted != expected_view.mounted_socket_paths || visible_sorted != observed_sorted
        {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "visible '/run/shaper' socket objects ({:?}) diverge from mountinfo projections ({:?}) or expected plan ({:?})",
                    visible_sorted, observed_sorted, expected_view.mounted_socket_paths
                ),
            });
        }
    }

    if attestation.standard_streams_null_verified == Some(false) {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason:
                "standard stream descriptors (FD 0..=2) are not bound exclusively to '/dev/null'"
                    .to_string(),
        });
    }

    if attestation.cwd_root_verified == Some(false) {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason:
                "process or per-thread 'cwd'/'root' failed canonical '/' and root mount provenance verification"
                    .to_string(),
        });
    }

    if attestation.observed_listen_socket_ino.is_some()
        && attestation.expected_listen_socket_ino.is_none()
    {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: "supervisor must bind expected_listen_socket_ino when attesting live or symlink-backed descriptor tables".to_string(),
        });
    }

    if let Some(expected_ino) = attestation.expected_listen_socket_ino {
        if expected_ino == 0 {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: "invalid supervisor expected_listen_socket_ino 0".to_string(),
            });
        }
        if attestation.observed_listen_socket_ino != Some(expected_ino) {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "SD_LISTEN_FDS_START (FD 3) socket identity mismatch: supervisor authorized socket:[{}], observed {:?}",
                    expected_ino, attestation.observed_listen_socket_ino
                ),
            });
        }
    }

    if plan.shape == ExecutionShape::Framekernel {
        let observed_mask = attestation.shaper_cap_mask.ok_or_else(|| {
            PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: "Framekernel activation plan requires kernel-enforced ShaperCapMask proof in /proc/<pid>/status (missing ShaperCapMask)".to_string(),
            }
        })?;
        let required_mask = required_shaper_cap_mask(expected_net_policy);
        if (observed_mask & required_mask) != required_mask {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "ShaperCapMask policy mismatch: required bits 0x{:016x}, observed 0x{:016x}",
                    required_mask, observed_mask
                ),
            });
        }
        match attestation.effective_uid {
            None => {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: attestation.organelle.clone(),
                    reason:
                        "Framekernel activation plan requires non-root Uid proof across thread group (missing Uid)"
                            .to_string(),
                });
            }
            Some(0) => {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: attestation.organelle.clone(),
                    reason:
                        "organelle retains privileged UID 0 across real/effective/saved/fs UIDs"
                            .to_string(),
                });
            }
            Some(_) => {}
        }
        match attestation.effective_caps {
            None => {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: attestation.organelle.clone(),
                    reason:
                        "Framekernel activation plan requires zero CapEff/CapPrm proof across thread group (missing CapEff/CapPrm)"
                            .to_string(),
                });
            }
            Some(caps) if caps != 0 => {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: attestation.organelle.clone(),
                    reason: format!(
                        "organelle retains non-zero Linux permitted/effective capabilities: 0x{:016x}",
                        caps
                    ),
                });
            }
            Some(_) => {}
        }
        match attestation.thread_count_attested {
            Some(n) if n >= 1 => {}
            _ => {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: attestation.organelle.clone(),
                    reason:
                        "Framekernel activation plan requires non-empty thread-group status coverage"
                            .to_string(),
                });
            }
        }
        if attestation.observed_env_unit.as_deref() != Some(attestation.organelle.as_str()) {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason:
                    "Framekernel activation plan requires verified SHAPER_ORGANELLE_UNIT matching supervisor organelle identity"
                        .to_string(),
            });
        }
        if attestation.observed_visible_sockets.is_none() {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason:
                    "Framekernel activation plan requires '<root>/run/shaper' visible socket proof (missing observed_visible_sockets)"
                        .to_string(),
            });
        }
        if attestation.standard_streams_null_verified != Some(true) {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason:
                    "Framekernel activation plan requires verified '/dev/null' binding on standard streams FD 0..=2 across all threads"
                        .to_string(),
            });
        }
        if attestation.cwd_root_verified != Some(true) {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason:
                    "Framekernel activation plan requires verified canonical '/' root/cwd provenance across all threads"
                        .to_string(),
            });
        }
        let expected_ino = attestation.expected_listen_socket_ino.ok_or_else(|| {
            PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason:
                    "Framekernel activation plan requires supervisor expected_listen_socket_ino binding on SD_LISTEN_FDS_START (FD 3)"
                        .to_string(),
            }
        })?;
        if expected_ino == 0 || attestation.observed_listen_socket_ino != Some(expected_ino) {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "Framekernel SD_LISTEN_FDS_START (FD 3) socket identity proof invalid: expected socket:[{}], observed {:?}",
                    expected_ino, attestation.observed_listen_socket_ino
                ),
            });
        }
        if attestation.cgroup_memory_max_state != Some(CgroupMemoryQuotaState::Finite) {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "Framekernel activation plan requires verified finite cgroup memory.max state (observed {:?})",
                    attestation.cgroup_memory_max_state
                ),
            });
        }
    } else if let Some(observed_mask) = attestation.shaper_cap_mask {
        let required_mask = required_shaper_cap_mask(expected_net_policy);
        if (observed_mask & required_mask) != required_mask {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "ShaperCapMask policy mismatch: required bits 0x{:016x}, observed 0x{:016x}",
                    required_mask, observed_mask
                ),
            });
        }
        if attestation.effective_uid.is_none() || attestation.effective_caps.is_none() {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: "Framekernel status attestation is missing Uid or CapEff/CapPrm fields"
                    .to_string(),
            });
        }
    }

    if attestation.effective_uid == Some(0) {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: "organelle retains privileged UID 0 across real/effective/saved/fs UIDs"
                .to_string(),
        });
    }

    if let Some(caps) = attestation.effective_caps {
        if caps != 0 {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "organelle retains non-zero Linux permitted/effective capabilities: 0x{:016x}",
                    caps
                ),
            });
        }
    }

    if !attestation.seccomp_filter_active {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: "seccomp / capability syscall filter is not active".to_string(),
        });
    }

    if !attestation.io_uring_blocked {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: "io_uring_setup is not blocked (IORING_OP_SOCKET bypass risk)".to_string(),
        });
    }

    if !attestation.abstract_unix_blocked {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: "abstract UNIX sockets (@*) are not blocked".to_string(),
        });
    }

    match attestation.cgroup_memory_max_state {
        Some(CgroupMemoryQuotaState::UnlimitedMax) => {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: "cgroup memory.max is 'max' (unbounded); finite physical RSS quota required"
                    .to_string(),
            });
        }
        Some(CgroupMemoryQuotaState::RootCgroupUnbounded) => {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason:
                    "organelle resides in unbounded root cgroup (0::/) without finite memory.max"
                        .to_string(),
            });
        }
        Some(CgroupMemoryQuotaState::MissingOrUnreadable) => {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: "cgroup memory.max is missing or unreadable".to_string(),
            });
        }
        Some(CgroupMemoryQuotaState::Malformed) => {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: "cgroup memory.max contains zero or malformed quota value".to_string(),
            });
        }
        Some(CgroupMemoryQuotaState::Finite) | None => {}
    }

    let plan_ceiling = plan
        .memory_quotas
        .get(&attestation.organelle)
        .copied()
        .unwrap_or(DEFAULT_ORGANELLE_MEMORY_MAX_BYTES);
    if attestation.expected_memory_max_bytes == 0
        || attestation.expected_memory_max_bytes == u64::MAX
        || plan_ceiling == 0
        || plan_ceiling == u64::MAX
    {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: format!(
                "invalid supervisor memory ceiling policy: plan_ceiling={}, attestation_ceiling={}",
                plan_ceiling, attestation.expected_memory_max_bytes
            ),
        });
    }

    let effective_ceiling = plan_ceiling.min(attestation.expected_memory_max_bytes);
    if attestation.memory_max_bytes == 0
        || attestation.memory_max_bytes == u64::MAX
        || attestation.memory_max_bytes > effective_ceiling
    {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: attestation.organelle.clone(),
            reason: format!(
                "invalid cgroup memory.max: observed {} bytes, expected finite quota <= {} bytes",
                attestation.memory_max_bytes, effective_ceiling
            ),
        });
    }

    // Verify that stdin (0), stdout (1), stderr (2), and SD_LISTEN_FDS_START (3) are ALL open
    // across every thread descriptor table, and that no extra descriptors exist at the barrier.
    for &fd in &attestation.open_fds {
        if !(0..=SD_LISTEN_FDS_START).contains(&fd) {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: format!(
                    "leaked file descriptor {} detected in open_fds (only FDs 0..=3 permitted at exec barrier)",
                    fd
                ),
            });
        }
    }
    for required_fd in 0..=SD_LISTEN_FDS_START {
        if !attestation.open_fds.contains(&required_fd) {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: attestation.organelle.clone(),
                reason: if required_fd == SD_LISTEN_FDS_START {
                    "SD_LISTEN_FDS_START (FD 3) is missing from open_fds".to_string()
                } else {
                    format!(
                        "mandatory standard stream descriptor FD {} is missing from open_fds (FDs 0..=3 must all remain open)",
                        required_fd
                    )
                },
            });
        }
    }

    Ok(())
}

/// Inspects a live Linux process via `/proc/<pid>/status`, `/proc/<pid>/mountinfo`, `/proc/<pid>/fd`,
/// `/proc/<pid>/environ`, and `/sys/fs/cgroup/.../memory.max` using 100% safe `std::fs` (`#![forbid(unsafe_code)]`)
/// for the supervisor-specified `expected_unit`, constructing a `PostExecAttestation` record (`v2.5.3`).
pub fn inspect_linux_proc_attestation(
    pid: u32,
    expected_unit: &str,
    plan_hash: &str,
) -> Result<PostExecAttestation, PureMembraneError> {
    inspect_linux_proc_attestation_from_roots(
        Path::new("/proc"),
        Path::new("/sys/fs/cgroup"),
        pid,
        expected_unit,
        plan_hash,
    )
}

/// Same as [`inspect_linux_proc_attestation`], additionally binding the supervisor-authorized
/// `SD_LISTEN_FDS_START` (`FD 3`) `SockFs` listener inode onto the returned [`PostExecAttestation`].
/// If `/run/shaper_bus/<unit>.ino` was also present and disagrees with `expected_listen_socket_ino`,
/// fails closed immediately.
pub fn inspect_linux_proc_attestation_with_listen_ino(
    pid: u32,
    expected_unit: &str,
    plan_hash: &str,
    expected_listen_socket_ino: u64,
) -> Result<PostExecAttestation, PureMembraneError> {
    if expected_listen_socket_ino == 0 {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: expected_unit.trim().to_string(),
            reason: "supervisor must provide a positive expected_listen_socket_ino".to_string(),
        });
    }
    let mut att = inspect_linux_proc_attestation(pid, expected_unit, plan_hash)?;
    if let Some(bus_ino) = att.expected_listen_socket_ino {
        if bus_ino != expected_listen_socket_ino {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: expected_unit.trim().to_string(),
                reason: format!(
                    "supervisor --expected-listen-ino ({}) mismatches staging bus '{}.ino' ({})",
                    expected_listen_socket_ino,
                    expected_unit.trim(),
                    bus_ino
                ),
            });
        }
    }
    att.expected_listen_socket_ino = Some(expected_listen_socket_ino);
    Ok(att)
}

#[derive(Debug, Default)]
struct ProcStatusRecord {
    seccomp_mode: u32,
    no_new_privs: u32,
    shaper_cap_mask: Option<u64>,
    uid_summary: Option<u32>,
    caps_eff: Option<u64>,
    caps_prm: Option<u64>,
}

fn parse_proc_status_record(status_raw: &str) -> Result<ProcStatusRecord, String> {
    let mut seccomp_mode: Option<u32> = None;
    let mut no_new_privs: Option<u32> = None;
    let mut shaper_cap_mask: Option<u64> = None;
    let mut uid_summary: Option<u32> = None;
    let mut caps_eff: Option<u64> = None;
    let mut caps_prm: Option<u64> = None;

    for line in status_raw.lines() {
        if let Some(rest) = line.strip_prefix("Seccomp:") {
            if seccomp_mode.is_some() {
                return Err("duplicate 'Seccomp:' field in status".to_string());
            }
            let parsed = rest
                .trim()
                .parse::<u32>()
                .map_err(|e| format!("malformed Seccomp field '{}': {}", rest.trim(), e))?;
            seccomp_mode = Some(parsed);
        } else if let Some(rest) = line.strip_prefix("NoNewPrivs:") {
            if no_new_privs.is_some() {
                return Err("duplicate 'NoNewPrivs:' field in status".to_string());
            }
            let parsed = rest
                .trim()
                .parse::<u32>()
                .map_err(|e| format!("malformed NoNewPrivs field '{}': {}", rest.trim(), e))?;
            no_new_privs = Some(parsed);
        } else if let Some(rest) = line.strip_prefix("ShaperCapMask:") {
            if shaper_cap_mask.is_some() {
                return Err("duplicate 'ShaperCapMask:' field in status".to_string());
            }
            let mask = u64::from_str_radix(rest.trim(), 16)
                .map_err(|e| format!("malformed ShaperCapMask field '{}': {}", rest.trim(), e))?;
            shaper_cap_mask = Some(mask);
        } else if let Some(rest) = line.strip_prefix("Uid:") {
            if uid_summary.is_some() {
                return Err("duplicate 'Uid:' field in status".to_string());
            }
            let uids: Vec<u32> = rest
                .split_whitespace()
                .map(|tok| {
                    tok.parse::<u32>()
                        .map_err(|e| format!("malformed Uid token '{}': {}", tok, e))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if uids.len() < 4 {
                return Err(format!(
                    "incomplete Uid field (expected 4 columns, got {})",
                    uids.len()
                ));
            }
            if uids.contains(&0) {
                uid_summary = Some(0);
            } else {
                uid_summary = Some(uids[1]);
            }
        } else if let Some(rest) = line.strip_prefix("CapEff:") {
            if caps_eff.is_some() {
                return Err("duplicate 'CapEff:' field in status".to_string());
            }
            let bits = u64::from_str_radix(rest.trim(), 16)
                .map_err(|e| format!("malformed CapEff field '{}': {}", rest.trim(), e))?;
            caps_eff = Some(bits);
        } else if let Some(rest) = line.strip_prefix("CapPrm:") {
            if caps_prm.is_some() {
                return Err("duplicate 'CapPrm:' field in status".to_string());
            }
            let bits = u64::from_str_radix(rest.trim(), 16)
                .map_err(|e| format!("malformed CapPrm field '{}': {}", rest.trim(), e))?;
            caps_prm = Some(bits);
        }
    }

    let seccomp_mode =
        seccomp_mode.ok_or_else(|| "missing mandatory 'Seccomp:' field in status".to_string())?;
    let no_new_privs = no_new_privs
        .ok_or_else(|| "missing mandatory 'NoNewPrivs:' field in status".to_string())?;

    Ok(ProcStatusRecord {
        seccomp_mode,
        no_new_privs,
        shaper_cap_mask,
        uid_summary,
        caps_eff,
        caps_prm,
    })
}

fn read_proc_bytes_single_read(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    const CHUNK_SIZE: usize = 65_536;
    const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
    let mut file = fs::File::open(path)?;
    let mut out = Vec::new();
    let mut chunk = vec![0u8; CHUNK_SIZE];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return Ok(out);
        }
        if out.len() + n > MAX_SNAPSHOT_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "procfs/cgroupfs pseudo-file exceeded 4 MiB snapshot limit",
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }
}

fn is_transient_thread_exit_error(err: &std::io::Error, is_live_proc: bool) -> bool {
    if err.kind() == std::io::ErrorKind::NotFound {
        return true;
    }
    if is_live_proc {
        // On Linux `do_exit()`, a thread between `exit_files()` / `exit_task_namespaces()`
        // and `release_task()` transiently yields `ESRCH` (3), `EACCES` (13), or `EINVAL` (22)
        // on `/proc/<pid>/task/<tid>/*` before vanishing from `/proc/<pid>/task`.
        // Because `vanished_tids` forces a full snapshot retry and requires `vanished_tids.is_empty()`
        // to stabilize, any persistent `EACCES` on a non-exiting thread still fails closed.
        matches!(err.raw_os_error(), Some(3) | Some(13) | Some(22))
    } else {
        false
    }
}

fn read_proc_string_single_read(path: &Path) -> std::io::Result<String> {
    let bytes = read_proc_bytes_single_read(path)?;
    String::from_utf8(bytes)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn read_sorted_task_tids(task_dir: &Path) -> Result<Vec<u32>, String> {
    let entries = fs::read_dir(task_dir)
        .map_err(|e| format!("failed to read '{}': {}", task_dir.display(), e))?;
    let mut tids = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|e| {
            format!(
                "directory iteration error in '{}': {}",
                task_dir.display(),
                e
            )
        })?;
        let raw_name = entry.file_name();
        let tid_str = raw_name.to_str().ok_or_else(|| {
            format!(
                "non-UTF8 thread entry {:?} in '{}'",
                raw_name,
                task_dir.display()
            )
        })?;
        if tid_str.is_empty()
            || tid_str.starts_with('0')
            || !tid_str.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!(
                "non-canonical thread entry '{}' in '{}'",
                tid_str,
                task_dir.display()
            ));
        }
        let tid = tid_str.parse::<u32>().map_err(|e| {
            format!(
                "non-numeric thread entry '{}' in '{}': {}",
                tid_str,
                task_dir.display(),
                e
            )
        })?;
        if tid == 0 {
            return Err(format!(
                "invalid zero thread entry '{}' in '{}'",
                tid_str,
                task_dir.display()
            ));
        }
        tids.push(tid);
    }
    tids.sort_unstable();
    tids.dedup();
    if tids.is_empty() {
        return Err(format!(
            "thread directory '{}' reported zero threads",
            task_dir.display()
        ));
    }
    Ok(tids)
}

fn parse_canonical_socket_link(target: &Path) -> Result<u64, String> {
    let raw = target
        .to_str()
        .ok_or_else(|| format!("non-UTF8 socket symlink target {:?}", target))?;
    let inner = raw
        .strip_prefix("socket:[")
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| format!("FD 3 symlink target '{}' is not canonical 'socket:[<ino>]'", raw))?;
    if inner.is_empty()
        || inner.starts_with('0')
        || !inner.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!(
            "FD 3 socket symlink target '{}' has non-canonical inode digits",
            raw
        ));
    }
    let ino = inner
        .parse::<u64>()
        .map_err(|e| format!("invalid FD 3 socket inode in '{}': {}", raw, e))?;
    if ino == 0 {
        return Err(format!("FD 3 socket inode in '{}' must be > 0", raw));
    }
    Ok(ino)
}

#[derive(Debug, Clone)]
struct FdTableSnapshot {
    fds: Vec<i32>,
    listen_fd_target: Option<std::path::PathBuf>,
    listen_socket_id: Option<(u64, u64)>,
    std_streams_null_verified: Option<bool>,
}

fn enumerate_fd_table(
    fd_dir: &Path,
    is_self_pid: bool,
    is_live_proc: bool,
    verify_membraned_targets: bool,
    dev_null_id: Option<(u64, u64)>,
) -> std::io::Result<FdTableSnapshot> {
    let fd_entries = fs::read_dir(fd_dir)?;
    let mut fds = Vec::new();
    for entry_res in fd_entries {
        let entry = entry_res?;
        if is_self_pid {
            if let Ok(target) = fs::read_link(entry.path()) {
                if target == fd_dir {
                    continue;
                }
            }
        }
        let raw_name = entry.file_name();
        let name = raw_name.to_str().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("non-UTF8 descriptor entry {:?} in '{}'", raw_name, fd_dir.display()),
            )
        })?;
        if name.is_empty()
            || (name.len() > 1 && name.starts_with('0'))
            || !name.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("non-canonical descriptor entry '{}' in '{}'", name, fd_dir.display()),
            ));
        }
        let fd_num = name.parse::<i32>().map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("non-numeric descriptor entry '{}' in '{}': {}", name, fd_dir.display(), e),
            )
        })?;
        fds.push(fd_num);
    }
    fds.sort_unstable();
    fds.dedup();

    let mut any_controlled_symlink = false;
    if !is_self_pid {
        for &fd_num in &fds {
            if (0..=SD_LISTEN_FDS_START).contains(&fd_num) {
                let fd_path = fd_dir.join(fd_num.to_string());
                let sym_meta = fs::symlink_metadata(&fd_path).map_err(|e| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("failed to lstat FD {} in '{}': {}", fd_num, fd_dir.display(), e),
                    )
                })?;
                if sym_meta.file_type().is_symlink() {
                    any_controlled_symlink = true;
                }
            }
        }
    }
    let enforce_symlinks = is_live_proc || any_controlled_symlink;

    let mut listen_fd_target = None;
    let mut listen_socket_id = None;
    let mut std_streams_null_verified = None;

    if !is_self_pid && verify_membraned_targets && enforce_symlinks {
        for required_fd in 0..=SD_LISTEN_FDS_START {
            if fds.binary_search(&required_fd).is_err() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "missing mandatory descriptor FD {} in '{}' (FDs 0..=3 must all remain open)",
                        required_fd,
                        fd_dir.display()
                    ),
                ));
            }
        }
        for fd_num in 0..SD_LISTEN_FDS_START {
            let fd_path = fd_dir.join(fd_num.to_string());
            let sym_meta = fs::symlink_metadata(&fd_path).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("failed to lstat FD {} in '{}': {}", fd_num, fd_dir.display(), e),
                )
            })?;
            if !sym_meta.file_type().is_symlink() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("FD {} in '{}' is not a magic symlink", fd_num, fd_dir.display()),
                ));
            }
            let target = fs::read_link(&fd_path).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "failed to readlink FD {} in '{}': {}",
                        fd_num,
                        fd_dir.display(),
                        e
                    ),
                )
            })?;
            if target != Path::new("/dev/null") {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "unauthorized capability on standard stream FD {} in '{}': target '{}' != '/dev/null'",
                        fd_num,
                        fd_dir.display(),
                        target.display()
                    ),
                ));
            }
            #[cfg(unix)]
            if is_live_proc {
                use std::os::unix::fs::{FileTypeExt, MetadataExt};
                let expected_null = dev_null_id.ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "missing supervisor '/dev/null' device identity",
                    )
                })?;
                let target_meta = fs::metadata(&fd_path).map_err(|e| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "failed to stat underlying target of FD {} in '{}': {}",
                            fd_num,
                            fd_dir.display(),
                            e
                        ),
                    )
                })?;
                if !target_meta.file_type().is_char_device()
                    || (target_meta.dev(), target_meta.ino()) != expected_null
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "standard stream FD {} in '{}' underlying object ({}:{}) does not match '/dev/null' ({}:{})",
                            fd_num,
                            fd_dir.display(),
                            target_meta.dev(),
                            target_meta.ino(),
                            expected_null.0,
                            expected_null.1
                        ),
                    ));
                }
            }
        }
        std_streams_null_verified = Some(true);
    }

    if !is_self_pid && fds.binary_search(&SD_LISTEN_FDS_START).is_ok() && enforce_symlinks {
        let fd3_path = fd_dir.join(SD_LISTEN_FDS_START.to_string());
        let sym_meta = fs::symlink_metadata(&fd3_path).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("failed to lstat FD 3 in '{}': {}", fd_dir.display(), e),
            )
        })?;
        if !sym_meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("FD 3 in '{}' is not a magic symlink", fd_dir.display()),
            ));
        }
        let target = fs::read_link(&fd3_path).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("failed to readlink FD 3 in '{}': {}", fd_dir.display(), e),
            )
        })?;
        if verify_membraned_targets {
            let sock_ino = parse_canonical_socket_link(&target).map_err(|reason| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid FD 3 in '{}': {}", fd_dir.display(), reason),
                )
            })?;
            let mut sock_dev = 0u64;
            #[cfg(unix)]
            if is_live_proc {
                use std::os::unix::fs::{FileTypeExt, MetadataExt};
                let target_meta = fs::metadata(&fd3_path).map_err(|e| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "failed to stat underlying socket of FD 3 in '{}': {}",
                            fd_dir.display(),
                            e
                        ),
                    )
                })?;
                if !target_meta.file_type().is_socket() || target_meta.ino() != sock_ino {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "FD 3 in '{}' underlying object (is_socket={}, ino={}) does not match '{}'",
                            fd_dir.display(),
                            target_meta.file_type().is_socket(),
                            target_meta.ino(),
                            target.display()
                        ),
                    ));
                }
                sock_dev = target_meta.dev();
            }
            listen_socket_id = Some((sock_dev, sock_ino));
        }
        listen_fd_target = Some(target);
    }

    Ok(FdTableSnapshot {
        fds,
        listen_fd_target,
        listen_socket_id,
        std_streams_null_verified,
    })
}

fn unescape_mountinfo_token(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if i + 3 >= bytes.len() {
                return Err(format!("truncated octal escape in mountinfo token '{}'", raw));
            }
            let d0 = bytes[i + 1];
            let d1 = bytes[i + 2];
            let d2 = bytes[i + 3];
            if !(b'0'..=b'7').contains(&d0)
                || !(b'0'..=b'7').contains(&d1)
                || !(b'0'..=b'7').contains(&d2)
            {
                return Err(format!("invalid octal escape in mountinfo token '{}'", raw));
            }
            let val =
                ((d0 - b'0') as u16) * 64 + ((d1 - b'0') as u16) * 8 + ((d2 - b'0') as u16);
            if val > 255 {
                return Err(format!("out-of-range octal escape in mountinfo token '{}'", raw));
            }
            out.push(val as u8);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|e| format!("non-UTF8 unescaped mountinfo token '{}': {}", raw, e))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountProjectionSnapshot {
    mounted_entries: BTreeSet<String>,
    shaper_mounts_detail: Vec<(String, String, String, String)>,
    root_dev_id: Option<String>,
}

fn format_linux_dev_id(raw: u64) -> String {
    let major = (((raw >> 32) & 0xffff_f000) | ((raw >> 8) & 0x0000_0fff)) as u32;
    let minor = (((raw >> 12) & 0xffff_ff00) | (raw & 0x0000_00ff)) as u32;
    format!("{}:{}", major, minor)
}

/// Verifies that all `/sys/fs/cgroup` and `cgroup*` mounts visible to `pid` are mounted read-only (`ro`),
/// reading `<proc_root>/<pid>/mountinfo` and falling back to `<proc_root>/self/mountinfo`
/// only in synthetic fixture roots (`proc_root != "/proc"`).
pub fn verify_cgroup_mounts_readonly(proc_root: &Path, pid: u32) -> Result<(), String> {
    let pid_mountinfo = proc_root.join(pid.to_string()).join("mountinfo");
    let raw = match fs::read_to_string(&pid_mountinfo) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && proc_root != Path::new("/proc") => {
            let self_mountinfo = proc_root.join("self/mountinfo");
            fs::read_to_string(&self_mountinfo).map_err(|se| {
                format!(
                    "failed to read '{}' or fixture fallback '{}': {}",
                    pid_mountinfo.display(),
                    self_mountinfo.display(),
                    se
                )
            })?
        }
        Err(e) => {
            return Err(format!(
                "failed to read '{}': {}",
                pid_mountinfo.display(),
                e
            ))
        }
    };

    let mut saw_cgroup_mount = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields: Vec<&str> = trimmed.split_ascii_whitespace().collect();
        if fields.len() < 8 {
            return Err(format!("malformed mountinfo line '{}'", trimmed));
        }
        let sep_idx = fields[6..]
            .iter()
            .position(|&tok| tok == "-")
            .map(|idx| idx + 6);
        let fs_type = sep_idx
            .and_then(|idx| fields.get(idx + 1).copied())
            .unwrap_or_default();
        let mount_point = unescape_mountinfo_token(fields[4])?;
        let mount_opts = fields[5];
        if mount_point == "/sys/fs/cgroup"
            || mount_point.starts_with("/sys/fs/cgroup/")
            || fs_type.starts_with("cgroup")
        {
            if mount_point == "/sys/fs/cgroup" || mount_point.starts_with("/sys/fs/cgroup/") {
                saw_cgroup_mount = true;
            }
            if !mount_opts.split(',').any(|o| o == "ro") {
                return Err(format!(
                    "cgroup mount '{}' (fs={}) is not read-only (options: '{}')",
                    mount_point, fs_type, mount_opts
                ));
            }
        }
    }
    if !saw_cgroup_mount {
        return Err("no '/sys/fs/cgroup' mount entry found in mountinfo".to_string());
    }
    Ok(())
}

fn parse_and_validate_mountinfo(
    mountinfo_raw: &str,
    is_membraned_subject: bool,
    require_live_fk_isolation: bool,
) -> Result<MountProjectionSnapshot, String> {
    let mut mounted_entries = BTreeSet::new();
    let mut shaper_mounts_detail = Vec::new();
    let mut root_mount: Option<(String, String, String)> = None;
    let mut run_dev_id: Option<String> = None;
    let mut shaper_dir_mount: Option<(String, String, String)> = None;
    let mut shaper_bus_mount: Option<(String, String, String)> = None;
    let mut cgroup_top_ro: Option<bool> = None;
    let mut socket_backing_devs = BTreeSet::new();
    let mut other_mounts: Vec<(String, String, String)> = Vec::new();

    for line in mountinfo_raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields: Vec<&str> = trimmed.split_ascii_whitespace().collect();
        if fields.len() < 8 {
            return Err(format!("malformed mountinfo line '{}'", trimmed));
        }
        let sep_idx = fields[6..]
            .iter()
            .position(|&tok| tok == "-")
            .map(|idx| idx + 6)
            .ok_or_else(|| format!("missing '-' separator in mountinfo line '{}'", trimmed))?;
        if sep_idx + 1 >= fields.len() {
            return Err(format!("missing filesystem type in mountinfo line '{}'", trimmed));
        }

        let dev_id = fields[2].to_string();
        let mount_root = unescape_mountinfo_token(fields[3])?;
        let mount_point = unescape_mountinfo_token(fields[4])?;
        let mount_opts = fields[5];
        let fs_type = fields[sep_idx + 1].to_string();

        if mount_point == "/sys/fs/cgroup"
            || mount_point.starts_with("/sys/fs/cgroup/")
            || fs_type.starts_with("cgroup")
        {
            let is_ro = mount_opts.split(',').any(|o| o == "ro");
            if (is_membraned_subject || require_live_fk_isolation) && !is_ro {
                return Err(format!(
                    "cgroup mount '{}' (fs={}) is not read-only (options: '{}')",
                    mount_point, fs_type, mount_opts
                ));
            }
            if mount_point == "/sys/fs/cgroup" {
                cgroup_top_ro = Some(is_ro);
            }
        }

        if mount_point == "/" {
            if is_membraned_subject && root_mount.is_some() {
                return Err(
                    "duplicate '/' root mount detected in mountinfo (overmounted root)".to_string(),
                );
            }
            if is_membraned_subject && mount_root != "/" {
                return Err(format!(
                    "'/' mount must use filesystem root '/', observed '{}'",
                    mount_root
                ));
            }
            root_mount = Some((dev_id, mount_root, fs_type));
        } else if mount_point == "/run" {
            run_dev_id = Some(dev_id);
        } else if mount_point == "/run/shaper" {
            if is_membraned_subject && shaper_dir_mount.is_some() {
                return Err("duplicate '/run/shaper' mount detected in mountinfo".to_string());
            }
            if is_membraned_subject && mount_root != "/" {
                return Err(format!(
                    "'/run/shaper' mount must use isolated filesystem root '/', observed '{}'",
                    mount_root
                ));
            }
            shaper_dir_mount = Some((dev_id, mount_root, fs_type));
        } else if mount_point.starts_with("/run/shaper/") {
            // Record EVERY projected mount under `/run/shaper/` unconditionally without filtering `.sock`,
            // so non-`.sock` projections (e.g. `/run/shaper/vault-access`) are never hidden.
            if is_membraned_subject && !mounted_entries.insert(mount_point.clone()) {
                return Err(format!(
                    "duplicate socket projection mount '{}' in mountinfo",
                    mount_point
                ));
            }
            mounted_entries.insert(mount_point.clone());
            let rel = &mount_point["/run/shaper/".len()..];
            if rel.is_empty() || rel.contains('/') {
                return Err(format!(
                    "nested or empty projection path '{}' under '/run/shaper/' is forbidden",
                    mount_point
                ));
            }
            let src_name = Path::new(&mount_root).file_name().and_then(|s| s.to_str());
            let dst_name = Path::new(&mount_point).file_name().and_then(|s| s.to_str());
            if mount_root == "/" || src_name.is_none() || src_name != dst_name {
                return Err(format!(
                    "socket mount source/target alias mismatch: mount_root '{}' projected onto '{}'",
                    mount_root, mount_point
                ));
            }
            if require_live_fk_isolation {
                let dname = dst_name.unwrap_or_default();
                let allowed_src_a = format!("/{}", dname);
                let allowed_src_b = format!("/shaper_bus/{}", dname);
                let allowed_src_c = format!("/run/shaper_bus/{}", dname);
                if mount_root != allowed_src_a
                    && mount_root != allowed_src_b
                    && mount_root != allowed_src_c
                {
                    return Err(format!(
                        "unexpected socket bind-mount source '{}' for '{}'",
                        mount_root, mount_point
                    ));
                }
            }
            socket_backing_devs.insert(dev_id.clone());
            shaper_mounts_detail.push((dev_id, mount_root, mount_point, fs_type));
        } else if mount_point == "/run/shaper_bus" {
            if is_membraned_subject && shaper_bus_mount.is_some() {
                return Err("duplicate '/run/shaper_bus' mount detected in mountinfo".to_string());
            }
            if is_membraned_subject && (mount_root != "/" || fs_type != "tmpfs") {
                return Err(format!(
                    "'/run/shaper_bus' must be masked by an empty root tmpfs, observed fs_type='{}' mount_root='{}'",
                    fs_type, mount_root
                ));
            }
            shaper_bus_mount = Some((dev_id, mount_root, fs_type));
        } else {
            if mount_point.starts_with("/run/shaper_bus/") {
                return Err(format!(
                    "unauthorized mount '{}' inside masked '/run/shaper_bus'",
                    mount_point
                ));
            }
            if mount_point == "/sys/fs/cgroup"
                || mount_point.starts_with("/sys/fs/cgroup/")
                || fs_type.starts_with("cgroup")
            {
                let is_ro = mount_opts.split(',').any(|o| o == "ro");
                if (is_membraned_subject || require_live_fk_isolation) && !is_ro {
                    return Err(format!(
                        "cgroup mount '{}' is not read-only (options: '{}')",
                        mount_point, mount_opts
                    ));
                }
                if mount_point == "/sys/fs/cgroup" {
                    cgroup_top_ro = Some(is_ro);
                }
            }
            if is_membraned_subject
                && (mount_root == "/shaper_bus"
                    || mount_root.starts_with("/shaper_bus/")
                    || mount_root.contains("/shaper_bus/")
                    || mount_root == "/shaper"
                    || mount_root.starts_with("/shaper/")
                    || mount_root.contains("/run/shaper")
                    || mount_root.ends_with(".sock"))
            {
                return Err(format!(
                    "unauthorized out-of-tree socket/staging-bus alias mount: '{}' -> '{}'",
                    mount_root, mount_point
                ));
            }
            other_mounts.push((dev_id, mount_root, mount_point));
        }
    }

    if require_live_fk_isolation {
        let (_, root_mroot, _) = root_mount.clone().ok_or_else(|| {
            "Framekernel organelle mountinfo is missing '/' root mount".to_string()
        })?;
        if root_mroot != "/" {
            return Err(format!(
                "Framekernel '/' root mount must be rooted at '/', observed '{}'",
                root_mroot
            ));
        }
        let (shaper_dev, shaper_root, shaper_fs) = shaper_dir_mount.ok_or_else(|| {
            "Framekernel organelle mountinfo is missing isolated '/run/shaper' tmpfs mount"
                .to_string()
        })?;
        if shaper_fs != "tmpfs" || shaper_root != "/" {
            return Err(format!(
                "Framekernel '/run/shaper' must be tmpfs rooted at '/', observed fs_type='{}' root='{}'",
                shaper_fs, shaper_root
            ));
        }
        let (bus_dev, bus_root, bus_fs) = shaper_bus_mount.ok_or_else(|| {
            "Framekernel organelle mountinfo is missing masking '/run/shaper_bus' tmpfs mount"
                .to_string()
        })?;
        if bus_fs != "tmpfs" || bus_root != "/" {
            return Err(format!(
                "Framekernel '/run/shaper_bus' must be tmpfs rooted at '/', observed fs_type='{}' root='{}'",
                bus_fs, bus_root
            ));
        }
        if shaper_dev == bus_dev {
            return Err(
                "'/run/shaper' and '/run/shaper_bus' must not share the same tmpfs superblock"
                    .to_string(),
            );
        }
        if let Some(ref rdev) = run_dev_id {
            if &shaper_dev == rdev || &bus_dev == rdev {
                return Err(format!(
                    "'/run/shaper' ({}) and '/run/shaper_bus' ({}) must be fresh tmpfs superblocks distinct from '/run' ({})",
                    shaper_dev, bus_dev, rdev
                ));
            }
        }
        for (odev, oroot, omp) in &other_mounts {
            if socket_backing_devs.contains(odev)
                || run_dev_id.as_deref() == Some(odev.as_str())
            {
                return Err(format!(
                    "unauthorized alias mount '{}' (root '{}', dev {}) shares backing superblock with '/run' staging bus",
                    omp, oroot, odev
                ));
            }
        }
        if cgroup_top_ro != Some(true) {
            return Err(
                "Framekernel organelle '/sys/fs/cgroup' mount must be remounted read-only ('ro')"
                    .to_string(),
            );
        }
    }

    Ok(MountProjectionSnapshot {
        mounted_entries,
        shaper_mounts_detail,
        root_dev_id: root_mount.map(|(d, _, _)| d),
    })
}

fn extract_cgroup_v2_rel(cg_raw: &str) -> Option<String> {
    for line in cg_raw.lines() {
        if let Some(rest) = line.strip_prefix("0::") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

fn parse_cgroup_events_frozen(events_raw: &str) -> Result<bool, String> {
    let mut frozen_val: Option<bool> = None;
    for line in events_raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("frozen") {
            if !rest.starts_with(char::is_whitespace) {
                continue;
            }
            if frozen_val.is_some() {
                return Err("duplicate 'frozen' field in cgroup.events".to_string());
            }
            match rest.trim() {
                "0" => frozen_val = Some(false),
                "1" => frozen_val = Some(true),
                other => {
                    return Err(format!(
                        "malformed 'frozen' value '{}' in cgroup.events",
                        other
                    ));
                }
            }
        }
    }
    frozen_val.ok_or_else(|| "missing 'frozen' field in cgroup.events".to_string())
}

/// RAII supervisor quiescence barrier over cgroup v2 `cgroup.freeze` + `cgroup.events`.
/// Freezes the target organelle's entire cgroup subtree before `/proc` attestation reads begin,
/// waits until `cgroup.events` confirms `frozen 1` (all live threads parked off-CPU), verifies
/// freeze integrity after all snapshot reads finish, and thaws (`0`) automatically on `Drop`.
struct CgroupFreezeGuard {
    freeze_path: std::path::PathBuf,
    events_path: std::path::PathBuf,
    was_already_frozen: bool,
}

impl CgroupFreezeGuard {
    fn acquire(cgroup_dir: &Path) -> Result<Self, String> {
        Self::acquire_with_initial_reader(cgroup_dir, read_proc_string_single_read)
    }

    fn acquire_with_initial_reader<F>(cgroup_dir: &Path, read_initial: F) -> Result<Self, String>
    where
        F: FnOnce(&Path) -> Result<String, std::io::Error>,
    {
        let freeze_path = cgroup_dir.join("cgroup.freeze");
        let events_path = cgroup_dir.join("cgroup.events");
        let initial_freeze_raw = read_initial(&freeze_path).map_err(|e| {
            format!(
                "failed to read initial cgroup freeze state '{}' before engaging barrier: {}",
                freeze_path.display(),
                e
            )
        })?;
        let was_already_frozen = match initial_freeze_raw.trim() {
            "0" => false,
            "1" => true,
            other => {
                return Err(format!(
                    "malformed initial cgroup.freeze state '{}' in '{}' (expected '0' or '1')",
                    other,
                    freeze_path.display()
                ));
            }
        };
        fs::write(&freeze_path, b"1\n").map_err(|e| {
            format!(
                "failed to engage cgroup freeze barrier '{}': {}",
                freeze_path.display(),
                e
            )
        })?;
        let guard = Self {
            freeze_path,
            events_path,
            was_already_frozen,
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        loop {
            let events_raw = read_proc_string_single_read(&guard.events_path).map_err(|e| {
                format!(
                    "failed to read '{}' while awaiting cgroup freeze: {}",
                    guard.events_path.display(),
                    e
                )
            })?;
            if parse_cgroup_events_frozen(&events_raw)? {
                return Ok(guard);
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "cgroup '{}' did not reach 'frozen 1' quiescence within 500 ms",
                    cgroup_dir.display()
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn verify_still_frozen(&self) -> Result<(), String> {
        let freeze_raw = read_proc_string_single_read(&self.freeze_path).map_err(|e| {
            format!(
                "failed to re-verify '{}' post-snapshot: {}",
                self.freeze_path.display(),
                e
            )
        })?;
        if freeze_raw.trim() != "1" {
            return Err(format!(
                "cgroup freeze barrier '{}' lost freeze flag during attestation (observed '{}')",
                self.freeze_path.display(),
                freeze_raw.trim()
            ));
        }
        let events_raw = read_proc_string_single_read(&self.events_path).map_err(|e| {
            format!(
                "failed to re-verify '{}' post-snapshot: {}",
                self.events_path.display(),
                e
            )
        })?;
        if !parse_cgroup_events_frozen(&events_raw)? {
            return Err(format!(
                "cgroup freeze barrier '{}' lost 'frozen 1' quiescence during attestation",
                self.events_path.display()
            ));
        }
        Ok(())
    }
}

impl Drop for CgroupFreezeGuard {
    fn drop(&mut self) {
        if !self.was_already_frozen {
            let _ = fs::write(&self.freeze_path, b"0\n");
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProcFsContextSnapshot {
    root_id: Option<(u64, u64)>,
    cwd_id: Option<(u64, u64)>,
    cwd_verified: bool,
}

enum FsLinkInspectOutcome {
    Ok(ProcFsContextSnapshot),
    TransientExit,
    Invalid(String),
}

fn inspect_proc_fs_context_links(
    proc_entry_dir: &Path,
    is_membraned_subject: bool,
    require_live_magic_links: bool,
    is_live_proc: bool,
) -> FsLinkInspectOutcome {
    let root_link = proc_entry_dir.join("root");
    let cwd_link = proc_entry_dir.join("cwd");

    let root_id: Option<(u64, u64)> = match fs::symlink_metadata(&root_link) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !require_live_magic_links => None,
        Err(e) if is_transient_thread_exit_error(&e, is_live_proc) && is_live_proc => {
            return FsLinkInspectOutcome::TransientExit;
        }
        Err(e) => {
            return FsLinkInspectOutcome::Invalid(format!(
                "failed to stat root entry '{}': {}",
                root_link.display(),
                e
            ));
        }
        Ok(lmeta) => {
            if require_live_magic_links && !lmeta.file_type().is_symlink() {
                return FsLinkInspectOutcome::Invalid(format!(
                    "expected magic symlink at '{}', observed {:?}",
                    root_link.display(),
                    lmeta.file_type()
                ));
            }
            if require_live_magic_links && is_membraned_subject {
                match fs::read_link(&root_link) {
                    Err(e) if is_transient_thread_exit_error(&e, is_live_proc) && is_live_proc => {
                        return FsLinkInspectOutcome::TransientExit;
                    }
                    Err(e) => {
                        return FsLinkInspectOutcome::Invalid(format!(
                            "failed to readlink '{}': {}",
                            root_link.display(),
                            e
                        ));
                    }
                    Ok(target) if target != Path::new("/") => {
                        return FsLinkInspectOutcome::Invalid(format!(
                            "non-canonical root symlink target '{}' on '{}' (expected '/')",
                            target.display(),
                            root_link.display()
                        ));
                    }
                    Ok(_) => {}
                }
            }
            match fs::metadata(&root_link) {
                Err(e) if is_transient_thread_exit_error(&e, is_live_proc) && is_live_proc => {
                    return FsLinkInspectOutcome::TransientExit;
                }
                Err(e) => {
                    return FsLinkInspectOutcome::Invalid(format!(
                        "failed to resolve root target '{}': {}",
                        root_link.display(),
                        e
                    ));
                }
                Ok(rmeta) => {
                    if !rmeta.file_type().is_dir() {
                        return FsLinkInspectOutcome::Invalid(format!(
                            "resolved root '{}' is not a directory",
                            root_link.display()
                        ));
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        Some((rmeta.dev(), rmeta.ino()))
                    }
                    #[cfg(not(unix))]
                    {
                        Some((0, 0))
                    }
                }
            }
        }
    };

    let cwd_id: Option<(u64, u64)> = match fs::symlink_metadata(&cwd_link) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !require_live_magic_links => None,
        Err(e) if is_transient_thread_exit_error(&e, is_live_proc) && is_live_proc => {
            return FsLinkInspectOutcome::TransientExit;
        }
        Err(e) => {
            return FsLinkInspectOutcome::Invalid(format!(
                "failed to stat cwd entry '{}': {}",
                cwd_link.display(),
                e
            ));
        }
        Ok(lmeta) => {
            if require_live_magic_links && !lmeta.file_type().is_symlink() {
                return FsLinkInspectOutcome::Invalid(format!(
                    "expected magic symlink at '{}', observed {:?}",
                    cwd_link.display(),
                    lmeta.file_type()
                ));
            }
            if is_membraned_subject && lmeta.file_type().is_symlink() {
                let cwd_target = match fs::read_link(&cwd_link) {
                    Err(e) if is_transient_thread_exit_error(&e, is_live_proc) && is_live_proc => {
                        return FsLinkInspectOutcome::TransientExit;
                    }
                    Err(e) => {
                        return FsLinkInspectOutcome::Invalid(format!(
                            "failed to readlink '{}': {}",
                            cwd_link.display(),
                            e
                        ));
                    }
                    Ok(t) => t,
                };
                if require_live_magic_links {
                    if cwd_target != Path::new("/") {
                        return FsLinkInspectOutcome::Invalid(format!(
                            "unauthorized working directory '{}' on '{}' (expected '/')",
                            cwd_target.display(),
                            cwd_link.display()
                        ));
                    }
                } else {
                    let root_target = fs::read_link(&root_link).ok();
                    let matches_root = cwd_target == Path::new("/")
                        || cwd_target == root_link
                        || root_target.as_deref() == Some(cwd_target.as_path());
                    if !matches_root {
                        return FsLinkInspectOutcome::Invalid(format!(
                            "unauthorized working directory '{}' on '{}' (expected '/' or active root)",
                            cwd_target.display(),
                            cwd_link.display()
                        ));
                    }
                }
            }
            match fs::metadata(&cwd_link) {
                Err(e) if is_transient_thread_exit_error(&e, is_live_proc) && is_live_proc => {
                    return FsLinkInspectOutcome::TransientExit;
                }
                Err(e) => {
                    return FsLinkInspectOutcome::Invalid(format!(
                        "failed to resolve cwd target '{}': {}",
                        cwd_link.display(),
                        e
                    ));
                }
                Ok(cmeta) => {
                    if !cmeta.file_type().is_dir() {
                        return FsLinkInspectOutcome::Invalid(format!(
                            "resolved cwd '{}' is not a directory",
                            cwd_link.display()
                        ));
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        Some((cmeta.dev(), cmeta.ino()))
                    }
                    #[cfg(not(unix))]
                    {
                        Some((0, 0))
                    }
                }
            }
        }
    };

    let mut cwd_verified = false;
    if is_membraned_subject {
        match (cwd_id, root_id) {
            (Some(cid), Some(rid)) => {
                if cid != rid {
                    return FsLinkInspectOutcome::Invalid(format!(
                        "working directory '{}' ({}:{}) diverges from root '{}' ({}:{}) — masked or out-of-root cwd retention is forbidden",
                        cwd_link.display(),
                        cid.0,
                        cid.1,
                        root_link.display(),
                        rid.0,
                        rid.1
                    ));
                }
                cwd_verified = true;
            }
            _ if require_live_magic_links => {
                return FsLinkInspectOutcome::Invalid(format!(
                    "missing mandatory 'root'/'cwd' magic symlinks in '{}'",
                    proc_entry_dir.display()
                ));
            }
            (Some(_), None) => {
                return FsLinkInspectOutcome::Invalid(format!(
                    "cannot verify '{}' provenance without corresponding '{}' directory identity",
                    cwd_link.display(),
                    root_link.display()
                ));
            }
            _ => {}
        }
    }

    FsLinkInspectOutcome::Ok(ProcFsContextSnapshot {
        root_id,
        cwd_id,
        cwd_verified,
    })
}

fn inspect_proc_root_shaper_dir(
    root_link: &Path,
    is_membraned_subject: bool,
    require_root_link: bool,
    approved_staging_bus_dir: Option<&Path>,
) -> Result<Option<BTreeSet<String>>, String> {
    match fs::symlink_metadata(root_link) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !require_root_link => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to stat root link '{}': {}",
                root_link.display(),
                e
            ));
        }
        Ok(_) => {}
    }

    let mut discovered = BTreeSet::new();
    let root_shaper_dir = root_link.join("run").join("shaper");
    match fs::read_dir(&root_shaper_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !is_membraned_subject => {}
        Err(e) => {
            return Err(format!(
                "failed to enumerate '{}': {}",
                root_shaper_dir.display(),
                e
            ));
        }
        Ok(entries) => {
            for entry_res in entries {
                let entry = entry_res.map_err(|e| {
                    format!(
                        "directory entry error in '{}': {}",
                        root_shaper_dir.display(),
                        e
                    )
                })?;
                let raw_name = entry.file_name();
                let name = raw_name.to_str().ok_or_else(|| {
                    format!(
                        "non-UTF8 entry {:?} inside '{}'",
                        raw_name,
                        root_shaper_dir.display()
                    )
                })?;
                let entry_path = entry.path();
                let meta = fs::symlink_metadata(&entry_path).map_err(|e| {
                    format!(
                        "failed to stat '{}' inside '/run/shaper': {}",
                        entry_path.display(),
                        e
                    )
                })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{FileTypeExt, MetadataExt};
                    if !meta.file_type().is_socket() {
                        return Err(format!(
                            "non-socket entry '{}' (file_type={:?}) detected inside '{}'",
                            name,
                            meta.file_type(),
                            root_shaper_dir.display()
                        ));
                    }
                    if is_membraned_subject {
                        if let Some(bus_dir) = approved_staging_bus_dir {
                            let src_sock = bus_dir.join(name);
                            let src_meta = fs::symlink_metadata(&src_sock).map_err(|e| {
                                format!(
                                    "visible socket '/run/shaper/{}' has no approved staging-bus source '{}': {}",
                                    name,
                                    src_sock.display(),
                                    e
                                )
                            })?;
                            if !src_meta.file_type().is_socket()
                                || (meta.dev(), meta.ino()) != (src_meta.dev(), src_meta.ino())
                            {
                                return Err(format!(
                                    "unprovenanced or locally-created socket '/run/shaper/{}' ({}:{}) does not match approved staging-bus source '{}' ({}:{})",
                                    name,
                                    meta.dev(),
                                    meta.ino(),
                                    src_sock.display(),
                                    src_meta.dev(),
                                    src_meta.ino()
                                ));
                            }
                        }
                    }
                }
                let _ = meta;
                // Record EVERY entry inside `<root>/run/shaper` without `.ends_with(".sock")` filtering.
                discovered.insert(format!("/run/shaper/{}", name));
            }
        }
    }

    if is_membraned_subject {
        let root_bus_dir = root_link.join("run").join("shaper_bus");
        match fs::read_dir(&root_bus_dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to inspect staging bus directory '{}': {}",
                    root_bus_dir.display(),
                    e
                ));
            }
            Ok(bus_entries) => {
                for entry_res in bus_entries {
                    let entry = entry_res.map_err(|e| {
                        format!(
                            "directory entry error in '{}': {}",
                            root_bus_dir.display(),
                            e
                        )
                    })?;
                    return Err(format!(
                        "unmasked staging socket entry '{}' visible inside '{}'",
                        entry.file_name().to_string_lossy(),
                        root_bus_dir.display()
                    ));
                }
            }
        }
    }

    Ok(Some(discovered))
}

#[derive(Debug)]
struct ThreadSnapshotRecord {
    status: ProcStatusRecord,
    fd_table: Option<FdTableSnapshot>,
    mountinfo_raw: Option<String>,
    cgroup_raw: Option<String>,
    root_entries: Option<BTreeSet<String>>,
    fs_ctx: ProcFsContextSnapshot,
    tid: u32,
}

/// Inspects a Linux `/proc/<pid>` and cgroup v2 hierarchy rooted at `proc_root` and `cgroup_root`
/// using pure safe `std::fs` (`#![forbid(unsafe_code)]`) for the supervisor-specified `expected_unit`
/// to construct a `PostExecAttestation` (`v2.5.3`).
pub fn inspect_linux_proc_attestation_from_roots(
    proc_root: &Path,
    cgroup_root: &Path,
    pid: u32,
    expected_unit: &str,
    plan_hash: &str,
) -> Result<PostExecAttestation, PureMembraneError> {
    let is_live_proc = proc_root == Path::new("/proc");
    let is_self_pid = pid == std::process::id();
    let default_bus = if is_live_proc && !is_self_pid {
        Some(Path::new("/run/shaper_bus"))
    } else {
        None
    };
    inspect_linux_proc_attestation_from_roots_with_bus(
        proc_root,
        cgroup_root,
        default_bus,
        pid,
        expected_unit,
        plan_hash,
    )
}

/// Same as `inspect_linux_proc_attestation_from_roots`, additionally verifying `(st_dev, st_ino)`
/// provenance of every visible `<root>/run/shaper/<name>` socket against `approved_staging_bus_dir`
/// whenever provided.
pub fn inspect_linux_proc_attestation_from_roots_with_bus(
    proc_root: &Path,
    cgroup_root: &Path,
    approved_staging_bus_dir: Option<&Path>,
    pid: u32,
    expected_unit: &str,
    plan_hash: &str,
) -> Result<PostExecAttestation, PureMembraneError> {
    let organelle = expected_unit.trim().to_string();
    if organelle.is_empty() {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: format!("pid-{}", pid),
            reason: "supervisor must provide a non-empty expected organelle unit name".to_string(),
        });
    }
    let pid_dir = proc_root.join(pid.to_string());
    let is_live_proc = proc_root == Path::new("/proc");
    let is_self_pid = pid == std::process::id();

    // 0. Acquire supervisor-controlled cgroup v2 freeze quiescence barrier (`cgroup.freeze` -> `frozen 1`)
    // BEFORE reading any `/proc/<pid>/*` or `/proc/<pid>/task/<tid>/*` state so no live organelle thread
    // can concurrently mutate descriptor tables, mounts, root directories, or thread membership mid-snapshot.
    let pre_cgroup_path = pid_dir.join("cgroup");
    let freeze_guard: Option<CgroupFreezeGuard> = if is_live_proc && !is_self_pid {
        let pre_cg_raw = read_proc_string_single_read(&pre_cgroup_path).map_err(|e| {
            PureMembraneError::PostExecAttestationFailed {
                organelle: organelle.clone(),
                reason: format!("failed to read '{}': {}", pre_cgroup_path.display(), e),
            }
        })?;
        let rel_raw = extract_cgroup_v2_rel(&pre_cg_raw).ok_or_else(|| {
            PureMembraneError::PostExecAttestationFailed {
                organelle: organelle.clone(),
                reason: format!(
                    "missing cgroup v2 ('0::') entry in '{}'",
                    pre_cgroup_path.display()
                ),
            }
        })?;
        let rel_trimmed = rel_raw.trim_start_matches('/');
        if rel_trimmed.is_empty() {
            // Root cgroup `0::/` cannot be frozen and is unconditionally rejected as `RootCgroupUnbounded`.
            None
        } else {
            if !Path::new(rel_trimmed)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: organelle.clone(),
                    reason: format!(
                        "malformed cgroup v2 relative path '{}' in '{}'",
                        rel_raw,
                        pre_cgroup_path.display()
                    ),
                });
            }
            let cg_dir = cgroup_root.join(rel_trimmed);
            let guard = CgroupFreezeGuard::acquire(&cg_dir).map_err(|reason| {
                PureMembraneError::PostExecAttestationFailed {
                    organelle: organelle.clone(),
                    reason,
                }
            })?;
            let frozen_cg_raw = read_proc_string_single_read(&pre_cgroup_path).map_err(|e| {
                PureMembraneError::PostExecAttestationFailed {
                    organelle: organelle.clone(),
                    reason: format!(
                        "failed to re-read '{}' under cgroup freeze: {}",
                        pre_cgroup_path.display(),
                        e
                    ),
                }
            })?;
            if extract_cgroup_v2_rel(&frozen_cg_raw).as_deref() != Some(rel_raw.as_str()) {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: organelle.clone(),
                    reason: format!(
                        "PID {} migrated cgroup concurrently while engaging cgroup.freeze",
                        pid
                    ),
                });
            }
            Some(guard)
        }
    } else if !is_live_proc {
        if let Ok(pre_cg_raw) = read_proc_string_single_read(&pre_cgroup_path) {
            if let Some(rel_raw) = extract_cgroup_v2_rel(&pre_cg_raw) {
                let rel_trimmed = rel_raw.trim_start_matches('/');
                if !rel_trimmed.is_empty()
                    && Path::new(rel_trimmed)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                {
                    let cg_dir = cgroup_root.join(rel_trimmed);
                    if cg_dir.join("cgroup.freeze").exists() {
                        Some(CgroupFreezeGuard::acquire(&cg_dir).map_err(|reason| {
                            PureMembraneError::PostExecAttestationFailed {
                                organelle: organelle.clone(),
                                reason,
                            }
                        })?)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    // 1. Parse /proc/<pid>/status AND obtain a complete, stabilized snapshot across /proc/<pid>/task/*
    // covering per-thread `status`, `fd` (preventing `unshare(CLONE_FILES)` descriptor smuggling),
    // `mountinfo` (preventing per-thread `unshare(CLONE_NEWNS)` divergence), and `cgroup`.
    let status_path = pid_dir.join("status");
    let status_raw = read_proc_string_single_read(&status_path).map_err(|e| {
        PureMembraneError::PostExecAttestationFailed {
            organelle: organelle.clone(),
            reason: format!("failed to read '{}': {}", status_path.display(), e),
        }
    })?;

    let main_rec = parse_proc_status_record(&status_raw).map_err(|reason| {
        PureMembraneError::PostExecAttestationFailed {
            organelle: organelle.clone(),
            reason: format!("invalid '{}': {}", status_path.display(), reason),
        }
    })?;

    // Parse `/proc/<pid>/environ` up front so `is_membraned_subject` is known before the per-thread pass.
    let mut env_unit_seen: Option<String> = None;
    let mut observed_plan_hash = String::new();
    let expected_memory_max_bytes: u64 = DEFAULT_ORGANELLE_MEMORY_MAX_BYTES;
    let mut env_io_uring_blocked: Option<bool> = None;
    let mut env_abstract_unix_blocked: Option<bool> = None;
    let _ = plan_hash;

    let environ_path = pid_dir.join("environ");
    let env_bytes = read_proc_bytes_single_read(&environ_path).map_err(|e| {
        PureMembraneError::PostExecAttestationFailed {
            organelle: organelle.clone(),
            reason: format!("failed to read '{}': {}", environ_path.display(), e),
        }
    })?;
    let env_str = String::from_utf8_lossy(&env_bytes);
    for entry in env_str.split(|c| c == '\0' || c == '\n') {
        if let Some(val) = entry.strip_prefix("SHAPER_ORGANELLE_UNIT=") {
            env_unit_seen = Some(val.trim().to_string());
        } else if let Some(val) = entry.strip_prefix("SHAPER_PLAN_HASH=") {
            if !val.trim().is_empty() {
                observed_plan_hash = val.trim().to_string();
            }
        } else if let Some(val) = entry.strip_prefix("SHAPER_IO_URING_BLOCKED=") {
            env_io_uring_blocked =
                Some(val.trim() == "1" || val.trim().eq_ignore_ascii_case("true"));
        } else if let Some(val) = entry.strip_prefix("SHAPER_ABSTRACT_UNIX_BLOCKED=") {
            env_abstract_unix_blocked =
                Some(val.trim() == "1" || val.trim().eq_ignore_ascii_case("true"));
        }
    }
    let pre_membraned_hint = main_rec.shaper_cap_mask.is_some() || !observed_plan_hash.is_empty();
    let dev_null_id: Option<(u64, u64)> = if is_live_proc && !is_self_pid {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            let null_meta = fs::metadata("/dev/null").map_err(|e| {
                PureMembraneError::PostExecAttestationFailed {
                    organelle: organelle.clone(),
                    reason: format!("failed to stat supervisor '/dev/null': {}", e),
                }
            })?;
            if !null_meta.file_type().is_char_device() {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: organelle.clone(),
                    reason: "supervisor '/dev/null' is not a character device".to_string(),
                });
            }
            Some((null_meta.dev(), null_meta.ino()))
        }
        #[cfg(not(unix))]
        {
            None
        }
    } else {
        None
    };

    let proc_name = organelle.clone();
    let mut records = vec![main_rec];
    let mut thread_snapshots: Vec<ThreadSnapshotRecord> = Vec::new();

    let task_dir = pid_dir.join("task");
    let attested_threads = match fs::read_dir(&task_dir) {
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && !is_live_proc
                && records[0].shaper_cap_mask.is_none() =>
        {
            // Synthetic v2.5.2 single-record unit test roots may omit `task/` when not in Framekernel mode.
            1usize
        }
        Err(e) => {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: proc_name,
                reason: format!("failed to inspect '{}': {}", task_dir.display(), e),
            });
        }
        Ok(initial_iter) => {
            drop(initial_iter);
            const MAX_TASK_SNAPSHOT_ATTEMPTS: usize = 16;
            let mut stabilized: Option<(Vec<ThreadSnapshotRecord>, usize)> = None;

            for _attempt in 0..MAX_TASK_SNAPSHOT_ATTEMPTS {
                let tids_before = read_sorted_task_tids(&task_dir).map_err(|reason| {
                    PureMembraneError::PostExecAttestationFailed {
                        organelle: proc_name.clone(),
                        reason,
                    }
                })?;

                let mut snap_threads = Vec::with_capacity(tids_before.len());
                let mut vanished_tids = Vec::new();

                for &tid in &tids_before {
                    let tid_dir = task_dir.join(tid.to_string());
                    let thread_status_path = tid_dir.join("status");
                    let parsed_status = match read_proc_string_single_read(&thread_status_path) {
                        Ok(t_raw) => parse_proc_status_record(&t_raw).map_err(|reason| {
                            PureMembraneError::PostExecAttestationFailed {
                                organelle: proc_name.clone(),
                                reason: format!(
                                    "invalid '{}': {}",
                                    thread_status_path.display(),
                                    reason
                                ),
                            }
                        })?,
                        Err(e) if is_transient_thread_exit_error(&e, is_live_proc) => {
                            vanished_tids.push(tid);
                            continue;
                        }
                        Err(e) => {
                            return Err(PureMembraneError::PostExecAttestationFailed {
                                organelle: proc_name,
                                reason: format!(
                                    "failed to read '{}': {}",
                                    thread_status_path.display(),
                                    e
                                ),
                            });
                        }
                    };

                    let tid_membraned = pre_membraned_hint || parsed_status.shaper_cap_mask.is_some();

                    // Per-TID descriptor table (`task/<tid>/fd`): mandatory on live `/proc` and whenever present in fixtures.
                    let tid_fd_dir = tid_dir.join("fd");
                    let fd_table = match enumerate_fd_table(
                        &tid_fd_dir,
                        is_self_pid,
                        is_live_proc,
                        tid_membraned,
                        dev_null_id,
                    ) {
                        Ok(snap) => Some(snap),
                        Err(e) if is_transient_thread_exit_error(&e, is_live_proc) => {
                            if is_live_proc {
                                vanished_tids.push(tid);
                                continue;
                            }
                            None
                        }
                        Err(e) => {
                            return Err(PureMembraneError::PostExecAttestationFailed {
                                organelle: proc_name,
                                reason: format!(
                                    "failed to inspect thread fd table '{}': {}",
                                    tid_fd_dir.display(),
                                    e
                                ),
                            });
                        }
                    };

                    // Per-TID mountinfo (`task/<tid>/mountinfo`): mandatory on live `/proc` and whenever present in fixtures.
                    let tid_mountinfo_path = tid_dir.join("mountinfo");
                    let mountinfo_raw = match read_proc_string_single_read(&tid_mountinfo_path) {
                        Ok(m_raw) => Some(m_raw),
                        Err(e) if is_transient_thread_exit_error(&e, is_live_proc) => {
                            if is_live_proc {
                                vanished_tids.push(tid);
                                continue;
                            }
                            None
                        }
                        Err(e) => {
                            return Err(PureMembraneError::PostExecAttestationFailed {
                                organelle: proc_name,
                                reason: format!(
                                    "failed to read '{}': {}",
                                    tid_mountinfo_path.display(),
                                    e
                                ),
                            });
                        }
                    };

                    // Per-TID cgroup (`task/<tid>/cgroup`): mandatory on live `/proc` and whenever present in fixtures.
                    let tid_cgroup_path = tid_dir.join("cgroup");
                    let cgroup_raw = match read_proc_string_single_read(&tid_cgroup_path) {
                        Ok(c_raw) => Some(c_raw),
                        Err(e) if is_transient_thread_exit_error(&e, is_live_proc) => {
                            if is_live_proc {
                                vanished_tids.push(tid);
                                continue;
                            }
                            None
                        }
                        Err(e) => {
                            return Err(PureMembraneError::PostExecAttestationFailed {
                                organelle: proc_name,
                                reason: format!(
                                    "failed to read '{}': {}",
                                    tid_cgroup_path.display(),
                                    e
                                ),
                            });
                        }
                    };

                    // Per-TID root (`task/<tid>/root`): mandatory on live `/proc` (`require_root_link = is_live_proc`).
                    let tid_root_path = tid_dir.join("root");
                    let root_entries = match fs::symlink_metadata(&tid_root_path) {
                        Err(e) if is_transient_thread_exit_error(&e, is_live_proc) => {
                            if is_live_proc {
                                vanished_tids.push(tid);
                                continue;
                            }
                            None
                        }
                        Err(e) => {
                            return Err(PureMembraneError::PostExecAttestationFailed {
                                organelle: proc_name,
                                reason: format!(
                                    "failed to stat root link '{}': {}",
                                    tid_root_path.display(),
                                    e
                                ),
                            });
                        }
                        Ok(_) => inspect_proc_root_shaper_dir(
                            &tid_root_path,
                            tid_membraned,
                            is_live_proc,
                            approved_staging_bus_dir,
                        )
                        .map_err(|reason| PureMembraneError::PostExecAttestationFailed {
                            organelle: proc_name.clone(),
                            reason,
                        })?,
                    };

                    let fs_ctx = match inspect_proc_fs_context_links(
                        &tid_dir,
                        tid_membraned,
                        is_live_proc && !is_self_pid,
                        is_live_proc,
                    ) {
                        FsLinkInspectOutcome::Ok(ctx) => ctx,
                        FsLinkInspectOutcome::TransientExit => {
                            vanished_tids.push(tid);
                            continue;
                        }
                        FsLinkInspectOutcome::Invalid(reason) => {
                            return Err(PureMembraneError::PostExecAttestationFailed {
                                organelle: proc_name,
                                reason,
                            });
                        }
                    };

                    snap_threads.push(ThreadSnapshotRecord {
                        status: parsed_status,
                        fd_table,
                        mountinfo_raw,
                        cgroup_raw,
                        root_entries,
                        fs_ctx,
                        tid,
                    });
                }

                let tids_after = read_sorted_task_tids(&task_dir).map_err(|reason| {
                    PureMembraneError::PostExecAttestationFailed {
                        organelle: proc_name.clone(),
                        reason,
                    }
                })?;

                if vanished_tids.is_empty() && tids_before == tids_after {
                    let count = tids_after.len();
                    stabilized = Some((snap_threads, count));
                    break;
                }

                // In synthetic fixtures (`!is_live_proc`), if a live thread directory omits `status`, fail closed immediately.
                // On live `/proc`, allow a brief 1 ms retry so an exiting thread between `exit_task_namespaces()` and
                // `release_task()` finishes reaping; if still unresolved after `MAX_TASK_SNAPSHOT_ATTEMPTS`, `stabilized`
                // stays `None` and fails closed.
                if !is_live_proc {
                    for vanished in &vanished_tids {
                        if tids_after.binary_search(vanished).is_ok() {
                            return Err(PureMembraneError::PostExecAttestationFailed {
                                organelle: proc_name,
                                reason: format!(
                                    "missing per-thread procfs state for live thread {} in '{}'",
                                    vanished,
                                    task_dir.display()
                                ),
                            });
                        }
                    }
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }

            let (snaps, count) = stabilized.ok_or_else(|| {
                PureMembraneError::PostExecAttestationFailed {
                    organelle: proc_name.clone(),
                    reason: format!(
                        "thread-group '{}' did not stabilize within {} snapshots",
                        task_dir.display(),
                        MAX_TASK_SNAPSHOT_ATTEMPTS
                    ),
                }
            })?;
            for s in &snaps {
                records.push(ProcStatusRecord {
                    seccomp_mode: s.status.seccomp_mode,
                    no_new_privs: s.status.no_new_privs,
                    shaper_cap_mask: s.status.shaper_cap_mask,
                    uid_summary: s.status.uid_summary,
                    caps_eff: s.status.caps_eff,
                    caps_prm: s.status.caps_prm,
                });
            }
            thread_snapshots = snaps;
            count
        }
    };

    let thread_count_attested = Some(attested_threads);
    let min_seccomp_mode = records.iter().map(|r| r.seccomp_mode).min().unwrap_or(0);
    let min_no_new_privs = records.iter().map(|r| r.no_new_privs).min().unwrap_or(0);

    let has_any_shaper_mask = records.iter().any(|r| r.shaper_cap_mask.is_some());
    if has_any_shaper_mask {
        for r in &records {
            if r.shaper_cap_mask.is_none()
                || r.uid_summary.is_none()
                || r.caps_eff.is_none()
                || r.caps_prm.is_none()
            {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle: proc_name,
                    reason: "incomplete Framekernel status record across thread group (missing ShaperCapMask, Uid, CapEff, or CapPrm)".to_string(),
                });
            }
        }
    }

    let has_any_uid = records.iter().any(|r| r.uid_summary.is_some());
    if has_any_uid && records.iter().any(|r| r.uid_summary.is_none()) {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: proc_name,
            reason: "inconsistent 'Uid:' presence across thread group status records".to_string(),
        });
    }

    let has_any_caps = records
        .iter()
        .any(|r| r.caps_eff.is_some() || r.caps_prm.is_some());
    if has_any_caps
        && records
            .iter()
            .any(|r| r.caps_eff.is_none() || r.caps_prm.is_none())
    {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle: proc_name,
            reason: "inconsistent 'CapEff:'/'CapPrm:' presence across thread group status records"
                .to_string(),
        });
    }

    let agg_shaper_cap_mask = if has_any_shaper_mask {
        Some(
            records
                .iter()
                .fold(u64::MAX, |acc, r| acc & r.shaper_cap_mask.unwrap_or(0)),
        )
    } else {
        None
    };

    let effective_uid = if has_any_uid {
        if records.iter().any(|r| r.uid_summary == Some(0)) {
            Some(0)
        } else {
            records[0].uid_summary
        }
    } else {
        None
    };

    let effective_caps = if has_any_caps {
        Some(records.iter().fold(0u64, |acc, r| {
            acc | r.caps_eff.unwrap_or(0) | r.caps_prm.unwrap_or(0)
        }))
    } else {
        None
    };

    let _ = proc_name;
    let is_membraned_subject = has_any_shaper_mask || !observed_plan_hash.is_empty();
    let require_live_fk_isolation = is_live_proc && has_any_shaper_mask;

    // 3. Parse and validate `/proc/<pid>/mountinfo`, per-TID `task/<tid>/mountinfo`, and `<root>/run/shaper`
    // without `.sock` suffix filtering, rejecting enumeration errors, non-socket entries, and mount aliases.
    let mountinfo_path = pid_dir.join("mountinfo");
    let mountinfo_raw = match read_proc_string_single_read(&mountinfo_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let fallback_path = proc_root.join("self/mountinfo");
            read_proc_string_single_read(&fallback_path).map_err(|se| {
                PureMembraneError::PostExecAttestationFailed {
                    organelle: organelle.clone(),
                    reason: format!(
                        "failed to read '{}' or fallback '{}': {}",
                        mountinfo_path.display(),
                        fallback_path.display(),
                        se
                    ),
                }
            })?
        }
        Err(e) => {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle: organelle.clone(),
                reason: format!("failed to read '{}': {}", mountinfo_path.display(), e),
            });
        }
    };

    if require_live_fk_isolation {
        verify_cgroup_mounts_readonly(proc_root, pid).map_err(|reason| {
            PureMembraneError::PostExecAttestationFailed {
                organelle: organelle.clone(),
                reason,
            }
        })?;
    }

    let main_mount_proj = parse_and_validate_mountinfo(
        &mountinfo_raw,
        is_membraned_subject,
        require_live_fk_isolation,
    )
    .map_err(|reason| PureMembraneError::PostExecAttestationFailed {
        organelle: organelle.clone(),
        reason: format!("invalid '{}': {}", mountinfo_path.display(), reason),
    })?;

    let mounted_sockets = main_mount_proj.mounted_entries.clone();

    for tsnap in &thread_snapshots {
        if let Some(ref t_mi_raw) = tsnap.mountinfo_raw {
            let tid_proj = parse_and_validate_mountinfo(
                t_mi_raw,
                is_membraned_subject,
                require_live_fk_isolation,
            )
            .map_err(|reason| PureMembraneError::PostExecAttestationFailed {
                organelle: organelle.clone(),
                reason: format!(
                    "invalid '{}/{}/mountinfo': {}",
                    task_dir.display(),
                    tsnap.tid,
                    reason
                ),
            })?;
            if tid_proj != main_mount_proj {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle,
                    reason: format!(
                        "per-thread mount namespace projection divergence detected on TID {}",
                        tsnap.tid
                    ),
                });
            }
        }
    }

    let main_root_entries = inspect_proc_root_shaper_dir(
        &pid_dir.join("root"),
        is_membraned_subject,
        is_live_proc,
        approved_staging_bus_dir,
    )
    .map_err(|reason| PureMembraneError::PostExecAttestationFailed {
        organelle: organelle.clone(),
        reason,
    })?;

    let main_fs_ctx = match inspect_proc_fs_context_links(
        &pid_dir,
        is_membraned_subject,
        is_live_proc && !is_self_pid,
        is_live_proc,
    ) {
        FsLinkInspectOutcome::Ok(ctx) => ctx,
        FsLinkInspectOutcome::TransientExit => {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle,
                reason: format!(
                    "target process '{}' exited while inspecting root/cwd symlinks",
                    pid_dir.display()
                ),
            });
        }
        FsLinkInspectOutcome::Invalid(reason) => {
            return Err(PureMembraneError::PostExecAttestationFailed { organelle, reason });
        }
    };

    if is_membraned_subject {
        if require_live_fk_isolation && !is_self_pid {
            if !main_fs_ctx.cwd_verified {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle,
                    reason: "missing mandatory '/proc/<pid>/{root,cwd}' verification on live Framekernel subject".to_string(),
                });
            }
            let (rdev, rino) = main_fs_ctx.root_id.ok_or_else(|| {
                PureMembraneError::PostExecAttestationFailed {
                    organelle: organelle.clone(),
                    reason: "missing '/proc/<pid>/root' device/inode identity".to_string(),
                }
            })?;
            let observed_root_dev = format_linux_dev_id(rdev);
            if main_mount_proj.root_dev_id.as_deref() != Some(observed_root_dev.as_str()) {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle,
                    reason: format!(
                        "process root/cwd device '{}' (ino {}) does not match active '/' mount '{}' in mountinfo",
                        observed_root_dev,
                        rino,
                        main_mount_proj.root_dev_id.as_deref().unwrap_or("<missing>")
                    ),
                });
            }
            #[cfg(unix)]
            if let Some(bus_dir) = approved_staging_bus_dir {
                use std::os::unix::fs::MetadataExt;
                if let Ok(bus_meta) = fs::metadata(bus_dir) {
                    if (rdev, rino) == (bus_meta.dev(), bus_meta.ino()) {
                        return Err(PureMembraneError::PostExecAttestationFailed {
                            organelle,
                            reason: "process root/cwd aliases the supervisor staging bus directory"
                                .to_string(),
                        });
                    }
                }
            }
        }
        for tsnap in &thread_snapshots {
            if tsnap.fs_ctx != main_fs_ctx {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle,
                    reason: format!(
                        "per-thread filesystem root/cwd state ({:?}) diverges from main process ({:?}) on TID {}",
                        tsnap.fs_ctx, main_fs_ctx, tsnap.tid
                    ),
                });
            }
        }
    }
    let cwd_root_verified = if is_membraned_subject && main_fs_ctx.cwd_verified {
        Some(true)
    } else {
        None
    };

    // Strict separate equality (NEVER union `<root>/run/shaper` into `mounted_sockets`):
    // Any locally-created socket inside `/run/shaper` lacking an authorized bind mount in `mountinfo`
    // (or any missing visible object) MUST immediately fail closed rather than completing the proof!
    if let Some(ref root_entries) = main_root_entries {
        if is_membraned_subject && root_entries != &main_mount_proj.mounted_entries {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle,
                reason: format!(
                    "inconsistent '/run/shaper' view between mountinfo ({:?}) and proc root ({:?})",
                    main_mount_proj.mounted_entries, root_entries
                ),
            });
        }
    } else if require_live_fk_isolation {
        return Err(PureMembraneError::PostExecAttestationFailed {
            organelle,
            reason: "missing mandatory '/proc/<pid>/root/run/shaper' inspection on live Framekernel subject".to_string(),
        });
    }

    for tsnap in &thread_snapshots {
        match tsnap.root_entries {
            Some(ref tid_root_entries) => {
                if is_membraned_subject {
                    if tid_root_entries != &main_mount_proj.mounted_entries {
                        return Err(PureMembraneError::PostExecAttestationFailed {
                            organelle,
                            reason: format!(
                                "per-thread root '/run/shaper' ({:?}) diverges from mountinfo ({:?}) on TID {}",
                                tid_root_entries, main_mount_proj.mounted_entries, tsnap.tid
                            ),
                        });
                    }
                    if let Some(ref main_entries) = main_root_entries {
                        if tid_root_entries != main_entries {
                            return Err(PureMembraneError::PostExecAttestationFailed {
                                organelle,
                                reason: format!(
                                    "per-thread root '/run/shaper' divergence detected on TID {}",
                                    tsnap.tid
                                ),
                            });
                        }
                    }
                }
            }
            None if require_live_fk_isolation => {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle,
                    reason: format!(
                        "missing mandatory per-thread root '/run/shaper' inspection on TID {}",
                        tsnap.tid
                    ),
                });
            }
            None => {}
        }
    }

    // 4. Enumerate `/proc/<pid>/fd` AND every thread's `/proc/<pid>/task/<tid>/fd` (`unshare(CLONE_FILES)` defense),
    // verifying both FD slot numbers (`0..=3`) and underlying supervisor-approved capabilities (`/dev/null` on `0..=2`
    // and canonical `socket:[<ino>]` listener identity on `3`).
    let fd_dir = pid_dir.join("fd");
    let main_fd_snap = enumerate_fd_table(
        &fd_dir,
        is_self_pid,
        is_live_proc,
        is_membraned_subject,
        dev_null_id,
    )
    .map_err(|e| PureMembraneError::PostExecAttestationFailed {
        organelle: organelle.clone(),
        reason: format!("failed to inspect '{}': {}", fd_dir.display(), e),
    })?;

    let mut required_fds_intersection = BTreeSet::new();
    let mut extra_fds_union = BTreeSet::new();
    for &fd in &main_fd_snap.fds {
        if (0..=SD_LISTEN_FDS_START).contains(&fd) {
            required_fds_intersection.insert(fd);
        } else {
            extra_fds_union.insert(fd);
        }
    }
    let mut standard_streams_null_verified = main_fd_snap.std_streams_null_verified;

    for tsnap in &thread_snapshots {
        if let Some(ref t_fd) = tsnap.fd_table {
            required_fds_intersection.retain(|req_fd| t_fd.fds.binary_search(req_fd).is_ok());
            for &fd in &t_fd.fds {
                if !(0..=SD_LISTEN_FDS_START).contains(&fd) {
                    extra_fds_union.insert(fd);
                }
            }
            let thread_has_listen_fd =
                required_fds_intersection.contains(&SD_LISTEN_FDS_START);
            if !is_self_pid {
                if thread_has_listen_fd
                    && (main_fd_snap.listen_fd_target != t_fd.listen_fd_target
                        || main_fd_snap.listen_socket_id != t_fd.listen_socket_id)
                {
                    return Err(PureMembraneError::PostExecAttestationFailed {
                        organelle,
                        reason: format!(
                            "split descriptor table on TID {} points SD_LISTEN_FDS_START (FD 3) to {:?} ({:?}) instead of {:?} ({:?})",
                            tsnap.tid,
                            t_fd.listen_fd_target,
                            t_fd.listen_socket_id,
                            main_fd_snap.listen_fd_target,
                            main_fd_snap.listen_socket_id
                        ),
                    });
                }
                if is_membraned_subject
                    && main_fd_snap.std_streams_null_verified != t_fd.std_streams_null_verified
                {
                    return Err(PureMembraneError::PostExecAttestationFailed {
                        organelle,
                        reason: format!(
                            "standard stream (FD 0..=2) capability verification mismatch on TID {}",
                            tsnap.tid
                        ),
                    });
                }
            }
            standard_streams_null_verified = match (
                standard_streams_null_verified,
                t_fd.std_streams_null_verified,
            ) {
                (Some(a), Some(b)) => Some(a && b),
                _ => None,
            };
        } else if is_live_proc && !is_self_pid {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle,
                reason: format!("missing per-thread fd snapshot on TID {}", tsnap.tid),
            });
        }
    }

    let all_threads_have_listen_fd = required_fds_intersection.contains(&SD_LISTEN_FDS_START);
    let observed_listen_socket_ino = if all_threads_have_listen_fd {
        main_fd_snap.listen_socket_id.map(|(_, ino)| ino)
    } else {
        None
    };

    let mut open_fds: Vec<i32> = required_fds_intersection
        .into_iter()
        .chain(extra_fds_union)
        .collect();
    open_fds.sort_unstable();
    open_fds.dedup();

    // 5. Inspect cgroup v2 memory.max via `/proc/<pid>/cgroup` (and verify per-thread cgroup consistency).
    // Explicitly distinguish finite byte quota vs `"max"` (unlimited), root cgroup (`0::/`),
    // missing/unreadable files, and malformed values without falling back across cgroup levels.
    let proc_cgroup_path = pid_dir.join("cgroup");
    let main_cg_raw_res = read_proc_string_single_read(&proc_cgroup_path);
    if let Ok(ref main_cg_raw) = main_cg_raw_res {
        let main_v2 = extract_cgroup_v2_rel(main_cg_raw);
        for tsnap in &thread_snapshots {
            if let Some(ref tid_cg_raw) = tsnap.cgroup_raw {
                if extract_cgroup_v2_rel(tid_cg_raw) != main_v2 {
                    return Err(PureMembraneError::PostExecAttestationFailed {
                        organelle,
                        reason: format!(
                            "per-thread cgroup v2 divergence detected on TID {}",
                            tsnap.tid
                        ),
                    });
                }
            }
        }
    }

    let (memory_max_bytes, cgroup_memory_max_state) = match main_cg_raw_res {
        Err(_) => (u64::MAX, CgroupMemoryQuotaState::MissingOrUnreadable),
        Ok(cg_raw) => {
            match extract_cgroup_v2_rel(&cg_raw) {
                None => (u64::MAX, CgroupMemoryQuotaState::MissingOrUnreadable),
                Some(rel_raw) => {
                    let rel_trimmed = rel_raw.trim_start_matches('/');
                    if rel_trimmed.is_empty() {
                        if is_live_proc && !is_self_pid {
                            (u64::MAX, CgroupMemoryQuotaState::RootCgroupUnbounded)
                        } else {
                            let root_mem_path = cgroup_root.join("memory.max");
                            match read_proc_string_single_read(&root_mem_path) {
                                Err(_) => (u64::MAX, CgroupMemoryQuotaState::RootCgroupUnbounded),
                                Ok(mem_raw) => {
                                    let t = mem_raw.trim();
                                    if t == "max" {
                                        (u64::MAX, CgroupMemoryQuotaState::UnlimitedMax)
                                    } else if let Ok(v) = t.parse::<u64>() {
                                        if v > 0 && v < u64::MAX {
                                            (v, CgroupMemoryQuotaState::Finite)
                                        } else {
                                            (u64::MAX, CgroupMemoryQuotaState::Malformed)
                                        }
                                    } else {
                                        (u64::MAX, CgroupMemoryQuotaState::Malformed)
                                    }
                                }
                            }
                        }
                    } else if !Path::new(rel_trimmed)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                    {
                        (u64::MAX, CgroupMemoryQuotaState::Malformed)
                    } else {
                        let slice_mem_path = cgroup_root.join(rel_trimmed).join("memory.max");
                        match read_proc_string_single_read(&slice_mem_path) {
                            Err(_) => (u64::MAX, CgroupMemoryQuotaState::MissingOrUnreadable),
                            Ok(mem_raw) => {
                                let t = mem_raw.trim();
                                if t == "max" {
                                    (u64::MAX, CgroupMemoryQuotaState::UnlimitedMax)
                                } else if let Ok(v) = t.parse::<u64>() {
                                    if v > 0 && v < u64::MAX {
                                        (v, CgroupMemoryQuotaState::Finite)
                                    } else {
                                        (u64::MAX, CgroupMemoryQuotaState::Malformed)
                                    }
                                } else {
                                    (u64::MAX, CgroupMemoryQuotaState::Malformed)
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    // 6. Post-snapshot verification: re-verify full thread-group TID stability AFTER all `/proc`
    // (`status`, `environ`, `mountinfo`, `root`, `fd`, `cgroup`) and `cgroupfs` reads completed,
    // and re-verify that the supervisor cgroup freeze barrier remained unbroken (`cgroup.freeze == 1`
    // and `cgroup.events` `frozen 1`) across the entire snapshot window before `Drop` thaws the cgroup.
    if !thread_snapshots.is_empty() && !is_self_pid {
        let expected_tids: Vec<u32> = thread_snapshots.iter().map(|t| t.tid).collect();
        let final_tids = read_sorted_task_tids(&task_dir).map_err(|reason| {
            PureMembraneError::PostExecAttestationFailed {
                organelle: organelle.clone(),
                reason: format!("post-snapshot thread-group re-verification failed: {}", reason),
            }
        })?;
        if final_tids != expected_tids {
            return Err(PureMembraneError::PostExecAttestationFailed {
                organelle,
                reason: format!(
                    "thread-group TID membership changed during attestation snapshot ({:?} != {:?})",
                    expected_tids, final_tids
                ),
            });
        }
    }
    if let Some(ref guard) = freeze_guard {
        guard.verify_still_frozen().map_err(|reason| {
            PureMembraneError::PostExecAttestationFailed {
                organelle: organelle.clone(),
                reason,
            }
        })?;
    }

    // On SHAPER Framekernel (`ShaperCapMask:` present, truthful `Seccomp: 0`), capability lockdown
    // derives directly from `NoNewPrivs >= 1` and the thread-group ANDed `ShaperCapMask`.
    // On standard Linux (`ShaperCapMask:` absent), `Seccomp >= 1` and `NoNewPrivs >= 1` are required.
    let (seccomp_filter_active, io_uring_blocked, abstract_unix_blocked) =
        if let Some(mask) = agg_shaper_cap_mask {
            let locked = min_no_new_privs >= 1 && (mask & SHAPER_CAP_LOCKED) != 0;
            let fk_io_uring_absent = if is_live_proc {
                !proc_root.join("sys/kernel/io_uring_disabled").exists()
            } else {
                true
            };
            (
                locked,
                locked && fk_io_uring_absent && env_io_uring_blocked.unwrap_or(true),
                locked
                    && (mask & SHAPER_CAP_FORBID_ABSTRACT_UNIX) != 0
                    && env_abstract_unix_blocked.unwrap_or(true),
            )
        } else {
            let active = min_seccomp_mode >= 1;
            let enforced = active && min_no_new_privs >= 1;
            (
                active,
                enforced && env_io_uring_blocked.unwrap_or(true),
                enforced && env_abstract_unix_blocked.unwrap_or(true),
            )
        };

    let expected_listen_socket_ino = if let Some(bus_dir) = approved_staging_bus_dir {
        let ino_path = bus_dir.join(format!("{}.ino", organelle));
        match fs::read_to_string(&ino_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(PureMembraneError::PostExecAttestationFailed {
                    organelle,
                    reason: format!("failed to read '{}': {}", ino_path.display(), e),
                });
            }
            Ok(raw) => {
                let parsed = raw.trim().parse::<u64>().ok().filter(|&v| v > 0).ok_or_else(|| {
                    PureMembraneError::PostExecAttestationFailed {
                        organelle: organelle.clone(),
                        reason: format!(
                            "malformed or zero socket inode '{}' in '{}'",
                            raw.trim(),
                            ino_path.display()
                        ),
                    }
                })?;
                Some(parsed)
            }
        }
    } else {
        None
    };

    Ok(PostExecAttestation {
        organelle,
        observed_plan_hash,
        observed_mounted_sockets: mounted_sockets.into_iter().collect(),
        observed_visible_sockets: main_root_entries.map(|s| s.into_iter().collect()),
        seccomp_filter_active,
        io_uring_blocked,
        abstract_unix_blocked,
        memory_max_bytes,
        expected_memory_max_bytes,
        cgroup_memory_max_state: Some(cgroup_memory_max_state),
        open_fds,
        observed_listen_socket_ino,
        expected_listen_socket_ino,
        standard_streams_null_verified,
        cwd_root_verified,
        shaper_cap_mask: agg_shaper_cap_mask,
        effective_uid,
        effective_caps,
        thread_count_attested,
        observed_env_unit: Some(env_unit_seen.unwrap_or_default()),
    })
}

/// Law 27 Single Seam, Safe Re-Exec Trampoline & Directional Capability Socket Projection Planner.
pub struct SocketBusPlanner;

impl SocketBusPlanner {
    /// Returns `true` if a directional capability edge from `caller` to `target_name` is constitutionally prohibited.
    ///
    /// External gateways (`*-web` and `funit-ingress`) may never directly access `funit-vault`,
    /// `mariadbd`, `funit-maestro`, or `funit-queue`; they must traverse the domain `*-engine`.
    pub fn is_prohibited_capability_edge(caller: &OrganelleSpec, target_name: &str) -> bool {
        if caller.is_external_gateway() {
            return matches!(
                target_name,
                "funit-vault" | "mariadbd" | "funit-maestro" | "funit-queue"
            );
        }
        false
    }

    /// Computes the isolated `/run/shaper` mount view (`ScopedSocketMountView`) for a single organelle,
    /// given the set of valid organelle names in the Space.
    ///
    /// Even if a compromised or misconfigured `*-web` or `funit-ingress` organelle includes
    /// `funit-vault` or `mariadbd` in `allowed_targets`, those prohibited sockets are mathematically
    /// excluded from `visible_target_sockets` and `mounted_socket_paths`.
    pub fn build_mount_view_for_organelle(
        organelle: &OrganelleSpec,
        valid_organelles: &BTreeSet<String>,
    ) -> ScopedSocketMountView {
        let own_socket = format!("/run/shaper/{}.sock", organelle.name);
        let mut visible_targets = BTreeSet::new();
        let mut blocked_targets = Vec::new();

        for target in &organelle.allowed_targets {
            if target == &organelle.name || !valid_organelles.contains(target) {
                blocked_targets.push(target.clone());
                continue;
            }
            if Self::is_prohibited_capability_edge(organelle, target) {
                blocked_targets.push(target.clone());
                continue;
            }
            visible_targets.insert(format!("/run/shaper/{}.sock", target));
        }

        let visible_target_sockets: Vec<String> = visible_targets.into_iter().collect();
        let mut all_mounted = BTreeSet::new();
        all_mounted.insert(own_socket.clone());
        for sock in &visible_target_sockets {
            all_mounted.insert(sock.clone());
        }

        ScopedSocketMountView {
            organelle: organelle.name.clone(),
            mount_root: "/run/shaper".to_string(),
            own_listen_socket: own_socket,
            visible_target_sockets,
            mounted_socket_paths: all_mounted.into_iter().collect(),
            blocked_targets,
        }
    }

    /// Computes the deterministic PID 1 `LISTEN_FDS` pre-creation table, Stage 2 `TrampolineInvocation` specs,
    /// per-organelle `ScopedSocketMountView` map, and `NetworkIsolationPolicy` table for a validated `SpaceMembraneContract`.
    pub fn plan(
        contract: &SpaceMembraneContract,
    ) -> Result<MembraneActivationPlan, PureMembraneError> {
        PureMembraneValidator::validate(contract)?;

        let contract_sha256 = contract.sha256_digest();
        let runtime_executor = RuntimeExecutorProfile::for_shape(contract.shape);

        let valid_organelles: BTreeSet<String> =
            contract.organelles.iter().map(|o| o.name.clone()).collect();

        // Sort organelles deterministically by name so PID 1 FD assignment is 100% reproducible.
        let mut sorted_organelles = contract.organelles.clone();
        sorted_organelles.sort_by(|a, b| a.name.cmp(&b.name));

        let all_pid1_fds: Vec<i32> = (0..sorted_organelles.len())
            .map(|idx| SD_LISTEN_FDS_START + (idx as i32))
            .collect();

        let mut listen_fds = Vec::with_capacity(sorted_organelles.len());
        let mut trampolines = BTreeMap::new();
        let mut mount_views = BTreeMap::new();
        let mut network_policies = BTreeMap::new();
        let mut memory_quotas = BTreeMap::new();

        for (idx, org) in sorted_organelles.iter().enumerate() {
            let pid1_fd = SD_LISTEN_FDS_START + (idx as i32);
            listen_fds.push(PreCreatedListenFd {
                organelle: org.name.clone(),
                socket_path: org.listen_socket.clone(),
                socket_mode: org.socket_mode,
                pid1_fd,
                child_listen_fd: SD_LISTEN_FDS_START,
                so_peercred_enforced: true,
            });

            let closed_sibling_fds: Vec<i32> = all_pid1_fds
                .iter()
                .copied()
                .filter(|&fd| fd != pid1_fd)
                .collect();

            let mut env_vars = BTreeMap::new();
            env_vars.insert("LISTEN_FDS".to_string(), "1".to_string());
            env_vars.insert(
                "LISTEN_FDNAMES".to_string(),
                format!("{}.sock", org.name),
            );
            env_vars.insert("SHAPER_UNIT".to_string(), org.name.clone());
            env_vars.insert("SHAPER_SOCKET".to_string(), org.listen_socket.clone());
            env_vars.insert("SHAPER_PLAN_HASH".to_string(), contract_sha256.clone());

            let trampoline = TrampolineInvocation {
                stage: TrampolineStage::Organelle {
                    unit: org.name.clone(),
                    plan_hash: contract_sha256.clone(),
                },
                organelle: org.name.clone(),
                plan_hash: contract_sha256.clone(),
                trampoline_binary: MEMBRANE_INIT_BINARY_PATH.to_string(),
                trampoline_args: vec![
                    "--stage".to_string(),
                    "organelle".to_string(),
                    "--unit".to_string(),
                    org.name.clone(),
                    "--plan-hash".to_string(),
                    contract_sha256.clone(),
                ],
                target_binary: format!("/usr/libexec/shaper/{}", org.name),
                inherited_pid1_fd: pid1_fd,
                mapped_listen_fd: SD_LISTEN_FDS_START,
                closed_sibling_fds,
                env_vars,
            };
            trampolines.insert(org.name.clone(), trampoline);

            let view = Self::build_mount_view_for_organelle(org, &valid_organelles);
            mount_views.insert(org.name.clone(), view);
            network_policies.insert(org.name.clone(), org.effective_network_policy());
            memory_quotas.insert(org.name.clone(), org.effective_memory_max_bytes());
        }

        let storage_mounts = Self::plan_storage_mounts(&contract.storage);

        Ok(MembraneActivationPlan {
            schema_version: contract.schema_version.clone(),
            space_id: contract.space_id.clone(),
            shape: contract.shape,
            runtime_executor,
            contract_sha256,
            listen_fds,
            trampolines,
            mount_views,
            network_policies,
            memory_quotas,
            storage_mounts,
            fork_on_alert: contract.fork_on_alert.clone(),
        })
    }

    /// Expands a validated `StorageTripartitionLayout` into concrete mount specifications.
    pub fn plan_storage_mounts(storage: &StorageTripartitionLayout) -> Vec<PlannedStorageMount> {
        vec![
            PlannedStorageMount {
                tier: "Tier 0 (CODE)".to_string(),
                source: storage.tier0_code.image_blake3.clone(),
                target: storage.tier0_code.mount_path.clone(),
                fstype: storage.tier0_code.driver.clone(),
                options: vec!["ro".to_string(), "immutable".to_string()],
                excluded_from_backup: false,
            },
            PlannedStorageMount {
                tier: "Tier 1 (SOURCE CAS & DB)".to_string(),
                source: storage.tier1_source.mariadb_subvolume.clone(),
                target: "/var/lib/mysql".to_string(),
                fstype: "meshfs-subvol".to_string(),
                options: vec!["rw".to_string(), "nodatacow".to_string()],
                excluded_from_backup: false,
            },
            PlannedStorageMount {
                tier: "Tier 1 (SOURCE CAS & DB)".to_string(),
                source: storage.tier1_source.ged_cas_subvolume.clone(),
                target: "/var/lib/shaper/ged-cas".to_string(),
                fstype: "meshfs-cas-blake3".to_string(),
                options: vec![
                    "rw".to_string(),
                    "zero_transit_backup".to_string(),
                    "worm_snapshots".to_string(),
                ],
                excluded_from_backup: false,
            },
            PlannedStorageMount {
                tier: "Tier 1 (SOURCE CAS & DB)".to_string(),
                source: storage.tier1_source.vault_device_path.clone(),
                target: "/var/lib/shaper/funit-vault".to_string(),
                fstype: "mlsdisk-aead".to_string(),
                options: vec![
                    "rw".to_string(),
                    "aead_aes256gcm".to_string(),
                    "merkle_verified".to_string(),
                ],
                excluded_from_backup: false,
            },
            PlannedStorageMount {
                tier: "Tier 2 (DERIVED CACHE)".to_string(),
                source: "tmpfs-ephemeral".to_string(),
                target: storage.tier2_derived_cache.cache_mount_path.clone(),
                fstype: "tmpfs".to_string(),
                options: vec!["rw".to_string(), "nosav".to_string(), "ephemeral".to_string()],
                excluded_from_backup: storage.tier2_derived_cache.excluded_from_backup,
            },
            PlannedStorageMount {
                tier: "Tier 2 (DERIVED CACHE)".to_string(),
                source: storage.tier2_derived_cache.qdrant_subvolume.clone(),
                target: "/var/lib/shaper/qdrant".to_string(),
                fstype: "meshfs-derived-index".to_string(),
                options: vec![
                    "rw".to_string(),
                    "reconstructible".to_string(),
                    "nosav".to_string(),
                ],
                excluded_from_backup: storage.tier2_derived_cache.excluded_from_backup,
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_web_organelle_mathematically_excluded_from_vault_socket() {
        let mut contract = SpaceMembraneContract::canonical_sample("compta");
        let plan = SocketBusPlanner::plan(&contract).expect("canonical contract must validate");

        let web_view = plan
            .mount_views
            .get("compta-web")
            .expect("compta-web view must exist");

        // In normal operation, compta-web can see its own socket and compta-engine.sock,
        // and NEVER sees funit-vault.sock or mariadbd.sock.
        assert!(web_view.can_see_socket("/run/shaper/compta-web.sock"));
        assert!(web_view.can_see_socket("/run/shaper/compta-engine.sock"));
        assert!(!web_view.can_see_socket("/run/shaper/funit-vault.sock"));
        assert!(!web_view.can_see_socket("/run/shaper/mariadbd.sock"));

        // Even if compta-web is compromised or misconfigured to request funit-vault and mariadbd:
        let valid_organelles: BTreeSet<String> =
            contract.organelles.iter().map(|o| o.name.clone()).collect();
        let web_org = contract
            .organelles
            .iter_mut()
            .find(|o| o.name == "compta-web")
            .unwrap();
        web_org.allowed_targets.push("funit-vault".to_string());
        web_org.allowed_targets.push("mariadbd".to_string());

        // 1. SocketBusPlanner::build_mount_view_for_organelle mathematically strips funit-vault.sock:
        let projected_view =
            SocketBusPlanner::build_mount_view_for_organelle(web_org, &valid_organelles);
        assert!(
            !projected_view.can_see_socket("/run/shaper/funit-vault.sock"),
            "compromised *-web must never see /run/shaper/funit-vault.sock"
        );
        assert!(
            !projected_view.can_see_socket("/run/shaper/mariadbd.sock"),
            "compromised *-web must never see /run/shaper/mariadbd.sock"
        );
        assert!(projected_view
            .blocked_targets
            .contains(&"funit-vault".to_string()));

        // 2. And PureMembraneValidator rejects the misconfigured contract before boot:
        let err = PureMembraneValidator::validate(&contract)
            .expect_err("misconfigured *-web -> funit-vault edge must fail validation");
        assert_eq!(
            err,
            PureMembraneError::ForbiddenCapabilityEdge {
                from: "compta-web".to_string(),
                to: "funit-vault".to_string(),
            }
        );
    }

    #[test]
    fn test_law26_forbids_internal_network_for_vault_and_mariadbd() {
        // Granting allow_af_inet: true to funit-vault must fail with ForbiddenInternalNetwork.
        let mut vault_contract = SpaceMembraneContract::canonical_sample("compta");
        vault_contract
            .organelles
            .iter_mut()
            .find(|o| o.name == "funit-vault")
            .unwrap()
            .allow_af_inet = true;

        let err = PureMembraneValidator::validate(&vault_contract)
            .expect_err("funit-vault with allow_af_inet: true must fail Law 26");
        assert_eq!(
            err,
            PureMembraneError::ForbiddenInternalNetwork {
                organelle: "funit-vault".to_string(),
            }
        );

        // Granting allow_af_inet: true to mariadbd must also fail with ForbiddenInternalNetwork.
        let mut db_contract = SpaceMembraneContract::canonical_sample("compta");
        db_contract
            .organelles
            .iter_mut()
            .find(|o| o.name == "mariadbd")
            .unwrap()
            .allow_af_inet = true;

        let err_db = PureMembraneValidator::validate(&db_contract)
            .expect_err("mariadbd with allow_af_inet: true must fail Law 26");
        assert_eq!(
            err_db,
            PureMembraneError::ForbiddenInternalNetwork {
                organelle: "mariadbd".to_string(),
            }
        );

        // Rejects business runtime or database in outer membrane outside an OrganelleSpec:
        let mut impure_outer = SpaceMembraneContract::canonical_sample("compta");
        impure_outer
            .outer_membrane_processes
            .push("mariadbd".to_string());
        let err_outer = PureMembraneValidator::validate(&impure_outer)
            .expect_err("mariadbd in outer membrane must fail Law 26");
        assert_eq!(
            err_outer,
            PureMembraneError::ImpureOuterMembraneProcess {
                process: "mariadbd".to_string(),
            }
        );
    }

    #[test]
    fn test_law28_tier2_derived_cache_strictly_excluded_from_backup() {
        let mut contract = SpaceMembraneContract::canonical_sample("ged");
        let plan = SocketBusPlanner::plan(&contract).expect("canonical ged contract must validate");

        // Verify all Tier 2 planned mounts are marked excluded_from_backup: true.
        let tier2_mounts: Vec<&PlannedStorageMount> = plan
            .storage_mounts
            .iter()
            .filter(|m| m.tier == "Tier 2 (DERIVED CACHE)")
            .collect();
        assert_eq!(tier2_mounts.len(), 2);
        for mount in tier2_mounts {
            assert!(
                mount.excluded_from_backup,
                "Tier 2 mount {} must be excluded from backup",
                mount.target
            );
        }

        // Flipping excluded_from_backup to false must fail Law 28 validation.
        contract.storage.tier2_derived_cache.excluded_from_backup = false;
        let err = PureMembraneValidator::validate(&contract)
            .expect_err("Tier 2 with excluded_from_backup = false must fail Law 28");
        assert!(matches!(
            err,
            PureMembraneError::Tier2BackupExclusionRequired { .. }
        ));
    }

    #[test]
    fn test_deterministic_listen_fds_precreation_across_all_organelles() {
        let contract = SpaceMembraneContract::canonical_sample("rh");
        let plan_a = SocketBusPlanner::plan(&contract).expect("plan A must succeed");
        let plan_b = SocketBusPlanner::plan(&contract).expect("plan B must succeed");

        assert_eq!(plan_a.contract_sha256, plan_b.contract_sha256);
        assert_eq!(plan_a.listen_fds, plan_b.listen_fds);
        assert_eq!(plan_a.listen_fds.len(), contract.organelles.len());

        for (idx, fd_entry) in plan_a.listen_fds.iter().enumerate() {
            assert_eq!(fd_entry.pid1_fd, SD_LISTEN_FDS_START + (idx as i32));
            assert_eq!(fd_entry.child_listen_fd, SD_LISTEN_FDS_START);
            assert_eq!(fd_entry.socket_mode, CANONICAL_SOCKET_MODE);
            assert!(fd_entry.so_peercred_enforced);
            assert_eq!(
                fd_entry.socket_path,
                format!("/run/shaper/{}.sock", fd_entry.organelle)
            );
        }
    }

    #[test]
    fn test_safe_reexec_trampoline_generation_and_fd_hygiene() {
        let contract = SpaceMembraneContract::canonical_sample("compta");
        let plan = SocketBusPlanner::plan(&contract).expect("plan must succeed");

        assert_eq!(plan.trampolines.len(), contract.organelles.len());
        let vault_tramp = plan
            .trampolines
            .get("funit-vault")
            .expect("funit-vault trampoline must exist");

        assert_eq!(
            vault_tramp.stage,
            TrampolineStage::Organelle {
                unit: "funit-vault".to_string(),
                plan_hash: plan.contract_sha256.clone(),
            }
        );
        assert_eq!(vault_tramp.trampoline_binary, MEMBRANE_INIT_BINARY_PATH);
        assert_eq!(vault_tramp.mapped_listen_fd, SD_LISTEN_FDS_START);
        assert_eq!(
            vault_tramp.target_binary,
            "/usr/libexec/shaper/funit-vault"
        );
        // Must close all 8 sibling organelle FDs so funit-vault only inherits its own listening FD:
        assert_eq!(
            vault_tramp.closed_sibling_fds.len(),
            contract.organelles.len() - 1
        );
        assert!(!vault_tramp
            .closed_sibling_fds
            .contains(&vault_tramp.inherited_pid1_fd));
        assert_eq!(
            vault_tramp.env_vars.get("SHAPER_PLAN_HASH"),
            Some(&plan.contract_sha256)
        );
        assert_eq!(
            vault_tramp.env_vars.get("LISTEN_FDS"),
            Some(&"1".to_string())
        );
    }

    #[test]
    fn test_v251_network_lockdown_blocks_io_uring_af_inet6_and_abstract_sockets() {
        // 1. Enabling allow_af_inet6 on an internal organelle must fail with ForbiddenInternalNetwork.
        let mut af6_contract = SpaceMembraneContract::canonical_sample("compta");
        af6_contract
            .organelles
            .iter_mut()
            .find(|o| o.name == "compta-engine")
            .unwrap()
            .network_isolation
            .as_mut()
            .unwrap()
            .allow_af_inet6 = true;
        assert_eq!(
            PureMembraneValidator::validate(&af6_contract).unwrap_err(),
            PureMembraneError::ForbiddenInternalNetwork {
                organelle: "compta-engine".to_string(),
            }
        );

        // 2. Disabling forbid_io_uring_setup must fail with IoUringSocketBypassForbidden.
        let mut uring_contract = SpaceMembraneContract::canonical_sample("compta");
        uring_contract
            .organelles
            .iter_mut()
            .find(|o| o.name == "funit-vault")
            .unwrap()
            .network_isolation
            .as_mut()
            .unwrap()
            .forbid_io_uring_setup = false;
        assert_eq!(
            PureMembraneValidator::validate(&uring_contract).unwrap_err(),
            PureMembraneError::IoUringSocketBypassForbidden {
                organelle: "funit-vault".to_string(),
            }
        );

        // 3. Disabling forbid_abstract_unix_sockets must fail with AbstractUnixSocketForbidden.
        let mut abs_contract = SpaceMembraneContract::canonical_sample("compta");
        abs_contract
            .organelles
            .iter_mut()
            .find(|o| o.name == "funit-queue")
            .unwrap()
            .network_isolation
            .as_mut()
            .unwrap()
            .forbid_abstract_unix_sockets = false;
        assert_eq!(
            PureMembraneValidator::validate(&abs_contract).unwrap_err(),
            PureMembraneError::AbstractUnixSocketForbidden {
                organelle: "funit-queue".to_string(),
            }
        );

        // 4. Enabling SCM_RIGHTS smuggling must fail with ScmRightsSmugglingForbidden.
        let mut scm_contract = SpaceMembraneContract::canonical_sample("compta");
        scm_contract
            .organelles
            .iter_mut()
            .find(|o| o.name == "compta-web")
            .unwrap()
            .network_isolation
            .as_mut()
            .unwrap()
            .forbid_scm_rights_passing = false;
        assert_eq!(
            PureMembraneValidator::validate(&scm_contract).unwrap_err(),
            PureMembraneError::ScmRightsSmugglingForbidden {
                organelle: "compta-web".to_string(),
            }
        );
    }

    #[test]
    fn test_post_exec_attestation_pass_and_fail_closed_divergence() {
        let contract = SpaceMembraneContract::canonical_sample("compta");
        let plan = SocketBusPlanner::plan(&contract).expect("plan must succeed");
        let web_view = plan.mount_views.get("compta-web").unwrap();

        let valid_attestation = PostExecAttestation {
            organelle: "compta-web".to_string(),
            observed_plan_hash: plan.contract_sha256.clone(),
            observed_mounted_sockets: web_view.mounted_socket_paths.clone(),
            observed_visible_sockets: Some(web_view.mounted_socket_paths.clone()),
            seccomp_filter_active: true,
            io_uring_blocked: true,
            abstract_unix_blocked: true,
            memory_max_bytes: 256 * 1024 * 1024,
            expected_memory_max_bytes: 512 * 1024 * 1024,
            cgroup_memory_max_state: Some(CgroupMemoryQuotaState::Finite),
            open_fds: vec![0, 1, 2, 3],
            observed_listen_socket_ino: Some(100),
            expected_listen_socket_ino: Some(100),
            standard_streams_null_verified: Some(true),
            cwd_root_verified: Some(true),
            shaper_cap_mask: Some(0x3d),
            effective_uid: Some(1003),
            effective_caps: Some(0),
            thread_count_attested: Some(1),
            observed_env_unit: Some("compta-web".to_string()),
        };
        assert!(verify_post_exec_attestation(&plan, &valid_attestation).is_ok());

        // Fail-closed 0c: Framekernel plan MUST reject ANY incomplete/missing proof field (`None`)!
        let mut missing_visible = valid_attestation.clone();
        missing_visible.observed_visible_sockets = None;
        assert!(verify_post_exec_attestation(&plan, &missing_visible).is_err());

        let mut missing_std_null = valid_attestation.clone();
        missing_std_null.standard_streams_null_verified = None;
        assert!(verify_post_exec_attestation(&plan, &missing_std_null).is_err());

        let mut missing_cwd_root = valid_attestation.clone();
        missing_cwd_root.cwd_root_verified = None;
        assert!(verify_post_exec_attestation(&plan, &missing_cwd_root).is_err());

        let mut missing_both_listen_ino = valid_attestation.clone();
        missing_both_listen_ino.expected_listen_socket_ino = None;
        missing_both_listen_ino.observed_listen_socket_ino = None;
        assert!(verify_post_exec_attestation(&plan, &missing_both_listen_ino).is_err());

        let mut missing_mem_state = valid_attestation.clone();
        missing_mem_state.cgroup_memory_max_state = None;
        assert!(verify_post_exec_attestation(&plan, &missing_mem_state).is_err());

        let mut missing_env_unit = valid_attestation.clone();
        missing_env_unit.observed_env_unit = None;
        assert!(verify_post_exec_attestation(&plan, &missing_env_unit).is_err());

        // Fail-closed 0d: Closing any standard stream descriptor (`FD 0`, `FD 1`, or `FD 2`) MUST fail closed!
        for closed_std_fd in [0, 1, 2] {
            let mut closed_stream = valid_attestation.clone();
            closed_stream.open_fds.retain(|&fd| fd != closed_std_fd);
            assert!(verify_post_exec_attestation(&plan, &closed_stream).is_err());
        }

        // Fail-closed 0: Framekernel plan MUST reject missing `shaper_cap_mask` even if `seccomp_filter_active` is true!
        let mut missing_fk_mask = valid_attestation.clone();
        missing_fk_mask.shaper_cap_mask = None;
        assert!(matches!(
            verify_post_exec_attestation(&plan, &missing_fk_mask).unwrap_err(),
            PureMembraneError::PostExecAttestationFailed { .. }
        ));

        // Fail-closed 0b: Framekernel plan MUST reject missing Uid or CapEff/CapPrm or zero thread coverage!
        let mut missing_uid = valid_attestation.clone();
        missing_uid.effective_uid = None;
        assert!(verify_post_exec_attestation(&plan, &missing_uid).is_err());

        let mut missing_caps = valid_attestation.clone();
        missing_caps.effective_caps = None;
        assert!(verify_post_exec_attestation(&plan, &missing_caps).is_err());

        let mut zero_threads = valid_attestation.clone();
        zero_threads.thread_count_attested = None;
        assert!(verify_post_exec_attestation(&plan, &zero_threads).is_err());

        // Fail-closed 1: unexpected funit-vault.sock present in compta-web's mountinfo!
        let mut leaked_socket_attestation = valid_attestation.clone();
        leaked_socket_attestation
            .observed_mounted_sockets
            .push("/run/shaper/funit-vault.sock".to_string());
        let err_sock =
            verify_post_exec_attestation(&plan, &leaked_socket_attestation).unwrap_err();
        assert!(matches!(
            err_sock,
            PureMembraneError::PostExecAttestationFailed { ref organelle, .. } if organelle == "compta-web"
        ));

        // Fail-closed 2: missing seccomp filter!
        let mut no_seccomp = valid_attestation.clone();
        no_seccomp.seccomp_filter_active = false;
        assert!(matches!(
            verify_post_exec_attestation(&plan, &no_seccomp).unwrap_err(),
            PureMembraneError::PostExecAttestationFailed { .. }
        ));

        // Fail-closed 3: leaked sibling FD 7 in open_fds!
        let mut leaked_fd = valid_attestation;
        leaked_fd.open_fds.push(7);
        assert!(matches!(
            verify_post_exec_attestation(&plan, &leaked_fd).unwrap_err(),
            PureMembraneError::PostExecAttestationFailed { .. }
        ));
    }

    #[test]
    fn test_shape_specific_runtime_executor_capability_validation() {
        let lxc_profile = RuntimeExecutorProfile::for_shape(ExecutionShape::Lxc);
        let nested_profile = RuntimeExecutorProfile::for_shape(ExecutionShape::Nested);
        let fk_profile = RuntimeExecutorProfile::for_shape(ExecutionShape::Framekernel);

        let linux_caps: BTreeSet<RuntimePrimitive> = [
            RuntimePrimitive::LinuxMountNamespace,
            RuntimePrimitive::LinuxNetNamespace,
            RuntimePrimitive::LinuxSeccompBpf,
            RuntimePrimitive::LinuxCgroupV2,
        ]
        .into_iter()
        .collect();

        // Lxc succeeds with standard Linux primitives, whereas Nested fails closed without LinuxUserNamespace:
        assert!(lxc_profile.verify_host_capabilities(&linux_caps).is_ok());
        assert_eq!(
            nested_profile
                .verify_host_capabilities(&linux_caps)
                .unwrap_err(),
            PureMembraneError::UnsupportedRuntimePrimitive {
                shape: ExecutionShape::Nested,
                missing_primitive: RuntimePrimitive::LinuxUserNamespace,
            }
        );

        // Framekernel fails closed on a plain Linux host lacking Asterinas Ostd / MlsDisk primitives:
        assert_eq!(
            fk_profile
                .verify_host_capabilities(&linux_caps)
                .unwrap_err(),
            PureMembraneError::UnsupportedRuntimePrimitive {
                shape: ExecutionShape::Framekernel,
                missing_primitive: RuntimePrimitive::FramekernelOstdMmu,
            }
        );

        let fk_caps: BTreeSet<RuntimePrimitive> = [
            RuntimePrimitive::FramekernelOstdMmu,
            RuntimePrimitive::FramekernelSyscallTableFilter,
            RuntimePrimitive::FramekernelMlsDiskAead,
            RuntimePrimitive::FramekernelVirtioVsockBridge,
        ]
        .into_iter()
        .collect();
        assert!(fk_profile.verify_host_capabilities(&fk_caps).is_ok());
    }

    #[test]
    fn test_v252_inspect_linux_proc_attestation_fixture_and_fail_closed() {
        let mut contract = SpaceMembraneContract::canonical_sample("compta");
        contract.shape = ExecutionShape::Lxc;
        let plan = SocketBusPlanner::plan(&contract).expect("plan must succeed");
        let fk_contract = SpaceMembraneContract::canonical_sample("compta");
        let fk_plan = SocketBusPlanner::plan(&fk_contract).expect("fk plan must succeed");

        let base_dir = std::env::temp_dir().join(format!(
            "podmesh_proc_fixture_{}_{}",
            std::process::id(),
            4242
        ));
        let _ = fs::remove_dir_all(&base_dir);
        let proc_root = base_dir.join("proc");
        let cgroup_root = base_dir.join("cgroup");
        let pid: u32 = 4242;
        let pid_dir = proc_root.join(pid.to_string());
        let fd_dir = pid_dir.join("fd");
        let cg_slice_dir = cgroup_root.join("shaper.slice/compta-web.service");

        fs::create_dir_all(&fd_dir).unwrap();
        fs::create_dir_all(&cg_slice_dir).unwrap();

        fs::write(
            pid_dir.join("status"),
            "Name:\tcompta-web\nUmask:\t0022\nNoNewPrivs:\t1\nSeccomp:\t2\n",
        )
        .unwrap();
        fs::write(
            pid_dir.join("environ"),
            format!(
                "SHAPER_ORGANELLE_UNIT=compta-web\0SHAPER_PLAN_HASH={}\0SHAPER_EXPECTED_MEMORY_MAX_BYTES=268435456\0",
                plan.contract_sha256
            ),
        )
        .unwrap();
        fs::write(
            pid_dir.join("mountinfo"),
            "401 300 0:45 /compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
             402 300 0:45 /compta-engine.sock /run/shaper/compta-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
             403 300 0:45 /funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n",
        )
        .unwrap();
        fs::write(pid_dir.join("cgroup"), "0::/shaper.slice/compta-web.service\n").unwrap();
        fs::write(cg_slice_dir.join("memory.max"), "134217728\n").unwrap();

        for fd in [0, 1, 2, 3] {
            fs::write(fd_dir.join(fd.to_string()), "").unwrap();
        }

        let attestation = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .expect("procfs attestation parsing must succeed");

        assert_eq!(attestation.organelle, "compta-web");
        assert!(attestation.seccomp_filter_active);
        assert!(attestation.io_uring_blocked);
        assert!(attestation.abstract_unix_blocked);
        assert_eq!(attestation.memory_max_bytes, 134_217_728);
        assert_eq!(attestation.open_fds, vec![0, 1, 2, 3]);
        assert!(verify_post_exec_attestation(&plan, &attestation).is_ok());

        // Plain Linux `Seccomp: 2` status WITHOUT `ShaperCapMask` MUST fail closed against a `Framekernel` plan!
        let mut fk_hash_linux_att = attestation.clone();
        fk_hash_linux_att.observed_plan_hash = fk_plan.contract_sha256.clone();
        assert!(matches!(
            verify_post_exec_attestation(&fk_plan, &fk_hash_linux_att).unwrap_err(),
            PureMembraneError::PostExecAttestationFailed { .. }
        ));

        // Inject unauthorized funit-vault.sock into /proc/<pid>/mountinfo -> must fail closed!
        fs::write(
            pid_dir.join("mountinfo"),
            "401 300 0:45 /compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
             402 300 0:45 /compta-engine.sock /run/shaper/compta-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
             403 300 0:45 /funit-vault.sock /run/shaper/funit-vault.sock rw,nosuid - tmpfs tmpfs rw\n",
        )
        .unwrap();
        let leaked_attestation = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert!(matches!(
            verify_post_exec_attestation(&plan, &leaked_attestation).unwrap_err(),
            PureMembraneError::PostExecAttestationFailed { .. }
        ));

        // Unlimited cgroup `memory.max == "max"` -> must report `u64::MAX` and fail closed!
        fs::write(
            pid_dir.join("mountinfo"),
            "401 300 0:45 /compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
             402 300 0:45 /compta-engine.sock /run/shaper/compta-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
             403 300 0:45 /funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n",
        )
        .unwrap();
        fs::write(cg_slice_dir.join("memory.max"), "max\n").unwrap();
        let unlimited_mem = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert_eq!(unlimited_mem.memory_max_bytes, u64::MAX);
        assert!(verify_post_exec_attestation(&plan, &unlimited_mem).is_err());

        // Missing `SHAPER_PLAN_HASH` or forged `SHAPER_IO_URING_BLOCKED=1` without kernel Seccomp -> must fail closed!
        fs::write(cg_slice_dir.join("memory.max"), "134217728\n").unwrap();
        fs::write(
            pid_dir.join("status"),
            "Name:\tcompta-web\nUmask:\t0022\nNoNewPrivs:\t0\nSeccomp:\t0\n",
        )
        .unwrap();
        fs::write(
            pid_dir.join("environ"),
            "SHAPER_ORGANELLE_UNIT=compta-web\0SHAPER_IO_URING_BLOCKED=1\0SHAPER_ABSTRACT_UNIX_BLOCKED=1\0",
        )
        .unwrap();
        let unmembraned = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert!(unmembraned.observed_plan_hash.is_empty());
        assert!(!unmembraned.io_uring_blocked);
        assert!(!unmembraned.abstract_unix_blocked);
        assert!(verify_post_exec_attestation(&plan, &unmembraned).is_err());

        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn test_v252_inspect_linux_proc_attestation_live_self_pid() {
        let self_pid = std::process::id();
        let live = inspect_linux_proc_attestation(self_pid, "compta-web", "live-kernel-plan-hash")
            .expect("live /proc/<self> inspection must succeed on Linux");
        // An unmembraned host test runner lacks SHAPER_PLAN_HASH in /proc/self/environ, so it must NOT falsely match.
        assert!(live.observed_plan_hash.is_empty());
        assert_eq!(live.organelle, "compta-web");
        assert!(
            live.open_fds.contains(&0) || live.open_fds.contains(&1) || live.open_fds.contains(&2),
            "live /proc/<self>/fd must report standard descriptors"
        );
    }

    #[test]
    #[cfg(unix)]
    fn test_v253_framekernel_shaper_cap_mask_uid_caps_and_tsync_attestation() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::symlink;
        use std::os::unix::net::UnixListener;

        let contract = SpaceMembraneContract::canonical_sample("compta");
        let plan = SocketBusPlanner::plan(&contract).expect("plan must succeed");

        let base_dir = std::env::temp_dir().join(format!(
            "podmesh_fk_fixture_{}_{}",
            std::process::id(),
            5353
        ));
        let _ = fs::remove_dir_all(&base_dir);
        let proc_root = base_dir.join("proc");
        let cgroup_root = base_dir.join("cgroup");
        let real_root = base_dir.join("organelle_root");
        let main_root_shaper = real_root.join("run").join("shaper");
        let pid: u32 = 5353;
        let pid_dir = proc_root.join(pid.to_string());
        let fd_dir = pid_dir.join("fd");
        let task_main_dir = pid_dir.join("task").join("5353");
        let task_worker_dir = pid_dir.join("task").join("5354");
        let cg_slice_dir = cgroup_root.join("organelle-attest");

        fs::create_dir_all(&fd_dir).unwrap();
        fs::create_dir_all(task_main_dir.join("fd")).unwrap();
        fs::create_dir_all(task_worker_dir.join("fd")).unwrap();
        fs::create_dir_all(&cg_slice_dir).unwrap();
        fs::create_dir_all(&main_root_shaper).unwrap();

        let root_shaper_handle = fs::File::open(&main_root_shaper).unwrap();
        let root_shaper_fd = root_shaper_handle.as_raw_fd();
        let mut root_listeners = Vec::new();
        for sname in ["compta-web.sock", "compta-engine.sock", "funit-logger.sock"] {
            let short_sock = format!("/proc/self/fd/{}/{}", root_shaper_fd, sname);
            root_listeners.push(UnixListener::bind(&short_sock).unwrap());
        }
        for d in [&pid_dir, &task_main_dir, &task_worker_dir] {
            symlink(&real_root, d.join("root")).unwrap();
            symlink(&real_root, d.join("cwd")).unwrap();
        }
        for d in [&fd_dir, &task_main_dir.join("fd"), &task_worker_dir.join("fd")] {
            for fd in [0, 1, 2] {
                symlink("/dev/null", d.join(fd.to_string())).unwrap();
            }
            symlink("socket:[100]", d.join("3")).unwrap();
        }

        let valid_fk_status = "\
Name:\tcompta-web\n\
Uid:\t1003\t1003\t1003\t1003\n\
Gid:\t1000\t1000\t1000\t1000\n\
CapPrm:\t0000000000000000\n\
CapEff:\t0000000000000000\n\
NoNewPrivs:\t1\n\
Seccomp:\t0\n\
ShaperCapMask:\t000000000000003d\n";

        fs::write(pid_dir.join("status"), valid_fk_status).unwrap();
        fs::write(task_main_dir.join("status"), valid_fk_status).unwrap();
        fs::write(task_worker_dir.join("status"), valid_fk_status).unwrap();
        fs::write(
            pid_dir.join("environ"),
            format!(
                "SHAPER_ORGANELLE_UNIT=compta-web\0SHAPER_PLAN_HASH={}\0SHAPER_EXPECTED_MEMORY_MAX_BYTES=33554432\0",
                plan.contract_sha256
            ),
        )
        .unwrap();
        fs::write(
            pid_dir.join("mountinfo"),
            "401 300 0:45 /compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
             402 300 0:45 /compta-engine.sock /run/shaper/compta-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
             403 300 0:45 /funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n",
        )
        .unwrap();
        fs::write(pid_dir.join("cgroup"), "0::/organelle-attest\n").unwrap();
        fs::write(cg_slice_dir.join("memory.max"), "33554432\n").unwrap();

        // 1. Valid truthful Seccomp: 0 + ShaperCapMask: 0x3d + non-root UID 1003 + zero caps -> PASS!
        let mut att_ok = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        att_ok.expected_listen_socket_ino = Some(100);
        assert_eq!(att_ok.shaper_cap_mask, Some(0x3d));
        assert_eq!(att_ok.effective_uid, Some(1003));
        assert_eq!(att_ok.effective_caps, Some(0));
        assert_eq!(att_ok.thread_count_attested, Some(2));
        assert_eq!(att_ok.standard_streams_null_verified, Some(true));
        assert_eq!(att_ok.cwd_root_verified, Some(true));
        assert!(att_ok.observed_visible_sockets.is_some());
        assert!(verify_post_exec_attestation(&plan, &att_ok).is_ok());

        // 2. LOCKED-only `0x1` mask -> FAIL CLOSED!
        let locked_only_status =
            valid_fk_status.replace("000000000000003d", "0000000000000001");
        fs::write(pid_dir.join("status"), &locked_only_status).unwrap();
        fs::write(task_main_dir.join("status"), &locked_only_status).unwrap();
        let mut att_locked_only = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        att_locked_only.expected_listen_socket_ino = Some(100);
        assert!(verify_post_exec_attestation(&plan, &att_locked_only)
            .unwrap_err()
            .to_string()
            .contains("ShaperCapMask policy mismatch"));

        // 3. Unmasked sibling worker thread (`0x0`) while main thread has `0x3d` -> FAIL CLOSED!
        fs::write(pid_dir.join("status"), valid_fk_status).unwrap();
        fs::write(task_main_dir.join("status"), valid_fk_status).unwrap();
        fs::write(
            task_worker_dir.join("status"),
            valid_fk_status.replace("000000000000003d", "0000000000000000"),
        )
        .unwrap();
        let mut att_unmasked_worker = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        att_unmasked_worker.expected_listen_socket_ino = Some(100);
        assert_eq!(att_unmasked_worker.shaper_cap_mask, Some(0));
        assert!(verify_post_exec_attestation(&plan, &att_unmasked_worker)
            .unwrap_err()
            .to_string()
            .contains("ShaperCapMask policy mismatch"));
        fs::write(task_worker_dir.join("status"), valid_fk_status).unwrap();

        // 4. Retained UID 0 -> FAIL CLOSED!
        let root_uid_status =
            valid_fk_status.replace("1003\t1003\t1003\t1003", "1003\t0\t1003\t1003");
        fs::write(pid_dir.join("status"), &root_uid_status).unwrap();
        fs::write(task_main_dir.join("status"), &root_uid_status).unwrap();
        let mut att_root = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        att_root.expected_listen_socket_ino = Some(100);
        assert_eq!(att_root.effective_uid, Some(0));
        assert!(verify_post_exec_attestation(&plan, &att_root)
            .unwrap_err()
            .to_string()
            .contains("privileged UID 0"));

        // 5. Retained non-zero CapPrm/CapEff -> FAIL CLOSED!
        let retained_caps_status =
            valid_fk_status.replace("CapPrm:\t0000000000000000", "CapPrm:\t0000000000200000");
        fs::write(pid_dir.join("status"), &retained_caps_status).unwrap();
        fs::write(task_main_dir.join("status"), &retained_caps_status).unwrap();
        let mut att_caps = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        att_caps.expected_listen_socket_ino = Some(100);
        assert!(verify_post_exec_attestation(&plan, &att_caps)
            .unwrap_err()
            .to_string()
            .contains("capabilities"));

        // 6. Missing `task/5354/status` while live `task/5354` directory exists -> FAIL CLOSED on inspection!
        fs::write(pid_dir.join("status"), valid_fk_status).unwrap();
        fs::write(task_main_dir.join("status"), valid_fk_status).unwrap();
        fs::remove_file(task_worker_dir.join("status")).unwrap();
        assert!(matches!(
            inspect_linux_proc_attestation_from_roots(
                &proc_root,
                &cgroup_root,
                pid,
                "compta-web",
                &plan.contract_sha256,
            ),
            Err(PureMembraneError::PostExecAttestationFailed { .. })
        ));

        // 7. Worker `task/5354/status` omitting `Uid:` / `CapEff:` / `CapPrm:` -> FAIL CLOSED on inspection!
        fs::write(
            task_worker_dir.join("status"),
            "Name:\tcompta-web\nNoNewPrivs:\t1\nSeccomp:\t0\nShaperCapMask:\t000000000000003d\n",
        )
        .unwrap();
        assert!(matches!(
            inspect_linux_proc_attestation_from_roots(
                &proc_root,
                &cgroup_root,
                pid,
                "compta-web",
                &plan.contract_sha256,
            ),
            Err(PureMembraneError::PostExecAttestationFailed { .. })
        ));

        // 8. Missing `task/` directory under Framekernel mode (`ShaperCapMask` present) -> FAIL CLOSED on inspection!
        fs::remove_dir_all(pid_dir.join("task")).unwrap();
        assert!(matches!(
            inspect_linux_proc_attestation_from_roots(
                &proc_root,
                &cgroup_root,
                pid,
                "compta-web",
                &plan.contract_sha256,
            ),
            Err(PureMembraneError::PostExecAttestationFailed { .. })
        ));

        // Restore valid `task/` directory for cgroup memory.max fail-closed negative proofs (9..11):
        fs::create_dir_all(task_main_dir.join("fd")).unwrap();
        fs::create_dir_all(task_worker_dir.join("fd")).unwrap();
        for d in [&task_main_dir, &task_worker_dir] {
            symlink(&real_root, d.join("root")).unwrap();
            symlink(&real_root, d.join("cwd")).unwrap();
            for fd in [0, 1, 2] {
                symlink("/dev/null", d.join("fd").join(fd.to_string())).unwrap();
            }
            symlink("socket:[100]", d.join("fd").join("3")).unwrap();
        }
        fs::write(pid_dir.join("status"), valid_fk_status).unwrap();
        fs::write(task_main_dir.join("status"), valid_fk_status).unwrap();
        fs::write(task_worker_dir.join("status"), valid_fk_status).unwrap();

        // 9. Spoofed `SHAPER_EXPECTED_MEMORY_MAX_BYTES=18446744073709551615` (`u64::MAX`) in `/proc/<pid>/environ`
        //    combined with `memory.max = "max"` -> MUST ignore untrusted environ and FAIL CLOSED!
        fs::write(
            pid_dir.join("environ"),
            format!(
                "SHAPER_ORGANELLE_UNIT=compta-web\0SHAPER_PLAN_HASH={}\0SHAPER_EXPECTED_MEMORY_MAX_BYTES=18446744073709551615\0",
                plan.contract_sha256
            ),
        )
        .unwrap();
        fs::write(cg_slice_dir.join("memory.max"), "max\n").unwrap();
        let mut att_spoofed_unbounded = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        att_spoofed_unbounded.expected_listen_socket_ino = Some(100);
        assert_eq!(
            att_spoofed_unbounded.expected_memory_max_bytes,
            DEFAULT_ORGANELLE_MEMORY_MAX_BYTES
        );
        assert_eq!(
            att_spoofed_unbounded.cgroup_memory_max_state,
            Some(CgroupMemoryQuotaState::UnlimitedMax)
        );
        assert!(verify_post_exec_attestation(&plan, &att_spoofed_unbounded)
            .unwrap_err()
            .to_string()
            .contains("memory.max"));

        // Even if a caller synthetically sets `expected_memory_max_bytes = u64::MAX`, `verify_post_exec_attestation` rejects it:
        let mut att_forced_max = att_ok.clone();
        att_forced_max.expected_memory_max_bytes = u64::MAX;
        assert!(verify_post_exec_attestation(&plan, &att_forced_max)
            .unwrap_err()
            .to_string()
            .contains("invalid supervisor memory ceiling policy"));

        // 10. Missing `memory.max` file in organelle slice -> `MissingOrUnreadable` -> FAIL CLOSED!
        fs::remove_file(cg_slice_dir.join("memory.max")).unwrap();
        let mut att_missing_mem = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        att_missing_mem.expected_listen_socket_ino = Some(100);
        assert_eq!(
            att_missing_mem.cgroup_memory_max_state,
            Some(CgroupMemoryQuotaState::MissingOrUnreadable)
        );
        assert!(verify_post_exec_attestation(&plan, &att_missing_mem)
            .unwrap_err()
            .to_string()
            .contains("memory.max"));

        // 11. Organelle left in unbounded root cgroup (`0::/`) -> `RootCgroupUnbounded` -> FAIL CLOSED!
        fs::write(pid_dir.join("cgroup"), "0::/\n").unwrap();
        let mut att_root_cg = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        att_root_cg.expected_listen_socket_ino = Some(100);
        assert_eq!(
            att_root_cg.cgroup_memory_max_state,
            Some(CgroupMemoryQuotaState::RootCgroupUnbounded)
        );
        assert!(verify_post_exec_attestation(&plan, &att_root_cg)
            .unwrap_err()
            .to_string()
            .contains("memory.max"));

        drop(root_listeners);
        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    #[cfg(unix)]
    fn test_v253_supervisor_unit_binding_blocks_cross_organelle_quota_spoofing() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::symlink;
        use std::os::unix::net::UnixListener;

        // Construct two mutually-allowed engines (`a-engine` @ 32 MiB and `b-engine` @ 512 MiB)
        // sharing identical mounted socket sets (`/run/shaper/{a-engine,b-engine,funit-logger}.sock`).
        let mut contract = SpaceMembraneContract::canonical_sample("compta");
        contract.organelles.push(OrganelleSpec {
            name: "a-engine".to_string(),
            role: OrganelleRole::BusinessEngine,
            listen_socket: "/run/shaper/a-engine.sock".to_string(),
            socket_mode: CANONICAL_SOCKET_MODE,
            allow_af_inet: false,
            allowed_targets: vec!["b-engine".to_string(), "funit-logger".to_string()],
            network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
            memory_max_bytes: Some(32 * 1024 * 1024),
        });
        contract.organelles.push(OrganelleSpec {
            name: "b-engine".to_string(),
            role: OrganelleRole::BusinessEngine,
            listen_socket: "/run/shaper/b-engine.sock".to_string(),
            socket_mode: CANONICAL_SOCKET_MODE,
            allow_af_inet: false,
            allowed_targets: vec!["a-engine".to_string(), "funit-logger".to_string()],
            network_isolation: Some(NetworkIsolationPolicy::canonical_internal()),
            memory_max_bytes: Some(512 * 1024 * 1024),
        });
        let plan = SocketBusPlanner::plan(&contract).expect("plan with mutual engines must succeed");
        assert_eq!(
            plan.mount_views.get("a-engine").unwrap().mounted_socket_paths,
            plan.mount_views.get("b-engine").unwrap().mounted_socket_paths
        );

        let base_dir = std::env::temp_dir().join(format!(
            "podmesh_unit_spoof_{}_{}",
            std::process::id(),
            6464
        ));
        let _ = fs::remove_dir_all(&base_dir);
        let proc_root = base_dir.join("proc");
        let cgroup_root = base_dir.join("cgroup");
        let real_root = base_dir.join("organelle_root");
        let main_root_shaper = real_root.join("run").join("shaper");
        let pid: u32 = 6464;
        let pid_dir = proc_root.join(pid.to_string());
        let fd_dir = pid_dir.join("fd");
        let task_main_dir = pid_dir.join("task").join("6464");
        let cg_slice_dir = cgroup_root.join("a-engine-misplaced");

        fs::create_dir_all(&fd_dir).unwrap();
        fs::create_dir_all(task_main_dir.join("fd")).unwrap();
        fs::create_dir_all(&cg_slice_dir).unwrap();
        fs::create_dir_all(&main_root_shaper).unwrap();

        let root_shaper_handle = fs::File::open(&main_root_shaper).unwrap();
        let root_shaper_fd = root_shaper_handle.as_raw_fd();
        let mut root_listeners = Vec::new();
        for sname in ["a-engine.sock", "b-engine.sock", "funit-logger.sock"] {
            let short_sock = format!("/proc/self/fd/{}/{}", root_shaper_fd, sname);
            root_listeners.push(UnixListener::bind(&short_sock).unwrap());
        }
        for d in [&pid_dir, &task_main_dir] {
            symlink(&real_root, d.join("root")).unwrap();
            symlink(&real_root, d.join("cwd")).unwrap();
        }
        for d in [&fd_dir, &task_main_dir.join("fd")] {
            for fd in [0, 1, 2] {
                symlink("/dev/null", d.join(fd.to_string())).unwrap();
            }
            symlink("socket:[100]", d.join("3")).unwrap();
        }

        let status = "\
Name:\tb-engine\n\
Uid:\t1003\t1003\t1003\t1003\n\
Gid:\t1000\t1000\t1000\t1000\n\
CapPrm:\t0000000000000000\n\
CapEff:\t0000000000000000\n\
NoNewPrivs:\t1\n\
Seccomp:\t0\n\
ShaperCapMask:\t000000000000003f\n";
        fs::write(pid_dir.join("status"), status).unwrap();
        fs::write(task_main_dir.join("status"), status).unwrap();
        // Child spoofs `SHAPER_ORGANELLE_UNIT=b-engine` while misplaced in a 128 MiB cgroup (`> 32 MiB`):
        fs::write(
            pid_dir.join("environ"),
            format!(
                "SHAPER_ORGANELLE_UNIT=b-engine\0SHAPER_PLAN_HASH={}\0",
                plan.contract_sha256
            ),
        )
        .unwrap();
        fs::write(
            pid_dir.join("mountinfo"),
            "401 300 0:45 /a-engine.sock /run/shaper/a-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
             402 300 0:45 /b-engine.sock /run/shaper/b-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
             403 300 0:45 /funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n",
        )
        .unwrap();
        fs::write(pid_dir.join("cgroup"), "0::/a-engine-misplaced\n").unwrap();
        fs::write(cg_slice_dir.join("memory.max"), "134217728\n").unwrap();

        let mut att_spoofed = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "a-engine",
            &plan.contract_sha256,
        )
        .unwrap();
        att_spoofed.expected_listen_socket_ino = Some(100);
        // Policy identity stays strictly bound to supervisor `expected_unit = "a-engine"`:
        assert_eq!(att_spoofed.organelle, "a-engine");
        assert_eq!(att_spoofed.observed_env_unit.as_deref(), Some("b-engine"));
        let err_spoofed = verify_post_exec_attestation(&plan, &att_spoofed).unwrap_err();
        assert!(err_spoofed.to_string().contains("SHAPER_ORGANELLE_UNIT mismatch"));

        // Even if environ matches `a-engine`, the 128 MiB cgroup still fails `a-engine`'s 32 MiB ceiling:
        fs::write(
            pid_dir.join("environ"),
            format!(
                "SHAPER_ORGANELLE_UNIT=a-engine\0SHAPER_PLAN_HASH={}\0",
                plan.contract_sha256
            ),
        )
        .unwrap();
        let mut att_over_32m = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "a-engine",
            &plan.contract_sha256,
        )
        .unwrap();
        att_over_32m.expected_listen_socket_ino = Some(100);
        let err_over_32m = verify_post_exec_attestation(&plan, &att_over_32m).unwrap_err();
        assert!(err_over_32m.to_string().contains("invalid cgroup memory.max"));

        // Lowering `memory.max` to `33554432` (32 MiB) satisfies `a-engine`'s ceiling and passes completely:
        fs::write(cg_slice_dir.join("memory.max"), "33554432\n").unwrap();
        let mut att_valid_32m = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "a-engine",
            &plan.contract_sha256,
        )
        .unwrap();
        att_valid_32m.expected_listen_socket_ino = Some(100);
        assert!(verify_post_exec_attestation(&plan, &att_valid_32m).is_ok());

        drop(root_listeners);
        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn test_v253_per_thread_clone_files_and_unfiltered_socket_projection_attestation() {
        // Use Lxc shape here to isolate bare offline fixture checks (`mountinfo` + raw FD slot sets)
        // from Framekernel's mandatory symlink/provenance proof requirements (tested with full symlinks below).
        let mut contract = SpaceMembraneContract::canonical_sample("compta");
        contract.shape = ExecutionShape::Lxc;
        let plan = SocketBusPlanner::plan(&contract).expect("plan must succeed");

        let base_dir = std::env::temp_dir().join(format!(
            "podmesh_p1_r6_{}_{}",
            std::process::id(),
            7575
        ));
        let _ = fs::remove_dir_all(&base_dir);
        let proc_root = base_dir.join("proc");
        let cgroup_root = base_dir.join("cgroup");
        let pid: u32 = 7575;
        let pid_dir = proc_root.join(pid.to_string());
        let fd_dir = pid_dir.join("fd");
        let task_main_dir = pid_dir.join("task").join("7575");
        let task_worker_dir = pid_dir.join("task").join("7576");
        let cg_slice_dir = cgroup_root.join("organelle-attest");

        fs::create_dir_all(&fd_dir).unwrap();
        fs::create_dir_all(task_main_dir.join("fd")).unwrap();
        fs::create_dir_all(task_worker_dir.join("fd")).unwrap();
        fs::create_dir_all(&cg_slice_dir).unwrap();

        let valid_status = "\
Name:\tcompta-web\n\
Uid:\t1003\t1003\t1003\t1003\n\
Gid:\t1000\t1000\t1000\t1000\n\
CapPrm:\t0000000000000000\n\
CapEff:\t0000000000000000\n\
NoNewPrivs:\t1\n\
Seccomp:\t0\n\
ShaperCapMask:\t000000000000003d\n";

        let valid_mountinfo = "\
401 300 0:45 /compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
402 300 0:45 /compta-engine.sock /run/shaper/compta-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
403 300 0:45 /funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n";

        fs::write(pid_dir.join("status"), valid_status).unwrap();
        fs::write(task_main_dir.join("status"), valid_status).unwrap();
        fs::write(task_worker_dir.join("status"), valid_status).unwrap();
        fs::write(
            pid_dir.join("environ"),
            format!(
                "SHAPER_ORGANELLE_UNIT=compta-web\0SHAPER_PLAN_HASH={}\0",
                plan.contract_sha256
            ),
        )
        .unwrap();
        fs::write(pid_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_main_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(pid_dir.join("cgroup"), "0::/organelle-attest\n").unwrap();
        fs::write(task_main_dir.join("cgroup"), "0::/organelle-attest\n").unwrap();
        fs::write(task_worker_dir.join("cgroup"), "0::/organelle-attest\n").unwrap();
        fs::write(cg_slice_dir.join("memory.max"), "33554432\n").unwrap();

        for d in [&fd_dir, &task_main_dir.join("fd"), &task_worker_dir.join("fd")] {
            for fd in [0, 1, 2, 3] {
                fs::write(d.join(fd.to_string()), "").unwrap();
            }
        }

        // Baseline valid multi-thread inspection passes:
        let ok_att = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert_eq!(ok_att.open_fds, vec![0, 1, 2, 3]);
        assert!(verify_post_exec_attestation(&plan, &ok_att).is_ok());

        // P1-1a: Worker thread unshared descriptor table (`unshare(CLONE_FILES)`) retains FD 4 while main only has 0..=3 -> FAIL CLOSED!
        fs::write(task_worker_dir.join("fd").join("4"), "").unwrap();
        let leaked_tid_fd = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert_eq!(leaked_tid_fd.open_fds, vec![0, 1, 2, 3, 4]);
        assert!(verify_post_exec_attestation(&plan, &leaked_tid_fd).is_err());
        fs::remove_file(task_worker_dir.join("fd").join("4")).unwrap();

        // P1-1b: Worker thread closed FD 3 (`SD_LISTEN_FDS_START`) in its unshared descriptor table -> FAIL CLOSED!
        fs::remove_file(task_worker_dir.join("fd").join("3")).unwrap();
        let missing_tid_fd3 = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert_eq!(missing_tid_fd3.open_fds, vec![0, 1, 2]);
        assert!(verify_post_exec_attestation(&plan, &missing_tid_fd3).is_err());
        fs::write(task_worker_dir.join("fd").join("3"), "").unwrap();

        // P1-1b-std: Worker thread closed FD 0, FD 1, or FD 2 in its unshared descriptor table ->
        // intersection prevents main thread's `{0, 1, 2, 3}` from masking the missing standard stream FD!
        for closed_fd in [0, 1, 2] {
            let p = task_worker_dir.join("fd").join(closed_fd.to_string());
            fs::remove_file(&p).unwrap();
            let missing_std_att = inspect_linux_proc_attestation_from_roots(
                &proc_root,
                &cgroup_root,
                pid,
                "compta-web",
                &plan.contract_sha256,
            )
            .unwrap();
            assert!(!missing_std_att.open_fds.contains(&closed_fd));
            assert!(verify_post_exec_attestation(&plan, &missing_std_att).is_err());
            fs::write(&p, "").unwrap();
        }

        // P1-1c: Worker thread swapped FD 3 via `dup2` to a different socket inode (`symlink` target mismatch) -> FAIL CLOSED!
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            for d in [&fd_dir, &task_main_dir.join("fd"), &task_worker_dir.join("fd")] {
                for fd in [0, 1, 2, 3] {
                    let _ = fs::remove_file(d.join(fd.to_string()));
                }
                for fd in [0, 1, 2] {
                    symlink("/dev/null", d.join(fd.to_string())).unwrap();
                }
            }
            symlink("socket:[100]", fd_dir.join("3")).unwrap();
            symlink("socket:[100]", task_main_dir.join("fd").join("3")).unwrap();
            symlink("socket:[999]", task_worker_dir.join("fd").join("3")).unwrap();
            assert!(inspect_linux_proc_attestation_from_roots(
                &proc_root,
                &cgroup_root,
                pid,
                "compta-web",
                &plan.contract_sha256,
            )
            .is_err());
            for d in [&fd_dir, &task_main_dir.join("fd"), &task_worker_dir.join("fd")] {
                for fd in [0, 1, 2, 3] {
                    let _ = fs::remove_file(d.join(fd.to_string()));
                    fs::write(d.join(fd.to_string()), "").unwrap();
                }
            }
        }

        // P1-1d: Worker thread diverged mount namespace (`task/7576/mountinfo`) or cgroup (`task/7576/cgroup`) -> FAIL CLOSED!
        fs::write(
            task_worker_dir.join("mountinfo"),
            format!(
                "{}404 300 0:45 /funit-vault.sock /run/shaper/funit-vault.sock rw,nosuid - tmpfs tmpfs rw\n",
                valid_mountinfo
            ),
        )
        .unwrap();
        assert!(inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());
        fs::write(task_worker_dir.join("mountinfo"), valid_mountinfo).unwrap();

        fs::write(task_worker_dir.join("cgroup"), "0::/\n").unwrap();
        assert!(inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());
        fs::write(task_worker_dir.join("cgroup"), "0::/organelle-attest\n").unwrap();

        // P1-2a: Non-`.sock` projection (`/run/shaper/vault-access`) in `mountinfo` -> recorded in `observed_mounted_sockets` & FAIL CLOSED!
        let non_sock_mi = format!(
            "{}404 300 0:45 /vault-access /run/shaper/vault-access rw,nosuid - tmpfs tmpfs rw\n",
            valid_mountinfo
        );
        fs::write(pid_dir.join("mountinfo"), &non_sock_mi).unwrap();
        fs::write(task_main_dir.join("mountinfo"), &non_sock_mi).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), &non_sock_mi).unwrap();
        let non_sock_att = inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert!(non_sock_att
            .observed_mounted_sockets
            .iter()
            .any(|p| p == "/run/shaper/vault-access"));
        assert!(verify_post_exec_attestation(&plan, &non_sock_att).is_err());

        // P1-2b: Source/target alias mount (`/shaper_bus/funit-vault.sock` -> `/run/shaper/compta-engine.sock`) -> FAIL CLOSED!
        let aliased_mi = "\
401 300 0:45 /shaper_bus/compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
402 300 0:45 /shaper_bus/funit-vault.sock /run/shaper/compta-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
403 300 0:45 /shaper_bus/funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n";
        fs::write(pid_dir.join("mountinfo"), aliased_mi).unwrap();
        fs::write(task_main_dir.join("mountinfo"), aliased_mi).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), aliased_mi).unwrap();
        assert!(inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());

        // P1-2c: Out-of-tree socket bind mount (`/shaper_bus/funit-vault.sock` -> `/tmp/vault-access`) -> FAIL CLOSED!
        let out_of_tree_mi = format!(
            "{}405 300 0:45 /shaper_bus/funit-vault.sock /tmp/vault-access rw,nosuid - tmpfs tmpfs rw\n",
            valid_mountinfo
        );
        fs::write(pid_dir.join("mountinfo"), &out_of_tree_mi).unwrap();
        fs::write(task_main_dir.join("mountinfo"), &out_of_tree_mi).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), &out_of_tree_mi).unwrap();
        assert!(inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());

        // P1-2d: `<pid>/root/run/shaper` containing non-`.sock` UNIX socket (`vault-access`) or non-socket regular file -> FAIL CLOSED!
        fs::write(pid_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_main_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), valid_mountinfo).unwrap();
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::net::UnixListener;

            let root_shaper = pid_dir.join("root").join("run").join("shaper");
            fs::create_dir_all(&root_shaper).unwrap();
            let dir_handle = fs::File::open(&root_shaper).unwrap();
            let dir_fd = dir_handle.as_raw_fd();
            let mut listeners = Vec::new();
            for sname in [
                "compta-web.sock",
                "compta-engine.sock",
                "funit-logger.sock",
                "vault-access",
            ] {
                let short_bind_path = format!("/proc/self/fd/{}/{}", dir_fd, sname);
                listeners.push(UnixListener::bind(&short_bind_path).unwrap());
            }
            let root_non_sock = inspect_linux_proc_attestation_from_roots(
                &proc_root,
                &cgroup_root,
                pid,
                "compta-web",
                &plan.contract_sha256,
            );
            // Either `inspect` rejects mountinfo-vs-root divergence directly OR `verify` rejects `vault-access`:
            match root_non_sock {
                Err(_) => {}
                Ok(att) => assert!(verify_post_exec_attestation(&plan, &att).is_err()),
            }
            drop(listeners);

            // Regular non-socket file inside `<pid>/root/run/shaper` -> rejected on file-type check!
            fs::remove_file(root_shaper.join("vault-access")).unwrap();
            fs::write(root_shaper.join("compta-web.sock.fake"), "not-a-socket").unwrap();
            assert!(inspect_linux_proc_attestation_from_roots(
                &proc_root,
                &cgroup_root,
                pid,
                "compta-web",
                &plan.contract_sha256,
            )
            .is_err());
        }

        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn test_v253_cgroup_freeze_barrier_mandatory_proc_root_and_duplicate_status_rejection() {
        // 1. Duplicate security keys in `/proc/<pid>/status` are rejected fail-closed.
        let dup_status = "Name:\tcompta-web\nNoNewPrivs:\t1\nSeccomp:\t0\nSeccomp:\t2\n";
        assert!(parse_proc_status_record(dup_status).is_err());

        // 2. Mandatory `root` symlink check (`require_root_link = true`) fails closed on `NotFound`.
        let base_dir = std::env::temp_dir().join(format!(
            "podmesh-v253-freeze-root-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base_dir);
        fs::create_dir_all(&base_dir).unwrap();
        assert!(
            inspect_proc_root_shaper_dir(&base_dir.join("missing-root"), true, true, None).is_err()
        );
        assert_eq!(
            inspect_proc_root_shaper_dir(&base_dir.join("missing-root"), true, false, None).unwrap(),
            None
        );

        // 3. `CgroupFreezeGuard` engages `cgroup.freeze = 1`, verifies `cgroup.events` `frozen 1`,
        // and automatically thaws `cgroup.freeze = 0` on RAII Drop.
        let cg_dir = base_dir.join("shaper").join("compta-web");
        fs::create_dir_all(&cg_dir).unwrap();
        fs::write(cg_dir.join("cgroup.freeze"), "0\n").unwrap();
        fs::write(cg_dir.join("cgroup.events"), "populated 1\nfrozen 1\n").unwrap();
        {
            let guard = CgroupFreezeGuard::acquire(&cg_dir).unwrap();
            assert_eq!(
                fs::read_to_string(cg_dir.join("cgroup.freeze")).unwrap().trim(),
                "1"
            );
            guard.verify_still_frozen().unwrap();

            // Tampering `cgroup.freeze` back to `0` mid-snapshot fails `verify_still_frozen`!
            fs::write(cg_dir.join("cgroup.freeze"), "0\n").unwrap();
            assert!(guard.verify_still_frozen().is_err());
        }
        assert_eq!(
            fs::read_to_string(cg_dir.join("cgroup.freeze")).unwrap().trim(),
            "0"
        );

        // Missing or unquiesced `cgroup.events` fails closed and still thaws `cgroup.freeze` to `0`.
        fs::write(cg_dir.join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        assert!(CgroupFreezeGuard::acquire(&cg_dir).is_err());
        assert_eq!(
            fs::read_to_string(cg_dir.join("cgroup.freeze")).unwrap().trim(),
            "0"
        );

        // 4. Pre-existing `cgroup.freeze == 1` MUST NEVER be thawed on initial read error, malformed value,
        // `cgroup.events` error, or normal `Drop`!
        let missing_cg_dir = base_dir.join("shaper").join("missing-freeze");
        fs::create_dir_all(&missing_cg_dir).unwrap();
        assert!(CgroupFreezeGuard::acquire(&missing_cg_dir).is_err());
        assert!(!missing_cg_dir.join("cgroup.freeze").exists());

        fs::write(cg_dir.join("cgroup.freeze"), "invalid\n").unwrap();
        fs::write(cg_dir.join("cgroup.events"), "populated 1\nfrozen 1\n").unwrap();
        assert!(CgroupFreezeGuard::acquire(&cg_dir).is_err());
        assert_eq!(
            fs::read_to_string(cg_dir.join("cgroup.freeze")).unwrap().trim(),
            "invalid"
        );

        // Injected transient read error while `cgroup.freeze` is already `1` MUST abort BEFORE writing
        // and MUST NOT construct a guard that thaws `cgroup.freeze` to `0` on `Drop`:
        fs::write(cg_dir.join("cgroup.freeze"), "1\n").unwrap();
        assert!(CgroupFreezeGuard::acquire_with_initial_reader(&cg_dir, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "injected transient EIO on initial cgroup.freeze read",
            ))
        })
        .is_err());
        assert_eq!(
            fs::read_to_string(cg_dir.join("cgroup.freeze")).unwrap().trim(),
            "1"
        );

        // Pre-frozen `cgroup.freeze == 1` + later `cgroup.events` quiescence timeout MUST preserve `1` on `Drop`:
        fs::write(cg_dir.join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        assert!(CgroupFreezeGuard::acquire(&cg_dir).is_err());
        assert_eq!(
            fs::read_to_string(cg_dir.join("cgroup.freeze")).unwrap().trim(),
            "1"
        );

        // Pre-frozen `cgroup.freeze == 1` + `frozen 1` succeeds and preserves `1` on `Drop`:
        fs::write(cg_dir.join("cgroup.events"), "populated 1\nfrozen 1\n").unwrap();
        {
            let pre_frozen_guard = CgroupFreezeGuard::acquire(&cg_dir).unwrap();
            pre_frozen_guard.verify_still_frozen().unwrap();
        }
        assert_eq!(
            fs::read_to_string(cg_dir.join("cgroup.freeze")).unwrap().trim(),
            "1"
        );

        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    #[cfg(unix)]
    fn test_v253_fd_capability_identity_and_unmounted_local_socket_rejection() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::symlink;
        use std::os::unix::net::UnixListener;

        let contract = SpaceMembraneContract::canonical_sample("compta");
        let plan = SocketBusPlanner::plan(&contract).expect("plan must succeed");

        let base_dir = std::env::temp_dir().join(format!(
            "podmesh_p1_r8_{}_{}",
            std::process::id(),
            8686
        ));
        let _ = fs::remove_dir_all(&base_dir);
        let proc_root = base_dir.join("proc");
        let cgroup_root = base_dir.join("cgroup");
        let bus_dir = base_dir.join("shaper_bus");
        let pid: u32 = 8686;
        let pid_dir = proc_root.join(pid.to_string());
        let fd_dir = pid_dir.join("fd");
        let task_main_dir = pid_dir.join("task").join("8686");
        let task_worker_dir = pid_dir.join("task").join("8687");
        let cg_slice_dir = cgroup_root.join("organelle-attest");

        fs::create_dir_all(&fd_dir).unwrap();
        fs::create_dir_all(task_main_dir.join("fd")).unwrap();
        fs::create_dir_all(task_worker_dir.join("fd")).unwrap();
        fs::create_dir_all(&cg_slice_dir).unwrap();
        fs::create_dir_all(&bus_dir).unwrap();

        let valid_status = "\
Name:\tcompta-web\n\
Uid:\t1003\t1003\t1003\t1003\n\
Gid:\t1000\t1000\t1000\t1000\n\
CapPrm:\t0000000000000000\n\
CapEff:\t0000000000000000\n\
NoNewPrivs:\t1\n\
Seccomp:\t0\n\
ShaperCapMask:\t000000000000003d\n";

        let valid_mountinfo = "\
401 300 0:45 /shaper_bus/compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
402 300 0:45 /shaper_bus/compta-engine.sock /run/shaper/compta-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
403 300 0:45 /shaper_bus/funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n";

        fs::write(pid_dir.join("status"), valid_status).unwrap();
        fs::write(task_main_dir.join("status"), valid_status).unwrap();
        fs::write(task_worker_dir.join("status"), valid_status).unwrap();
        fs::write(
            pid_dir.join("environ"),
            format!(
                "SHAPER_ORGANELLE_UNIT=compta-web\0SHAPER_PLAN_HASH={}\0",
                plan.contract_sha256
            ),
        )
        .unwrap();
        fs::write(pid_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_main_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(pid_dir.join("cgroup"), "0::/organelle-attest\n").unwrap();
        fs::write(task_main_dir.join("cgroup"), "0::/organelle-attest\n").unwrap();
        fs::write(task_worker_dir.join("cgroup"), "0::/organelle-attest\n").unwrap();
        fs::write(cg_slice_dir.join("memory.max"), "33554432\n").unwrap();

        // Populate approved staging bus sockets and hardlink them into `<root>/run/shaper`
        // (simulating `MS_BIND` preserving exact `(st_dev, st_ino)` provenance).
        let bus_handle = fs::File::open(&bus_dir).unwrap();
        let bus_fd = bus_handle.as_raw_fd();
        let mut bus_listeners = Vec::new();
        let real_root = base_dir.join("organelle_root");
        let main_root_shaper = real_root.join("run").join("shaper");
        fs::create_dir_all(&main_root_shaper).unwrap();
        for d in [&pid_dir, &task_main_dir, &task_worker_dir] {
            symlink(&real_root, d.join("root")).unwrap();
            symlink(&real_root, d.join("cwd")).unwrap();
        }

        for sname in ["compta-web.sock", "compta-engine.sock", "funit-logger.sock"] {
            let short_bus_path = format!("/proc/self/fd/{}/{}", bus_fd, sname);
            bus_listeners.push(UnixListener::bind(&short_bus_path).unwrap());
            fs::hard_link(bus_dir.join(sname), main_root_shaper.join(sname)).unwrap();
        }

        for d in [&fd_dir, &task_main_dir.join("fd"), &task_worker_dir.join("fd")] {
            for fd in [0, 1, 2] {
                symlink("/dev/null", d.join(fd.to_string())).unwrap();
            }
            symlink("socket:[100]", d.join("3")).unwrap();
        }

        // 0. Baseline valid inspection with symlink-backed FDs and staging-bus provenance:
        let mut baseline_att = inspect_linux_proc_attestation_from_roots_with_bus(
            &proc_root,
            &cgroup_root,
            Some(&bus_dir),
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert_eq!(baseline_att.observed_listen_socket_ino, Some(100));
        assert_eq!(baseline_att.standard_streams_null_verified, Some(true));
        // Omitting `expected_listen_socket_ino` on a symlink-backed/live FD table MUST fail closed!
        assert!(verify_post_exec_attestation(&plan, &baseline_att).is_err());
        // Wrong `expected_listen_socket_ino` (`999` != `100`) MUST fail closed!
        baseline_att.expected_listen_socket_ino = Some(999);
        assert!(verify_post_exec_attestation(&plan, &baseline_att).is_err());
        // Authorized `expected_listen_socket_ino = Some(100)` PASSES!
        baseline_att.expected_listen_socket_ino = Some(100);
        assert!(verify_post_exec_attestation(&plan, &baseline_att).is_ok());

        // 1. P1-1a (`dup2(4, 0); close(4)` on unshared worker thread):
        // FD numbers across main + worker remain strictly `{0, 1, 2, 3}` and FD 3 remains `socket:[100]`,
        // while worker's FD 0 transports an unauthorized capability (`/etc/shaper/manifest.json`) -> FAIL CLOSED!
        fs::remove_file(task_worker_dir.join("fd").join("0")).unwrap();
        symlink(
            "/etc/shaper/manifest.json",
            task_worker_dir.join("fd").join("0"),
        )
        .unwrap();
        assert!(inspect_linux_proc_attestation_from_roots_with_bus(
            &proc_root,
            &cgroup_root,
            Some(&bus_dir),
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());
        fs::remove_file(task_worker_dir.join("fd").join("0")).unwrap();
        symlink("/dev/null", task_worker_dir.join("fd").join("0")).unwrap();

        // 1b. Closing any standard stream (`FD 0`, `FD 1`, or `FD 2`) in either the main FD table OR
        // in an unshared `CLONE_FILES` worker FD table MUST fail closed during symlink-backed inspection
        // (never falsely certifying `std_streams_null_verified = Some(true)` on absent descriptors)!
        for std_fd in ["0", "1", "2"] {
            let main_fd_link = fd_dir.join(std_fd);
            fs::remove_file(&main_fd_link).unwrap();
            assert!(inspect_linux_proc_attestation_from_roots_with_bus(
                &proc_root,
                &cgroup_root,
                Some(&bus_dir),
                pid,
                "compta-web",
                &plan.contract_sha256,
            )
            .is_err());
            symlink("/dev/null", &main_fd_link).unwrap();

            let worker_fd_link = task_worker_dir.join("fd").join(std_fd);
            fs::remove_file(&worker_fd_link).unwrap();
            assert!(inspect_linux_proc_attestation_from_roots_with_bus(
                &proc_root,
                &cgroup_root,
                Some(&bus_dir),
                pid,
                "compta-web",
                &plan.contract_sha256,
            )
            .is_err());
            symlink("/dev/null", &worker_fd_link).unwrap();
        }

        // 2. P1-2a (Unmounted local socket in `/run/shaper` must NEVER complete a missing `mountinfo` projection):
        // Remove `compta-engine.sock` from `mountinfo` while keeping `/run/shaper/compta-engine.sock` visible -> FAIL CLOSED
        // even WITHOUT `bus_dir` provenance check (strict separate equality, zero unioning)!
        let incomplete_mountinfo = "\
401 300 0:45 /shaper_bus/compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
403 300 0:45 /shaper_bus/funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n";
        fs::write(pid_dir.join("mountinfo"), incomplete_mountinfo).unwrap();
        fs::write(task_main_dir.join("mountinfo"), incomplete_mountinfo).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), incomplete_mountinfo).unwrap();
        assert!(inspect_linux_proc_attestation_from_roots(
            &proc_root,
            &cgroup_root,
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());

        // 3. P1-2b (Locally-created socket in `/run/shaper/compta-engine.sock` with distinct `(st_dev, st_ino)`
        // from `/run/shaper_bus/compta-engine.sock`, even if `mountinfo` claims a projection) -> FAIL CLOSED!
        fs::write(pid_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_main_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::remove_file(main_root_shaper.join("compta-engine.sock")).unwrap();
        let root_shaper_handle = fs::File::open(&main_root_shaper).unwrap();
        let local_sock_bind = format!(
            "/proc/self/fd/{}/compta-engine.sock",
            root_shaper_handle.as_raw_fd()
        );
        let _local_forged_listener = UnixListener::bind(&local_sock_bind).unwrap();
        assert!(inspect_linux_proc_attestation_from_roots_with_bus(
            &proc_root,
            &cgroup_root,
            Some(&bus_dir),
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());

        drop(bus_listeners);
        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    #[cfg(unix)]
    fn test_v253_cwd_root_provenance_and_thread_fs_divergence_rejection() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::symlink;
        use std::os::unix::net::UnixListener;

        let contract = SpaceMembraneContract::canonical_sample("compta");
        let plan = SocketBusPlanner::plan(&contract).unwrap();

        let base_dir = std::env::temp_dir().join(format!(
            "podmesh-v253-cwd-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let proc_root = base_dir.join("proc");
        let cgroup_root = base_dir.join("cgroup");
        let bus_dir = base_dir.join("shaper_bus");
        let pid = 4243u32;
        let worker_tid = 4244u32;
        let pid_dir = proc_root.join(pid.to_string());
        let task_main_dir = pid_dir.join("task").join(pid.to_string());
        let task_worker_dir = pid_dir.join("task").join(worker_tid.to_string());
        let fd_dir = pid_dir.join("fd");
        let cg_slice_dir = cgroup_root.join("organelle-cwd");
        fs::create_dir_all(&fd_dir).unwrap();
        fs::create_dir_all(task_main_dir.join("fd")).unwrap();
        fs::create_dir_all(task_worker_dir.join("fd")).unwrap();
        fs::create_dir_all(&cg_slice_dir).unwrap();
        fs::create_dir_all(&bus_dir).unwrap();

        let valid_status = "\
Name:\tcompta-web\n\
Uid:\t1003\t1003\t1003\t1003\n\
CapPrm:\t0000000000000000\n\
CapEff:\t0000000000000000\n\
NoNewPrivs:\t1\n\
Seccomp:\t0\n\
ShaperCapMask:\t000000000000003d\n";
        let valid_mountinfo = "\
100 100 0:13 / / rw - ramfs rootfs rw\n\
401 300 0:45 /shaper_bus/compta-web.sock /run/shaper/compta-web.sock rw,nosuid - tmpfs tmpfs rw\n\
402 300 0:45 /shaper_bus/compta-engine.sock /run/shaper/compta-engine.sock rw,nosuid - tmpfs tmpfs rw\n\
403 300 0:45 /shaper_bus/funit-logger.sock /run/shaper/funit-logger.sock rw,nosuid - tmpfs tmpfs rw\n";

        fs::write(pid_dir.join("status"), valid_status).unwrap();
        fs::write(task_main_dir.join("status"), valid_status).unwrap();
        fs::write(task_worker_dir.join("status"), valid_status).unwrap();
        fs::write(
            pid_dir.join("environ"),
            format!(
                "SHAPER_ORGANELLE_UNIT=compta-web\0SHAPER_PLAN_HASH={}\0",
                plan.contract_sha256
            ),
        )
        .unwrap();
        fs::write(pid_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_main_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(task_worker_dir.join("mountinfo"), valid_mountinfo).unwrap();
        fs::write(pid_dir.join("cgroup"), "0::/organelle-cwd\n").unwrap();
        fs::write(task_main_dir.join("cgroup"), "0::/organelle-cwd\n").unwrap();
        fs::write(task_worker_dir.join("cgroup"), "0::/organelle-cwd\n").unwrap();
        fs::write(cg_slice_dir.join("memory.max"), "33554432\n").unwrap();

        let bus_handle = fs::File::open(&bus_dir).unwrap();
        let bus_fd = bus_handle.as_raw_fd();
        let mut bus_listeners = Vec::new();
        let real_root = base_dir.join("organelle_root");
        let main_root_shaper = real_root.join("run").join("shaper");
        fs::create_dir_all(&main_root_shaper).unwrap();

        for d in [&pid_dir, &task_main_dir, &task_worker_dir] {
            symlink(&real_root, d.join("root")).unwrap();
            symlink(&real_root, d.join("cwd")).unwrap();
        }

        for sname in ["compta-web.sock", "compta-engine.sock", "funit-logger.sock"] {
            let short_bus_path = format!("/proc/self/fd/{}/{}", bus_fd, sname);
            bus_listeners.push(UnixListener::bind(&short_bus_path).unwrap());
            fs::hard_link(bus_dir.join(sname), main_root_shaper.join(sname)).unwrap();
        }
        // Group-accessible forbidden socket in original staging bus:
        let vault_bus_path = format!("/proc/self/fd/{}/funit-vault.sock", bus_fd);
        bus_listeners.push(UnixListener::bind(&vault_bus_path).unwrap());

        for d in [&fd_dir, &task_main_dir.join("fd"), &task_worker_dir.join("fd")] {
            for fd in [0, 1, 2] {
                symlink("/dev/null", d.join(fd.to_string())).unwrap();
            }
            symlink("socket:[100]", d.join("3")).unwrap();
        }

        // 0. Baseline with `cwd == root` across all threads passes:
        let mut att = inspect_linux_proc_attestation_from_roots_with_bus(
            &proc_root,
            &cgroup_root,
            Some(&bus_dir),
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .unwrap();
        assert_eq!(att.cwd_root_verified, Some(true));
        att.expected_listen_socket_ino = Some(100);
        assert!(verify_post_exec_attestation(&plan, &att).is_ok());

        // 1. Residual `cwd` pointing to masked staging bus `bus_dir` across process -> FAIL CLOSED!
        for d in [&pid_dir, &task_main_dir, &task_worker_dir] {
            fs::remove_file(d.join("cwd")).unwrap();
            symlink(&bus_dir, d.join("cwd")).unwrap();
        }
        assert!(inspect_linux_proc_attestation_from_roots_with_bus(
            &proc_root,
            &cgroup_root,
            Some(&bus_dir),
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());

        // 2. Main thread `cwd == root`, but worker thread (`unshare(CLONE_FS)`) retains `bus_dir` `cwd` -> FAIL CLOSED!
        for d in [&pid_dir, &task_main_dir] {
            fs::remove_file(d.join("cwd")).unwrap();
            symlink(&real_root, d.join("cwd")).unwrap();
        }
        assert!(inspect_linux_proc_attestation_from_roots_with_bus(
            &proc_root,
            &cgroup_root,
            Some(&bus_dir),
            pid,
            "compta-web",
            &plan.contract_sha256,
        )
        .is_err());

        drop(bus_listeners);
        let _ = fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn p2_6_and_p2_9_canonical_tid_fd_and_cgroup_mountinfo_fallback() {
        let base_dir = std::env::temp_dir().join(format!(
            "podmesh-membrane-p2-6-9-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let proc_root = base_dir.join("proc");
        let task_dir = proc_root.join("42/task");
        let self_dir = proc_root.join("self");
        fs::create_dir_all(&task_dir).unwrap();
        fs::create_dir_all(&self_dir).unwrap();

        // P2-9: non-canonical "+42" or "042" thread entry is rejected closed.
        fs::create_dir_all(task_dir.join("+42")).unwrap();
        assert!(read_sorted_task_tids(&task_dir).is_err());
        fs::remove_dir_all(task_dir.join("+42")).unwrap();
        fs::create_dir_all(task_dir.join("042")).unwrap();
        assert!(read_sorted_task_tids(&task_dir).is_err());
        fs::remove_dir_all(task_dir.join("042")).unwrap();
        fs::create_dir_all(task_dir.join("42")).unwrap();
        assert_eq!(read_sorted_task_tids(&task_dir).unwrap(), vec![42]);

        // P2-6: verify_cgroup_mounts_readonly falls back to /proc/self/mountinfo when /proc/<pid>/mountinfo is absent.
        fs::write(
            self_dir.join("mountinfo"),
            "25 1 0:22 / /sys/fs/cgroup ro,nosuid,nodev,noexec,relatime - cgroup2 cgroup2 rw\n",
        )
        .unwrap();
        assert!(verify_cgroup_mounts_readonly(&proc_root, 42).is_ok());

        fs::write(
            self_dir.join("mountinfo"),
            "25 1 0:22 / /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime - cgroup2 cgroup2 rw\n",
        )
        .unwrap();
        assert!(verify_cgroup_mounts_readonly(&proc_root, 42).is_err());

        let _ = fs::remove_dir_all(&base_dir);
    }
}
