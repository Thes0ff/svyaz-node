import init, { RatchetVault } from './wasm/messeger_crypto.js';

let vault: RatchetVault | undefined;
const ready = init();
self.onmessage = async ({ data }) => {
  try {
    await ready;
    const { scope, password, salt, revision, sealed, request, meta, save } = data;
    if (password !== undefined) {
      vault?.free();
      vault = new RatchetVault(scope, password, salt);
    }
    if (!vault) throw Error();
    const rev = BigInt(revision);
    if (save) {
      self.postMessage({ meta: vault.seal_local(rev, JSON.stringify(meta)) });
    } else {
      const local = revision ? JSON.parse(vault.open_local(rev, meta)) : {};
      const next = JSON.parse(vault.step(sealed, rev, JSON.stringify(request), BigInt(Date.now())));
      self.postMessage({ ...next, local });
    }
  } catch {
    self.postMessage({ rejected: true });
  }
};
