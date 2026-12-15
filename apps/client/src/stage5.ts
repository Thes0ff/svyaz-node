import { invoke } from "./bridge";

export function stage5<T>(method: string, path: string, data?: unknown): Promise<T> {
  return invoke<T>("node_management", { method, path, data: data ?? null });
}
