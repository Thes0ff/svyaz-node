// Auto-dismiss timer for transient banners (chat error toast).
//
// Kept framework-free so the timing rules are covered by Node unit tests:
// a banner hides after `delayMs`, a new message restarts the countdown,
// hovering pauses it and sticky (critical) messages never auto-hide.

export const ERROR_AUTO_HIDE_MS = 5000;
/** Duration of the CSS fade-out before the banner is removed. */
export const ERROR_FADE_MS = 300;

/**
 * Errors the user must act on stay until closed: a revoked session sends them
 * to the login form, a failed integrity check is a security signal.
 */
export function isStickyError(message: string): boolean {
  return /целостности|Сессия завершена|Пароль изменён/.test(message);
}

export interface TimerApi {
  set: (fn: () => void, ms: number) => unknown;
  clear: (handle: unknown) => void;
}

const defaultTimers: TimerApi = {
  set: (fn, ms) => setTimeout(fn, ms),
  clear: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

export class AutoHideTimer {
  private handle: unknown = null;
  private paused = false;
  private sticky = false;
  private readonly onHide: () => void;
  private readonly delayMs: number;
  private readonly timers: TimerApi;

  constructor(onHide: () => void, delayMs: number = ERROR_AUTO_HIDE_MS, timers: TimerApi = defaultTimers) {
    this.onHide = onHide;
    this.delayMs = delayMs;
    this.timers = timers;
  }

  /** A (new) message is on screen: restart the countdown. */
  show(sticky = false): void {
    this.sticky = sticky;
    this.arm();
  }

  pause(): void {
    this.paused = true;
    this.cancel();
  }

  resume(): void {
    this.paused = false;
    this.arm();
  }

  cancel(): void {
    if (this.handle !== null) {
      this.timers.clear(this.handle);
      this.handle = null;
    }
  }

  get pending(): boolean {
    return this.handle !== null;
  }

  private arm(): void {
    this.cancel();
    if (this.sticky || this.paused) return;
    this.handle = this.timers.set(() => {
      this.handle = null;
      this.onHide();
    }, this.delayMs);
  }
}
