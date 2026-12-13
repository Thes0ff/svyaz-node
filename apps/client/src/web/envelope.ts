// Wire shape of the E2E container (`messeger_shared::E2eEnvelope`).
//
// The UI never interprets these bytes; only the WASM crypto module does. The
// interface lives here so the HTTP client and the crypto facade share it
// without pulling the whole `types.ts` surface.

export interface WrappedKey {
  user_id: string;
  /** Absent for legacy (v1) per-user envelopes. */
  device_id?: string | null;
  wrapped_key: string;
  key_nonce: string;
}

export interface E2eEnvelope {
  e2e_version: number;
  ephemeral_public: string;
  ciphertext: string;
  nonce: string;
  wrapped_keys: WrappedKey[];
}
