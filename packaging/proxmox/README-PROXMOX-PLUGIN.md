# Proxmox VE Native Storage Plugin (`PVE::Storage::Custom::MeshFSPlugin`)

> **Sovereign, ultra-lightweight shared storage driver with 4 MiB BLAKE3 deduplication and Merkle Copy-on-Write snapshots for Proxmox VE 7.x, 8.x, and 9.x.**

---

## 1. Overview

In Proxmox VE clusters, shared distributed storage typically relies on Ceph/CephFS, which demands substantial RAM/CPU overhead and at least three dedicated OSD nodes. `podmesh-pve-plugin` connects Proxmox VE directly to the Pure-Rust **`podmesh-meshfs`** daemon (`< 16 MiB RAM`), enabling:

1. **Minimal Resource Footprint**: Interfaces with local `meshfs` POSIX/FUSE mounts and bounded HTTP REST probes (`127.0.0.1:7443`).
2. **1-to-N Node Elasticity**: Runs cleanly on a single standalone Proxmox VE node and scales to multi-node clusters.
3. **4 MiB BLAKE3 Deduplication**: VM disks (`raw`, `qcow2`), LXC rootfs volumes, templates, and VZDump archives share the canonical `/var/lib/meshfs/chunks` pool.
4. **Atomic Merkle Snapshots**: Synchronizes `qemu-img snapshot` operations with MeshFS Merkle roots.
5. **Sentinel Tarpit Isolation**: Automatically binds VM disk volumes to the `block-image` (`worm-snapshot-only`) class and bounds `pvestatd` health probes (`--connect-timeout 2 --max-time 5`) so hypervisor workers never stall.

---

## 2. Installation from the Signed Debian 13 / PVE 9 APT Repository

Register **`https://deb.xavdp.pro`** (OpenPGP key fingerprint `870B 1386 5A81 810E 1910 9668 A7DE 52F6 2814 551B`) and install `podmesh-pve-plugin`:

```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://deb.xavdp.pro/keys/xavdp-archive-keyring.gpg \
  | sudo tee /etc/apt/keyrings/xavdp.gpg > /dev/null
sudo chmod 0644 /etc/apt/keyrings/xavdp.gpg
printf '%s\n' 'deb [signed-by=/etc/apt/keyrings/xavdp.gpg] https://deb.xavdp.pro/podmesh trixie-stable main' \
  | sudo tee /etc/apt/sources.list.d/podmesh.list
sudo apt update
sudo apt install -y podmesh-meshfs podmesh-pve-plugin
```

Register a Proxmox VE storage pool:

```bash
pvesm add meshfs mesh-pool --path /mnt/pve/mesh-pool \
  --server 127.0.0.1 --port 7443 --meshfs-volume-class block-image
pvesm status
```

See the standalone canonical repository **[`xavdp-pro/podmesh-pve-plugin`](https://github.com/xavdp-pro/podmesh-pve-plugin)** for complete documentation.
