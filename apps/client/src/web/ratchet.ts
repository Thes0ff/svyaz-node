import type { Api } from "./api";
import { RatchetStore, lostWriter } from "./ratchetStore";
import {
  identity_root_id,
  public_fingerprint,
  ratchet_capabilities,
  ratchet_verify_bundle,
  sha256_hex,
} from "./wasm/messeger_crypto.js";
import type { SecureView, SecureRow, Preview } from "../ratchet";

type Address = { node_id: string; device_id: string; identity_id: string; generation: number };
type Cert = { address: Address; signature: string; capabilities: string[] };
type Roster = [Cert, string][];
type Offer = {
  chat_id: string;
  epoch: number;
  cutover: number;
  previous_commit_hash: string | null;
  roster: Roster;
  roots: Record<string, string>;
  roster_hash: string;
};
type Packet = { packet: string; epoch: number; event_id: string; class: string };
type Entry = Packet & { seq: number };
type Pending = { packet: Packet; session: string | null; body?: string };
type Chat = {
  offer: Offer;
  hash?: string;
  after: number;
  rows: SecureRow[];
  outbox: Pending[];
  claims: Record<string, string>;
  waiting?: Entry[];
  answers?: { target: string; session: string }[];
  echo?: Record<string, string>;
};
type Local = { chats?: Record<string, Chat> };
type Candidate = { packet: string; session: string | null };
const path = (chat: string) => `/api/chats/${encodeURIComponent(chat)}/crypto-`;
const challenge = (o: Offer) =>
  sha256_hex(
    new TextEncoder().encode(JSON.stringify([o.roster_hash, o.epoch, o.cutover, o.roster, o.roots])),
  );

