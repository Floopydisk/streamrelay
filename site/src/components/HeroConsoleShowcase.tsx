import { useEffect, useRef, useState } from 'react';
import {
  Activity,
  AlertTriangle,
  ArrowRight,
  Check,
  Copy,
  Loader2,
  RefreshCw,
  ShieldCheck,
  X,
} from 'lucide-react';
import { CURRENT_VERSION, DEPLOYMENT_TARGETS } from '../data/streamBondData';

type PreviewTab = 'dashboard' | 'apps' | 'relay';
type ActionStatus = 'idle' | 'in-progress' | 'completed';

interface ActionFeedbackState {
  id: string;
  status: ActionStatus;
  message: string;
}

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

function SignalBars({ level, tone }: { level: number; tone: 'healthy' | 'degraded' }) {
  const activeColor = tone === 'healthy' ? 'bg-[#34D399]' : 'bg-[#F59E0B]';
  const heights = ['h-1.5', 'h-2', 'h-2.5', 'h-3', 'h-3.5'];
  return (
    <span className="inline-flex items-end gap-0.5" aria-hidden="true">
      {heights.map((heightClass, idx) => (
        <span
          key={heightClass}
          className={`w-1 transition-colors duration-300 ${heightClass} ${
            idx < level ? activeColor : 'bg-[#2C3545]'
          }`}
        />
      ))}
    </span>
  );
}

