use messeger_crypto::{ratchet::*, IdentityRootKey};
use messeger_shared::ratchet::{DeviceAddress, KeyBundle};

fn device(name: &str) -> (IdentityRootKey, Account, KeyBundle) {
    let root = IdentityRootKey::generate();
    let mut account = Account::new();
    let address = DeviceAddress {
        node_id: "node".into(),
        identity_id: root.identity_id(),
        device_id: name.into(),
        generation: 1,
    };
    let cert = certify(&account, &root, address, 200).unwrap();
    let bundle = publication(&mut account, &cert, 0, 100).unwrap();
    assert_eq!(bundle.keys.len(), 50);
    assert_eq!(publication(&mut account, &cert, 0, 100).unwrap(), bundle);
    (root, account, bundle)
}

#[test]
fn prekey_normal_reordering_and_corruption() {
    let (a, alice, mut from) = device("a");
    let (b, mut bob, mut to) = device("b");
    from.keys.clear();
    to.keys.truncate(1);
    let mut out = outbound(&alice, &b.public_b64(), &to, 1).unwrap();
    let pre = olm_encrypt(&mut out, b"first").unwrap();
    assert_eq!(pre.to_parts().0, 0);
    assert!(inbound(&mut bob, &b.public_b64(), &from, &pre, 1).is_err());
    let (mut recv, body) = inbound(&mut bob, &a.public_b64(), &from, &pre, 1).unwrap();
    assert_eq!(body.as_slice(), b"first");
    assert!(inbound(&mut bob, &a.public_b64(), &from, &pre, 1).is_err());
    let reply = olm_encrypt(&mut recv, b"reply").unwrap();
    assert_eq!(reply.to_parts().0, 1);
    assert_eq!(olm_decrypt(&mut out, &reply).unwrap().as_slice(), b"reply");
    let one = olm_encrypt(&mut out, b"one").unwrap();
    let two = olm_encrypt(&mut out, b"two").unwrap();
    let (kind, mut bytes) = two.to_parts();
    *bytes.last_mut().unwrap() ^= 1;
    assert!(olm_decrypt(&mut recv, &OlmMessage::from_parts(kind, &bytes).unwrap()).is_err());
    assert_eq!(olm_decrypt(&mut recv, &two).unwrap().as_slice(), b"two");
    assert_eq!(olm_decrypt(&mut recv, &one).unwrap().as_slice(), b"one");
    assert!(olm_decrypt(&mut recv, &one).is_err());
    to.keys[0].public = from.cert.curve25519.clone();
    assert!(outbound(&alice, &b.public_b64(), &to, 1).is_err());
}

#[test]
fn group_keys_cannot_cross_membership_or_time_limits() {
    let mut group = SendingGroup::new(1, 0);
    let key = group.export();
    let first = group.session_id();
    assert!(group.encrypt(1, 0, b"before distribution").is_err());
    assert!(group.confirm_distribution(1, &first));
    let mut old = import_group(&key).unwrap();
    for i in 0..100 {
        let message = group.encrypt(1, 0, b"test").unwrap();
        assert_eq!(message.message_index(), i);
        assert_eq!(
            megolm_decrypt(&mut old, &message).unwrap().as_slice(),
            b"test"
        );
    }
    assert!(group.encrypt(1, 0, b"limit").is_err());
    assert!(group.rotate_if_needed(1, 1).unwrap());
    assert!(!group.rotate_if_needed(1, 2).unwrap());
    let mut current = import_group(&group.export()).unwrap();
    assert!(!group.confirm_distribution(1, &first));
    assert!(group.encrypt(1, 2, b"late ACK").is_err());
    assert!(group.confirm_distribution(1, &group.session_id()));
    let msg = group.encrypt(1, 2, b"after limit").unwrap();
    assert!(megolm_decrypt(&mut old, &msg).is_err());
    assert!(group.encrypt(2, 2, b"join").is_err());
    assert!(group.rotate_if_needed(2, 2).unwrap());
    assert!(group.rotate_if_needed(1, 3).is_err());
    assert!(group.confirm_distribution(2, &group.session_id()));
    assert!(megolm_decrypt(&mut current, &group.encrypt(2, 3, b"removed").unwrap()).is_err());
    assert!(group.rotate_if_needed(2, 604800002).unwrap());
    assert!(import_group(&messeger_crypto::SecretVec::from_slice(b"corrupt")).is_err());
}

#[test]
fn sealed_group_state_preserves_distribution_and_receive_index() {
    let mut group = SendingGroup::new(1, 1);
    let key = [42; 32];
    let mut context = PickleContext {
        profile: "profile".into(),
        device: "device".into(),
        generation: 1,
        kind: "out".into(),
        id: group.session_id(),
        revision: 1,
    };
    let pending = group.seal(&key, &context).unwrap();
    assert!(SendingGroup::open(&key, &context, &pending)
        .unwrap()
        .encrypt(1, 2, b"early")
        .is_err());
    assert!(group.confirm_distribution(1, &context.id));
    let receiver = import_group(&group.export()).unwrap();
    context.revision += 1;
    let sealed = group.seal(&key, &context).unwrap();
    assert!(SendingGroup::open(&[0; 32], &context, &sealed).is_err());
    let mut restored = SendingGroup::open(&key, &context, &sealed).unwrap();
    context.kind = "in".into();
    let sealed = seal_pickle(&key, &context, &receiver.pickle()).unwrap();
    let mut inbound = vodozemac::megolm::InboundGroupSession::from_pickle(
        open_pickle(&key, &context, &sealed).unwrap(),
    );
    let message = restored.encrypt(1, 2, b"after restart").unwrap();
    assert_eq!(
        megolm_decrypt(&mut inbound, &message).unwrap().as_slice(),
        b"after restart"
    );
}
