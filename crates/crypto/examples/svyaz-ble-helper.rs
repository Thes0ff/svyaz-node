//! Local JSON-lines bridge; only generated test traffic leaves the process as hex.
use messeger_crypto::{ble::BlePair, IdentityKeys, IdentityRootKey};
use messeger_shared::ble::{fragment_capsule, BleCapsule, ReassemblyBuffer};
use rand::{rngs::OsRng, RngCore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, Write};
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn uuid4() -> [u8; 16] {
    let mut id = [0; 16];
    OsRng.fill_bytes(&mut id);
    id[6] = (id[6] & 15) | 0x40;
    id[8] = (id[8] & 63) | 0x80;
    id
}

fn short_id(p: &BleCapsule) -> String {
    hex::encode(&Sha256::digest(p.packet_id)[..8])
}

struct Session {
    tx: BlePair,
    rx: BlePair,
    root: IdentityRootKey,
}

impl Session {
    fn new() -> Self {
        let a = IdentityKeys::generate();
        let b = IdentityKeys::generate();
        Self {
            tx: BlePair::new(&a, &b.public_b64(), "probe", true).unwrap(),
            rx: BlePair::new(&b, &a.public_b64(), "probe", false).unwrap(),
            root: IdentityRootKey::generate(),
        }
    }

    fn case(&self, name: &str, hop: u8, size: usize, max: usize) -> Value {
        let mut p = BleCapsule {
            packet_id: uuid4(),
            hop_limit: hop,
            expires_at_unix: now() + 3600,
            routing_hint: [0; 8],
            payload: vec![],
        };
        let id = uuid4();
        let text = "x".repeat(size);
        self.tx.seal(&mut p, &self.root, id, &text).unwrap();
        assert!(self.rx.open(&p, &self.root.public_b64()) == Some((id, text)));
        let mut wire = p.encode().unwrap();
        // Invalid v1 hop, but with a correct frame digest to exercise decode.
        if name == "hop3" {
            wire[17] = 3;
        }
        let mut frames = fragment_capsule(&wire, max - 12).unwrap();
        if name == "broken" {
            frames[0][12] ^= 1;
        }
        json!({"case":name,"id":short_id(&p),"frames":frames.iter().map(hex::encode).collect::<Vec<_>>()})
    }

    fn generate(&self, max: usize) -> Vec<Value> {
        let single = self.case("single", 1, 1, max);
        let mut duplicate = single.clone();
        duplicate["case"] = json!("duplicate");
        vec![
            single,
            self.case("fragmented", 1, 512, max),
            duplicate,
            self.case("hop2", 2, 1, max),
            self.case("hop0", 0, 1, max),
            self.case("hop3", 2, 1, max),
            self.case("broken", 1, 1, max),
        ]
    }
}

fn inspect(buffer: &mut ReassemblyBuffer, line: &str, session: Option<&Session>) -> Value {
    let Ok(frame) = hex::decode(line.trim()) else {
        return json!({"valid":false,"error":"hex"});
    };
    let time = now();
    let mut out = json!({"type":"frame","size":frame.len(),"valid":false});
    if frame.len() >= 12 {
        out["index"] = json!(u16::from_be_bytes([frame[8], frame[9]]));
        out["count"] = json!(u16::from_be_bytes([frame[10], frame[11]]));
    }
    let raw = match buffer.push(&frame, time) {
        Err(e) => {
            out["error"] = json!(format!("{e:?}"));
            return out;
        }
        Ok(None) => {
            out["valid"] = Value::Null;
            return out;
        }
        Ok(Some(raw)) => raw,
    };
    out["type"] = json!("capsule");
    out["version"] = json!(raw[0]);
    out["bytes"] = json!(raw.len());
    out["hop"] = json!(raw.get(17));
    let Some(p) = BleCapsule::decode(&raw) else {
        out["error"] = json!("decode");
        return out;
    };
    let ttl = p.expires_at_unix.saturating_sub(time);
    out["id"] = json!(short_id(&p));
    out["ttl"] = json!(ttl);
    out["valid"] = json!((1..=3720).contains(&ttl) && (121..=3920).contains(&p.payload.len()));
    if let Some(s) = session {
        out["e2ee"] = json!(s.rx.open(&p, &s.root.public_b64()).is_some());
    }
    out
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let mut session = None;
    let mut buffer = ReassemblyBuffer::default();
    let mut stdout = io::stdout().lock();
    match args.first().map(String::as_str) {
        Some("inspect") => {
            if args.len() > 1 {
                for arg in &args[1..] {
                    writeln!(stdout, "{}", inspect(&mut buffer, arg, None))?;
                }
                return Ok(());
            }
        }
        Some("gen")
            if args.get(1).map(String::as_str) == Some("--max-frame")
                && (args.len() == 3 || (args.len() == 4 && args[3] == "--live")) =>
        {
            let max = args[2]
                .parse::<usize>()
                .ok()
                .filter(|v| (20..=512).contains(v))
                .ok_or(io::Error::other("max-frame: 20..512"))?;
            let s = Session::new();
            writeln!(stdout, "{}", json!(s.generate(max)))?;
            stdout.flush()?;
            if args.len() == 3 {
                return Ok(());
            }
            session = Some(s);
        }
        _ => {
            return Err(io::Error::other(
                "inspect [HEX ...] | gen --max-frame 20..512 [--live]",
            ))
        }
    }
    for line in io::stdin().lock().lines() {
        writeln!(stdout, "{}", inspect(&mut buffer, &line?, session.as_ref()))?;
        stdout.flush()?;
    }
    Ok(())
}

#[test]
fn probe_roundtrip() {
    for max in [20, 167, 512] {
        let session = Session::new();
        let cases = session.generate(max);
        assert_eq!(cases[0]["frames"], cases[2]["frames"]);
        assert_eq!(
            cases[0]["frames"].as_array().unwrap().len() == 1,
            max >= 167
        );
        assert!(cases[1]["frames"].as_array().unwrap().len() > 1);
        let mut buffer = ReassemblyBuffer::default();
        for case in cases {
            let mut last = serde_json::Value::Null;
            for frame in case["frames"].as_array().unwrap().iter().rev() {
                let line = frame.as_str().unwrap();
                assert!(line.len() <= max * 2);
                last = inspect(&mut buffer, line, Some(&session));
            }
            if matches!(case["case"].as_str(), Some("hop3" | "broken")) {
                assert_eq!(last["valid"], false);
            } else {
                assert_eq!(last["id"], case["id"]);
                assert_eq!(last["e2ee"], true);
            }
        }
    }
}
