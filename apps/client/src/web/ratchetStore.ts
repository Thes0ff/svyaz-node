import { t as tr, subscribeLanguage } from "../i18n.ts";
// A single encrypted snapshot includes all ratchets, delivery cursors and exact
// pending packets. No network or WASM work inside an IndexedDB transaction.
type Row = { salt: Uint8Array; fence: string; revision: number; sealed: string; meta: string };
function makelostWriter() { return tr("ratchet1739"); }
export let lostWriter = makelostWriter();
subscribeLanguage(() => { lostWriter = makelostWriter(); });
function makelocked() { return tr("ratchetStore1971"); }
export let locked = makelocked();
subscribeLanguage(() => { locked = makelocked(); });

export function checkWriter(
  actual: Pick<Row, "revision" | "fence"> | undefined,
  revision: number,
  fence: string,
) {
  if ((actual?.revision ?? 0) !== revision || (actual?.fence ?? "") !== fence) throw Error(lostWriter);
}

function database(): Promise<IDBDatabase> {
  return new Promise((ok, fail) => {
    const open = indexedDB.open("svyaz-node-ratchet", 1);
    open.onupgradeneeded = () => open.result.createObjectStore("vault");
    open.onerror = () => fail(Error(locked));
    open.onsuccess = () => {
      open.result.onversionchange = () => open.result.close();
      ok(open.result);
    };
  });
}

function transact(db: IDBDatabase, scope: string, update?: (row?: Row) => Row): Promise<Row | undefined> {
  return new Promise((ok, fail) => {
    const tx = db.transaction("vault", update ? "readwrite" : "readonly", { durability: "strict" });
    const store = tx.objectStore("vault");
    const read = store.get(scope);
    read.onsuccess = () => {
      if (!update) return;
      try {
        store.put(update(read.result), scope);
      } catch (error) {
        tx.abort();
        fail(error);
      }
    };
    tx.oncomplete = () => ok(read.result);
    tx.onabort = () => fail(Error(locked));
  });
}

export class RatchetStore<M extends object> {
  private readonly scope: string;
  private readonly db = database();
  private worker = new Worker(new URL("./ratchetWorker.ts", import.meta.url), { type: "module" });
  private channel?: BroadcastChannel;
  private fence = "";
  private closed = false;
  private queue: Promise<unknown> = Promise.resolve();
  private cancel?: () => void;
  constructor(scope: string, lost: () => void) {
    this.scope = `svyaz-node-v3:${scope}`;
    if (typeof BroadcastChannel !== "undefined") {
      this.channel = new BroadcastChannel(this.scope);
      this.channel.onmessage = () => {
        if (this.fence)
          void this.assertOwner().catch(() => {
            this.close();
            lost();
          });
      };
    }
  }
  close() {
    this.closed = true;
    this.cancel?.();
    this.worker.terminate();
    this.channel?.close();
    void this.db.then(
      (db) => db.close(),
      () => {},
    );
  }
  async assertOwner() {
    if (this.closed || !this.fence || (await transact(await this.db, this.scope))?.fence !== this.fence)
      throw Error(lostWriter);
  }
  private call(data: unknown): Promise<{ sealed: string; result: unknown; local: M; meta: string }> {
    return new Promise((ok, fail) => {
      if (this.closed) return fail(Error(lostWriter));
      this.cancel = () => fail(Error(lostWriter));
      this.worker.onerror = (e) => {
        e.preventDefault();
        fail(Error(locked));
      };
      this.worker.onmessage = (e) => (e.data.rejected ? fail(Error(locked)) : ok(e.data));
      this.worker.postMessage(data);
    });
  }
  unlock(password: string, init: object) {
    if (password.length < 8) throw Error(tr("ratchetStore1972"));
    return this.commit(init, () => {}, password);
  }
  commit<T>(request: object, apply: (draft: M, result: T) => void, password?: string): Promise<T> {
    const work = async () => {
      if (this.closed) throw Error(lostWriter);
      const db = await this.db;
      const old = await transact(db, this.scope);
      if (!password && (!this.fence || this.fence !== old?.fence)) throw Error(lostWriter);
      const revision = old?.revision ?? 0;
      const salt = old?.salt ?? crypto.getRandomValues(new Uint8Array(16));
      const fence = password ? crypto.randomUUID() : this.fence;
      const { sealed, local, result } = await this.call({
        scope: this.scope,
        password,
        salt,
        revision,
        sealed: old?.sealed ?? "",
        meta: old?.meta,
        request: password && old ? { op: "check" } : request,
      });
      apply(local, result as T);
      const { meta } = await this.call({ save: true, meta: local, revision: revision + 1 });
      await transact(db, this.scope, (actual) => {
        if (this.closed) throw Error(lostWriter);
        // This CAS is also the fallback when Web Locks are unavailable. A
        // suspended tab can never overwrite the new owner's ratchet state.
        checkWriter(actual, revision, old?.fence ?? "");
        return { salt, fence, revision: revision + 1, sealed, meta };
      });
      this.fence = fence;
      if (password) this.channel?.postMessage("changed");
      return result as T;
    };
    const run = async (): Promise<T> =>
      navigator.locks?.request
        ? await navigator.locks.request(this.scope, { mode: "exclusive" }, work)
        : work();
    const pending = this.queue.then(run, run);
    this.queue = pending;
    return pending;
  }
}