export class WebRatchet {
  private store?: RatchetStore<Local>;
  private api: Api;
  private key: string;
  private node = "";
  private identity = "";
  private device = "";
  private chats: Record<string, Chat> = {};
  private views = new Map<string, SecureView>();
  private queue: Promise<unknown> = Promise.resolve();
  private protect: (chat: string) => Promise<void>;
  private group: (chat: string) => boolean;
  private lost = false;
  private unlocked = false;
  get lostOwnership() { return this.lost; }
  private closed = false;
  private retry?: number;
  constructor(api: Api, key: string, protect: (id: string) => Promise<void>, group: (id: string) => boolean) {
    this.api = api;
    this.key = key;
    this.protect = protect;
    this.group = group;
  }
  close() {
    this.closed = true;
    window.clearInterval(this.retry);
    this.store?.close();
    this.store = undefined;
    this.views.clear();
    this.chats = {};
  }
  private async caps() {
    const raw = await this.api.get("/api/e2ee/capabilities");
    if (!ratchet_capabilities(this.key, this.node, JSON.stringify(raw), BigInt(Date.now()), false))
      throw Error();
  }
  async unlock(
    password: string,
    user: string,
    device: string,
    root: { secret_b64: string; public_b64: string },
  ) {
    const info = await this.api.get<{ node_id: string; public_key: string }>("/api/node/info");
    if (!this.key || this.key !== info.public_key) throw Error();
    this.node = info.node_id;
    this.device = device;
    this.identity = identity_root_id(root.public_b64);
    await this.caps();
    if (this.closed) throw Error(lostWriter);
    const address = { node_id: this.node, identity_id: this.identity, device_id: device, generation: 1 };
    const scope = JSON.stringify([this.api.base, user, address]);
    const store = new RatchetStore<Local>(scope, () => {
      this.lost = true;
      this.close();
    });
    this.store = store;
    const cert = (await store.unlock(password, { op: "init", root: root.secret_b64, address })) as Cert;
    if (cert.address.device_id !== device || cert.address.identity_id !== this.identity) throw Error();
    await this.step({ op: "check" });
    for (const id of Object.keys(this.chats)) await this.protect(id);
    const { available } = await this.api.get<{ available: number }>("/api/e2ee/pool");
    const bundle = await this.step<{ keys: unknown[] }>({ op: "publish", available });
    if (bundle.keys.length) {
      await store.assertOwner();
      const ack = await this.api.put<{ stored: boolean; public_keys: string[]; key_count: number }>(
        "/api/e2ee/bundle",
        bundle,
      );
      if (
        !ack.stored ||
        ack.public_keys.length !== ack.key_count ||
        JSON.stringify(ack.public_keys) !==
          JSON.stringify(bundle.keys.map((k) => (k as { public: string }).public))
      )
        throw Error();
      await this.step({ op: "ack", keys: ack.public_keys });
    }
    this.unlocked = true;
    await this.sync();
    if (this.closed) throw Error(lostWriter);
    this.retry = window.setInterval(() => {
      if (
        !document.hidden &&
        Object.values(this.chats).some((c) => c.outbox.length || c.waiting?.length || c.answers?.length)
      )
        void this.sync();
    }, 60_000);
  }
  private async step<T>(request: object, apply?: (draft: Record<string, Chat>, result: T) => void) {
    const store = this.store;
    if (!store) throw Error(lostWriter);
    let updated: Record<string, Chat> = {};
    const result = await store.commit<T>(request, (local, result) => {
      updated = local.chats ??= {};
      apply?.(updated, result);
    });
    if (store !== this.store) throw Error(lostWriter);
    this.chats = updated;
    return result;
  }
  private serialize<T>(task: () => Promise<T>) {
    const pending = this.queue.then(task, task);
    this.queue = pending;
    return pending;
  }
  async checkOwner() {
    if (!this.store || !this.unlocked) return;
    try {
      await this.store.assertOwner();
    } catch {
      this.lost = true;
      this.close();
    }
  }
  status(chat: string): SecureView {
    if (this.lost) return { status: "lost" };
    return this.views.get(chat) ?? { status: this.chats[chat] ? "pending" : "available" };
  }
  // Only ratchet state and event IDs enter the vault. Call payloads never
  // enter the history, durable outbox, echo map or recovery metadata.
  callChannel(chat: string) {
    const head = this.chats[chat]?.hash;
    const check = () => {
      if (!head || this.closed || !this.unlocked || !this.group(chat) ||
          this.status(chat).status !== "active" || this.chats[chat]?.hash !== head) throw Error();
    };
    check();
    return {
      device: this.device,
      trusted: (device: string, generation: number) => {
        check();
        return this.chats[chat].offer.roster.some(([c]) =>
          c.address.device_id === device && c.address.generation === generation &&
          ratchet_verify_bundle(this.chats[chat].offer.roots[c.address.identity_id],
            JSON.stringify({ cert: c, keys: [] }), BigInt(Date.now())));
      },
      exchange: async (request: object) => {
        check();
        await this.store!.assertOwner();
        const reply = await this.api.post<import("../callSecurity").Round>(path(chat) + "call", request);
        check();
        return reply;
      },
      open: (packet: string) => this.serialize(async () => {
        check();
        return this.step<import("../callSecurity").Announcement>({ op: "receive", chat, packet, class: "call-key" });
      }),
      seal: (target: string, event: object) => this.serialize(async () => {
        check();
        const keys: Record<string, unknown> = {};
        const missing = await this.step<Address[]>({ op: "missing", chat }, (d, list) => {
          if (list.some(a => a.device_id === target)) d[chat].claims[target] ??= crypto.randomUUID();
        });
        const address = missing.find(a => a.device_id === target);
        if (address) {
          await this.store!.assertOwner();
          keys[target] = await this.api.post(`/api/e2ee/claim?chat_id=${encodeURIComponent(chat)}`, {
            target: address, request_id: this.chats[chat].claims[target],
          });
        }
        check();
        const result = await this.step<Candidate>({ op: "call", chat, target, keys, id: crypto.randomUUID(), event },
          draft => { delete draft[chat].claims[target]; });
        return result.packet;
      }),
    };
  }
  vote(chat: string, confirmation?: string) {
    return this.serialize(async (): Promise<Preview | SecureView> => {
      await this.caps();
      const o = await this.api.get<Offer>(path(chat) + "proposal");
      if (
        o.chat_id !== chat ||
        o.previous_commit_hash !== null ||
        !o.roster.every(
          ([c]) =>
            c.address.node_id === this.node &&
            ["ratchet3", "prekeys1"].every((flag) => c.capabilities.includes(flag)) &&
            ratchet_verify_bundle(
              o.roots[c.address.identity_id],
              JSON.stringify({ cert: c, keys: [] }),
              BigInt(Date.now()),
            ),
        )
      )
        throw Error();
      // Keep previously confirmed devices pinned across chats. A new generation
      // needs a separate trust decision; a server-only replacement is rejected.
      for (const [cert] of o.roster) {
        for (const known of Object.values(this.chats)) {
          const pinned = known.offer.roster.find(
            ([p]) => p.address.device_id === cert.address.device_id,
          )?.[0];
          if (pinned && pinned.signature !== cert.signature) throw Error();
        }
      }
      if (!confirmation)
        return {
          challenge: challenge(o),
          devices: o.roster.length,
          fingerprints: [
            ...new Set(o.roster.map(([c]) => public_fingerprint(o.roots[c.address.identity_id]))),
          ].sort(),
        };
      if (challenge(o) !== confirmation) throw Error();
      const { approval } = await this.step<{ approval: unknown; roster_hash: string }>(
        { ...o, op: "approve", chat },
        (draft, res) => {
          if (res.roster_hash !== o.roster_hash || draft[chat]?.hash) throw Error();
          draft[chat] = { offer: o, after: o.cutover, rows: [], outbox: [], claims: {} };
        },
      );
      await this.protect(chat);
      await this.store!.assertOwner();
      await this.api.post(path(chat) + "proposal", approval);
      await this.pull(chat);
      return this.status(chat);
    });
  }
  sync() {
    return this.serialize(async () => {
      if (!this.store || !this.unlocked) return;
      try {
        await this.caps();
        const heads = await this.api.get<Record<string, string>>("/api/e2ee/heads");
        for (const id of new Set([...Object.keys(heads), ...Object.keys(this.chats)])) {
          await this.protect(id);
          try {
            await this.pull(id);
          } catch {
            this.views.set(id, { status: "trust" });
          }
        }
      } catch {
        for (const id of Object.keys(this.chats)) this.views.set(id, { status: "unsupported" });
      }
    });
  }
  private async pull(chat: string) {
    const state = this.chats[chat];
    if (!state) throw Error();
    let head: string | undefined;
    for (;;) {
      const current = this.chats[chat];
      const page = await this.api.get<{ head: string | null; links: { blob: string; roster: string }[] }>(
        path(chat) + `commit?after=${current.hash ? current.offer.epoch : 0}`,
      );
      if (!page.head && !current.hash && !head && !page.links.length) {
        this.views.set(chat, { status: "pending" });
        return;
      }
      if (!page.head || (head && head !== page.head) || page.links.length > 16) throw Error();
      head = page.head;
      for (const { blob, roster } of page.links) {
        const c = this.chats[chat],
          t = JSON.parse(blob),
          members: Roster = JSON.parse(roster);
        if (
          !members.every(([cert]) => c.offer.roster.some(([p]) => p.signature === cert.signature)) ||
          (!c.hash &&
            (t.roster_hash !== c.offer.roster_hash ||
              t.epoch !== c.offer.epoch ||
              t.cutover !== c.offer.cutover))
        )
          throw Error();
        const offer: Offer = {
          ...c.offer,
          epoch: t.epoch,
          cutover: t.cutover,
          previous_commit_hash: t.previous_commit_hash,
          roster: members,
          roster_hash: t.roster_hash,
        };
        await this.step<string>({ ...offer, chat, op: "install", blob }, (draft, hash) => {
          const d = draft[chat];
          d.hash = hash;
          d.offer = offer;
          d.after = Math.max(d.after, offer.cutover);
          d.outbox = d.outbox.filter((p) => p.packet.epoch === offer.epoch);
          d.waiting = [];
          d.answers = [];
          d.claims = {};
        });
      }
      if (this.chats[chat].hash === head) break;
      if (page.links.length !== 16) throw Error();
    }
    const o = this.chats[chat].offer;
    await this.flush(chat);
    for (;;) {
      const events = await this.api.get<{ events: Entry[]; has_more: boolean }>(
        path(chat) + `events?after_seq=${this.chats[chat].after}&limit=32`,
      );
      if (events.has_more && !events.events.length) throw Error();
      for (const row of events.events) {
        const e = JSON.parse(row.packet);
        if (
          !Number.isSafeInteger(row.seq) ||
          row.seq <= this.chats[chat].after ||
          row.event_id !== e.event_id ||
          e.chat_id !== chat ||
          e.epoch !== o.epoch ||
          row.epoch !== o.epoch
        )
          throw Error();
        if (
          (row.class === "chat" && this.group(chat) !== (e.suite === "megolm1")) ||
          (["room-key", "key-control"].includes(row.class) && (!this.group(chat) || e.suite !== "olm1"))
        )
          throw Error();
        const own = e.sender_device === this.device;
        const sender = o.roster.find(([c]) => c.address.device_id === e.sender_device)?.[0];
        if (!sender || e.generation !== sender.address.generation) throw Error();
        if (own && this.chats[chat].echo?.[row.event_id] !== row.packet) throw Error();
        const skip = own || (row.class === "key-control" && e.payload[0]?.to?.device_id !== this.device);
        try {
          await this.step<{ type: string; data: unknown; target?: string; answer?: string } | null>(
            skip ? { op: "check" } : { op: "receive", chat, packet: row.packet, class: row.class },
            (draft, event) => {
              const c = draft[chat];
              if (own && c.echo) delete c.echo[row.event_id];
              if (!skip && event) {
                if (row.class === "key-control" && event.answer)
                  (c.answers ??= []).push({ target: e.sender_device, session: event.answer });
                if (event.type === "text" && typeof event.data === "string")
                  c.rows.push({
                    id: e.event_id,
                    seq: row.seq,
                    body: event.data,
                    sender: e.sender_device,
                    mine: sender.address.identity_id === this.identity,
                  });
                const target = c.rows.find((r) => r.id === event.target && r.sender === e.sender_device);
                if (target && event.type === "delete") c.rows = c.rows.filter((r) => r !== target);
                if (target && event.type === "edit" && typeof event.data === "string")
                  target.body = event.data;
              }
              c.after = row.seq;
            },
          );
        } catch {
          if (e.suite !== "megolm1" || own || !this.group(chat) || row.class !== "chat") throw Error();
          await this.step({ op: "check" }, (draft) => {
            const c = draft[chat];
            if ((c.waiting ??= []).length >= 128) throw Error();
            c.waiting.push(row);
            c.after = row.seq;
          });
        }
      }
      if (!events.has_more) break;
    }
    for (const answer of this.chats[chat].answers ?? [])
      await this.control(chat, "answer", answer.target, answer.session);
    for (const row of this.chats[chat].waiting ?? []) {
      const e = JSON.parse(row.packet);
      try {
        await this.step<{ type: string; data: string }>(
          { op: "receive", chat, packet: row.packet, class: row.class },
          (draft, event) => {
            const c = draft[chat];
            c.waiting = c.waiting?.filter((r) => r.event_id !== row.event_id);
            if (event.type === "text" && typeof event.data === "string")
              c.rows.push({
                id: row.event_id,
                seq: row.seq,
                body: event.data,
                sender: e.sender_device,
                mine: o.roster.some(
                  ([p]) => p.address.device_id === e.sender_device && p.address.identity_id === this.identity,
                ),
              });
          },
        );
      } catch {
        await this.control(chat, "request", e.sender_device, e.payload.session_id, row).catch(() => {});
        break;
      }
    }
    const c = this.chats[chat];
    this.views.set(chat, {
      status: c.waiting?.length ? "waiting" : "active",
      rows: [...c.rows].sort((a, b) => a.seq - b.seq).slice(-200),
    });
  }
  private async control(
    chat: string,
    op: "request" | "answer",
    target: string,
    session: string,
    row?: Entry,
  ) {
    const keys: Record<string, unknown> = {};
    if (row) {
      const missing = await this.step<Address[]>({ op: "missing", chat }, (d, list) => {
        if (list.some((a) => a.device_id === target)) d[chat].claims[target] ??= crypto.randomUUID();
      });
      const address = missing.find((a) => a.device_id === target);
      if (address) {
        await this.store!.assertOwner();
        keys[target] = await this.api.post(`/api/e2ee/claim?chat_id=${encodeURIComponent(chat)}`, {
          target: address,
          request_id: this.chats[chat].claims[target],
        });
      }
    }
    const id = crypto.randomUUID();
    await this.step<Candidate>(
      { op, chat, id, target, session, keys, packet: row?.packet, seq: row?.seq },
      (draft, r) => {
        const c = draft[chat];
        if (!row) c.answers?.shift();
        delete c.claims[target];
        c.outbox.push({
          session: null,
          packet: { packet: r.packet, event_id: id, epoch: c.offer.epoch, class: "key-control" },
        });
      },
    );
    await this.flush(chat);
  }
  private async flush(chat: string) {
    while (this.chats[chat].outbox.length) {
      const { packet, session, body } = this.chats[chat].outbox[0];
      await this.store!.assertOwner();
      const ack = await this.api.post<{ seq: number; event_id: string }>(path(chat) + "events", packet);
      if (ack.event_id !== packet.event_id || !Number.isSafeInteger(ack.seq) || ack.seq <= 0) throw Error();
      await this.step(
        session ? { op: "distributed", id: ack.event_id, chat, group: true, session } : { op: "check" },
        (draft) => {
          const c = draft[chat];
          if (c.outbox.shift()?.packet.event_id !== ack.event_id) throw Error();
          (c.echo ??= {})[ack.event_id] = packet.packet;
          if (body) c.rows.push({ id: ack.event_id, seq: ack.seq, body, sender: this.device, mine: true });
        },
      );
    }
  }
  send(chat: string, body: string) {
    return this.serialize(async () => {
      if (!body.trim() || body.length > 8192) throw Error();
      await this.caps();
      await this.pull(chat);
      if (this.status(chat).status !== "active") throw Error();
      const group = this.group(chat);
      const distribute = group && (await this.step<boolean>({ op: "needs_room", chat }));
      const keys: Record<string, unknown> = {};
      if (!group || distribute) {
        const missing = await this.step<Address[]>({ op: "missing", chat }, (draft, list) => {
          for (const a of list) draft[chat].claims[a.device_id] ??= crypto.randomUUID();
        });
        for (const target of missing) {
          await this.store!.assertOwner();
          keys[target.device_id] = await this.api.post(
            `/api/e2ee/claim?chat_id=${encodeURIComponent(chat)}`,
            { target, request_id: this.chats[chat].claims[target.device_id] },
          );
        }
      }
      for (const op of distribute ? ["distribute", "send"] : ["send"]) {
        const id = crypto.randomUUID();
        await this.step<Candidate>(
          { op, id, chat, group, keys, event: { type: "text", data: body } },
          (draft, r) => {
            const c = draft[chat];
            c.claims = {};
            c.outbox.push({
              session: r.session,
              body: r.session ? undefined : body,
              packet: {
                packet: r.packet,
                event_id: id,
                epoch: c.offer.epoch,
                class: r.session ? "room-key" : "chat",
              },
            });
          },
        );
        await this.flush(chat);
      }
      await this.pull(chat);
      return this.status(chat);
    });
  }
}
