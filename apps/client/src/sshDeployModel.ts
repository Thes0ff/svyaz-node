import { t as tr, ru, en } from "./i18n.ts";
export interface ParsedSshPaste {
  host: string;
  user: string;
  port: number;
  /** One-shot password from a hoster's pasted text; caller must clear it after invoke. */
  password?: string;
}

const stages = ['SshDeploy1359', 'SshDeploy1360', 'SshDeploy1361', 'SshDeploy1362', 'SshDeploy1363'] as const;

/** Fixed labels only: never put raw SSH output, passwords or tokens in the UI journal. */
export function safeSshStage(value: string): string | null {
  const key = stages.find(k => ru[k] === value || en[k] === value);
  return key ? tr(key) : null;
}

function validIpv6(host: string): boolean {
  if (!host.includes(":") || !/^[a-f0-9:.]+$/i.test(host)) return false;
  try {
    return new URL(`http://[${host}]/`).hostname.startsWith("[");
  } catch {
    return false;
  }
}

function validHost(host: string): boolean {
  if (validIpv6(host)) return true;
  if (/^(?:\d{1,3}\.){3}\d{1,3}$/.test(host)) {
    return host.split(".").every(part => Number(part) <= 255 && String(Number(part)) === part);
  }
  return host.length <= 253 && host.split(".").length >= 2 &&
    host.split(".").every(label => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(label));
}

function parseDestination(raw: string): ParsedSshPaste | null {
  const at = raw.lastIndexOf("@");
  const user = at >= 0 ? raw.slice(0, at) : "root";
  const authority = at >= 0 ? raw.slice(at + 1) : raw;
  if (!/^[a-zA-Z0-9._-]{1,64}$/.test(user)) return null;

  let host = authority;
  let port: string | undefined;
  const bracketed = /^\[([^\]]+)\](?::(\d+))?$/.exec(authority);
  if (bracketed) {
    host = bracketed[1];
    port = bracketed[2];
    if (!validIpv6(host)) return null;
  } else if (!validIpv6(authority)) {
    const hostPort = /^([^:]+)(?::(\d+))?$/.exec(authority);
    if (!hostPort) return null;
    host = hostPort[1];
    port = hostPort[2];
  }
  if (!validHost(host) || (port !== undefined && (!/^\d{1,5}$/.test(port) || Number(port) < 1 || Number(port) > 65535))) {
    return null;
  }
  return { host, user, port: Number(port ?? 22) };
}

/** Parse a copied SSH command, including provider snippets prefixed with Russian text. */
export function parseSshPaste(raw: string): ParsedSshPaste | null {
  if (raw.length > 2048 || /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/.test(raw.replace(/[\r\n]/g, ""))) return null;
  const line = raw.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, "").split(/\r?\n/, 1)[0].trim();
  const hosterHost = raw.match(/^\s*(?:ip(?:-адрес)?|host|server|адрес|хост)\s*[:=]\s*(\[[^\]]+\](?::\d+)?|[^\s]+)\s*$/im)?.[1];
  if (hosterHost) {
    const user = raw.match(/^\s*(?:user(?:name)?|login|логин|пользователь)\s*[:=]\s*([^\s]+)\s*$/im)?.[1] ?? "root";
    const portText = raw.match(/^\s*(?:port|порт)\s*[:=]\s*(\d+)\s*$/im)?.[1];
    const passwordMatch = raw.match(/^\s*(?:password|пароль)\s*[:=]\s*(.*?)\s*$/im);
    const destination = parseDestination(`${user}@${hosterHost}`);
    const port = portText === undefined ? undefined : Number(portText);
    if (!destination || (port !== undefined && (!Number.isInteger(port) || port < 1 || port > 65535))) return null;
    return {
      host: destination.host,
      user: destination.user,
      port: port ?? destination.port,
      ...(passwordMatch ? { password: passwordMatch[1] } : {}),
    };
  }
  const endpoint = parseDestination(line);
  if (endpoint) return endpoint;
  const sshpass = /\bsshpass\s+-p\s+(?:"([^"]*)"|'([^']*)'|(\S+))\s+/i.exec(line);
  const password = sshpass?.[1] ?? sshpass?.[2] ?? sshpass?.[3];
  const commandAt = line.search(/\bssh\s+/i);
  if (commandAt < 0) return null;
  const words = line.slice(commandAt).trim().split(/\s+/);
  if (words.shift()?.toLowerCase() !== "ssh") return null;

  let port: number | undefined;
  let userOption: string | null = null;
  let destination: string | null = null;
  for (let i = 0; i < words.length; i += 1) {
    const word = words[i];
    if (word === "-p" || word === "-l" || word === "-i" || word === "-o" || word === "-F" || word === "-J") {
      const value = words[i + 1];
      if (!value) return null;
      i += 1;
      if (word === "-p") {
        if (!/^\d{1,5}$/.test(value) || Number(value) < 1 || Number(value) > 65535) return null;
        port = Number(value);
      } else if (word === "-l") {
        if (!/^[a-zA-Z0-9._-]{1,64}$/.test(value)) return null;
        userOption = value;
      }
      continue;
    }
    if (/^-[46AaCfGgKkMNnqsTtVvXxYy]+$/.test(word)) continue;
    if (word.startsWith("-")) return null;
    if (destination) return null;
    destination = word;
  }
  if (!destination) return null;
  const parsed = parseDestination(destination);
  if (!parsed) return null;
  return { host: parsed.host, user: userOption ?? parsed.user, port: port ?? parsed.port, ...(password === undefined ? {} : { password }) };
}

/** Provider adapters stay independent of SSH and UI; secrets are never part of loggable DTOs. */
export interface HosterCreateRequest {
  region: string;
  plan: string;
  image: string;
  sshPublicKey: string;
}

export interface HosterServer {
  id: string;
  sshHost: string;
  sshPort: number;
  status: "provisioning" | "ready" | "failed";
}

export interface HosterApi {
  readonly id: string;
  readonly displayName: string;
  createServer(request: HosterCreateRequest, signal?: AbortSignal): Promise<HosterServer>;
}
