import { useState } from 'react';
import { WIRE_FIELDS } from '../data/streamBondData';

type SteeringMode = 'split' | 'failover' | 'burst';
type PrimaryCondition = 'healthy' | 'degraded' | 'down';

interface PathOutcome {
  tier1Route: string;
  tier2Route: string;
  wan1ActiveForTier1: boolean;
  wan2ActiveForTier1: boolean;
  wan2ActiveForTier2: boolean;
  wan1Metrics: { status: string; tone: string; rtt: string; loss: string; mbps: string };
  wan2Metrics: { status: string; tone: string; rtt: string; loss: string; mbps: string };
  relayAction: string;
  explanation: string;
}

function evaluateRouting(mode: SteeringMode, primary: PrimaryCondition): PathOutcome {
  if (primary === 'down') {
    return {
      tier1Route: 'WAN 2 (Backup ISP — Failover Active)',
      tier2Route: 'Throttled / Secondary Cap',
      wan1ActiveForTier1: false,
      wan2ActiveForTier1: true,
      wan2ActiveForTier2: false,
      wan1Metrics: {
        status: 'Link Down',
        tone: 'text-[#B91C1C]',
        rtt: 'Timeout',
        loss: '100.0%',
        mbps: '0.0 Mbps',
      },
      wan2Metrics: {
        status: 'Failover Primary',
        tone: 'text-[#1D4ED8]',
        rtt: '24 ms',
        loss: '0.1%',
        mbps: '14.8 Mbps',
      },
      relayAction: 'Upstream Castr SRT/RTMP session held continuous — zero encoder drop',
      explanation:
        'Primary ISP missed consecutive probes and transitioned to Down. Tier 1 broadcast frames immediately moved onto WAN 2 while Tier 2 background traffic yields to protect live upload headroom. Returning to WAN 1 waits for the configured hysteresis window.',
    };
  }

  if (primary === 'degraded') {
    if (mode === 'burst') {
      return {
        tier1Route: 'WAN 1 + WAN 2 (Selective Burst Duplication)',
        tier2Route: 'WAN 2 (Capped)',
        wan1ActiveForTier1: true,
        wan2ActiveForTier1: true,
        wan2ActiveForTier2: true,
        wan1Metrics: {
          status: 'Degraded',
          tone: 'text-[#B45309]',
          rtt: '96 ms',
          loss: '6.4%',
          mbps: '14.8 Mbps',
        },
        wan2Metrics: {
          status: 'Burst Redundancy',
          tone: 'text-[#1D4ED8]',
          rtt: '24 ms',
          loss: '0.1%',
          mbps: '4.6 Mbps',
        },
        relayAction: 'Deduplicating keyframes & SRT control packets across both WANs in 60 ms window',
        explanation:
          'Primary ISP crossed loss threshold. Selective Burst duplicates H.264/HEVC IDR keyframes and SRT control packets onto WAN 2 while keeping steady-state bandwidth lower than blind 2x bonding.',
      };
    }

    return {
      tier1Route: 'WAN 2 (Auto-Failover from Degraded Primary)',
      tier2Route: 'WAN 2 (Shaped Tier 2 Queue)',
      wan1ActiveForTier1: false,
      wan2ActiveForTier1: true,
      wan2ActiveForTier2: true,
      wan1Metrics: {
        status: 'Degraded',
        tone: 'text-[#B45309]',
        rtt: '96 ms',
        loss: '6.4%',
        mbps: '0.1 Mbps',
      },
      wan2Metrics: {
        status: 'Active Tier 1',
        tone: 'text-[#047857]',
        rtt: '24 ms',
        loss: '0.1%',
        mbps: '15.2 Mbps',
      },
      relayAction: 'Seamless path shift — sequence buffer suppresses out-of-order transition frames',
      explanation:
        'Packet loss on WAN 1 exceeded the configured failover threshold. Tier 1 broadcast flows shifted cleanly onto WAN 2 before viewers noticed dropped frames; probes keep monitoring WAN 1 in the background.',
    };
  }

  // Primary Healthy
  if (mode === 'burst') {
    return {
      tier1Route: 'WAN 1 Primary + WAN 2 Keyframe Burst',
      tier2Route: 'WAN 2 Secondary',
      wan1ActiveForTier1: true,
      wan2ActiveForTier1: true,
      wan2ActiveForTier2: true,
      wan1Metrics: {
        status: 'Primary Healthy',
        tone: 'text-[#047857]',
        rtt: '18 ms',
        loss: '0.0%',
        mbps: '14.8 Mbps',
      },
      wan2Metrics: {
        status: 'Keyframe + Tier 2',
        tone: 'text-[#1D4ED8]',
        rtt: '24 ms',
        loss: '0.1%',
        mbps: '3.9 Mbps',
      },
      relayAction: 'Reassembling & deduplicating keyframes before forwarding single Castr feed',
      explanation:
        'Both ISPs are healthy. Video payloads ride WAN 1 while high-priority IDR keyframes and SRT control frames are selectively mirrored on WAN 2 for instant resilience against micro-bursts.',
    };
  }

  if (mode === 'failover') {
    return {
      tier1Route: 'WAN 1 Primary Only',
      tier2Route: 'Direct Native / WAN 2 Standby',
      wan1ActiveForTier1: true,
      wan2ActiveForTier1: false,
      wan2ActiveForTier2: true,
      wan1Metrics: {
        status: 'Primary Healthy',
        tone: 'text-[#047857]',
        rtt: '18 ms',
        loss: '0.0%',
        mbps: '14.8 Mbps',
      },
      wan2Metrics: {
        status: 'Warm Standby',
        tone: 'text-[#4A525D]',
        rtt: '24 ms',
        loss: '0.1%',
        mbps: '0.2 Mbps',
      },
      relayAction: 'Steady single-path forwarding with warm secondary probes active every 500 ms',
      explanation:
        'WAN 1 carries all Tier 1 broadcast streams while WAN 2 stays probed and ready for immediate cutover without consuming metered backup data.',
    };
  }

  // Default: Primary + Secondary Split
  return {
    tier1Route: 'WAN 1 Primary ISP (Dedicated Broadcast)',
    tier2Route: 'WAN 2 Secondary ISP (Background / Other Apps)',
    wan1ActiveForTier1: true,
    wan2ActiveForTier1: false,
    wan2ActiveForTier2: true,
    wan1Metrics: {
      status: 'Primary Healthy',
      tone: 'text-[#047857]',
      rtt: '18 ms',
      loss: '0.0%',
      mbps: '14.8 Mbps',
    },
    wan2Metrics: {
      status: 'Secondary Active',
      tone: 'text-[#1D4ED8]',
      rtt: '24 ms',
      loss: '0.1%',
      mbps: '2.4 Mbps',
    },
    relayAction: 'Forwarding clean ordered stream to Castr SRT/RTMP with zero duplicate overhead',
    explanation:
      'Normal steady-state mode: Tier 1 broadcast encoders use the clean Primary ISP exclusively while browsers, cloud sync, and non-broadcast apps stay isolated on the Secondary ISP.',
  };
}

