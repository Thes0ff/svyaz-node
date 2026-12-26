import { mediaKindForFile } from "./attach.ts";

export type DropZone = "file" | "media" | "zip";

export function externalFiles(types: readonly string[], internal: boolean) {
  return !internal && types.includes("Files");
}

export function dropZones(items: ArrayLike<Pick<DataTransferItem, "kind" | "type">>): DropZone[] {
  const files = Array.from(items).filter(item => item.kind === "file");
  const zones: DropZone[] = ["file"];
  if (files.length && files.every(item => isVisual(item))) zones.unshift("media");
  if (files.length > 1) zones.push("zip");
  return zones;
}

export function isVisual(file: { type: string; name?: string }) {
  const kind = mediaKindForFile(file);
  return kind === "photo" || kind === "video";
}

export function zoneAt(zones: DropZone[], y: number, height: number) {
  return zones[Math.floor(y * zones.length / height)] ?? "file";
}

// Upper bound for the existing encrypted upload: single tag or SVYZCH01
// header plus length and tag per frame (FastCDC minimum cut 256 KiB).
function checkSize(size: number, limit: number) {
  const overhead = size <= 1048576 ? 16 : 77 + 20 * Math.ceil(size / 262144);
  if (size + overhead > limit) {
    throw new Error(`Превышен лимит загрузки (${limit / 1024 ** 2} МиБ с учётом шифрования).`);
  }
}

export function validateFiles(files: File[], limit: number) {
  if (!files.length) throw new Error("Не удалось получить файлы. Перетащите их ещё раз.");
  for (const file of files) {
    if (!file.size) throw new Error("Папки и пустые файлы прикрепить нельзя.");
    checkSize(file.size, limit);
  }
}

function entryName(name: string, used: Set<string>) {
  let base = (name.split(/[\\/]/).pop() || "").normalize("NFC")
    .replace(/[\x00-\x1f<>:"|?*\u202a-\u202e\u2066-\u2069]/g, "_")
    .trim().replace(/[. ]+$/, "") || "file";
  if (/^(con|prn|aux|nul|com\d|lpt\d) *(\.|$)/i.test(base)) base = "_" + base;
  let candidate = base;
  for (let n = used.size + 1; used.has(candidate.toLowerCase()); n++) candidate = `${n}-${base}`;
  used.add(candidate.toLowerCase());
  return new TextEncoder().encode(candidate);
}

const crcTable = Uint32Array.from({ length: 256 }, (_, value) => {
  for (let i = 0; i < 8; i++) value = (value >>> 1) ^ ((value & 1) ? 0xedb88320 : 0);
  return value;
});

async function crc32(file: File, signal?: AbortSignal) {
  let crc = -1;
  const step = 1024 * 1024;
  for (let offset = 0; offset < file.size; offset += step) {
    signal?.throwIfAborted();
    const bytes = new Uint8Array(await file.slice(offset, offset + step).arrayBuffer());
    for (const byte of bytes) crc = (crc >>> 8) ^ crcTable[(crc ^ byte) & 255];
  }
  return ~crc;
}

// Classic ZIP, STORE only. Keep the original File parts instead of allocating
// another buffer for the entire archive. Reject ZIP64 before reading any data.
export async function makeZip(files: File[], limit: number, signal?: AbortSignal) {
  validateFiles(files, limit);
  const used = new Set<string>();
  const names = files.map(file => entryName(file.name, used));
  const total = files.reduce((sum, file, i) => sum + file.size + 76 + 2 * names[i].length, 22);
  if (total >= 0xffffffff || files.length >= 65535 || names.some(name => name.length > 65535)) {
    throw new Error("Слишком большой ZIP. Разделите файлы на несколько архивов.");
  }
  checkSize(total, limit);
  const parts: BlobPart[] = [];
  const directory: BlobPart[] = [];
  let offset = 0;
  for (const [i, file] of files.entries()) {
    const name = names[i];
    const local = new DataView(new ArrayBuffer(30));
    local.setUint32(0, 0x04034b50, true);
    local.setUint16(4, 20, true);
    local.setUint16(6, 0x800, true); // UTF-8
    local.setUint16(12, 33, true); // 1980-01-01, omit source timestamps
    local.setUint32(14, await crc32(file, signal), true);
    local.setUint32(18, file.size, true);
    local.setUint32(22, file.size, true);
    local.setUint16(26, name.length, true);
    const central = new DataView(new ArrayBuffer(46));
    central.setUint32(0, 0x02014b50, true);
    central.setUint16(4, 20, true);
    new Uint8Array(central.buffer, 6, 26).set(new Uint8Array(local.buffer, 4));
    central.setUint32(42, offset, true);
    parts.push(local, name, file);
    directory.push(central, name);
    offset += 30 + name.length + file.size;
  }
  const end = new DataView(new ArrayBuffer(22));
  end.setUint32(0, 0x06054b50, true);
  end.setUint16(8, files.length, true);
  end.setUint16(10, files.length, true);
  end.setUint32(12, total - offset - 22, true);
  end.setUint32(16, offset, true);
  const now = new Date();
  const two = (n: number) => String(n).padStart(2, "0");
  const date = `${now.getFullYear()}${two(now.getMonth() + 1)}${two(now.getDate())}`;
  const time = `${two(now.getHours())}${two(now.getMinutes())}`;
  return new File([...parts, ...directory, end], `files-${date}-${time}.zip`, { type: "application/zip" });
}
