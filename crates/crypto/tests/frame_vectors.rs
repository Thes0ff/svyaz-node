//! Independent RustCrypto check of the Web Crypto wire profile. This is a
//! test vector, not an enabled native-call media path.
use aes_gcm::{
    aead::{Aead, Payload},
    Aes256Gcm, KeyInit, Nonce,
};
use hkdf::Hkdf;
use sha2::Sha256;

#[test]
fn opens_web_crypto_opus_vector() {
    let wire =
        hex::decode("080100ffffffffffffffff0000000000000011dc30d46666136c663565649f7d64f4244f")
            .unwrap();
    let mut ctx = Vec::new();
    for field in [
        "svyaz-frame-1",
        "call-1",
        "2",
        "roster",
        "device-a",
        "1",
        "audio",
        "layer-0",
        "opus",
        "18446744073709551615",
    ] {
        ctx.extend((field.len() as u32).to_be_bytes());
        ctx.extend(field.as_bytes());
    }
    let hk = Hkdf::<Sha256>::new(Some(b"call-1"), &[7; 32]);
    let mut key = [0; 32];
    let mut nonce = [0; 12];
    hk.expand_multi_info(&[b"svyaz-frame-1/key\0", &ctx], &mut key)
        .unwrap();
    hk.expand_multi_info(&[b"svyaz-frame-1/iv\0", &ctx], &mut nonce[..4])
        .unwrap();
    nonce[4..].copy_from_slice(&17_u64.to_be_bytes());
    let mut aad = ctx;
    aad.extend(1u32.to_be_bytes());
    aad.extend(&wire[..19]);
    let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
    let open = |aad: &[u8]| {
        cipher.decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &wire[19..],
                aad,
            },
        )
    };
    assert_eq!(open(&aad).unwrap(), [42]);
    aad.pop();
    assert!(open(&aad).is_err());
}
