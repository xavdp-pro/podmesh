# PodMesh (v2.5.6) — Sovereign Infrastructure, Distributed Storage & Backup Suite

[**AI-First Install & Config**](AI_INSTALL_AND_CONFIG.md) · [Human–AI tandem, composition and state ownership](docs/ECOSYSTEM-AND-COMPONENT-OWNERSHIP.md) · [Intent](INTENT.md) · [Law](LAW.md) · [Lineage](LINEAGE.md) · [Modules](MODULES.md) · [Agents](AGENTS.md)

> **v2.5.6 Universal Multi-Storage Architecture · MeshSQL v2.6.0 1-to-N P2P SQL · Multi-Platform (Proxmox VE + Kubernetes CSI + VMware/Hyper-V/XCP-ng iSCSI + TrueNAS + Synology + macOS + Windows + Podman) · 100% AI-First Headless · Pure Rust · Atomic Chunk Staging · 4 MiB BLAKE3 CAS · Thin-Provisioned Shared S3 Quotas · Dual-Hub WireGuard Without SPOF**  
> Sovereign Podman orchestrator for human–agent tandems, delivering production-grade multi-platform storage, distributed relational SQL, and orchestration across Debian 13 (Trixie), Proxmox VE 9, Kubernetes/k3s, VMware ESXi/Hyper-V/XCP-ng, macOS, and Windows 11/Server. Composes seamlessly with the standalone `podmesh-*` satellite suite: distributed 4 MiB BLAKE3 CAS & NBD/Sentinel engine (**`podmesh-meshfs`**), 1-to-N P2P distributed SQL engine (**`podmesh-meshsql` v2.6.0**) & zero-dependency Node.js ESM SDK (**`podmesh-meshsql-node` v2.6.0**), zero-duplication S3 gateway with thin-provisioned shared `AccountQuota` envelopes (**`podmesh-meshfs-s3`**), zero-transit deduplicated backup server (**`podmesh-pmbs`**), native Proxmox VE plugin (**`podmesh-pve-plugin`**), Kubernetes CSI v1.9 driver (**`podmesh-csi`**), RFC 3720 / SBC-3 iSCSI target (**`podmesh-iscsi`**), native P2P workstation mounts (**`podmesh-macos-mount`**, **`podmesh-windows-mount`**), and bare-metal installer (**`podmesh-installer`**). All installation and configuration are 100% AI-First via CLI, Unix Domain Sockets, and JSON/MSF1 contracts (see **[`AI_INSTALL_AND_CONFIG.md`](AI_INSTALL_AND_CONFIG.md)**).

---

## Signed Debian 13 (Trixie) APT Repository (`deb.xavdp.pro`)

All server packages are signed with our OpenPGP archive key (`870B 1386 5A81 810E 1910 9668 A7DE 52F6 2814 551B`) and distributed on **`https://deb.xavdp.pro`**:

```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://deb.xavdp.pro/keys/xavdp-archive-keyring.gpg \
  | sudo tee /etc/apt/keyrings/xavdp.gpg > /dev/null
sudo chmod 0644 /etc/apt/keyrings/xavdp.gpg
printf '%s\n' 'deb [signed-by=/etc/apt/keyrings/xavdp.gpg] https://deb.xavdp.pro/podmesh trixie-stable main' \
  | sudo tee /etc/apt/sources.list.d/podmesh.list
sudo apt update
sudo apt install -y podmesh podmesh-cli podmesh-meshfs podmesh-meshfs-s3 podmesh-meshsql podmesh-meshsql-node podmesh-backup-server podmesh-pve-plugin podmesh-csi podmesh-iscsi podmesh-installer
```

Verify repository signature and connectivity at any time with:

```bash
sudo apt install -y xavdp-repository-check && xavdp-repository-check
```

---

## SHAPER Modular Ecosystem (v2.5.6)

`podmesh` acts as the sovereign orchestrator at the center of modular public repositories and private `-lab` companion workshops (see [`MODULES.md`](MODULES.md) and [`LINEAGE.md`](LINEAGE.md)):

