# Modules & Ecosystem Composition — podmesh (v2.5.6)

In **v2.5.6** (**SHAPER Modular Ecosystem Suite**), `podmesh` serves as the sovereign container, micro-VM Space, and universe orchestrator at the center of a modular suite of 13 public repositories and companion `-lab` workshops.

Each module can be deployed and updated independently on Linux / Proxmox VE / Kubernetes / iSCSI hosts and macOS / Windows workstations, or composed into the complete PodMesh sovereign stack. **Installation and configuration across all modules are 100% AI-First and headless (CLI / Unix Sockets / JSON) — see [`AI_INSTALL_AND_CONFIG.md`](AI_INSTALL_AND_CONFIG.md).**

---

## 1. The 13 Canonical Public Repositories & Private Lab Companions

| Component | Public Product Repository | Private Lab Companion | Version | Role & Scope |
| :--- | :--- | :--- | :---: | :--- |
| **PodMesh Core** | [`xavdp-pro/podmesh`](https://github.com/xavdp-pro/podmesh) | [`xavdp-pro/podmesh-lab`](https://github.com/xavdp-pro/podmesh-lab) | `v2.5.6` | Sovereign Podman & Framekernel Space orchestrator, `podmesh-membrane-init` contract compiler/attestor, `podmesh-node` & `podmesh-manager` MariaDB units, Ed25519 epoch fencing, and `podmesh-ctl` CLI. |
| **MeshFS** | [`xavdp-pro/podmesh-meshfs`](https://github.com/xavdp-pro/podmesh-meshfs) | [`xavdp-pro/podmesh-meshfs-lab`](https://github.com/xavdp-pro/podmesh-meshfs-lab) | `v2.5.6` | 4 MiB BLAKE3 Content-Addressable Storage (CAS) distributed & P2P filesystem (`podmesh-meshfs` Pure Rust daemon across Linux FUSE/NBD, macOS FUSE-T, and Windows WinFsp). |
| **MeshSQL** | [`xavdp-pro/podmesh-meshsql`](https://github.com/xavdp-pro/podmesh-meshsql) | [`xavdp-pro/podmesh-meshsql-lab`](https://github.com/xavdp-pro/podmesh-meshsql-lab) | `v2.6.0` | Safe-Rust 1-to-N P2P distributed relational SQL engine (`meshsql`): OpenRaft 0.9.21, single-`fdatasync` binary segment log, multiplexed `MSF1` binary wire, SQLite 3.54.1 WAL STRICT, 64 KiB BLAKE3 CAS differential snapshots, generation self-healing, and `RANGE`/`HASH` Multi-Raft partitions. |
| **MeshSQL Node SDK** | [`xavdp-pro/podmesh-meshsql-node`](https://github.com/xavdp-pro/podmesh-meshsql-node) | [`xavdp-pro/podmesh-meshsql-node-lab`](https://github.com/xavdp-pro/podmesh-meshsql-node-lab) | `v2.6.0` | Official zero-dependency Node.js ESM SDK (`@podmesh/meshsql`) speaking multiplexed `MSF1` binary frames over `0600` Unix Domain Sockets & `TCP_NODELAY` sockets. |
| **MeshFS S3** | [`xavdp-pro/podmesh-meshfs-s3`](https://github.com/xavdp-pro/podmesh-meshfs-s3) | [`xavdp-pro/podmesh-meshfs-s3-lab`](https://github.com/xavdp-pro/podmesh-meshfs-s3-lab) | `v2.5.6` | Pure-Rust zero-duplication S3 Object Gateway (`meshfs-s3`) with thin-provisioned shared `AccountQuota` envelopes, `allowed_bucket` scoped SigV4 keys, and WORM Object Lock. |
| **PMBS** | [`xavdp-pro/podmesh-pmbs`](https://github.com/xavdp-pro/podmesh-pmbs) | [`xavdp-pro/podmesh-pmbs-lab`](https://github.com/xavdp-pro/podmesh-pmbs-lab) | `v2.5.6` | PodMesh Backup Server (`pmbs`) in Pure Rust: 4 MiB BLAKE3 CAS deduplication, immutable snapshots, cross-site sync, and `OP10` live KVM sandbox boot proofs. |
| **PVE Plugin** | [`xavdp-pro/podmesh-pve-plugin`](https://github.com/xavdp-pro/podmesh-pve-plugin) | [`xavdp-pro/podmesh-pve-plugin-lab`](https://github.com/xavdp-pro/podmesh-pve-plugin-lab) | `v2.5.6` | Native Proxmox VE storage plugin (`PVE::Storage::Custom::MeshFSPlugin`) for QEMU/KVM disks, LXC rootdirs, and VZDump backups. |
| **Kubernetes CSI** | [`xavdp-pro/podmesh-csi`](https://github.com/xavdp-pro/podmesh-csi) | [`xavdp-pro/podmesh-csi-lab`](https://github.com/xavdp-pro/podmesh-csi-lab) | `v2.5.6` | Pure-Rust Container Storage Interface v1.9 driver (`podmesh-csi`) for Kubernetes, k3s, RKE2, OpenShift, and Nomad (`Filesystem` & raw `Block` PVCs). |
| **iSCSI Target** | [`xavdp-pro/podmesh-iscsi`](https://github.com/xavdp-pro/podmesh-iscsi) | [`xavdp-pro/podmesh-iscsi-lab`](https://github.com/xavdp-pro/podmesh-iscsi-lab) | `v2.5.6` | Pure-Rust RFC 3720 / SBC-3 iSCSI Target gateway (`podmesh-iscsi`) for VMware ESXi VMFS, Windows Hyper-V CSV, and XCP-ng (`WRITE SAME` / `UNMAP`, CHAP, ALUA). |
| **macOS Mount** | [`xavdp-pro/podmesh-macos-mount`](https://github.com/xavdp-pro/podmesh-macos-mount) | [`xavdp-pro/podmesh-macos-mount-lab`](https://github.com/xavdp-pro/podmesh-macos-mount-lab) | `v2.5.6` | Zero-kext macOS Finder mount & native P2P MeshFS node utility powered by FUSE-T (100% SIP compliant) and macOS Keychain. |
| **Windows Mount** | [`xavdp-pro/podmesh-windows-mount`](https://github.com/xavdp-pro/podmesh-windows-mount) | [`xavdp-pro/podmesh-windows-mount-lab`](https://github.com/xavdp-pro/podmesh-windows-mount-lab) | `v2.5.6` | Native Windows 11 / Server `Z:\` drive mount & native P2P MeshFS node utility powered by WinFsp 2.0 and Windows DPAPI secret storage. |
| **Docs & Showcase** | [`xavdp-pro/podmesh-docs`](https://github.com/xavdp-pro/podmesh-docs) | [`xavdp-pro/podmesh-docs-lab`](https://github.com/xavdp-pro/podmesh-docs-lab) | `v2.5.6` | Official multi-language documentation portal, Ideal Scene 34/34 qualification explorer, and interactive architecture showcase. |
| **Installer & APT** | [`xavdp-pro/podmesh-installer`](https://github.com/xavdp-pro/podmesh-installer) | [`xavdp-pro/podmesh-installer-lab`](https://github.com/xavdp-pro/podmesh-installer-lab) | `v2.5.6` | Pure Rust bare-metal Btrfs appliance installer (`podmesh-installerd`), 3-subvolume transactional generation switcher, unified `.deb` package builders, and APT repository generators (`trixie-dev` / `trixie-stable`). |

---

## 2. How the Modules Compose with `podmesh`

```text
                        ┌───────────────────────────────────────┐
                        │            podmesh-cockpit            │
                        │    (2D/3D Fractal Cockpit & Web UI)   │
                        └───────────────────┬───────────────────┘
                                            │ Pure AJAX / JSON API
                                            ▼
┌───────────────────────┐       ┌───────────────────────┐       ┌───────────────────────┐
│    podmesh-meshfs     │◄─────►│        podmesh        │◄─────►│     podmesh-pmbs      │
│  (:7443 / meshfs.sock)│       │  (Core Node/Manager   │       │  (:8007 / pmbs.sock)  │
│ 4 MiB BLAKE3 CAS & P2P│       │   & podmesh-ctl CLI)  │       │ 4 MiB BLAKE3 & Op 10  │
└───────────▲───────────┘       └───────────▲───────────┘       └───────────────────────┘
            │                               │
            │ Storage Hooks                 │ Packaging & APT Delivery
┌───────────┴───────────┐       ┌───────────┴───────────┐       ┌───────────────────────┐
│  podmesh-pve-plugin   │       │   podmesh-installer   │       │     podmesh-docs      │
│   (MeshFSPlugin.pm)   │       │ (.deb & APT Channels) │       │ (34/34 Iron Showcase) │
└───────────────────────┘       └───────────────────────┘       └───────────────────────┘
```

### Interface Contracts Across Modules
1. **Control & Orchestration (`podmesh` ↔ `podmesh-meshfs` / `podmesh-pmbs`)**:
   - `podmesh` and `podmesh-ctl` orchestrate universe lifecycles, HA epoch rotations, and cross-node migrations while delegating volume snapshots and CAS chunk transfers to `podmesh-meshfs` (`/var/lib/meshfs/meshfs.sock` or `127.0.0.1:7443`) and `podmesh-pmbs` (`/var/lib/pmbs/pmbs.sock` or `127.0.0.1:8007`).
   - Because both `podmesh-meshfs` and `podmesh-pmbs` share the **4 MiB BLAKE3 CAS chunk invariance law**, snapshots taken in MeshFS transfer to PMBS without re-chunking or re-hashing.
2. **Hypervisor Integration (`podmesh-pve-plugin` ↔ `podmesh-meshfs`)**:
   - `podmesh-pve-plugin` installs `/usr/share/perl5/PVE/Storage/Custom/MeshFSPlugin.pm` on Proxmox VE nodes and communicates with the local `podmesh-meshfs` daemon to provision, snapshot, clone, and migrate VM/LXC volumes.
3. **Human–AI Surfaces (`podmesh-cockpit` & `podmesh-docs` ↔ `podmesh`)**:
   - `podmesh-cockpit` provides the live operational UI obeying the four permanent Web Surface rules (Pure AJAX `fetch`, custom modals, styled pickers, searchable lists).
   - `podmesh-docs` publishes the architecture specifications, glossary bindings, and 34/34 physical iron qualification proofs.
4. **Distribution & Packaging (`podmesh-installer` ↔ All Modules)**:
   - `podmesh-installer` compiles and packages the standalone `.deb` artifacts (`podmesh`, `podmesh-cli`, `podmesh-meshfs`, `podmesh-backup-server`, `podmesh-pve-plugin`) and indexes them into the `trixie-dev` and `trixie-stable` APT repositories.

---

## 3. Optional Git Submodule Composition

Operators or CI pipelines wishing to assemble the decoupled repositories side-by-side under a unified workspace tree can attach the standalone modules as Git submodules:

```ini
[submodule "modules/podmesh-meshfs"]
	path = modules/podmesh-meshfs
	url = https://github.com/xavdp-pro/podmesh-meshfs.git
[submodule "modules/podmesh-pmbs"]
	path = modules/podmesh-pmbs
	url = https://github.com/xavdp-pro/podmesh-pmbs.git
[submodule "modules/podmesh-pve-plugin"]
	path = modules/podmesh-pve-plugin
	url = https://github.com/xavdp-pro/podmesh-pve-plugin.git
[submodule "modules/podmesh-cockpit"]
	path = modules/podmesh-cockpit
	url = https://github.com/xavdp-pro/podmesh-cockpit.git
[submodule "modules/podmesh-docs"]
	path = modules/podmesh-docs
	url = https://github.com/xavdp-pro/podmesh-docs.git
[submodule "modules/podmesh-installer"]
	path = modules/podmesh-installer
	url = https://github.com/xavdp-pro/podmesh-installer.git
```

Meanwhile, `xavdp-pro/podmesh` continues to maintain its internal Cargo workspace members (`crates/meshfs`, `crates/pmbs`, `crates/podmesh-cli`) at `v2.5.6` so that `cargo check --workspace` and `cargo test --workspace` remain 100% self-contained.
