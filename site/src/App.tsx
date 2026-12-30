import { useState } from 'react';
import { ArrowUpRight, Check, Copy, Menu, X } from 'lucide-react';
import {
  CAPABILITIES,
  COMPARISON_ROWS,
  CURRENT_VERSION,
  HERO_FACTS,
  RELEASE_ARTIFACTS,
  RELEASES_URL,
  REPO_URL,
  VERSION_NUM,
  WORKSPACE_CRATES,
} from './data/streamBondData';
import { DeploymentSection } from './components/DeploymentSection';
import { FaqAccordion } from './components/FaqAccordion';
import { HeroConsoleShowcase } from './components/HeroConsoleShowcase';
import { MediaFrame } from './components/MediaFrame';
import { RoutingSimulator } from './components/RoutingSimulator';

const NAV_LINKS = [
  { href: '#capabilities', label: 'Features' },
  { href: '#routing', label: 'Routing' },
  { href: '#deployment', label: 'Deploy' },
  { href: '#faq', label: 'FAQ' },
  { href: '#download', label: 'Download' },
];

const VERIFY_CMD = `# Verify release integrity on Windows (PowerShell) or Linux
Get-FileHash StreamBond-Setup-${VERSION_NUM}-x64.exe -Algorithm SHA256
sha256sum -c SHA256SUMS`;

