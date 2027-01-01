export interface CoopMobileChromeBridge {
  readonly postMessage?: (message: string) => void;
}

declare global {
  interface Window {
    coopMobileChrome?: CoopMobileChromeBridge;
  }
}

export function getTopLevelMobileChromeBridge(): CoopMobileChromeBridge | null {
  if (typeof window === "undefined" || window.top !== window) return null;
  return window.coopMobileChrome ?? null;
}
