import type { Perk, UserDto } from "./types";

export const levels = [
  { tier: "spark", label: "Искра", mark: "✦", description: "золотая звезда" },
  { tier: "beacon", label: "Маяк", mark: "◉", description: "бирюзовый огонь" },
  { tier: "architect", label: "Архитектор Связи", mark: "◆", description: "фиолетовый ромб" },
] as const;

export function activePerk(user?: Perk | null, now = Date.now()) {
  if (!user || !(user.perk_expires_at == null || user.perk_expires_at > now)) return null;
  return levels.find(level => level.tier === user.perk_tier) ?? null;
}

// All visible copies of a badge share one timer. Only expired subscribers redraw.
const deadlines = new Map<number, Set<() => void>>();
let timer: ReturnType<typeof setTimeout> | undefined;
let next = Infinity;

function schedule() {
  clearTimeout(timer);
  next = Infinity;
  for (const end of deadlines.keys()) next = Math.min(next, end);
  if (next === Infinity) return;
  timer = setTimeout(() => {
    const now = Date.now();
    for (const [end, listeners] of deadlines) {
      if (end > now) continue;
      deadlines.delete(end);
      listeners.forEach(notify => notify());
    }
    schedule();
  }, Math.min(0x7fffffff, Math.max(0, next - Date.now())));
}

export function watchExpiry(end: number, notify: () => void) {
  const listeners = deadlines.get(end) ?? new Set<() => void>();
  listeners.add(notify);
  deadlines.set(end, listeners);
  if (end < next) schedule();
  return () => {
    listeners.delete(notify);
    if (!listeners.size && deadlines.get(end) === listeners) {
      deadlines.delete(end);
      if (end === next) schedule();
    }
  };
}

const empty = "Введите токен для активации значка.";
const invalid = "Проверьте формат и подпись токена. Скопируйте его целиком.";

// Only an explicit reset (null) can send the empty string to set_perk.
export async function changePerk(input: string | null, send: (token: string) => Promise<UserDto>) {
  if (input === null) return send("");
  const token = input.trim();
  if (!token) throw new Error(empty);
  if (token.length > 4096 || !/^svyaz-perk-1\.[\w-]+\.[\w-]+$/.test(token)) throw new Error(invalid);
  return send(token);
}

export function perkError(error: unknown, token: string, id: string) {
  const message = error instanceof Error ? error.message : String(error);
  if (message === empty || message === invalid) return message;
  const status = (error as { status?: number } | null)?.status;
  if (status === 404 || status === 405 || /\b40[45]\b|not_found/.test(message)) {
    return "Этот сервер не поддерживает значки. Попросите администратора обновить его.";
  }
  if (/PERK_(SIGNING_)?PUBKEY_B64/.test(message)) return "Проверка токенов отключена. Администратору нужно настроить публичный ключ.";
  if (/Токен недействителен/i.test(message) || status === 400) {
    // The node returns one generic refusal. Unverified claims are hints only.
    try {
      const body = token.trim().split(".")[1].replace(/-/g, "+").replace(/_/g, "/");
      const bytes = Uint8Array.from(atob(body), c => c.charCodeAt(0));
      const claims = JSON.parse(new TextDecoder().decode(bytes));
      if (claims.subject != null && claims.subject !== id) return "ID в токене не совпадает с вашим ID.";
      if (typeof claims.expires_at === "number" && claims.expires_at <= Date.now()) return "Срок действия токена истёк.";
    } catch { return invalid; }
    return invalid;
  }
  return "Не удалось изменить значок. Проверьте соединение и повторите попытку.";
}

export function supporterNames(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((name): name is string => typeof name === "string").map(name => name.trim()).filter(Boolean);
}
