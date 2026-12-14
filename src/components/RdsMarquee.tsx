import { useEffect, useRef, useState } from "react";

interface RdsMarqueeProps {
  text: string;
  fallback?: string;
  active?: boolean;
}

export function RdsMarquee({ text, fallback = "Waiting for RDS data", active = false }: RdsMarqueeProps) {
  const displayText = text.trim() || fallback.trim();
  const containerRef = useRef<HTMLDivElement>(null);
  const textRef = useRef<HTMLSpanElement>(null);
  const [scrolling, setScrolling] = useState(false);

  useEffect(() => {
    const container = containerRef.current;
    const content = textRef.current;
    if (!container || !content) return;

    let frame = 0;
    const measure = () => {
      frame = 0;
      const available = container.getBoundingClientRect().width;
      const needed = content.getBoundingClientRect().width;
      // Measuring an inline element's scrollWidth includes the marquee gap and
      // rounds up, which made short fallback text scroll even though it fit.
      if (available > 0) setScrolling(needed > available + 1);
    };
    const schedule = () => {
      if (frame === 0) frame = window.requestAnimationFrame(measure);
    };

    schedule();
    void document.fonts?.ready.then(schedule).catch(() => undefined);

    if (typeof ResizeObserver === "undefined") {
      window.addEventListener("resize", schedule);
      return () => {
        window.removeEventListener("resize", schedule);
        if (frame !== 0) window.cancelAnimationFrame(frame);
      };
    }

    const observer = new ResizeObserver(schedule);
    observer.observe(container);
    observer.observe(content);
    return () => {
      observer.disconnect();
      if (frame !== 0) window.cancelAnimationFrame(frame);
    };
  }, [displayText]);

  const duration = Math.max(10, Math.min(34, displayText.length * 0.42));

  return (
    <div
      ref={containerRef}
      className={`rds-marquee ${active ? "rds-marquee-active" : ""}`}
      aria-live="polite"
      aria-label={displayText}
    >
      <div
        className={`rds-marquee-track ${scrolling ? "rds-marquee-scrolling" : ""}`}
        style={scrolling ? { animationDuration: `${duration}s` } : undefined}
      >
        <span className="rds-marquee-segment">
          <span className="rds-marquee-text" ref={textRef}>
            {displayText}
          </span>
        </span>
        {scrolling && (
          <span className="rds-marquee-segment" aria-hidden="true">
            {displayText}
          </span>
        )}
      </div>
    </div>
  );
}
