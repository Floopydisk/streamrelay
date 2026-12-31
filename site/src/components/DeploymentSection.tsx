import { useEffect, useRef, useState } from 'react';
import { Check, Copy, KeyRound, Loader2, RefreshCw } from 'lucide-react';
import { DEPLOYMENT_TARGETS, SAFEGUARDS } from '../data/streamBondData';
import { MediaFrame } from './MediaFrame';

type TokenMode = 'custom' | 'auto';
type GenerateStatus = 'idle' | 'generating' | 'done';

function createHexToken(bytes = 16): string {
  const buf = new Uint8Array(bytes);
  if (typeof window !== 'undefined' && window.crypto?.getRandomValues) {
    window.crypto.getRandomValues(buf);
  } else {
    for (let i = 0; i < buf.length; i += 1) {
      buf[i] = Math.floor(Math.random() * 256);
    }
  }
  return Array.from(buf, (b) => b.toString(16).padStart(2, '0')).join('');
}

export function DeploymentSection() {
  const [activeId, setActiveId] = useState(DEPLOYMENT_TARGETS[0].id);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // Interactive Docker / Coolify env-var token configurator
  const [tokenMode, setTokenMode] = useState<TokenMode>('custom');
  const [customToken, setCustomToken] = useState<string>(() => createHexToken(16));
  const [generateStatus, setGenerateStatus] = useState<GenerateStatus>('idle');
  const timersRef = useRef<number[]>([]);

  useEffect(() => {
    return () => {
      timersRef.current.forEach((id) => window.clearTimeout(id));
    };
  }, []);

  const scheduleTimer = (fn: () => void, ms: number) => {
    const id = window.setTimeout(fn, ms);
    timersRef.current.push(id);
    return id;
  };

  const activeTarget =
    DEPLOYMENT_TARGETS.find((t) => t.id === activeId) ?? DEPLOYMENT_TARGETS[0];

  const resolvedToken = tokenMode === 'auto' ? 'auto' : customToken.trim() || 'auto';

  const dockerInstallCommand = `docker run -d \\
  --name stream-bond-relay \\
  --restart unless-stopped \\
  -p 41000:41000/udp \\
  -p 41001:41001/tcp \\
  -e STREAM_BOND_AUTH_TOKEN="${resolvedToken}" \\
  -e STREAM_BOND_BIND_ADDR="0.0.0.0:41000" \\
  -e STREAM_BOND_HEALTH_ADDR="0.0.0.0:41001" \\
  ghcr.io/floopydisk/stream-bond-relay:latest`;

  const dockerEnvBlock = `# Paste into Coolify, Portainer, Railway, or .env (zero shell/file access required)
STREAM_BOND_AUTH_TOKEN=${resolvedToken}
STREAM_BOND_BIND_ADDR=0.0.0.0:41000
STREAM_BOND_HEALTH_ADDR=0.0.0.0:41001
STREAM_BOND_MAX_JITTER_MS=60`;

  const activeInstallCommand =
    activeTarget.id === 'docker' ? dockerInstallCommand : activeTarget.installCommand;
  const activeSecondaryLabel =
    activeTarget.id === 'docker'
      ? 'PaaS Environment Variables (Coolify / Portainer / Railway)'
      : activeTarget.reloadLabel;
  const activeSecondaryCommand =
    activeTarget.id === 'docker' ? dockerEnvBlock : activeTarget.reloadCommand;

  const handleCopy = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      scheduleTimer(() => {
        setCopiedKey((current) => (current === key ? null : current));
      }, 1800);
    } catch {
      setCopiedKey(null);
    }
  };

  const handleGenerateToken = () => {
    if (generateStatus === 'generating') return;
    setTokenMode('custom');
    setGenerateStatus('generating');
    scheduleTimer(() => {
      setCustomToken(createHexToken(16));
      setGenerateStatus('done');
      scheduleTimer(() => {
        setGenerateStatus('idle');
      }, 1800);
    }, 220);
  };

  return (
    <div className="space-y-16">
      {/* Platform Selector + Commands */}
      <div className="border border-[#DDE1E7] bg-[#FFFFFF]">
        <div className="border-b border-[#DDE1E7] p-4 sm:p-6">
          <div
            role="tablist"
            aria-label="Deployment platform"
            className="flex flex-wrap gap-1 border border-[#DDE1E7] bg-[#F1F3F6] p-1 w-fit max-w-full"
          >
            {DEPLOYMENT_TARGETS.map((target) => {
              const selected = target.id === activeTarget.id;
              return (
                <button
                  key={target.id}
                  role="tab"
                  type="button"
                  aria-selected={selected}
                  onClick={() => setActiveId(target.id)}
                  className={`px-4 py-2 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                    selected
                      ? 'bg-[#FFFFFF] text-[#111418] border border-[#DDE1E7]'
                      : 'text-[#4A525D] hover:text-[#111418] border border-transparent'
                  }`}
                >
                  {target.label}
                </button>
              );
            })}
          </div>
        </div>

        <div className="grid grid-cols-1 lg:grid-cols-12">
          {/* Left Explanation */}
          <div className="lg:col-span-5 p-6 lg:p-8 border-b lg:border-b-0 lg:border-r border-[#DDE1E7] flex flex-col justify-between">
            <div>
              <p className="text-xs text-[#687280]">{activeTarget.platformNote}</p>
              <h3 className="mt-2 font-serif text-2xl font-semibold text-[#111418]">
                {activeTarget.label}
              </h3>
              <p className="mt-3 text-sm leading-relaxed text-[#4A525D]">
                {activeTarget.summary}
              </p>

              <ul className="mt-6 space-y-2.5 border-t border-[#ECEFF3] pt-5 text-sm text-[#2F3640]">
                {activeTarget.highlights.map((item) => (
                  <li key={item} className="flex items-start gap-2.5">
                    <span className="mt-2 h-1 w-1 shrink-0 bg-[#1D4ED8]" aria-hidden="true" />
                    <span>{item}</span>
                  </li>
                ))}
              </ul>
            </div>

            <div className="mt-6 border-t border-[#ECEFF3] pt-4 text-xs text-[#687280]">
              Configuration:{' '}
              <span className="font-mono text-[#111418]">{activeTarget.configPath}</span>
            </div>
          </div>

          {/* Right Copyable Command Blocks */}
          <div className="lg:col-span-7 p-6 lg:p-8 space-y-6 bg-[#F8F9FA]">
            {activeTarget.id === 'docker' && (
              <div className="border border-[#DDE1E7] bg-[#FFFFFF] p-4 sm:p-5 space-y-4">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div className="flex items-center gap-2">
                    <KeyRound className="h-4 w-4 text-[#1D4ED8]" aria-hidden="true" />
                    <span className="text-xs font-semibold text-[#111418]">
                      Pre-Shared Auth Token Generator (Zero-Shell Setup)
                    </span>
                  </div>
                  <div
                    role="radiogroup"
                    aria-label="Container auth token mode"
                    className="flex border border-[#DDE1E7] bg-[#F1F3F6] p-0.5"
                  >
                    <button
                      type="button"
                      role="radio"
                      aria-checked={tokenMode === 'custom'}
                      onClick={() => setTokenMode('custom')}
                      className={`px-2.5 py-1 text-[11px] font-medium transition-colors cursor-pointer whitespace-nowrap ${
                        tokenMode === 'custom'
                          ? 'bg-[#FFFFFF] text-[#111418] border border-[#DDE1E7]'
                          : 'text-[#4A525D] hover:text-[#111418] border border-transparent'
                      }`}
                    >
                      Generate / Custom
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={tokenMode === 'auto'}
                      onClick={() => setTokenMode('auto')}
                      className={`px-2.5 py-1 text-[11px] font-medium transition-colors cursor-pointer whitespace-nowrap ${
                        tokenMode === 'auto'
                          ? 'bg-[#FFFFFF] text-[#111418] border border-[#DDE1E7]'
                          : 'text-[#4A525D] hover:text-[#111418] border border-transparent'
                      }`}
                    >
                      Auto in Logs (auto)
                    </button>
                  </div>
                </div>

                {tokenMode === 'custom' ? (
                  <div className="flex flex-col sm:flex-row gap-2">
                    <input
                      type="text"
                      value={customToken}
                      onChange={(e) => setCustomToken(e.target.value)}
                      aria-label="Pre-shared auth token"
                      spellCheck={false}
                      className="flex-1 min-w-0 border border-[#DDE1E7] bg-[#F8F9FA] px-3 py-2 font-mono text-xs text-[#111418] focus:border-[#1D4ED8] focus:bg-[#FFFFFF] focus:outline-none"
                    />
                    <div className="flex items-center gap-2 shrink-0">
                      <button
                        type="button"
                        onClick={handleGenerateToken}
                        disabled={generateStatus === 'generating'}
                        className={`inline-flex items-center gap-1.5 border px-3 py-2 text-xs font-medium transition-colors whitespace-nowrap cursor-pointer ${
                          generateStatus === 'done'
                            ? 'border-[#047857] bg-[#ECFDF5] text-[#047857]'
                            : 'border-[#DDE1E7] bg-[#FFFFFF] text-[#111418] hover:border-[#111418]'
                        } disabled:opacity-70`}
                      >
                        {generateStatus === 'generating' ? (
                          <>
                            <Loader2 className="h-3.5 w-3.5 animate-spin text-[#1D4ED8]" aria-hidden="true" />
                            <span>Generating...</span>
                          </>
                        ) : generateStatus === 'done' ? (
                          <>
                            <Check className="h-3.5 w-3.5 text-[#047857]" aria-hidden="true" />
                            <span>New Key Ready</span>
                          </>
                        ) : (
                          <>
                            <RefreshCw className="h-3.5 w-3.5 text-[#4A525D]" aria-hidden="true" />
                            <span>Regenerate</span>
                          </>
                        )}
                      </button>
                      <button
                        type="button"
                        onClick={() => handleCopy('docker-token', resolvedToken)}
                        className={`inline-flex items-center gap-1.5 border px-3 py-2 text-xs font-medium transition-colors whitespace-nowrap cursor-pointer ${
                          copiedKey === 'docker-token'
                            ? 'border-[#047857] bg-[#ECFDF5] text-[#047857]'
                            : 'border-[#1D4ED8] bg-[#1D4ED8] text-[#FFFFFF] hover:bg-[#1E40AF]'
                        }`}
                      >
                        {copiedKey === 'docker-token' ? (
                          <>
                            <Check className="h-3.5 w-3.5" aria-hidden="true" />
                            <span>Token Copied</span>
                          </>
                        ) : (
                          <>
                            <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                            <span>Copy Token</span>
                          </>
                        )}
                      </button>
                    </div>
                  </div>
                ) : (
                  <p className="border-l-2 border-[#1D4ED8] bg-[#F8F9FA] px-3 py-2 text-xs leading-relaxed text-[#4A525D]">
                    With <span className="font-mono text-[#111418]">STREAM_BOND_AUTH_TOKEN=auto</span>,
                    the container generates a fresh 32-character hex secret on boot and prints a
                    copyable banner straight to <span className="font-mono text-[#111418]">docker logs</span>{' '}
                    / your Coolify runtime logs.
                  </p>
                )}
              </div>
            )}

            <div>
              <div className="flex items-center justify-between gap-4 mb-2">
                <p className="text-xs font-medium text-[#4A525D]">{activeTarget.installLabel}</p>
                <button
                  type="button"
                  onClick={() => handleCopy(`${activeTarget.id}-install`, activeInstallCommand)}
                  className={`inline-flex items-center gap-1.5 border px-3 py-1.5 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                    copiedKey === `${activeTarget.id}-install`
                      ? 'border-[#047857] bg-[#ECFDF5] text-[#047857]'
                      : 'border-[#DDE1E7] bg-[#FFFFFF] text-[#111418] hover:border-[#111418]'
                  }`}
                >
                  {copiedKey === `${activeTarget.id}-install` ? (
                    <>
                      <Check className="h-3.5 w-3.5 text-[#047857]" aria-hidden="true" />
                      <span>Copied</span>
                    </>
                  ) : (
                    <>
                      <Copy className="h-3.5 w-3.5 text-[#4A525D]" aria-hidden="true" />
                      <span>Copy</span>
                    </>
                  )}
                </button>
              </div>
              <pre className="overflow-x-auto border border-[#DDE1E7] bg-[#111418] p-4 font-mono text-xs leading-relaxed text-[#E5E9F0]">
                <code>{activeInstallCommand}</code>
              </pre>
            </div>

            <div>
              <div className="flex items-center justify-between gap-4 mb-2">
                <p className="text-xs font-medium text-[#4A525D]">{activeSecondaryLabel}</p>
                <button
                  type="button"
                  onClick={() => handleCopy(`${activeTarget.id}-reload`, activeSecondaryCommand)}
                  className={`inline-flex items-center gap-1.5 border px-3 py-1.5 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                    copiedKey === `${activeTarget.id}-reload`
                      ? 'border-[#047857] bg-[#ECFDF5] text-[#047857]'
                      : 'border-[#DDE1E7] bg-[#FFFFFF] text-[#111418] hover:border-[#111418]'
                  }`}
                >
                  {copiedKey === `${activeTarget.id}-reload` ? (
                    <>
                      <Check className="h-3.5 w-3.5 text-[#047857]" aria-hidden="true" />
                      <span>Copied</span>
                    </>
                  ) : (
                    <>
                      <Copy className="h-3.5 w-3.5 text-[#4A525D]" aria-hidden="true" />
                      <span>Copy</span>
                    </>
                  )}
                </button>
              </div>
              <pre className="overflow-x-auto border border-[#DDE1E7] bg-[#111418] p-4 font-mono text-xs leading-relaxed text-[#E5E9F0]">
                <code>{activeSecondaryCommand}</code>
              </pre>
            </div>
          </div>
        </div>
      </div>

      {/* Editorial Relay Photograph + Operational Safeguards Matrix */}
      <div className="grid grid-cols-1 gap-8 lg:grid-cols-12 items-stretch">
        <div className="lg:col-span-5 flex flex-col">
          <MediaFrame
            src="/images/server_rack_relay.jpg"
            alt="Enterprise server rack bay with dressed slate and cobalt fiber patch cables"
            caption="Self-hosted relay topology runs headless on Linux (EC2 / OCI), Windows Server, or minimal distroless Docker containers."
            fallbackTitle="Self-Hosted Cloud Relay"
            fallbackSubtitle="Multi-path UDP ingress and single continuous SRT/RTMP forwarder"
            className="h-full"
          />
        </div>

        <div className="lg:col-span-7 border border-[#DDE1E7] bg-[#FFFFFF] p-6 lg:p-8 flex flex-col justify-between">
          <div>
            <p className="text-xs font-medium text-[#687280]">Operational Safeguards</p>
            <h3 className="mt-1 font-serif text-2xl font-semibold text-[#111418]">
              Engineered for real broadcast failure modes
            </h3>
          </div>

          <div className="mt-6 divide-y divide-[#ECEFF3] border-t border-[#ECEFF3]">
            {SAFEGUARDS.map((row) => (
              <div
                key={row.risk}
                className="py-4 grid grid-cols-1 gap-2 sm:grid-cols-12 sm:gap-4"
              >
                <div className="sm:col-span-4">
                  <p className="text-sm font-semibold text-[#111418]">{row.risk}</p>
                  <p className="mt-0.5 text-xs text-[#687280]">{row.layer}</p>
                </div>
                <p className="sm:col-span-8 text-sm leading-relaxed text-[#4A525D]">
                  {row.mitigation}
                </p>
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}
