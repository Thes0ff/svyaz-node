// «Мой сервер (на этом ПК)» — the client side of the desktop sidecar (stage 1C).
//
// The client never talks to the node's admin API on the user's behalf: it only
// starts/stops the local `svyaz-server` process and renders what that process
// reports about itself. Everything here is desktop-only by construction — the
// Rust commands answer with a refusal on Android, and the UI hides the entry
// points through `canRunLocalServer`.
//
// The pure decisions (device gate, onboarding copy, reachability wording) live
// in `localServerModel.ts` so `node --test` can import them without the Tauri
// bridge; this module re-exports them for the components.

import { invoke, isTauri } from "./bridge";
import { isNativeAndroid } from "./native";
import {
  localServerSupported,
  type LocalServerConfig,
  type LocalServerEnv,
  type LocalServerStatus,
} from "./localServerModel";

export * from "./localServerModel";

export function currentLocalServerEnv(): LocalServerEnv {
  return {
    tauri: isTauri(),
    androidBridge: isNativeAndroid(),
    userAgent: typeof navigator === "undefined" ? "" : navigator.userAgent || "",
  };
}

/** True on Windows/macOS/Linux Tauri builds; false in the PWA and on mobile. */
export function canRunLocalServer(): boolean {
  return localServerSupported(currentLocalServerEnv());
}

export function localServerStatus(): Promise<LocalServerStatus> {
  return invoke<LocalServerStatus>("local_server_status");
}

export function localServerStart(): Promise<LocalServerStatus> {
  return invoke<LocalServerStatus>("local_server_start");
}

export function localServerStop(): Promise<LocalServerStatus> {
  return invoke<LocalServerStatus>("local_server_stop");
}

export function localServerRestart(): Promise<LocalServerStatus> {
  return invoke<LocalServerStatus>("local_server_restart");
}

export function localServerUpdateConfig(
  config: LocalServerConfig,
): Promise<LocalServerStatus> {
  return invoke<LocalServerStatus>("local_server_update_config", { config });
}

export type LanPairStatus = "pending" | "approved" | "rejected" | "expired";
export interface LanPairSession {
  id: string;
  sas: string;
  status: LanPairStatus;
  expires_at: number;
  user_id: string;
}
export interface LocalServerPairRequest {
  id: string;
  user_id: string;
  sas: string;
  status: "pending" | "approved";
  expires_at: number;
  client_public_key: string;
}
export interface LocalServerPairQr {
  [key: string]: unknown;
  expires_at: number;
}

export function lanPairStart(code: string): Promise<LanPairSession> {
  return invoke<LanPairSession>("lan_pair_start", { code });
}
export function lanPairPoll(id: string): Promise<LanPairSession> {
  return invoke<LanPairSession>("lan_pair_poll", { id });
}
export function lanPairCancel(id: string): Promise<void> {
  return invoke<void>("lan_pair_cancel", { id });
}
export function localServerPair(action: string, value: string): Promise<unknown> {
  return invoke("local_server_pair", { action, value });
}

/** Native folder picker; `null` when the user cancelled. */
export function localServerPickDataDir(): Promise<string | null> {
  return invoke<string | null>("local_server_pick_data_dir");
}