| Module | Public Product Repository | Private Lab Companion | Version | Description |
| :--- | :--- | :--- | :---: | :--- |
| **PodMesh Core** | [`xavdp-pro/podmesh`](https://github.com/xavdp-pro/podmesh) | [`xavdp-pro/podmesh-lab`](https://github.com/xavdp-pro/podmesh-lab) | `v2.5.6` | Sovereign Podman orchestrator, MariaDB functional units (`podmesh-node`, `podmesh-manager`), Ed25519 epoch fencing, ThinBox HTTPS Netboot, and `podmesh-ctl` CLI. |
| **MeshFS** | [`xavdp-pro/podmesh-meshfs`](https://github.com/xavdp-pro/podmesh-meshfs) | [`xavdp-pro/podmesh-meshfs-lab`](https://github.com/xavdp-pro/podmesh-meshfs-lab) | `v2.5.6` | 4 MiB BLAKE3 CAS engine: OpenRaft quorum, MeshFS-NBD 64K block server, Sentinel Fork-on-Alert WORM defense, 15-day offline Merkle catch-up, default ACL-free `MeshIAM`, FUSE mount, and Podman VolumeDriver. |
| **MeshSQL** | [`xavdp-pro/podmesh-meshsql`](https://github.com/xavdp-pro/podmesh-meshsql) | [`xavdp-pro/podmesh-meshsql-lab`](https://github.com/xavdp-pro/podmesh-meshsql-lab) | `v2.6.0` | Safe-Rust 1-to-N P2P distributed SQL engine (`meshsql`): OpenRaft 0.9.21, single-`fdatasync` binary segment log, multiplexed `MSF1` wire protocol, bundled SQLite 3.54.1 WAL STRICT, 64 KiB BLAKE3 CAS snapshot hydration, generation quarantine self-healing, and `RANGE`/`HASH` Multi-Raft partitions. |
| **MeshSQL Node SDK** | [`xavdp-pro/podmesh-meshsql-node`](https://github.com/xavdp-pro/podmesh-meshsql-node) | [`xavdp-pro/podmesh-meshsql-node-lab`](https://github.com/xavdp-pro/podmesh-meshsql-node-lab) | `v2.6.0` | Official zero-dependency Node.js ESM SDK (`@podmesh/meshsql`) speaking native multiplexed `MSF1` binary frames over `0600` Unix Domain Sockets and `TCP_NODELAY` sockets with HTTP failover and TypeScript definitions. |
| **MeshFS S3** | [`xavdp-pro/podmesh-meshfs-s3`](https://github.com/xavdp-pro/podmesh-meshfs-s3) | [`xavdp-pro/podmesh-meshfs-s3-lab`](https://github.com/xavdp-pro/podmesh-meshfs-s3-lab) | `v2.5.6` | Pure-Rust zero-duplication S3 Object Gateway (`meshfs-s3`) with thin-provisioned shared `AccountQuota` envelopes, `allowed_bucket` scoped SigV4 keys, bounded 4 MiB streaming (`HTTP 507` cap), and WORM Object Lock. |
| **PMBS** | [`xavdp-pro/podmesh-pmbs`](https://github.com/xavdp-pro/podmesh-pmbs) | [`xavdp-pro/podmesh-pmbs-lab`](https://github.com/xavdp-pro/podmesh-pmbs-lab) | `v2.5.6` | PodMesh Backup Server (`pmbs`) in Pure Rust: Zero-Transit 4 MiB BLAKE3 deduplication, immutable snapshots, and Op 10 recovery proofs. |
| **PVE Plugin** | [`xavdp-pro/podmesh-pve-plugin`](https://github.com/xavdp-pro/podmesh-pve-plugin) | [`xavdp-pro/podmesh-pve-plugin-lab`](https://github.com/xavdp-pro/podmesh-pve-plugin-lab) | `v2.5.6` | Native Proxmox VE Perl storage plugin (`PVE::Storage::Custom::MeshFSPlugin`) for QEMU/KVM, LXC, and VZDump. |
| **Kubernetes CSI** | [`xavdp-pro/podmesh-csi`](https://github.com/xavdp-pro/podmesh-csi) | [`xavdp-pro/podmesh-csi-lab`](https://github.com/xavdp-pro/podmesh-csi-lab) | `v2.5.6` | Pure-Rust Container Storage Interface v1.9 driver (`podmesh-csi`) for Kubernetes, k3s, RKE2, OpenShift, and Nomad (`Filesystem` & raw `Block` PVCs). |
| **iSCSI Target** | [`xavdp-pro/podmesh-iscsi`](https://github.com/xavdp-pro/podmesh-iscsi) | [`xavdp-pro/podmesh-iscsi-lab`](https://github.com/xavdp-pro/podmesh-iscsi-lab) | `v2.5.6` | Pure-Rust RFC 3720 / SBC-3 iSCSI Target gateway (`podmesh-iscsi`) for VMware ESXi VMFS, Windows Hyper-V CSV, and XCP-ng (`WRITE SAME` / `UNMAP`, CHAP, ALUA). |
| **macOS Mount** | [`xavdp-pro/podmesh-macos-mount`](https://github.com/xavdp-pro/podmesh-macos-mount) | [`xavdp-pro/podmesh-macos-mount-lab`](https://github.com/xavdp-pro/podmesh-macos-mount-lab) | `v2.5.6` | Zero-kext macOS Finder mount & native P2P MeshFS node utility powered by FUSE-T (100% SIP compliant) and macOS Keychain. |
| **Windows Mount** | [`xavdp-pro/podmesh-windows-mount`](https://github.com/xavdp-pro/podmesh-windows-mount) | [`xavdp-pro/podmesh-windows-mount-lab`](https://github.com/xavdp-pro/podmesh-windows-mount-lab) | `v2.5.6` | Native Windows 11 / Server `Z:\` drive mount & native P2P MeshFS node utility powered by WinFsp 2.0 and Windows DPAPI secret storage. |
| **Docs & Showcase** | [`xavdp-pro/podmesh-docs`](https://github.com/xavdp-pro/podmesh-docs) | [`xavdp-pro/podmesh-docs-lab`](https://github.com/xavdp-pro/podmesh-docs-lab) | `v2.5.6` | Multi-language documentation portal (`podmesh.xavdp.pro`, `meshfs.xavdp.pro`) and architectural showcase. |
| **Installer & APT** | [`xavdp-pro/podmesh-installer`](https://github.com/xavdp-pro/podmesh-installer) | [`xavdp-pro/podmesh-installer-lab`](https://github.com/xavdp-pro/podmesh-installer-lab) | `v2.5.6` | Safe-Rust bare-metal Debian 13 appliance installer daemon (`podmesh-installerd`), 8-subvolume Btrfs provisioning, and Flutter Linux wizard. |

---

## Global Architecture

PodMesh unifies container orchestration, content-addressable distributed storage, and zero-transit continuous backup in a cohesive Pure-Rust workspace with zero external runtime bloat:

```text
                               ┌─────────────────────────────────┐
                               │  Optional Web Showcases / UI    │
                               │   (podmesh-docs / cockpit)      │
                               └────────────────┬────────────────┘
                                                │ REST / Unix Sockets
        ┌───────────────────────────────────────┼───────────────────────────────────────┐
        │                                       │                                       │
        ▼                                       ▼                                       ▼
┌───────────────────────┐       ┌───────────────────────────────┐       ┌───────────────────────┐
│     MeshFS Daemon     │       │       PodMesh Node Engine     │       │      PMBS Daemon      │
│   (podmesh-meshfs)    │       │       (src/ - Core Engine)    │       │    (podmesh-pmbs)     │
├───────────────────────┤       ├───────────────────────────────┤       ├───────────────────────┤
│ • 4 MiB BLAKE3 CAS    │       │ • Rootless/Rootful Podman     │       │ • 4 MiB BLAKE3 Dedup  │
│ • Merkle DAG & NBD    │       │ • Isolated MariaDB Stores     │       │ • Zero-Transit Local  │
│ • ioctl FICLONE CoW   │       │ • Reconcile & State Machine   │       │ • Cross-Site Sync     │
│ • Sentinel WORM Guard │       │ • Ed25519 Takeover Proofs     │       │ • Op 10 Boot Proof    │
│ • Port 7443 + IPC Sock│       │ • Port 8080 + IPC Socket      │       │ • Port 8007 + IPC Sock│
└───────────────────────┘       └───────────────────────────────┘       └───────────────────────┘
                                                ▲
                                                │ Local / Remote Control
                               ┌────────────────┴────────────────┐
                               │       podmesh-ctl (Rust CLI)    │
                               │       (crates/podmesh-cli)      │
                               └─────────────────────────────────┘
```

---

## Quick Start: Development vs. Production Build

### 1. Local Isolated Development Mode (`make dev`)

Launches all local daemons inside isolated workspace directories without requiring `root` privileges or touching `/var/lib`:

```bash
make dev
# Non-interactive startup & shutdown health check:
make dev-check
```

### 2. Release & Debian `.deb` Packaging (`make prod`)

Compiles the entire Rust workspace with release optimizations (`opt-level=3`, LTO, `strip=true`, `panic="abort"`) and builds standalone `.deb` packages under `dist/`:

```bash
make prod
```

| Debian Package | Role & Contents |
| :--- | :--- |
| `podmesh_2.5.6_amd64.deb` | Core PodMesh Node daemon (`podmesh`, `podmeshd`) and systemd units |
| `podmesh-cli_2.5.6_amd64.deb` | Unified `podmesh-ctl` deterministic JSON CLI (HA, failover, replication) |
| `podmesh-meshfs_2.5.6_amd64.deb` | Pure-Rust 4 MiB BLAKE3 CAS engine (`meshfs`, NBD, Sentinel, Podman VolumeDriver) |
| `podmesh-meshsql_2.6.0_amd64.deb` | Pure-Rust 1-to-N P2P Distributed SQL Engine (`meshsql`, OpenRaft + SQLite WAL + `MSF1` binary wire) |
| `podmesh-meshsql-node_2.6.0_all.deb` | Zero-dependency Node.js ESM SDK (`@podmesh/meshsql` in `/usr/share/meshsql/node/`) |
| `podmesh-meshfs-s3_2.5.6_amd64.deb` | Zero-duplication S3 Object Gateway with Thin & Shared `AccountQuota` (`meshfs-s3`) |
| `podmesh-backup-server_2.5.6_amd64.deb` | Pure-Rust PMBS Zero-Transit backup server (`pmbs`) |
| `podmesh-pve-plugin_2.5.6_all.deb` | Native Proxmox VE storage driver (`MeshFSPlugin.pm`) |
| `podmesh-csi_2.5.6_amd64.deb` | Pure-Rust Kubernetes CSI v1.9 storage driver (`podmesh-csi`) |
| `podmesh-iscsi_2.5.6_amd64.deb` | Pure-Rust RFC 3720 / SBC-3 iSCSI Target gateway (`podmesh-iscsi`) |
| `podmesh-installer_2.5.6_all.deb` | Bare-metal Debian 13 appliance installer daemon (`podmesh-installerd`) |

---

## Unified `podmesh-ctl` CLI

```bash
# Declare a High-Availability policy for a universe
podmesh-ctl ha declare my-universe --authority authority-quorum-1 --lease 30

# Rotate fencing epoch and issue an Ed25519 takeover proof
podmesh-ctl ha rotate my-universe --host site-a

# Configure cross-node replication
podmesh-ctl replicate configure my-universe --active site-a --standbys site-b --interval 300

# Live-migrate a universe across hosts
podmesh-ctl move my-universe site-a site-b

# Inspect cluster manager status
podmesh-ctl admin status
```

---

## Security & Cryptographic Integrity

- **Cryptography**: Takeover proofs and fencing epochs signed with **Ed25519**; 4 MiB CAS chunk addressing and peer bit-rot healing verified with **BLAKE3**.
- **End-to-End Bit-Rot Protection**: Every chunk read verifies its 256-bit BLAKE3 digest before returning data to user space.
- **Sovereignty**: Zero external telemetry and zero proprietary cloud lock-in.

---

## License & Dedication

Licensed under the GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`). Created by Xavier de Poorter and the PodMesh engineering team.  
[Personal dedication by Xavier de Poorter](DEDICATION.md).

## Work with Xavier de Poorter

I design and build infrastructure, custom applications and SaaS products. If you’re starting a project or need help with an existing system, email me directly at [xavier@xavdp.pro](mailto:xavier@xavdp.pro). A few lines about what you want to build or improve are enough. [Explore my work](https://xavdp.pro/).

---

## Support

If you find this project useful and would like to support its development, you can buy me a coffee:

[![Buy Me A Coffee](https://img.shields.io/badge/Buy%20Me%20A%20Coffee-support-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black)](https://buymeacoffee.com/xavdp)