export function RoutingSimulator() {
  const [mode, setMode] = useState<SteeringMode>('split');
  const [primaryCondition, setPrimaryCondition] = useState<PrimaryCondition>('healthy');
  const [showDanteBypass, setShowDanteBypass] = useState<boolean>(true);
  const [selectedWireId, setSelectedWireId] = useState<string>(WIRE_FIELDS[0].id);

  const outcome = evaluateRouting(mode, primaryCondition);
  const activeField = WIRE_FIELDS.find((f) => f.id === selectedWireId) ?? WIRE_FIELDS[0];

  return (
    <div className="space-y-12">
      {/* Interactive Controls Bar */}
      <div className="border border-[#DDE1E7] bg-[#FFFFFF]">
        <div className="flex flex-col gap-6 border-b border-[#DDE1E7] p-6 lg:flex-row lg:items-center lg:justify-between">
          <div className="space-y-2">
            <p className="text-xs font-medium text-[#687280]">Steering Mode</p>
            <div
              role="group"
              aria-label="Steering mode"
              className="inline-flex flex-wrap gap-1 border border-[#DDE1E7] bg-[#F1F3F6] p-1"
            >
              {(
                [
                  ['split', 'Primary + Secondary Split'],
                  ['failover', 'Automatic Failover'],
                  ['burst', 'Selective Burst'],
                ] as const
              ).map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  onClick={() => setMode(id)}
                  className={`px-3.5 py-2 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                    mode === id
                      ? 'bg-[#FFFFFF] text-[#111418] border border-[#DDE1E7]'
                      : 'text-[#4A525D] hover:text-[#111418] border border-transparent'
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>

          <div className="space-y-2">
            <p className="text-xs font-medium text-[#687280]">Simulated Primary ISP State</p>
            <div
              role="group"
              aria-label="Primary ISP condition"
              className="inline-flex flex-wrap gap-1 border border-[#DDE1E7] bg-[#F1F3F6] p-1"
            >
              {(
                [
                  ['healthy', 'Healthy (18 ms)'],
                  ['degraded', 'Degraded (6.4% Loss)'],
                  ['down', 'Link Down'],
                ] as const
              ).map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  onClick={() => setPrimaryCondition(id)}
                  className={`px-3.5 py-2 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                    primaryCondition === id
                      ? 'bg-[#111418] text-[#FFFFFF] border border-[#111418]'
                      : 'text-[#4A525D] hover:text-[#111418] border border-transparent'
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>

          <div className="space-y-2">
            <p className="text-xs font-medium text-[#687280]">Local Studio Audio</p>
            <button
              type="button"
              onClick={() => setShowDanteBypass((prev) => !prev)}
              className={`px-4 py-2 text-xs font-medium border transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                showDanteBypass
                  ? 'border-[#047857] bg-[#F8F9FA] text-[#047857]'
                  : 'border-[#DDE1E7] bg-[#FFFFFF] text-[#4A525D] hover:text-[#111418]'
              }`}
            >
              {showDanteBypass ? 'Dante LAN Isolation: Visible' : 'Dante LAN Isolation: Hidden'}
            </button>
          </div>
        </div>

        {/* Architectural Topology Diagram */}
        <div className="p-6 lg:p-8">
          <div className="grid grid-cols-1 gap-6 lg:grid-cols-12 items-stretch">
            {/* Column 1: Windows Workstation */}
            <div className="lg:col-span-4 flex flex-col justify-between border border-[#DDE1E7] bg-[#F8F9FA] p-5">
              <div>
                <p className="text-xs font-medium text-[#687280]">
                  Windows Workstation · stream-bond-agent
                </p>
                <h4 className="mt-1 font-serif text-lg font-semibold text-[#111418]">
                  Per-Process Traffic Classifier
                </h4>
              </div>

              <div className="mt-5 space-y-3">
                <div className="border border-[#DDE1E7] bg-[#FFFFFF] p-3.5">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-semibold text-[#111418]">Tier 1 Broadcast Apps</span>
                    <span className="font-mono text-[#1D4ED8]">Protected</span>
                  </div>
                  <p className="mt-1.5 text-xs text-[#4A525D]">
                    vMix · OBS Studio · Mixlr · SAM Broadcaster
                  </p>
                </div>

                <div className="border border-[#DDE1E7] bg-[#FFFFFF] p-3.5">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-semibold text-[#111418]">Tier 2 Standard Traffic</span>
                    <span className="font-mono text-[#687280]">Shaped</span>
                  </div>
                  <p className="mt-1.5 text-xs text-[#4A525D]">
                    Browsers · OS Updates · Cloud Sync
                  </p>
                </div>

                {showDanteBypass && (
                  <div className="border border-[#047857] bg-[#FFFFFF] p-3.5">
                    <div className="flex items-center justify-between text-xs">
                      <span className="font-semibold text-[#111418]">Dante Virtual Soundcard</span>
                      <span className="font-mono text-[#047857]">LAN Excluded</span>
                    </div>
                    <p className="mt-1.5 text-xs text-[#4A525D]">
                      Pinned to local audio VLAN (192.168.10.0/24) · Never tunneled
                    </p>
                  </div>
                )}
              </div>
            </div>

            {/* Column 2: Multi-WAN Links */}
            <div className="lg:col-span-4 flex flex-col justify-between border border-[#DDE1E7] bg-[#F8F9FA] p-5">
              <div>
                <p className="text-xs font-medium text-[#687280]">
                  Dynamic WAN Pool · UDP 41000
                </p>
                <h4 className="mt-1 font-serif text-lg font-semibold text-[#111418]">
                  Live Link Telemetry
                </h4>
              </div>

              <div className="mt-5 space-y-3">
                {/* WAN 1 */}
                <div
                  className={`border p-4 transition-colors ${
                    outcome.wan1ActiveForTier1
                      ? 'border-[#1D4ED8] bg-[#FFFFFF]'
                      : 'border-[#DDE1E7] bg-[#FFFFFF]'
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-sm font-semibold text-[#111418]">WAN 1 · Primary Fiber</span>
                    <span className={`font-mono text-xs font-medium ${outcome.wan1Metrics.tone}`}>
                      {outcome.wan1Metrics.status}
                    </span>
                  </div>
                  <div className="mt-3 grid grid-cols-3 gap-2 border-t border-[#ECEFF3] pt-2.5 font-mono text-xs tabular-nums">
                    <div>
                      <span className="block text-[11px] text-[#687280]">RTT</span>
                      <span className="text-[#111418]">{outcome.wan1Metrics.rtt}</span>
                    </div>
                    <div>
                      <span className="block text-[11px] text-[#687280]">Loss</span>
                      <span className="text-[#111418]">{outcome.wan1Metrics.loss}</span>
                    </div>
                    <div>
                      <span className="block text-[11px] text-[#687280]">Rate</span>
                      <span className="text-[#111418]">{outcome.wan1Metrics.mbps}</span>
                    </div>
                  </div>
                </div>

                {/* WAN 2 */}
                <div
                  className={`border p-4 transition-colors ${
                    outcome.wan2ActiveForTier1
                      ? 'border-[#1D4ED8] bg-[#FFFFFF]'
                      : 'border-[#DDE1E7] bg-[#FFFFFF]'
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-sm font-semibold text-[#111418]">
                      WAN 2 · Secondary ISP
                    </span>
                    <span className={`font-mono text-xs font-medium ${outcome.wan2Metrics.tone}`}>
                      {outcome.wan2Metrics.status}
                    </span>
                  </div>
                  <div className="mt-3 grid grid-cols-3 gap-2 border-t border-[#ECEFF3] pt-2.5 font-mono text-xs tabular-nums">
                    <div>
                      <span className="block text-[11px] text-[#687280]">RTT</span>
                      <span className="text-[#111418]">{outcome.wan2Metrics.rtt}</span>
                    </div>
                    <div>
                      <span className="block text-[11px] text-[#687280]">Loss</span>
                      <span className="text-[#111418]">{outcome.wan2Metrics.loss}</span>
                    </div>
                    <div>
                      <span className="block text-[11px] text-[#687280]">Rate</span>
                      <span className="text-[#111418]">{outcome.wan2Metrics.mbps}</span>
                    </div>
                  </div>
                </div>
              </div>
            </div>

            {/* Column 3: Self-Hosted Cloud Relay */}
            <div className="lg:col-span-4 flex flex-col justify-between border border-[#DDE1E7] bg-[#F8F9FA] p-5">
              <div>
                <p className="text-xs font-medium text-[#687280]">
                  Cloud Relay · stream-bond-relay
                </p>
                <h4 className="mt-1 font-serif text-lg font-semibold text-[#111418]">
                  Reassembly & Outbound Ingest
                </h4>
              </div>

              <div className="mt-5 space-y-3">
                <div className="border border-[#DDE1E7] bg-[#FFFFFF] p-3.5">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-semibold text-[#111418]">Reorder & Dedup Engine</span>
                    <span className="font-mono text-[#047857]">Active</span>
                  </div>
                  <p className="mt-1.5 text-xs text-[#4A525D]">{outcome.relayAction}</p>
                </div>

                <div className="border border-[#DDE1E7] bg-[#FFFFFF] p-3.5">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-semibold text-[#111418]">Outbound Targets</span>
                    <span className="font-mono text-[#047857]">Connected</span>
                  </div>
                  <p className="mt-1.5 text-xs text-[#4A525D]">
                    Castr SRT / RTMP (YouTube, Facebook, X, Instagram) · Mixlr Radio
                  </p>
                </div>

                <div className="border border-[#DDE1E7] bg-[#FFFFFF] p-3.5 text-xs text-[#4A525D]">
                  <span className="font-semibold text-[#111418]">Active Tier 1 Path: </span>
                  {outcome.tier1Route}
                </div>
              </div>
            </div>
          </div>

          {/* Behavioral Summary */}
          <div className="mt-6 border-t border-[#DDE1E7] pt-5 flex flex-col gap-2 md:flex-row md:items-baseline md:justify-between">
            <p className="text-sm leading-relaxed text-[#2F3640] max-w-4xl">
              {outcome.explanation}
            </p>
            <p className="text-xs font-mono text-[#687280] whitespace-nowrap shrink-0">
              Tier 2: {outcome.tier2Route}
            </p>
          </div>
        </div>
      </div>

      {/* Interactive SBND Wire Header Inspector */}
      <div className="border border-[#DDE1E7] bg-[#FFFFFF] p-6 lg:p-8">
        <div className="flex flex-col gap-2 md:flex-row md:items-end md:justify-between">
          <div>
            <p className="text-xs font-medium text-[#687280]">
              Shared Protocol Crate · crates/proto
            </p>
            <h3 className="mt-1 font-serif text-2xl font-semibold text-[#111418]">
              SBND Wire Frame Inspector
            </h3>
          </div>
          <p className="text-xs text-[#687280]">
            Select any header segment to inspect its role in multi-path delivery.
          </p>
        </div>

        <div className="mt-6 grid grid-cols-2 gap-px bg-[#DDE1E7] border border-[#DDE1E7] sm:grid-cols-4 lg:grid-cols-7">
          {WIRE_FIELDS.map((field) => {
            const selected = field.id === activeField.id;
            return (
              <button
                key={field.id}
                type="button"
                onClick={() => setSelectedWireId(field.id)}
                className={`p-3.5 text-left transition-colors cursor-pointer ${
                  selected
                    ? 'bg-[#111418] text-[#FFFFFF]'
                    : 'bg-[#F8F9FA] text-[#111418] hover:bg-[#FFFFFF]'
                }`}
              >
                <span
                  className={`block font-mono text-[11px] tabular-nums ${
                    selected ? 'text-[#CBD5E1]' : 'text-[#687280]'
                  }`}
                >
                  {field.bytes} · {field.offset}
                </span>
                <span className="mt-1 block text-xs font-semibold whitespace-nowrap truncate">
                  {field.label}
                </span>
              </button>
            );
          })}
        </div>

        <div className="mt-6 grid grid-cols-1 gap-4 border-t border-[#ECEFF3] pt-5 md:grid-cols-12">
          <div className="md:col-span-4">
            <p className="text-xs text-[#687280]">Selected Field</p>
            <p className="mt-1 font-serif text-lg font-semibold text-[#111418]">
              {activeField.label}
            </p>
            <p className="mt-1 font-mono text-xs text-[#1D4ED8]">{activeField.valueSample}</p>
          </div>
          <div className="md:col-span-8">
            <p className="text-xs text-[#687280]">Protocol Responsibility</p>
            <p className="mt-1 text-sm leading-relaxed text-[#2F3640]">
              {activeField.description}
            </p>
          </div>
        </div>
      </div>
    </div>
  );
}