export function App() {
  const [mobileNavOpen, setMobileNavOpen] = useState(false);
  const [copiedVerify, setCopiedVerify] = useState(false);

  const handleCopyVerify = async () => {
    try {
      await navigator.clipboard.writeText(VERIFY_CMD);
      setCopiedVerify(true);
      window.setTimeout(() => setCopiedVerify(false), 1800);
    } catch {
      setCopiedVerify(false);
    }
  };

  return (
    <div className="min-h-screen bg-[#F8F9FA] text-[#111418]">
      {/* Top Bar Contract: 3 zones separated by gap-8 (Wordmark — 5 nav links — 1 primary CTA) */}
      <header className="sticky top-0 z-40 border-b border-[#DDE1E7] bg-[#FFFFFF]">
        <div className="mx-auto flex max-w-[1200px] items-center justify-between gap-8 px-6 py-3.5">
          <a
            href="#top"
            className="font-serif text-xl font-semibold tracking-tight text-[#111418] whitespace-nowrap shrink-0"
          >
            Stream.Bond
          </a>

          <nav
            aria-label="Primary navigation"
            className="hidden md:flex items-center gap-7 text-sm font-medium text-[#4A525D]"
          >
            {NAV_LINKS.map((link) => (
              <a
                key={link.href}
                href={link.href}
                className="transition-colors hover:text-[#111418] hover:underline underline-offset-4 whitespace-nowrap shrink-0"
              >
                {link.label}
              </a>
            ))}
          </nav>

          <div className="flex items-center gap-3 shrink-0">
            <a
              href="#download"
              className="hidden sm:inline-flex items-center justify-center bg-[#1D4ED8] px-4 py-2 text-xs font-semibold text-[#FFFFFF] transition-colors hover:bg-[#1E40AF] whitespace-nowrap shrink-0"
            >
              Get Stream.Bond
            </a>
            <button
              type="button"
              onClick={() => setMobileNavOpen((prev) => !prev)}
              aria-label={mobileNavOpen ? 'Close navigation menu' : 'Open navigation menu'}
              aria-expanded={mobileNavOpen}
              className="inline-flex md:hidden items-center justify-center border border-[#DDE1E7] p-2 text-[#111418] cursor-pointer"
            >
              {mobileNavOpen ? <X className="h-4 w-4" /> : <Menu className="h-4 w-4" />}
            </button>
          </div>
        </div>

        {mobileNavOpen && (
          <div className="border-t border-[#DDE1E7] bg-[#FFFFFF] px-6 py-4 md:hidden">
            <nav className="flex flex-col gap-3 text-sm font-medium text-[#2F3640]">
              {NAV_LINKS.map((link) => (
                <a
                  key={link.href}
                  href={link.href}
                  onClick={() => setMobileNavOpen(false)}
                  className="py-1 hover:text-[#1D4ED8]"
                >
                  {link.label}
                </a>
              ))}
              <a
                href="#download"
                onClick={() => setMobileNavOpen(false)}
                className="mt-2 inline-flex w-fit items-center justify-center bg-[#1D4ED8] px-4 py-2 text-xs font-semibold text-[#FFFFFF]"
              >
                Get Stream.Bond
              </a>
            </nav>
          </div>
        )}
      </header>

      <main id="top">
        {/* Section 1: Open-Source Self-Hosted SaaS Hero (Coolify-style Centered Proposition + Quick-Install Bar + Interactive Console Showcase) */}
        <section className="border-b border-[#DDE1E7] bg-[#FFFFFF]">
          <div className="mx-auto max-w-[1200px] px-6 pt-16 pb-20 lg:pt-24 lg:pb-24">
            <div className="mx-auto max-w-3xl text-center">
              <p className="text-xs font-medium text-[#687280]">
                Open-Source Rust Channel Bonding · {CURRENT_VERSION} · Windows, Linux &amp; Docker
              </p>
              <h1 className="mt-4 font-serif text-[clamp(2.35rem,4.6vw,3.85rem)] font-semibold leading-[1.1] tracking-tight text-[#111418]">
                Self-hosted multi-path stream bonding without vendor lock-in.
              </h1>
              <p className="mx-auto mt-6 max-w-[62ch] text-base leading-[1.68] text-[#4A525D]">
                An open-source alternative to paid cloud bonding subscriptions. Route vMix, OBS
                Studio, Mixlr, and SAM Broadcaster across independent ISPs to your own Linux,
                Windows Server, or Docker relay with zero-restart switching and hard Dante LAN
                isolation.
              </p>

              <div className="mt-8 flex flex-wrap items-center justify-center gap-5">
                <a
                  href="#download"
                  className="inline-flex items-center justify-center bg-[#1D4ED8] px-6 py-3 text-sm font-semibold text-[#FFFFFF] transition-colors hover:bg-[#1E40AF] whitespace-nowrap shrink-0"
                >
                  Download {CURRENT_VERSION}
                </a>
                <a
                  href={REPO_URL}
                  target="_blank"
                  rel="noreferrer"
                  className="inline-flex items-center gap-1.5 border border-[#DDE1E7] bg-[#F8F9FA] px-5 py-3 text-sm font-medium text-[#111418] transition-colors hover:border-[#111418] whitespace-nowrap shrink-0"
                >
                  <span>View Source on GitHub</span>
                  <ArrowUpRight className="h-4 w-4 text-[#4A525D]" aria-hidden="true" />
                </a>
              </div>
            </div>

            <div className="mt-12">
              <HeroConsoleShowcase />
            </div>

            {/* Full-Width 4-Column Proof Strip */}
            <div className="mt-12 grid grid-cols-1 gap-px bg-[#DDE1E7] border border-[#DDE1E7] sm:grid-cols-2 lg:grid-cols-4">
              {HERO_FACTS.map((fact) => (
                <div key={fact.label} className="bg-[#F8F9FA] p-5">
                  <p className="font-serif text-xl font-semibold text-[#111418] tabular-nums">
                    {fact.value}
                  </p>
                  <p className="mt-1 text-xs font-semibold text-[#2F3640]">{fact.label}</p>
                  <p className="mt-1.5 text-xs leading-relaxed text-[#687280]">{fact.note}</p>
                </div>
              ))}
            </div>
          </div>
        </section>

        {/* Section 2: Core Capabilities + Studio Context */}
        <section id="capabilities" className="border-b border-[#DDE1E7] bg-[#F8F9FA]">
          <div className="mx-auto max-w-[1200px] px-6 py-20 lg:py-24">
            <div className="grid grid-cols-1 gap-10 lg:grid-cols-12 items-stretch">
              <div className="lg:col-span-6 flex flex-col justify-center">
                <p className="text-xs font-medium text-[#687280]">Built for Production Rooms</p>
                <h2 className="mt-2 font-serif text-[clamp(1.75rem,3vw,2.5rem)] font-semibold leading-tight text-[#111418]">
                  Every control built for live on-air reliability
                </h2>
                <p className="mt-4 text-base leading-relaxed text-[#4A525D]">
                  Broadcast workstations cannot restart mid-service, Dante studio audio must never
                  cross a WAN tunnel, and backup ISPs must absorb link degradation before viewers
                  drop a frame. Stream.Bond solves those exact constraints natively in Rust.
                </p>
                <div className="mt-6 flex flex-wrap items-center gap-x-5 gap-y-2 text-xs font-medium text-[#4A525D]">
                  <span>vMix</span>
                  <span aria-hidden="true">·</span>
                  <span>OBS Studio</span>
                  <span aria-hidden="true">·</span>
                  <span>Mixlr</span>
                  <span aria-hidden="true">·</span>
                  <span>SAM Broadcaster</span>
                  <span aria-hidden="true">·</span>
                  <span>EasyWorship</span>
                  <span aria-hidden="true">·</span>
                  <span>Castr SRT / RTMP</span>
                </div>
              </div>

              <div className="lg:col-span-6 flex">
                <MediaFrame
                  src="/images/hero_broadcast_control.jpg"
                  alt="Broadcast engineering workstation with dual studio monitors, hardware audio console, and structured Ethernet switch cabling"
                  caption="Engineered for Windows broadcast desks running dual ISPs alongside local Dante audio networks."
                  fallbackTitle="Broadcast Control Desk"
                  fallbackSubtitle="Dual-ISP steering workstation with isolated studio audio"
                  className="w-full h-full"
                />
              </div>
            </div>

            <div className="mt-14 grid grid-cols-1 gap-6 lg:grid-cols-12">
              {CAPABILITIES.map((cap) => (
                <article
                  key={cap.number}
                  className={`border border-[#DDE1E7] bg-[#FFFFFF] p-7 flex flex-col justify-between ${
                    cap.span === 'wide' ? 'lg:col-span-7' : 'lg:col-span-5'
                  }`}
                >
                  <div>
                    <div className="flex items-baseline justify-between gap-4 border-b border-[#ECEFF3] pb-3">
                      <span className="font-mono text-xs text-[#687280]">{cap.category}</span>
                      <span className="font-serif text-sm font-semibold text-[#1D4ED8] tabular-nums">
                        {cap.number}
                      </span>
                    </div>
                    <h3 className="mt-4 font-serif text-xl font-semibold text-[#111418]">
                      {cap.title}
                    </h3>
                    <p className="mt-3 text-sm leading-relaxed text-[#2F3640]">{cap.summary}</p>
                  </div>
                  <p className="mt-5 border-t border-[#ECEFF3] pt-4 text-xs leading-relaxed text-[#687280]">
                    {cap.detail}
                  </p>
                </article>
              ))}
            </div>
          </div>
        </section>

        {/* Section 3: Self-Hosted Comparison Table (Why Stream.Bond vs. Paid Cloud Bonding) */}
        <section className="border-b border-[#DDE1E7] bg-[#FFFFFF]">
          <div className="mx-auto max-w-[1200px] px-6 py-20 lg:py-24">
            <div className="max-w-2xl">
              <p className="text-xs font-medium text-[#687280]">Self-Hosted Economics &amp; Control</p>
              <h2 className="mt-2 font-serif text-[clamp(1.75rem,3vw,2.5rem)] font-semibold leading-tight text-[#111418]">
                Own your relay path instead of renting metered bandwidth
              </h2>
            </div>

            <div className="mt-10 overflow-x-auto border border-[#DDE1E7]">
              <table className="w-full min-w-[680px] border-collapse text-left text-sm">
                <thead>
                  <tr className="border-b border-[#DDE1E7] bg-[#F1F3F6] text-xs font-semibold text-[#4A525D]">
                    <th className="px-6 py-4 w-[24%]">Capability</th>
                    <th className="px-6 py-4 w-[38%] text-[#111418]">Stream.Bond (Self-Hosted MIT)</th>
                    <th className="px-6 py-4 w-[38%]">Typical Paid Bonding Services</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-[#ECEFF3] bg-[#FFFFFF]">
                  {COMPARISON_ROWS.map((row) => (
                    <tr key={row.criterion}>
                      <td className="px-6 py-4 font-semibold text-[#111418] align-top">
                        {row.criterion}
                      </td>
                      <td className="px-6 py-4 text-[#111418] bg-[#F8F9FA] align-top leading-relaxed">
                        {row.streamBond}
                      </td>
                      <td className="px-6 py-4 text-[#687280] align-top leading-relaxed">
                        {row.commercial}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        </section>

        {/* Section 4: Interactive Steering & Protocol Explorer */}
        <section id="routing" className="border-b border-[#DDE1E7] bg-[#F8F9FA]">
          <div className="mx-auto max-w-[1200px] px-6 py-20 lg:py-24">
            <div className="max-w-2xl">
              <p className="text-xs font-medium text-[#687280]">Mechanism &amp; Wire Protocol</p>
              <h2 className="mt-2 font-serif text-[clamp(1.75rem,3vw,2.5rem)] font-semibold leading-tight text-[#111418]">
                Simulate how traffic steers when an ISP degrades
              </h2>
              <p className="mt-4 text-base leading-relaxed text-[#4A525D]">
                Switch steering policies and simulate primary link loss to observe how Tier 1
                broadcast encoders, Tier 2 background traffic, and local Dante audio respond across
                the client and cloud relay.
              </p>
            </div>

            <div className="mt-10">
              <RoutingSimulator />
            </div>
          </div>
        </section>

        {/* Section 5: Cross-Platform Deployment & Safeguards */}
        <section id="deployment" className="border-b border-[#DDE1E7] bg-[#FFFFFF]">
          <div className="mx-auto max-w-[1200px] px-6 py-20 lg:py-24">
            <div className="max-w-2xl">
              <p className="text-xs font-medium text-[#687280]">Deployment &amp; Operations</p>
              <h2 className="mt-2 font-serif text-[clamp(1.75rem,3vw,2.5rem)] font-semibold leading-tight text-[#111418]">
                Deploy the relay on Linux, Docker, or Windows Server
              </h2>
              <p className="mt-4 text-base leading-relaxed text-[#4A525D]">
                One cross-platform Rust relay binary with automated setup scripts for EC2, Oracle
                Cloud Free Tier, Docker, and Windows Server. Edit targets on disk or push changes
                live from the desktop app without restarting.
              </p>
            </div>

            <div className="mt-10">
              <DeploymentSection />
            </div>
          </div>
        </section>

        {/* Section 6: Interactive Technical FAQ Accordion */}
        <section id="faq" className="border-b border-[#DDE1E7] bg-[#F8F9FA]">
          <div className="mx-auto max-w-[1200px] px-6 py-20 lg:py-24">
            <div className="grid grid-cols-1 gap-10 lg:grid-cols-12">
              <div className="lg:col-span-4">
                <p className="text-xs font-medium text-[#687280]">Technical FAQ</p>
                <h2 className="mt-2 font-serif text-[clamp(1.75rem,2.8vw,2.35rem)] font-semibold leading-tight text-[#111418]">
                  Dante firewalls, dual-ISP metrics &amp; Docker relays
                </h2>
                <p className="mt-4 text-sm leading-relaxed text-[#4A525D]">
                  Practical answers for broadcast engineers setting up multi-WAN Windows
                  workstations alongside local audio VLANs and self-hosted cloud relays.
                </p>
                <div className="mt-6 border-t border-[#DDE1E7] pt-5 text-xs text-[#687280] space-y-2">
                  <p>Need deeper protocol details?</p>
                  <a
                    href={`${REPO_URL}/blob/main/docs/ARCHITECTURE.md`}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-flex items-center gap-1 font-medium text-[#111418] underline decoration-[#DDE1E7] underline-offset-4 hover:decoration-[#111418]"
                  >
                    <span>Read docs/ARCHITECTURE.md</span>
                    <ArrowUpRight className="h-3.5 w-3.5" aria-hidden="true" />
                  </a>
                </div>
              </div>

              <div className="lg:col-span-8">
                <FaqAccordion />
              </div>
            </div>
          </div>
        </section>

        {/* Section 7: Rust Workspace Architecture & Downloads */}
        <section id="download" className="bg-[#FFFFFF]">
          <div className="mx-auto max-w-[1200px] px-6 py-20 lg:py-24 space-y-20">
            {/* Release Matrix */}
            <div>
              <div className="flex flex-col gap-6 md:flex-row md:items-end md:justify-between">
                <div className="max-w-2xl">
                  <p className="text-xs font-medium text-[#687280]">
                    Release {CURRENT_VERSION} · Automated SHA256SUMS Verification
                  </p>
                  <h2 className="mt-2 font-serif text-[clamp(1.75rem,3vw,2.5rem)] font-semibold leading-tight text-[#111418]">
                    Download prebuilt binaries or pull the container
                  </h2>
                </div>
                <a
                  href={RELEASES_URL}
                  target="_blank"
                  rel="noreferrer"
                  className="inline-flex items-center justify-center gap-2 bg-[#1D4ED8] px-5 py-3 text-sm font-semibold text-[#FFFFFF] transition-colors hover:bg-[#1E40AF] whitespace-nowrap shrink-0 w-fit"
                >
                  <span>Open GitHub Releases</span>
                  <ArrowUpRight className="h-4 w-4" aria-hidden="true" />
                </a>
              </div>

              <div className="mt-10 overflow-x-auto border border-[#DDE1E7] bg-[#FFFFFF]">
                <table className="w-full min-w-[680px] border-collapse text-left text-sm">
                  <thead>
                    <tr className="border-b border-[#DDE1E7] bg-[#F1F3F6] text-xs font-semibold text-[#4A525D]">
                      <th className="px-5 py-3.5">Artifact</th>
                      <th className="px-5 py-3.5">Target Platform</th>
                      <th className="px-5 py-3.5">Included Components</th>
                      <th className="px-5 py-3.5 text-right">Package</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-[#ECEFF3]">
                    {RELEASE_ARTIFACTS.map((art) => (
                      <tr key={art.name} className="hover:bg-[#F8F9FA] transition-colors">
                        <td className="px-5 py-4 font-mono text-xs font-medium text-[#111418]">
                          {art.name}
                        </td>
                        <td className="px-5 py-4 text-xs text-[#2F3640] whitespace-nowrap">
                          {art.platform}
                        </td>
                        <td className="px-5 py-4 text-xs text-[#4A525D]">{art.contents}</td>
                        <td className="px-5 py-4 text-right font-mono text-xs text-[#687280] whitespace-nowrap">
                          {art.format}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>

              <div className="mt-6 border border-[#DDE1E7] bg-[#F8F9FA] p-6">
                <div className="flex flex-wrap items-center justify-between gap-4">
                  <div>
                    <p className="text-sm font-semibold text-[#111418]">
                      Verify download checksums
                    </p>
                    <p className="mt-0.5 text-xs text-[#687280]">
                      Every GitHub Release ships with a generated SHA256SUMS manifest across all
                      Windows and Linux packages.
                    </p>
                  </div>
                  <button
                    type="button"
                    onClick={handleCopyVerify}
                    className="inline-flex items-center gap-1.5 border border-[#DDE1E7] bg-[#FFFFFF] px-3.5 py-2 text-xs font-medium text-[#111418] hover:border-[#111418] transition-colors whitespace-nowrap shrink-0 cursor-pointer"
                  >
                    {copiedVerify ? (
                      <>
                        <Check className="h-3.5 w-3.5 text-[#047857]" aria-hidden="true" />
                        <span>Copied</span>
                      </>
                    ) : (
                      <>
                        <Copy className="h-3.5 w-3.5 text-[#4A525D]" aria-hidden="true" />
                        <span>Copy verification command</span>
                      </>
                    )}
                  </button>
                </div>
                <pre className="mt-4 overflow-x-auto border border-[#DDE1E7] bg-[#111418] p-4 font-mono text-xs leading-relaxed text-[#E5E9F0]">
                  <code>{VERIFY_CMD}</code>
                </pre>
              </div>
            </div>

            {/* Rust Workspace Breakdown */}
            <div className="border-t border-[#DDE1E7] pt-16 grid grid-cols-1 gap-12 lg:grid-cols-12">
              <div className="lg:col-span-4">
                <p className="text-xs font-medium text-[#687280]">Rust Monorepo</p>
                <h2 className="mt-2 font-serif text-[clamp(1.6rem,2.6vw,2.1rem)] font-semibold leading-tight text-[#111418]">
                  Lockstep workspace crates
                </h2>
                <p className="mt-4 text-sm leading-relaxed text-[#4A525D]">
                  All five crates share a single workspace SemVer version ({CURRENT_VERSION}),
                  Conventional Commit releases, and protocol major-version handshake verification.
                </p>
              </div>

              <div className="lg:col-span-8 divide-y divide-[#DDE1E7] border-y border-[#DDE1E7]">
                {WORKSPACE_CRATES.map((crate) => (
                  <div
                    key={crate.name}
                    className="py-4 grid grid-cols-1 gap-2 sm:grid-cols-12 sm:gap-4"
                  >
                    <div className="sm:col-span-4">
                      <p className="font-mono text-sm font-medium text-[#111418]">{crate.name}</p>
                      <p className="mt-0.5 text-xs text-[#687280]">{crate.binaryOrLib}</p>
                    </div>
                    <p className="sm:col-span-8 text-sm leading-relaxed text-[#4A525D]">
                      {crate.role}
                    </p>
                  </div>
                ))}
              </div>
            </div>
          </div>
        </section>
      </main>

      {/* Quiet Architectural Footer */}
      <footer className="border-t border-[#DDE1E7] bg-[#F8F9FA]">
        <div className="mx-auto flex max-w-[1200px] flex-col gap-6 px-6 py-10 md:flex-row md:items-center md:justify-between">
          <div>
            <a href="#top" className="font-serif text-lg font-semibold text-[#111418]">
              Stream.Bond
            </a>
            <p className="mt-1 text-xs text-[#687280]">
              MIT Licensed Open-Source Broadcast Steering &amp; Multi-Path Relay · {CURRENT_VERSION}
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-6 text-xs font-medium text-[#4A525D]">
            {NAV_LINKS.map((link) => (
              <a
                key={link.href}
                href={link.href}
                className="hover:text-[#111418] transition-colors whitespace-nowrap"
              >
                {link.label}
              </a>
            ))}
            <a
              href={REPO_URL}
              target="_blank"
              rel="noreferrer"
              className="hover:text-[#111418] transition-colors whitespace-nowrap"
            >
              GitHub
            </a>
          </div>
        </div>
      </footer>
    </div>
  );
}

export default App;
