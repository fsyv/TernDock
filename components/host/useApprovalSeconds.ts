import { useEffect, useState } from 'react';

// The adapter expires a pending approval after 88 seconds. Count elapsed
// time, not interval ticks (a minimized webview may suspend its timers).
export function useApprovalSeconds(remainingMs = 88_000) {
  const [end] = useState(() => Date.now() + remainingMs);
  const [seconds, setSeconds] = useState(() => Math.ceil(remainingMs / 1000));
  useEffect(() => {
    const tick = () => {
      const left = Math.max(0, Math.ceil((end - Date.now()) / 1000));
      setSeconds(left);
      if (!left) window.clearInterval(timer);
    };
    const timer = window.setInterval(tick, 500);
    return () => window.clearInterval(timer);
  }, [end]);
  return seconds;
}