export function HeroConsoleShowcase() {
  const [quickPlatformId, setQuickPlatformId] = useState(DEPLOYMENT_TARGETS[0].id);
  const [copiedQuick, setCopiedQuick] = useState(false);

  const [activeTab, setActiveTab] = useState<PreviewTab>('dashboard');
  const [primaryWan, setPrimaryWan] = useState<'wan1' | 'wan2'>('wan1');
  const [wan1Degraded, setWan1Degraded] = useState(false);
  const [apps, setApps] = useState<DemoApp[]>(INITIAL_APPS);
  const [jitterMs, setJitterMs] = useState<number>(60);
  const [configRev, setConfigRev] = useState<number>(14);

  // Dynamic live telemetry pulse
  const [tick, setTick] = useState(0);

  // Action state machine (matches the Windows Slint desktop console)
  const [action, setAction] = useState<ActionFeedbackState>({
    id: '',
    status: 'idle',
    message: '',
  });
  const [pendingTarget, setPendingTarget] = useState<string | null>(null);
  const timersRef = useRef<number[]>([]);

  useEffect(() => {
    const interval = window.setInterval(() => {
      setTick((t) => t + 1);
    }, 1800);
    return () => {
      window.clearInterval(interval);
      timersRef.current.forEach((id) => window.clearTimeout(id));
    };
  }, []);

  const clearPendingTimers = () => {
    timersRef.current.forEach((id) => window.clearTimeout(id));
    timersRef.current = [];
  };

  const runStatefulAction = (
    id: string,
    inProgressMsg: string,
    durationMs: number,
    onCommit: () => string
  ) => {
    clearPendingTimers();
    setPendingTarget(id);
    setAction({
      id,
      status: 'in-progress',
      message: inProgressMsg,
    });

    const commitTimer = window.setTimeout(() => {
      const completedMsg = onCommit();
      setConfigRev((r) => r + 1);
      setPendingTarget(null);
      setAction({
        id,
        status: 'completed',
        message: completedMsg,
      });

      const autoClearTimer = window.setTimeout(() => {
        setAction((curr) =>
          curr.id === id && curr.status === 'completed'
            ? { id: '', status: 'idle', message: '' }
            : curr
        );
      }, 4200);
      timersRef.current.push(autoClearTimer);
    }, durationMs);

    timersRef.current.push(commitTimer);
  };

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

  const handleSwitchPrimary = (targetWan: 'wan1' | 'wan2') => {
    if (primaryWan === targetWan || action.status === 'in-progress') return;
    const label = targetWan === 'wan1' ? 'WAN 1 (Fiber)' : 'WAN 2 (Backup ISP)';
    runStatefulAction(
      `primary-${targetWan}`,
      `Reconciling Tier 1 sockets to ${label}...`,
      380,
      () => {
        setPrimaryWan(targetWan);
        return `Primary switched to ${label} live · 0 dropped frames`;
      }
    );
  };

  const handleSimulateFailover = () => {
    if (action.status === 'in-progress') return;
    if (!wan1Degraded) {
      runStatefulAction(
        'failover-test',
        'WAN 1 probe loss detected (4.8%) — shifting Tier 1 broadcast to WAN 2...',
        520,
        () => {
          setWan1Degraded(true);
          setPrimaryWan('wan2');
          return 'Failover complete: WAN 2 carrying 14.8 Mbps · Castr session uninterrupted';
        }
      );
    } else {
      runStatefulAction(
        'failover-restore',
        'Verifying WAN 1 stability window (hysteresis check)...',
        460,
        () => {
          setWan1Degraded(false);
          setPrimaryWan('wan1');
          return 'WAN 1 recovered cleanly · Primary path restored with zero stream drop';
        }
      );
    }
  };

  const handleToggleApp = (app: DemoApp) => {
    if (app.lockedLocal || action.status === 'in-progress') return;
    const nextState = !app.tunneled;
    runStatefulAction(
      `app-${app.exe}`,
      `Applying ${nextState ? 'Tier 1 tunnel' : 'native bypass'} rule for ${app.exe}...`,
      300,
      () => {
        setApps((prev) =>
          prev.map((item) =>
            item.exe === app.exe ? { ...item, tunneled: nextState } : item
          )
        );
        return `${app.exe} updated to ${nextState ? 'Tier 1 Tunneled' : 'Bypassed'} live without encoder restart`;
      }
    );
  };

  const handleSetJitter = (val: number) => {
    if (jitterMs === val || action.status === 'in-progress') return;
    runStatefulAction(
      `jitter-${val}`,
      `Pushing ${val} ms reorder buffer to cloud relay over UDP Admin RPC...`,
      380,
      () => {
        setJitterMs(val);
        return `Relay reorder window synced to ${val} ms and persisted`;
      }
    );
  };

  const handleSyncRelay = () => {
    if (action.status === 'in-progress') return;
    runStatefulAction(
      'sync-relay',
      'Querying remote relay status & forwarder table via Admin RPC...',
      420,
      () => 'Relay status synchronized · 3 active forwarders · Auth token verified'
    );
  };

  const tunneledCount = apps.filter((a) => a.tunneled).length;
  const rttDelta = [0, 1, -1, 1, 0, -1][tick % 6];
  const kbpsDelta = [0, 0.2, -0.1, 0.3, -0.2, 0.1][tick % 6];

  const wan1Rtt = wan1Degraded ? 142 + rttDelta * 4 : 18 + rttDelta;
  const wan2Rtt = 24 - rttDelta;
  const wan1Loss = wan1Degraded ? '4.8%' : '0.0%';
  const wan2Loss = '0.1%';
  const wan1Upload = wan1Degraded
    ? '0.4 Mbps'
    : primaryWan === 'wan1'
      ? `${(14.8 + kbpsDelta).toFixed(1)} Mbps`
      : `${(2.1 + Math.abs(kbpsDelta)).toFixed(1)} Mbps`;
  const wan2Upload =
    primaryWan === 'wan2'
      ? `${(14.8 + kbpsDelta).toFixed(1)} Mbps`
      : `${(2.1 + Math.abs(kbpsDelta)).toFixed(1)} Mbps`;

  const wan1MeterPct = wan1Degraded ? 8 : primaryWan === 'wan1' ? 78 : 18;
  const wan2MeterPct = primaryWan === 'wan2' ? 78 : 18;
  const isBusy = action.status === 'in-progress';

  return (
    <div className="space-y-8">
      {/* One-Line Quick-Install Command Bar */}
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
            className={`inline-flex items-center gap-1.5 border px-3 py-1.5 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
              copiedQuick
                ? 'border-[#10B981] bg-[#064E3B] text-[#ECFDF5]'
                : 'border-[#2D3542] bg-[#1A2029] text-[#F8F9FA] hover:border-[#64748B]'
            }`}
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
        <div className="relative border-b border-[#242B36] bg-[#171C24] px-5 py-3">
          <div className="flex flex-wrap items-center justify-between gap-4">
            <div className="flex items-center gap-3.5">
              <span className="font-serif text-sm font-semibold text-[#FFFFFF] whitespace-nowrap">
                Stream.Bond Console
              </span>
              <span className="inline-flex items-center gap-1.5 border border-[#263040] bg-[#12161C] px-2 py-0.5 font-mono text-[11px] text-[#CBD5E1] tabular-nums">
                <span
                  className={`h-1.5 w-1.5 ${
                    isBusy ? 'bg-[#60A5FA] animate-pulse' : 'bg-[#34D399]'
                  }`}
                  aria-hidden="true"
                />
                {isBusy ? 'Applying...' : `Connected · Rev #${configRev}`}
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

          {/* Indeterminate hairline activity bar when an action is in progress */}
          <div className="absolute inset-x-0 bottom-0 h-[2px] overflow-hidden bg-transparent">
            {isBusy && (
              <div className="h-full w-1/3 bg-[#3B82F6] animate-[pulse_0.9s_ease-in-out_infinite] translate-x-full transition-transform duration-500" />
            )}
          </div>
        </div>

        {/* Live Action Feedback Banner (matches desktop FluentActionBanner) */}
        {action.status !== 'idle' && (
          <div
            role="status"
            aria-live="polite"
            className={`flex items-center justify-between gap-3 border-b px-5 py-2.5 text-xs transition-colors ${
              action.status === 'in-progress'
                ? 'border-[#1E3A8A] bg-[#13203B] text-[#DBEAFE]'
                : 'border-[#065F46] bg-[#0B2922] text-[#D1FAE5]'
            }`}
          >
            <div className="flex items-center gap-2.5 min-w-0">
              {action.status === 'in-progress' ? (
                <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-[#60A5FA]" aria-hidden="true" />
              ) : (
                <Check className="h-3.5 w-3.5 shrink-0 text-[#34D399]" aria-hidden="true" />
              )}
              <span className="font-mono text-[11px] uppercase tracking-wider shrink-0 opacity-80">
                {action.status === 'in-progress' ? 'In Progress' : 'Completed'}
              </span>
              <span className="truncate font-medium">{action.message}</span>
            </div>
            <button
              type="button"
              onClick={() => setAction({ id: '', status: 'idle', message: '' })}
              aria-label="Dismiss status message"
              className="p-0.5 text-current opacity-70 hover:opacity-100 cursor-pointer shrink-0"
            >
              <X className="h-3.5 w-3.5" aria-hidden="true" />
            </button>
          </div>
        )}

        {/* Interactive Body */}
        <div className="p-6 lg:p-8 space-y-6">
          {activeTab === 'dashboard' && (
            <>
              {/* Live Broadcast Routing Pipeline Strip */}
              <div className="border border-[#262E3B] bg-[#151A22] px-4 py-3 flex flex-wrap items-center justify-between gap-3">
                <div className="flex flex-wrap items-center gap-2.5 text-xs">
                  <span className="inline-flex items-center gap-1.5 font-mono text-[#E2E8F0]">
                    <Activity className="h-3.5 w-3.5 text-[#3B82F6]" aria-hidden="true" />
                    <span>{tunneledCount} Tier 1 Encoders</span>
                  </span>
                  <ArrowRight className="h-3.5 w-3.5 text-[#64748B]" aria-hidden="true" />
                  <span className="border border-[#2D3B52] bg-[#182235] px-2 py-0.5 font-mono text-[#93C5FD]">
                    {primaryWan === 'wan1' ? 'WAN 1 · Fiber' : 'WAN 2 · Backup ISP'}
                  </span>
                  <ArrowRight className="h-3.5 w-3.5 text-[#64748B]" aria-hidden="true" />
                  <span className="font-mono text-[#E2E8F0]">
                    relay.studio:41000 <span className="text-[#94A3B8]">({jitterMs} ms)</span>
                  </span>
                  <ArrowRight className="h-3.5 w-3.5 text-[#64748B]" aria-hidden="true" />
                  <span className="inline-flex items-center gap-1 font-mono text-[#34D399]">
                    <ShieldCheck className="h-3.5 w-3.5" aria-hidden="true" />
                    Castr SRT · On Air
                  </span>
                </div>

                <button
                  type="button"
                  onClick={handleSimulateFailover}
                  disabled={isBusy}
                  className={`inline-flex items-center gap-1.5 border px-3 py-1.5 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer disabled:opacity-60 ${
                    wan1Degraded
                      ? 'border-[#047857] bg-[#0B2922] text-[#A7F3D0] hover:border-[#10B981]'
                      : 'border-[#78350F] bg-[#241A10] text-[#FDE68A] hover:border-[#D97706]'
                  }`}
                >
                  {pendingTarget === 'failover-test' || pendingTarget === 'failover-restore' ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                  ) : (
                    <AlertTriangle className="h-3.5 w-3.5" aria-hidden="true" />
                  )}
                  <span>
                    {wan1Degraded ? 'Restore WAN 1 Fiber' : 'Simulate WAN 1 Drop'}
                  </span>
                </button>
              </div>

              <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
                <div className="lg:col-span-8 grid grid-cols-1 gap-4 sm:grid-cols-2">
                  {/* WAN 1 Card */}
                  <div
                    className={`border border-l-[3px] p-5 flex flex-col justify-between transition-colors ${
                      wan1Degraded
                        ? 'border-[#78350F] border-l-[#F59E0B] bg-[#1B1713]'
                        : primaryWan === 'wan1'
                          ? 'border-[#334E7B] border-l-[#3B82F6] bg-[#181E27]'
                          : 'border-[#262E3B] border-l-[#34D399] bg-[#151A22]'
                    }`}
                  >
                    <div>
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-sm font-semibold text-[#FFFFFF]">
                          WAN 1 · Fiber Primary
                        </span>
                        <div className="flex items-center gap-2">
                          <SignalBars
                            level={wan1Degraded ? 2 : 5}
                            tone={wan1Degraded ? 'degraded' : 'healthy'}
                          />
                          <span
                            className={`font-mono text-xs ${
                              wan1Degraded ? 'text-[#FBBF24]' : 'text-[#34D399]'
                            }`}
                          >
                            {wan1Degraded ? 'Degraded' : 'Healthy'}
                          </span>
                        </div>
                      </div>
                      <p className="mt-1 font-mono text-xs text-[#94A3B8]">
                        192.168.1.42 ·{' '}
                        {wan1Degraded
                          ? 'Holding for Hysteresis'
                          : primaryWan === 'wan1'
                            ? 'Primary (Tier 1 Streams)'
                            : 'Secondary (Standby)'}
                      </p>
                      <div className="mt-4 grid grid-cols-3 gap-3 border-t border-[#262E3B] pt-3 font-mono text-xs tabular-nums">
                        <div>
                          <span className="block text-[11px] text-[#94A3B8]">RTT</span>
                          <span className={wan1Degraded ? 'text-[#FBBF24]' : 'text-[#FFFFFF]'}>
                            {wan1Rtt} ms
                          </span>
                        </div>
                        <div>
                          <span className="block text-[11px] text-[#94A3B8]">Loss</span>
                          <span className={wan1Degraded ? 'text-[#FBBF24]' : 'text-[#FFFFFF]'}>
                            {wan1Loss}
                          </span>
                        </div>
                        <div>
                          <span className="block text-[11px] text-[#94A3B8]">Upload</span>
                          <span className="text-[#FFFFFF]">{wan1Upload}</span>
                        </div>
                      </div>
                      {/* Live throughput meter */}
                      <div className="mt-3.5 h-1 w-full bg-[#242C39] overflow-hidden">
                        <div
                          className={`h-full transition-all duration-500 ${
                            wan1Degraded ? 'bg-[#F59E0B]' : 'bg-[#3B82F6]'
                          }`}
                          style={{ width: `${wan1MeterPct}%` }}
                        />
                      </div>
                    </div>
                    <div className="mt-5">
                      <button
                        type="button"
                        onClick={() => handleSwitchPrimary('wan1')}
                        disabled={primaryWan === 'wan1' || wan1Degraded || isBusy}
                        className={`w-full inline-flex items-center justify-center gap-2 px-3.5 py-2 text-xs font-medium transition-colors whitespace-nowrap ${
                          primaryWan === 'wan1'
                            ? 'bg-[#1D4ED8] text-[#FFFFFF] cursor-default'
                            : wan1Degraded
                              ? 'border border-[#4B3621] bg-[#161310] text-[#94A3B8] cursor-not-allowed'
                              : 'border border-[#334155] bg-[#12161C] text-[#E2E8F0] hover:border-[#64748B] cursor-pointer disabled:opacity-60'
                        }`}
                      >
                        {pendingTarget === 'primary-wan1' ? (
                          <>
                            <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                            <span>Switching to WAN 1...</span>
                          </>
                        ) : primaryWan === 'wan1' ? (
                          <>
                            <Check className="h-3.5 w-3.5" aria-hidden="true" />
                            <span>Assigned as Primary ISP</span>
                          </>
                        ) : wan1Degraded ? (
                          <span>Degraded (Auto-Avoided)</span>
                        ) : (
                          <span>Switch Primary to WAN 1</span>
                        )}
                      </button>
                    </div>
                  </div>

                  {/* WAN 2 Card */}
                  <div
                    className={`border border-l-[3px] p-5 flex flex-col justify-between transition-colors ${
                      primaryWan === 'wan2'
                        ? 'border-[#334E7B] border-l-[#3B82F6] bg-[#181E27]'
                        : 'border-[#262E3B] border-l-[#34D399] bg-[#151A22]'
                    }`}
                  >
                    <div>
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-sm font-semibold text-[#FFFFFF]">
                          WAN 2 · Backup ISP
                        </span>
                        <div className="flex items-center gap-2">
                          <SignalBars level={4} tone="healthy" />
                          <span className="font-mono text-xs text-[#34D399]">Healthy</span>
                        </div>
                      </div>
                      <p className="mt-1 font-mono text-xs text-[#94A3B8]">
                        10.20.4.18 ·{' '}
                        {primaryWan === 'wan2'
                          ? 'Primary (Tier 1 Streams)'
                          : 'Secondary (Background)'}
                      </p>
                      <div className="mt-4 grid grid-cols-3 gap-3 border-t border-[#262E3B] pt-3 font-mono text-xs tabular-nums">
                        <div>
                          <span className="block text-[11px] text-[#94A3B8]">RTT</span>
                          <span className="text-[#FFFFFF]">{wan2Rtt} ms</span>
                        </div>
                        <div>
                          <span className="block text-[11px] text-[#94A3B8]">Loss</span>
                          <span className="text-[#FFFFFF]">{wan2Loss}</span>
                        </div>
                        <div>
                          <span className="block text-[11px] text-[#94A3B8]">Upload</span>
                          <span className="text-[#FFFFFF]">{wan2Upload}</span>
                        </div>
                      </div>
                      {/* Live throughput meter */}
                      <div className="mt-3.5 h-1 w-full bg-[#242C39] overflow-hidden">
                        <div
                          className="h-full bg-[#3B82F6] transition-all duration-500"
                          style={{ width: `${wan2MeterPct}%` }}
                        />
                      </div>
                    </div>
                    <div className="mt-5">
                      <button
                        type="button"
                        onClick={() => handleSwitchPrimary('wan2')}
                        disabled={primaryWan === 'wan2' || isBusy}
                        className={`w-full inline-flex items-center justify-center gap-2 px-3.5 py-2 text-xs font-medium transition-colors whitespace-nowrap ${
                          primaryWan === 'wan2'
                            ? 'bg-[#1D4ED8] text-[#FFFFFF] cursor-default'
                            : 'border border-[#334155] bg-[#12161C] text-[#E2E8F0] hover:border-[#64748B] cursor-pointer disabled:opacity-60'
                        }`}
                      >
                        {pendingTarget === 'primary-wan2' ? (
                          <>
                            <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                            <span>Switching to WAN 2...</span>
                          </>
                        ) : primaryWan === 'wan2' ? (
                          <>
                            <Check className="h-3.5 w-3.5" aria-hidden="true" />
                            <span>Assigned as Primary ISP</span>
                          </>
                        ) : (
                          <span>Switch Primary to WAN 2</span>
                        )}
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
                    Switch Primary ISP or simulate a WAN 1 drop to see live stateful transitions
                    without interrupting upstream Castr sessions.
                  </p>
                </div>
              </div>
            </>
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
                {apps.map((app) => {
                  const rowBusy = pendingTarget === `app-${app.exe}`;
                  return (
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
                          onClick={() => handleToggleApp(app)}
                          disabled={isBusy}
                          className={`inline-flex items-center gap-1.5 px-3.5 py-1.5 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer disabled:opacity-70 ${
                            app.tunneled
                              ? 'bg-[#1D4ED8] text-[#FFFFFF] hover:bg-[#1E40AF]'
                              : 'border border-[#334155] bg-[#12161C] text-[#CBD5E1] hover:border-[#64748B]'
                          }`}
                        >
                          {rowBusy ? (
                            <>
                              <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                              <span>Applying...</span>
                            </>
                          ) : app.tunneled ? (
                            <>
                              <Check className="h-3.5 w-3.5" aria-hidden="true" />
                              <span>Tier 1 Tunneled</span>
                            </>
                          ) : (
                            <span>Bypassed (Native)</span>
                          )}
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          )}

          {activeTab === 'relay' && (
            <div className="grid grid-cols-1 gap-6 lg:grid-cols-12">
              <div className="lg:col-span-7 border border-[#262E3B] bg-[#151A22] p-5">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div>
                    <p className="text-xs text-[#94A3B8]">Authenticated Remote Admin RPC</p>
                    <p className="mt-1 font-serif text-lg font-semibold text-[#FFFFFF]">
                      Outbound Forwarder Targets
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={handleSyncRelay}
                    disabled={isBusy}
                    className="inline-flex items-center gap-1.5 border border-[#334155] bg-[#12161C] px-3 py-1.5 text-xs font-medium text-[#E2E8F0] hover:border-[#64748B] transition-colors cursor-pointer disabled:opacity-60"
                  >
                    {pendingTarget === 'sync-relay' ? (
                      <>
                        <Loader2 className="h-3.5 w-3.5 animate-spin text-[#60A5FA]" aria-hidden="true" />
                        <span>Syncing...</span>
                      </>
                    ) : (
                      <>
                        <RefreshCw className="h-3.5 w-3.5 text-[#94A3B8]" aria-hidden="true" />
                        <span>Sync Relay</span>
                      </>
                    )}
                  </button>
                </div>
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
                    {[30, 60, 90, 120].map((val) => {
                      const valBusy = pendingTarget === `jitter-${val}`;
                      return (
                        <button
                          key={val}
                          type="button"
                          onClick={() => handleSetJitter(val)}
                          disabled={isBusy}
                          className={`inline-flex items-center gap-1.5 px-3.5 py-1.5 font-mono text-xs tabular-nums transition-colors cursor-pointer disabled:opacity-70 ${
                            jitterMs === val
                              ? 'bg-[#1D4ED8] text-[#FFFFFF]'
                              : 'border border-[#334155] bg-[#12161C] text-[#CBD5E1] hover:border-[#64748B]'
                          }`}
                        >
                          {valBusy && <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />}
                          <span>{val} ms</span>
                        </button>
                      );
                    })}
                  </div>
                </div>
                <p className="mt-5 border-t border-[#262E3B] pt-3 font-mono text-[11px] text-[#94A3B8]">
                  Configure relay auth via STREAM_BOND_AUTH_TOKEN env var or Admin RPC.
                </p>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
