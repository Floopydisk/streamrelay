import { useState } from 'react';
import { Check, Copy } from 'lucide-react';
import { CURRENT_VERSION, DEPLOYMENT_TARGETS } from '../data/streamBondData';

type PreviewTab = 'dashboard' | 'apps' | 'relay';

interface DemoApp {
  name: string;
  exe: string;
  role: string;
  tunneled: boolean;
  lockedLocal?: boolean;
}

const INITIAL_APPS: DemoApp[] = [
  { name: 'vMix 4K', exe: 'vMix64.exe', role: 'Video Production -> Castr SRT', tunneled: true },
  { name: 'OBS Studio', exe: 'obs64.exe', role: 'Vertical Feed -> Castr RTMP', tunneled: true },
  { name: 'Mixlr', exe: 'Mixlr.exe', role: 'Live Radio Audio Feed', tunneled: true },
  { name: 'SAM Broadcaster', exe: 'SAMBC.exe', role: 'Audio Playout', tunneled: false },
  {
    name: 'Dante Virtual Soundcard',
    exe: 'DanteVirtualSoundcard.exe',
    role: 'Local Audio VLAN (Hard Excluded)',
    tunneled: false,
    lockedLocal: true,
  },
];

export function HeroConsoleShowcase() {
  const [quickPlatformId, setQuickPlatformId] = useState(DEPLOYMENT_TARGETS[0].id);
  const [copiedQuick, setCopiedQuick] = useState(false);

  const [activeTab, setActiveTab] = useState<PreviewTab>('dashboard');
  const [primaryWan, setPrimaryWan] = useState<'wan1' | 'wan2'>('wan1');
  const [apps, setApps] = useState<DemoApp[]>(INITIAL_APPS);
  const [jitterMs, setJitterMs] = useState<number>(60);

  const quickTarget =
    DEPLOYMENT_TARGETS.find((t) => t.id === quickPlatformId) ?? DEPLOYMENT_TARGETS[0];

  const handleCopyQuick = async () => {
    try {
      await navigator.clipboard.writeText(quickTarget.quickCommand);
      setCopiedQuick(true);
      window.setTimeout(() => setCopiedQuick(false), 1800);
    } catch {
      setCopiedQuick(false);
    }
  };

  const toggleApp = (exe: string) => {
    setApps((prev) =>
      prev.map((app) =>
        app.exe === exe && !app.lockedLocal ? { ...app, tunneled: !app.tunneled } : app
      )
    );
  };

  const tunneledCount = apps.filter((a) => a.tunneled).length;

  return (
    <div className="space-y-8">
      {/* Coolify-style One-Line Quick-Install Command Bar */}
      <div className="mx-auto max-w-3xl border border-[#DDE1E7] bg-[#FFFFFF]">
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[#DDE1E7] bg-[#F1F3F6] px-3 py-2">
          <div className="flex flex-wrap items-center gap-1" role="tablist" aria-label="Quick install target">
            {DEPLOYMENT_TARGETS.map((target) => {
              const selected = target.id === quickTarget.id;
              return (
                <button
                  key={target.id}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  onClick={() => setQuickPlatformId(target.id)}
                  className={`px-3 py-1.5 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                    selected
                      ? 'bg-[#FFFFFF] text-[#111418] border border-[#DDE1E7]'
                      : 'text-[#4A525D] hover:text-[#111418] border border-transparent'
                  }`}
                >
                  {target.shortLabel}
                </button>
              );
            })}
          </div>
          <span className="hidden sm:inline font-mono text-[11px] text-[#687280] whitespace-nowrap">
            {CURRENT_VERSION} · Self-Hosted
          </span>
        </div>

        <div className="flex items-center justify-between gap-3 bg-[#111418] px-4 py-3.5 text-left">
          <code className="overflow-x-auto font-mono text-xs sm:text-[13px] text-[#E5E9F0] whitespace-nowrap">
            {quickTarget.quickCommand}
          </code>
          <button
            type="button"
            onClick={handleCopyQuick}
            className="inline-flex items-center gap-1.5 border border-[#2D3542] bg-[#1A2029] px-3 py-1.5 text-xs font-medium text-[#F8F9FA] hover:border-[#64748B] transition-colors whitespace-nowrap shrink-0 cursor-pointer"
          >
            {copiedQuick ? (
              <>
                <Check className="h-3.5 w-3.5 text-[#34D399]" aria-hidden="true" />
                <span>Copied</span>
              </>
            ) : (
              <>
                <Copy className="h-3.5 w-3.5 text-[#CBD5E1]" aria-hidden="true" />
                <span>Copy</span>
              </>
            )}
          </button>
        </div>
      </div>

      {/* Full-Width Interactive Desktop Agent & Relay Preview Window */}
      <div className="border border-[#1E242E] bg-[#12161C] text-[#F1F5F9]">
        {/* Window Chrome Bar */}
        <div className="flex flex-wrap items-center justify-between gap-4 border-b border-[#242B36] bg-[#171C24] px-5 py-3">
          <div className="flex items-center gap-4">
            <span className="font-serif text-sm font-semibold text-[#FFFFFF] whitespace-nowrap">
              Stream.Bond Console
            </span>
            <span className="text-xs text-[#94A3B8] hidden sm:inline">
              Interactive Preview · Windows Slint UI &amp; Cloud Relay
            </span>
          </div>

          <div
            role="tablist"
            aria-label="Console preview tabs"
            className="flex items-center gap-1 border border-[#2A3240] bg-[#12161C] p-1"
          >
            {(
              [
                ['dashboard', 'Live Links'],
                ['apps', `Broadcast Apps (${tunneledCount})`],
                ['relay', 'Remote Relay'],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                role="tab"
                aria-selected={activeTab === id}
                onClick={() => setActiveTab(id)}
                className={`px-3 py-1.5 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                  activeTab === id
                    ? 'bg-[#1D4ED8] text-[#FFFFFF]'
                    : 'text-[#CBD5E1] hover:text-[#FFFFFF]'
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        {/* Interactive Body */}
        <div className="p-6 lg:p-8">
          {activeTab === 'dashboard' && (
            <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
              <div className="lg:col-span-8 grid grid-cols-1 gap-4 sm:grid-cols-2">
                {/* WAN 1 Card */}
                <div
                  className={`border p-5 flex flex-col justify-between ${
                    primaryWan === 'wan1'
                      ? 'border-[#3B82F6] bg-[#181E27]'
                      : 'border-[#262E3B] bg-[#151A22]'
                  }`}
                >
                  <div>
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-sm font-semibold text-[#FFFFFF]">
                        WAN 1 · Fiber Primary
                      </span>
                      <span className="font-mono text-xs text-[#34D399]">Healthy</span>
                    </div>
                    <p className="mt-1 font-mono text-xs text-[#94A3B8]">
                      192.168.1.42 · {primaryWan === 'wan1' ? 'Primary (Tier 1 Streams)' : 'Secondary (Background)'}
                    </p>
                    <div className="mt-4 grid grid-cols-3 gap-3 border-t border-[#262E3B] pt-3 font-mono text-xs tabular-nums">
                      <div>
                        <span className="block text-[11px] text-[#94A3B8]">RTT</span>
                        <span className="text-[#FFFFFF]">18 ms</span>
                      </div>
                      <div>
                        <span className="block text-[11px] text-[#94A3B8]">Loss</span>
                        <span className="text-[#FFFFFF]">0.0%</span>
                      </div>
                      <div>
                        <span className="block text-[11px] text-[#94A3B8]">Upload</span>
                        <span className="text-[#FFFFFF]">
                          {primaryWan === 'wan1' ? '14.8 Mbps' : '2.1 Mbps'}
                        </span>
                      </div>
                    </div>
                  </div>
                  <div className="mt-5">
                    <button
                      type="button"
                      onClick={() => setPrimaryWan('wan1')}
                      disabled={primaryWan === 'wan1'}
                      className={`w-full px-3.5 py-2 text-xs font-medium transition-colors whitespace-nowrap cursor-pointer ${
                        primaryWan === 'wan1'
                          ? 'bg-[#1D4ED8] text-[#FFFFFF] cursor-default'
                          : 'border border-[#334155] bg-[#12161C] text-[#E2E8F0] hover:border-[#64748B]'
                      }`}
                    >
                      {primaryWan === 'wan1' ? 'Assigned as Primary ISP' : 'Switch Primary to WAN 1'}
                    </button>
                  </div>
                </div>

                {/* WAN 2 Card */}
                <div
                  className={`border p-5 flex flex-col justify-between ${
                    primaryWan === 'wan2'
                      ? 'border-[#3B82F6] bg-[#181E27]'
                      : 'border-[#262E3B] bg-[#151A22]'
                  }`}
                >
                  <div>
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-sm font-semibold text-[#FFFFFF]">
                        WAN 2 · Backup ISP
                      </span>
                      <span className="font-mono text-xs text-[#34D399]">Healthy</span>
                    </div>
                    <p className="mt-1 font-mono text-xs text-[#94A3B8]">
                      10.20.4.18 · {primaryWan === 'wan2' ? 'Primary (Tier 1 Streams)' : 'Secondary (Background)'}
                    </p>
                    <div className="mt-4 grid grid-cols-3 gap-3 border-t border-[#262E3B] pt-3 font-mono text-xs tabular-nums">
                      <div>
                        <span className="block text-[11px] text-[#94A3B8]">RTT</span>
                        <span className="text-[#FFFFFF]">24 ms</span>
                      </div>
                      <div>
                        <span className="block text-[11px] text-[#94A3B8]">Loss</span>
                        <span className="text-[#FFFFFF]">0.1%</span>
                      </div>
                      <div>
                        <span className="block text-[11px] text-[#94A3B8]">Upload</span>
                        <span className="text-[#FFFFFF]">
                          {primaryWan === 'wan2' ? '14.8 Mbps' : '2.1 Mbps'}
                        </span>
                      </div>
                    </div>
                  </div>
                  <div className="mt-5">
                    <button
                      type="button"
                      onClick={() => setPrimaryWan('wan2')}
                      disabled={primaryWan === 'wan2'}
                      className={`w-full px-3.5 py-2 text-xs font-medium transition-colors whitespace-nowrap cursor-pointer ${
                        primaryWan === 'wan2'
                          ? 'bg-[#1D4ED8] text-[#FFFFFF] cursor-default'
                          : 'border border-[#334155] bg-[#12161C] text-[#E2E8F0] hover:border-[#64748B]'
                      }`}
                    >
                      {primaryWan === 'wan2' ? 'Assigned as Primary ISP' : 'Switch Primary to WAN 2'}
                    </button>
                  </div>
                </div>
              </div>

              {/* Right Telemetry Summary */}
              <div className="lg:col-span-4 border border-[#262E3B] bg-[#151A22] p-5 flex flex-col justify-between">
                <div>
                  <p className="text-xs text-[#94A3B8]">Relay Handshake &amp; Safety</p>
                  <p className="mt-1 font-serif text-lg font-semibold text-[#FFFFFF]">
                    Zero-restart live routing
                  </p>
                  <dl className="mt-4 space-y-3 border-t border-[#262E3B] pt-4 text-xs">
                    <div className="flex items-center justify-between gap-2">
                      <dt className="text-[#94A3B8]">Relay Endpoint</dt>
                      <dd className="font-mono text-[#F8F9FA]">relay.studio:41000</dd>
                    </div>
                    <div className="flex items-center justify-between gap-2">
                      <dt className="text-[#94A3B8]">Protected Apps</dt>
                      <dd className="font-mono text-[#F8F9FA] tabular-nums">{tunneledCount} active</dd>
                    </div>
                    <div className="flex items-center justify-between gap-2">
                      <dt className="text-[#94A3B8]">Dante Audio VLAN</dt>
                      <dd className="font-mono text-[#34D399]">Bypassed (LAN)</dd>
                    </div>
                    <div className="flex items-center justify-between gap-2">
                      <dt className="text-[#94A3B8]">Reorder Window</dt>
                      <dd className="font-mono text-[#F8F9FA] tabular-nums">{jitterMs} ms</dd>
                    </div>
                  </dl>
                </div>
                <p className="mt-5 border-t border-[#262E3B] pt-3 text-xs leading-relaxed text-[#94A3B8]">
                  Click either WAN card to test zero-restart Primary ISP switching. Upstream Castr
                  sessions remain uninterrupted.
                </p>
              </div>
            </div>
          )}

          {activeTab === 'apps' && (
            <div className="space-y-4">
              <div className="flex flex-wrap items-baseline justify-between gap-2">
                <p className="text-xs text-[#94A3B8]">
                  Click any broadcast application below to toggle Tier 1 tunneling live without
                  restarting the encoder.
                </p>
                <span className="font-mono text-xs text-[#CBD5E1] tabular-nums">
                  {tunneledCount} tunneled · 1 hard-excluded local audio
                </span>
              </div>
              <div className="divide-y divide-[#262E3B] border border-[#262E3B] bg-[#151A22]">
                {apps.map((app) => (
                  <div
                    key={app.exe}
                    className="flex flex-wrap items-center justify-between gap-4 px-5 py-3.5"
                  >
                    <div>
                      <p className="text-sm font-semibold text-[#FFFFFF]">{app.name}</p>
                      <p className="mt-0.5 text-xs text-[#94A3B8]">
                        <span className="font-mono">{app.exe}</span> · {app.role}
                      </p>
                    </div>
                    {app.lockedLocal ? (
                      <span className="font-mono text-xs text-[#34D399] whitespace-nowrap">
                        Local LAN Locked
                      </span>
                    ) : (
                      <button
                        type="button"
                        onClick={() => toggleApp(app.exe)}
                        className={`px-3.5 py-1.5 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                          app.tunneled
                            ? 'bg-[#1D4ED8] text-[#FFFFFF]'
                            : 'border border-[#334155] bg-[#12161C] text-[#CBD5E1] hover:border-[#64748B]'
                        }`}
                      >
                        {app.tunneled ? 'Tier 1 Tunneled' : 'Bypassed (Native)'}
                      </button>
                    )}
                  </div>
                ))}
              </div>
            </div>
          )}

          {activeTab === 'relay' && (
            <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
              <div className="lg:col-span-7 border border-[#262E3B] bg-[#151A22] p-5">
                <p className="text-xs text-[#94A3B8]">Authenticated Remote Admin RPC</p>
                <p className="mt-1 font-serif text-lg font-semibold text-[#FFFFFF]">
                  Outbound Forwarder Targets
                </p>
                <div className="mt-4 divide-y divide-[#262E3B] border-t border-[#262E3B] text-xs">
                  <div className="flex items-center justify-between gap-4 py-3">
                    <div>
                      <p className="font-semibold text-[#FFFFFF]">Stream #1 · Castr Primary SRT</p>
                      <p className="mt-0.5 font-mono text-[#94A3B8]">udp -&gt; ingest.castr.io:9000</p>
                    </div>
                    <span className="font-mono text-[#34D399]">Forwarding</span>
                  </div>
                  <div className="flex items-center justify-between gap-4 py-3">
                    <div>
                      <p className="font-semibold text-[#FFFFFF]">Stream #2 · Castr Vertical RTMP</p>
                      <p className="mt-0.5 font-mono text-[#94A3B8]">tcp -&gt; live.castr.io:1935</p>
                    </div>
                    <span className="font-mono text-[#34D399]">Connected</span>
                  </div>
                  <div className="flex items-center justify-between gap-4 py-3">
                    <div>
                      <p className="font-semibold text-[#FFFFFF]">Stream #3 · Mixlr Radio Ingest</p>
                      <p className="mt-0.5 font-mono text-[#94A3B8]">tcp -&gt; audio-ingest.mixlr.com:1935</p>
                    </div>
                    <span className="font-mono text-[#34D399]">Connected</span>
                  </div>
                </div>
              </div>

              <div className="lg:col-span-5 border border-[#262E3B] bg-[#151A22] p-5 flex flex-col justify-between">
                <div>
                  <p className="text-xs text-[#94A3B8]">Live Reorder Buffer Tuning</p>
                  <p className="mt-1 font-serif text-lg font-semibold text-[#FFFFFF]">
                    Max Jitter Delay: <span className="font-mono tabular-nums">{jitterMs} ms</span>
                  </p>
                  <p className="mt-2 text-xs leading-relaxed text-[#94A3B8]">
                    Adjust how long the cloud relay holds out-of-order packets before forwarding to
                    Castr. Applied live over UDP Admin RPC and persisted to disk.
                  </p>
                  <div className="mt-5 flex flex-wrap gap-2">
                    {[30, 60, 90, 120].map((val) => (
                      <button
                        key={val}
                        type="button"
                        onClick={() => setJitterMs(val)}
                        className={`px-3.5 py-1.5 font-mono text-xs tabular-nums transition-colors cursor-pointer ${
                          jitterMs === val
                            ? 'bg-[#1D4ED8] text-[#FFFFFF]'
                            : 'border border-[#334155] bg-[#12161C] text-[#CBD5E1] hover:border-[#64748B]'
                        }`}
                      >
                        {val} ms
                      </button>
                    ))}
                  </div>
                </div>
                <p className="mt-5 border-t border-[#262E3B] pt-3 font-mono text-[11px] text-[#94A3B8]">
                  Hot-reloads via disk watcher, SIGHUP, Windows SCM, or desktop RPC.
                </p>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
