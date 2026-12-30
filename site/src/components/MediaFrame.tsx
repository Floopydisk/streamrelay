import { useState } from 'react';

interface MediaFrameProps {
  src: string;
  alt: string;
  caption?: string;
  fallbackTitle: string;
  fallbackSubtitle: string;
  className?: string;
}

export function MediaFrame({
  src,
  alt,
  caption,
  fallbackTitle,
  fallbackSubtitle,
  className = '',
}: MediaFrameProps) {
  const [failed, setFailed] = useState(false);

  return (
    <figure className={`flex flex-col border border-[#DDE1E7] bg-[#FFFFFF] ${className}`}>
      <div className="relative flex-1 overflow-hidden bg-[#ECEFF3] min-h-[260px]">
        {!failed ? (
          <img
            src={src}
            alt={alt}
            referrerPolicy="no-referrer"
            onError={() => setFailed(true)}
            className="h-full w-full object-cover block"
          />
        ) : (
          <div className="flex h-full min-h-[260px] w-full flex-col items-center justify-center p-8 text-center bg-[#F1F3F6]">
            <svg
              width="56"
              height="56"
              viewBox="0 0 64 64"
              fill="none"
              aria-hidden="true"
              className="mb-4 text-[#4A525D]"
            >
              <rect x="6" y="12" width="52" height="40" stroke="currentColor" strokeWidth="2" />
              <path d="M16 32H28L34 24L40 40L46 32H52" stroke="#1D4ED8" strokeWidth="2.5" />
            </svg>
            <p className="font-serif text-base font-medium text-[#111418]">{fallbackTitle}</p>
            <p className="mt-1 text-xs text-[#687280]">{fallbackSubtitle}</p>
          </div>
        )}
      </div>
      {caption && (
        <figcaption className="border-t border-[#DDE1E7] px-4 py-2.5 text-xs text-[#687280]">
          {caption}
        </figcaption>
      )}
    </figure>
  );
}
