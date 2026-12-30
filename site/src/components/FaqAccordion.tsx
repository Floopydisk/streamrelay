import { useState } from 'react';
import { Check, ChevronDown, Copy } from 'lucide-react';
import { FAQ_ITEMS, type FaqCategory } from '../data/streamBondData';

const CATEGORY_TABS: { id: FaqCategory; label: string }[] = [
  { id: 'all', label: 'All Questions' },
  { id: 'dante', label: 'Dante & Audio Firewall' },
  { id: 'gateways', label: 'Dual-ISP & Gateways' },
  { id: 'docker', label: 'Docker & Relay' },
  { id: 'operations', label: 'Operations' },
];

export function FaqAccordion() {
  const [activeCategory, setActiveCategory] = useState<FaqCategory>('all');
  const [openIds, setOpenIds] = useState<string[]>([FAQ_ITEMS[0].id]);
  const [copiedId, setCopiedId] = useState<string | null>(null);

  const visibleItems =
    activeCategory === 'all'
      ? FAQ_ITEMS
      : FAQ_ITEMS.filter((item) => item.category === activeCategory);

  const allVisibleOpen =
    visibleItems.length > 0 && visibleItems.every((item) => openIds.includes(item.id));

  const toggleItem = (id: string) => {
    setOpenIds((prev) =>
      prev.includes(id) ? prev.filter((existing) => existing !== id) : [...prev, id]
    );
  };

  const handleToggleAll = () => {
    if (allVisibleOpen) {
      const visibleSet = new Set(visibleItems.map((i) => i.id));
      setOpenIds((prev) => prev.filter((id) => !visibleSet.has(id)));
    } else {
      setOpenIds((prev) => {
        const merged = new Set(prev);
        visibleItems.forEach((item) => merged.add(item.id));
        return Array.from(merged);
      });
    }
  };

  const handleCopySnippet = async (id: string, code: string) => {
    try {
      await navigator.clipboard.writeText(code);
      setCopiedId(id);
      window.setTimeout(() => {
        setCopiedId((current) => (current === id ? null : current));
      }, 1800);
    } catch {
      setCopiedId(null);
    }
  };

  return (
    <div className="space-y-6">
      {/* Category filter bar + expand/collapse control */}
      <div className="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
        <div
          role="tablist"
          aria-label="Filter frequently asked questions"
          className="inline-flex flex-wrap gap-1 border border-[#DDE1E7] bg-[#F1F3F6] p-1 w-fit max-w-full"
        >
          {CATEGORY_TABS.map((tab) => {
            const selected = activeCategory === tab.id;
            return (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={selected}
                onClick={() => setActiveCategory(tab.id)}
                className={`px-3.5 py-2 text-xs font-medium transition-colors whitespace-nowrap shrink-0 cursor-pointer ${
                  selected
                    ? 'bg-[#FFFFFF] text-[#111418] border border-[#DDE1E7]'
                    : 'text-[#4A525D] hover:text-[#111418] border border-transparent'
                }`}
              >
                {tab.label}
              </button>
            );
          })}
        </div>

        <button
          type="button"
          onClick={handleToggleAll}
          className="text-xs font-medium text-[#4A525D] underline decoration-[#DDE1E7] underline-offset-4 hover:text-[#111418] hover:decoration-[#111418] transition-colors whitespace-nowrap shrink-0 self-start sm:self-auto cursor-pointer"
        >
          {allVisibleOpen ? 'Collapse all' : 'Expand all'}
        </button>
      </div>

      {/* Accordion Items */}
      <div className="divide-y divide-[#DDE1E7] border border-[#DDE1E7] bg-[#FFFFFF]">
        {visibleItems.map((item) => {
          const isOpen = openIds.includes(item.id);
          const panelId = `faq-panel-${item.id}`;
          const triggerId = `faq-trigger-${item.id}`;

          return (
            <div key={item.id}>
              <h3 className="font-sans">
                <button
                  id={triggerId}
                  type="button"
                  aria-expanded={isOpen}
                  aria-controls={panelId}
                  onClick={() => toggleItem(item.id)}
                  className="flex w-full items-start justify-between gap-6 px-6 py-5 text-left transition-colors hover:bg-[#F8F9FA] cursor-pointer focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-[#1D4ED8]"
                >
                  <div className="space-y-1">
                    <span className="block font-mono text-[11px] text-[#687280]">
                      {item.categoryLabel}
                    </span>
                    <span className="block font-serif text-lg font-semibold leading-snug text-[#111418]">
                      {item.question}
                    </span>
                  </div>
                  <ChevronDown
                    aria-hidden="true"
                    className={`mt-1 h-5 w-5 shrink-0 text-[#4A525D] transition-transform duration-200 ${
                      isOpen ? 'rotate-180 text-[#1D4ED8]' : ''
                    }`}
                  />
                </button>
              </h3>

              {isOpen && (
                <div
                  id={panelId}
                  role="region"
                  aria-labelledby={triggerId}
                  className="border-t border-[#ECEFF3] bg-[#F8F9FA] px-6 py-5 space-y-4"
                >
                  <div className="max-w-3xl space-y-3 text-sm leading-[1.7] text-[#2F3640]">
                    {item.answer.map((paragraph, idx) => (
                      <p key={idx}>{paragraph}</p>
                    ))}
                  </div>

                  {item.codeSnippet && (
                    <div className="pt-1">
                      <div className="flex items-center justify-between gap-4 mb-2">
                        <span className="text-xs font-medium text-[#4A525D]">
                          {item.codeSnippet.label}
                        </span>
                        <button
                          type="button"
                          onClick={() => handleCopySnippet(item.id, item.codeSnippet!.code)}
                          className="inline-flex items-center gap-1.5 border border-[#DDE1E7] bg-[#FFFFFF] px-3 py-1.5 text-xs font-medium text-[#111418] hover:border-[#111418] transition-colors whitespace-nowrap shrink-0 cursor-pointer"
                        >
                          {copiedId === item.id ? (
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
                        <code>{item.codeSnippet.code}</code>
                      </pre>
                    </div>
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
