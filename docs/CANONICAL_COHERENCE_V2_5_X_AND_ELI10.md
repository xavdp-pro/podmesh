# CANONICAL COHERENCE & ELI10 OVERVIEW (`PodMesh v2.5.x` × `Shaper OS`)

> **Generation**: `v2.5.x` (Next-Generation Sovereign Platform)  
> **Status**: Living Canonical Architecture & Evolutionary Bridge  
> **Custody Area**: `DIFFUSION/PUBLIC` (`podmesh/docs`)  
> **Supersedes**: `v2.4.1` (Canonical baseline of October 2026)  
> **Key Advances**: Safe Rust Framekernel Membrane (`shape: framekernel`), Kerckhoffs-Compliant "Fork-on-Alert" Storage Immunity, Laws 26–28 Integration, and MPL-2.0 Core Licensing.

---

## 1. Explaining `PodMesh v2.5.x` to a 10-Year-Old: "The Armored Spaceship with an Immune System"

Remember the **magic spaceship that carries your LEGO house** from `v2.4.1`?
In `v2.5.x`, your spaceship just got **two new superpowers**:

1. **A Titanium Hull Made of Rust (`Framekernel Membrane`)**:
   Instead of sharing the old computer engine with everyone else, your LEGO house now sits inside a brand-new engine built entirely in **Safe Rust**. It is like having an armored hull where every single bolt is mathematically guaranteed never to rust, leak, or break.
2. **A Smart Trap for Thieves (`Fork-on-Alert` Anti-Cryptolocker)**:
   If a naughty thief or virus (a ransomware) sneaks into a Windows or Mac computer and tries to lock all your drawings in digital chains:
   - The spaceship instantly detects the attack!
   - But instead of destroying your files, **it instantly locks your real drawings in a safe deposit box (`WORM Snapshot`)**, and redirects the thief into an **illusory mirrored room (`Quarantine Branch`)**.
   - The thief happily locks the fake room, thinking they won.
   - When the alarm sounds, you press one button: the mirrored room vanishes into thin air, and **your real drawings were never touched for a single millisecond**!

---

## 2. The 6 Architectural Invariants of `v2.5.x`

| Invariant | Standard | Implementation in `v2.5.x` |
| :--- | :--- | :--- |
| **INV-1: Pure Membrane** | **Law 26** | The parent container/VM is **100% Pure** (`< 150 MiB`). Zero business runtimes, zero databases, zero Node.js on the host. Every service runs inside a strictly isolated organelle (`shaper-funit-*`). |
| **INV-2: Single Seam Contract** | **Law 27** | `1 Organelle = 1 Socket = 1 Contract`. All interactions occur over `/run/shaper/<unit>.sock` with `SO_PEERCRED` validation. Zero internal IP (`AF_INET` denied). |
| **INV-3: Storage Tripartition** | **Law 28** | `Tier 0: CODE` (< 20 MiB in Git), `Tier 1: SOURCE ASSETS` (BLAKE3 CAS on `@space_{id}_ged_cas` or `meshfs-s3` with $\mathcal{O}(1)$ Zero-Transit backup), `Tier 2: DERIVED CACHE` (`nosav/cache/`, never backed up, regenerable). |
| **INV-4: Framekernel Execution** | **Profile v2** | `shape: framekernel` runs under Proxmox KVM with an Asterinas-based core (54k LoC `ostd` TCB + 207k LoC 100% Safe Rust `kernel/` using `mlsdisk`, `overlayfs`, and `virtiofs`). |
| **INV-5: Anti-Ransomware Immunity** | **Council Huge** | **"Fork-on-Alert"**: Under Kerckhoffs's principle, suspicious mass writes (delta-entropy, canary breach, mass overwrite) are diverted to a disposable, capped CoW quarantine subvolume. Zero data loss on false positives; zero corruption of canonical data. |
| **INV-6: Cryptographic Convention** | **Canonical** | **Disk Storage** = `BLAKE3` (`b3sum`). **Memory & In-Flight Protocols** = `SHA-256`. Encryption at rest managed sovereignly by `funit-vault` / `MlsDisk` AEAD. |

---

## 3. Comparison Matrix: Evolution from `v2.4.1` to `v2.5.x`

```text
┌─────────────────────────────────┬───────────────────────────────┬───────────────────────────────┐
│ Capability                      │ PodMesh v2.4.1                │ PodMesh v2.5.x                │
├─────────────────────────────────┼───────────────────────────────┼───────────────────────────────┤
│ Execution Shapes                │ lxc, nested (Podman-in-LXC)   │ lxc, nested, framekernel (VM) │
│ Kernel Memory Safety            │ Shared monolithic Linux       │ 100% Safe Rust Framekernel    │
│ Container Overhead              │ ~20-50 MiB RAM per container  │ < 5 ms boot, ~15 MiB base VM  │
│ Inter-Organelle IPC             │ POSIX UDS double-copy         │ Zero-copy ring buffers / UDS  │
│ Anti-Ransomware Strategy        │ Passive snapshot recovery     │ Active "Fork-on-Alert" CoW    │
│ Media & Video Storage           │ Manual nosav/ workaround      │ Canonical Law 28 Tripartition │
│ Base Membrane Cleanliness       │ Occasional host daemon creep  │ Enforced Law 26 Pure Membrane │
│ Core License Profile            │ Mixed Apache / Proprietary    │ MPL-2.0 Core Copyleft         │
└─────────────────────────────────┴───────────────────────────────┴───────────────────────────────┘
```

---

## 4. Technical Integration Seam (`PodMesh` $\Longleftrightarrow$ `Shaper OS`)

The two sibling tiers retain clean operational jurisdiction:
- **`PODMESH` (Top-Down)**: Hypervisors (`Proxmox VE 9`), `MeshFS v2.5.x` (BLAKE3 CAS with OpenRaft), `PMBS v2.5.x` (Zero-Transit snapshot engine), WireGuard mesh routing, and atomic `< 2 s` space migration.
- **`SHAPER OS / FUNITS` (Bottom-Up)**: Stem Cell organelles (`vault`, `logger`, `queue`, `maestro`, `cognition-bridge`), domain engines (`*-engine` in Pure Rust), and reactive Web UIs (`*-web` using `univ-webapp-core` React 19 + Tailwind 4).
