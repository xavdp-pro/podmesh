import { useEffect, useState } from 'react'
import {
  Archive,
  ArrowRightLeft,
  CheckCircle2,
  Clock,
  Download,
  FileText,
  GitBranch,
  HardDrive,
  Plus,
  RefreshCw,
  Server,
  Shield,
  Zap,
} from 'lucide-react'
import { api } from '../api/client'
import { showToast } from '../components/ui/ToastHost'

export default function PmbsPage() {
  const [data, setData] = useState(null)
  const [loading, setLoading] = useState(true)
  const [timeTravelModalBackup, setTimeTravelModalBackup] = useState(null)
  const [branchName, setBranchName] = useState('')
  const [restoreFileModalBackup, setRestoreFileModalBackup] = useState(null)
  const [restoreFilePath, setRestoreFilePath] = useState('/etc/shaper/status.json')
  const [restoreResult, setRestoreResult] = useState(null)
  const [addServerModalOpen, setAddServerModalOpen] = useState(false)
  const [newServer, setNewServer] = useState({
    id: 'pmbs-external-01',
    name: 'Dedicated Bare-Metal PMBS Backup',
    ip: '198.51.100.252',
    site: 'external',
    hasPodmeshRuntime: false,
    totalGb: 500,
  })

  async function loadData() {
    try {
      const res = await api.podmesh.backups()
      setData(res)
    } catch (err) {
      showToast({ title: 'PMBS Error', description: err.message, variant: 'danger' })
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    loadData()
  }, [])

  async function handleTimeTravelFork(e) {
    e.preventDefault()
    if (!timeTravelModalBackup) return
    try {
      const res = await api.podmesh.timeTravelFork(timeTravelModalBackup.id, branchName)
      showToast({
        title: 'CoW Branch Created',
        description: `Cloned universe ${res.forkedUniverse?.id} in 310ms!`,
        variant: 'success',
      })
      setTimeTravelModalBackup(null)
      setBranchName('')
      loadData()
    } catch (err) {
      showToast({ title: 'Time-Travel Failed', description: err.message, variant: 'danger' })
    }
  }

  async function handleRestoreFile(e) {
    e.preventDefault()
    if (!restoreFileModalBackup) return
    try {
      const res = await api.podmesh.restoreFile(restoreFileModalBackup.id, restoreFilePath)
      setRestoreResult(res)
      showToast({ title: 'File Restored', description: `${res.filePath} extracted (${res.restoredBytes} bytes)`, variant: 'success' })
    } catch (err) {
      showToast({ title: 'Extraction Failed', description: err.message, variant: 'danger' })
    }
  }

  async function handleAddServer(e) {
    e.preventDefault()
    try {
      await api.podmesh.addPmbsServer(newServer)
      showToast({ title: 'PMBS Server Added', description: `Server ${newServer.name} configured (${newServer.hasPodmeshRuntime ? 'with' : 'WITHOUT'} PodMesh)`, variant: 'success' })
      setAddServerModalOpen(false)
      loadData()
    } catch (err) {
      showToast({ title: 'Add Server Failed', description: err.message, variant: 'danger' })
    }
  }

  if (loading && !data) {
    return (
      <div className="flex h-64 items-center justify-center">
        <RefreshCw className="animate-spin text-accent" size={32} />
      </div>
    )
  }

  const servers = data?.pmbsServers || []
  const backups = data?.backups || []

  return (
    <div className="space-y-6">
      {/* Top Banner */}
      <div className="flex flex-col justify-between gap-4 rounded-2xl border border-line bg-surface p-5 shadow-sm sm:flex-row sm:items-center">
        <div>
          <h1 className="text-xl font-black text-fg flex items-center gap-2">
            <Shield className="text-accent" size={24} /> PodMesh Backup Server (PMBS)
          </h1>
          <p className="mt-1 text-xs text-fg-muted">
            Sovereign Backup Server architecture: deduplicated CAS datastores, continuous cross-site sync, and Op 10 Sandbox Boot-Restore verification.
          </p>
        </div>

        <button
          type="button"
          onClick={() => setAddServerModalOpen(true)}
          className="flex items-center gap-1.5 rounded-lg bg-accent px-3 py-1.5 text-xs font-bold text-accent-fg shadow-sm hover:opacity-90"
        >
          <Plus size={15} /> Add PMBS Server
        </button>
      </div>

      {/* PMBS Dedicated Servers Grid */}
      <section className="space-y-3">
        <h2 className="text-base font-bold text-fg flex items-center gap-2">
          <Server size={18} className="text-accent" /> Active PMBS Servers & Deduplicated Datastores ({servers.length})
        </h2>
        <div className="grid gap-4 md:grid-cols-2">
          {servers.map((srv) => (
            <div key={srv.id} className="rounded-xl border border-line bg-surface p-4 shadow-sm">
              <div className="flex items-start justify-between">
                <div>
                  <h3 className="text-sm font-bold text-fg">{srv.name}</h3>
                  <p className="font-mono text-xs text-accent">{srv.datastore} • {srv.site}</p>
                </div>
                <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/10 px-2 py-0.5 text-xs font-bold text-emerald-500">
                  <CheckCircle2 size={13} /> {srv.status}
                </span>
              </div>

              <div className="mt-3 grid grid-cols-3 gap-2 border-y border-line/60 py-2.5 text-center text-xs">
                <div>
                  <p className="text-[10px] uppercase font-bold text-fg-faint">Deduplication</p>
                  <p className="mt-1 font-mono font-bold text-emerald-400">{srv.dedupFactor}x</p>
                </div>
                <div>
                  <p className="text-[10px] uppercase font-bold text-fg-faint">Used Space</p>
                  <p className="mt-1 font-mono font-bold text-fg">{srv.usedGb} / {srv.totalGb} GiB</p>
                </div>
                <div>
                  <p className="text-[10px] uppercase font-bold text-fg-faint">Preuve Op 10</p>
                  <p className="mt-1 font-mono font-bold text-emerald-500">{srv.op10VerifierStatus}</p>
                </div>
              </div>

              <div className="mt-3 flex items-center justify-between text-xs text-fg-muted">
                <span>Sync Cible : <span className="font-mono text-fg">{srv.remoteSyncTarget}</span></span>
                <span className={srv.requiresPodmeshOnHost ? 'text-emerald-500' : 'text-amber-400 font-medium'}>
                  {srv.deploymentMode}
                </span>
              </div>
            </div>
          ))}
        </div>
      </section>

      {/* Op 10 Boot-Restore Verified Snapshots List */}
      <section className="space-y-3">
        <h2 className="text-base font-bold text-fg flex items-center gap-2">
          <Archive size={18} className="text-indigo-400" /> Snapshots Immuables & Preuves Boot-Restore Op 10 ({backups.length})
        </h2>

        <div className="overflow-x-auto rounded-xl border border-line bg-surface shadow-sm">
          <table className="w-full text-left text-xs">
            <thead className="border-b border-line bg-surface-2/60 text-fg-muted uppercase tracking-wider text-[10px]">
              <tr>
                <th className="px-4 py-3">Snapshot / ID</th>
                <th className="px-3 py-3">Univers Source</th>
                <th className="px-3 py-3">Datastore & Replica</th>
                <th className="px-3 py-3">Taille (Delta)</th>
                <th className="px-3 py-3">Preuve Op 10 Boot-Restore</th>
                <th className="px-3 py-3 text-right">Restore Actions</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-line/60">
              {backups.map((b) => (
                <tr key={b.id} className="hover:bg-surface-2/40 transition-colors">
                  <td className="px-4 py-3 font-mono">
                    <div className="font-bold text-fg">{b.id}</div>
                    <div className="text-[10px] text-fg-muted truncate max-w-[180px]">{b.digest}</div>
                  </td>
                  <td className="px-3 py-3">
                    <span className="font-medium text-fg">{b.universeId}</span>
                    <div className="text-[10px] text-fg-muted">{b.site}</div>
                  </td>
                  <td className="px-3 py-3 font-mono text-[11px]">
                    <div className="text-fg">{b.pmbsId}</div>
                    <div className="text-sky-400 flex items-center gap-1">
                      <ArrowRightLeft size={11} /> {b.replicatedTo}
                    </div>
                  </td>
                  <td className="px-3 py-3 font-mono">
                    <div>{b.sizeMb} MiB</div>
                    <div className="text-[10px] text-emerald-400">+{b.deltaMb} MiB delta</div>
                  </td>
                  <td className="px-3 py-3">
                    {b.op10BootRestore?.verified ? (
                      <div className="rounded-lg bg-emerald-500/10 p-1.5 text-[11px] text-emerald-400 font-semibold inline-block">
                        ✓ PASS en {b.op10BootRestore.bootDurationMs}ms ({b.op10BootRestore.targetNode})
                      </div>
                    ) : (
                      <span className="text-amber-500">Verification in progress</span>
                    )}
                  </td>
                  <td className="px-3 py-3 text-right">
                    <div className="flex items-center justify-end gap-1.5">
                      <button
                        type="button"
                        onClick={() => {
                          setRestoreFileModalBackup(b)
                          setRestoreResult(null)
                        }}
                        className="flex items-center gap-1 rounded bg-surface-2 px-2 py-1 text-[11px] font-semibold text-fg hover:bg-surface border border-line"
                        title="Single file-level restore"
                      >
                        <FileText size={12} /> Restore File
                      </button>
                      <button
                        type="button"
                        onClick={() => setTimeTravelModalBackup(b)}
                        className="flex items-center gap-1 rounded bg-indigo-600 px-2.5 py-1 text-[11px] font-bold text-white hover:bg-indigo-500 shadow-sm"
                        title="Fork an instant CoW time-travel branch"
                      >
                        <GitBranch size={12} /> Time-Machine Fork
                      </button>
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>

      {/* Modal Time-Machine CoW Parallel Branch Fork */}
      {timeTravelModalBackup && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-xs">
          <div className="w-full max-w-md rounded-2xl border border-line bg-surface p-6 shadow-2xl">
            <h3 className="text-lg font-bold text-fg flex items-center gap-2">
              <GitBranch className="text-indigo-400" size={20} /> Time-Machine CoW Fork
            </h3>
            <p className="mt-1 text-xs text-fg-muted">
              Instantly fork a Copy-on-Write time-travel clone from snapshot <span className="font-mono text-fg">{timeTravelModalBackup.id}</span>.
            </p>
            <form onSubmit={handleTimeTravelFork} className="mt-4 space-y-3 text-xs">
              <div>
                <label className="block font-semibold text-fg mb-1">Nom de la Branche Sandbox</label>
                <input
                  type="text"
                  required
                  placeholder="ex: audit-financier-branche-01"
                  value={branchName}
                  onChange={(e) => setBranchName(e.target.value)}
                  className="w-full rounded-lg border border-line bg-surface-2 px-3 py-2 text-fg focus:border-accent focus:outline-hidden"
                />
              </div>
              <div className="rounded-lg bg-surface-2 p-3 font-mono text-[11px] text-fg-muted space-y-1">
                <div>Univers Source : {timeTravelModalBackup.universeId}</div>
                <div>Horodatage Snapshot : {timeTravelModalBackup.createdAt}</div>
                <div>Estimated fork latency: ~310ms (zero disk copy)</div>
              </div>
              <div className="flex items-center justify-end gap-2 pt-3 border-t border-line">
                <button
                  type="button"
                  onClick={() => setTimeTravelModalBackup(null)}
                  className="rounded-lg border border-line px-4 py-2 font-medium text-fg hover:bg-surface-2"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  className="rounded-lg bg-indigo-600 px-4 py-2 font-bold text-white shadow-sm hover:bg-indigo-500"
                >
                  Open CoW Branch
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* Modal Single-File Restore */}
      {restoreFileModalBackup && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-xs">
          <div className="w-full max-w-lg rounded-2xl border border-line bg-surface p-6 shadow-2xl">
            <h3 className="text-lg font-bold text-fg flex items-center gap-2">
              <FileText className="text-accent" size={20} /> Single File-Level Restore
            </h3>
            <p className="mt-1 text-xs text-fg-muted">
              Extract a specific file from the deduplicated PMBS archive without restoring the full VM image.
            </p>
            <form onSubmit={handleRestoreFile} className="mt-4 space-y-3 text-xs">
              <div>
                <label className="block font-semibold text-fg mb-1">Absolute File Path</label>
                <input
                  type="text"
                  required
                  value={restoreFilePath}
                  onChange={(e) => setRestoreFilePath(e.target.value)}
                  className="w-full rounded-lg border border-line bg-surface-2 px-3 py-2 font-mono text-fg focus:border-accent focus:outline-hidden"
                />
              </div>

              <div>
                <p className="font-semibold text-fg mb-1">Common files in this snapshot:</p>
                <div className="flex flex-wrap gap-1.5">
                  {(restoreFileModalBackup.filesPreview || []).map((f) => (
                    <button
                      key={f}
                      type="button"
                      onClick={() => setRestoreFilePath(f)}
                      className="rounded bg-surface-2 px-2 py-1 font-mono text-[10px] text-accent hover:bg-surface border border-line"
                    >
                      {f}
                    </button>
                  ))}
                </div>
              </div>

              {restoreResult && (
                <div className="rounded-lg border border-emerald-500/30 bg-emerald-500/10 p-3">
                  <div className="font-bold text-emerald-400">✓ File extracted!</div>
                  <pre className="mt-2 overflow-x-auto rounded bg-surface p-2 font-mono text-[10px] text-fg-muted">
                    {restoreResult.contentPreview}
                  </pre>
                </div>
              )}

              <div className="flex items-center justify-end gap-2 pt-3 border-t border-line">
                <button
                  type="button"
                  onClick={() => setRestoreFileModalBackup(null)}
                  className="rounded-lg border border-line px-4 py-2 font-medium text-fg hover:bg-surface-2"
                >
                  Close
                </button>
                <button
                  type="submit"
                  className="rounded-lg bg-accent px-4 py-2 font-bold text-accent-fg shadow-sm hover:opacity-90"
                >
                  Extract File
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* Add PMBS Server Modal */}
      {addServerModalOpen && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-xs">
          <div className="w-full max-w-lg rounded-2xl border border-line bg-surface p-6 shadow-2xl">
            <h3 className="text-lg font-bold text-fg">Add a PMBS Server</h3>
            <p className="mt-1 text-xs text-fg-muted">
              Key capability: PodMesh Backup Server runs on any Linux host <strong>with OR without PodMesh</strong> installed.
            </p>
            <form onSubmit={handleAddServer} className="mt-4 space-y-3 text-xs">
              <div>
                <label className="block font-semibold text-fg mb-1">Server Identifier</label>
                <input
                  type="text"
                  required
                  value={newServer.id}
                  onChange={(e) => setNewServer({ ...newServer, id: e.target.value })}
                  className="w-full rounded-lg border border-line bg-surface-2 px-3 py-2 text-fg focus:border-accent focus:outline-hidden"
                />
              </div>
              <div>
                <label className="block font-semibold text-fg mb-1">Nom descriptif</label>
                <input
                  type="text"
                  required
                  value={newServer.name}
                  onChange={(e) => setNewServer({ ...newServer, name: e.target.value })}
                  className="w-full rounded-lg border border-line bg-surface-2 px-3 py-2 text-fg focus:border-accent focus:outline-hidden"
                />
              </div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="block font-semibold text-fg mb-1">Adresse IP</label>
                  <input
                    type="text"
                    required
                    value={newServer.ip}
                    onChange={(e) => setNewServer({ ...newServer, ip: e.target.value })}
                    className="w-full rounded-lg border border-line bg-surface-2 px-3 py-2 text-fg focus:border-accent focus:outline-hidden"
                  />
                </div>
                <div>
                  <label className="block font-semibold text-fg mb-1">Datastore Capacity (GiB)</label>
                  <input
                    type="number"
                    value={newServer.totalGb}
                    onChange={(e) => setNewServer({ ...newServer, totalGb: Number(e.target.value) })}
                    className="w-full rounded-lg border border-line bg-surface-2 px-3 py-2 text-fg focus:border-accent focus:outline-hidden"
                  />
                </div>
              </div>
              <div>
                <label className="flex items-center gap-2 cursor-pointer mt-2">
                  <input
                    type="checkbox"
                    checked={newServer.hasPodmeshRuntime}
                    onChange={(e) => setNewServer({ ...newServer, hasPodmeshRuntime: e.target.checked })}
                    className="h-4 w-4 rounded border-line text-accent"
                  />
                  <span className="font-semibold text-fg">
                    PodMesh Runtime is installed on this host (unchecked = standalone host without PodMesh)
                  </span>
                </label>
              </div>

              <div className="flex items-center justify-end gap-2 pt-3 border-t border-line">
                <button
                  type="button"
                  onClick={() => setAddServerModalOpen(false)}
                  className="rounded-lg border border-line px-4 py-2 font-medium text-fg hover:bg-surface-2"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  className="rounded-lg bg-accent px-4 py-2 font-bold text-accent-fg shadow-sm hover:opacity-90"
                >
                  Save PMBS Server
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  )
}
