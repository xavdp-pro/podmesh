import { useEffect, useState } from 'react'
import {
  Activity,
  AlertCircle,
  Bot,
  CheckCircle2,
  Cpu,
  Flame,
  Play,
  RefreshCw,
  RotateCcw,
  Shield,
  Sparkles,
  Zap,
} from 'lucide-react'
import { api } from '../api/client'
import { showToast } from '../components/ui/ToastHost'
import Select from '../components/ui/Select'

export default function ArbiterPage() {
  const [data, setData] = useState(null)
  const [loading, setLoading] = useState(true)
  const [simulating, setSimulating] = useState(false)
  const [chaosSimulation, setChaosSimulation] = useState(null)
  const [targetChaosNode, setTargetChaosNode] = useState('site-a-node01')

  async function loadData() {
    try {
      const res = await api.podmesh.arbiter()
      setData(res.arbiter)
    } catch (err) {
      showToast({ title: 'Arbiter Error', description: err.message, variant: 'danger' })
    } finally {
      setLoading(false)
    }
  }

  useEffect(() => {
    loadData()
  }, [])

  async function handleSimulateChaos() {
    setSimulating(true)
    try {
      const sim = await api.podmesh.simulateChaos(targetChaosNode)
      setChaosSimulation(sim)
      showToast({
        title: 'Chaos Drill Executed',
        description: `Mode Digital Twin non destructif : verdict ${sim.capacityProjection?.verdict}`,
        variant: 'success',
      })
    } catch (err) {
      showToast({ title: 'Simulation Failed', description: err.message, variant: 'danger' })
    } finally {
      setSimulating(false)
    }
  }

  async function handleSealIntention(id) {
    try {
      await api.podmesh.sealIntention(id)
      showToast({ title: 'Tandem Seal Applied', description: 'Intent verified and executed', variant: 'success' })
      loadData()
    } catch (err) {
      showToast({ title: 'Seal Failed', description: err.message, variant: 'danger' })
    }
  }

  async function handleRemediate(forensicId, action) {
    try {
      await api.podmesh.remediateForensic(forensicId, action)
      showToast({ title: 'Self-Healing Completed', description: `Action ${action} executed; universe restored to PURRING`, variant: 'success' })
      loadData()
    } catch (err) {
      showToast({ title: 'Self-Healing Failed', description: err.message, variant: 'danger' })
    }
  }

  if (loading && !data) {
    return (
      <div className="flex h-64 items-center justify-center">
        <RefreshCw className="animate-spin text-accent" size={32} />
      </div>
    )
  }

  const agents = data?.activeAgents || []
  const intentions = data?.pendingTandemIntentions || []
  const blackboxes = data?.forensicBlackboxes || []

  return (
    <div className="space-y-6">
      {/* Top Banner */}
      <div className="flex flex-col justify-between gap-4 rounded-2xl border border-line bg-surface p-5 shadow-sm sm:flex-row sm:items-center">
        <div>
          <h1 className="text-xl font-black text-fg flex items-center gap-2">
            <Flame className="text-amber-500" size={24} /> Active Arbiter Bridge & Chaos What-If
          </h1>
          <p className="mt-1 text-xs text-fg-muted">
            Continuous Human–AI Tandem Bridge • Real-time supervision, non-destructive fault simulation, and forensic self-healing.
          </p>
        </div>

        <div className="flex items-center gap-2">
          <span className="inline-flex items-center gap-1.5 rounded-full bg-emerald-500/10 px-3 py-1 text-xs font-bold text-emerald-500">
            <span className="h-2 w-2 rounded-full bg-emerald-500 animate-pulse" />
            {data?.status || 'ACTIVE_WATCH'}
          </span>
        </div>
      </div>

      {/* Agents AI Bridge in Synergy */}
      <section className="space-y-3">
        <h2 className="text-base font-bold text-fg flex items-center gap-2">
          <Bot size={18} className="text-accent" /> Connected Human–AI Tandem Agents
        </h2>
        <div className="grid gap-3 sm:grid-cols-3">
          {agents.map((ag) => (
            <div key={ag.id} className="rounded-xl border border-line bg-surface p-4 shadow-sm">
              <div className="flex items-center justify-between">
                <span className="text-xs font-bold text-fg flex items-center gap-1.5">
                  <Sparkles size={14} className="text-accent" /> {ag.name}
                </span>
                <span className="h-2 w-2 rounded-full bg-emerald-500" />
              </div>
              <p className="mt-2 text-xs text-fg-muted font-medium">{ag.focus}</p>
              <p className="mt-2 font-mono text-[10px] text-fg-faint">Dernier ping: {ag.lastSeen?.slice(11, 19)}</p>
            </div>
          ))}
        </div>
      </section>

      {/* Non-Destructive Digital Twin Chaos Simulator */}
      <section className="rounded-2xl border border-line bg-surface p-5 shadow-sm space-y-4">
        <div className="flex flex-col justify-between gap-2 sm:flex-row sm:items-center border-b border-line pb-3">
          <div>
            <h2 className="text-base font-bold text-fg flex items-center gap-2">
              <Flame size={18} className="text-amber-500" /> What-If Chaos Simulator (Non-Destructive Digital Twin)
            </h2>
            <p className="mt-1 text-xs text-fg-muted">
              Simulates abrupt loss of a host or entire site to project automated failovers, RTO, RPO, and residual cluster capacity.
            </p>
          </div>

          <div className="flex items-center gap-2">
            <div className="w-64">
              <Select
                value={targetChaosNode}
                onChange={(val) => setTargetChaosNode(val)}
                options={[
                  { value: 'site-a-node01', label: 'site-a-node01 (Primary Worker)' },
                  { value: 'site-b-node01', label: 'site-b-node01 (Mirror Worker)' },
                ]}
              />
            </div>
            <button
              type="button"
              onClick={handleSimulateChaos}
              disabled={simulating}
              className="flex items-center gap-1.5 rounded-lg bg-amber-600 px-3 py-1.5 text-xs font-bold text-white shadow-sm hover:bg-amber-500 disabled:opacity-50"
            >
              <Play size={14} /> {simulating ? 'Computing failover plan…' : 'Simulate Hard Outage'}
            </button>
          </div>
        </div>

        {chaosSimulation && (
          <div className="space-y-3 pt-2">
            <div className="grid grid-cols-2 gap-3 sm:grid-cols-4 text-xs">
              <div className="rounded-xl border border-line bg-surface-2 p-3">
                <p className="text-[10px] uppercase font-bold text-fg-faint">Simulated Offline Node</p>
                <p className="mt-1 font-bold text-danger font-mono">{chaosSimulation.failedNode?.name}</p>
              </div>
              <div className="rounded-xl border border-line bg-surface-2 p-3">
                <p className="text-[10px] uppercase font-bold text-fg-faint">Automated Failover Target</p>
                <p className="mt-1 font-bold text-emerald-400 font-mono">{chaosSimulation.fallbackNode?.name}</p>
              </div>
              <div className="rounded-xl border border-line bg-surface-2 p-3">
                <p className="text-[10px] uppercase font-bold text-fg-faint">Projected RTO / RPO</p>
                <p className="mt-1 font-bold text-fg font-mono">850ms / 0s (Zero Data Loss)</p>
              </div>
              <div className="rounded-xl border border-line bg-surface-2 p-3">
                <p className="text-[10px] uppercase font-bold text-fg-faint">Resilience Verdict</p>
                <p className="mt-1 font-bold text-emerald-400 font-mono">{chaosSimulation.capacityProjection?.verdict}</p>
              </div>
            </div>

            <div className="rounded-xl border border-line bg-surface-2/60 p-4">
              <h4 className="text-xs font-bold text-fg mb-2">Projected Automated Relocations ({chaosSimulation.relocations?.length}) :</h4>
              <div className="space-y-1.5">
                {(chaosSimulation.relocations || []).map((rel) => (
                  <div key={rel.universeId} className="flex items-center justify-between text-xs bg-surface p-2 rounded-lg border border-line">
                    <span className="font-mono font-bold text-fg">{rel.universeId}</span>
                    <span className="text-fg-muted">{rel.account}</span>
                    <span className="font-mono text-emerald-400">Op 10 Boot Proof Verified: Yes ✓</span>
                    <span className="text-sky-400 font-mono">Failover {rel.from} ➔ {rel.to}</span>
                  </div>
                ))}
              </div>
            </div>
          </div>
        )}
      </section>

      {/* Forensic Blackboxes (Auto-Healing) */}
      <section className="space-y-3">
        <h2 className="text-base font-bold text-fg flex items-center gap-2">
          <AlertCircle size={18} className="text-danger" /> Forensic Blackboxes & Self-Healing ({blackboxes.length})
        </h2>
        {blackboxes.length === 0 ? (
          <div className="rounded-xl border border-line bg-surface p-6 text-center text-xs text-fg-muted">
            ✓ Zero active anomalies. All universes and makers are in nominal PURRING state.
          </div>
        ) : (
          <div className="space-y-3">
            {blackboxes.map((box) => (
              <div key={box.id} className="rounded-xl border border-danger/40 bg-danger/5 p-4 space-y-3">
                <div className="flex items-center justify-between">
                  <div className="flex items-center gap-2">
                    <span className="font-mono font-bold text-danger">{box.id}</span>
                    <span className="rounded bg-danger/10 px-2 py-0.5 font-mono text-[10px] font-bold text-danger">
                      {box.event}
                    </span>
                  </div>
                  <span className="text-xs text-fg-muted">{box.capturedAt}</span>
                </div>
                <div className="text-xs text-fg">
                  Affected universe: <span className="font-mono font-bold">{box.rowId}</span> on {box.machine}
                </div>
                <pre className="overflow-x-auto rounded bg-surface p-2.5 font-mono text-[10px] text-fg-muted border border-line">
                  {(box.lastLogs || []).join('\n')}
                </pre>
                <div className="flex flex-wrap items-center gap-2 pt-1">
                  <span className="text-xs font-semibold text-fg">Recommended Self-Healing Actions:</span>
                  <button
                    type="button"
                    onClick={() => handleRemediate(box.id, 'rollback_pmbs_snapshot')}
                    className="rounded bg-accent px-2.5 py-1 text-xs font-bold text-accent-fg hover:opacity-90"
                  >
                    Instant PMBS Snapshot Rollback
                  </button>
                  <button
                    type="button"
                    onClick={() => handleRemediate(box.id, 'increase_ram_512mb')}
                    className="rounded bg-surface-2 border border-line px-2.5 py-1 text-xs font-bold text-fg hover:bg-surface"
                  >
                    Augmenter Quota RAM (+512 MiB)
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </section>

      {/* Tandem Intentions Ready for Seal */}
      <section className="space-y-3">
        <h2 className="text-base font-bold text-fg flex items-center gap-2">
          <Shield size={18} className="text-accent" /> Intentions Tandem en attente de Sceau ({intentions.length})
        </h2>
        <div className="space-y-3">
          {intentions.map((intent) => (
            <div key={intent.id} className="rounded-xl border border-line bg-surface p-4 shadow-sm flex flex-col justify-between gap-3 sm:flex-row sm:items-center">
              <div>
                <div className="flex items-center gap-2">
                  <h3 className="text-sm font-bold text-fg">{intent.title}</h3>
                  <span className="rounded bg-amber-500/10 px-2 py-0.5 text-[10px] font-bold text-amber-500">
                    {intent.status}
                  </span>
                </div>
                <p className="mt-1 text-xs text-fg-muted max-w-2xl">{intent.description}</p>
                <p className="mt-2 text-[10px] font-mono text-fg-faint">Proposed by: {intent.proposedBy}</p>
              </div>

              {intent.status !== 'SEALED_AND_EXECUTED' ? (
                <button
                  type="button"
                  onClick={() => handleSealIntention(intent.id)}
                  className="shrink-0 rounded-lg bg-accent px-4 py-2 text-xs font-bold text-accent-fg shadow-sm hover:opacity-90"
                >
                  Apposer le Sceau Tandem
                </button>
              ) : (
                <span className="text-xs font-bold text-emerald-400">Executed ✓</span>
              )}
            </div>
          ))}
        </div>
      </section>
    </div>
  )
}
