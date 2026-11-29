# Framekernel Membrane Execution Profile v2 (`shape: framekernel`)

> **Profile Version**: 2.0.0  
> **Status**: Living Architectural Specification (Canonical Public Standard)  
> **Custody Area**: `DIFFUSION/PUBLIC` (`podmesh/docs`)  
> **Governing Laws**: Law 26 (Pure Membrane), Law 27 (Coordination Protocol), Law 28 (3-Tier Storage Tripartition), Law 29 (Zero-TCP/Zero-VSOCK Organelle Socket Contract)  
> **Verification Profile**: Hardware-Qualified Ring-0 Safe Rust (`#![deny(unsafe_code)]`) & Multi-UID Confinement  
> **License Profile**: MPL-2.0 (File-Level Copyleft & Upstream Protection)

---

## 1. Purpose and Scope

The **Framekernel Membrane Profile v2** (`shape: framekernel`) defines the sovereign, high-assurance execution boundary for PodMesh Spaces (universes) and their constituent Functional Units (organelles).

While traditional container platforms (`lxc` and `nested`) isolate workloads across a shared monolithic host Linux kernel, the `framekernel` profile deploys each Space inside a dedicated, memory-safe Rust **Framekernel** virtual machine. It combines:
1. **Ring 0 Memory Safety**: Complete isolation of the Trusted Computing Base (`ostd`) from kernel services written in 100% Safe Rust (`#![deny(unsafe_code)]`).
2. **Semantic Multi-Depth Containment**: 4 orthogonal containment depths without nested hypervisor (`KVM-in-KVM`) penalties.
3. **Storage Tripartition & CoW Engine**: Native integration of `MlsDisk` (AEAD transactional block store), `OverlayFS`, and `VirtioFS` bridging to host `MeshFS` without porting in-guest Btrfs.
4. **Kerckhoffs-Compliant Active Defense ("Fork-on-Alert")**: Storage-native immunity against ransomware and cryptolockers, preserving strict data durability and zero silent data loss.

---

## 2. Core Architectural Pillars

```text
Depth 0: Host Hypervisor Node (Proxmox VE · KVM · MeshFS Cluster · WireGuard)
  │
  └── Depth 1: Space Membrane (Dedicated Safe Rust Framekernel VM · MPL-2.0)
        │
        ├── Depth 2: Organelle Process Boundary (Hardware MMU CR3 · MountNamespace)
        │     ├── funit-vault-engine (AES-256-GCM / Cedar Policy)
        │     ├── funit-logger-engine (Fjall LSM-tree)
        │     ├── funit-queue-engine (Redb ACID)
        │     ├── funit-maestro-engine (Orchestration & Fencing)
        │     ├── *-engine (Pure Rust Business Star)
        │     └── *-web (univ-webapp-core React 19 + Tailwind 4)
        │
        └── Depth 3: Directional Capability IPC (/run/shaper/*.sock · Zero-IP)
              └── SO_PEERCRED Verification · SCM_RIGHTS · No Internal TCP
```

### 2.1 Small Trusted Computing Base (`ostd` vs `kernel`)
- **TCB Framework (`ostd/`, ~54k LoC)**: Encapsulates hardware access, MMU page table manipulations (`CR3`), CPU context switching, APIC interrupts, and DMA buffer lifetimes (`DmaStream`). Contains all necessary audited `unsafe` blocks.
- **Kernel Services (`kernel/`, ~207k LoC)**: The entire Virtual Filesystem (VFS), POSIX syscall implementations (178 modules), network stack (`aster-bigtcp`), VirtIO drivers, and namespace logic enforce `#![deny(unsafe_code)]` with **zero `unsafe` blocks**. Kernel parser exploits cannot escalate to Ring 0.

### 2.2 Semantic Multi-Depth Containment ("Flat Execution, Deep Semantics")
- **Depth 0 (Host Boundary)**: Hardware-enforced virtualization (`VT-x` / `AMD-V` EPT/NPT) isolating VM boundaries, cluster-wide `MeshFS v2.4.1` replication over WireGuard, and physical snapshot management.
- **Depth 1 (Membrane Boundary)**: Dedicated Framekernel instance running the in-guest supervisor (`shaper-fk-init`, PID 1) paired with the declarative contract compiler and post-exec `/proc/<pid>` confinement verifier (`podmesh-membrane-init`), communicating with the host bridge exclusively over authenticated `virtio-vsock` (`AF_VSOCK`).
- **Depth 2 (Organelle Boundary)**: Each functional unit executes in an isolated Ring-3 hardware address space with a private `MountNamespace` (`unshare(CLONE_NEWNS)`), layered rootfs (`overlayfs`), and unprivileged credentials.
- **Depth 3 (Directional Capability View)**: Synthetic `/run/shaper/` tmpfs exposing **only** authorized peer sockets declared in the Space communication matrix. Internal organelles have `AF_INET` / `AF_INET6` physically stripped from their syscall dispatch table.

---

## 3. Storage Tripartition & Persistence Architecture

In strict conformance with **Canonical Law 28**, the `framekernel` profile enforces a 3-tier storage model across native Safe Rust subsystems without requiring guest Btrfs:

```text
┌────────────────────────────────────────────────────────────────────────┐
│                        3-TIER STORAGE TRIPARTITION                     │
├──────────────┬───────────────────────────────┬─────────────────────────┤
│ Tier 0: CODE │ Pure Git source (< 20 MiB)   │ Packaged in immutable   │
│              │ Binaries & static assets      │ digest OCI layers       │
├──────────────┼───────────────────────────────┼─────────────────────────┤
│ Tier 1:      │ Irreplaceable non-Git data   │ Content-Addressed BLAKE3│
│ SOURCE MEDIA │ Heavy (.mp4, audio, PDFs)     │ O(1) Zero-Transit backup│
│ & ASSETS     │ Small (uploads, CRM, invoices)│ Write-Once-Read-Many    │
├──────────────┼───────────────────────────────┼─────────────────────────┤
│ Tier 2:      │ Regenerable thumbnails,       │ Ephemeral local storage │
│ DERIVED CACHE│ transcodes, WebP, waveforms   │ Never in Git or backups │
└──────────────┴───────────────────────────────┴─────────────────────────┘
```

### Guest Storage Implementation
1. **`MlsDisk` (Transactional Authenticated Block Store)**:
   - 5-layer Copy-on-Write and LSM-tree architecture (`0-bio`, `1-crypto`, `2-edit`, `3-log`, `4-lsm`, `5-disk`).
   - Authenticated encryption (AEAD) with Merkle tree verification per block for sensitive state (`funit-vault` storage, transactional journals).
2. **`OverlayFS` (Per-Organelle Layered Storage)**:
   - Shared read-only base images (`lowerdir`) overlaid with private Copy-on-Write layers (`upperdir`/`workdir`).
3. **`VirtioFS` (MeshFS Shared Memory Bridge)**:
   - Direct, zero-copy host filesystem sharing over KVM shared memory for shared cluster volumes and large media assets.

---

## 4. Kerckhoffs-Compliant Anti-Ransomware Defense: "Fork-on-Alert"

Under **Kerckhoffs's Principle**, the system assumes an attacker has complete access to public MeshFS source code, knows canary generation mechanisms, and understands entropy heuristics.

### 4.1 Rejection of the Silent Sinkhole
A storage engine must **never** return fake success while discarding writes into `/dev/null`. Any heuristic false positive (such as an encrypted archive, video export, or database dump) would result in **silent, permanent data loss**.

### 4.2 The "Fork-on-Alert" Storage Mechanism
When suspicious activity is detected, MeshFS automatically branches storage at the Copy-on-Write layer:

```text
[ Client Write Stream ]
          │
          ▼
[ Multi-Signal Detection Engine (Ingestion Stream + VFS) ]
          │
          ├── Clean Traffic ──────────────────► Canonical Space Storage
          │
          └── Alert Triggered (Canary / Delta-Entropy / Overwrite Storm)
                    │
                    ▼
          1. Freeze Canonical Baseline: @space_{id}_snap_{epoch} (WORM, Immutable)
          2. Fork CoW Quarantine Branch: @space_{id}_quarantine_{session}
          3. Physically Persist Suspicious Writes: Strictly into Quarantine Branch
          4. Hard Ceiling Quota: Max 5 GiB sandbox ceiling (prevents disk explosion)
                    │
                    ├── If Confirmed Attack ──► Discard Quarantine Branch in O(1)
                    └── If False Positive   ──► Seamlessly Merge without Data Loss!
```

### 4.3 Multi-Signal Detection Matrix
Rather than relying on brittle stateless entropy ($H(X) > 7.95$)—which misidentifies legitimate compressed OOXML documents (`.docx`, `.xlsx`) and media files—MeshFS correlates four signals:
1. **Delta-Entropy**: Measures entropy divergence compared to the previous version of the specific file being updated.
2. **Format Invariant Verification**: Detects when structured files (PDF, ZIP, SQLite) abruptly lose valid magic bytes and structural headers.
3. **Mass In-Place Overwrites**: Flags burst overwrite operations targeting dozens of existing files in short windows.
4. **Dynamic Seeded Canaries**: Canary assets are dynamically seeded from `funit-vault` keys, indistinguishable from real business documents (`bilan_2025.xlsx`), turning any traversal modification into an instant tripwire.

---

## 5. Lifecycle, Contract Compilation & Socket Activation (`podmesh-membrane-init` + `shaper-fk-init`)

Inside the Framekernel membrane, `podmesh-membrane-init` compiles the declarative Space manifest (`--stage pid1`) and verifies post-exec `/proc/<pid>` confinement (`--stage attest`), while the minimal Rust PID 1 supervisor (`shaper-fk-init`) manages organelle orchestration:

1. **Authenticated Host Bridge Handshake**: Enforces 2-way mutual `HMAC-SHA256` (`SHAPER-VSOCK-V2`) over `virtio-vsock` in PID 1 while stripping both `AF_INET` and `AF_VSOCK` from confined organelles.
2. **Deterministic Socket Activation (`FD 3` / `LISTEN_FDS`)**: Pre-allocates each `/run/shaper/<unit>.sock` socket (`1 Organelle = 1 AF_UNIX Socket = 1 Contract`) with zero extra inherited file descriptors before organelle `exec`.
3. **Peer Credential Binding**: Enforces kernel `SO_PEERCRED` validation on every connection, verifying calling UID/GID identity without confused-deputy root forwarding.
4. **Zero-Internal IP Policy**: Rejects all `AF_INET`/`AF_INET6` and `AF_VSOCK` socket creations inside confined organelles (`EPERM`).
