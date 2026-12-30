import { useState } from 'react';
import { Check, Copy } from 'lucide-react';
import { DEPLOYMENT_TARGETS, SAFEGUARDS } from '../data/streamBondData';
import { MediaFrame } from './MediaFrame';

export function DeploymentSection() {
  const [activeId, setActiveId] = useState(DEPLOYMENT_TARGETS[0].id);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const activeTarget =
    DEPLOYMENT_TARGETS.find((t) => t.id === activeId) ?? DEPLOYMENT_TARGETS[0];

  const handleCopy = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => {
        setCopiedKey((current) => (current === key ? null : current));
      }, 1800);
    } catch {
      setCopiedKey(null);
    }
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
              Configuration file:{' '}
              <span className="font-mono text-[#111418]">{activeTarget.configPath}</span>
            </div>
          </div>

          {/* Right Copyable Command Blocks */}
          <div className="lg:col-span-7 p-6 lg:p-8 space-y-6 bg-[#F8F9FA]">
            <div>
              <div className="flex items-center justify-between gap-4 mb-2">
                <p className="text-xs font-medium text-[#4A525D]">{activeTarget.installLabel}</p>
                <button
                  type="button"
                  onClick={() => handleCopy(`${activeTarget.id}-install`, activeTarget.installCommand)}
                  className="inline-flex items-center gap-1.5 border border-[#DDE1E7] bg-[#FFFFFF] px-3 py-1.5 text-xs font-medium text-[#111418] hover:border-[#111418] transition-colors whitespace-nowrap shrink-0 cursor-pointer"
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
                <code>{activeTarget.installCommand}</code>
              </pre>
            </div>

            <div>
              <div className="flex items-center justify-between gap-4 mb-2">
                <p className="text-xs font-medium text-[#4A525D]">{activeTarget.reloadLabel}</p>
                <button
                  type="button"
                  onClick={() => handleCopy(`${activeTarget.id}-reload`, activeTarget.reloadCommand)}
                  className="inline-flex items-center gap-1.5 border border-[#DDE1E7] bg-[#FFFFFF] px-3 py-1.5 text-xs font-medium text-[#111418] hover:border-[#111418] transition-colors whitespace-nowrap shrink-0 cursor-pointer"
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
                <code>{activeTarget.reloadCommand}</code>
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
            caption="Self-hosted relay topology runs headless on Linux (EC2 / OCI), Windows Server, or minimal Docker containers."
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
