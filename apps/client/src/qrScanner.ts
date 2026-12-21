export interface BarcodeDetectorLike {
  detect(source: CanvasImageSource): Promise<Array<{ rawValue: string }>>;
}

export type BarcodeDetectorCtor = new (options?: { formats?: string[] }) => BarcodeDetectorLike;

/** Shared browser capability lookup for camera QR scanners. */
export function getBarcodeDetector(
  host: { BarcodeDetector?: unknown } | undefined =
    typeof window === "undefined" ? undefined : window as unknown as { BarcodeDetector?: unknown },
): BarcodeDetectorCtor | null {
  const ctor = host?.BarcodeDetector;
  return typeof ctor === "function" ? ctor as BarcodeDetectorCtor : null;
}
