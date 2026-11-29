#!/usr/bin/env bash
# Instant customizable Windows 11 LTSC 2024 fr-FR clone helper for Proxmox VE (p1/p2/p3/p4).
# Uses the pure-Rust shaper-win11-seed binary on shared NFS0 to build a per-VM ISO 9660 + Joliet
# OEMDRV unattend CD-ROM (/Autounattend.xml + /shaper-run.ps1) and clones Template 9000 in < 2s.
set -euo pipefail

TEMPLATE_ID="${TEMPLATE_ID:-9000}"
SEED_BIN="/mnt/pve/NFS0/snippets/shaper-win11-seed"
ISO_DIR="/mnt/pve/NFS0/template/iso"

VMID=""
NAME=""
ADMIN_USER="shaper"
ADMIN_PASS=""
LOCALE="fr-FR"
BRIDGE="vmbr1"
TARGET_NODE="$(hostname -s)"
CORES=""
MEMORY=""
STORAGE=""
FULL_CLONE=0
START_VM=0
EXTRA_SEED_ARGS=()

usage() {
  cat >&2 <<USAGE
Usage: $0 --vmid <ID> --name <VM_NAME> --password <ADMIN_PASS> [options]

Options:
  --template <ID>       Source Golden Template VMID (default: 9000)
  --target <NODE>       Target Proxmox node: p1, p2, p3, p4 (default: current node)
  --user <USER>         Local administrator username (default: shaper)
  --locale <BCP47>      Windows UI/keyboard locale (default: fr-FR)
  --timezone <WIN_TZ>   Windows TimeZone (default: Romance Standard Time for fr-*)
  --bridge <BR>         Proxmox network bridge (default: vmbr1)
  --cores <N>           Override vCPU core count (template default: 4)
  --memory <MIB>        Override RAM in MiB (template default: 4096)
  --ip <CIDR>           Static IPv4/CIDR, e.g. 198.51.100.246/24 (omit for DHCP)
  --gw <IP>             Default gateway IPv4
  --dns <IP>            DNS server IPv4 (default: 1.1.1.1 when --ip set)
  --key <PRODUCT_KEY>   Optional KMS/MAK/Retail product key for production licensing
  --cmd <PS1_LINE>      Repeatable PowerShell command executed at first boot
  --script <FILE.ps1>   Repeatable PowerShell script embedded & executed at first boot
  --storage <STORE>     Target storage when using --full (e.g. data-thin or NFS0)
  --full                Create full clone instead of instant (<2s) linked clone on NFS0
  --start               Start the cloned VM immediately
USAGE
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help) usage ;;
    --template) TEMPLATE_ID="$2"; shift 2 ;;
    --target) TARGET_NODE="$2"; shift 2 ;;
    --vmid) VMID="$2"; shift 2 ;;
    --name) NAME="$2"; shift 2 ;;
    --user) ADMIN_USER="$2"; shift 2 ;;
    --password) ADMIN_PASS="$2"; shift 2 ;;
    --locale) LOCALE="$2"; shift 2 ;;
    --bridge) BRIDGE="$2"; shift 2 ;;
    --cores) CORES="$2"; shift 2 ;;
    --memory) MEMORY="$2"; shift 2 ;;
    --storage) STORAGE="$2"; shift 2 ;;
    --full) FULL_CLONE=1; shift ;;
    --start) START_VM=1; shift ;;
    --ip|--gw|--dns|--key|--timezone|--cmd|--script)
      EXTRA_SEED_ARGS+=("$1" "$2"); shift 2 ;;
    *) echo "Unknown option: $1" >&2; usage ;;
  esac
done

[[ -n "$VMID" && -n "$NAME" && -n "$ADMIN_PASS" ]] || usage

SRC_CONF="$(ls /etc/pve/nodes/*/qemu-server/"${TEMPLATE_ID}".conf 2>/dev/null | head -n 1 || true)"
if [[ -z "$SRC_CONF" ]]; then
  echo "Error: Golden Template VM ${TEMPLATE_ID} not found in /etc/pve/nodes/*/qemu-server/" >&2
  exit 1
fi
SRC_NODE="$(basename "$(dirname "$(dirname "$SRC_CONF")")")"

SEED_ISO_NAME="shaper-seed-vm-${VMID}.iso"
SEED_ISO_PATH="${ISO_DIR}/${SEED_ISO_NAME}"

"$SEED_BIN" \
  --mode clone \
  --out "$SEED_ISO_PATH" \
  --name "$NAME" \
  --user "$ADMIN_USER" \
  --password "$ADMIN_PASS" \
  --locale "$LOCALE" \
  "${EXTRA_SEED_ARGS[@]}"

CLONE_ARGS=(
  create "/nodes/${SRC_NODE}/qemu/${TEMPLATE_ID}/clone"
  --newid "$VMID"
  --name "$NAME"
  --target "$TARGET_NODE"
)
if [[ "$FULL_CLONE" -eq 1 ]]; then
  CLONE_ARGS+=(--full 1)
  [[ -n "$STORAGE" ]] && CLONE_ARGS+=(--storage "$STORAGE")
else
  CLONE_ARGS+=(--full 0)
fi

pvesh "${CLONE_ARGS[@]}"

SET_ARGS=(
  set "/nodes/${TARGET_NODE}/qemu/${VMID}/config"
  --net0 "virtio,bridge=${BRIDGE},firewall=0"
  --ide3 "NFS0:iso/${SEED_ISO_NAME},media=cdrom"
)
[[ -n "$CORES" ]] && SET_ARGS+=(--cores "$CORES")
[[ -n "$MEMORY" ]] && SET_ARGS+=(--memory "$MEMORY")

pvesh "${SET_ARGS[@]}"

if [[ "$START_VM" -eq 1 ]]; then
  pvesh create "/nodes/${TARGET_NODE}/qemu/${VMID}/status/start"
fi

echo "Cloned VM ${VMID} (${NAME}) on node ${TARGET_NODE} with custom seed NFS0:iso/${SEED_ISO_NAME}"
