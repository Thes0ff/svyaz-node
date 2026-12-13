// Client-side avatar preparation: 512×512 JPEG. The relay only ever receives
// the sanitized JPEG (metadata stripped and re-compressed to ≤120 KiB by the
// engine), so the original photo never leaves the device.

const MAX_AVATAR_BYTES = 512 * 1024;
const SIZE = 512;

function loadImage(file: File): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const url = URL.createObjectURL(file);
    const image = new Image();
    image.onload = () => {
      URL.revokeObjectURL(url);
      resolve(image);
    };
    image.onerror = () => {
      URL.revokeObjectURL(url);
      reject(new Error("не удалось прочитать изображение"));
    };
    image.src = url;
  });
}

function encodeJpeg(canvas: HTMLCanvasElement, quality: number): Blob | null {
  const dataUrl = canvas.toDataURL("image/jpeg", quality);
  const comma = dataUrl.indexOf(",");
  if (comma < 0) return null;
  const binary = atob(dataUrl.slice(comma + 1));
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return new Blob([bytes], { type: "image/jpeg" });
}

export async function prepareAvatar(file: File): Promise<string> {
  const image = await loadImage(file);
  const canvas = document.createElement("canvas");
  canvas.width = SIZE;
  canvas.height = SIZE;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("canvas недоступен");
  // Center-crop to a square, then scale down.
  const side = Math.min(image.width, image.height);
  const sx = (image.width - side) / 2;
  const sy = (image.height - side) / 2;
  ctx.drawImage(image, sx, sy, side, side, 0, 0, SIZE, SIZE);

  let quality = 0.9;
  let blob = encodeJpeg(canvas, quality);
  while (blob && blob.size > MAX_AVATAR_BYTES && quality > 0.35) {
    quality -= 0.1;
    blob = encodeJpeg(canvas, quality);
  }
  if (!blob) throw new Error("не удалось сжать изображение");
  if (blob.size > MAX_AVATAR_BYTES) {
    throw new Error("не удалось сжать изображение — выберите другое фото");
  }
  const buffer = new Uint8Array(await blob.arrayBuffer());
  let binary = "";
  for (let i = 0; i < buffer.length; i += 1) binary += String.fromCharCode(buffer[i]);
  return btoa(binary);
}
